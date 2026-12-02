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

fn belief(log: &mut Log, cas: &Cas, text: &str, supersedes: Option<&str>) -> String {
    let digest = cas.put(text.as_bytes());
    let mut payload = json!({"sha256": digest});
    if let Some(s) = supersedes {
        payload["supersedes"] = json!(s);
    }
    accept(log.append(&json!({"type": "belief-added", "payload": payload}), "human"));
    digest
}

fn cite(log: &mut Log, cas: &Cas, claim: &str, target: &str) -> AppendResult {
    let len = cas.get(target).unwrap().len();
    log.append(
        &json!({"type": "link", "payload": {
            "claim": claim,
            "target": {"hash": target, "offset": 0, "length": len},
            "relation": "supports",
        }}),
        "human",
    )
}

#[test]
fn fold_current_agrees_with_the_gate() {
    // The invariant: for every live artifact digest, the fold's `current`
    // equals the gate accepting a cite of it (checked without appending).
    let (mut log, cas) = open("agree");
    let claim = belief(&mut log, &cas, "agreement claim", None);
    let v1 = arrive(&mut log, &cas, "v one", Some("vault/a.md"), None);
    let _v2 = arrive(&mut log, &cas, "v two", Some("vault/a.md"), Some(&v1));
    let _f1 = arrive(&mut log, &cas, "fork one", Some("vault/f.md"), None);
    let _f2 = arrive(&mut log, &cas, "fork two", Some("vault/f.md"), None);
    let folded = fold(&log, None);
    for digest in folded.artifacts.keys() {
        let len = cas.get(digest).unwrap().len();
        let event = json!({"type": "link", "payload": {
            "claim": claim,
            "target": {"hash": digest, "offset": 0, "length": len},
            "relation": "supports",
        }});
        let gate_ok = log.preflight(&event, "human").is_none();
        assert_eq!(
            folded.artifacts[digest].current, gate_ok,
            "digest {digest} disagrees between fold and gate"
        );
    }
}

#[test]
fn stale_evidence_names_an_actionable_fork_head() {
    let (mut log, cas) = open("fork-rows");
    let claim = belief(&mut log, &cas, "fork row claim", None);
    let v1 = arrive(&mut log, &cas, "fork one", Some("vault/f.md"), None);
    accept(cite(&mut log, &cas, &claim, &v1));
    // Fork: the same URI advances without a supersedes edge.
    let _v2 = arrive(&mut log, &cas, "fork two", Some("vault/f.md"), None);
    let folded = fold(&log, None);
    let report = bonsai_projection::stale::stale_evidence(&log, &folded);
    let rows = report["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{report}");
    assert_eq!(rows[0]["disposition"], "re-cite");
    let heads = rows[0]["current_heads"].as_array().unwrap();
    assert_eq!(heads.len(), 1, "{report}");
    assert_ne!(heads[0].as_str().unwrap(), v1, "the stale version must not be the head");
    assert_eq!(
        heads[0].as_str().unwrap(),
        folded.uri_latest["vault/f.md"].1
    );
}

#[test]
fn a_contradictory_fork_has_no_citable_head() {
    let (mut log, cas) = open("no-head");
    let claim = belief(&mut log, &cas, "contradictory claim", None);
    let d1 = arrive(&mut log, &cas, "gen one", Some("vault/c.md"), None);
    accept(cite(&mut log, &cas, &claim, &d1));
    let d2 = arrive(&mut log, &cas, "gen two", Some("vault/c.md"), Some(&d1));
    // The raw rollback: re-arrive the old bytes with no supersedes edge.
    let _ = arrive(&mut log, &cas, "gen one", Some("vault/c.md"), None);
    let folded = fold(&log, None);
    assert!(!folded.artifacts[&d1].current);
    assert!(!folded.artifacts[&d2].current);
    let report = bonsai_projection::stale::stale_evidence(&log, &folded);
    let row = &report["rows"][0];
    assert_eq!(row["disposition"], "no-citable-head", "{report}");
    assert!(row["current_heads"].as_array().unwrap().is_empty());
    assert!(!row["conflicts"].as_array().unwrap().is_empty());
}

#[test]
fn a_link_to_a_superseded_belief_reports_its_successor() {
    let (mut log, cas) = open("belief-row");
    let b1 = belief(&mut log, &cas, "first claim", None);
    let b2 = belief(&mut log, &cas, "second claim", Some(&b1));
    let len = cas.get(&b1).unwrap().len();
    accept(log.append(
        &json!({"type": "link", "payload": {
            "claim": b2,
            "target": {"hash": b1, "offset": 0, "length": len},
            "relation": "contradicts",
        }}),
        "human",
    ));
    let folded = fold(&log, None);
    let report = bonsai_projection::stale::stale_evidence(&log, &folded);
    let rows = report["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{report}");
    assert_eq!(rows[0]["disposition"], "belief-superseded");
    let heads = rows[0]["current_heads"].as_array().unwrap();
    assert_eq!(heads.len(), 1);
    assert_eq!(heads[0].as_str().unwrap(), b2);
}
