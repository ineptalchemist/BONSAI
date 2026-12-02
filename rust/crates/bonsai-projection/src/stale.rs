//! Evidence-currency projection (D101): standing groundings whose target is no
//! longer the current head of its lineage. Derived from the log + fold — nothing
//! stored. A cite made while the target was current stands forever (the log is
//! monotonic); this projection surfaces those that have since drifted, plus the
//! deliberately historical cites (shown, never actioned).

use crate::fold::{artifact_heads, Fold, Link};
use bonsai_substrate::events::FactKind;
use bonsai_substrate::log::Log;
use serde_json::{json, Value};

/// Whether a link's target is stale, and the current head(s) when it is.
/// Artifact targets: stale when their `current` flag is false (a live
/// descendant exists or a later same-URI arrival does) or when they are dead
/// (withdrawn, so absent from the fold). Belief targets: stale when the belief
/// is no longer current (a contradicts against a superseded claim).
pub fn link_staleness(folded: &Fold, link: &Link) -> (bool, Vec<String>) {
    if let Some(artifact) = folded.artifacts.get(&link.target.hash) {
        if artifact.current {
            return (false, Vec::new());
        }
        return (true, artifact_heads(folded, &link.target.hash));
    }
    if let Some(belief) = folded.beliefs.get(&link.target.hash) {
        return (!belief.current, Vec::new());
    }
    (true, Vec::new())
}

/// Rows for every standing grounding that has drifted (or is a deliberate
/// historical cite). Dead claims are filtered out — a withdrawn belief's
/// groundings are the withdrawal's business, not this worklist's.
pub fn stale_evidence(log: &Log, folded: &Fold) -> Value {
    let mut rows: Vec<Value> = Vec::new();

    for link in &folded.links {
        let claim_kind = if folded.beliefs.contains_key(&link.claim) {
            "belief"
        } else if folded.facts.values().any(|f| f.claim_id == link.claim) {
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
        } else {
            "re-cite"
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
            "disposition": disposition,
            "event": event.map(|e| e.hash).unwrap_or_default(),
            "seq": link.seq,
        }));
    }

    // Facts carry their cites inline; re-grounding is `fact-replaced`, never a
    // new link (and a changed observed value must be re-asserted, not re-cited).
    for fact in folded.facts.values() {
        if !matches!(fact.kind, FactKind::Value | FactKind::Choice) {
            continue;
        }
        let Some(cites) = &fact.cites else {
            continue;
        };
        for span in cites {
            let stale = match folded.artifacts.get(&span.hash) {
                Some(artifact) => !artifact.current,
                None => true,
            };
            if !stale {
                continue;
            }
            let heads = if folded.artifacts.contains_key(&span.hash) {
                artifact_heads(folded, &span.hash)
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
