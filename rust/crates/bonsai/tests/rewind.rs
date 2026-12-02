//! End-to-end CLI tests for refresh rollback/fork detection and `rewind`.
//! Each test uses an isolated Trunk + vault via a temp `XDG_CONFIG_HOME`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp_env() -> (PathBuf, PathBuf) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!(
        "bonsai-rewind-test-{}-{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&base);
    let store = base.join("store");
    let cfg = base.join("cfg");
    let vault = base.join("vault");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(cfg.join("bonsai")).unwrap();
    fs::create_dir_all(&vault).unwrap();
    let registry = serde_json::json!({
        "current": "t1",
        "trunks": { "t1": store.display().to_string() },
        "roots": { "t1": { "vault": vault.display().to_string() } },
    });
    fs::write(cfg.join("bonsai").join("trunks.json"), registry.to_string()).unwrap();
    (cfg, vault)
}

fn run(cfg: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_bonsai"))
        .env("XDG_CONFIG_HOME", cfg)
        .env_remove("BONSAI_ROOT")
        .env_remove("BONSAI_TRUNK")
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

fn current_versions(cfg: &Path) -> Vec<(String, u64)> {
    let (code, out, err) = run(cfg, &["--trunk", "t1", "fold", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("fold json");
    let mut list: Vec<(String, u64)> = v["artifacts"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, a)| a["current"].as_bool().unwrap_or(false))
        .map(|(d, a)| (d.clone(), a["seq"].as_u64().unwrap()))
        .collect();
    list.sort_by_key(|(_, seq)| *seq);
    list
}

#[test]
fn refresh_detects_rollback_and_fork_and_rewind_records_them() {
    let (cfg, vault) = temp_env();
    let file = vault.join("x.md");

    // Ingest v1 (tracked), then advance to v2.
    fs::write(&file, b"version one").unwrap();
    let (code, out, err) = run(
        &cfg,
        &["--trunk", "t1", "--author", "human", "track", file.to_str().unwrap()],
    );
    assert_eq!(code, 0, "{out}{err}");
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "refresh"]);
    assert_eq!(code, 0, "{out}{err}");
    let v1 = current_versions(&cfg);
    assert_eq!(v1.len(), 1, "{v1:?}");
    let v1_digest = v1[0].0.clone();

    fs::write(&file, b"version two").unwrap();
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "refresh"]);
    assert_eq!(code, 0, "{out}{err}");
    let v2 = current_versions(&cfg);
    assert_eq!(v2.len(), 1, "{v2:?}");
    assert_ne!(v2[0].0, v1_digest);

    // Revert the file: refresh reports a rollback and commits nothing.
    fs::write(&file, b"version one").unwrap();
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "refresh"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("rollback"), "{out}");
    let unchanged = current_versions(&cfg);
    assert_eq!(unchanged.len(), 1);
    assert_eq!(unchanged[0].0, v2[0].0, "a refused rollback must not move the head");

    // rewind records it: the older version is current again.
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "rewind", "vault/x.md"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("rewound"), "{out}");
    let rewound = current_versions(&cfg);
    assert_eq!(rewound.len(), 1);
    assert_eq!(rewound[0].0, v1_digest);

    // The file and the store agree again.
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "refresh"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("0 refreshed"), "{out}");

    // Fork: a no-supersede arrival of v3 leaves two live versions.
    fs::write(&file, b"version three").unwrap();
    let (code, out, err) = run(
        &cfg,
        &[
            "--trunk", "t1", "--author", "human", "arrive",
            file.to_str().unwrap(), "--uri", "vault/x.md", "--no-supersede",
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    // Point the file back at v1: refresh sees a fork and a rollback.
    fs::write(&file, b"version one").unwrap();
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "refresh"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("fork"), "{out}");
    assert!(out.contains("rollback"), "{out}");

    // rewind heals the fork: exactly one current version, the file's.
    let (code, out, err) = run(&cfg, &["--trunk", "t1", "--author", "human", "rewind", "vault/x.md"]);
    assert_eq!(code, 0, "{out}{err}");
    let healed = current_versions(&cfg);
    assert_eq!(healed.len(), 1, "{healed:?}");
    assert_eq!(healed[0].0, v1_digest);
}
