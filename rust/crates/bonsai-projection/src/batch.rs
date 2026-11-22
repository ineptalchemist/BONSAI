//! Batch approval: the plan token and the conflict grouping.

use std::collections::HashMap;

use bonsai_substrate::events::EventType;
use bonsai_substrate::identity::{canonical_json, claim_id, sha256_hex};
use serde_json::Value;

/// The plan token: selected proposal hashes plus the selected conflicts.
pub fn batch_token(selected: &[String], conflicts: &[String]) -> String {
    let mut sel = selected.to_vec();
    sel.sort();
    let mut con = conflicts.to_vec();
    con.sort();
    let envelope = serde_json::json!({"selected": sel, "conflicts": con});
    sha256_hex(&canonical_json(&envelope).expect("batch token"))
}

/// Group ``(proposal_hash, embedded_event)`` pairs that collide on one item.
///
/// Artifacts collide on a non-empty source URI; facts collide on
/// ``(kind, claim_id)`` across both ``fact-added`` and ``fact-replaced``.
/// The key is a stable string — ``artifact:<uri>`` or ``fact:<kind>:<claim_id>``
/// — so the grouping is preserved without a variable-arity tuple.
pub fn batch_conflicts(items: &[(String, Value)]) -> HashMap<String, Vec<String>> {
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for (proposal_hash, embedded) in items {
        let event_type = embedded.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = embedded.get("payload").unwrap_or(&Value::Null);
        let key = match EventType::from_str(event_type) {
            Some(EventType::ArtifactArrived) => {
                let uri = payload.get("source_uri").and_then(Value::as_str).unwrap_or("");
                if uri.is_empty() {
                    continue;
                }
                format!("artifact:{uri}")
            }
            Some(EventType::FactAdded) | Some(EventType::FactReplaced) => {
                let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("");
                let claim = payload.get("claim").and_then(Value::as_str).unwrap_or("");
                format!("fact:{kind}:{}", claim_id(claim))
            }
            _ => continue,
        };
        groups.entry(key).or_default().push(proposal_hash.clone());
    }
    groups.retain(|_, hashes| hashes.len() > 1);
    groups
}
