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

#[test]
fn concurrent_approvals_of_same_proposal_only_accept_once() {
    const APPROVERS: usize = 4;

    let work = temp_store("exclusive-gate");
    let cas = Cas::local(work.join("cas"));
    let db = work.join("log.db");

    // Agent proposes a belief; default policy (`suggestions`) queues it as a proposal.
    let mut setup = Log::new(&db, cas.clone());
    let digest = cas.put(b"agent claim");
    let event = json!({"type": "belief-added", "payload": {"sha256": digest}});
    let proposal = match setup.append(&event, "agent") {
        AppendResult::Reject(r) => r.proposal.expect("proposal hash recorded"),
        AppendResult::Accept(_) => panic!("agent belief-added should require approval"),
    };
    let accepted_event = match setup.append(&event, "human") {
        AppendResult::Accept(a) => a.event.hash,
        AppendResult::Reject(r) => panic!("human replay should be accepted: {:?}", r.reason),
    };

    let barrier = Arc::new(Barrier::new(APPROVERS));
    let handles: Vec<_> = (0..APPROVERS)
        .map(|_| {
            let cas = cas.clone();
            let db = db.clone();
            let proposal = proposal.clone();
            let accepted_event = accepted_event.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let mut log = Log::new(&db, cas);
                barrier.wait();
                match log.append(
                    &json!({
                        "type": "approval",
                        "payload": {"proposal": proposal, "event": accepted_event},
                    }),
                    "human",
                ) {
                    AppendResult::Accept(_) => true,
                    AppendResult::Reject(_) => false,
                }
            })
        })
        .collect();

    let accepted: usize = handles
        .into_iter()
        .map(|h| if h.join().expect("approver thread panicked") { 1 } else { 0 })
        .sum();
    assert_eq!(accepted, 1, "exactly one concurrent approver may win the gate");

    let reader = Log::open_readonly(&db, Cas::local(work.join("cas")))
        .expect("open store read-only");
    assert!(reader.verify(), "hash chain must remain valid");
}

#[cfg(unix)]
#[test]
fn setgid_shared_store_keeps_group_permissions() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let parent = temp_store("setgid-shared");
    if let Err(e) = std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o2770)) {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            // Unprivileged single-UID sandboxes (like nixbld) cannot set S_ISGID
            // when the temp dir's GID is not in the caller's group list.
            return;
        }
        panic!("set setgid on parent: {e}");
    }

    let store = parent.join("work");
    let cas = Cas::local(store.join("cas"));
    let db = store.join("log.db");
    let mut log = Log::new(&db, cas.clone());

    let digest = cas.put(b"shared blob");
    let result = log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": digest, "size": 11}}),
        "human",
    );
    assert!(matches!(result, AppendResult::Accept(_)));

    for dir in [&store, &store.join("cas"), &store.join("cas").join(&digest[..2])] {
        let mode = std::fs::metadata(dir).expect("dir metadata").mode() & 0o7777;
        assert_eq!(mode & 0o2770, 0o2770, "expected setgid + group rwx on {}, got {mode:o}", dir.display());
    }

    let blob = store.join("cas").join(&digest[..2]).join(&digest[2..]);
    for file in [&db, &store.join("log.db.head"), &store.join("log.db.lock"), &blob] {
        let mode = std::fs::metadata(file).expect("file metadata").mode() & 0o777;
        assert_eq!(mode & 0o660, 0o660, "expected group rw on {}, got {mode:o}", file.display());
    }
}
