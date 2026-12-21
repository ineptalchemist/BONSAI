//! CLI scalar guards: overflowing/non-finite number literals must produce a
//! clean usage error with no panic and no write; finite floats and exact large
//! integers still pass through.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

static COUNTER: AtomicU32 = AtomicU32::new(0);

struct Rig {
    cfg: PathBuf,
}

fn temp_trunk() -> Rig {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!(
        "bonsai-non-canonical-cli-{}-{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&base);
    let store = base.join("store");
    let cfg = base.join("cfg");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(cfg.join("bonsai")).unwrap();
    let registry = serde_json::json!({
        "current": "t1",
        "trunks": { "t1": store.display().to_string() },
    });
    fs::write(cfg.join("bonsai").join("trunks.json"), registry.to_string()).unwrap();
    Rig { cfg }
}

fn run(cfg: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_bonsai"))
        .env("XDG_CONFIG_HOME", cfg)
        .env_remove("BONSAI_ROOT")
        .env("BONSAI_TRUNK", "t1")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("spawn bonsai");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn fold(cfg: &Path) -> Value {
    let (code, out, err) = run(cfg, &["fold", "--json"]);
    assert_eq!(code, 0, "fold failed: {out}{err}");
    serde_json::from_str(out.trim()).expect("fold --json output")
}

#[test]
fn non_canonical_scalar_is_a_clean_error_and_writes_nothing() {
    let rig = temp_trunk();

    for literal in ["1e999", "-1e999", "NaN", "Infinity", "-Infinity"] {
        let mut args = vec!["--author", "human", "fact"];
        if literal.starts_with('-') {
            args.push("--");
        }
        args.extend(["test.overflow", "value", literal]);
        let (code, out, err) = run(&rig.cfg, &args);
        assert_eq!(code, 2, "literal {literal}: out={out} err={err}");
        assert!(
            !err.to_lowercase().contains("panicked"),
            "literal {literal} panicked: {err}"
        );
        assert!(
            err.contains("is not a finite JSON number (quote it to store the literal text)"),
            "literal {literal}: {err}"
        );
        assert_eq!(out, "", "literal {literal} wrote stdout");

        let folded = fold(&rig.cfg);
        assert_eq!(
            folded["facts"].as_array().unwrap().len(),
            0,
            "literal {literal} must not write a fact"
        );
        assert_eq!(
            folded["seq"], 0,
            "literal {literal} must not append an event"
        );
    }
}

#[test]
fn finite_floats_large_integers_and_quoted_literals_still_store() {
    let rig = temp_trunk();
    let big = "123456789012345678901234567890123456789012345678901234567890";

    for (claim, literal) in [
        ("test.finite", "1e308"),
        ("test.integer", big),
        ("test.quoted", "\"1e999\""),
    ] {
        let (code, out, err) = run(
            &rig.cfg,
            &["--author", "human", "fact", claim, "name", literal],
        );
        assert_eq!(code, 0, "{claim}: out={out} err={err}");
    }

    let folded = fold(&rig.cfg);
    let facts = folded["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 3, "fold={folded}");
    let value_of = |claim: &str| {
        facts
            .iter()
            .find(|f| f["claim"] == claim)
            .unwrap_or_else(|| panic!("no fact {claim}: {folded}"))["value"]
            .clone()
    };
    assert_eq!(
        value_of("test.integer"),
        serde_json::from_str::<Value>(big).unwrap()
    );
    assert_eq!(value_of("test.quoted"), serde_json::json!("1e999"));
    assert!(value_of("test.finite").is_number());
}

#[test]
fn approve_edit_fact_rejects_non_canonical_number_without_writing() {
    let rig = temp_trunk();

    // Under the default suggestions policy an agent's choice fact is refused
    // approval-required and recorded as a pending proposal.
    let (code, out, err) = run(
        &rig.cfg,
        &[
            "--author",
            "agent",
            "fact",
            "choose deploy target",
            "choice",
            "plan-a",
            "--reason",
            "faster rollback",
        ],
    );
    assert_eq!(code, 1, "out={out} err={err}");
    assert!(err.contains("approval-required"), "err={err}");
    assert!(err.contains("proposal"), "err={err}");

    let before_fold = fold(&rig.cfg);
    assert_eq!(before_fold["seq"], 1, "fold={before_fold}");

    // Approve the proposal with an amended value containing an overflowing
    // number. coauthor_event must reject it before appending anything.
    let edit = rig.cfg.parent().unwrap().join("non-canonical-edit.json");
    fs::write(&edit, r#"{"value":1e999,"reasonText":"edited reason"}"#).unwrap();
    let (code, out, err) = run(
        &rig.cfg,
        &[
            "--author",
            "human",
            "approve",
            "--last",
            "--edit",
            edit.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2, "out={out} err={err}");
    assert_eq!(out, "", "refused approval wrote stdout: {out}");
    assert!(
        err.contains(
            "a fact edit contains a number that is not a finite JSON number (quote it to store the literal text)"
        ),
        "err={err}"
    );
    assert!(
        !err.to_lowercase().contains("panicked")
            && !err.contains("CanonicalError")
            && !err.contains("events.rs"),
        "non-canonical number reached event canonicalization: {err}"
    );

    let after_fold = fold(&rig.cfg);
    assert_eq!(
        after_fold, before_fold,
        "refused approval must leave the fold unchanged"
    );
    assert_eq!(
        after_fold["facts"].as_array().unwrap().len(),
        0,
        "refused approval must not add a fact: {after_fold}"
    );

    let (code, out, err) = run(&rig.cfg, &["verify"]);
    assert_eq!(code, 0, "verify failed after refusal: out={out} err={err}");
    assert!(out.contains("chain ok"), "verify output: {out}");

    let (code, out, err) = run(&rig.cfg, &["queue", "--json"]);
    assert_eq!(code, 0, "queue failed: out={out} err={err}");
    let queue: Value = serde_json::from_str(out.trim()).expect("queue --json output");
    let rows = queue["proposals"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "queue={queue}");
    assert_eq!(rows[0]["status"], "pending", "queue={queue}");
}
