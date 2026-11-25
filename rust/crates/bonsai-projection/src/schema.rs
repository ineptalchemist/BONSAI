//! Schema projection: the current schema for a scope, derived from the fold.
//! A schema's scope is its membership (D64); ``_root`` is a name convention.

use std::collections::{HashMap, HashSet, VecDeque};

use bonsai_substrate::events::ArtifactKind;

use crate::fold::{resolved_items, Fold};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaFiling {
    pub topic_id: String,
    pub head: String,
    pub filed: Vec<String>,
}

/// More than one schema document is filed in a topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbiguousSchema {
    pub topic_id: String,
    pub heads: Vec<String>,
}

impl std::fmt::Display for AmbiguousSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "topic {:?} has {} schema heads: {}",
            self.topic_id,
            self.heads.len(),
            self.heads.join(", ")
        )
    }
}

fn topic_filings(folded: &Fold, topic_id: &str) -> Vec<SchemaFiling> {
    let mut filings: Vec<SchemaFiling> = Vec::new();
    for (head, filed) in resolved_items(folded, topic_id) {
        if let Some(artifact) = folded.artifacts.get(&head) {
            if artifact.kind == Some(ArtifactKind::Schema) {
                let mut filed: Vec<String> = filed.into_iter().collect();
                filed.sort();
                filings.push(SchemaFiling {
                    topic_id: topic_id.to_string(),
                    head,
                    filed,
                });
            }
        }
    }
    filings.sort_by(|a, b| a.head.cmp(&b.head));
    filings
}

/// topic id -> its schema filings, each resolved to the current head.
pub fn schema_filings(folded: &Fold) -> HashMap<String, Vec<SchemaFiling>> {
    let mut result = HashMap::new();
    for topic_id in folded.topics.keys() {
        let filings = topic_filings(folded, topic_id);
        if !filings.is_empty() {
            result.insert(topic_id.clone(), filings);
        }
    }
    result
}

/// The single schema for a topic, or None; raises on two or more.
pub fn schema_for(folded: &Fold, topic_id: &str) -> Result<Option<SchemaFiling>, AmbiguousSchema> {
    let filings = topic_filings(folded, topic_id);
    if filings.len() > 1 {
        return Err(AmbiguousSchema {
            topic_id: topic_id.to_string(),
            heads: filings.iter().map(|f| f.head.clone()).collect(),
        });
    }
    Ok(filings.into_iter().next())
}

/// The schema filed at the conventional root topic ``_root``.
pub fn store_schema(folded: &Fold) -> Result<Option<SchemaFiling>, AmbiguousSchema> {
    if !folded.topics.contains_key("_root") {
        return Ok(None);
    }
    schema_for(folded, "_root")
}

/// A schema plus the topic it is filed at. ``scope`` is the topic whose
/// membership carries the schema; for a topic without one of its own it is the
/// nearest ancestor that has one (the group's umbrella, or ``_root``).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSchema {
    pub filing: SchemaFiling,
    pub scope: String,
}

/// The schema governing a topic: its own, else the nearest ancestor's (BFS so
/// the closest scope wins), else none. Ambiguity anywhere up the chain is
/// reported rather than silently skipped.
pub fn effective_schema(
    folded: &Fold,
    topic_id: &str,
) -> Result<Option<EffectiveSchema>, AmbiguousSchema> {
    if let Some(filing) = schema_for(folded, topic_id)? {
        return Ok(Some(EffectiveSchema {
            filing,
            scope: topic_id.to_string(),
        }));
    }
    let parents = parent_map(folded);
    let mut queue: VecDeque<String> = VecDeque::from(
        parents.get(topic_id).cloned().unwrap_or_default(),
    );
    let mut seen: HashSet<String> = HashSet::new();
    while let Some(scope) = queue.pop_front() {
        if !seen.insert(scope.clone()) {
            continue;
        }
        if let Some(filing) = schema_for(folded, &scope)? {
            return Ok(Some(EffectiveSchema { filing, scope }));
        }
        if let Some(ps) = parents.get(&scope) {
            queue.extend(ps.iter().cloned());
        }
    }
    Ok(None)
}

/// topic id -> its parent topic ids (inverted ``subtopics`` edges).
fn parent_map(folded: &Fold) -> HashMap<String, Vec<String>> {
    let mut parents: HashMap<String, Vec<String>> = HashMap::new();
    for (pid, topic) in &folded.topics {
        for child in &topic.subtopics {
            parents.entry(child.clone()).or_default().push(pid.clone());
        }
    }
    parents
}
