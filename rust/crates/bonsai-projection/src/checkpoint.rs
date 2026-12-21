//! Checkpoints: a discardable, verifiable cache of fold output, bound to one
//! exact chain state. ``fold_to_json`` is the JSON-native rendering the
//! conformance goldens pin.

use std::collections::{HashMap, HashSet};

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
        membership.insert(
            topic_id.clone(),
            Value::Array(
                sorted_strings(members)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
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
                "claim_key": scar.claim_key.clone(),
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
///
/// Lenient in the same way the reference is: the stored fold is reconstructed
/// with defaults for fields that predate a later format, ``current`` is
/// recomputed, and unknown keys are ignored — so an old-format checkpoint
/// verifies rather than being spuriously invalidated.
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
    let Ok(loaded) = fold_from_json(fold_doc) else {
        return false;
    };
    if loaded.seq != seq {
        return false;
    }
    if seq == 0 {
        if !head_hash.is_empty() {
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
    // Compare the serialized content with `current` normalized away: `current`
    // is a derived flag (log-derived lineage, including withdrawn-arrival
    // edges, is not serialized), so verification pins the fold's substance,
    // not a derived rendering of it.
    fn strip_current(v: &mut Value) {
        if let Some(arts) = v.get_mut("artifacts").and_then(Value::as_object_mut) {
            for (_, a) in arts.iter_mut() {
                if let Some(o) = a.as_object_mut() {
                    o.remove("current");
                }
            }
        }
    }
    let mut expected = fold_to_json(&crate::fold::fold(log, Some(seq)));
    let mut loaded_json = fold_to_json(&loaded);
    strip_current(&mut expected);
    strip_current(&mut loaded_json);
    canonical_json(&expected).ok() == canonical_json(&loaded_json).ok()
}

/// Reconstruct a checkpoint's exact ``Fold`` by folding ``log`` at its seq.
///
/// The checkpoint is first verified against ``log`` using the same rules as
/// [`verify_checkpoint`]: malformed, tampered, or unanchored bytes return
/// ``Err(())``. On success the result is a fresh `fold(log, Some(seq))` rather
/// than a reconstruction from the serialized payload, so it matches a fresh
/// fold exactly — including derived fields the checkpoint JSON cannot carry
/// (historical ``lineage``/``superseded_by`` edges and ``current`` after a
/// withdrawn middle arrival). Requires the complete log up to ``seq``.
// Deliberately `()`: an invalid checkpoint is a single yes/no condition and
// callers only need to fall back to folding the log.
#[allow(clippy::result_unit_err)]
pub fn load_checkpoint(data: &[u8], log: &Log) -> Result<Fold, ()> {
    if !verify_checkpoint(data, log) {
        return Err(());
    }
    let document: Value = serde_json::from_slice(data).map_err(|_| ())?;
    let seq = document.get("seq").and_then(Value::as_u64).ok_or(())?;
    Ok(crate::fold::fold(log, Some(seq)))
}

/// Rebuild a ``Fold`` from a checkpoint's ``fold`` payload, with the same
/// defaults as the reference: missing optional fields fall back, ``current``
/// and ``superseded_by`` are recomputed, and unknown keys are ignored.
fn fold_from_json(doc: &Value) -> Result<Fold, ()> {
    use crate::fold::{Artifact, Belief, Fact, Link, Provenance, Scar, Topic};
    use bonsai_substrate::events::{ArtifactKind, FactKind, LinkRelation};

    let obj = doc.as_object().ok_or(())?;
    let seq = obj.get("seq").and_then(Value::as_u64).ok_or(())?;

    let mut topics = HashMap::new();
    for (tid, spec) in obj.get("topics").and_then(Value::as_object).ok_or(())? {
        topics.insert(
            tid.clone(),
            Topic {
                id: tid.clone(),
                name: match spec.get("name") {
                    None => return Err(()),
                    Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(_) => return Err(()),
                },
                subtopics: spec
                    .get("subtopics")
                    .and_then(Value::as_array)
                    .ok_or(())?
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect(),
                see_also: spec
                    .get("see_also")
                    .and_then(Value::as_array)
                    .ok_or(())?
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect(),
            },
        );
    }

    let mut facts = HashMap::new();
    for record in obj.get("facts").and_then(Value::as_array).ok_or(())? {
        let kind =
            FactKind::from_str(record.get("kind").and_then(Value::as_str).ok_or(())?).ok_or(())?;
        let claim_id = record
            .get("claim_id")
            .and_then(Value::as_str)
            .ok_or(())?
            .to_string();
        let reason_text = match record.get("reason_text") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(()),
        };
        let cites: Vec<Span> = record
            .get("cites")
            .and_then(Value::as_array)
            .ok_or(())?
            .iter()
            .map(|v| Span::from_pointer(v).ok_or(()))
            .collect::<Result<_, ()>>()?;
        facts.insert(
            (kind, claim_id.clone()),
            Fact {
                claim_id,
                claim: record
                    .get("claim")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                kind,
                value: record.get("value").cloned().ok_or(())?,
                cites: if cites.is_empty() { None } else { Some(cites) },
                author: record
                    .get("author")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                seq: record.get("seq").and_then(Value::as_u64).ok_or(())?,
                reason_text,
            },
        );
    }

    let mut artifacts = HashMap::new();
    for (digest, spec) in obj.get("artifacts").and_then(Value::as_object).ok_or(())? {
        artifacts.insert(
            digest.clone(),
            Artifact {
                digest: digest.clone(),
                size: match spec.get("size") {
                    Some(Value::Null) | None => None,
                    other => other.cloned(),
                },
                mime: spec.get("mime").and_then(Value::as_str).map(str::to_string),
                source_uri: spec
                    .get("source_uri")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                kind: match spec.get("kind") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(ArtifactKind::from_str(s).ok_or(())?),
                    Some(_) => return Err(()),
                },
                author: spec
                    .get("author")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                seq: spec.get("seq").and_then(Value::as_u64).ok_or(())?,
                supersedes: spec
                    .get("supersedes")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                current: spec.get("current").and_then(Value::as_bool).unwrap_or(true),
            },
        );
    }
    let mut superseded_by: HashMap<String, Vec<String>> = HashMap::new();
    for (digest, artifact) in &artifacts {
        if let Some(sup) = &artifact.supersedes {
            superseded_by
                .entry(sup.clone())
                .or_default()
                .push(digest.clone());
        }
    }
    for successors in superseded_by.values_mut() {
        successors.sort();
    }
    // Derive the lineage this document implies (live edges only — withdrawn
    // arrivals are not serialized), then recompute `current` with the same
    // reachability + URI-latest rule the live fold uses (D102).
    let mut lineage: HashMap<String, Vec<String>> = HashMap::new();
    for (digest, artifact) in &artifacts {
        if let Some(sup) = &artifact.supersedes {
            lineage.entry(sup.clone()).or_default().push(digest.clone());
        }
    }
    for succ in lineage.values_mut() {
        succ.sort();
        succ.dedup();
    }
    let mut uri_latest: HashMap<String, (u64, String)> = HashMap::new();
    for (digest, artifact) in &artifacts {
        if let Some(uri) = &artifact.source_uri {
            match uri_latest.entry(uri.clone()) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if artifact.seq > e.get().0 {
                        e.insert((artifact.seq, digest.clone()));
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert((artifact.seq, digest.clone()));
                }
            }
        }
    }
    let digests: std::collections::HashSet<String> = artifacts.keys().cloned().collect();
    let mut live_descendants: HashMap<String, Vec<String>> = HashMap::new();
    for digest in &digests {
        let mut seen: std::collections::HashSet<String> =
            std::collections::HashSet::from([digest.clone()]);
        let mut stack = vec![digest.clone()];
        let mut out = Vec::new();
        while let Some(node) = stack.pop() {
            for succ in lineage.get(&node).into_iter().flatten() {
                if seen.insert(succ.clone()) {
                    if digests.contains(succ) {
                        out.push(succ.clone());
                    }
                    stack.push(succ.clone());
                }
            }
        }
        live_descendants.insert(digest.clone(), out);
    }
    for (digest, artifact) in artifacts.iter_mut() {
        let has_live_successor = live_descendants
            .get(digest)
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        let uri_mismatch = artifact
            .source_uri
            .as_ref()
            .and_then(|uri| uri_latest.get(uri))
            .map(|(_, latest)| latest != digest)
            .unwrap_or(false);
        artifact.current = !has_live_successor && !uri_mismatch;
    }

    let mut beliefs = HashMap::new();
    for (digest, spec) in obj.get("beliefs").and_then(Value::as_object).ok_or(())? {
        beliefs.insert(
            digest.clone(),
            Belief {
                digest: digest.clone(),
                author: spec
                    .get("author")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                seq: spec.get("seq").and_then(Value::as_u64).ok_or(())?,
                standing: spec
                    .get("standing")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                supersedes: spec
                    .get("supersedes")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                current: spec.get("current").and_then(Value::as_bool).ok_or(())?,
                scarred_by: spec
                    .get("scarred_by")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
        );
    }

    let mut scars = Vec::new();
    for spec in obj
        .get("scars")
        .and_then(Value::as_array)
        .unwrap_or(&vec![])
    {
        scars.push(Scar {
            event: spec
                .get("event")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_string(),
            target: spec
                .get("target")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_string(),
            claim_key: match spec.get("claim_key") {
                None | Some(Value::Null) => None,
                Some(Value::Array(a)) => Some(
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect(),
                ),
                Some(_) => return Err(()),
            },
            reason_text: spec
                .get("reason_text")
                .and_then(Value::as_str)
                .map(str::to_string),
            author: spec
                .get("author")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_string(),
            seq: spec.get("seq").and_then(Value::as_u64).ok_or(())?,
            reversals: spec
                .get("reversals")
                .and_then(Value::as_array)
                .unwrap_or(&vec![])
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
        });
    }

    let mut links = Vec::new();
    for record in obj.get("links").and_then(Value::as_array).ok_or(())? {
        links.push(Link {
            claim: record
                .get("claim")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_string(),
            target: Span::from_pointer(record.get("target").ok_or(())?).ok_or(())?,
            relation: LinkRelation::from_str(
                record.get("relation").and_then(Value::as_str).ok_or(())?,
            )
            .ok_or(())?,
            author: record
                .get("author")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_string(),
            seq: record.get("seq").and_then(Value::as_u64).ok_or(())?,
            target_kind: match record.get("target_kind") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(ArtifactKind::from_str(s).ok_or(())?),
                Some(_) => return Err(()),
            },
        });
    }

    let names: HashMap<String, String> = obj
        .get("names")
        .and_then(Value::as_object)
        .ok_or(())?
        .iter()
        .map(|(k, v)| Ok((k.clone(), v.as_str().ok_or(())?.to_string())))
        .collect::<Result<_, ()>>()?;
    let sensitivity: HashMap<String, Option<String>> = obj
        .get("sensitivity")
        .and_then(Value::as_object)
        .ok_or(())?
        .iter()
        .map(|(k, v)| match v {
            Value::Null => Ok((k.clone(), None)),
            Value::String(s) => Ok((k.clone(), Some(s.clone()))),
            _ => Err(()),
        })
        .collect::<Result<_, ()>>()?;
    let misc: Vec<String> = obj
        .get("misc")
        .and_then(Value::as_array)
        .ok_or(())?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();

    let mut provenance = HashMap::new();
    for (key, spec) in obj
        .get("provenance")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
    {
        provenance.insert(
            key.clone(),
            Provenance {
                origin: spec
                    .get("origin")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                authority: spec
                    .get("authority")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                approved_by: spec
                    .get("approved_by")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                proposal: spec
                    .get("proposal")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                batch: spec
                    .get("batch")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                batch_size: spec.get("batch_size").and_then(Value::as_i64),
                role: spec.get("role").and_then(Value::as_str).map(str::to_string),
                note: spec.get("note").and_then(Value::as_str).map(str::to_string),
            },
        );
    }
    let batch_counts: HashMap<String, u64> = obj
        .get("batch_counts")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, v.as_u64().unwrap_or(0)))
        .collect();

    let membership: HashMap<String, HashSet<String>> = obj
        .get("membership")
        .and_then(Value::as_object)
        .ok_or(())?
        .iter()
        .map(|(k, v)| {
            Ok((
                k.clone(),
                v.as_array()
                    .ok_or(())?
                    .iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
            ))
        })
        .collect::<Result<_, ()>>()?;

    // Lineage is derived, not serialized: reconstruct the live edges from the
    // fold's artifacts. (Withdrawn-arrival edges are only in the live fold.)
    let mut lineage: HashMap<String, Vec<String>> = HashMap::new();
    for (digest, artifact) in &artifacts {
        if let Some(sup) = &artifact.supersedes {
            lineage.entry(sup.clone()).or_default().push(digest.clone());
        }
    }
    for succ in lineage.values_mut() {
        succ.sort();
        succ.dedup();
    }

    // Latest live arrival per URI. The serialized fold carries each artifact's
    // first live arrival seq, so this is an approximation for the loaded fold's
    // display helpers (the live fold's `uri_latest` is exact).
    let mut uri_latest: HashMap<String, (u64, String)> = HashMap::new();
    for (digest, artifact) in &artifacts {
        if let Some(uri) = &artifact.source_uri {
            match uri_latest.entry(uri.clone()) {
                std::collections::hash_map::Entry::Occupied(mut e) => {
                    if artifact.seq > e.get().0 {
                        e.insert((artifact.seq, digest.clone()));
                    }
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert((artifact.seq, digest.clone()));
                }
            }
        }
    }

    Ok(Fold {
        seq,
        topics,
        membership,
        artifacts,
        beliefs,
        links,
        facts,
        names,
        sensitivity,
        misc,
        superseded_by,
        lineage,
        uri_latest,
        scars,
        provenance,
        batch_counts,
    })
}
