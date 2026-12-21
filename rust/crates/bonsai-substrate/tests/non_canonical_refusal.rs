//! Refusals for payloads containing non-canonicalizable numbers (overflow
//! literals such as `1e999`) must be recorded without panicking. The embedded
//! `event` copy replaces only those numbers with a deterministic marker object
//! that preserves the literal text; ordinary refusals stay byte-for-byte.

use std::path::PathBuf;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::{EventType, RejectReason};
use bonsai_substrate::identity::canonical_json;
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::{json, Value};

const MARKER: &str = "$nonCanonicalizableNumber";

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "bonsai-rs-non-canonical-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

fn open(name: &str) -> Log {
    let work = temp_store(name);
    let cas = Cas::local(work.join("cas"));
    Log::new(work.join("log.db"), cas)
}

fn overflow_literal() -> String {
    let n: Value = serde_json::from_str("1e999").expect("parse overflow literal");
    let Value::Number(n) = n else {
        panic!("1e999 must parse as a number");
    };
    assert!(n.as_f64().is_none(), "1e999 must not fit in f64");
    n.to_string()
}

fn refusal_payload(log: &Log, proposal: &str) -> Value {
    let event = log
        .get_by_hash(proposal)
        .expect("the refusal proposal is in the log");
    assert_eq!(event.event_type, EventType::RejectedClaim);
    assert_eq!(event.author, "root");
    event.payload
}

fn assert_rejected(
    log: &mut Log,
    event: &Value,
    author: &str,
) -> (bonsai_substrate::log::Reject, Value) {
    let before = log.events().len();
    let expected = log.preflight(event, author).expect("preflight must reject");
    assert_eq!(
        log.events().len(),
        before,
        "preflight must not write an event"
    );
    assert_eq!(expected.proposal, None);
    let result = log.append(event, author);
    let AppendResult::Reject(rej) = result else {
        panic!("append must reject the non-canonicalizable event");
    };
    assert_eq!(rej.reason, expected.reason, "reason parity");
    assert_eq!(rej.detail, expected.detail, "detail parity");
    let proposal = rej.proposal.clone().expect("refusal recorded a proposal");
    assert_eq!(proposal.len(), 64);

    let events = log.events();
    assert_eq!(events.len(), before + 1, "exactly one refusal event");
    assert!(log.verify(), "chain must verify");
    for (i, e) in events.iter().enumerate() {
        assert_eq!(e.seq, i as u64 + 1, "seq must stay contiguous");
    }

    let payload = refusal_payload(log, &proposal);
    assert_eq!(payload.as_object().unwrap().len(), 3);
    assert_eq!(payload["author"], json!(author));
    assert_eq!(payload["reason"], json!(rej.reason.as_str()));
    (rej, payload)
}

#[test]
fn top_level_non_canonical_number_is_recorded_totally() {
    let mut log = open("top-level");
    let literal = overflow_literal();
    let event: Value = serde_json::from_str("1e999").unwrap();

    let (rej, payload) = assert_rejected(&mut log, &event, "human");
    assert_eq!(rej.reason, RejectReason::InvalidPayload);
    assert_eq!(
        payload["event"],
        json!({ MARKER: literal.clone() }),
        "the attempted top-level literal is preserved under the marker"
    );

    // The caller's value is not mutated.
    assert!(event.as_f64().is_none());
    assert_eq!(event.to_string(), literal);
}

#[test]
fn nested_non_canonical_numbers_fall_back_to_marker_and_match_preflight() {
    let mut log = open("nested");
    let literal = overflow_literal();
    // belief-added validates the digest and tolerates nested extra fields, so
    // this reaches validate_write's canonicalizability check cleanly.
    let event: Value = serde_json::from_str(
        r#"{
            "type": "belief-added",
            "payload": {
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                "nested": [1, {"x": 1e999}, [true, -1e999]]
            }
        }"#,
    )
    .unwrap();
    let before = log.events().len();
    let expected = log.preflight(&event, "human").expect("preflight rejects");
    assert_eq!(log.events().len(), before);
    assert_eq!(expected.reason, RejectReason::InvalidPayload);
    assert_eq!(
        expected.detail.as_deref(),
        Some("payload is not JSON-serializable: non-finite float")
    );

    let result = log.append(&event, "human");
    let AppendResult::Reject(rej) = result else {
        panic!("append must reject");
    };
    assert_eq!(rej.reason, expected.reason);
    assert_eq!(rej.detail, expected.detail);
    let proposal = rej.proposal.expect("proposal created");
    let payload = refusal_payload(&log, &proposal);

    let embedded = &payload["event"];
    assert_eq!(embedded["payload"]["sha256"], event["payload"]["sha256"]);
    assert_eq!(embedded["payload"]["nested"][0], json!(1));
    assert_eq!(
        embedded["payload"]["nested"][1]["x"],
        json!({ MARKER: literal.clone() })
    );
    assert_eq!(embedded["payload"]["nested"][2][0], json!(true));
    assert_eq!(
        embedded["payload"]["nested"][2][1],
        json!({ MARKER: format!("-{literal}") })
    );
    assert!(log.verify());
    assert_eq!(log.events().len(), before + 1);
    // Stored refusal payload is itself canonicalizable.
    assert!(canonical_json(&payload).is_ok());
}

#[test]
fn fact_value_overflow_refusal_is_recorded_without_panic() {
    let mut log = open("fact-value");
    let literal = overflow_literal();
    let event: Value = serde_json::from_str(
        r#"{"type":"fact-added","payload":{"claim":"test.overflow","kind":"name","value":1e999}}"#,
    )
    .unwrap();

    let (rej, payload) = assert_rejected(&mut log, &event, "human");
    assert_eq!(rej.reason, RejectReason::InvalidPayload);
    assert_eq!(
        payload["event"]["payload"]["value"],
        json!({ MARKER: literal })
    );
    assert_eq!(payload["event"]["payload"]["claim"], json!("test.overflow"));
}

#[test]
fn unknown_type_with_non_canonical_number_is_total() {
    let mut log = open("unknown-type");
    let literal = overflow_literal();
    let event: Value = serde_json::from_str(r#"{"type":1e999,"payload":{}}"#).unwrap();

    let (rej, payload) = assert_rejected(&mut log, &event, "human");
    assert_eq!(rej.reason, RejectReason::UnknownType);
    assert_eq!(
        rej.detail.as_deref(),
        Some(format!("unknown event type: {literal}").as_str())
    );
    assert_eq!(payload["event"]["type"], json!({ MARKER: literal }));
}

#[test]
fn ordinary_refusal_payload_is_byte_for_byte_unchanged() {
    let mut log = open("ordinary");
    let event = json!({
        "type": "fact-added",
        "payload": {"claim": "test.claim", "kind": "value", "value": "x"}
    });

    let before = log.events().len();
    let result = log.append(&event, "human");
    let AppendResult::Reject(rej) = result else {
        panic!("expected refusal");
    };
    assert_eq!(rej.reason, RejectReason::FactValueRequiresCites);
    let proposal = rej.proposal.expect("proposal recorded");
    let payload = refusal_payload(&log, &proposal);
    assert_eq!(
        payload,
        json!({
            "event": event,
            "author": "human",
            "reason": RejectReason::FactValueRequiresCites.as_str(),
        })
    );
    assert!(!payload.to_string().contains(MARKER));
    assert!(log.verify());
    assert_eq!(log.events().len(), before + 1);
}
