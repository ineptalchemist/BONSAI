//! Property tests for the retrieval layer: BM25F scoring, search/recall corpus
//! agreement, deterministic ordering, and snippet bounds.
//!
//! Every case builds a synthetic in-memory `Fold` from a compact plan (no
//! history, no SQLite) and checks the public `search`/`recall` surface against
//! an independent reference model over the same records and tokens.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bonsai_projection::fold::{Artifact, Belief, Fact, Fold, Topic};
use bonsai_retrieval::corpus::{records, ScanCorpus};
use bonsai_retrieval::recall::{rank, recall, recall_result, Rated, Scored};
use bonsai_retrieval::search::{search, Hit};
use bonsai_substrate::events::{ArtifactKind, FactKind};
use bonsai_substrate::identity::py_repr_float;
use proptest::prelude::*;
use serde_json::{json, Value};

// Production constants are pinned independently here rather than imported
// from the crate under test. A mutated field order, field weight, BM25F
// parameter, snippet radius, or clip limit must fail the oracle instead of
// moving along with production.
const ORACLE_FIELD_ORDER: [&str; 7] = [
    "prose",
    "source_uri",
    "claim",
    "value",
    "reasonText",
    "name",
    "id",
];
const ORACLE_FIELD_WEIGHTS: [(&str, f64); 7] = [
    ("prose", 1.0),
    ("source_uri", 2.0),
    ("claim", 2.0),
    ("value", 1.5),
    ("reasonText", 1.5),
    ("name", 2.0),
    ("id", 2.0),
];
const ORACLE_TYPES: [&str; 4] = ["belief", "artifact", "fact", "topic"];
const ORACLE_K1: f64 = 1.2;
const ORACLE_B: f64 = 0.75;
const ORACLE_SNIPPET_RADIUS: usize = 60;
const ORACLE_CLIP: usize = 160;
const SNIPPET_MAX_CHARS: usize = ORACLE_CLIP + 3;

// Small pools keep collisions, duplicate terms, and ties likely. Pieces include
// mixed case, punctuation, non-ASCII, and whitespace so snippets are exercised
// on char indices rather than bytes. Query terms include words absent from the
// body pool so `require_all`/`any_terms` see missing terms too.
const BODY_PIECES: &[&str] = &[
    "alpha",
    "beta",
    "gamma",
    "delta",
    "ALPHA",
    "Beta,",
    "x-alpha",
    "retrieval",
    "notes",
    "42",
    "na\u{ef}ve",
    "Stra\u{df}e",
    "\u{65e5}\u{672c}\u{8a9e}",
    "line\nbreak",
    " \t\n ",
    // Case-folding edges: İ expands to two chars when lowercased, and Σ
    // lowercases to final ς or medial σ from whole-string context.
    "\u{130}",
    "\u{130}stanbul",
    "\u{39f}\u{394}\u{39f}\u{3a3}",
    "\u{3bf}\u{3b4}\u{3bf}\u{3c2}",
    "\u{39f}\u{394}\u{39f}\u{3a3}\u{391}",
    "\u{39f}\u{394}\u{39f}\u{3a3}.",
    "\u{39f}\u{394}\u{39f}\u{3a3}\u{301}\u{391}",
];

const QUERY_TERMS: &[&str] = &[
    "alpha",
    "beta",
    "gamma",
    "delta",
    "ALPHA",
    "retrieval",
    "x",
    "notes",
    "missing",
    "zeta",
    "true",
    "false",
    "42",
];

const TIE_WORDS: &[&str] = &["alpha", "beta", "gamma", "delta"];

const PHRASE_QUERIES: &[&str] = &[
    "alpha",
    "ALPHA",
    "beta",
    "\u{65e5}\u{672c}\u{8a9e}",
    "alpha beta",
    "x-alpha",
    "na\u{ef}ve",
    "gamma",
    "delta",
    "i\u{307}",
    "\u{130}",
    "\u{130}stanbul",
    "\u{39f}\u{394}\u{39f}\u{3a3}",
    "\u{3bf}\u{3b4}\u{3bf}\u{3c2}",
    "\u{3bf}\u{3b4}\u{3bf}\u{3c2}.",
    "\u{3bf}\u{3b4}\u{3bf}\u{3c3}\u{301}\u{3b1}",
    "\u{3a3}",
    "\u{3c2}",
];

const FLOAT_VALUES: &[f64] = &[
    0.0, -0.0, 0.1, 1.5, -2.25, 2.0, 1e-5, 1e20, 42.125, 1e-6, 1e-7, -1e-7, 1.5e-10, -1.5e-10,
];

#[derive(Debug, Clone)]
enum JsonValuePlan {
    Text(Vec<usize>),
    Int(i64),
    Float(usize),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone)]
struct BeliefPlan {
    seq: u64,
    blob: Option<Vec<usize>>,
}

#[derive(Debug, Clone)]
struct ArtifactPlan {
    seq: u64,
    kind: u8,
    uri: Option<Vec<usize>>,
    blob: Option<Vec<usize>>,
}

#[derive(Debug, Clone)]
struct FactPlan {
    seq: u64,
    kind: u8,
    claim: Vec<usize>,
    value: JsonValuePlan,
    reason: Option<Vec<usize>>,
}

#[derive(Debug, Clone)]
struct TopicPlan {
    name: Option<Vec<usize>>,
}

#[derive(Debug, Clone)]
struct ExtraNamePlan {
    name: Vec<usize>,
    topic: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TieKind {
    None,
    SameType,
    CrossType,
    Both,
}

impl TieKind {
    fn has_same_type(self) -> bool {
        matches!(self, TieKind::SameType | TieKind::Both)
    }

    fn has_cross_type(self) -> bool {
        matches!(self, TieKind::CrossType | TieKind::Both)
    }
}

#[derive(Debug, Clone)]
struct ScopePlan {
    only: Option<u8>,
    kinds: Option<u8>,
}

#[derive(Debug, Clone)]
struct CorpusPlan {
    beliefs: Vec<BeliefPlan>,
    artifacts: Vec<ArtifactPlan>,
    facts: Vec<FactPlan>,
    topics: Vec<TopicPlan>,
    extra_names: Vec<ExtraNamePlan>,
    scope: ScopePlan,
    tie: TieKind,
    tie_word: usize,
    tie_text: Vec<usize>,
    tie_seq: u64,
    tie_seq2: u64,
    query: Vec<usize>,
    inject_present: bool,
    anchor: u8,
    require_all: bool,
    swaps: Vec<(u8, u8)>,
}

fn render_text(parts: &[usize], pool: &[&str]) -> String {
    parts
        .iter()
        .map(|&i| pool[i % pool.len()])
        .collect::<Vec<_>>()
        .join(" ")
}

/// Independent copy of the documented tokenizer: ASCII alphanumeric runs,
/// casefolded, with character offsets (not byte offsets).
fn oracle_token_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut token = String::new();
    let mut char_idx = 0usize;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if start.is_none() {
                start = Some(char_idx);
            }
            token.push(ch.to_ascii_lowercase());
        } else if let Some(s) = start.take() {
            out.push((s, char_idx, std::mem::take(&mut token)));
        }
        char_idx += 1;
    }
    if let Some(s) = start {
        out.push((s, char_idx, token));
    }
    out
}

fn oracle_tokens(text: &str) -> Vec<String> {
    oracle_token_spans(text)
        .into_iter()
        .map(|(_, _, token)| token)
        .collect()
}

fn text_strategy() -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(0usize..BODY_PIECES.len(), 0..=36)
}

fn belief_strategy() -> impl Strategy<Value = BeliefPlan> {
    (0u64..6, prop::option::of(text_strategy())).prop_map(|(seq, blob)| BeliefPlan { seq, blob })
}

fn artifact_strategy() -> impl Strategy<Value = ArtifactPlan> {
    (
        0u64..6,
        0u8..5,
        prop::option::of(text_strategy()),
        prop::option::of(text_strategy()),
    )
        .prop_map(|(seq, kind, uri, blob)| ArtifactPlan {
            seq,
            kind,
            uri,
            blob,
        })
}

fn value_strategy() -> impl Strategy<Value = JsonValuePlan> {
    prop_oneof![
        text_strategy().prop_map(JsonValuePlan::Text),
        (-9i64..=9).prop_map(JsonValuePlan::Int),
        (0usize..FLOAT_VALUES.len()).prop_map(JsonValuePlan::Float),
        any::<bool>().prop_map(JsonValuePlan::Bool),
        Just(JsonValuePlan::Null),
    ]
}

fn fact_strategy() -> impl Strategy<Value = FactPlan> {
    (
        0u64..6,
        0u8..6,
        text_strategy(),
        value_strategy(),
        prop::option::of(text_strategy()),
    )
        .prop_map(|(seq, kind, claim, value, reason)| FactPlan {
            seq,
            kind,
            claim,
            value,
            reason,
        })
}

fn topic_strategy() -> impl Strategy<Value = TopicPlan> {
    prop::option::of(text_strategy()).prop_map(|name| TopicPlan { name })
}

fn extra_name_strategy() -> impl Strategy<Value = ExtraNamePlan> {
    (text_strategy(), any::<u8>()).prop_map(|(name, topic)| ExtraNamePlan { name, topic })
}

fn scope_strategy() -> impl Strategy<Value = ScopePlan> {
    let only = prop_oneof![Just(None::<u8>), (0u8..32).prop_map(Some)];
    let kinds = prop_oneof![Just(None::<u8>), (0u8..32).prop_map(Some)];
    (only, kinds).prop_map(|(only, kinds)| ScopePlan { only, kinds })
}

fn tie_strategy(required: bool) -> BoxedStrategy<TieKind> {
    if required {
        prop_oneof![
            Just(TieKind::SameType),
            Just(TieKind::CrossType),
            Just(TieKind::Both),
        ]
        .boxed()
    } else {
        prop_oneof![
            Just(TieKind::None),
            Just(TieKind::SameType),
            Just(TieKind::CrossType),
            Just(TieKind::Both),
        ]
        .boxed()
    }
}

fn corpus_strategy(tie_required: bool) -> impl Strategy<Value = CorpusPlan> {
    let bodies = (
        prop::collection::vec(belief_strategy(), 0..=3),
        prop::collection::vec(artifact_strategy(), 0..=4),
        prop::collection::vec(fact_strategy(), 0..=4),
        prop::collection::vec(topic_strategy(), 0..=3),
    );
    let filters = (
        prop::collection::vec(extra_name_strategy(), 0..=2),
        scope_strategy(),
        tie_strategy(tie_required),
    );
    let tie_bits = (0usize..TIE_WORDS.len(), text_strategy(), 0u64..6, 0u64..6);
    let query_bits = (
        prop::collection::vec(0usize..QUERY_TERMS.len(), 1..=4),
        prop_oneof![3 => Just(true), 1 => Just(false)],
        any::<u8>(),
        any::<bool>(),
        prop::collection::vec((any::<u8>(), any::<u8>()), 0..=12),
    );
    (bodies, filters, tie_bits, query_bits).prop_map(
        |(
            (beliefs, artifacts, facts, topics),
            (extra_names, scope, tie),
            (tie_word, tie_text, tie_seq, tie_seq2),
            (query, inject_present, anchor, require_all, swaps),
        )| CorpusPlan {
            beliefs,
            artifacts,
            facts,
            topics,
            extra_names,
            scope,
            tie,
            tie_word,
            tie_text,
            tie_seq,
            tie_seq2,
            query,
            inject_present,
            anchor,
            require_all,
            swaps,
        },
    )
}

fn artifact_kind(idx: u8) -> Option<ArtifactKind> {
    match idx % 5 {
        0 => None,
        1 => Some(ArtifactKind::Source),
        2 => Some(ArtifactKind::Note),
        3 => Some(ArtifactKind::Decision),
        _ => Some(ArtifactKind::Schema),
    }
}

fn fact_kind(idx: u8) -> FactKind {
    match idx % 6 {
        0 => FactKind::Value,
        1 => FactKind::Choice,
        2 => FactKind::Decision,
        3 => FactKind::Membership,
        4 => FactKind::Name,
        _ => FactKind::Track,
    }
}

fn value_plan_to_json(plan: &JsonValuePlan) -> Value {
    match plan {
        JsonValuePlan::Text(parts) => json!(render_text(parts, BODY_PIECES)),
        JsonValuePlan::Int(i) => json!(i),
        JsonValuePlan::Float(i) => json!(FLOAT_VALUES[*i]),
        JsonValuePlan::Bool(b) => json!(b),
        JsonValuePlan::Null => Value::Null,
    }
}

fn build_fold(plan: &CorpusPlan) -> (Fold, HashMap<String, Vec<u8>>) {
    let mut folded = Fold::default();
    let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();

    for (i, spec) in plan.beliefs.iter().enumerate() {
        let digest = format!("b{i}");
        if let Some(parts) = &spec.blob {
            blobs.insert(digest.clone(), render_text(parts, BODY_PIECES).into_bytes());
        }
        folded.beliefs.insert(
            digest.clone(),
            Belief {
                digest: digest.clone(),
                author: "human".to_string(),
                seq: spec.seq,
                standing: "active".to_string(),
                supersedes: None,
                current: true,
                scarred_by: None,
            },
        );
    }

    for (i, spec) in plan.artifacts.iter().enumerate() {
        let digest = format!("a{i}");
        if let Some(parts) = &spec.blob {
            blobs.insert(digest.clone(), render_text(parts, BODY_PIECES).into_bytes());
        }
        folded.artifacts.insert(
            digest.clone(),
            Artifact {
                digest: digest.clone(),
                size: None,
                mime: None,
                source_uri: spec.uri.as_ref().map(|p| render_text(p, BODY_PIECES)),
                kind: artifact_kind(spec.kind),
                author: "human".to_string(),
                seq: spec.seq,
                supersedes: None,
                current: true,
            },
        );
    }

    for (i, spec) in plan.facts.iter().enumerate() {
        let claim_id = format!("c{i}");
        let kind = fact_kind(spec.kind);
        folded.facts.insert(
            (kind, claim_id.clone()),
            Fact {
                claim_id: claim_id.clone(),
                claim: render_text(&spec.claim, BODY_PIECES),
                kind,
                value: value_plan_to_json(&spec.value),
                cites: None,
                author: "human".to_string(),
                seq: spec.seq,
                reason_text: spec.reason.as_ref().map(|p| render_text(p, BODY_PIECES)),
            },
        );
    }

    let topic_ids: Vec<String> = (0..plan.topics.len()).map(|i| format!("t{i}")).collect();
    for (i, spec) in plan.topics.iter().enumerate() {
        let id = topic_ids[i].clone();
        folded.topics.insert(
            id.clone(),
            Topic {
                id: id.clone(),
                name: spec.name.as_ref().map(|p| render_text(p, BODY_PIECES)),
                subtopics: HashSet::new(),
                see_also: HashSet::new(),
            },
        );
    }
    for extra in &plan.extra_names {
        let name = render_text(&extra.name, BODY_PIECES);
        let target = if topic_ids.is_empty() {
            "t-orphan".to_string()
        } else {
            topic_ids[(extra.topic as usize) % topic_ids.len()].clone()
        };
        folded.names.insert(name, target);
    }

    let tie_bytes = || {
        format!(
            "{} {}",
            TIE_WORDS[plan.tie_word % TIE_WORDS.len()],
            render_text(&plan.tie_text, BODY_PIECES)
        )
        .into_bytes()
    };

    if plan.tie.has_same_type() {
        for (suffix, seq) in [("tie-a0", plan.tie_seq), ("tie-a1", plan.tie_seq2)] {
            let digest = suffix.to_string();
            blobs.insert(digest.clone(), tie_bytes());
            folded.artifacts.insert(
                digest.clone(),
                Artifact {
                    digest: digest.clone(),
                    size: None,
                    mime: None,
                    source_uri: None,
                    kind: Some(ArtifactKind::Note),
                    author: "human".to_string(),
                    seq,
                    supersedes: None,
                    current: true,
                },
            );
        }
    }
    if plan.tie.has_cross_type() {
        let bytes = tie_bytes();
        let belief_digest = "tie-b0".to_string();
        blobs.insert(belief_digest.clone(), bytes.clone());
        folded.beliefs.insert(
            belief_digest.clone(),
            Belief {
                digest: belief_digest.clone(),
                author: "human".to_string(),
                seq: plan.tie_seq,
                standing: "active".to_string(),
                supersedes: None,
                current: true,
                scarred_by: None,
            },
        );
        let artifact_digest = "tie-a-cross".to_string();
        blobs.insert(artifact_digest.clone(), bytes);
        folded.artifacts.insert(
            artifact_digest.clone(),
            Artifact {
                digest: artifact_digest.clone(),
                size: None,
                mime: None,
                source_uri: None,
                kind: Some(ArtifactKind::Note),
                author: "human".to_string(),
                seq: plan.tie_seq,
                supersedes: None,
                current: true,
            },
        );
    }

    (folded, blobs)
}

fn scope_sets(scope: &ScopePlan) -> (Option<HashSet<&'static str>>, Option<HashSet<&'static str>>) {
    const TYPE_NAMES: [&str; 5] = ["belief", "artifact", "fact", "topic", "unknown"];
    const ARTIFACT_KIND_NAMES: [&str; 5] = ["source", "note", "decision", "schema", "unknown"];

    let expand = |mask: u8, names: &[&'static str]| -> HashSet<&'static str> {
        let mut set = HashSet::new();
        for (bit, name) in names.iter().enumerate() {
            if mask & (1 << bit) != 0 {
                set.insert(*name);
            }
        }
        set
    };

    (
        scope.only.map(|m| expand(m, &TYPE_NAMES)),
        scope.kinds.map(|m| expand(m, &ARTIFACT_KIND_NAMES)),
    )
}

fn model_wanted_types(scope: &ScopePlan) -> HashSet<&'static str> {
    let (only, kinds) = scope_sets(scope);
    let mut wanted: HashSet<&'static str> = match &only {
        None => ORACLE_TYPES.iter().copied().collect(),
        Some(only) => only
            .iter()
            .filter_map(|s| ORACLE_TYPES.iter().find(|t| *t == s).copied())
            .collect(),
    };
    if kinds.is_some() {
        wanted.retain(|t| *t == "artifact");
    }
    wanted
}

fn model_fact_value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::String(s) => s.clone(),
        Value::Number(n) => {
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

#[derive(Debug, Clone)]
struct ModelRecord {
    typ: &'static str,
    key: String,
    /// The identity a `Hit` exposes: digest, claim_id, or topic_id.
    id: String,
    seq: u64,
    fields: BTreeMap<&'static str, Vec<String>>,
    size: usize,
}

fn model_records(
    folded: &Fold,
    blobs: &HashMap<String, Vec<u8>>,
    scope: &ScopePlan,
) -> Vec<ModelRecord> {
    let wanted = model_wanted_types(scope);
    let (_, kinds_filter) = scope_sets(scope);
    let mut out = Vec::new();

    if wanted.contains("belief") {
        for (digest, belief) in &folded.beliefs {
            if let Some(blob) = blobs.get(digest) {
                let mut fields = BTreeMap::new();
                fields.insert("prose", vec![String::from_utf8_lossy(blob).into_owned()]);
                out.push(ModelRecord {
                    typ: "belief",
                    key: digest.clone(),
                    id: digest.clone(),
                    seq: belief.seq,
                    fields,
                    size: blob.len(),
                });
            }
        }
    }

    if wanted.contains("artifact") {
        for (digest, artifact) in &folded.artifacts {
            if let Some(kinds) = &kinds_filter {
                let allowed = artifact
                    .kind
                    .map(|k| kinds.contains(k.as_str()))
                    .unwrap_or(false);
                if !allowed {
                    continue;
                }
            }
            let blob = blobs.get(digest);
            let mut fields = BTreeMap::new();
            if let Some(blob) = blob {
                fields.insert("prose", vec![String::from_utf8_lossy(blob).into_owned()]);
            }
            if let Some(uri) = &artifact.source_uri {
                if !uri.is_empty() {
                    fields.insert("source_uri", vec![uri.clone()]);
                }
            }
            if fields.is_empty() {
                continue;
            }
            out.push(ModelRecord {
                typ: "artifact",
                key: digest.clone(),
                id: digest.clone(),
                seq: artifact.seq,
                fields,
                size: blob.map(|b| b.len()).unwrap_or(0),
            });
        }
    }

    if wanted.contains("fact") {
        for ((kind, claim_id), fact) in &folded.facts {
            if matches!(kind, FactKind::Membership | FactKind::Track) {
                continue;
            }
            let mut fields = BTreeMap::new();
            fields.insert("claim", vec![fact.claim.clone()]);
            fields.insert("value", vec![model_fact_value_text(&fact.value)]);
            if let Some(reason) = &fact.reason_text {
                fields.insert("reasonText", vec![reason.clone()]);
            }
            out.push(ModelRecord {
                typ: "fact",
                key: format!("{}:{claim_id}", kind.as_str()),
                id: claim_id.clone(),
                seq: fact.seq,
                fields,
                size: 0,
            });
        }
    }

    if wanted.contains("topic") {
        let mut extra: HashMap<String, Vec<String>> = HashMap::new();
        for (name, topic_id) in &folded.names {
            extra
                .entry(topic_id.clone())
                .or_default()
                .push(name.clone());
        }
        for (topic_id, topic) in &folded.topics {
            let mut chunks = Vec::new();
            if let Some(name) = &topic.name {
                chunks.push(name.clone());
            }
            if let Some(names) = extra.get(topic_id) {
                for name in names {
                    if Some(name) != topic.name.as_ref() {
                        chunks.push(name.clone());
                    }
                }
            }
            let mut fields = BTreeMap::new();
            fields.insert("id", vec![topic_id.clone()]);
            fields.insert("name", chunks);
            out.push(ModelRecord {
                typ: "topic",
                key: topic_id.clone(),
                id: topic_id.clone(),
                seq: 0,
                fields,
                size: 0,
            });
        }
    }

    out.sort_by(|a, b| (a.typ, &a.key).cmp(&(b.typ, &b.key)));
    out
}

#[derive(Debug, Clone)]
struct ModelStats {
    documents: u64,
    average_length: HashMap<&'static str, f64>,
    document_frequency: HashMap<String, u64>,
    corpus_bytes: u64,
    max_document_bytes: u64,
}

#[derive(Debug)]
struct ModelPosting<'a> {
    record: &'a ModelRecord,
    terms: HashMap<String, HashMap<&'static str, u64>>,
    lengths: HashMap<&'static str, u64>,
}

fn model_snapshot<'a>(
    records: &'a [ModelRecord],
    wanted: &BTreeSet<String>,
) -> (ModelStats, Vec<ModelPosting<'a>>) {
    let mut postings = Vec::new();
    let mut frequency: HashMap<String, u64> = wanted.iter().map(|t| (t.clone(), 0)).collect();
    let mut totals: HashMap<&'static str, u64> = HashMap::new();
    let mut documents = 0u64;
    let mut corpus_bytes = 0u64;
    let mut max_document_bytes = 0u64;

    for record in records {
        documents += 1;
        corpus_bytes += record.size as u64;
        max_document_bytes = max_document_bytes.max(record.size as u64);
        if wanted.is_empty() {
            continue;
        }
        let mut lengths: HashMap<&'static str, u64> = HashMap::new();
        let mut matched: HashMap<String, HashMap<&'static str, u64>> = HashMap::new();
        for field in ORACLE_FIELD_ORDER {
            let Some(chunks) = record.fields.get(field) else {
                continue;
            };
            let mut count = 0u64;
            for chunk in chunks {
                for token in oracle_tokens(chunk) {
                    count += 1;
                    if wanted.contains(&token) {
                        let per_field = matched.entry(token).or_default();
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
        postings.push(ModelPosting {
            record,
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
        ModelStats {
            documents,
            average_length: average,
            document_frequency: frequency,
            corpus_bytes,
            max_document_bytes,
        },
        postings,
    )
}

fn oracle_field_weight(field: &str) -> f64 {
    ORACLE_FIELD_WEIGHTS
        .iter()
        .find(|(name, _)| *name == field)
        .map(|(_, weight)| *weight)
        .unwrap_or(1.0)
}

fn oracle_collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn oracle_char_window(s: &str, start: usize, end: usize) -> String {
    s.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

fn oracle_clip(text: &str) -> String {
    let c = oracle_collapsed(text);
    if c.chars().count() > ORACLE_CLIP {
        let mut clipped: String = c.chars().take(ORACLE_CLIP).collect();
        clipped.push_str("...");
        clipped
    } else {
        c
    }
}

/// Independent map from each lowered char back to its source char index.
/// Lowering the whole string preserves context-sensitive rules (Greek final
/// sigma), while full case mappings such as U+0130 -> "i\u{307}" expand one
/// source char into two lowered chars.
fn oracle_lower_with_origins(source: &str) -> (String, Vec<usize>) {
    let lowered = source.to_lowercase();
    let mut origins = Vec::with_capacity(lowered.chars().count());
    for (index, ch) in source.chars().enumerate() {
        for _ in 0..ch.to_lowercase().count() {
            origins.push(index);
        }
    }
    assert_eq!(
        origins.len(),
        lowered.chars().count(),
        "lowercase expansion count drifted for {source:?}"
    );
    (lowered, origins)
}

/// The matched range in `haystack` as half-open original char indices.
fn oracle_phrase_span(
    haystack: &str,
    needle: &str,
    case_sensitive: bool,
) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return Some((0, 0));
    }
    if case_sensitive {
        return haystack.find(needle).map(|byte| {
            let start = haystack[..byte].chars().count();
            (start, start + needle.chars().count())
        });
    }
    let (lowered, origins) = oracle_lower_with_origins(haystack);
    let (lowered_needle, _) = oracle_lower_with_origins(needle);
    let byte = lowered.find(&lowered_needle)?;
    let needle_len = lowered_needle.chars().count();
    if needle_len == 0 {
        return Some((0, 0));
    }
    let start_lowered = lowered[..byte].chars().count();
    let end_lowered = start_lowered + needle_len;
    let start = *origins.get(start_lowered)?;
    let end = origins.get(end_lowered - 1).map(|&index| index + 1)?;
    Some((start, end))
}

fn oracle_contains_index(haystack: &str, needle: &str, case_sensitive: bool) -> Option<usize> {
    oracle_phrase_span(haystack, needle, case_sensitive).map(|(start, _)| start)
}

fn oracle_terms_snippet(text: &str, terms: &HashSet<String>) -> String {
    let c = oracle_collapsed(text);
    for (start, end, token) in oracle_token_spans(&c) {
        if terms.contains(&token) {
            let len = c.chars().count();
            let window_start = start.saturating_sub(ORACLE_SNIPPET_RADIUS);
            let window_end = (end + ORACLE_SNIPPET_RADIUS).min(len);
            let prefix = if window_start > 0 { "..." } else { "" };
            let suffix = if window_end < len { "..." } else { "" };
            return format!(
                "{prefix}{}{suffix}",
                oracle_char_window(&c, window_start, window_end)
            );
        }
    }
    oracle_clip(&c)
}

fn oracle_phrase_snippet(text: &str, query: &str, case_sensitive: bool) -> String {
    let c = oracle_collapsed(text);
    match oracle_phrase_span(&c, query, case_sensitive) {
        None => oracle_clip(&c),
        Some((match_start, match_end)) => {
            let len = c.chars().count();
            let start = match_start.saturating_sub(ORACLE_SNIPPET_RADIUS);
            let end = (match_end + ORACLE_SNIPPET_RADIUS).min(len);
            let prefix = if start > 0 { "..." } else { "" };
            let suffix = if end < len { "..." } else { "" };
            format!("{prefix}{}{suffix}", oracle_char_window(&c, start, end))
        }
    }
}

// Mirror Python `round(x, 6)` half-even. A public search/recall score is an
// idf/BM25F expression, and no deterministic small fixture produces an exact
// six-decimal midpoint, so the property suite cannot force the `frac[5]`
// half-even tie in `recall::round6`; the production unit test
// `recall::tests::round6_matches_python` pins that tie behaviour directly
// (e.g. 0.1234565 -> 0.123456, 2.0000005 -> 2.000001). This reference still
// mirrors half-even so any tied score that does arise is checked exactly.
fn oracle_round6(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let neg = x.is_sign_negative();
    let text = format!("{:.24}", x.abs());
    let (int_part, frac_part) = text
        .split_once('.')
        .expect("fixed formatting has a decimal point");
    let digits: Vec<u8> = frac_part.bytes().map(|b| b - b'0').collect();
    let mut kept_frac: u64 = 0;
    for &d in &digits[..6] {
        kept_frac = kept_frac * 10 + d as u64;
    }
    let scaled: u64 = int_part.parse::<u64>().expect("integer part fits") * 1_000_000 + kept_frac;
    let next = digits[6];
    let sticky = digits[7..].iter().any(|&d| d != 0);
    let round_up = next > 5 || (next == 5 && (sticky || scaled % 2 == 1));
    let rounded = (scaled + round_up as u64) as f64 / 1_000_000.0;
    if neg {
        -rounded
    } else {
        rounded
    }
}

#[derive(Debug, Clone)]
struct OracleHit {
    id: String,
    typ: &'static str,
    seq: u64,
    score: f64,
    matched_terms: Vec<String>,
    matched_field: &'static str,
    snippet: String,
}

fn oracle_recall_snippet(
    record: &ModelRecord,
    matched_field: &'static str,
    matched_terms: &[String],
) -> String {
    let chunks = record
        .fields
        .get(matched_field)
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    if chunks.is_empty() {
        return String::new();
    }
    let term_set: HashSet<String> = matched_terms.iter().cloned().collect();
    let mut best = chunks[0].clone();
    let mut best_count: i64 = -1;
    for chunk in chunks {
        let count = oracle_tokens(chunk)
            .into_iter()
            .filter(|t| term_set.contains(t))
            .collect::<HashSet<_>>()
            .len() as i64;
        if count > best_count {
            best = chunk.clone();
            best_count = count;
        }
    }
    if matched_field == "prose" {
        oracle_terms_snippet(&best, &term_set)
    } else {
        oracle_clip(&best)
    }
}

fn oracle_rank(
    stats: &ModelStats,
    postings: &[ModelPosting],
    terms_sorted: &[String],
    require_all: bool,
) -> Vec<OracleHit> {
    if stats.documents == 0 || postings.is_empty() {
        return Vec::new();
    }

    let mut idf: HashMap<&str, f64> = HashMap::new();
    for term in terms_sorted {
        let df = stats.document_frequency.get(term).copied().unwrap_or(0);
        if df > 0 {
            let n = stats.documents as f64;
            let f = df as f64;
            idf.insert(term.as_str(), (1.0 + (n - f + 0.5) / (f + 0.5)).ln());
        }
    }

    let mut out = Vec::new();
    for posting in postings {
        if require_all && !terms_sorted.iter().all(|t| posting.terms.contains_key(t)) {
            continue;
        }
        let matched_terms: Vec<String> = terms_sorted
            .iter()
            .filter(|t| posting.terms.contains_key(*t) && idf.contains_key(t.as_str()))
            .cloned()
            .collect();
        if matched_terms.is_empty() {
            continue;
        }

        let mut contributions: HashMap<&str, HashMap<&'static str, f64>> = HashMap::new();
        let mut score = 0.0;
        for term in &matched_terms {
            let per_field = &posting.terms[term];
            let mut virtual_tf = 0.0;
            let mut parts: HashMap<&'static str, f64> = HashMap::new();
            for field in ORACLE_FIELD_ORDER {
                let Some(count) = per_field.get(field) else {
                    continue;
                };
                let average = stats.average_length.get(field).copied().unwrap_or(0.0);
                if average <= 0.0 {
                    continue;
                }
                let length = posting.lengths.get(field).copied().unwrap_or(0) as f64;
                let norm = 1.0 - ORACLE_B + ORACLE_B * length / average;
                if norm <= 0.0 {
                    continue;
                }
                let value = oracle_field_weight(field) * *count as f64 / norm;
                virtual_tf += value;
                parts.insert(field, value);
            }
            if virtual_tf <= 0.0 {
                continue;
            }
            let term_idf = idf[term.as_str()];
            score += term_idf * virtual_tf * (ORACLE_K1 + 1.0) / (ORACLE_K1 + virtual_tf);
            contributions.insert(term.as_str(), parts);
        }
        if contributions.is_empty() {
            continue;
        }

        // Highest-idf matched term anchors the reported field; ties go to the
        // lexicographically smallest term (matched_terms is sorted).
        let mut anchor = matched_terms[0].as_str();
        for term in matched_terms.iter().skip(1) {
            let term = term.as_str();
            if idf[term] > idf[anchor] {
                anchor = term;
            }
        }
        let mut matched_field: &'static str = "";
        let mut best = 0.0;
        for field in ORACLE_FIELD_ORDER {
            let value = contributions
                .get(anchor)
                .and_then(|m| m.get(field))
                .copied()
                .unwrap_or(0.0);
            if value > best {
                matched_field = field;
                best = value;
            }
        }
        let snippet = oracle_recall_snippet(posting.record, matched_field, &matched_terms);

        out.push(OracleHit {
            id: posting.record.id.clone(),
            typ: posting.record.typ,
            seq: posting.record.seq,
            score: oracle_round6(score),
            matched_terms,
            matched_field,
            snippet,
        });
    }
    out
}

fn oracle_terms_search_record(
    record: &ModelRecord,
    wanted: &HashSet<String>,
    require_all: bool,
) -> Option<(&'static str, String)> {
    let mut per_field: HashMap<&'static str, HashSet<String>> = HashMap::new();
    let mut best_chunk: HashMap<&'static str, String> = HashMap::new();
    for field in ORACLE_FIELD_ORDER {
        let Some(chunks) = record.fields.get(field).filter(|c| !c.is_empty()) else {
            continue;
        };
        let mut found: HashSet<String> = HashSet::new();
        let mut chunk = chunks[0].clone();
        let mut chunk_count: i64 = -1;
        for candidate in chunks {
            let candidate_terms: HashSet<String> = oracle_tokens(candidate)
                .into_iter()
                .filter(|t| wanted.contains(t))
                .collect();
            found.extend(candidate_terms.iter().cloned());
            if candidate_terms.len() as i64 > chunk_count {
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
            return None;
        }
    } else if present.is_empty() {
        return None;
    }

    // First field in documented order with the strictly greatest number of
    // distinct matched terms, so ties stay on the earlier field.
    let mut matched_field = "";
    let mut best_count = 0usize;
    for field in ORACLE_FIELD_ORDER {
        let count = per_field.get(field).map(|s| s.len()).unwrap_or(0);
        if count > best_count {
            matched_field = field;
            best_count = count;
        }
    }
    let source = best_chunk.get(matched_field)?;
    let snippet = if matched_field == "prose" {
        oracle_terms_snippet(source, wanted)
    } else {
        oracle_clip(source)
    };
    Some((matched_field, snippet))
}

fn oracle_phrase_hit(
    record: &ModelRecord,
    query: &str,
    case_sensitive: bool,
) -> Option<(&'static str, String)> {
    match record.typ {
        "belief" => {
            let prose = record.fields.get("prose")?.first()?;
            if oracle_contains_index(prose, query, case_sensitive).is_some() {
                Some(("prose", oracle_phrase_snippet(prose, query, case_sensitive)))
            } else {
                None
            }
        }
        "artifact" => {
            let uri = record
                .fields
                .get("source_uri")
                .and_then(|v| v.first())
                .cloned()
                .unwrap_or_default();
            if !uri.is_empty() && oracle_contains_index(&uri, query, case_sensitive).is_some() {
                Some(("source_uri", oracle_clip(&uri)))
            } else if let Some(prose) = record.fields.get("prose").and_then(|v| v.first()) {
                if oracle_contains_index(prose, query, case_sensitive).is_some() {
                    Some(("prose", oracle_phrase_snippet(prose, query, case_sensitive)))
                } else {
                    None
                }
            } else {
                None
            }
        }
        "fact" => {
            let claim = record.fields.get("claim")?.first()?;
            let value = record.fields.get("value")?.first()?;
            if oracle_contains_index(claim, query, case_sensitive).is_some() {
                Some(("claim", oracle_clip(claim)))
            } else if oracle_contains_index(value, query, case_sensitive).is_some() {
                Some(("value", oracle_clip(value)))
            } else if let Some(reason) = record.fields.get("reasonText").and_then(|v| v.first()) {
                if oracle_contains_index(reason, query, case_sensitive).is_some() {
                    Some((
                        "reasonText",
                        oracle_phrase_snippet(reason, query, case_sensitive),
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => {
            if oracle_contains_index(&record.key, query, case_sensitive).is_some() {
                Some(("id", oracle_clip(&record.key)))
            } else {
                for name in record.fields.get("name")? {
                    if oracle_contains_index(name, query, case_sensitive).is_some() {
                        return Some(("name", oracle_clip(name)));
                    }
                }
                None
            }
        }
    }
}

fn query_terms_for(plan: &CorpusPlan, model: &[ModelRecord]) -> Vec<String> {
    let mut terms: Vec<String> = plan
        .query
        .iter()
        .map(|&i| QUERY_TERMS[i % QUERY_TERMS.len()].to_string())
        .collect();
    if plan.inject_present {
        let mut pool: BTreeSet<String> = BTreeSet::new();
        for record in model {
            for chunks in record.fields.values() {
                for chunk in chunks {
                    pool.extend(oracle_tokens(chunk));
                }
            }
        }
        if !pool.is_empty() {
            let idx = (plan.anchor as usize) % pool.len();
            if let Some(token) = pool.into_iter().nth(idx) {
                terms.push(token);
            }
        }
    }
    terms
}

fn type_order(typ: &str) -> u8 {
    match typ {
        "belief" => 0,
        "artifact" => 1,
        "fact" => 2,
        _ => 3,
    }
}

fn hit_identity(hit: &Hit) -> (String, String) {
    let id = if let Some(digest) = &hit.digest {
        digest.clone()
    } else if let Some(claim_id) = &hit.claim_id {
        claim_id.clone()
    } else if let Some(topic_id) = &hit.topic_id {
        topic_id.clone()
    } else {
        String::new()
    };
    (hit.r#type.to_string(), id)
}

fn record_identity(record: &ModelRecord) -> (String, String) {
    (record.typ.to_string(), record.id.clone())
}

fn record_tokens(record: &ModelRecord) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for chunks in record.fields.values() {
        for chunk in chunks {
            set.extend(oracle_tokens(chunk));
        }
    }
    set
}

fn check_agreement(plan: &CorpusPlan) {
    let (folded, blobs) = build_fold(plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let (only_owned, kinds_owned) = scope_sets(&plan.scope);
    let only = only_owned.as_ref();
    let kinds = kinds_owned.as_ref();
    let model = model_records(&folded, &blobs, &plan.scope);

    let query = query_terms_for(plan, &model).join(" ");
    let query_tokens: BTreeSet<String> = oracle_tokens(&query).into_iter().collect();
    assert!(!query_tokens.is_empty(), "query has no tokens: {query:?}");

    let search_all = search(
        &folded, &resolve, &query, only, kinds, None, None, "terms", false, false,
    );
    let search_any = search(
        &folded, &resolve, &query, only, kinds, None, None, "terms", true, false,
    );
    let recall_all = recall(&folded, &resolve, &query, only, kinds, true);
    let recall_any = recall(&folded, &resolve, &query, only, kinds, false);

    let search_all_ids: Vec<(String, String)> = search_all.iter().map(hit_identity).collect();
    let search_any_ids: Vec<(String, String)> = search_any.iter().map(hit_identity).collect();
    let recall_all_ids: Vec<(String, String)> = recall_all
        .iter()
        .map(|rated| hit_identity(&rated.hit))
        .collect();
    let recall_any_ids: Vec<(String, String)> = recall_any
        .iter()
        .map(|rated| hit_identity(&rated.hit))
        .collect();

    for (label, ids) in [
        ("search all", &search_all_ids),
        ("search any", &search_any_ids),
        ("recall all", &recall_all_ids),
        ("recall any", &recall_any_ids),
    ] {
        let unique: BTreeSet<_> = ids.iter().cloned().collect();
        assert_eq!(
            unique.len(),
            ids.len(),
            "{label} returned duplicate record identities: {ids:?}"
        );
    }

    let mut expected_all: BTreeSet<(String, String)> = BTreeSet::new();
    let mut expected_any: BTreeSet<(String, String)> = BTreeSet::new();
    for record in &model {
        let present = record_tokens(record);
        let id = record_identity(record);
        if query_tokens.iter().any(|t| present.contains(t)) {
            expected_any.insert(id.clone());
        }
        if query_tokens.iter().all(|t| present.contains(t)) {
            expected_all.insert(id);
        }
    }

    let s_all: BTreeSet<_> = search_all_ids.iter().cloned().collect();
    let s_any: BTreeSet<_> = search_any_ids.iter().cloned().collect();
    let r_all: BTreeSet<_> = recall_all_ids.iter().cloned().collect();
    let r_any: BTreeSet<_> = recall_any_ids.iter().cloned().collect();

    assert_eq!(
        s_all, expected_all,
        "search all-terms drift for query {query:?}"
    );
    assert_eq!(
        s_any, expected_any,
        "search any-terms drift for query {query:?}"
    );
    assert_eq!(
        r_all, expected_all,
        "recall require_all drift for query {query:?}"
    );
    assert_eq!(
        r_any, expected_any,
        "recall any-term drift for query {query:?}"
    );
    assert_eq!(s_all, r_all, "search all-terms vs recall require_all");
    assert_eq!(s_any, r_any, "search any-terms vs recall any-term");
    assert_eq!(search_all.len(), r_all.len());
    assert_eq!(search_any.len(), r_any.len());
    assert!(r_all.is_subset(&r_any), "require_all must be narrower");
    assert!(s_all.is_subset(&s_any), "all-terms must be narrower");

    let wanted: HashSet<String> = query_tokens.iter().cloned().collect();
    let model_by_id: HashMap<(String, String), &ModelRecord> = model
        .iter()
        .map(|record| (record_identity(record), record))
        .collect();
    for (label, hits, require_all) in [
        ("search all", &search_all, true),
        ("search any", &search_any, false),
    ] {
        for hit in hits {
            let id = hit_identity(hit);
            let record = model_by_id
                .get(&id)
                .unwrap_or_else(|| panic!("{label} hit {id:?} has no model record"));
            let (field, snippet) = oracle_terms_search_record(record, &wanted, require_all)
                .unwrap_or_else(|| panic!("{label} hit {id:?} absent from independent model"));
            assert_eq!(
                hit.matched_field, field,
                "{label} matched_field drift for {id:?} query {query:?}"
            );
            assert_eq!(
                hit.snippet, snippet,
                "{label} snippet drift for {id:?} query {query:?}"
            );
        }
    }

    let allowed_types = model_wanted_types(&plan.scope);
    for hit in search_all
        .iter()
        .chain(search_any.iter())
        .chain(recall_all.iter().map(|r| &r.hit))
        .chain(recall_any.iter().map(|r| &r.hit))
    {
        assert!(
            allowed_types.contains(hit.r#type),
            "scope only leaked type {} for query {query:?}",
            hit.r#type
        );
        if let Some(kinds) = &kinds_owned {
            assert_eq!(hit.r#type, "artifact", "kinds implies artifacts only");
            let kind = hit
                .kind
                .as_deref()
                .expect("artifact hit has a kind when kinds filter is active");
            assert!(
                kinds.contains(kind),
                "artifact kind {kind:?} escaped kinds filter {kinds:?}"
            );
        }
    }
}

fn check_bm25f(plan: &CorpusPlan) {
    let (folded, blobs) = build_fold(plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let (only_owned, kinds_owned) = scope_sets(&plan.scope);
    let only = only_owned.as_ref();
    let kinds = kinds_owned.as_ref();
    let model = model_records(&folded, &blobs, &plan.scope);

    let query = query_terms_for(plan, &model).join(" ");
    let query_tokens: BTreeSet<String> = oracle_tokens(&query).into_iter().collect();
    assert!(!query_tokens.is_empty(), "query has no tokens: {query:?}");
    let terms_sorted: Vec<String> = query_tokens.iter().cloned().collect();

    let (model_stats, model_postings) = model_snapshot(&model, &query_tokens);
    let result = recall_result(&folded, &resolve, &query, only, kinds, plan.require_all);
    let stats = &result.stats;

    assert_eq!(stats.documents, model_stats.documents);
    assert_eq!(stats.corpus_bytes, model_stats.corpus_bytes);
    assert_eq!(stats.max_document_bytes, model_stats.max_document_bytes);
    assert_eq!(
        stats.average_length, model_stats.average_length,
        "average_length drift for query {query:?}"
    );
    assert_eq!(
        stats.document_frequency, model_stats.document_frequency,
        "document_frequency drift for query {query:?}"
    );
    assert_eq!(result.analyzer_version, 1);

    let oracle = oracle_rank(
        &model_stats,
        &model_postings,
        &terms_sorted,
        plan.require_all,
    );
    let mut expected: BTreeMap<(String, String), &OracleHit> = BTreeMap::new();
    for hit in &oracle {
        let id = (hit.typ.to_string(), hit.id.clone());
        assert!(
            expected.insert(id.clone(), hit).is_none(),
            "duplicate oracle identity {id:?}"
        );
    }
    assert_eq!(
        result.results.len(),
        expected.len(),
        "recall count drift for query {query:?} require_all={}",
        plan.require_all
    );

    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for rated in &result.results {
        let id = hit_identity(&rated.hit);
        assert!(seen.insert(id.clone()), "duplicate recall hit {id:?}");
        let exp = expected
            .get(&id)
            .unwrap_or_else(|| panic!("unexpected recall hit {id:?} for query {query:?}"));
        assert!(
            rated.score.is_finite() && rated.score >= 0.0,
            "score must be finite and non-negative, got {}",
            rated.score
        );
        assert_eq!(
            rated.score, exp.score,
            "score drift for {id:?} query {query:?}"
        );
        assert_eq!(
            rated.matched_terms, exp.matched_terms,
            "matched_terms drift for {id:?}"
        );
        assert!(
            rated.matched_terms.windows(2).all(|w| w[0] < w[1]),
            "matched_terms must be sorted and unique: {:?}",
            rated.matched_terms
        );
        for term in &rated.matched_terms {
            assert!(
                query_tokens.contains(term),
                "matched term {term:?} not in query"
            );
        }
        assert_eq!(
            rated.hit.matched_field, exp.matched_field,
            "anchor matched_field drift for {id:?} query {query:?}"
        );
        assert_eq!(
            rated.hit.snippet, exp.snippet,
            "recall snippet drift for {id:?} query {query:?}"
        );
        assert_eq!(rated.hit.r#type, exp.typ);
        assert_eq!(rated.hit.seq, exp.seq);
    }
}

fn assert_scored_sequence_eq(a: &[Scored], b: &[Scored]) {
    assert_eq!(a.len(), b.len(), "ranked sequence length changed");
    for (left, right) in a.iter().zip(b.iter()) {
        assert_eq!(
            left.score.to_bits(),
            right.score.to_bits(),
            "score bits changed"
        );
        assert_eq!(left.matched_terms, right.matched_terms);
        assert_eq!(left.matched_field, right.matched_field);
        assert_eq!(left.posting, right.posting);
    }
}

fn assert_rated_equiv(a: &[Rated], b: &[Rated]) {
    assert_eq!(a.len(), b.len(), "recall result length changed");
    for (left, right) in a.iter().zip(b.iter()) {
        assert_eq!(left.score.to_bits(), right.score.to_bits());
        assert_eq!(left.matched_terms, right.matched_terms);
        assert_eq!(left.hit, right.hit);
    }
}

fn assert_recall_order(rated: &[Rated], by_id: &HashMap<(String, String), &ModelRecord>) {
    let mut ids: BTreeSet<(String, String)> = BTreeSet::new();
    for item in rated {
        assert!(item.score.is_finite(), "non-finite recall score");
        let id = hit_identity(&item.hit);
        assert!(ids.insert(id.clone()), "duplicate recall result {id:?}");
        let record = by_id
            .get(&id)
            .unwrap_or_else(|| panic!("recall hit {id:?} has no model record"));
        assert_eq!(item.hit.r#type, record.typ);
        assert_eq!(item.hit.seq, record.seq);
    }
    for pair in rated.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let ra = by_id[&hit_identity(&a.hit)];
        let rb = by_id[&hit_identity(&b.hit)];
        let ord = b
            .score
            .partial_cmp(&a.score)
            .expect("scores are finite")
            .then_with(|| type_order(a.hit.r#type).cmp(&type_order(b.hit.r#type)))
            .then_with(|| b.hit.seq.cmp(&a.hit.seq))
            .then_with(|| ra.key.cmp(&rb.key));
        assert_eq!(
            ord,
            Ordering::Less,
            "recall order must be strict: {:?} then {:?}",
            (a.score, a.hit.r#type, a.hit.seq, &ra.key),
            (b.score, b.hit.r#type, b.hit.seq, &rb.key)
        );
    }
}

fn assert_search_order(hits: &[Hit], by_id: &HashMap<(String, String), &ModelRecord>) {
    let mut ids: BTreeSet<(String, String)> = BTreeSet::new();
    for hit in hits {
        let id = hit_identity(hit);
        assert!(ids.insert(id.clone()), "duplicate search hit {id:?}");
        let record = by_id
            .get(&id)
            .unwrap_or_else(|| panic!("search hit {id:?} has no model record"));
        assert_eq!(hit.r#type, record.typ);
        assert_eq!(hit.seq, record.seq);
    }
    for pair in hits.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let ord = type_order(a.r#type)
            .cmp(&type_order(b.r#type))
            .then_with(|| b.seq.cmp(&a.seq))
            .then_with(|| hit_identity(a).1.cmp(&hit_identity(b).1));
        assert_eq!(
            ord,
            Ordering::Less,
            "search order must be strict: {:?} then {:?}",
            (a.r#type, a.seq, hit_identity(a)),
            (b.r#type, b.seq, hit_identity(b))
        );
    }
}

fn check_ordering(plan: &CorpusPlan) {
    let (folded, blobs) = build_fold(plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let (only_owned, kinds_owned) = scope_sets(&plan.scope);
    let only = only_owned.as_ref();
    let kinds = kinds_owned.as_ref();
    let model = model_records(&folded, &blobs, &plan.scope);
    let by_id: HashMap<(String, String), &ModelRecord> = model
        .iter()
        .map(|record| (record_identity(record), record))
        .collect();

    let query = query_terms_for(plan, &model).join(" ");
    let query_tokens: BTreeSet<String> = oracle_tokens(&query).into_iter().collect();
    assert!(!query_tokens.is_empty(), "query has no tokens: {query:?}");

    for any_terms in [false, true] {
        let hits = search(
            &folded, &resolve, &query, only, kinds, None, None, "terms", any_terms, false,
        );
        assert_search_order(&hits, &by_id);
    }
    for require_all in [false, true] {
        let hits = recall(&folded, &resolve, &query, only, kinds, require_all);
        assert_recall_order(&hits, &by_id);
    }

    if plan.tie != TieKind::None {
        let tie_word = TIE_WORDS[plan.tie_word % TIE_WORDS.len()];
        let tie_hits = recall(&folded, &resolve, tie_word, only, kinds, false);
        assert_recall_order(&tie_hits, &by_id);
        let tie_search = search(
            &folded, &resolve, tie_word, only, kinds, None, None, "terms", false, false,
        );
        assert_search_order(&tie_search, &by_id);

        let tie_ids: Vec<(String, String)> = model
            .iter()
            .filter(|record| {
                record.id.starts_with("tie-") && record_tokens(record).contains(tie_word)
            })
            .map(record_identity)
            .collect();
        if tie_ids.len() >= 2 {
            let mut tie_scores = Vec::new();
            for id in &tie_ids {
                let rated = tie_hits
                    .iter()
                    .find(|item| hit_identity(&item.hit) == *id)
                    .unwrap_or_else(|| panic!("tie record {id:?} missing from recall"));
                tie_scores.push(rated.score);
            }
            for pair in tie_scores.windows(2) {
                assert_eq!(
                    pair[0].to_bits(),
                    pair[1].to_bits(),
                    "identical bodies/seq must produce tied scores"
                );
            }
        }
    }

    let terms: HashSet<String> = oracle_tokens(&query).into_iter().collect();
    assert!(!terms.is_empty());
    let source = records(&folded, resolve, only, kinds);
    let corpus = ScanCorpus { source };
    let (stats, postings) = corpus.snapshot(&terms);
    let baseline = rank(&stats, &postings, &terms);

    for pair in baseline.windows(2) {
        let ord = pair[1]
            .score
            .partial_cmp(&pair[0].score)
            .expect("scores are finite")
            .then_with(|| {
                type_order(pair[0].posting.record.r#type)
                    .cmp(&type_order(pair[1].posting.record.r#type))
            })
            .then_with(|| pair[1].posting.record.seq.cmp(&pair[0].posting.record.seq))
            .then_with(|| pair[0].posting.record.key.cmp(&pair[1].posting.record.key));
        assert_eq!(
            ord,
            Ordering::Less,
            "rank must emit a strictly ordered sequence"
        );
    }

    let mut shuffled = postings.clone();
    if shuffled.len() > 1 {
        for &(i, j) in &plan.swaps {
            let a = (i as usize) % shuffled.len();
            let b = (j as usize) % shuffled.len();
            shuffled.swap(a, b);
        }
    }
    let ranked_shuffled = rank(&stats, &shuffled, &terms);
    assert_scored_sequence_eq(&baseline, &ranked_shuffled);

    let mut sorted_terms: Vec<String> = terms.iter().cloned().collect();
    sorted_terms.sort();
    let mut orders: Vec<Vec<String>> = vec![sorted_terms.clone()];
    let mut reversed = sorted_terms.clone();
    reversed.reverse();
    orders.push(reversed);
    if sorted_terms.len() >= 2 {
        let mut rotated = sorted_terms.clone();
        rotated.rotate_left(1);
        orders.push(rotated);
    }
    for order in orders {
        let mut inserted = HashSet::with_capacity(order.len());
        for term in order {
            inserted.insert(term);
        }
        let ranked = rank(&stats, &postings, &inserted);
        assert_scored_sequence_eq(&baseline, &ranked);
    }

    if terms.len() >= 2 {
        let forward = sorted_terms.join(" ");
        let mut reversed_terms = sorted_terms.clone();
        reversed_terms.reverse();
        let reversed = reversed_terms.join(" ");
        let a = recall(&folded, &resolve, &forward, only, kinds, false);
        let b = recall(&folded, &resolve, &reversed, only, kinds, false);
        assert_rated_equiv(&a, &b);
    }
}

fn check_snippet_text(snippet: &str) {
    let chars = snippet.chars().count();
    assert!(
        chars <= SNIPPET_MAX_CHARS,
        "snippet exceeds clip bound ({chars} chars): {snippet:?}"
    );
    assert_eq!(
        snippet,
        snippet.trim(),
        "snippet has outer whitespace: {snippet:?}"
    );
    assert!(
        !snippet.contains("  "),
        "snippet did not collapse spaces: {snippet:?}"
    );
    for ch in snippet.chars() {
        assert!(
            ch == ' ' || !ch.is_whitespace(),
            "snippet contains uncollapsed whitespace: {snippet:?}"
        );
    }
}

fn check_snippets(plan: &CorpusPlan) {
    let (folded, blobs) = build_fold(plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let (only_owned, kinds_owned) = scope_sets(&plan.scope);
    let only = only_owned.as_ref();
    let kinds = kinds_owned.as_ref();
    let model = model_records(&folded, &blobs, &plan.scope);
    let query = query_terms_for(plan, &model).join(" ");
    let query_tokens: HashSet<String> = oracle_tokens(&query).into_iter().collect();
    assert!(!query_tokens.is_empty(), "query has no tokens: {query:?}");
    let model_by_id: HashMap<(String, String), &ModelRecord> = model
        .iter()
        .map(|record| (record_identity(record), record))
        .collect();

    for any_terms in [false, true] {
        let hits = search(
            &folded, &resolve, &query, only, kinds, None, None, "terms", any_terms, false,
        );
        for hit in &hits {
            check_snippet_text(&hit.snippet);
            assert!(!hit.snippet.is_empty(), "matched hit has an empty snippet");
            let id = hit_identity(hit);
            let record = model_by_id
                .get(&id)
                .unwrap_or_else(|| panic!("search hit {id:?} has no model record"));
            let (field, snippet) = oracle_terms_search_record(record, &query_tokens, !any_terms)
                .unwrap_or_else(|| panic!("search hit {id:?} absent from independent model"));
            assert_eq!(
                hit.matched_field, field,
                "terms search matched_field drift for {id:?} query {query:?}"
            );
            assert_eq!(
                hit.snippet, snippet,
                "terms search snippet drift for {id:?} query {query:?}"
            );
            if hit.matched_field == "prose" {
                let snippet_tokens: HashSet<String> =
                    oracle_tokens(&hit.snippet).into_iter().collect();
                assert!(
                    snippet_tokens.iter().any(|t| query_tokens.contains(t)),
                    "prose snippet {:?} lacks a matched query term for query {:?}",
                    hit.snippet,
                    query
                );
            }
        }
        let again = search(
            &folded, &resolve, &query, only, kinds, None, None, "terms", any_terms, false,
        );
        assert_eq!(hits, again, "search snippets must be deterministic");
    }

    for require_all in [false, true] {
        let hits = recall(&folded, &resolve, &query, only, kinds, require_all);
        for rated in &hits {
            check_snippet_text(&rated.hit.snippet);
            assert!(
                !rated.hit.snippet.is_empty(),
                "matched recall hit has an empty snippet"
            );
            let id = hit_identity(&rated.hit);
            let record = model_by_id
                .get(&id)
                .unwrap_or_else(|| panic!("recall hit {id:?} has no model record"));
            let expected =
                oracle_recall_snippet(record, rated.hit.matched_field, &rated.matched_terms);
            assert_eq!(
                rated.hit.snippet, expected,
                "recall snippet window drift for {id:?} query {query:?}"
            );
            if rated.hit.matched_field == "prose" {
                let snippet_tokens: HashSet<String> =
                    oracle_tokens(&rated.hit.snippet).into_iter().collect();
                assert!(
                    snippet_tokens
                        .iter()
                        .any(|t| rated.matched_terms.contains(t)),
                    "prose snippet {:?} lacks a matched term {:?}",
                    rated.hit.snippet,
                    rated.matched_terms
                );
            }
        }
        let again = recall(&folded, &resolve, &query, only, kinds, require_all);
        assert_rated_equiv(&hits, &again);
    }
}

fn check_phrase(plan: &CorpusPlan, query: &str, case_sensitive: bool) {
    let (folded, blobs) = build_fold(plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let (only_owned, kinds_owned) = scope_sets(&plan.scope);
    let only = only_owned.as_ref();
    let kinds = kinds_owned.as_ref();
    let model = model_records(&folded, &blobs, &plan.scope);
    let by_id: HashMap<(String, String), &ModelRecord> = model
        .iter()
        .map(|record| (record_identity(record), record))
        .collect();

    let mut expected: BTreeMap<(String, String), (&'static str, String)> = BTreeMap::new();
    for record in &model {
        if let Some((field, snippet)) = oracle_phrase_hit(record, query, case_sensitive) {
            expected.insert(record_identity(record), (field, snippet));
        }
    }

    let hits = search(
        &folded,
        &resolve,
        query,
        only,
        kinds,
        None,
        None,
        "phrase",
        false,
        case_sensitive,
    );
    assert_search_order(&hits, &by_id);
    assert_eq!(
        hits.len(),
        expected.len(),
        "phrase hit count drift for query {query:?} case_sensitive={case_sensitive}"
    );
    for hit in &hits {
        let id = hit_identity(hit);
        let (field, snippet) = expected
            .get(&id)
            .unwrap_or_else(|| panic!("unexpected phrase hit {id:?} for query {query:?}"));
        assert_eq!(
            hit.matched_field, *field,
            "phrase matched_field drift for {id:?} query {query:?}"
        );
        assert_eq!(
            hit.snippet, *snippet,
            "phrase snippet drift for {id:?} query {query:?}"
        );
        check_snippet_text(&hit.snippet);
    }
}

fn property_config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(32);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..Default::default()
    }
}

proptest! {
    #![proptest_config(property_config())]

    #[test]
    fn search_and_recall_agree_on_corpus_and_scope(plan in corpus_strategy(false)) {
        check_agreement(&plan);
    }

    #[test]
    fn bm25f_matches_independent_reference_model(plan in corpus_strategy(false)) {
        check_bm25f(&plan);
    }

    #[test]
    fn ordering_tiebreaks_and_rank_stability(plan in corpus_strategy(true)) {
        check_ordering(&plan);
    }

    #[test]
    fn snippets_have_documented_bounds_and_are_deterministic(plan in corpus_strategy(false)) {
        check_snippets(&plan);
    }

    #[test]
    fn phrase_search_matches_reference_on_mixed_corpus(
        plan in corpus_strategy(false),
        query_idx in 0usize..PHRASE_QUERIES.len(),
        case_sensitive in any::<bool>(),
    ) {
        check_phrase(
            &plan,
            PHRASE_QUERIES[query_idx % PHRASE_QUERIES.len()],
            case_sensitive,
        );
    }
}

fn base_plan() -> CorpusPlan {
    CorpusPlan {
        beliefs: Vec::new(),
        artifacts: Vec::new(),
        facts: Vec::new(),
        topics: Vec::new(),
        extra_names: Vec::new(),
        scope: ScopePlan {
            only: None,
            kinds: None,
        },
        tie: TieKind::None,
        tie_word: 0,
        tie_text: Vec::new(),
        tie_seq: 0,
        tie_seq2: 0,
        query: vec![0],
        inject_present: false,
        anchor: 0,
        require_all: false,
        swaps: Vec::new(),
    }
}

fn check_all_laws(plan: &CorpusPlan) {
    check_agreement(plan);
    check_bm25f(plan);
    check_ordering(plan);
    check_snippets(plan);
}

#[test]
fn empty_single_record_and_long_mixed_text_edges() {
    let empty_plan = CorpusPlan {
        query: vec![0, 8],
        ..base_plan()
    };
    check_all_laws(&empty_plan);

    let mut long_body = vec![7usize; 40]; // "retrieval" repeated, over the clip limit
    long_body.extend([14, 10, 11, 12, 6, 0]); // whitespace, accents, CJK, punctuation, alpha
    let single_plan = CorpusPlan {
        artifacts: vec![ArtifactPlan {
            seq: 7,
            kind: 2,
            uri: Some(vec![10, 14, 12]),
            blob: Some(long_body),
        }],
        ..base_plan()
    };
    check_all_laws(&single_plan);

    let absent_plan = CorpusPlan {
        query: vec![8, 9],
        ..single_plan.clone()
    };
    check_all_laws(&absent_plan);

    let tie_plan = CorpusPlan {
        tie: TieKind::Both,
        tie_text: vec![1],
        tie_seq: 3,
        tie_seq2: 5,
        swaps: vec![(1, 3), (0, 2)],
        ..base_plan()
    };
    check_all_laws(&tie_plan);

    let anchor_field_tie_plan = CorpusPlan {
        facts: vec![FactPlan {
            seq: 1,
            kind: 0,
            claim: vec![1],
            value: JsonValuePlan::Text(vec![0]),
            reason: Some(vec![0]),
        }],
        ..base_plan()
    };
    check_bm25f(&anchor_field_tie_plan);
    check_snippets(&anchor_field_tie_plan);

    let anchor_term_tie_plan = CorpusPlan {
        query: vec![1, 0],
        facts: vec![FactPlan {
            seq: 1,
            kind: 0,
            claim: vec![1],
            value: JsonValuePlan::Text(vec![0]),
            reason: None,
        }],
        ..base_plan()
    };
    check_bm25f(&anchor_term_tie_plan);
    check_agreement(&anchor_term_tie_plan);
    check_snippets(&anchor_term_tie_plan);

    let (folded, blobs) = build_fold(&single_plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let hits = search(
        &folded, &resolve, "alpha", None, None, None, None, "terms", false, false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "prose");
    assert!(hits[0].snippet.starts_with("..."));
    assert!(oracle_tokens(&hits[0].snippet).iter().any(|t| t == "alpha"));

    let clipped_plan = CorpusPlan {
        facts: vec![FactPlan {
            seq: 1,
            kind: 0,
            claim: {
                let mut claim = vec![0usize; 40];
                claim.push(2);
                claim
            },
            value: JsonValuePlan::Int(-42),
            reason: None,
        }],
        ..base_plan()
    };
    let (folded, blobs) = build_fold(&clipped_plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let hits = recall(&folded, &resolve, "alpha", None, None, false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].hit.matched_field, "claim");
    assert_eq!(hits[0].hit.snippet.chars().count(), SNIPPET_MAX_CHARS);
    assert!(hits[0].hit.snippet.ends_with("..."));
    check_snippet_text(&hits[0].hit.snippet);
}

fn single_belief(body: &str) -> (Fold, HashMap<String, Vec<u8>>) {
    let mut folded = Fold::default();
    let digest = "b0".to_string();
    folded.beliefs.insert(
        digest.clone(),
        Belief {
            digest: digest.clone(),
            author: "human".to_string(),
            seq: 1,
            standing: "active".to_string(),
            supersedes: None,
            current: true,
            scarred_by: None,
        },
    );
    let mut blobs = HashMap::new();
    blobs.insert(digest, body.as_bytes().to_vec());
    (folded, blobs)
}

fn single_fact(claim: &str, value: Value) -> (Fold, HashMap<String, Vec<u8>>) {
    let mut folded = Fold::default();
    let kind = FactKind::Value;
    folded.facts.insert(
        (kind, "c0".to_string()),
        Fact {
            claim_id: "c0".to_string(),
            claim: claim.to_string(),
            kind,
            value,
            cites: None,
            author: "human".to_string(),
            seq: 1,
            reason_text: None,
        },
    );
    (folded, HashMap::new())
}

#[test]
fn fact_value_text_rendering_is_pinned_in_hits_and_snippets() {
    let cases: Vec<(JsonValuePlan, &str, &str, Value)> = vec![
        (JsonValuePlan::Bool(true), "true", "True", json!(true)),
        (JsonValuePlan::Bool(false), "false", "False", json!(false)),
        (JsonValuePlan::Int(-42), "42", "-42", json!(-42)),
        (JsonValuePlan::Float(0), "0.0", "0.0", json!(0.0)),
        (JsonValuePlan::Float(2), "0.1", "0.1", json!(0.1)),
        (JsonValuePlan::Float(3), "1.5", "1.5", json!(1.5)),
        (JsonValuePlan::Float(5), "2.0", "2.0", json!(2.0)),
        (JsonValuePlan::Float(6), "1e-05", "1e-05", json!(1e-5)),
        (JsonValuePlan::Float(7), "1e 20", "1e+20", json!(1e20)),
        // serde_json renders these with lowercase `e` and no decimal point, so
        // the `'e'` branch of fact value rendering is what supplies Python's
        // two-digit, signed exponent (`1e-7` -> `1e-07`).
        (JsonValuePlan::Float(9), "1e-06", "1e-06", json!(1e-6)),
        (JsonValuePlan::Float(10), "1e-07", "1e-07", json!(1e-7)),
        (JsonValuePlan::Float(11), "-1e-07", "-1e-07", json!(-1e-7)),
        (
            JsonValuePlan::Float(12),
            "1.5e-10",
            "1.5e-10",
            json!(1.5e-10),
        ),
        (
            JsonValuePlan::Float(13),
            "-1.5e-10",
            "-1.5e-10",
            json!(-1.5e-10),
        ),
        (
            JsonValuePlan::Text(vec![0]),
            "alpha",
            "alpha",
            json!("alpha"),
        ),
    ];

    for (value_plan, query, expected_snippet, expected_json) in cases {
        let plan = CorpusPlan {
            facts: vec![FactPlan {
                seq: 1,
                kind: 0,
                claim: vec![8], // "notes", absent from every query above
                value: value_plan,
                reason: None,
            }],
            ..base_plan()
        };
        let (folded, blobs) = build_fold(&plan);
        let resolve = |digest: &str| blobs.get(digest).cloned();

        let hits = search(
            &folded, &resolve, query, None, None, None, None, "terms", false, false,
        );
        assert_eq!(hits.len(), 1, "search query {query:?}");
        assert_eq!(hits[0].matched_field, "value", "search query {query:?}");
        assert_eq!(hits[0].snippet, expected_snippet, "search query {query:?}");
        assert_eq!(hits[0].value, Some(expected_json.clone()));

        let rated = recall(&folded, &resolve, query, None, None, false);
        assert_eq!(rated.len(), 1, "recall query {query:?}");
        assert_eq!(rated[0].hit.matched_field, "value", "recall {query:?}");
        assert_eq!(
            rated[0].hit.snippet, expected_snippet,
            "recall query {query:?}"
        );
        assert_eq!(rated[0].hit.value, Some(expected_json));
    }
}

#[test]
fn field_precedence_and_matched_field_ties_follow_documented_order() {
    let search_tie_plan = CorpusPlan {
        facts: vec![FactPlan {
            seq: 1,
            kind: 0,
            claim: vec![0],
            value: JsonValuePlan::Text(vec![0]),
            reason: Some(vec![0]),
        }],
        ..base_plan()
    };
    let (folded, blobs) = build_fold(&search_tie_plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    for any_terms in [false, true] {
        let hits = search(
            &folded, &resolve, "alpha", None, None, None, None, "terms", any_terms, false,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].matched_field, "claim",
            "equal per-field matched-term counts must prefer claim over value/reasonText"
        );
        assert_eq!(hits[0].snippet, "alpha");
    }
    let rated = recall(&folded, &resolve, "alpha", None, None, false);
    assert_eq!(rated.len(), 1);
    assert_eq!(rated[0].hit.matched_field, "claim");
    assert_eq!(rated[0].hit.snippet, "alpha");
    check_bm25f(&search_tie_plan);
    check_snippets(&search_tie_plan);

    // 2.0 * 3 claim tokens == 1.5 * 4 value tokens == 6.0 virtual tf, so
    // the recall anchor field is a genuine contribution tie between claim
    // and value; FIELD_ORDER must keep claim.
    let recall_tie_plan = CorpusPlan {
        facts: vec![FactPlan {
            seq: 1,
            kind: 0,
            claim: vec![0, 0, 0],
            value: JsonValuePlan::Text(vec![0, 0, 0, 0]),
            reason: None,
        }],
        ..base_plan()
    };
    let (folded, blobs) = build_fold(&recall_tie_plan);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let rated = recall(&folded, &resolve, "alpha", None, None, false);
    assert_eq!(rated.len(), 1);
    assert_eq!(
        rated[0].hit.matched_field, "claim",
        "recall anchor field tie must keep claim before value"
    );
    assert_eq!(rated[0].hit.snippet, "alpha alpha alpha");
    let hits = search(
        &folded, &resolve, "alpha", None, None, None, None, "terms", false, false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "claim");
    assert_eq!(hits[0].snippet, "alpha alpha alpha");
    check_bm25f(&recall_tie_plan);
    check_agreement(&recall_tie_plan);
    check_snippets(&recall_tie_plan);
}

#[test]
fn snippet_windows_match_reference_and_pinned_windows() {
    let (folded, blobs) = single_belief("alpha beta");
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let hits = search(
        &folded, &resolve, "alpha", None, None, None, None, "terms", false, false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet, "alpha beta");

    let (folded, blobs) = single_belief("alpha \t\n beta");
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let hits = search(
        &folded, &resolve, "beta", None, None, None, None, "terms", false, false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet, "alpha beta");

    // Match 100 chars into a 110-char prose: radius 60 keeps 60 chars of
    // left context, so 73 chars total with the leading ellipsis.
    let body = format!("{}alpha tail", "word ".repeat(20));
    let expected = format!("...{}alpha tail", "word ".repeat(12));
    assert_eq!(expected.chars().count(), 73);
    let (folded, blobs) = single_belief(&body);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let hits = search(
        &folded, &resolve, "alpha", None, None, None, None, "terms", false, false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "prose");
    assert_eq!(hits[0].snippet, expected);
    let rated = recall(&folded, &resolve, "alpha", None, None, false);
    assert_eq!(rated.len(), 1);
    assert_eq!(rated[0].hit.snippet, expected);

    // Match in the middle of long prose: 60 chars on each side, both ellipses.
    let body = format!("{}alpha{}", "word ".repeat(30), " tail".repeat(30));
    let expected = format!("...{}alpha{}...", "word ".repeat(12), " tail".repeat(12));
    assert_eq!(expected.chars().count(), 131);
    let (folded, blobs) = single_belief(&body);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let hits = search(
        &folded, &resolve, "alpha", None, None, None, None, "terms", false, false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet, expected);

    // Non-prose fields clip at 160 chars (plus "..."), no radius window.
    let claim = format!("{}alpha", "word ".repeat(40));
    let expected = format!("{}...", "word ".repeat(32));
    assert_eq!(expected.chars().count(), SNIPPET_MAX_CHARS);
    let (folded, _blobs) = single_fact(&claim, Value::Null);
    let resolve = |_digest: &str| None;
    let hits = search(
        &folded, &resolve, "alpha", None, None, None, None, "terms", false, false,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "claim");
    assert_eq!(hits[0].snippet, expected);
    let rated = recall(&folded, &resolve, "alpha", None, None, false);
    assert_eq!(rated.len(), 1);
    assert_eq!(rated[0].hit.snippet, expected);
}

#[test]
fn phrase_mode_on_mixed_non_ascii_uses_char_windows_and_case_rules() {
    // "日本語 " is 4 chars but 10 bytes: a byte-offset index would turn the
    // full 45-char snippet into "...alpha" (8 chars) in case-insensitive mode.
    let body = format!("{}alpha", "\u{65e5}\u{672c}\u{8a9e} ".repeat(10));
    assert_eq!(body.chars().count(), 45);
    let (folded, blobs) = single_belief(&body);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    for case_sensitive in [false, true] {
        let hits = search(
            &folded,
            &resolve,
            "alpha",
            None,
            None,
            None,
            None,
            "phrase",
            false,
            case_sensitive,
        );
        assert_eq!(hits.len(), 1, "case_sensitive={case_sensitive}");
        assert_eq!(hits[0].matched_field, "prose");
        assert_eq!(hits[0].snippet, body);
        assert_eq!(hits[0].snippet.chars().count(), 45);
    }

    let upper_body = format!("{}Alpha", "\u{65e5}\u{672c}\u{8a9e} ".repeat(10));
    let (folded, blobs) = single_belief(&upper_body);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let insensitive = search(
        &folded, &resolve, "alpha", None, None, None, None, "phrase", false, false,
    );
    assert_eq!(insensitive.len(), 1);
    assert_eq!(insensitive[0].snippet, upper_body);
    let sensitive = search(
        &folded, &resolve, "alpha", None, None, None, None, "phrase", false, true,
    );
    assert!(
        sensitive.is_empty(),
        "phrase mode is case-sensitive on request"
    );
    let upper_query = search(
        &folded, &resolve, "ALPHA", None, None, None, None, "phrase", false, false,
    );
    assert_eq!(upper_query.len(), 1);
    assert_eq!(upper_query[0].snippet, upper_body);

    // Match beyond both sides of the radius on mixed non-ASCII text.
    let long_body = format!(
        "{}alpha{}",
        "\u{65e5}\u{672c}\u{8a9e} ".repeat(20),
        " tail".repeat(20)
    );
    assert_eq!(long_body.chars().count(), 185);
    let expected = format!(
        "...{}alpha{}...",
        "\u{65e5}\u{672c}\u{8a9e} ".repeat(15),
        " tail".repeat(12)
    );
    assert_eq!(expected.chars().count(), 131);
    let (folded, blobs) = single_belief(&long_body);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    for case_sensitive in [false, true] {
        let hits = search(
            &folded,
            &resolve,
            "alpha",
            None,
            None,
            None,
            None,
            "phrase",
            false,
            case_sensitive,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].matched_field, "prose");
        assert_eq!(hits[0].snippet, expected);
    }
    let rated = recall(&folded, &resolve, "alpha", None, None, false);
    assert_eq!(rated.len(), 1);
    assert_eq!(rated[0].hit.snippet, expected);

    // Phrase matching tests the raw field text (not collapsed tokens); the
    // snippet itself still collapses whitespace.
    let (folded, blobs) = single_belief("alpha  beta");
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let collapsed_query = search(
        &folded,
        &resolve,
        "alpha beta",
        None,
        None,
        None,
        None,
        "phrase",
        false,
        false,
    );
    assert!(collapsed_query.is_empty());
    let exact = search(
        &folded,
        &resolve,
        "alpha  beta",
        None,
        None,
        None,
        None,
        "phrase",
        false,
        false,
    );
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].snippet, "alpha beta");

    // A tokenless query in terms mode falls back to phrase mode.
    let (folded, blobs) = single_belief("\u{65e5}\u{672c}\u{8a9e} alpha");
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let fallback = search(
        &folded,
        &resolve,
        "\u{65e5}\u{672c}\u{8a9e}",
        None,
        None,
        None,
        None,
        "terms",
        false,
        false,
    );
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].matched_field, "prose");
    assert_eq!(fallback[0].snippet, "\u{65e5}\u{672c}\u{8a9e} alpha");

    // Phrase mode on a fact uses field priority claim -> value.
    let (folded, _blobs) = single_fact("alpha beta", json!("alpha gamma"));
    let resolve = |_digest: &str| None;
    let claim_hit = search(
        &folded, &resolve, "alpha", None, None, None, None, "phrase", false, false,
    );
    assert_eq!(claim_hit.len(), 1);
    assert_eq!(claim_hit[0].matched_field, "claim");
    assert_eq!(claim_hit[0].snippet, "alpha beta");
    let value_hit = search(
        &folded, &resolve, "gamma", None, None, None, None, "phrase", false, false,
    );
    assert_eq!(value_hit.len(), 1);
    assert_eq!(value_hit[0].matched_field, "value");
    assert_eq!(value_hit[0].snippet, "alpha gamma");
}

fn assert_phrase_search_matches_oracle(body: &str, query: &str, case_sensitive: bool) -> Vec<Hit> {
    let (folded, blobs) = single_belief(body);
    let resolve = |digest: &str| blobs.get(digest).cloned();
    let hits = search(
        &folded,
        &resolve,
        query,
        None,
        None,
        None,
        None,
        "phrase",
        false,
        case_sensitive,
    );
    let scope = ScopePlan {
        only: None,
        kinds: None,
    };
    let model = model_records(&folded, &blobs, &scope);
    let expected: Vec<(String, &'static str, String)> = model
        .iter()
        .filter_map(|record| {
            oracle_phrase_hit(record, query, case_sensitive)
                .map(|(field, snippet)| (record.id.clone(), field, snippet))
        })
        .collect();
    assert_eq!(
        hits.len(),
        expected.len(),
        "phrase hit count drift for body={body:?} query={query:?} case_sensitive={case_sensitive}"
    );
    for (hit, (id, field, snippet)) in hits.iter().zip(expected.iter()) {
        assert_eq!(hit.digest.as_deref(), Some(id.as_str()));
        assert_eq!(hit.matched_field, *field);
        assert_eq!(
            hit.snippet, *snippet,
            "phrase snippet drift for body={body:?} query={query:?} case_sensitive={case_sensitive}"
        );
    }
    hits
}

fn assert_snippet_matches_char_window(body: &str, query: &str, case_sensitive: bool, hit: &Hit) {
    let collapsed = oracle_collapsed(body);
    let (match_start, match_end) = oracle_phrase_span(&collapsed, query, case_sensitive)
        .expect("matched hit must have an oracle span");
    let len = collapsed.chars().count();
    let start = match_start.saturating_sub(ORACLE_SNIPPET_RADIUS);
    let end = (match_end + ORACLE_SNIPPET_RADIUS).min(len);
    let prefix = if start > 0 { "..." } else { "" };
    let suffix = if end < len { "..." } else { "" };
    let expected = format!(
        "{prefix}{}{suffix}",
        oracle_char_window(&collapsed, start, end)
    );
    assert_eq!(
        hit.snippet, expected,
        "snippet must be the documented radius window on original chars"
    );
    let matched_region = oracle_char_window(&collapsed, match_start, match_end);
    assert!(
        hit.snippet.contains(&matched_region),
        "snippet {:?} does not contain matched region {:?}",
        hit.snippet,
        matched_region
    );
    assert!(hit.snippet.chars().count() <= SNIPPET_MAX_CHARS);
    check_snippet_text(&hit.snippet);
}

#[test]
fn phrase_expanding_lowercase_snippets_use_original_char_windows() {
    // 70 U+0130 chars lower to 140 chars, so the lowered match starts at
    // 140 while the original-text char span is 70..75. Using the lowered
    // index for the snippet window would cut the wrong text (and used to
    // panic on out-of-bounds char slicing in debug builds).
    let body = format!("{}alpha", "İ".repeat(70));
    let expected = format!("...{}alpha", "İ".repeat(60));
    for case_sensitive in [false, true] {
        let hits = assert_phrase_search_matches_oracle(&body, "alpha", case_sensitive);
        assert_eq!(hits.len(), 1, "case_sensitive={case_sensitive}");
        assert_eq!(hits[0].matched_field, "prose");
        assert_eq!(hits[0].snippet, expected);
        assert_eq!(hits[0].snippet.chars().count(), 68);
        assert_eq!(
            oracle_phrase_span(&oracle_collapsed(&body), "alpha", case_sensitive),
            Some((70, 75))
        );
        assert_snippet_matches_char_window(&body, "alpha", case_sensitive, &hits[0]);
    }
    let upper_body = format!("{}Alpha", "İ".repeat(70));
    assert_eq!(
        assert_phrase_search_matches_oracle(&upper_body, "alpha", false).len(),
        1
    );
    assert!(assert_phrase_search_matches_oracle(&upper_body, "alpha", true).is_empty());

    // Whitespace/collapsed text with mixed Unicode around the expansion:
    // the snippet is cut after collapsing whitespace, using original char
    // indices for the match found in the lowercased text.
    let mixed = format!(
        "  \t{}\n{}   {}  Alpha{}  ",
        "İ".repeat(35),
        "İ".repeat(35),
        "日本語",
        "ΟΔΟΣ"
    );
    let mixed_hits = assert_phrase_search_matches_oracle(&mixed, "alpha", false);
    assert_eq!(mixed_hits.len(), 1);
    assert_eq!(
        oracle_phrase_span(&oracle_collapsed(&mixed), "alpha", false),
        Some((76, 81))
    );
    assert_snippet_matches_char_window(&mixed, "alpha", false, &mixed_hits[0]);
    assert!(mixed_hits[0].snippet.contains("Alpha"));
    assert!(assert_phrase_search_matches_oracle(&mixed, "alpha", true).is_empty());

    // Expanding characters in the query itself: one source char "İ" matches
    // the two-char lowered query "i\u{307}", and the window ends at the
    // matched original char rather than the lowered end.
    let body = format!("{}İ{}", "x".repeat(80), "y".repeat(80));
    let expected = format!("...{}İ{}...", "x".repeat(60), "y".repeat(60));
    for (query, case_sensitive) in [("İ", false), ("i\u{307}", false), ("İ", true)] {
        let hits = assert_phrase_search_matches_oracle(&body, query, case_sensitive);
        assert_eq!(hits.len(), 1, "query={query:?}");
        assert_eq!(hits[0].snippet, expected);
        assert_eq!(
            oracle_phrase_span(&body, query, case_sensitive),
            Some((80, 81))
        );
        assert_snippet_matches_char_window(&body, query, case_sensitive, &hits[0]);
    }
    let body = format!("{}xİ\u{307}{}", "İ".repeat(70), "y".repeat(80));
    let expected = format!("...{}xİ\u{307}{}...", "İ".repeat(59), "y".repeat(60));
    for case_sensitive in [false, true] {
        let hits = assert_phrase_search_matches_oracle(&body, "İ\u{307}", case_sensitive);
        assert_eq!(hits.len(), 1, "case_sensitive={case_sensitive}");
        assert_eq!(hits[0].snippet, expected);
        assert_snippet_matches_char_window(&body, "İ\u{307}", case_sensitive, &hits[0]);
    }
}

#[test]
fn phrase_final_sigma_follows_whole_string_lowercase_contract() {
    // Whole-string `str::to_lowercase()` (Python `str.lower`) parity:
    // final Σ -> ς, medial Σ -> σ; case-ignorable combining marks are
    // skipped when deciding final vs medial.
    assert_eq!("ΟΔΟΣ".to_lowercase(), "οδος");
    assert_eq!("ΟΔΟΣ.".to_lowercase(), "οδος.");
    assert_eq!("ΟΔΟΣ\u{301}".to_lowercase(), "οδος\u{301}");
    assert_eq!("ΟΔΟΣ\u{301}Α".to_lowercase(), "οδοσ\u{301}α");

    let matching_cases = [
        ("ΟΔΟΣ", "οδος", false, (0usize, 4usize)),
        ("οδος", "ΟΔΟΣ", false, (0, 4)),
        ("ΟΔΟΣ", "ΟΔΟΣ", true, (0, 4)),
        ("οδος", "οδος", true, (0, 4)),
        ("ΟΔΟΣΑ", "οδοσα", false, (0, 5)),
        ("οδοσα", "ΟΔΟΣΑ", false, (0, 5)),
        ("ΟΔΟΣ.", "οδος.", false, (0, 5)),
        ("ΟΔΟΣ.", "οδος", false, (0, 4)),
        ("ΟΔΟΣ\u{301}", "οδος\u{301}", false, (0, 5)),
        ("ΟΔΟΣ\u{301}Α", "οδοσ\u{301}α", false, (0, 6)),
        ("Σ", "σ", false, (0, 1)),
    ];
    for (body, query, case_sensitive, span) in matching_cases {
        let hits = assert_phrase_search_matches_oracle(body, query, case_sensitive);
        assert_eq!(hits.len(), 1, "body={body:?} query={query:?}");
        assert_eq!(hits[0].matched_field, "prose");
        assert_eq!(
            oracle_phrase_span(&oracle_collapsed(body), query, case_sensitive),
            Some(span),
            "body={body:?} query={query:?}"
        );
        assert_snippet_matches_char_window(body, query, case_sensitive, &hits[0]);
    }

    let nonmatching_cases = [
        ("ΟΔΟΣ", "οδος", true),
        ("ΟΔΟΣ", "οδοσ", false),
        ("ΟΔΟΣΑ", "οδος", false),
        ("Σ", "ς", false),
        ("ΟΔΟΣ\u{301}", "οδοσ\u{301}", false),
        ("ΟΔΟΣ\u{301}Α", "οδος\u{301}α", false),
        ("οδος", "οδοσ", false),
    ];
    for (body, query, case_sensitive) in nonmatching_cases {
        assert!(
            assert_phrase_search_matches_oracle(body, query, case_sensitive).is_empty(),
            "body={body:?} query={query:?} case_sensitive={case_sensitive} should not match"
        );
    }

    // Original char spans after expanding lowercase on both sides of ΟΔΟΣ.
    let body = format!("{}ΟΔΟΣ{}", "İ".repeat(70), ".".repeat(80));
    let expected = format!("...{}ΟΔΟΣ{}...", "İ".repeat(60), ".".repeat(60));
    for query in ["οδος", "ΟΔΟΣ"] {
        let hits = assert_phrase_search_matches_oracle(&body, query, false);
        assert_eq!(hits.len(), 1, "query={query:?}");
        assert_eq!(hits[0].snippet, expected);
        assert_eq!(
            oracle_phrase_span(&oracle_collapsed(&body), query, false),
            Some((70, 74))
        );
        assert_snippet_matches_char_window(&body, query, false, &hits[0]);
    }
    let sensitive = assert_phrase_search_matches_oracle(&body, "ΟΔΟΣ", true);
    assert_eq!(sensitive.len(), 1);
    assert_eq!(sensitive[0].snippet, expected);
    assert!(assert_phrase_search_matches_oracle(&body, "οδος", true).is_empty());
}
