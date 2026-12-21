//! The fold: a deterministic, model-free projection of the log.
//!
//! ``view = fold(log)``. The fold reads frozen events and computes structure —
//! topics, membership, live pools, derived belief standing, the fact registry,
//! names, sensitivity inheritance, derived provenance (origin/authority), and
//! ``misc`` — with no model, no network, and no mutation. Same log in, same
//! picture out; the chain stays the only truth. Ported from the Python
//! reference byte-for-byte where the conformance goldens pin it.

use std::collections::{HashMap, HashSet};

use bonsai_substrate::events::{
    content_id, ArtifactKind, EdgeRelation, EventType, FactKind, LinkRelation, WithdrawReason,
};
use bonsai_substrate::identity::{canonical_json, claim_id, Span};
use bonsai_substrate::log::{Event, Log};
use bonsai_substrate::text::claim_key;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topic {
    pub id: String,
    pub name: Option<String>,
    pub subtopics: HashSet<String>,
    pub see_also: HashSet<String>,
}

impl Topic {
    /// Every topic above this one, transitively (computed on read, D7).
    pub fn ancestors(&self, topics: &HashMap<String, Topic>) -> HashSet<String> {
        let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
        for (topic_id, topic) in topics {
            for child in &topic.subtopics {
                parents
                    .entry(child.as_str())
                    .or_default()
                    .push(topic_id.as_str());
            }
        }
        let mut found: HashSet<String> = HashSet::new();
        let mut seen: HashSet<&str> = HashSet::new();
        seen.insert(self.id.as_str());
        let mut stack = vec![self.id.as_str()];
        while let Some(node) = stack.pop() {
            for parent in parents.get(node).into_iter().flatten() {
                if seen.insert(parent) {
                    found.insert((*parent).to_string());
                    stack.push(parent);
                }
            }
        }
        found
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Artifact {
    pub digest: String,
    pub size: Option<serde_json::Value>,
    pub mime: Option<String>,
    pub source_uri: Option<String>,
    pub kind: Option<ArtifactKind>,
    pub author: String,
    pub seq: u64,
    pub supersedes: Option<String>,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Belief {
    pub digest: String,
    pub author: String,
    pub seq: u64,
    pub standing: String,
    pub supersedes: Option<String>,
    pub current: bool,
    pub scarred_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scar {
    pub event: String,
    pub target: String,
    pub claim_key: Option<Vec<String>>,
    pub reason_text: Option<String>,
    pub author: String,
    pub seq: u64,
    pub reversals: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub claim: String,
    pub target: Span,
    pub relation: LinkRelation,
    pub author: String,
    pub seq: u64,
    pub target_kind: Option<ArtifactKind>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub claim_id: String,
    pub claim: String,
    pub kind: FactKind,
    pub value: Value,
    pub cites: Option<Vec<Span>>,
    pub author: String,
    pub seq: u64,
    pub reason_text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provenance {
    pub origin: String,
    pub authority: String,
    pub approved_by: Option<String>,
    pub proposal: Option<String>,
    pub batch: Option<String>,
    pub batch_size: Option<i64>,
    pub role: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fold {
    pub seq: u64,
    pub topics: HashMap<String, Topic>,
    pub membership: HashMap<String, HashSet<String>>,
    pub artifacts: HashMap<String, Artifact>,
    pub beliefs: HashMap<String, Belief>,
    pub links: Vec<Link>,
    pub facts: HashMap<(FactKind, String), Fact>,
    pub names: HashMap<String, String>,
    pub sensitivity: HashMap<String, Option<String>>,
    pub misc: Vec<String>,
    pub superseded_by: HashMap<String, Vec<String>>,
    /// Historical lineage over ALL arrival events (superseded digest ->
    /// superseding digests), withdrawn arrivals included — the currency rule
    /// (D102) walks this, so a withdrawn middle arrival cannot resurrect an
    /// ancestor as current. Not serialized into `fold_to_json`.
    pub lineage: HashMap<String, Vec<String>>,
    /// Source URI -> its latest live arrival (max seq, digest). Derived; not
    /// serialized. Resolves a fork's actionable head.
    pub uri_latest: HashMap<String, (u64, String)>,
    pub scars: Vec<Scar>,
    pub provenance: HashMap<String, Provenance>,
    pub batch_counts: HashMap<String, u64>,
}

pub fn artifact_provenance_key(digest: &str) -> String {
    format!("artifact:{digest}")
}

pub fn belief_provenance_key(digest: &str) -> String {
    format!("belief:{digest}")
}

pub fn fact_provenance_key(kind: FactKind, claim_id: &str) -> String {
    format!("fact:{}:{claim_id}", kind.as_str())
}

/// The v1 membership fact claim key: canonical JSON of ``[topic_id, item_id]``.
pub fn membership_key(topic_id: &str, item_id: &str) -> String {
    let arr = Value::Array(vec![
        Value::String(topic_id.to_string()),
        Value::String(item_id.to_string()),
    ]);
    String::from_utf8(canonical_json(&arr).expect("membership key")).expect("utf8")
}

/// Decode a membership claim key; None if it is not the v1 convention.
pub fn parse_membership_key(claim: &str) -> Option<(String, String)> {
    let pair: Value = serde_json::from_str(claim).ok()?;
    match pair {
        Value::Array(items) if items.len() == 2 => {
            let a = items[0].as_str()?.to_string();
            let b = items[1].as_str()?.to_string();
            Some((a, b))
        }
        _ => None,
    }
}

/// The current tracking state: source URI -> its latest live ``track`` fact.
pub fn tracked_facts(folded: &Fold) -> HashMap<String, &Fact> {
    folded
        .facts
        .iter()
        .filter(|((kind, _), _)| *kind == FactKind::Track)
        .map(|((_, _), fact)| (fact.claim.clone(), fact))
        .collect()
}

/// A digest's whole lineage, followed in both directions (D63).
pub fn lineage_component(
    digest: &str,
    superseded_by: &HashMap<String, Vec<String>>,
) -> HashSet<String> {
    let mut predecessors: HashMap<&str, Vec<&str>> = HashMap::new();
    for (source, targets) in superseded_by {
        for target in targets {
            predecessors
                .entry(target.as_str())
                .or_default()
                .push(source.as_str());
        }
    }
    let mut reachable: HashSet<String> = HashSet::new();
    reachable.insert(digest.to_string());
    let mut frontier = vec![digest.to_string()];
    while let Some(node) = frontier.pop() {
        let mut neighbours: Vec<&str> = superseded_by
            .get(&node)
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default();
        if let Some(preds) = predecessors.get(node.as_str()) {
            neighbours.extend(preds.iter().copied());
        }
        for neighbour in neighbours {
            if reachable.insert(neighbour.to_string()) {
                frontier.push(neighbour.to_string());
            }
        }
    }
    reachable
}

/// The live current head(s) reachable from ``digest`` along supersedes edges.
pub fn artifact_heads(folded: &Fold, digest: &str) -> Vec<String> {
    let mut reachable: HashSet<String> = HashSet::new();
    reachable.insert(digest.to_string());
    let mut frontier = vec![digest.to_string()];
    while let Some(node) = frontier.pop() {
        for successor in folded.lineage.get(&node).cloned().unwrap_or_default() {
            if reachable.insert(successor.clone()) {
                frontier.push(successor);
            }
        }
    }
    let mut heads: Vec<String> = reachable
        .iter()
        .filter(|node| {
            folded
                .artifacts
                .get(*node)
                .map(|a| a.current)
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    heads.sort();
    if heads.is_empty() {
        // A URI fork has no supersedes edge, so the actionable head is the
        // URI's latest live arrival when that one is current.
        if let Some(uri) = folded
            .artifacts
            .get(digest)
            .and_then(|a| a.source_uri.clone())
        {
            if let Some((_, latest)) = folded.uri_latest.get(&uri) {
                if folded
                    .artifacts
                    .get(latest)
                    .map(|a| a.current)
                    .unwrap_or(false)
                {
                    return vec![latest.clone()];
                }
            }
        }
        // No current head (a contradictory fork or a dead lineage): fall back
        // to the live nodes for display. Callers that need a *citable* head
        // filter these out.
        let mut live: Vec<String> = reachable
            .iter()
            .filter(|node| folded.artifacts.contains_key(*node))
            .cloned()
            .collect();
        live.sort();
        if !live.is_empty() {
            return live;
        }
        let mut all: Vec<String> = reachable.into_iter().collect();
        all.sort();
        all
    } else {
        heads
    }
}

/// A topic's filings resolved to their current heads (D63).
pub fn resolved_items(folded: &Fold, topic_id: &str) -> HashMap<String, HashSet<String>> {
    let mut resolved: HashMap<String, HashSet<String>> = HashMap::new();
    for item in folded.membership.get(topic_id).cloned().unwrap_or_default() {
        if folded.artifacts.contains_key(&item) {
            for head in artifact_heads(folded, &item) {
                resolved.entry(head).or_default().insert(item.clone());
            }
        } else {
            resolved.entry(item.clone()).or_default().insert(item);
        }
    }
    resolved
}

fn claim_key_of(log: &Log, digest: &str) -> Vec<String> {
    match log.cas().get(digest) {
        Ok(bytes) => claim_key(&String::from_utf8_lossy(&bytes)),
        Err(_) => Vec::new(),
    }
}

fn derive_provenance(
    event: &Event,
    approval: Option<&Event>,
    proposal: Option<&Event>,
) -> Provenance {
    if approval.is_none() {
        return match event.author.as_str() {
            "system" => Provenance {
                origin: "system".into(),
                authority: "none".into(),
                ..Default::default()
            },
            "human" | "root" => Provenance {
                origin: "human".into(),
                authority: event.author.clone(),
                ..Default::default()
            },
            _ => Provenance {
                origin: "agent".into(),
                authority: "direct".into(),
                ..Default::default()
            },
        };
    }
    let approval = approval.unwrap();
    let role = approval
        .payload
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("approver");
    let embedded = proposal.and_then(|p| p.payload.get("event"));
    let embedded_payload = embedded
        .and_then(|e| e.get("payload"))
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    let coauthored = role == "coauthor"
        && embedded.is_some_and(Value::is_object)
        && content_id(event.event_type.as_str(), &event.payload)
            != content_id(
                embedded
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                &embedded_payload,
            );
    let origin = if coauthored {
        "co-authored".to_string()
    } else {
        match proposal
            .and_then(|p| p.payload.get("author"))
            .and_then(Value::as_str)
        {
            Some("system") => "system".to_string(),
            Some("human") | Some("root") => "human".to_string(),
            _ => "agent".to_string(),
        }
    };
    Provenance {
        origin,
        authority: approval.author.clone(),
        approved_by: Some(approval.author.clone()),
        proposal: Some(proposal.map(|p| p.hash.clone()).unwrap_or_else(|| {
            approval
                .payload
                .get("proposal")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })),
        batch: approval
            .payload
            .get("batch")
            .and_then(Value::as_str)
            .map(str::to_string),
        batch_size: approval.payload.get("batch_size").and_then(Value::as_i64),
        role: Some(role.to_string()),
        note: approval
            .payload
            .get("note")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

/// Provenance for one specific event (e.g. a superseded fact-history row).
pub fn event_provenance(log: &Log, event: &Event) -> Provenance {
    let mut approval: Option<Event> = None;
    for candidate in log.events() {
        if candidate.event_type == EventType::Approval
            && candidate.payload.get("event").and_then(Value::as_str) == Some(event.hash.as_str())
        {
            approval = Some(candidate);
            break;
        }
    }
    let proposal = approval
        .as_ref()
        .and_then(|a| a.payload.get("proposal"))
        .and_then(Value::as_str)
        .and_then(|p| log.get_by_hash(p));
    derive_provenance(event, approval.as_ref(), proposal.as_ref())
}

/// Fold the log prefix ``[0..seq]`` (inclusive); ``seq=None`` folds all of it.
pub fn fold(log: &Log, seq: Option<u64>) -> Fold {
    fold_events(log, &log.events(), seq)
}

/// Fold an event slice (such as `log.events()`, possibly shuffled), using
/// `log` only for CAS lookups. Events are filtered to the `seq` prefix and
/// ordered by `seq` before folding, so any permutation of the same events
/// yields the same `Fold`.
pub fn fold_events(log: &Log, events: &[Event], seq: Option<u64>) -> Fold {
    let mut events: Vec<Event> = events
        .iter()
        .filter(|event| seq.is_none_or(|s| event.seq <= s))
        .cloned()
        .collect();
    events.sort_by_key(|event| event.seq);
    let covered = events.last().map(|e| e.seq).unwrap_or(0);

    let mut dead: HashSet<String> = HashSet::new();
    for event in &events {
        if event.event_type == EventType::Withdraw {
            if let Some(t) = event.payload.get("target").and_then(Value::as_str) {
                dead.insert(t.to_string());
            }
        }
    }

    let live: Vec<&Event> = events
        .iter()
        .filter(|e| {
            !matches!(
                e.event_type,
                EventType::RejectedClaim | EventType::Approval | EventType::PolicySet
            ) && !dead.contains(&e.hash)
        })
        .collect();

    let mut artifacts: HashMap<String, Artifact> = HashMap::new();
    let mut beliefs: HashMap<String, Belief> = HashMap::new();
    let mut topics: HashMap<String, Topic> = HashMap::new();
    let mut create_names: HashMap<String, String> = HashMap::new();
    let mut fact_events: HashMap<(FactKind, String), (Value, String, u64)> = HashMap::new();
    let mut links: Vec<(String, Span, LinkRelation, String, u64)> = Vec::new();
    let mut subtopic_edges: HashSet<(String, String)> = HashSet::new();
    let mut see_also_edges: HashSet<(String, String)> = HashSet::new();
    let mut marks: HashMap<String, Option<String>> = HashMap::new();

    for event in &live {
        let payload = &event.payload;
        match event.event_type {
            EventType::ArtifactArrived => {
                let digest = payload["sha256"].as_str().unwrap_or("").to_string();
                if let Some(existing) = artifacts.get_mut(&digest) {
                    if let Some(kind) = payload
                        .get("kind")
                        .and_then(Value::as_str)
                        .and_then(ArtifactKind::from_str)
                    {
                        existing.kind = Some(kind);
                    }
                    if payload.get("supersedes").is_some() {
                        existing.supersedes = payload
                            .get("supersedes")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    // A re-arrival carrying a source_uri updates it (latest
                    // wins), matching the gate's currency rule.
                    if let Some(uri) = payload.get("source_uri").and_then(Value::as_str) {
                        existing.source_uri = Some(uri.to_string());
                    }
                } else {
                    artifacts.insert(
                        digest.clone(),
                        Artifact {
                            digest,
                            size: payload.get("size").cloned(),
                            mime: payload
                                .get("mime")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            source_uri: payload
                                .get("source_uri")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            kind: payload
                                .get("kind")
                                .and_then(Value::as_str)
                                .and_then(ArtifactKind::from_str),
                            author: event.author.clone(),
                            seq: event.seq,
                            supersedes: payload
                                .get("supersedes")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            current: true,
                        },
                    );
                }
            }
            EventType::BeliefAdded => {
                let digest = payload["sha256"].as_str().unwrap_or("").to_string();
                beliefs.entry(digest.clone()).or_insert_with(|| Belief {
                    digest,
                    author: event.author.clone(),
                    seq: event.seq,
                    standing: "hypothesis".into(),
                    supersedes: payload
                        .get("supersedes")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    current: true,
                    scarred_by: None,
                });
            }
            EventType::FactAdded | EventType::FactReplaced => {
                let kind =
                    FactKind::from_str(payload.get("kind").and_then(Value::as_str).unwrap_or(""))
                        .expect("fact kind");
                let cid = claim_id(payload["claim"].as_str().unwrap_or(""));
                fact_events.insert(
                    (kind, cid),
                    (payload.clone(), event.author.clone(), event.seq),
                );
            }
            EventType::Link => {
                let claim = payload["claim"].as_str().unwrap_or("").to_string();
                let target =
                    Span::from_pointer(payload.get("target").expect("target")).expect("target");
                let relation = LinkRelation::from_str(
                    payload
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
                .expect("relation");
                links.push((claim, target, relation, event.author.clone(), event.seq));
            }
            EventType::Edge => {
                let from = payload["from"].as_str().unwrap_or("").to_string();
                let to = payload["to"].as_str().unwrap_or("").to_string();
                let relation = EdgeRelation::from_str(
                    payload
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
                .expect("relation");
                if relation == EdgeRelation::Subtopic {
                    subtopic_edges.insert((from, to));
                } else {
                    see_also_edges.insert((from, to));
                }
            }
            EventType::TopicCreate => {
                let id = payload["id"].as_str().unwrap_or("").to_string();
                if !topics.contains_key(&id) {
                    topics.insert(
                        id.clone(),
                        Topic {
                            id: id.clone(),
                            name: None,
                            subtopics: HashSet::new(),
                            see_also: HashSet::new(),
                        },
                    );
                }
                if let Some(name) = payload.get("name").and_then(Value::as_str) {
                    create_names.insert(id, name.to_string());
                }
            }
            EventType::SensitivityMark => {
                let target = payload["target"].as_str().unwrap_or("").to_string();
                marks.insert(
                    target,
                    payload
                        .get("level")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                );
            }
            _ => {}
        }
    }

    let mut facts: HashMap<(FactKind, String), Fact> = HashMap::new();
    for ((kind, cid), (payload, author, seq)) in &fact_events {
        let raw_cites = payload
            .get("cites")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let cites: Vec<Span> = raw_cites.iter().filter_map(Span::from_pointer).collect();
        facts.insert(
            (*kind, cid.clone()),
            Fact {
                claim_id: cid.clone(),
                claim: payload["claim"].as_str().unwrap_or("").to_string(),
                kind: *kind,
                value: payload.get("value").cloned().unwrap_or(Value::Null),
                cites: if cites.is_empty() { None } else { Some(cites) },
                author: author.clone(),
                seq: *seq,
                reason_text: payload
                    .get("reasonText")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
        );
    }

    let event_by_seq: HashMap<u64, &Event> = events.iter().map(|e| (e.seq, e)).collect();
    let events_by_hash: HashMap<&str, &Event> =
        events.iter().map(|e| (e.hash.as_str(), e)).collect();
    let mut approval_by_accepted: HashMap<&str, &Event> = HashMap::new();
    for event in &events {
        if event.event_type == EventType::Approval {
            if let Some(approved) = event.payload.get("event").and_then(Value::as_str) {
                approval_by_accepted.insert(approved, event);
            }
        }
    }
    let provenance_for_seq = |event_seq: u64| -> Provenance {
        let event = event_by_seq[&event_seq];
        let approval = approval_by_accepted.get(event.hash.as_str()).copied();
        let proposal = approval
            .and_then(|a| a.payload.get("proposal"))
            .and_then(Value::as_str)
            .and_then(|p| events_by_hash.get(p).copied());
        derive_provenance(event, approval, proposal)
    };

    let mut provenance: HashMap<String, Provenance> = HashMap::new();
    for (digest, artifact) in &artifacts {
        provenance.insert(
            artifact_provenance_key(digest),
            provenance_for_seq(artifact.seq),
        );
    }
    for (digest, belief) in &beliefs {
        provenance.insert(
            belief_provenance_key(digest),
            provenance_for_seq(belief.seq),
        );
    }
    for ((kind, cid), fact) in &facts {
        if matches!(
            kind,
            FactKind::Value | FactKind::Choice | FactKind::Decision
        ) {
            provenance.insert(
                fact_provenance_key(*kind, cid),
                provenance_for_seq(fact.seq),
            );
        }
    }

    let mut batch_counts: HashMap<String, u64> = HashMap::new();
    for event in &events {
        if event.event_type == EventType::Approval {
            if let Some(token) = event.payload.get("batch").and_then(Value::as_str) {
                *batch_counts.entry(token.to_string()).or_insert(0) += 1;
            }
        }
    }

    let mut names: HashMap<String, String> = HashMap::new();
    let mut latest_name: HashMap<String, (u64, String)> = HashMap::new();
    for ((kind, _cid), (payload, _author, seq)) in &fact_events {
        if *kind != FactKind::Name {
            continue;
        }
        let (Some(name_string), Some(target)) = (
            payload.get("claim").and_then(Value::as_str),
            payload.get("value").and_then(Value::as_str),
        ) else {
            continue;
        };
        names.insert(name_string.to_string(), target.to_string());
        let replace = match latest_name.get(target) {
            None => true,
            Some((cur, _)) => *seq > *cur,
        };
        if replace {
            latest_name.insert(target.to_string(), (*seq, name_string.to_string()));
        }
    }
    for (topic_id, topic) in topics.iter_mut() {
        topic.name = latest_name
            .get(topic_id)
            .map(|(_, n)| n.clone())
            .or_else(|| create_names.get(topic_id).cloned());
    }

    let mut membership: HashMap<String, HashSet<String>> = HashMap::new();
    for ((kind, _cid), (payload, _author, _seq)) in &fact_events {
        if *kind != FactKind::Membership {
            continue;
        }
        let Some(claim) = payload.get("claim").and_then(Value::as_str) else {
            continue;
        };
        if let Some((topic, item)) = parse_membership_key(claim) {
            if topics.contains_key(&topic) {
                membership.entry(topic).or_default().insert(item);
            }
        }
    }

    // Currency (D102): live-reachability over the historical lineage (all
    // arrival events, withdrawn included), plus the URI-latest rule for forks a
    // no-supersede re-arrival can create. Must match the substrate gate's
    // stale_target_reason exactly.
    let mut lineage: HashMap<String, Vec<String>> = HashMap::new();
    for event in &events {
        if event.event_type != EventType::ArtifactArrived {
            continue;
        }
        let Some(sup) = event.payload.get("supersedes").and_then(Value::as_str) else {
            continue;
        };
        let Some(digest) = event.payload.get("sha256").and_then(Value::as_str) else {
            continue;
        };
        lineage
            .entry(sup.to_string())
            .or_default()
            .push(digest.to_string());
    }
    for succ in lineage.values_mut() {
        succ.sort();
        succ.dedup();
    }
    // Consumers of superseded_by (lineage_component, misc classification) use
    // the same historical graph as the currency rule, so a withdrawn middle
    // arrival cannot split a lineage between the two views.
    let superseded_by: HashMap<String, Vec<String>> = lineage.clone();
    // Latest live arrival per source URI (max seq over live arrival events).
    let mut uri_latest: HashMap<String, (u64, String)> = HashMap::new();
    for event in &live {
        if event.event_type != EventType::ArtifactArrived {
            continue;
        }
        let Some(uri) = event.payload.get("source_uri").and_then(Value::as_str) else {
            continue;
        };
        let Some(digest) = event.payload.get("sha256").and_then(Value::as_str) else {
            continue;
        };
        match uri_latest.entry(uri.to_string()) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                if event.seq > e.get().0 {
                    e.insert((event.seq, digest.to_string()));
                }
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert((event.seq, digest.to_string()));
            }
        }
    }
    let artifact_digests: HashSet<String> = artifacts.keys().cloned().collect();
    let mut live_descendants: HashMap<String, Vec<String>> = HashMap::new();
    for digest in &artifact_digests {
        let mut seen: HashSet<String> = HashSet::from([digest.clone()]);
        let mut stack = vec![digest.clone()];
        let mut out = Vec::new();
        while let Some(node) = stack.pop() {
            for succ in lineage.get(&node).into_iter().flatten() {
                if seen.insert(succ.clone()) {
                    if artifact_digests.contains(succ) {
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

    for (parent, child) in &subtopic_edges {
        if let Some(t) = topics.get_mut(parent) {
            t.subtopics.insert(child.clone());
        }
    }
    for (from, to) in &see_also_edges {
        if let Some(t) = topics.get_mut(from) {
            t.see_also.insert(to.clone());
        }
        if let Some(t) = topics.get_mut(to) {
            t.see_also.insert(from.clone());
        }
    }

    let mut live_supports: HashMap<String, usize> =
        beliefs.keys().map(|d| (d.clone(), 0)).collect();
    let mut external_supports: HashMap<String, bool> =
        beliefs.keys().map(|d| (d.clone(), false)).collect();
    let mut has_link: HashMap<String, bool> = beliefs.keys().map(|d| (d.clone(), false)).collect();
    for (claim, target, relation, _author, _seq) in &links {
        if !beliefs.contains_key(claim) {
            continue;
        }
        *has_link.get_mut(claim).unwrap() = true;
        if *relation == LinkRelation::Supports {
            if target.trunk.is_some() {
                // Support living in another Trunk is not verified by this
                // offline fold.
                *external_supports.get_mut(claim).unwrap() = true;
            } else if artifacts.contains_key(&target.hash) {
                *live_supports.get_mut(claim).unwrap() += 1;
            }
        }
    }
    for (digest, belief) in beliefs.iter_mut() {
        if live_supports[digest] > 0 {
            belief.standing = "substantiated".into();
        } else if external_supports[digest] {
            belief.standing = "external".into();
        } else if has_link[digest] {
            belief.standing = "unsubstantiated".into();
        } else {
            belief.standing = "hypothesis".into();
        }
    }

    let superseded: HashSet<String> = beliefs
        .values()
        .filter_map(|b| b.supersedes.clone())
        .collect();
    for (digest, belief) in beliefs.iter_mut() {
        belief.current = !superseded.contains(digest);
    }

    let mut sensitivity: HashMap<String, Option<String>> = marks.clone();
    let mut queue: Vec<String> = marks.keys().cloned().collect();
    while let Some(digest) = queue.pop() {
        for (claim, target, relation, _author, _seq) in &links {
            if *relation == LinkRelation::Supports
                && target.trunk.is_none()
                && target.hash == digest
                && !sensitivity.contains_key(claim)
            {
                sensitivity.insert(claim.clone(), None);
                queue.push(claim.clone());
            }
        }
        for ((kind, cid), (payload, _author, _seq)) in &fact_events {
            if !matches!(kind, FactKind::Value | FactKind::Choice) || sensitivity.contains_key(cid)
            {
                continue;
            }
            let cites = payload.get("cites").and_then(Value::as_array);
            let touches = cites
                .map(|a| {
                    a.iter().any(|p| {
                        p.get("trunk").is_none()
                            && p.get("hash").and_then(Value::as_str) == Some(digest.as_str())
                    })
                })
                .unwrap_or(false);
            if touches {
                sensitivity.insert(cid.clone(), None);
                queue.push(cid.clone());
            }
        }
    }

    let mut linked: HashSet<String> = HashSet::new();
    for members in membership.values() {
        for item in members {
            if artifacts.contains_key(item) {
                linked.extend(lineage_component(item, &superseded_by));
            } else {
                linked.insert(item.clone());
            }
        }
    }
    let content: HashSet<String> = facts
        .iter()
        .filter(|((kind, _), _)| {
            !matches!(
                kind,
                FactKind::Membership | FactKind::Name | FactKind::Track
            )
        })
        .map(|((_, cid), _)| cid.clone())
        .collect();
    let mut items: HashSet<String> = HashSet::new();
    items.extend(artifacts.keys().cloned());
    items.extend(beliefs.keys().cloned());
    items.extend(content);
    let mut misc: Vec<String> = items.difference(&linked).cloned().collect();
    misc.sort();

    let link_records: Vec<Link> = links
        .iter()
        .map(|(claim, target, relation, author, seq)| Link {
            claim: claim.clone(),
            target: target.clone(),
            relation: *relation,
            author: author.clone(),
            seq: *seq,
            target_kind: if target.trunk.is_none() {
                artifacts.get(&target.hash).and_then(|a| a.kind)
            } else {
                None
            },
        })
        .collect();

    let mut scars: Vec<Scar> = Vec::new();
    let mut scar_keys: HashMap<Vec<String>, String> = HashMap::new();
    let mut scarred_targets: HashSet<String> = HashSet::new();
    for event in &events {
        if event.event_type != EventType::Withdraw {
            continue;
        }
        if event.payload.get("reason").and_then(Value::as_str)
            != Some(WithdrawReason::False.as_str())
        {
            continue;
        }
        let Some(target_hash) = event.payload.get("target").and_then(Value::as_str) else {
            continue;
        };
        let Some(target) = events_by_hash.get(target_hash).copied() else {
            continue;
        };
        if target.event_type != EventType::BeliefAdded {
            continue;
        }
        let target_digest = target.payload["sha256"].as_str().unwrap_or("");
        let key = claim_key_of(log, target_digest);
        scars.push(Scar {
            event: event.hash.clone(),
            target: target.hash.clone(),
            claim_key: if key.is_empty() {
                None
            } else {
                Some(key.clone())
            },
            reason_text: event
                .payload
                .get("reasonText")
                .and_then(Value::as_str)
                .map(str::to_string),
            author: event.author.clone(),
            seq: event.seq,
            reversals: Vec::new(),
        });
        scarred_targets.insert(target.hash.clone());
        if !key.is_empty() {
            scar_keys.entry(key).or_insert(target.hash.clone());
        }
    }
    let mut reversals: HashMap<String, Vec<String>> = HashMap::new();
    for event in &live {
        if event.event_type == EventType::BeliefAdded {
            if let Some(rescinds) = event.payload.get("rescinds").and_then(Value::as_str) {
                if scarred_targets.contains(rescinds) {
                    reversals
                        .entry(rescinds.to_string())
                        .or_default()
                        .push(event.hash.clone());
                }
            }
        }
    }
    for scar in scars.iter_mut() {
        scar.reversals = reversals.get(&scar.target).cloned().unwrap_or_default();
    }
    if !scar_keys.is_empty() {
        for (digest, belief) in beliefs.iter_mut() {
            let key = claim_key_of(log, digest);
            if !key.is_empty() {
                if let Some(target) = scar_keys.get(&key) {
                    belief.scarred_by = Some(target.clone());
                }
            }
        }
    }

    Fold {
        seq: covered,
        topics,
        membership,
        artifacts,
        beliefs,
        links: link_records,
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
    }
}
