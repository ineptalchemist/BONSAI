//! Evidence-currency projection (D102): standing groundings whose target is no
//! longer the current head of its lineage. Derived from the log + fold — nothing
//! stored. A cite made while the target was current stands forever (the log is
//! monotonic); this projection surfaces those that have since drifted, plus the
//! deliberately historical cites (shown, never actioned).

use std::collections::HashSet;

use crate::fold::{artifact_heads, Fold, Link};
use bonsai_substrate::log::Log;
use serde_json::{json, Value};

/// Live successor belief digests for a superseded claim.
fn belief_successors(folded: &Fold, digest: &str) -> Vec<String> {
    let mut out: Vec<String> = folded
        .beliefs
        .values()
        .filter(|b| b.supersedes.as_deref() == Some(digest) && b.current)
        .map(|b| b.digest.clone())
        .collect();
    out.sort();
    out
}

/// Whether a link's target is stale, and the *citable* head(s) when it is.
/// Artifact targets: stale when `current` is false or the digest is dead
/// (withdrawn). Heads are filtered to current artifacts, so a URI fork reports
/// the fork's actual head rather than the stale version itself. Belief targets:
/// stale when not current; heads are the live successors.
pub fn link_staleness(folded: &Fold, link: &Link) -> (bool, Vec<String>) {
    // A pointer into another Trunk names foreign content: it is never looked
    // up in this Trunk's artifacts/beliefs and never locally stale.
    if link.target.trunk.is_some() {
        return (false, Vec::new());
    }
    if let Some(artifact) = folded.artifacts.get(&link.target.hash) {
        if artifact.current {
            return (false, Vec::new());
        }
        let citable: Vec<String> = artifact_heads(folded, &link.target.hash)
            .into_iter()
            .filter(|d| folded.artifacts.get(d).map(|a| a.current).unwrap_or(false))
            .collect();
        return (true, citable);
    }
    if let Some(belief) = folded.beliefs.get(&link.target.hash) {
        if belief.current {
            return (false, Vec::new());
        }
        return (true, belief_successors(folded, &link.target.hash));
    }
    (true, Vec::new())
}

/// Rows for every standing grounding that has drifted (or is a deliberate
/// historical cite). Dead claims are filtered out — a withdrawn belief's
/// groundings are the withdrawal's business, not this worklist's.
pub fn stale_evidence(log: &Log, folded: &Fold) -> Value {
    let mut rows: Vec<Value> = Vec::new();
    let fact_claims: HashSet<&str> = folded.facts.values().map(|f| f.claim_id.as_str()).collect();

    for link in &folded.links {
        let claim_kind = if folded.beliefs.contains_key(&link.claim) {
            "belief"
        } else if fact_claims.contains(link.claim.as_str()) {
            "fact"
        } else {
            continue;
        };
        let (stale, heads) = link_staleness(folded, link);
        if !stale {
            continue;
        }
        let event = log.event_at(link.seq);
        let historical = event
            .as_ref()
            .map(|e| {
                e.payload
                    .get("historical")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let is_artifact = folded.artifacts.contains_key(&link.target.hash);
        let is_belief = folded.beliefs.contains_key(&link.target.hash);
        let disposition = if historical {
            "historical"
        } else if !is_artifact && !is_belief {
            "target-dead"
        } else if is_belief {
            "belief-superseded"
        } else if heads.is_empty() {
            "no-citable-head"
        } else {
            "re-cite"
        };
        // A contradictory fork (no citable head): name the other non-current
        // versions of the same URI, so the remedy (withdraw one arrival, or
        // re-arrive through a fresh supersedes) is concrete.
        let conflicts: Vec<String> = if disposition == "no-citable-head" {
            match folded
                .artifacts
                .get(&link.target.hash)
                .and_then(|a| a.source_uri.clone())
            {
                Some(uri) => {
                    let mut c: Vec<String> = folded
                        .artifacts
                        .values()
                        .filter(|a| {
                            a.source_uri.as_deref() == Some(uri.as_str())
                                && !a.current
                                && a.digest != link.target.hash
                        })
                        .map(|a| a.digest.clone())
                        .collect();
                    c.sort();
                    c
                }
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        rows.push(json!({
            "claim": link.claim,
            "claim_kind": claim_kind,
            "target": link.target.hash,
            "target_kind": if is_artifact { "artifact" } else if is_belief { "belief" } else { "dead" },
            "target_uri": folded
                .artifacts
                .get(&link.target.hash)
                .and_then(|a| a.source_uri.clone()),
            "current_heads": heads,
            "conflicts": conflicts,
            "disposition": disposition,
            "event": event.map(|e| e.hash).unwrap_or_default(),
            "seq": link.seq,
        }));
    }

    // Facts carry their cites inline (any kind may carry one); re-grounding is
    // `fact-replaced`, never a new link.
    for fact in folded.facts.values() {
        let Some(cites) = &fact.cites else {
            continue;
        };
        for span in cites {
            if span.trunk.is_some() {
                // Foreign cites are not local evidence targets.
                continue;
            }
            let stale = match folded.artifacts.get(&span.hash) {
                Some(artifact) => !artifact.current,
                None => true,
            };
            if !stale {
                continue;
            }
            let heads: Vec<String> = if folded.artifacts.contains_key(&span.hash) {
                artifact_heads(folded, &span.hash)
                    .into_iter()
                    .filter(|d| folded.artifacts.get(d).map(|a| a.current).unwrap_or(false))
                    .collect()
            } else {
                Vec::new()
            };
            rows.push(json!({
                "claim": fact.claim_id,
                "claim_kind": "fact",
                "target": span.hash,
                "target_kind": if folded.artifacts.contains_key(&span.hash) { "artifact" } else { "dead" },
                "target_uri": folded
                    .artifacts
                    .get(&span.hash)
                    .and_then(|a| a.source_uri.clone()),
                "current_heads": heads,
                "citable": !heads.is_empty(),
                "disposition": "fact-replaced",
                "event": log.event_at(fact.seq).map(|e| e.hash).unwrap_or_default(),
                "seq": fact.seq,
                "fact_kind": fact.kind.as_str(),
            }));
        }
    }

    rows.sort_by(|a, b| {
        let ak = (
            a["claim_kind"].as_str().unwrap_or(""),
            a["claim"].as_str().unwrap_or(""),
            a["target"].as_str().unwrap_or(""),
        );
        let bk = (
            b["claim_kind"].as_str().unwrap_or(""),
            b["claim"].as_str().unwrap_or(""),
            b["target"].as_str().unwrap_or(""),
        );
        ak.cmp(&bk)
    });
    json!({ "seq": folded.seq, "rows": rows })
}
