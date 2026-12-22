//! bonsai-watch: the Obsidian integration loop (ingest + mirror).
//!
//! A coarse, debounced trigger, not a mirror: on any filesystem event under a
//! watched root (or the store itself) it runs the idempotent `watch_pass` —
//! the exact library op sequence the CLI shares: select (frontmatter opt-in +
//! folder rules), track new selections, refresh drifted sources, export the
//! read-only mirror. One watcher per Trunk; single instance via flock; startup
//! runs a full pass, then the loop. Everything runs as the `system` actor.

use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::Duration;

use bonsai::ops::watch_pass;
use bonsai::{default_config_path, TrunkRegistry};
use fs2::FileExt;
use notify::{RecursiveMode, Watcher};

fn lock_path(canonical: &str) -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("bonsai-watch-{canonical}.lock"))
}

/// The single-instance lock path for a requested Trunk name. Aliases resolve
/// to the canonical name so `--trunk old` and `--trunk new` share one lock.
fn lock_path_for(registry: &TrunkRegistry, trunk: &str) -> PathBuf {
    lock_path(registry.resolve_name(trunk))
}

/// Resolve a Trunk's store path from an already-loaded registry. Split out so
/// the error paths are unit-testable without touching `XDG_CONFIG_HOME`.
fn store_path_with(registry: &TrunkRegistry, trunk: &str) -> Result<PathBuf, String> {
    let path = registry
        .get_resolved(trunk)
        .cloned()
        .ok_or_else(|| format!("no Trunk named {trunk:?}; run `bonsai climb` to list them"))?;
    if !path.is_dir() {
        return Err(format!(
            "Trunk {trunk:?} points at a missing directory: {}",
            path.display()
        ));
    }
    Ok(path)
}

/// Roots to watch for vault events: the trunk's configured watch rules, or —
/// when no rules are set — the legacy source roots (refresh-only behavior).
fn vault_roots(registry: &TrunkRegistry, trunk: &str) -> Vec<PathBuf> {
    let rules = registry.watch_for(trunk);
    if rules.is_empty() {
        registry.roots_for(trunk).into_values().collect()
    } else {
        rules.into_iter().map(|r| r.path).collect()
    }
}

fn run_pass(store: &std::path::Path, trunk: &str) {
    // The registry is re-read each pass: watch/mirror config edits take hold
    // without a restart (the notify root set still needs one; the 15-minute
    // reconcile covers new roots until then).
    let registry = match TrunkRegistry::load(None) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[{trunk}] registry error: {e}");
            return;
        }
    };
    match watch_pass(store, trunk, &registry) {
        Ok(lines) => {
            for line in lines {
                eprintln!("[{trunk}] {line}");
            }
        }
        Err(e) => eprintln!("[{trunk}] pass error: {e}"),
    }
}

/// Parse the CLI flags. Kept pure so the usage rules are testable without
/// spawning the loop: an unknown flag is ignored, a missing or unparsable
/// `--debounce` value falls back to 300 ms.
fn parse_args<I: Iterator<Item = String>>(args: I) -> (Option<String>, u64) {
    let mut args = args;
    let mut trunk = None;
    let mut debounce_ms = 300u64;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--trunk" => trunk = args.next(),
            "--debounce" => {
                debounce_ms = args.next().and_then(|s| s.parse().ok()).unwrap_or(300);
            }
            _ => {}
        }
    }
    (trunk, debounce_ms)
}

fn main() {
    let (trunk, debounce_ms) = parse_args(std::env::args().skip(1));
    let Some(trunk) = trunk else {
        eprintln!("usage: bonsai-watch --trunk <name> [--debounce <ms>]");
        std::process::exit(2);
    };

    // Single instance: key the lock by the canonical Trunk name so an alias
    // and its target cannot start two watchers against one store.
    let registry = match TrunkRegistry::load(Some(default_config_path())) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(70);
        }
    };
    let canonical = registry.resolve_name(&trunk).to_string();
    let lock = match std::fs::File::create(lock_path_for(&registry, &trunk)) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cannot open lock: {e}");
            std::process::exit(70);
        }
    };
    if lock.try_lock_exclusive().is_err() {
        eprintln!("another bonsai-watch is already watching {canonical:?}");
        std::process::exit(1);
    }

    let store = match store_path_with(&registry, &trunk) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(70);
        }
    };
    let roots = vault_roots(&registry, &trunk);
    let mirroring = registry.mirror_for(&trunk).is_some();

    // Startup: a full pass catches changes made while the watcher was down.
    run_pass(&store, &trunk);

    let (tx, rx) = channel();
    let mut watcher = match notify::recommended_watcher(tx) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("cannot start watcher: {e}");
            std::process::exit(70);
        }
    };
    for root in &roots {
        if let Err(e) = watcher.watch(root, RecursiveMode::Recursive) {
            eprintln!("cannot watch {}: {e}", root.display());
        }
    }
    // The store itself is a trigger too: MCP/CLI writes there should refresh
    // the mirror even when the vault is quiet. The pass is idempotent, so our
    // own writes (blobs, db) just settle into a no-op pass.
    if mirroring {
        if let Err(e) = watcher.watch(&store, RecursiveMode::Recursive) {
            eprintln!("cannot watch {}: {e}", store.display());
        }
    }
    eprintln!(
        "watching {} vault root(s){} for {trunk:?} (debounce {debounce_ms} ms)",
        roots.len(),
        if mirroring { " + store" } else { "" },
    );

    // Debounce loop: on any event, wait for quiet, then run the pass; a
    // periodic reconcile is the backstop for missed events and root changes.
    let debounce = Duration::from_millis(debounce_ms);
    let reconcile = Duration::from_secs(15 * 60);
    loop {
        match rx.recv() {
            Ok(_) => {
                // Drain the burst of events for one pass.
                while rx.recv_timeout(debounce).is_ok() {}
                run_pass(&store, &trunk);
            }
            Err(_) => {
                // The backend died (e.g. inotify limit) — exit non-zero so
                // systemd's Restart=on-failure re-runs us.
                eprintln!("watcher backend stopped unexpectedly");
                std::process::exit(70);
            }
        }
        // Periodic reconcile backstop (also catches changes made while the
        // event channel was quiet).
        match rx.recv_timeout(reconcile) {
            Ok(_) => {
                while rx.recv_timeout(debounce).is_ok() {}
                run_pass(&store, &trunk);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                run_pass(&store, &trunk);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!("watcher backend stopped unexpectedly");
                std::process::exit(70);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn temp_dir(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("bonsai-watch-unit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn registry_with(stores: &[(&str, &Path)]) -> TrunkRegistry {
        let base = temp_dir(&format!("registry-{}", stores.len()));
        let path = base.join("trunks.json");
        let mut trunks = serde_json::Map::new();
        for (name, dir) in stores {
            trunks.insert(
                name.to_string(),
                serde_json::json!(dir.display().to_string()),
            );
        }
        let json = serde_json::json!({ "current": "t1", "trunks": trunks });
        std::fs::write(&path, json.to_string()).unwrap();
        TrunkRegistry::load(Some(path)).unwrap()
    }

    #[test]
    fn parse_args_reads_trunk_and_debounce() {
        let args = vec![
            "--trunk".to_string(),
            "t1".to_string(),
            "--debounce".to_string(),
            "50".to_string(),
        ];
        let (trunk, debounce) = parse_args(args.into_iter());
        assert_eq!(trunk.as_deref(), Some("t1"));
        assert_eq!(debounce, 50);
    }

    #[test]
    fn parse_args_defaults_and_ignores_junk() {
        let (trunk, debounce) = parse_args(std::iter::empty::<String>());
        assert_eq!(trunk, None);
        assert_eq!(debounce, 300);

        // A flag whose value is missing (or unparsable) falls back to 300.
        let (trunk, debounce) = parse_args(vec!["--debounce".to_string()].into_iter());
        assert_eq!(trunk, None);
        assert_eq!(debounce, 300);
        let (_, debounce) =
            parse_args(vec!["--debounce".to_string(), "nope".to_string()].into_iter());
        assert_eq!(debounce, 300);

        // Unknown flags are ignored; the trunk after one is still found.
        let (trunk, _) = parse_args(
            vec![
                "--verbose".to_string(),
                "--trunk".to_string(),
                "t2".to_string(),
            ]
            .into_iter(),
        );
        assert_eq!(trunk.as_deref(), Some("t2"));
    }

    #[test]
    fn lock_path_follows_alias_to_canonical_trunk() {
        let base = temp_dir("lock-alias");
        let store = base.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let mut registry = registry_with(&[("new", &store)]);
        registry
            .aliases
            .insert("old".to_string(), "new".to_string());
        assert_eq!(
            lock_path_for(&registry, "old"),
            lock_path_for(&registry, "new"),
            "an alias and its target share one single-instance lock"
        );
        assert_eq!(lock_path_for(&registry, "old"), lock_path("new"));
        assert_ne!(lock_path_for(&registry, "old"), lock_path("other"));
    }

    #[test]
    fn store_path_reports_missing_trunk_and_directory() {
        let base = temp_dir("store-path");
        let good = base.join("good");
        std::fs::create_dir_all(&good).unwrap();
        let missing = base.join("missing"); // deliberately not created
        let registry = registry_with(&[("t1", &missing), ("t2", &good)]);

        let err = store_path_with(&registry, "nope").unwrap_err();
        assert!(err.contains("no Trunk named"), "{err}");
        let err = store_path_with(&registry, "t1").unwrap_err();
        assert!(err.contains("missing directory"), "{err}");
        assert_eq!(store_path_with(&registry, "t2").unwrap(), good);
    }
}
