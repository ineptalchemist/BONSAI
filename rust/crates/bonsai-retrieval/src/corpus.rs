//! The ranking corpus: one record walker, one statistics shape. Search and
//! recall must agree about which records exist and what text each one carries.

use std::collections::{HashMap, HashSet};

use bonsai_projection::fold::Fold;
use bonsai_substrate::events::FactKind;
use bonsai_substrate::identity::py_repr_float;

use crate::text::tokens;

/// Python ``str()`` of a fact value (a JSON scalar): ``True``/``False``,
/// integer decimal, float repr, or the bare string.
fn fact_value_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::Bool(true) => "True".to_string(),
        serde_json::Value::Bool(false) => "False".to_string(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => {
            let text = n.to_string();
            if text.contains('.') || text.contains('e') || text.contains('E') {
                py_repr_float(n.as_f64().unwrap_or(0.0))
            } else {
                text
            }
        }
        _ => String::new(),
    }
}

/// The record types the read surface understands, in their reporting order.
pub const TYPES: [&str; 4] = ["belief", "artifact", "fact", "topic"];

/// Field precedence for a tie between fields.
pub const FIELD_ORDER: [&str; 7] = [
    "prose", "source_uri", "claim", "value", "reasonText", "name", "id",
];

/// One rankable record: its identity, its text, and its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub r#type: &'static str,
    pub key: String,
    pub seq: u64,
    pub fields: HashMap<&'static str, Vec<String>>,
    pub size: usize,
}

/// Corpus statistics for one snapshot: what BM25 needs, plus diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub documents: u64,
    pub average_length: HashMap<&'static str, f64>,
    pub document_frequency: HashMap<String, u64>,
    pub corpus_bytes: u64,
    pub max_document_bytes: u64,
}

/// A record that contains at least one query term.
#[derive(Debug, Clone, PartialEq)]
pub struct Posting {
    pub record: Record,
    pub terms: HashMap<String, HashMap<&'static str, u64>>,
    pub lengths: HashMap<&'static str, u64>,
}

/// Combine ``only`` and ``kinds``; a kind filter implies artifacts only.
pub fn resolve_scope(only: Option<&HashSet<&str>>, kinds: Option<&HashSet<&str>>) -> HashSet<&'static str> {
    let mut wanted: HashSet<&'static str> = match only {
        None => TYPES.iter().copied().collect(),
        Some(only) => only.iter().filter_map(|s| TYPES.iter().find(|t| *t == s).copied()).collect(),
    };
    if kinds.is_some() {
        // A kind filter implies artifacts only. The reference raises when
        // `only` also names a non-artifact type; the CLI validates first.
        wanted.retain(|t| *t == "artifact");
    }
    wanted
}

fn decode(data: Vec<u8>) -> String {
    String::from_utf8_lossy(&data).into_owned()
}

/// Every live record in scope, in the fold's deterministic order.
pub fn records<F>(
    folded: &Fold,
    resolve: F,
    only: Option<&HashSet<&str>>,
    kinds: Option<&HashSet<&str>>,
) -> Vec<Record>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let wanted = resolve_scope(only, kinds);
    let mut out = Vec::new();

    if wanted.contains("belief") {
        for (digest, belief) in &folded.beliefs {
            if let Some(blob) = resolve(digest) {
                let size = blob.len();
                out.push(Record {
                    r#type: "belief",
                    key: digest.clone(),
                    seq: belief.seq,
                    fields: [("prose", vec![decode(blob)])].into_iter().collect(),
                    size,
                });
            }
        }
    }

    if wanted.contains("artifact") {
        for (digest, artifact) in &folded.artifacts {
            if let Some(kinds) = kinds {
                if artifact.kind.map(|k| !kinds.contains(k.as_str())).unwrap_or(true) {
                    continue;
                }
            }
            let blob = resolve(digest);
            let mut fields: HashMap<&'static str, Vec<String>> = HashMap::new();
            if let Some(blob) = &blob {
                fields.insert("prose", vec![decode(blob.clone())]);
            }
            if let Some(uri) = &artifact.source_uri {
                if !uri.is_empty() {
                    fields.insert("source_uri", vec![uri.clone()]);
                }
            }
            if fields.is_empty() {
                continue;
            }
            let size = blob.as_ref().map(|b| b.len()).unwrap_or(0);
            out.push(Record {
                r#type: "artifact",
                key: digest.clone(),
                seq: artifact.seq,
                fields,
                size,
            });
        }
    }

    if wanted.contains("fact") {
        for ((kind, claim_id), fact) in &folded.facts {
            if matches!(kind, FactKind::Membership | FactKind::Track) {
                continue;
            }
            let value = fact_value_text(&fact.value);
            let mut fields: HashMap<&'static str, Vec<String>> = HashMap::new();
            fields.insert("claim", vec![fact.claim.clone()]);
            fields.insert("value", vec![value]);
            if let Some(reason) = &fact.reason_text {
                fields.insert("reasonText", vec![reason.clone()]);
            }
            out.push(Record {
                r#type: "fact",
                key: format!("{}:{claim_id}", kind.as_str()),
                seq: fact.seq,
                fields,
                size: 0,
            });
        }
    }

    if wanted.contains("topic") {
        let mut extra_names: HashMap<String, Vec<String>> = HashMap::new();
        for (name, topic_id) in &folded.names {
            extra_names.entry(topic_id.clone()).or_default().push(name.clone());
        }
        for (topic_id, topic) in &folded.topics {
            let mut chunks: Vec<String> = Vec::new();
            if let Some(name) = &topic.name {
                chunks.push(name.clone());
            }
            chunks.extend(
                extra_names
                    .get(topic_id)
                    .map(|names| {
                        names
                            .iter()
                            .filter(|n| Some(*n) != topic.name.as_ref())
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            );
            out.push(Record {
                r#type: "topic",
                key: topic_id.clone(),
                seq: 0,
                fields: [("id", vec![topic_id.clone()]), ("name", chunks)].into_iter().collect(),
                size: 0,
            });
        }
    }

    out
}

/// The linear corpus: one pass over records, no index, no cache.
#[derive(Debug, Clone)]
pub struct ScanCorpus {
    pub source: Vec<Record>,
}

impl ScanCorpus {
    pub fn snapshot(&self, terms: &HashSet<String>) -> (Stats, Vec<Posting>) {
        let wanted = terms;
        let mut postings: Vec<Posting> = Vec::new();
        let mut frequency: HashMap<String, u64> = wanted.iter().map(|t| (t.clone(), 0)).collect();
        let mut totals: HashMap<&'static str, u64> = HashMap::new();
        let mut documents = 0u64;
        let mut corpus_bytes = 0u64;
        let mut max_document_bytes = 0u64;

        for record in &self.source {
            documents += 1;
            corpus_bytes += record.size as u64;
            max_document_bytes = max_document_bytes.max(record.size as u64);
            if wanted.is_empty() {
                continue;
            }
            let mut lengths: HashMap<&'static str, u64> = HashMap::new();
            let mut matched: HashMap<String, HashMap<&'static str, u64>> = HashMap::new();
            for field in FIELD_ORDER {
                let Some(chunks) = record.fields.get(field) else {
                    continue;
                };
                let mut count = 0u64;
                for chunk in chunks {
                    for token in tokens(chunk) {
                        count += 1;
                        if wanted.contains(&token) {
                            let per_field = matched.entry(token.clone()).or_default();
                            *per_field.entry(field).or_insert(0) += 1;
                        }
                    }
                }
                lengths.insert(field, count);
                *totals.entry(field).or_insert(0) += count;
            }
            if matched.is_empty() {
                continue;
            }
            for term in matched.keys() {
                *frequency.get_mut(term).unwrap() += 1;
            }
            postings.push(Posting {
                record: record.clone(),
                terms: matched,
                lengths,
            });
        }

        let average = if documents == 0 {
            HashMap::new()
        } else {
            totals
                .into_iter()
                .map(|(field, total)| (field, total as f64 / documents as f64))
                .collect()
        };
        (
            Stats {
                documents,
                average_length: average,
                document_frequency: frequency,
                corpus_bytes,
                max_document_bytes,
            },
            postings,
        )
    }
}
