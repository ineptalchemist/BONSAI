//! Deterministic convention checks over the fold (plus the log for the batch
//! audit). A convention is *reported*, never gate-enforced. Ported to match the
//! Python reference's codes, subjects, and messages exactly, except
//! `choice-uncited` — added after the reference was archived (D87 leaves a
//! choice's cites optional, so this is a completeness hint, never an error).

use std::collections::HashMap;

use bonsai_substrate::events::{ArtifactKind, EventType, FactKind};
use bonsai_substrate::log::Log;

use crate::batch::batch_token;
use crate::fold::{lineage_component, Fold};
use crate::schema::{schema_filings, SchemaFiling};

const ERROR: &str = "error";
const WARNING: &str = "warning";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub code: String,
    pub subject: String,
    pub message: String,
    pub severity: String,
}

impl Violation {
    fn error(code: &str, subject: &str, message: &str) -> Violation {
        Violation {
            code: code.to_string(),
            subject: subject.to_string(),
            message: message.to_string(),
            severity: ERROR.to_string(),
        }
    }
    fn warning(code: &str, subject: &str, message: &str) -> Violation {
        Violation {
            code: code.to_string(),
            subject: subject.to_string(),
            message: message.to_string(),
            severity: WARNING.to_string(),
        }
    }
    fn sort_key(&self) -> (u8, &str, &str) {
        let rank = if self.severity == ERROR { 0 } else if self.severity == WARNING { 1 } else { 2 };
        (rank, self.code.as_str(), self.subject.as_str())
    }
}

fn filed_under_live_topic(folded: &Fold, digest: &str) -> bool {
    let component = lineage_component(digest, &folded.superseded_by);
    folded
        .membership
        .values()
        .any(|members| !component.is_disjoint(members))
}

fn unfiled_schemas(folded: &Fold) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut seen: std::collections::HashSet<Vec<String>> = std::collections::HashSet::new();
    for (digest, artifact) in &folded.artifacts {
        if artifact.kind != Some(ArtifactKind::Schema) {
            continue;
        }
        let component = lineage_component(digest, &folded.superseded_by);
        let mut key: Vec<String> = component.iter().cloned().collect();
        key.sort();
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key.clone());
        if filed_under_live_topic(folded, digest) {
            continue;
        }
        let mut sorted: Vec<String> = component.iter().cloned().collect();
        sorted.sort();
        let head = sorted
            .into_iter()
            .find(|member| {
                folded
                    .artifacts
                    .get(member)
                    .map(|a| a.current)
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| digest.clone());
        violations.push(Violation::error(
            "schema-unfiled",
            &head,
            "a schema is filed in no live topic",
        ));
    }
    violations
}

fn ambiguous_violation(topic_id: &str, topic_filings: &[SchemaFiling]) -> Option<Violation> {
    if topic_filings.len() < 2 {
        return None;
    }
    let filed_sets: Vec<std::collections::HashSet<&String>> = topic_filings
        .iter()
        .map(|f| f.filed.iter().collect())
        .collect();
    let forked = (0..filed_sets.len())
        .any(|i| ((i + 1)..filed_sets.len()).any(|j| !filed_sets[i].is_disjoint(&filed_sets[j])));
    let heads: Vec<String> = topic_filings
        .iter()
        .map(|f| f.head[..f.head.len().min(12)].to_string())
        .collect();
    let what = if forked { "one document forked into" } else { "unrelated" };
    Some(Violation::error(
        "schema-ambiguous",
        topic_id,
        &format!("{} schema heads ({what}: {})", topic_filings.len(), heads.join(", ")),
    ))
}

fn ambiguous_topics(filings: &HashMap<String, Vec<SchemaFiling>>) -> Vec<Violation> {
    let mut violations = Vec::new();
    for (topic_id, topic_filings) in filings {
        if let Some(v) = ambiguous_violation(topic_id, topic_filings) {
            violations.push(v);
        }
    }
    violations
}

fn kind_drift(folded: &Fold) -> Vec<Violation> {
    let mut violations = Vec::new();
    let mut seen: std::collections::HashSet<Vec<String>> = std::collections::HashSet::new();
    for (digest, artifact) in &folded.artifacts {
        if !artifact.current || artifact.kind == Some(ArtifactKind::Schema) {
            continue;
        }
        let component = lineage_component(digest, &folded.superseded_by);
        let mut key: Vec<String> = component.iter().cloned().collect();
        key.sort();
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        let drift = component.iter().any(|member| {
            folded
                .artifacts
                .get(member)
                .map(|a| a.kind == Some(ArtifactKind::Schema))
                .unwrap_or(false)
        });
        if drift {
            violations.push(Violation::warning(
                "schema-kind-drift",
                digest,
                "the current head is not a schema but its lineage contains one",
            ));
        }
    }
    violations
}

fn store_schema_missing(
    folded: &Fold,
    filings: &HashMap<String, Vec<SchemaFiling>>,
) -> Vec<Violation> {
    if filings.contains_key("_root") {
        return Vec::new();
    }
    let message = if folded.topics.contains_key("_root") {
        "no schema is filed at the store root topic '_root'"
    } else {
        "the store root topic '_root' does not exist"
    };
    vec![Violation::warning("store-schema-missing", "_root", message)]
}

fn lineage_dangling(folded: &Fold) -> Vec<Violation> {
    let mut violations = Vec::new();
    for artifact in folded.artifacts.values() {
        if let Some(target) = &artifact.supersedes {
            if !folded.artifacts.contains_key(target) {
                violations.push(Violation::warning(
                    "lineage-dangling",
                    &artifact.digest,
                    &format!(
                        "supersedes names an artifact that is not live: {}",
                        &target[..target.len().min(12)]
                    ),
                ));
            }
        }
    }
    for belief in folded.beliefs.values() {
        if let Some(target) = &belief.supersedes {
            if !folded.beliefs.contains_key(target) {
                violations.push(Violation::warning(
                    "lineage-dangling",
                    &belief.digest,
                    &format!(
                        "supersedes names a belief that is not live: {}",
                        &target[..target.len().min(12)]
                    ),
                ));
            }
        }
    }
    violations
}

fn document_forks(folded: &Fold) -> Vec<Violation> {
    let mut current: HashMap<&str, Vec<&String>> = HashMap::new();
    for (digest, artifact) in &folded.artifacts {
        if let Some(uri) = artifact.source_uri.as_deref() {
            if artifact.current {
                current.entry(uri).or_default().push(digest);
            }
        }
    }
    let mut violations = Vec::new();
    for (uri, heads) in &current {
        if heads.len() < 2 {
            continue;
        }
        let mut sorted: Vec<String> = heads
            .iter()
            .map(|h| h[..h.len().min(12)].to_string())
            .collect();
        sorted.sort();
        violations.push(Violation::warning(
            "document-fork",
            uri,
            &format!(
                "{} current heads for one document: {}",
                heads.len(),
                sorted.join(", ")
            ),
        ));
    }
    violations
}

/// Choices whose reasoning no link grounds to a document (D87). A `choice`
/// carries a required `reasonText`, but `cite`-style links to the decision or
/// source that justifies it are optional — so a hit is a *hint*, not an error.
fn choice_uncited(folded: &Fold) -> Vec<Violation> {
    let cited: std::collections::HashSet<&str> =
        folded.links.iter().map(|link| link.claim.as_str()).collect();
    let mut violations = Vec::new();
    for ((kind, _claim_id), fact) in &folded.facts {
        if *kind != FactKind::Choice {
            continue;
        }
        if cited.contains(fact.claim_id.as_str()) {
            continue;
        }
        violations.push(Violation::warning(
            "choice-uncited",
            &fact.claim_id,
            &format!("choice {:?} has no link grounding its reasoning", fact.claim),
        ));
    }
    violations
}

fn batch_findings(log: &Log, limit_seq: u64) -> Vec<Violation> {
    let mut groups: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut planned: HashMap<String, i64> = HashMap::new();
    for event in log.events() {
        if event.event_type != EventType::Approval || event.seq > limit_seq {
            continue;
        }
        let Some(token) = event.payload.get("batch").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let accepted_hash = event.payload.get("event").and_then(serde_json::Value::as_str).unwrap_or("");
        let accepted_type = log
            .get_by_hash(accepted_hash)
            .map(|e| e.event_type.as_str().to_string())
            .unwrap_or_else(|| "?".to_string());
        groups
            .entry(token.to_string())
            .or_default()
            .push((event.payload["proposal"].as_str().unwrap_or("").to_string(), accepted_type));
        if let Some(size) = event.payload.get("batch_size").and_then(serde_json::Value::as_i64) {
            planned.insert(token.to_string(), size);
        }
    }

    let mut violations = Vec::new();
    for (token, approvals) in &groups {
        let mut types: Vec<&str> = approvals.iter().map(|(_, t)| t.as_str()).collect();
        types.sort();
        types.dedup();
        if types.len() > 1 {
            violations.push(Violation::error(
                "batch-type-mismatch",
                token,
                &format!("{} event types share one batch token: {}", types.len(), types.join(", ")),
            ));
        }
        if let Some(expected) = planned.get(token) {
            if approvals.len() as i64 == *expected {
                let proposals: Vec<String> = approvals.iter().map(|(p, _)| p.clone()).collect();
                if batch_token(&proposals, &[]) != *token {
                    violations.push(Violation::error(
                        "batch-token-mismatch",
                        token,
                        "the token does not recompute from the landed proposals",
                    ));
                }
            }
        }
    }
    violations
}

/// Every schema-convention, lineage, and batch finding, deterministically.
pub fn check(folded: &Fold, log: Option<&Log>) -> Vec<Violation> {
    let filings = schema_filings(folded);
    let mut violations = unfiled_schemas(folded);
    violations.extend(ambiguous_topics(&filings));
    violations.extend(kind_drift(folded));
    violations.extend(store_schema_missing(folded, &filings));
    violations.extend(lineage_dangling(folded));
    violations.extend(document_forks(folded));
    violations.extend(choice_uncited(folded));
    if let Some(log) = log {
        violations.extend(batch_findings(log, folded.seq));
    }
    violations.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    violations
}

/// The per-topic schema check: exactly one schema document, or a report.
pub fn check_topic(folded: &Fold, topic_id: &str) -> Vec<Violation> {
    let filings = schema_filings(folded)
        .remove(topic_id)
        .unwrap_or_default();
    if filings.is_empty() {
        return vec![Violation::warning(
            "topic-schema-missing",
            topic_id,
            "no schema is filed in this topic",
        )];
    }
    match ambiguous_violation(topic_id, &filings) {
        Some(v) => vec![v],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::{Fact, Fold, Link};
    use bonsai_substrate::events::LinkRelation;
    use bonsai_substrate::identity::Span;

    fn choice(claim_id: &str, claim: &str) -> Fact {
        Fact {
            claim_id: claim_id.to_string(),
            claim: claim.to_string(),
            kind: FactKind::Choice,
            value: serde_json::json!("x"),
            cites: None,
            author: "human".to_string(),
            seq: 1,
            reason_text: Some("because".to_string()),
        }
    }

    fn choice_hits(folded: &Fold) -> Vec<Violation> {
        check(folded, None)
            .into_iter()
            .filter(|v| v.code == "choice-uncited")
            .collect()
    }

    #[test]
    fn uncited_choice_is_flagged() {
        let mut folded = Fold::default();
        folded
            .facts
            .insert((FactKind::Choice, "cid-a".into()), choice("cid-a", "release strategy"));
        let hits = choice_hits(&folded);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].severity, "warning");
        assert_eq!(hits[0].subject, "cid-a");
        assert!(hits[0].message.contains("release strategy"));
    }

    #[test]
    fn cited_choice_is_quiet() {
        let mut folded = Fold::default();
        folded
            .facts
            .insert((FactKind::Choice, "cid-a".into()), choice("cid-a", "release strategy"));
        folded.links.push(Link {
            claim: "cid-a".into(),
            target: Span::new("ab".repeat(32), 0, 2).unwrap(),
            relation: LinkRelation::Supports,
            author: "human".into(),
            seq: 2,
            target_kind: None,
        });
        assert!(choice_hits(&folded).is_empty());
    }

    #[test]
    fn value_fact_is_ignored() {
        let mut folded = Fold::default();
        let mut fact = choice("cid-v", "deploy target");
        fact.kind = FactKind::Value;
        folded.facts.insert((FactKind::Value, "cid-v".into()), fact);
        assert!(choice_hits(&folded).is_empty());
    }

    #[test]
    fn link_to_another_claim_does_not_satisfy() {
        let mut folded = Fold::default();
        folded
            .facts
            .insert((FactKind::Choice, "cid-a".into()), choice("cid-a", "release strategy"));
        folded.links.push(Link {
            claim: "cid-other".into(),
            target: Span::new("cd".repeat(32), 0, 1).unwrap(),
            relation: LinkRelation::Supports,
            author: "human".into(),
            seq: 2,
            target_kind: None,
        });
        assert_eq!(choice_hits(&folded).len(), 1);
    }
}
