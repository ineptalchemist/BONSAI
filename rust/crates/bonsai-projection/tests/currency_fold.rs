//! Fold-side currency (D101): `Artifact.current` must encode the same rule the
//! substrate gate enforces — live, no live descendant in the historical
//! lineage, and the latest live arrival of the source URI.

use bonsai_projection::fold::fold;
use bonsai_substrate::cas::Cas;
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::json;

fn open(name: &str) -> (Log, Cas) {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-fold-currency-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    let cas = Cas::local(p.join("cas"));
    let log = Log::new(p.join("log.db"), cas.clone());
    (log, cas)
}

fn accept(r: AppendResult) -> String {
    match r {
        AppendResult::Accept(a) => a.event.hash,
        AppendResult::Reject(rej) => panic!("expected accept: {:?}", rej.reason),
    }
}

fn arrive(log: &mut Log, cas: &Cas, text: &str, uri: Option<&str>, supersedes: Option<&str>) -> String {
    let digest = cas.put(text.as_bytes());
    let mut payload = json!({"sha256": digest, "size": text.len()});
    if let Some(u) = uri {
        payload["source_uri"] = json!(u);
    }
    if let Some(s) = supersedes {
        payload["supersedes"] = json!(s);
    }
    accept(log.append(&json!({"type": "artifact-arrived", "payload": payload}), "human"));
    digest
}

fn current(log: &Log, digest: &str) -> bool {
    fold(log, None).artifacts.get(digest).map(|a| a.current).unwrap_or(false)
}

#[test]
fn fold_currency_matches_the_gate_rule() {
    // Same-URI fork without lineage: the older arrival is not current.
    let (mut log, cas) = open("fork");
    let v1 = arrive(&mut log, &cas, "fork one", Some("vault/f.md"), None);
    let v2 = arrive(&mut log, &cas, "fork two", Some("vault/f.md"), None);
    assert!(!current(&log, &v1));
    assert!(current(&log, &v2));

    // Middle-of-chain withdrawal: the ancestor stays non-current.
    let (mut log, cas) = open("middle");
    let d1 = arrive(&mut log, &cas, "gen one", None, None);
    let d2 = arrive(&mut log, &cas, "gen two", None, Some(&d1));
    let d2_event = log.head().unwrap().hash;
    let d3 = arrive(&mut log, &cas, "gen three", None, Some(&d2));
    assert!(!current(&log, &d1));
    assert!(!current(&log, &d2));
    assert!(current(&log, &d3));
    accept(log.append(
        &json!({"type": "withdraw", "payload": {"target": d2_event, "reason": "replaced"}}),
        "human",
    ));
    assert!(!current(&log, &d1), "a middle withdrawal must not resurrect the ancestor");
    assert!(current(&log, &d3));

    // Withdrawing the successor restores the head.
    let (mut log, cas) = open("restore");
    let a = arrive(&mut log, &cas, "only", None, None);
    let _b = arrive(&mut log, &cas, "second", None, Some(&a));
    let b_event = log.head().unwrap().hash;
    assert!(!current(&log, &a));
    accept(log.append(
        &json!({"type": "withdraw", "payload": {"target": b_event, "reason": "false"}}),
        "human",
    ));
    assert!(current(&log, &a));
}
