//! Concurrent writers on one Trunk must not corrupt the hash chain.
//!
//! The log is a single append-only sequence: each event chains to the previous
//! one's hash and `seq` is the primary key. Without a cross-process write lock,
//! two writers that read the same head would both claim the next `seq`
//! (primary-key collision -> panic) or fork the chain. The substrate takes an
//! advisory `flock` on `<store>.lock` for the read-head -> INSERT -> anchor
//! sequence, so `N` writers interleave into one intact chain.

use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::json;

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-concurrency-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

#[test]
fn concurrent_writers_keep_one_intact_chain() {
    const WRITERS: usize = 4;
    const PER_WRITER: usize = 25;

    let work = temp_store("concurrent");
    let cas = Cas::local(work.join("cas"));
    let db = work.join("log.db");

    // A barrier so every writer starts appending at once, maximizing overlap.
    let barrier = Arc::new(Barrier::new(WRITERS));

    let handles: Vec<_> = (0..WRITERS)
        .map(|i| {
            let cas = cas.clone();
            let db = db.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let mut log = Log::new(&db, cas);
                barrier.wait();
                for j in 0..PER_WRITER {
                    let id = format!("t{i}-{j}");
                    let result = log.append(
                        &json!({"type": "topic-create", "payload": {"id": id}}),
                        "human",
                    );
                    assert!(
                        matches!(result, AppendResult::Accept(_)),
                        "topic {id} should be accepted"
                    );
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("a writer thread panicked");
    }

    // A fresh read-only handle must see one contiguous, verifiable chain.
    let reader = Log::open_readonly(&db, Cas::local(work.join("cas")))
        .expect("open store read-only");
    assert_eq!(
        reader.events().len(),
        WRITERS * PER_WRITER,
        "every accepted write must be on the chain"
    );
    assert!(
        reader.verify(),
        "the hash chain must be intact after concurrent writes"
    );
}
