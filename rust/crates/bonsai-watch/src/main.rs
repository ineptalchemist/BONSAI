//! bonsai-watch: an event-driven mirror for tracked files (D96).
//!
//! A coarse, debounced trigger, not a mirror: on any filesystem event under a
//! watched root it runs the idempotent `refresh` (the exact library operation
//! the CLI shares), which re-reads the tracked set and mirrors only what
//! differs. One watcher per Trunk; single instance via flock; startup runs a
//! full refresh, then the loop.

use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::Duration;

use bonsai::ops::refresh;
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
    registry
        .get(trunk)
        .cloned()
        .ok_or_else(|| format!("no Trunk named {trunk:?}; run `climb` to list them"))
}

fn roots(trunk: &str) -> Result<Vec<PathBuf>, String> {
    let registry = TrunkRegistry::load(Some(default_config_path()))
        .map_err(|e| e.to_string())?;
    Ok(registry.roots_for(trunk).into_values().collect())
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
    let watch_roots = match roots(&trunk) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(70);
        }
    };

    // Startup: a full refresh catches changes made while the watcher was down.
    match refresh(&store, Some(&trunk)) {
        Ok(()) => eprintln!("startup refresh complete for {trunk:?}"),
        Err(e) => eprintln!("startup refresh error: {e}"),
    }

    let (tx, rx) = channel();
    let mut watcher = match notify::recommended_watcher(tx) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("cannot start watcher: {e}");
            std::process::exit(70);
        }
    };
    for root in &watch_roots {
        if let Err(e) = watcher.watch(root, RecursiveMode::Recursive) {
            eprintln!("cannot watch {}: {e}", root.display());
        }
    }
    eprintln!(
        "watching {} root(s) for {trunk:?} (debounce {debounce_ms} ms)",
        watch_roots.len()
    );

    // Debounce loop: on any event, wait for quiet, then refresh.
    let debounce = Duration::from_millis(debounce_ms);
    loop {
        if rx.recv().is_err() {
            break;
        }
        // Drain the burst of events for one save.
        while rx.recv_timeout(debounce).is_ok() {}
        match refresh(&store, Some(&trunk)) {
            Ok(()) => {}
            Err(e) => eprintln!("refresh error: {e}"),
        }
    }
}
