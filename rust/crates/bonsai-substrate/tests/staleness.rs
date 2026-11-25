//! Regression: a long-lived `Log` (the MCP server's per-Trunk Contract) must
//! observe writes made by a second `Log` on the same Trunk (a CLI invocation).
//! The gate's in-memory caches (`topics`, `artifacts`, `beliefs`, …) were built
//! once at open and only updated on the process's own appends, so a CLI write
//! left them stale and the next write was wrongly rejected (`topic-missing`).
//! `sync_if_stale` re-reads the log before each write when the on-disk head has
//! moved.

use std::path::PathBuf;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::json;

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-staleness-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

#[test]
fn long_lived_log_observes_external_topic_writes() {
    let work = temp_store("external-topic");
    let cas = Cas::local(work.join("cas"));

    // A is the long-lived server; B is a separate process on the same Trunk.
    let mut a = Log::new(work.join("log.db"), cas.clone());
    let mut b = Log::new(work.join("log.db"), cas.clone());

    // The human (B) creates two topics that A has never seen.
    for id in ["foo", "bar"] {
        let r = b.append(&json!({"type": "topic-create", "payload": {"id": id}}), "human");
        assert!(matches!(r, AppendResult::Accept(_)), "topic {id} should be accepted");
    }

    // A's `topics` cache is now stale. Before the fix, this edge was rejected
    // with `topic-missing`; the write must re-sync and accept.
    let result = a.append(
        &json!({"type": "edge", "payload": {"from": "foo", "to": "bar", "relation": "subtopic"}}),
        "human",
    );
    match result {
        AppendResult::Accept(acc) => assert_eq!(acc.event.seq, 3),
        AppendResult::Reject(r) => panic!(
            "edge should be accepted after re-sync; got {}: {:?}",
            r.reason.as_str(),
            r.detail
        ),
    }
}
