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

fn lock_path(trunk: &str) -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("bonsai-watch-{trunk}.lock"))
}

fn store_path(trunk: &str) -> Result<PathBuf, String> {
    let registry = TrunkRegistry::load(Some(default_config_path()))
        .map_err(|e| e.to_string())?;
    let path = registry
        .get(trunk)
        .cloned()
        .ok_or_else(|| format!("no Trunk named {trunk:?}; run `bonsai climb` to list them"))?;
    if !path.is_dir() {
        return Err(format!("Trunk {trunk:?} points at a missing directory: {}", path.display()));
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

fn main() {
    let mut args = std::env::args().skip(1);
    let mut trunk = None;
    let mut debounce_ms = 300u64;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--trunk" => trunk = args.next(),
            "--debounce" => {
                debounce_ms = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(300);
            }
            _ => {}
        }
    }
    let Some(trunk) = trunk else {
        eprintln!("usage: bonsai-watch --trunk <name> [--debounce <ms>]");
        std::process::exit(2);
    };

    // Single instance.
    let lock = match std::fs::File::create(lock_path(&trunk)) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cannot open lock: {e}");
            std::process::exit(70);
        }
    };
    if lock.try_lock_exclusive().is_err() {
        eprintln!("another bonsai-watch is already watching {trunk:?}");
        std::process::exit(1);
    }

    let store = match store_path(&trunk) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(70);
        }
    };
    let registry = match TrunkRegistry::load(Some(default_config_path())) {
        Ok(r) => r,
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
