//! Evidence-currency gate rules (D102). The cite gate requires the target to be
//! the current head of its lineage: a new `link` (supports/contradicts) or a
//! fact `cites` pointer may not name a superseded version unless the link is
//! deliberately `historical` with a reason. Lineage edges persist across
//! withdrawal (historical fact), and same-URI forks are caught by the
//! latest-live-arrival rule.

use std::path::PathBuf;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::RejectReason;
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::json;

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-currency-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

fn open(name: &str) -> (Log, Cas) {
    let work = temp_store(name);
    let cas = Cas::local(work.join("cas"));
    let log = Log::new(work.join("log.db"), cas.clone());
    (log, cas)
}

fn accept(r: AppendResult) -> String {
    match r {
        AppendResult::Accept(a) => a.event.hash,
        AppendResult::Reject(rej) => panic!("expected accept, got {:?}: {:?}", rej.reason, rej.detail),
    }
}

fn reject(r: AppendResult) -> RejectReason {
    match r {
        AppendResult::Reject(rej) => rej.reason,
        AppendResult::Accept(_) => panic!("expected a rejection, got accept"),
    }
}

fn arrive(log: &mut Log, cas: &Cas, text: &str, uri: Option<&str>) -> String {
    let (log, cas) = (log, cas);
    let digest = cas.put(text.as_bytes());
    let mut payload = json!({"sha256": digest, "size": text.len()});
    if let Some(u) = uri {
        payload["source_uri"] = json!(u);
    }
    accept(log.append(&json!({"type": "artifact-arrived", "payload": payload}), "human"));
    digest
}

fn arrive_linking(log: &mut Log, cas: &Cas, text: &str, supersedes: &str, uri: Option<&str>) -> String {
    let digest = cas.put(text.as_bytes());
    let mut payload = json!({"sha256": digest, "size": text.len(), "supersedes": supersedes});
    if let Some(u) = uri {
        payload["source_uri"] = json!(u);
    }
    accept(log.append(&json!({"type": "artifact-arrived", "payload": payload}), "human"));
    digest
}

fn belief(log: &mut Log, cas: &Cas, text: &str) -> String {
    let digest = cas.put(text.as_bytes());
    accept(log.append(&json!({"type": "belief-added", "payload": {"sha256": digest}}), "human"));
    digest
}

fn cite(log: &mut Log, cas: &Cas, claim: &str, target: &str, extra: serde_json::Value) -> AppendResult {
    let len = cas.get(target).expect("target blob").len();
    let mut payload = json!({
        "claim": claim,
        "target": {"hash": target, "offset": 0, "length": len},
        "relation": "supports",
    });
    if let Some(map) = extra.as_object() {
        for (k, v) in map {
            payload[k] = v.clone();
        }
    }
    log.append(&json!({"type": "link", "payload": payload}), "human")
}

#[test]
fn cite_requires_the_current_head() {
    let (mut log, cas) = open("current");
    let claim = belief(&mut log, &cas, "the doc says this");
    let v1 = arrive(&mut log, &cas, "version one", Some("vault/doc.md"));

    // The head is citable.
    accept(cite(&mut log, &cas, &claim, &v1, json!({})));

    // The document advances; a fresh cite of the old version is refused.
    let v2 = arrive_linking(&mut log, &cas, "version two", &v1, Some("vault/doc.md"));
    assert_eq!(
        reject(cite(&mut log, &cas, &claim, &v1, json!({}))),
        RejectReason::CiteTargetStale
    );
    // The new head is citable.
    accept(cite(&mut log, &cas, &claim, &v2, json!({})));

    // A historical cite of the old version is the sanctioned path, with a reason.
    accept(cite(
        &mut log,
        &cas,
        &claim,
        &v1,
        json!({"historical": true, "reasonText": "the claim is about the retired wording"}),
    ));
    assert_eq!(
        reject(cite(
            &mut log,
            &cas,
            &claim,
            &v1,
            json!({"historical": true, "reasonText": "  "}),
        )),
        RejectReason::InvalidPayload
    );
    // reasonText without historical is not a thing.
    assert_eq!(
        reject(cite(&mut log, &cas, &claim, &v1, json!({"reasonText": "why"}))),
        RejectReason::InvalidPayload
    );
}

#[test]
fn fact_cites_require_the_current_head() {
    let (mut log, cas) = open("facts");
    let v1 = arrive(&mut log, &cas, "observed state", None);
    let v2 = arrive_linking(&mut log, &cas, "new observed state", &v1, None);

    let len = cas.get(&v1).unwrap().len();
    let stale = log.append(
        &json!({"type": "fact-added", "payload": {
            "claim": "system.state", "kind": "value", "value": "old",
            "cites": [{"hash": v1, "offset": 0, "length": len}],
        }}),
        "human",
    );
    assert_eq!(reject(stale), RejectReason::CiteTargetStale);

    let fresh = log.append(
        &json!({"type": "fact-added", "payload": {
            "claim": "system.state", "kind": "value", "value": "new",
            "cites": [{"hash": v2, "offset": 0, "length": cas.get(&v2).unwrap().len()}],
        }}),
        "human",
    );
    accept(fresh);
}

#[test]
fn supersedes_must_name_real_content_and_not_cycle() {
    let (mut log, cas) = open("lineage");
    let d1 = arrive(&mut log, &cas, "alpha version", None);

    // A typo'd digest (not in the CAS) is refused.
    let typo = "ab".repeat(32);
    let r = log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": cas.put(b"beta"), "supersedes": typo}}),
        "human",
    );
    assert_eq!(reject(r), RejectReason::SupersedesTargetMissing);

    let d2 = arrive_linking(&mut log, &cas, "beta version", &d1, None);
    // Re-arriving d1 while claiming to supersede d2 closes a cycle.
    let r = log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": d1, "supersedes": d2, "kind": "decision"}}),
        "human",
    );
    assert_eq!(reject(r), RejectReason::SupersedesCycle);
}

#[test]
fn same_uri_fork_is_caught_by_latest_arrival() {    let (mut log, cas) = open("fork");
    let claim = belief(&mut log, &cas, "fork claim");
    let v1 = arrive(&mut log, &cas, "fork one", Some("vault/fork.md"));
    // A re-arrival without lineage: v1 stays edge-wise "current" but is an
    // older arrival of the same URI.
    let v2 = arrive(&mut log, &cas, "fork two", Some("vault/fork.md"));
    assert_eq!(
        reject(cite(&mut log, &cas, &claim, &v1, json!({}))),
        RejectReason::CiteTargetStale
    );
    accept(cite(&mut log, &cas, &claim, &v2, json!({})));
}

#[test]
fn middle_withdrawal_does_not_resurrect_an_ancestor() {
    let (mut log, cas) = open("middle");
    let claim = belief(&mut log, &cas, "middle claim");
    let d1 = arrive(&mut log, &cas, "gen one", None);
    let d2 = arrive_linking(&mut log, &cas, "gen two", &d1, None);
    let d2_event = log.head().expect("head").hash;
    let d3 = arrive_linking(&mut log, &cas, "gen three", &d2, None);

    accept(log.append(
        &json!({"type": "withdraw", "payload": {"target": d2_event, "reason": "replaced"}}),
        "human",
    ));

    // d1 is two generations old even though the middle arrival is withdrawn.
    assert_eq!(
        reject(cite(&mut log, &cas, &claim, &d1, json!({}))),
        RejectReason::CiteTargetStale
    );
    accept(cite(&mut log, &cas, &claim, &d3, json!({})));
}

#[test]
fn withdrawing_the_successor_restores_the_head() {
    let (mut log, cas) = open("restore");
    let claim = belief(&mut log, &cas, "restore claim");
    let d1 = arrive(&mut log, &cas, "only version", None);
    let _d2 = arrive_linking(&mut log, &cas, "second version", &d1, None);
    let d2_event = log.head().expect("head").hash;

    assert_eq!(
        reject(cite(&mut log, &cas, &claim, &d1, json!({}))),
        RejectReason::CiteTargetStale
    );
    accept(log.append(
        &json!({"type": "withdraw", "payload": {"target": d2_event, "reason": "false"}}),
        "human",
    ));
    // The successor is withdrawn, so d1 is the head again.
    accept(cite(&mut log, &cas, &claim, &d1, json!({})));
}

#[test]
fn a_digest_rearrived_under_a_uri_takes_the_latest_uri() {
    let (mut log, cas) = open("uri-merge");
    let claim = belief(&mut log, &cas, "uri merge claim");
    let d = cas.put(b"same bytes, two uris");
    // First arrival under one URI, then a re-arrival of the identical digest
    // under another.
    accept(log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": d, "source_uri": "vault/a.md"}}),
        "human",
    ));
    accept(log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": d, "source_uri": "vault/b.md"}}),
        "human",
    ));
    // A different, later digest now owns vault/b.md; d is its older arrival.
    let _later = arrive(&mut log, &cas, "later b", Some("vault/b.md"));
    // Deterministic: the latest arrival carrying a URI (vault/b.md) governs.
    assert_eq!(
        reject(cite(&mut log, &cas, &claim, &d, json!({}))),
        RejectReason::CiteTargetStale
    );
}

#[test]
fn a_proposal_approved_after_drift_is_refused_at_replay() {
    // The approval flow replays the proposal's embedded event through the gate
    // as the human. If the target drifted while the cite sat in the queue, the
    // replay is refused — the documented force-re-ground.
    let (mut log, cas) = open("approval-replay");
    let v1 = arrive(&mut log, &cas, "proposed target", None);
    let claim = belief(&mut log, &cas, "proposed claim");
    let len = cas.get(&v1).unwrap().len();
    let event = json!({"type": "link", "payload": {
        "claim": claim,
        "target": {"hash": v1, "offset": 0, "length": len},
        "relation": "supports",
    }});
    match log.append(&event, "agent") {
        AppendResult::Reject(rej) => {
            assert_eq!(rej.reason, RejectReason::ApprovalRequired);
            assert!(rej.proposal.is_some());
        }
        AppendResult::Accept(_) => panic!("an agent cite must be proposed"),
    }
    // The note advances while the cite is queued.
    let _v2 = arrive_linking(&mut log, &cas, "advanced", &v1, None);
    // The human replays the embedded event (what `approve` does).
    assert_eq!(
        reject(log.append(&event, "human")),
        RejectReason::CiteTargetStale
    );
}

#[test]
fn a_rollback_through_a_withdrawn_successor_is_allowed() {
    // d1 <- d2. Withdraw d2, then re-arrive d1 claiming to supersede d2: the
    // only path d1 -> d2 runs through the now-dead d2, so there is no live
    // cycle and the rollback is expressible.
    let (mut log, cas) = open("rollback");
    let claim = belief(&mut log, &cas, "rollback claim");
    let d1 = arrive(&mut log, &cas, "gen one", None);
    let d2 = arrive_linking(&mut log, &cas, "gen two", &d1, None);
    let d2_event = log.head().expect("head").hash;
    accept(log.append(
        &json!({"type": "withdraw", "payload": {"target": d2_event, "reason": "false"}}),
        "human",
    ));
    accept(log.append(
        &json!({"type": "artifact-arrived", "payload": {"sha256": d1, "supersedes": d2}}),
        "human",
    ));
    // d1 is current again (d2 is dead), so it is citable.
    accept(cite(&mut log, &cas, &claim, &d1, json!({})));
}

#[test]
fn a_non_evidence_fact_kind_with_a_stale_cite_is_refused() {
    let (mut log, cas) = open("fact-kinds");
    let d1 = arrive(&mut log, &cas, "first", None);
    let _d2 = arrive_linking(&mut log, &cas, "second", &d1, None);
    let len = cas.get(&d1).unwrap().len();
    let r = log.append(
        &json!({"type": "fact-added", "payload": {
            "claim": "note.display-name", "kind": "name", "value": "x",
            "cites": [{"hash": d1, "offset": 0, "length": len}],
        }}),
        "human",
    );
    assert_eq!(reject(r), RejectReason::CiteTargetStale);
}

#[test]
fn the_refusal_detail_is_capped() {
    let (mut log, cas) = open("cap");
    let claim = belief(&mut log, &cas, "cap claim");
    let d1 = arrive(&mut log, &cas, "gen zero", None);
    let mut prev = d1.clone();
    for i in 1..=5 {
        prev = arrive_linking(&mut log, &cas, &format!("gen {i}"), &prev, None);
    }
    let r = log.append(
        &json!({"type": "link", "payload": {
            "claim": claim,
            "target": {"hash": d1, "offset": 0, "length": cas.get(&d1).unwrap().len()},
            "relation": "supports",
        }}),
        "human",
    );
    let detail = match r {
        AppendResult::Reject(rej) => {
            assert_eq!(rej.reason, RejectReason::CiteTargetStale);
            rej.detail.unwrap_or_default()
        }
        AppendResult::Accept(_) => panic!("expected stale refusal"),
    };
    assert!(detail.contains("(+2 more)"), "detail: {detail}");
    assert!(detail.len() < 600, "detail too long: {}", detail.len());
}
