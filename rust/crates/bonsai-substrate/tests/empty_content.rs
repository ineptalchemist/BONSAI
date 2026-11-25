//! Empty artifacts and beliefs must be refused at the gate: a zero-length
//! note or claim is not a document or a falsifiable claim, and letting it in
//! pollutes the record with `e3b0c442…` empty blobs.

use std::path::PathBuf;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::RejectReason;
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::json;

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-empty-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

#[test]
fn empty_artifact_and_belief_are_rejected() {
    let work = temp_store("empty-content");
    let cas = Cas::local(work.join("cas"));
    let mut log = Log::new(work.join("log.db"), cas.clone());

    let empty = cas.put(b"");

    let r = log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": empty, "size": 0}}),
        "human",
    );
    match r {
        AppendResult::Reject(rj) => assert_eq!(rj.reason, RejectReason::ContentEmpty),
        AppendResult::Accept(_) => panic!("empty artifact must be rejected"),
    }

    let r = log.append(
        &json!({"type": "belief-added", "payload": {"sha256": empty}}),
        "human",
    );
    match r {
        AppendResult::Reject(rj) => assert_eq!(rj.reason, RejectReason::ContentEmpty),
        AppendResult::Accept(_) => panic!("empty belief must be rejected"),
    }

    // A non-empty control still lands.
    let real = cas.put(b"real content");
    let r = log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": real, "size": 12}}),
        "human",
    );
    assert!(matches!(r, AppendResult::Accept(_)), "non-empty artifact should be accepted");
}
