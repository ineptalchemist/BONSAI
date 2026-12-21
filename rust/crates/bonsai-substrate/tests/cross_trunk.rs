//! Cross-Trunk pointers (slice 1): schema validation and the single-Trunk gate.
//!
//! A pointer may carry an optional valid `trunk` naming another Trunk. The
//! gate validates the shape and the local subject claim, but never resolves a
//! foreign target against local artifacts/CAS/ledger.

use std::path::PathBuf;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::{validate_event, RejectReason};
use bonsai_substrate::identity::Span;
use bonsai_substrate::log::{AppendResult, Log, Reject};
use serde_json::{json, Value};

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "bonsai-rs-cross-trunk-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

fn hash(ch: char) -> String {
    ch.to_string().repeat(64)
}

fn local_ptr(hash: &str) -> Value {
    json!({"hash": hash, "offset": 0, "length": 4})
}

fn foreign_ptr(hash: &str, trunk: &str) -> Value {
    json!({"hash": hash, "offset": 0, "length": 4, "trunk": trunk})
}

fn assert_valid(type_: &str, payload: &Value) {
    let errors = validate_event(type_, payload);
    assert!(errors.is_empty(), "{type_} should validate: {errors:?}");
}

fn assert_invalid(type_: &str, payload: &Value) {
    let errors = validate_event(type_, payload);
    assert!(
        !errors.is_empty(),
        "{type_} payload should be rejected: {payload}"
    );
}

fn accept(result: AppendResult) -> String {
    match result {
        AppendResult::Accept(a) => a.event.hash,
        AppendResult::Reject(r) => panic!("expected accept, got {:?}: {:?}", r.reason, r.detail),
    }
}

fn reject(result: AppendResult) -> Reject {
    match result {
        AppendResult::Accept(a) => panic!("expected reject, got accept {:?}", a.event.seq),
        AppendResult::Reject(r) => r,
    }
}

#[test]
fn pointer_validation_matrix_link_and_cites() {
    let h = hash('a');
    let claim = hash('b');

    // Link target: local 3-key accepted, valid 4-key accepted.
    let link = |target: Value| json!({"claim": claim, "relation": "supports", "target": target});
    assert_valid("link", &link(local_ptr(&h)));
    assert_valid("link", &link(foreign_ptr(&h, "other")));
    assert_valid("link", &link(foreign_ptr(&h, "my.trunk-1")));

    // Rejections: null/empty/invalid/non-string trunk, extra keys, missing keys.
    let malformed = [
        json!({"hash": h, "offset": 0, "length": 4, "trunk": null}),
        json!({"hash": h, "offset": 0, "length": 4, "trunk": ""}),
        json!({"hash": h, "offset": 0, "length": 4, "trunk": "bad/name"}),
        json!({"hash": h, "offset": 0, "length": 4, "trunk": "-bad"}),
        json!({"hash": h, "offset": 0, "length": 4, "trunk": 7}),
        json!({"hash": h, "offset": 0, "length": 4, "extra": 1}),
        json!({"hash": h, "offset": 0, "length": 4, "trunk": "other", "extra": 1}),
        json!({"hash": h, "offset": 0, "trunk": "other"}),
        json!({"hash": h, "offset": -1, "length": 4, "trunk": "other"}),
    ];
    for target in &malformed {
        assert_invalid("link", &link(target.clone()));
    }

    // Fact cites share the exact same pointer rules.
    let fact =
        |cites: Value| json!({"claim": "cross.trunk", "kind": "value", "value": 1, "cites": cites});
    assert_valid("fact-added", &fact(json!([local_ptr(&h)])));
    assert_valid("fact-replaced", &fact(json!([foreign_ptr(&h, "other")])));
    for target in &malformed {
        assert_invalid("fact-added", &fact(json!([target.clone()])));
        assert_invalid("fact-replaced", &fact(json!([target.clone()])));
    }
}

#[test]
fn span_pointer_round_trip() {
    let h = hash('a');

    // Local span: byte-identical 3-key pointer with no trunk key.
    let local = Span::new(h.clone(), 3, 7).unwrap();
    assert_eq!(local.trunk, None);
    let pointer = local.to_pointer();
    let obj = pointer.as_object().unwrap();
    assert_eq!(obj.len(), 3);
    assert!(!obj.contains_key("trunk"));
    assert_eq!(
        serde_json::to_string(&pointer).unwrap(),
        format!("{{\"hash\":\"{h}\",\"offset\":3,\"length\":7}}")
    );
    assert_eq!(Span::from_pointer(&pointer), Some(local));

    // Foreign span: 3 keys plus trunk, preserved on round-trip.
    let foreign = Span::foreign(h.clone(), 3, 7, "other".to_string()).unwrap();
    assert_eq!(foreign.trunk.as_deref(), Some("other"));
    let pointer = foreign.to_pointer();
    let obj = pointer.as_object().unwrap();
    assert_eq!(obj.len(), 4);
    assert_eq!(obj.get("trunk"), Some(&json!("other")));
    assert_eq!(Span::from_pointer(&pointer), Some(foreign));

    // Malformed pointers are rejected.
    for bad in [
        json!({"hash": h, "offset": 3, "length": 7, "trunk": null}),
        json!({"hash": h, "offset": 3, "length": 7, "trunk": ""}),
        json!({"hash": h, "offset": 3, "length": 7, "trunk": "bad/name"}),
        json!({"hash": h, "offset": 3, "length": 7, "trunk": "-bad"}),
        json!({"hash": h, "offset": 3, "length": 7, "trunk": 5}),
        json!({"hash": h, "offset": 3, "length": 7, "extra": 1}),
        json!({"hash": h, "offset": 3, "length": 7, "trunk": "other", "extra": 1}),
        json!({"hash": h, "offset": 3, "trunk": "other"}),
        json!("not-an-object"),
    ] {
        assert_eq!(Span::from_pointer(&bad), None, "should reject {bad}");
    }

    // The foreign constructor validates the Trunk name too.
    assert!(Span::foreign(h.clone(), 0, 1, String::new()).is_err());
    assert!(Span::foreign(h, 0, 1, "bad/name".to_string()).is_err());
}

#[test]
fn gate_accepts_foreign_pointers_without_local_targets() {
    let work = temp_store("gate-foreign");
    let cas = Cas::local(work.join("cas"));
    let mut log = Log::new(work.join("log.db"), cas.clone());

    // A local belief to act as a link subject.
    let belief_digest = cas.put(b"local belief");
    accept(log.append(
        &json!({
            "type": "belief-added",
            "payload": {"sha256": belief_digest},
        }),
        "human",
    ));

    // A link and a fact whose targets live only in another Trunk: neither hash
    // is in the local CAS/ledger, and the span is even out of local bounds.
    let foreign_hash = hash('c');
    let foreign_target = json!({
        "hash": foreign_hash,
        "offset": 9999,
        "length": 9999,
        "trunk": "other",
    });
    accept(log.append(
        &json!({
            "type": "link",
            "payload": {
                "claim": belief_digest,
                "target": foreign_target,
                "relation": "supports",
            },
        }),
        "human",
    ));
    accept(log.append(
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "foreign.cite",
                "kind": "value",
                "value": 1,
                "cites": [{
                    "hash": hash('d'),
                    "offset": 0,
                    "length": 4,
                    "trunk": "other",
                }],
            },
        }),
        "human",
    ));

    // The local subject claim must still resolve, even for a foreign target.
    let r = reject(log.append(
        &json!({
            "type": "link",
            "payload": {
                "claim": hash('e'),
                "target": foreign_target,
                "relation": "supports",
            },
        }),
        "human",
    ));
    assert_eq!(r.reason, RejectReason::ClaimUnresolvable);

    // Local dangling pointers are still refused as before.
    let r = reject(log.append(
        &json!({
            "type": "link",
            "payload": {
                "claim": belief_digest,
                "target": local_ptr(&hash('f')),
                "relation": "supports",
            },
        }),
        "human",
    ));
    assert_eq!(r.reason, RejectReason::TargetUnresolvable);
    let r = reject(log.append(
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "local.dangling",
                "kind": "value",
                "value": 1,
                "cites": [local_ptr(&hash('f'))],
            },
        }),
        "human",
    ));
    assert_eq!(r.reason, RejectReason::CitesUnresolvable);

    // Local stale pointers are still refused, while the same digest named in
    // another Trunk is accepted (the gate never resolves it locally).
    let old = cas.put(b"version one");
    accept(log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": old}}),
        "human",
    ));
    let new = cas.put(b"version two");
    accept(log.append(
        &json!({
            "type": "artifact-arrived",
            "payload": {"sha256": new, "supersedes": old},
        }),
        "human",
    ));

    let r = reject(log.append(
        &json!({
            "type": "link",
            "payload": {
                "claim": belief_digest,
                "target": local_ptr(&old),
                "relation": "supports",
            },
        }),
        "human",
    ));
    assert_eq!(r.reason, RejectReason::CiteTargetStale);
    let r = reject(log.append(
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "local.stale",
                "kind": "value",
                "value": 1,
                "cites": [local_ptr(&old)],
            },
        }),
        "human",
    ));
    assert_eq!(r.reason, RejectReason::CiteTargetStale);

    accept(log.append(
        &json!({
            "type": "link",
            "payload": {
                "claim": belief_digest,
                "target": foreign_ptr(&old, "other"),
                "relation": "supports",
            },
        }),
        "human",
    ));
    accept(log.append(
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "foreign.stale.digest",
                "kind": "value",
                "value": 1,
                "cites": [foreign_ptr(&old, "other")],
            },
        }),
        "human",
    ));
}
