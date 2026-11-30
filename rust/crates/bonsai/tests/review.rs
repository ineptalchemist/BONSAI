//! End-to-end CLI tests for `review` (approve/decline over stdin) and the
//! `decline` verb. Each test uses an isolated Trunk via a temp `XDG_CONFIG_HOME`.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp_trunk() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!("bonsai-review-test-{}-{}", std::process::id(), n));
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
    cfg
}

fn run(cfg: &PathBuf, args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bonsai"));
    cmd.env("XDG_CONFIG_HOME", cfg)
        .env_remove("BONSAI_ROOT")
        .env_remove("BONSAI_TRUNK")
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn bonsai");
    if let Some(input) = stdin {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn queue_json(cfg: &PathBuf, all: bool) -> serde_json::Value {
    let mut args = vec!["--trunk", "t1", "queue", "--json"];
    if all {
        args.push("--all");
    }
    let (code, out, err) = run(cfg, &args, None);
    assert_eq!(code, 0, "queue failed: {err}");
    serde_json::from_str(out.trim()).expect("queue JSON")
}

#[test]
fn review_approves_and_declines() {
    let cfg = temp_trunk();

    // Two agent writes become two pending proposals.
    for text in ["proposal one", "proposal two"] {
        let (code, _, err) = run(
            &cfg,
            &["--trunk", "t1", "--author", "agent", "believe", text],
            None,
        );
        // The agent write is refused (approval-required) and recorded as a proposal.
        assert_eq!(code, 1, "{err}");
    }
    assert_eq!(queue_json(&cfg, false)["proposals"].as_array().unwrap().len(), 2);

    // Review: approve the first, decline the second.
    let (code, out, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "human", "review"],
        Some("a\nd\n"),
    );
    assert_eq!(code, 0, "review failed: {err}\n{out}");
    assert!(
        out.contains("review: approved 1, declined 1"),
        "review output: {out}"
    );

    // The default queue is clear; --all shows one approved and one declined.
    assert_eq!(queue_json(&cfg, false)["proposals"].as_array().unwrap().len(), 0);
    let all = queue_json(&cfg, true);
    let rows = all["proposals"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let mut statuses: Vec<&str> = rows.iter().filter_map(|r| r["status"].as_str()).collect();
    statuses.sort();
    assert_eq!(statuses, vec!["approved", "declined"]);
}

/// The TUI review dialog shows `excerpt` from `queue --json` as the text a
/// human reads before approving, so it has to carry the proposed content.
#[test]
fn queue_json_excerpts_the_proposed_text() {
    let cfg = temp_trunk();

    let claim = "excerpts let a reviewer judge a pending belief without opening the log";
    let (code, _, _) = run(
        &cfg,
        &["--trunk", "t1", "--author", "agent", "believe", claim],
        None,
    );
    assert_eq!(code, 1, "an agent belief should be proposed, not written");

    // A multi-line body with tabs and runs of spaces: collapsed to one line,
    // then capped at 160 characters.
    let body = cfg.parent().unwrap().join("long-note.md");
    fs::write(&body, format!("first\n\n\tsecond   third {}\n", "word ".repeat(50))).unwrap();
    let (code, _, err) = run(
        &cfg,
        &[
            "--trunk",
            "t1",
            "--author",
            "agent",
            "arrive",
            "--kind",
            "note",
            "--uri",
            "test/long.md",
            body.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(code, 1, "an agent artifact should be proposed: {err}");

    let rows = queue_json(&cfg, false);
    let proposals = rows["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 2, "{rows}");

    let belief = proposals
        .iter()
        .find(|r| r["proposed"] == "belief-added")
        .expect("belief proposal");
    let claim_excerpt = belief["excerpt"].as_str().unwrap();
    assert_eq!(claim_excerpt, claim);
    assert!(!claim_excerpt.ends_with('…'), "a short excerpt is not marked cut");

    let note = proposals
        .iter()
        .find(|r| r["proposed"] == "artifact-arrived")
        .expect("artifact proposal");
    let excerpt = note["excerpt"].as_str().unwrap();
    assert_eq!(excerpt.chars().count(), 160, "excerpt cap: {excerpt:?}");
    assert!(excerpt.ends_with('…'), "a cut excerpt is marked: {excerpt:?}");
    assert!(excerpt.starts_with("first second third word"), "collapsed: {excerpt:?}");
    assert!(!excerpt.contains('\n') && !excerpt.contains('\t'), "one line: {excerpt:?}");
    assert!(!excerpt.contains("  "), "runs of spaces collapsed: {excerpt:?}");
}

/// A source that is not UTF-8 has no text to preview; the dialog must not be
/// handed a line of replacement characters.
#[test]
fn queue_json_excerpts_a_binary_artifact_as_its_size() {
    let cfg = temp_trunk();

    let body = cfg.parent().unwrap().join("scan.pdf");
    let bytes: Vec<u8> = vec![0xff, 0xfe, 0x00, 0x01, b'b', b'i', b'n'];
    fs::write(&body, &bytes).unwrap();
    let (code, _, err) = run(
        &cfg,
        &[
            "--trunk", "t1", "--author", "agent", "arrive",
            "--kind", "source", "--uri", "test/scan.pdf",
            "--mime", "application/pdf", body.to_str().unwrap(),
        ],
        None,
    );
    assert_eq!(code, 1, "an agent artifact should be proposed: {err}");

    let rows = queue_json(&cfg, false);
    let row = &rows["proposals"][0];
    assert_eq!(row["proposed"], "artifact-arrived");
    assert_eq!(
        row["excerpt"].as_str().unwrap(),
        format!("(binary artifact, {} bytes)", bytes.len())
    );
}

#[test]
fn decline_requires_human_and_rejects_bad_targets() {
    let cfg = temp_trunk();

    let (code, _, _) = run(&cfg, &["--trunk", "t1", "--author", "agent", "believe", "x"], None);
    // Refused (proposal recorded) → exit 1.
    assert_eq!(code, 1);
    let proposal = queue_json(&cfg, false)["proposals"][0]["proposal"]
        .as_str()
        .unwrap()
        .to_string();

    // The agent may not decline its own proposal.
    let (code, _, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "agent", "decline", &proposal],
        None,
    );
    assert_eq!(code, 2, "agent decline should be a usage error");
    assert!(err.contains("decline requires --author human or root"), "{err}");

    // A human declines; a second decline is refused.
    let (code, _, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "human", "decline", &proposal],
        None,
    );
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "human", "decline", &proposal],
        None,
    );
    assert_eq!(code, 1, "re-decline should be refused");
    assert!(err.contains("proposal-already-declined"), "{err}");

    // A decline is non-revocable (like an approval): withdrawing it is refused.
    let (_, log_out, _) = run(&cfg, &["--trunk", "t1", "log", "--full"], None);
    let decline_hash = log_out
        .lines()
        .find(|l| l.contains("proposal-declined"))
        .and_then(|l| l.split_whitespace().nth(3))
        .expect("a proposal-declined event in the log")
        .to_string();
    let (code, _, err) = run(
        &cfg,
        &[
            "--trunk",
            "t1",
            "--author",
            "human",
            "withdraw",
            &decline_hash,
            "--reason",
            "replaced",
        ],
        None,
    );
    assert_eq!(code, 1, "withdrawing a decline should be refused");
    assert!(err.contains("withdraw-target-invalid"), "{err}");
}

#[test]
fn decline_of_an_approved_proposal_is_refused() {
    let cfg = temp_trunk();

    let (code, _, _) = run(
        &cfg,
        &["--trunk", "t1", "--author", "agent", "believe", "x"],
        None,
    );
    assert_eq!(code, 1, "an agent write is proposed, not accepted");
    let proposal = queue_json(&cfg, false)["proposals"][0]["proposal"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, _, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "human", "approve", &proposal],
        None,
    );
    assert_eq!(code, 0, "{err}");

    let (code, _, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "human", "decline", &proposal],
        None,
    );
    assert_eq!(code, 1, "declining an approved proposal should be refused");
    assert!(err.contains("proposal-already-approved"), "{err}");
}

/// `review-topics` is the notify surface for direct agent topic creation; it
/// shows live topics by default and hides withdrawn ones unless `--all`.
#[test]
fn review_topics_defaults_to_live_and_all_includes_withdrawn() {
    let cfg = temp_trunk();

    // Two agent topics land directly (topic-create is not gated).
    for id in ["live-topic", "dead-topic"] {
        let (code, _, err) = run(&cfg, &["--trunk", "t1", "--author", "agent", "topic", id], None);
        assert_eq!(code, 0, "agent topic-create should land directly: {err}");
    }

    // Withdraw dead-topic via its topic-create event hash.
    let (_, log_out, _) = run(&cfg, &["--trunk", "t1", "log", "--full"], None);
    let dead_hash = log_out
        .lines()
        .find(|l| l.contains("topic-create") && l.contains("dead-topic"))
        .and_then(|l| l.split_whitespace().nth(3))
        .expect("dead-topic's topic-create event")
        .to_string();
    let (code, _, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "human", "withdraw", &dead_hash, "--reason", "replaced"],
        None,
    );
    assert_eq!(code, 0, "withdraw failed: {err}");

    // Default: live only.
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "review-topics"], None);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("live-topic"), "default should show the live topic: {out}");
    assert!(!out.contains("dead-topic"), "default should hide the withdrawn topic: {out}");

    // --all: both.
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "review-topics", "--all"], None);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("live-topic"), "{out}");
    assert!(out.contains("dead-topic"), "--all should include withdrawn: {out}");

    // --json honours the same default.
    let (code, out, _) = run(&cfg, &["--trunk", "t1", "review-topics", "--json"], None);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let ids: Vec<&str> = v["topics"].as_array().unwrap().iter().filter_map(|t| t["id"].as_str()).collect();
    assert_eq!(ids, vec!["live-topic"]);
    // The TUI withdraws by the topic-create event hash, so the JSON must carry it.
    assert_eq!(v["topics"][0]["hash"].as_str().unwrap().len(), 64);
    assert_eq!(v["topics"][0]["members"].as_u64().unwrap(), 0);

    let (code, out, _) = run(&cfg, &["--trunk", "t1", "review-topics", "--all", "--json"], None);
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let ids: Vec<&str> = v["topics"].as_array().unwrap().iter().filter_map(|t| t["id"].as_str()).collect();
    assert_eq!(ids, vec!["live-topic", "dead-topic"]);

    // Withdraw the last live topic: the default view is now empty but there is
    // withdrawn history, so the message points at --all.
    let (_, log_out, _) = run(&cfg, &["--trunk", "t1", "log", "--full"], None);
    let live_hash = log_out
        .lines()
        .find(|l| l.contains("topic-create") && l.contains("live-topic"))
        .and_then(|l| l.split_whitespace().nth(3))
        .expect("live-topic's topic-create event")
        .to_string();
    let (code, _, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "withdraw", &live_hash, "--reason", "replaced"], None);
    assert_eq!(code, 0, "{err}");

    let (code, out, _) = run(&cfg, &["--trunk", "t1", "review-topics"], None);
    assert_eq!(code, 0);
    assert!(
        out.contains("use --all to include withdrawn"),
        "empty with withdrawn history should point at --all: {out}"
    );
}

/// A Trunk with no agent-created topics at all has nothing to surface: the
/// empty message must not point at `--all` (there is no withdrawn history).
#[test]
fn review_topics_empty_trunk_has_no_all_hint() {
    let cfg = temp_trunk();
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "review-topics"], None);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), "no agent-created topics", "{out}");
}