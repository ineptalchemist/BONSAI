//! Deterministic, model-free search over the fold: a filter, not a ranker.
//! Reports records whose text matches the query, in a fixed, reproducible
//! order. Char-index arithmetic matches the Python reference (snippets and
//! clipping operate on characters, not bytes).

use std::collections::{HashMap, HashSet};

use bonsai_projection::fold::{
    artifact_provenance_key, belief_provenance_key, fact_provenance_key, Fold, Provenance,
};
use bonsai_substrate::events::FactKind;
use serde_json::Value;

use crate::corpus::{records, Record, FIELD_ORDER};
use crate::text::{token_spans, tokens};

fn type_order(t: &str) -> u8 {
    match t {
        "belief" => 0,
        "artifact" => 1,
        "fact" => 2,
        _ => 3,
    }
}

const SNIPPET_RADIUS: usize = 60;
const CLIP: usize = 160;

/// One matching record, with the field that matched and its evidence.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub r#type: &'static str,
    pub seq: u64,
    pub matched_field: &'static str,
    pub snippet: String,
    pub digest: Option<String>,
    pub claim: Option<String>,
    pub claim_id: Option<String>,
    pub topic_id: Option<String>,
    pub standing: Option<String>,
    pub value: Option<Value>,
    pub name: Option<String>,
    pub source_uri: Option<String>,
    pub kind: Option<String>,
    pub sensitivity: Option<String>,
    pub origin: Option<String>,
    pub authority: Option<String>,
    pub approved_by: Option<String>,
    /// Whether this record is the live (current) version of its document
    /// (artifact/belief only; absent for facts and topics).
    pub current: Option<bool>,
}

impl Hit {
    fn sort_key(&self) -> (u8, u64, String) {
        let identity = self
            .digest
            .clone()
            .or_else(|| self.claim_id.clone())
            .or_else(|| self.topic_id.clone())
            .unwrap_or_default();
        (type_order(self.r#type), self.seq, identity)
    }
}

fn contains(haystack: &str, needle: &str, case_sensitive: bool) -> Option<usize> {
    if case_sensitive {
        haystack.find(needle).map(|b| haystack[..b].chars().count())
    } else {
        let h = haystack.to_lowercase();
        let n = needle.to_lowercase();
        h.find(&n).map(|b| h[..b].chars().count())
    }
}

fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn char_window(s: &str, start: usize, end: usize) -> String {
    s.chars().skip(start).take(end - start).collect()
}

/// Collapse whitespace and keep at most ``limit`` characters (chars, not bytes).
pub fn clip(text: &str) -> String {
    clip_limit(text, CLIP)
}

fn clip_limit(text: &str, limit: usize) -> String {
    let c = collapsed(text);
    if c.chars().count() > limit {
        let mut s: String = c.chars().take(limit).collect();
        s.push_str("...");
        s
    } else {
        c
    }
}

fn snippet(text: &str, query: &str, case_sensitive: bool) -> String {
    let c = collapsed(text);
    match contains(&c, query, case_sensitive) {
        None => clip_limit(&c, CLIP),
        Some(index) => {
            let len = c.chars().count();
            let start = index.saturating_sub(SNIPPET_RADIUS);
            let end = (index + query.chars().count() + SNIPPET_RADIUS).min(len);
            let prefix = if start > 0 { "..." } else { "" };
            let suffix = if end < len { "..." } else { "" };
            format!("{prefix}{}{suffix}", char_window(&c, start, end))
        }
    }
}

pub fn terms_snippet(text: &str, terms: &HashSet<String>) -> String {
    let c = collapsed(text);
    for (start, end, token) in token_spans(&c) {
        if terms.contains(&token) {
            let len = c.chars().count();
            let window_start = start.saturating_sub(SNIPPET_RADIUS);
            let window_end = (end + SNIPPET_RADIUS).min(len);
            let prefix = if window_start > 0 { "..." } else { "" };
            let suffix = if window_end < len { "..." } else { "" };
            return format!("{prefix}{}{suffix}", char_window(&c, window_start, window_end));
        }
    }
    clip_limit(&c, CLIP)
}

fn field_terms(chunks: &[String], terms: &HashSet<String>) -> HashSet<String> {
    let mut found = HashSet::new();
    for chunk in chunks {
        for token in tokens(chunk) {
            if terms.contains(&token) {
                found.insert(token);
            }
        }
    }
    found
}

pub fn matched_chunk(chunks: &[String], terms: &HashSet<String>) -> String {
    let mut best = chunks.first().cloned().unwrap_or_default();
    let mut best_count: i64 = -1;
    for chunk in chunks {
        let count = field_terms(std::slice::from_ref(chunk), terms).len() as i64;
        if count > best_count {
            best = chunk.clone();
            best_count = count;
        }
    }
    best
}

fn sensitivity(folded: &Fold, digest: &str) -> Option<String> {
    match folded.sensitivity.get(digest) {
        None => None,
        Some(level) => Some(level.clone().unwrap_or_default()),
    }
}

fn provenance_for<'a>(folded: &'a Fold, record: &Record) -> Option<&'a Provenance> {
    match record.r#type {
        "belief" => folded.provenance.get(&belief_provenance_key(&record.key)),
        "artifact" => folded.provenance.get(&artifact_provenance_key(&record.key)),
        "fact" => {
            let (kind_str, claim_id) = record.key.split_once(':')?;
            let kind = FactKind::from_str(kind_str)?;
            folded.provenance.get(&fact_provenance_key(kind, claim_id))
        }
        _ => None,
    }
}

/// Build a hit from the fold — the one constructor both matchers use.
pub fn make_hit(folded: &Fold, record: &Record, matched_field: &'static str, snippet: String) -> Hit {
    let prov = provenance_for(folded, record);
    let (origin, authority, approved_by) = match prov {
        Some(p) => (
            Some(p.origin.clone()),
            Some(p.authority.clone()),
            p.approved_by.clone(),
        ),
        None => (None, None, None),
    };
    let base = Hit {
        r#type: record.r#type,
        seq: record.seq,
        matched_field,
        snippet,
        digest: None,
        claim: None,
        claim_id: None,
        topic_id: None,
        standing: None,
        value: None,
        name: None,
        source_uri: None,
        kind: None,
        sensitivity: None,
        origin,
        authority,
        approved_by,
        current: None,
    };
    match record.r#type {
        "belief" => {
            let belief = &folded.beliefs[&record.key];
            Hit {
                digest: Some(record.key.clone()),
                standing: Some(belief.standing.clone()),
                sensitivity: sensitivity(folded, &record.key),
                current: Some(belief.current),
                ..base
            }
        }
        "artifact" => {
            let artifact = &folded.artifacts[&record.key];
            Hit {
                digest: Some(record.key.clone()),
                source_uri: artifact.source_uri.clone(),
                kind: artifact.kind.map(|k| k.as_str().to_string()),
                sensitivity: sensitivity(folded, &record.key),
                current: Some(artifact.current),
                ..base
            }
        }
        "fact" => {
            let (kind_str, claim_id) = record.key.split_once(':').unwrap();
            let fact = &folded.facts[&(FactKind::from_str(kind_str).unwrap(), claim_id.to_string())];
            Hit {
                claim: Some(fact.claim.clone()),
                claim_id: Some(fact.claim_id.clone()),
                value: Some(fact.value.clone()),
                sensitivity: sensitivity(folded, &fact.claim_id),
                ..base
            }
        }
        _ => {
            let topic = &folded.topics[&record.key];
            Hit {
                topic_id: Some(record.key.clone()),
                name: topic.name.clone(),
                ..base
            }
        }
    }
}

fn phrase_hits<F>(
    folded: &Fold,
    resolve: &F,
    query: &str,
    only: Option<&HashSet<&str>>,
    kinds: Option<&HashSet<&str>>,
    case_sensitive: bool,
) -> Vec<Hit>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let mut hits = Vec::new();
    for record in records(folded, resolve, only, kinds) {
        let fields = &record.fields;
        let matched: Option<(&'static str, String)> = match record.r#type {
            "belief" => {
                let prose = &fields["prose"][0];
                if contains(prose, query, case_sensitive).is_some() {
                    Some(("prose", snippet(prose, query, case_sensitive)))
                } else {
                    None
                }
            }
            "artifact" => {
                let uri = fields.get("source_uri").map(|v| v[0].clone()).unwrap_or_default();
                if !uri.is_empty() && contains(&uri, query, case_sensitive).is_some() {
                    Some(("source_uri", clip_limit(&uri, CLIP)))
                } else if let Some(prose) = fields.get("prose") {
                    if contains(&prose[0], query, case_sensitive).is_some() {
                        Some(("prose", snippet(&prose[0], query, case_sensitive)))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            "fact" => {
                let claim = &fields["claim"][0];
                let value = &fields["value"][0];
                let reasons = fields.get("reasonText");
                if contains(claim, query, case_sensitive).is_some() {
                    Some(("claim", clip_limit(claim, CLIP)))
                } else if contains(value, query, case_sensitive).is_some() {
                    Some(("value", clip_limit(value, CLIP)))
                } else if let Some(reasons) = reasons {
                    if contains(&reasons[0], query, case_sensitive).is_some() {
                        Some(("reasonText", snippet(&reasons[0], query, case_sensitive)))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => {
                if contains(&record.key, query, case_sensitive).is_some() {
                    Some(("id", clip_limit(&record.key, CLIP)))
                } else {
                    let mut found = None;
                    for name in &fields["name"] {
                        if contains(name, query, case_sensitive).is_some() {
                            found = Some(("name", clip_limit(name, CLIP)));
                            break;
                        }
                    }
                    found
                }
            }
        };
        if let Some((field, snip)) = matched {
            hits.push(make_hit(folded, &record, field, snip));
        }
    }
    hits
}

fn terms_hits<F>(
    folded: &Fold,
    resolve: &F,
    terms: &[String],
    only: Option<&HashSet<&str>>,
    kinds: Option<&HashSet<&str>>,
    require_all: bool,
) -> Vec<Hit>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let wanted: HashSet<String> = terms.iter().cloned().collect();
    let mut hits = Vec::new();
    for record in records(folded, resolve, only, kinds) {
        let mut per_field: HashMap<&'static str, HashSet<String>> = HashMap::new();
        let mut best_chunk: HashMap<&'static str, String> = HashMap::new();
        for field in FIELD_ORDER {
            let Some(chunks) = record.fields.get(field).filter(|c| !c.is_empty()) else {
                continue;
            };
            let mut found: HashSet<String> = HashSet::new();
            let mut chunk = chunks[0].clone();
            let mut chunk_count: i64 = -1;
            for candidate in chunks {
                let candidate_terms = field_terms(std::slice::from_ref(candidate), &wanted);
                found.extend(candidate_terms.iter().cloned());
                if (candidate_terms.len() as i64) > chunk_count {
                    chunk = candidate.clone();
                    chunk_count = candidate_terms.len() as i64;
                }
            }
            per_field.insert(field, found);
            best_chunk.insert(field, chunk);
        }

        let mut present: HashSet<String> = HashSet::new();
        for found in per_field.values() {
            present.extend(found.iter().cloned());
        }
        if require_all {
            if !wanted.is_subset(&present) {
                continue;
            }
        } else if present.is_empty() {
            continue;
        }

        let mut matched_field: &'static str = "";
        let mut best_count = 0;
        for field in FIELD_ORDER {
            let count = per_field.get(field).map(|s| s.len()).unwrap_or(0);
            if count > best_count {
                matched_field = field;
                best_count = count;
            }
        }

        let snippet_source = &best_chunk[matched_field];
        let snip = if matched_field == "prose" {
            terms_snippet(snippet_source, &wanted)
        } else {
            clip_limit(snippet_source, CLIP)
        };
        hits.push(make_hit(folded, &record, matched_field, snip));
    }
    hits
}

/// Find records whose text matches ``query``; ordered, never ranked.
#[allow(clippy::too_many_arguments)]
pub fn search<F>(
    folded: &Fold,
    resolve: &F,
    query: &str,
    only: Option<&HashSet<&str>>,
    kinds: Option<&HashSet<&str>>,
    origins: Option<&HashSet<&str>>,
    approved: Option<bool>,
    match_: &str,
    any_terms: bool,
    case_sensitive: bool,
) -> Vec<Hit>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    if query.is_empty() {
        return Vec::new();
    }
    let query_terms = tokens(query);
    let mut mode = match_.to_string();
    if mode == "terms" && query_terms.is_empty() {
        mode = "phrase".to_string();
    }

    let mut hits = if mode == "phrase" {
        phrase_hits(folded, resolve, query, only, kinds, case_sensitive)
    } else {
        terms_hits(folded, resolve, &query_terms, only, kinds, !any_terms)
    };

    if let Some(origins) = origins {
        hits.retain(|h| h.origin.as_deref().map(|o| origins.contains(o)).unwrap_or(false));
    }
    if let Some(approved) = approved {
        hits.retain(|h| h.approved_by.is_some() == approved);
    }

    hits.sort_by(|a, b| {
        let ak = a.sort_key();
        let bk = b.sort_key();
        // ascending type, descending seq, ascending identity
        ak.0.cmp(&bk.0)
            .then_with(|| bk.1.cmp(&ak.1))
            .then_with(|| ak.2.cmp(&bk.2))
    });
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_returns_a_char_index() {
        // The match starts after three three-byte characters: char index 4,
        // byte index 10. Snippet windows are built in chars, so returning a
        // byte index here would shift (or split) the window on mixed text.
        assert_eq!(contains("日本語 retrieval", "retrieval", true), Some(4));
        assert_eq!(contains("日本語 Retrieval", "retrieval", false), Some(4));
        assert_eq!(contains("abc", "zzz", true), None);
    }
}
