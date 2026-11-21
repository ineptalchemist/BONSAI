//! Checkpoints: a discardable, verifiable cache of fold output, bound to one
//! exact chain state. ``fold_to_json`` is the JSON-native rendering the
//! conformance goldens pin.

use bonsai_substrate::identity::{canonical_json, Span};
use bonsai_substrate::log::Log;
use serde_json::{json, Map, Value};

use crate::fold::Fold;

fn sorted_strings(set: &std::collections::HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = set.iter().cloned().collect();
    v.sort();
    v
}

/// A JSON-native, deterministic rendering of a Fold (sets become sorted lists).
pub fn fold_to_json(folded: &Fold) -> Value {
    let mut topics = Map::new();
    for (topic_id, topic) in &folded.topics {
        topics.insert(
            topic_id.clone(),
            json!({
                "name": topic.name,
                "subtopics": sorted_strings(&topic.subtopics),
                "see_also": sorted_strings(&topic.see_also),
            }),
        );
    }

    let mut membership = Map::new();
    for (topic_id, members) in &folded.membership {
        membership.insert(topic_id.clone(), Value::Array(sorted_strings(members).into_iter().map(Value::String).collect()));
    }

    let mut artifacts = Map::new();
    for (digest, artifact) in &folded.artifacts {
        artifacts.insert(
            digest.clone(),
            json!({
                "size": artifact.size,
                "mime": artifact.mime,
                "source_uri": artifact.source_uri,
                "kind": artifact.kind.map(|k| k.as_str()),
                "author": artifact.author,
                "seq": artifact.seq,
                "supersedes": artifact.supersedes,
                "current": artifact.current,
            }),
        );
    }

    let mut beliefs = Map::new();
    for (digest, belief) in &folded.beliefs {
        beliefs.insert(
            digest.clone(),
            json!({
                "author": belief.author,
                "seq": belief.seq,
                "standing": belief.standing,
                "supersedes": belief.supersedes,
                "current": belief.current,
                "scarred_by": belief.scarred_by,
            }),
        );
    }

    let scars: Vec<Value> = folded
        .scars
        .iter()
        .map(|scar| {
            json!({
                "event": scar.event,
                "target": scar.target,
                "claim_key": scar.claim_key.as_ref().map(|k| k.clone()),
                "reason_text": scar.reason_text,
                "author": scar.author,
                "seq": scar.seq,
                "reversals": scar.reversals,
            })
        })
        .collect();

    let links: Vec<Value> = folded
        .links
        .iter()
        .map(|link| {
            json!({
                "claim": link.claim,
                "target": link.target.to_pointer(),
                "relation": link.relation.as_str(),
                "author": link.author,
                "seq": link.seq,
                "target_kind": link.target_kind.map(|k| k.as_str()),
            })
        })
        .collect();

    let mut fact_records: Vec<((String, String), Value)> = folded
        .facts
        .iter()
        .map(|((kind, claim_id), fact)| {
            (
                (kind.as_str().to_string(), claim_id.clone()),
                json!({
                    "kind": kind.as_str(),
                    "claim_id": claim_id,
                    "claim": fact.claim,
                    "value": fact.value,
                    "cites": fact.cites.as_ref().map(|c| c.iter().map(Span::to_pointer).collect::<Vec<_>>()).unwrap_or_default(),
                    "author": fact.author,
                    "seq": fact.seq,
                    "reason_text": fact.reason_text,
                }),
            )
        })
        .collect();
    fact_records.sort_by(|a, b| a.0.cmp(&b.0));
    let facts: Vec<Value> = fact_records.into_iter().map(|(_, v)| v).collect();

    let mut provenance = Map::new();
    for (key, prov) in &folded.provenance {
        provenance.insert(
            key.clone(),
            json!({
                "origin": prov.origin,
                "authority": prov.authority,
                "approved_by": prov.approved_by,
                "proposal": prov.proposal,
                "batch": prov.batch,
                "batch_size": prov.batch_size,
                "role": prov.role,
                "note": prov.note,
            }),
        );
    }

    json!({
        "seq": folded.seq,
        "topics": Value::Object(topics),
        "membership": Value::Object(membership),
        "artifacts": Value::Object(artifacts),
        "beliefs": Value::Object(beliefs),
        "scars": scars,
        "links": links,
        "facts": facts,
        "names": folded.names,
        "sensitivity": folded.sensitivity,
        "misc": folded.misc,
        "provenance": Value::Object(provenance),
        "batch_counts": folded.batch_counts,
    })
}

/// Serialize fold output plus the chain hash of the event at ``folded.seq``.
pub fn save_checkpoint(folded: &Fold, head_hash: &str) -> Vec<u8> {
    canonical_json(&json!({
        "seq": folded.seq,
        "head_hash": head_hash,
        "fold": fold_to_json(folded),
    }))
    .expect("checkpoint is canonicalizable")
}

/// Whether a checkpoint matches a fresh re-fold of the log at its seq.
pub fn verify_checkpoint(data: &[u8], log: &Log) -> bool {
    if !log.verify() {
        return false;
    }
    let Ok(document) = serde_json::from_slice::<Value>(data) else {
        return false;
    };
    if !document.is_object() {
        return false;
    }
    let (Some(seq), Some(head_hash)) = (
        document.get("seq").and_then(Value::as_u64),
        document.get("head_hash").and_then(Value::as_str),
    ) else {
        return false;
    };
    let Some(fold_doc) = document.get("fold") else {
        return false;
    };
    if fold_doc.get("seq").and_then(Value::as_u64) != Some(seq) {
        return false;
    }
    if seq == 0 {
        if head_hash != "" {
            return false;
        }
    } else {
        match log.event_at(seq) {
            None => return false,
            Some(event) => {
                if event.hash != head_hash {
                    return false;
                }
            }
        }
    }
    fold_to_json(&crate::fold::fold(log, Some(seq))) == *fold_doc
}
