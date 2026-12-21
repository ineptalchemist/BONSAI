//! The knowledge graph as graph-native JSON.
//!
//! ``knowledge_graph`` projects one fold into typed ``nodes`` and typed
//! ``edges`` — the shape a viewer draws. Nodes are topics, artifacts, beliefs,
//! and facts; edges are ``subtopic``, ``see_also``, ``filed`` (membership),
//! ``supports``/``contradicts`` (evidence links), ``supersedes`` (lineage), and
//! ``cites`` (fact → artifact span).
//!
//! Output is deterministic for one fold: nodes are sorted by id and edges by
//! ``(kind, source, target)``, so the same log always renders the same picture.
//! ``graph.rs`` keeps the topic-DAG text renderers; this module is the full
//! graph the interactive viewer consumes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use bonsai_substrate::events::FactKind;
use bonsai_substrate::identity::Span;
use serde_json::{json, Value};

use crate::fold::{Fact, Fold};

/// Facts that are *content* rather than internal plumbing. Membership facts
/// feed the `filed` edges and the topic index; name facts name topics; track
/// facts are watcher state. Align on the allow-list the other views use
/// (`query.rs`) rather than a deny-list, so a future plumbing kind stays hidden.
fn is_user_fact(kind: FactKind) -> bool {
    matches!(
        kind,
        FactKind::Value | FactKind::Choice | FactKind::Decision
    )
}

fn short(value: &str, full: bool) -> String {
    if full {
        value.to_string()
    } else {
        value.chars().take(12).collect()
    }
}

fn basename(uri: &str) -> String {
    uri.rsplit('/').next().unwrap_or(uri).to_string()
}

fn topic_node_id(topic_id: &str) -> String {
    format!("topic:{topic_id}")
}

fn artifact_node_id(digest: &str) -> String {
    format!("artifact:{digest}")
}

fn belief_node_id(digest: &str) -> String {
    format!("belief:{digest}")
}

/// A fact node id. The kind is part of the id because `claim_id` hashes only the
/// claim text: the same claim written as two kinds is two distinct facts (the
/// fold keys facts by `(kind, claim_id)`), so dropping the kind would collide
/// them and let `HashMap` order pick the winner — non-deterministic.
fn fact_node_id(kind: FactKind, claim_id: &str) -> String {
    format!("fact:{}:{claim_id}", kind.as_str())
}

fn sorted(set: &HashSet<String>) -> Vec<String> {
    let mut v: Vec<String> = set.iter().cloned().collect();
    v.sort();
    v
}

/// A filed member (artifact, belief, fact, or topic) as a node id.
fn resolve_item(folded: &Fold, fact_ids: &HashMap<String, String>, item: &str) -> Option<String> {
    if folded.topics.contains_key(item) {
        return Some(topic_node_id(item));
    }
    if folded.artifacts.contains_key(item) {
        return Some(artifact_node_id(item));
    }
    if folded.beliefs.contains_key(item) {
        return Some(belief_node_id(item));
    }
    fact_ids.get(item).cloned()
}

/// An evidence-link claim (a belief digest or a fact claim id) as a node id.
fn resolve_claim(folded: &Fold, fact_ids: &HashMap<String, String>, claim: &str) -> Option<String> {
    if folded.beliefs.contains_key(claim) {
        return Some(belief_node_id(claim));
    }
    if let Some(id) = fact_ids.get(claim) {
        return Some(id.clone());
    }
    if folded.artifacts.contains_key(claim) {
        return Some(artifact_node_id(claim));
    }
    None
}

fn ensure_missing(nodes: &mut BTreeMap<String, Value>, id: &str, label: &str) {
    nodes.entry(id.to_string()).or_insert_with(|| {
        json!({
            "id": id,
            "kind": "missing",
            "label": label,
            "missing": true,
        })
    });
}

/// Ensure a topic referenced by an edge has at least a stub node (a withdrawn
/// or never-created topic can still be an edge endpoint). The stub is kind
/// `topic` with `missing: true` so the kind filter and colouring still apply.
fn ensure_topic(nodes: &mut BTreeMap<String, Value>, topic_id: &str, full: bool) {
    let id = topic_node_id(topic_id);
    nodes.entry(id.clone()).or_insert_with(|| {
        json!({
            "id": id,
            "kind": "topic",
            "label": format!("{} (missing)", short(topic_id, full)),
            "topic_id": topic_id,
            "missing": true,
        })
    });
}

/// An evidence/cite target (artifact or belief digest) as a node id, inserting a
/// stub when the target is not live.
fn resolve_target(folded: &Fold, hash: &str, nodes: &mut BTreeMap<String, Value>) -> String {
    if folded.artifacts.contains_key(hash) {
        return artifact_node_id(hash);
    }
    if folded.beliefs.contains_key(hash) {
        return belief_node_id(hash);
    }
    let id = format!("missing:{hash}");
    ensure_missing(nodes, &id, hash);
    id
}

/// A pointer into another Trunk: a distinct external node, never looked up
/// locally and never rendered as a local artifact/belief or missing stub.
fn resolve_external(
    trunk: &str,
    digest: &str,
    nodes: &mut BTreeMap<String, Value>,
    full: bool,
) -> String {
    let id = format!("xtrunk:{trunk}:{digest}");
    nodes.entry(id.clone()).or_insert_with(|| {
        json!({
            "id": id,
            "kind": "external",
            "label": format!("{trunk}:{}", short(digest, full)),
            "trunk": trunk,
            "digest": digest,
        })
    });
    id
}

/// Resolve a span target to a node id: local spans go through the local
/// artifact/belief lookup, foreign spans become external nodes.
fn resolve_span(
    folded: &Fold,
    span: &Span,
    nodes: &mut BTreeMap<String, Value>,
    full: bool,
) -> String {
    if let Some(trunk) = &span.trunk {
        return resolve_external(trunk, &span.hash, nodes, full);
    }
    resolve_target(folded, &span.hash, nodes)
}

/// An item's effective sensitivity level (explicit or inherited), if any.
fn sensitivity_of(folded: &Fold, item: &str) -> Option<String> {
    folded.sensitivity.get(item).cloned().flatten()
}

/// The fold's user facts sorted by `(kind, claim)` — the order both
/// `knowledge_graph` and `topic_graph` consume, so a claim written under two
/// kinds never depends on HashMap iteration order.
fn user_fact_entries(folded: &Fold) -> Vec<(FactKind, &String, &Fact)> {
    let mut entries: Vec<(FactKind, &String, &Fact)> = folded
        .facts
        .iter()
        .filter(|((kind, _), _)| is_user_fact(*kind))
        .map(|((kind, claim_id), fact)| (*kind, claim_id, fact))
        .collect();
    entries.sort_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));
    entries
}

/// The bare-claim → node-id index over user facts. A filing names only the
/// bare claim id; the first sorted kind wins.
fn user_fact_index(folded: &Fold) -> HashMap<String, String> {
    let mut ids = HashMap::new();
    for (kind, claim_id, _) in user_fact_entries(folded) {
        ids.entry(claim_id.to_string())
            .or_insert_with(|| fact_node_id(kind, claim_id));
    }
    ids
}

/// What kind of thing an item id names, if it is live in the fold: a topic,
/// artifact, belief, or user fact. `None` when the id is not live (a withdrawn
/// or never-created target — the full graph draws those as missing stubs).
fn classify_item(
    folded: &Fold,
    fact_ids: &HashMap<String, String>,
    item: &str,
) -> Option<&'static str> {
    if folded.artifacts.contains_key(item) {
        Some("artifact")
    } else if folded.beliefs.contains_key(item) {
        Some("belief")
    } else if fact_ids.contains_key(item) {
        Some("fact")
    } else if folded.topics.contains_key(item) {
        Some("topic")
    } else {
        None
    }
}

/// Build the full knowledge graph for one fold. Deterministic.
pub fn knowledge_graph(folded: &Fold, full: bool) -> Value {
    let mut nodes: BTreeMap<String, Value> = BTreeMap::new();

    // Topics.
    for (topic_id, topic) in &folded.topics {
        let label = match topic.name.as_deref() {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => short(topic_id, full),
        };
        let id = topic_node_id(topic_id);
        nodes.insert(
            id.clone(),
            json!({
                "id": id,
                "kind": "topic",
                "label": label,
                "topic_id": topic_id,
                "name": topic.name,
                "subtopics": sorted(&topic.subtopics),
                "see_also": sorted(&topic.see_also),
            }),
        );
    }

    // Artifacts.
    for (digest, artifact) in &folded.artifacts {
        let label = artifact
            .source_uri
            .as_deref()
            .map(basename)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| short(digest, full));
        let id = artifact_node_id(digest);
        nodes.insert(
            id.clone(),
            json!({
                "id": id,
                "kind": "artifact",
                "label": label,
                "digest": digest,
                "artifact_kind": artifact.kind.map(|k| k.as_str()),
                "source_uri": artifact.source_uri,
                "author": artifact.author,
                "seq": artifact.seq,
                "current": artifact.current,
                "mime": artifact.mime,
                "size": artifact.size,
                "sensitivity": sensitivity_of(folded, digest),
            }),
        );
    }

    // Beliefs. Labels are enriched with the belief text by the facade (the fold
    // carries only digests); here they fall back to the digest.
    for (digest, belief) in &folded.beliefs {
        let id = belief_node_id(digest);
        nodes.insert(
            id.clone(),
            json!({
                "id": id,
                "kind": "belief",
                "label": format!("belief {}", short(digest, full)),
                "digest": digest,
                "standing": belief.standing,
                "author": belief.author,
                "seq": belief.seq,
                "current": belief.current,
                "scarred_by": belief.scarred_by,
                "sensitivity": sensitivity_of(folded, digest),
            }),
        );
    }

    // Facts, plus a bare-claim → node-id index for membership/link resolution.
    // `user_fact_entries` is sorted, so the index never depends on HashMap
    // order (the same claim under two kinds is two distinct nodes).
    let fact_ids = user_fact_index(folded);
    for (kind, claim_id, fact) in user_fact_entries(folded) {
        let id = fact_node_id(kind, claim_id);
        let value_text = match &fact.value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let label = format!("{} = {}", fact.claim, value_text);
        nodes.entry(id.clone()).or_insert_with(|| {
            json!({
                "id": id,
                "kind": "fact",
                "label": if full { label.clone() } else { short(&label, full) },
                "claim_id": claim_id,
                "fact_kind": kind.as_str(),
                "claim": fact.claim,
                "value": fact.value,
                "reason_text": fact.reason_text,
                "author": fact.author,
                "seq": fact.seq,
                "sensitivity": sensitivity_of(folded, claim_id),
            })
        });
    }

    // Edges, deduped and sorted by (kind, source, target).
    let mut edges: BTreeSet<(String, String, String)> = BTreeSet::new();

    // Topic DAG.
    for (topic_id, topic) in &folded.topics {
        for child in &topic.subtopics {
            ensure_topic(&mut nodes, child, full);
            edges.insert((
                "subtopic".into(),
                topic_node_id(topic_id),
                topic_node_id(child),
            ));
        }
        for peer in &topic.see_also {
            ensure_topic(&mut nodes, peer, full);
            let (a, b) = if topic_id.as_str() < peer.as_str() {
                (topic_id.as_str(), peer.as_str())
            } else {
                (peer.as_str(), topic_id.as_str())
            };
            edges.insert(("see_also".into(), topic_node_id(a), topic_node_id(b)));
        }
    }

    // Membership (filed items).
    for (topic_id, members) in &folded.membership {
        ensure_topic(&mut nodes, topic_id, full);
        let source = topic_node_id(topic_id);
        for item in members {
            let target = match resolve_item(folded, &fact_ids, item) {
                Some(id) => id,
                None => {
                    let id = format!("missing:{item}");
                    ensure_missing(&mut nodes, &id, &short(item, full));
                    id
                }
            };
            edges.insert(("filed".into(), source.clone(), target));
        }
    }

    // Evidence links: claim → target span (supports/contradicts).
    for link in &folded.links {
        let Some(source) = resolve_claim(folded, &fact_ids, &link.claim) else {
            continue;
        };
        let target = resolve_span(folded, &link.target, &mut nodes, full);
        edges.insert((link.relation.as_str().to_string(), source, target));
    }

    // Fact cites: fact → artifact span.
    for fact in folded.facts.values() {
        if !is_user_fact(fact.kind) {
            continue;
        }
        let Some(cites) = &fact.cites else {
            continue;
        };
        let source = fact_node_id(fact.kind, &fact.claim_id);
        for span in cites {
            let target = resolve_span(folded, span, &mut nodes, full);
            edges.insert(("cites".into(), source.clone(), target));
        }
    }

    // Supersedes lineage: draw the live chain (newer → older). The predecessor
    // may have been withdrawn, so resolve it through a stub-bearing helper.
    for (digest, artifact) in &folded.artifacts {
        if let Some(old) = &artifact.supersedes {
            let target = resolve_target(folded, old, &mut nodes);
            edges.insert(("supersedes".into(), artifact_node_id(digest), target));
        }
    }
    for (digest, belief) in &folded.beliefs {
        if let Some(old) = &belief.supersedes {
            let target = resolve_target(folded, old, &mut nodes);
            edges.insert(("supersedes".into(), belief_node_id(digest), target));
        }
    }

    let nodes: Vec<Value> = nodes.into_values().collect();
    let edges: Vec<Value> = edges
        .into_iter()
        .map(|(kind, source, target)| json!({"kind": kind, "source": source, "target": target}))
        .collect();

    json!({
        "seq": folded.seq,
        "nodes": nodes,
        "edges": edges,
    })
}

/// The topic DAG alone — the trunk-level view. Nodes are topics carrying
/// `members` counts by kind (for sizing: how much sits under each topic);
/// `subtopic` and `see_also` are the only edges. Members themselves are
/// omitted — reach them with [`local_graph`] over this or the full graph.
/// Deterministic for one fold.
pub fn topic_graph(folded: &Fold, full: bool) -> Value {
    let fact_ids = user_fact_index(folded);

    // Direct-member counts by kind. A topic filed under a topic is the
    // subtopic relation itself, so only artifacts, beliefs, and facts count;
    // non-live targets (missing stubs in the full graph) do not.
    let mut members: HashMap<&str, (usize, usize, usize)> = HashMap::new();
    for (topic_id, items) in &folded.membership {
        let mut counts = (0, 0, 0);
        for item in items {
            match classify_item(folded, &fact_ids, item) {
                Some("artifact") => counts.0 += 1,
                Some("belief") => counts.1 += 1,
                Some("fact") => counts.2 += 1,
                _ => {}
            }
        }
        members.insert(topic_id.as_str(), counts);
    }

    let mut nodes: BTreeMap<String, Value> = BTreeMap::new();
    for (topic_id, topic) in &folded.topics {
        let label = match topic.name.as_deref() {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => short(topic_id, full),
        };
        let (artifacts, beliefs, facts) =
            members.get(topic_id.as_str()).copied().unwrap_or((0, 0, 0));
        let id = topic_node_id(topic_id);
        nodes.insert(
            id.clone(),
            json!({
                "id": id,
                "kind": "topic",
                "label": label,
                "topic_id": topic_id,
                "name": topic.name,
                "subtopics": sorted(&topic.subtopics),
                "see_also": sorted(&topic.see_also),
                "members": {
                    "artifact": artifacts,
                    "belief": beliefs,
                    "fact": facts,
                },
            }),
        );
    }

    let mut edges: BTreeSet<(String, String, String)> = BTreeSet::new();
    for (topic_id, topic) in &folded.topics {
        for child in &topic.subtopics {
            ensure_topic(&mut nodes, child, full);
            edges.insert((
                "subtopic".into(),
                topic_node_id(topic_id),
                topic_node_id(child),
            ));
        }
        for peer in &topic.see_also {
            ensure_topic(&mut nodes, peer, full);
            let (a, b) = if topic_id.as_str() < peer.as_str() {
                (topic_id.as_str(), peer.as_str())
            } else {
                (peer.as_str(), topic_id.as_str())
            };
            edges.insert(("see_also".into(), topic_node_id(a), topic_node_id(b)));
        }
    }

    json!({
        "seq": folded.seq,
        "nodes": nodes.into_values().collect::<Vec<_>>(),
        "edges": edges
            .into_iter()
            .map(|(kind, source, target)| json!({"kind": kind, "source": source, "target": target}))
            .collect::<Vec<_>>(),
    })
}

/// The `id` of a graph node, if it has one.
fn node_id(value: &Value) -> Option<&str> {
    value.get("id").and_then(Value::as_str)
}

/// The neighborhood of `focus` within a graph produced by `knowledge_graph`
/// or `topic_graph`, `hops` out along edges in either direction: the reached
/// nodes plus the edges fully inside the set, in the input's own
/// (deterministic) order. `None` when `focus` is not a node of `graph` — a
/// caller should treat that as a bad reference, not an empty view.
pub fn local_graph(graph: &Value, focus: &str, hops: u64) -> Option<Value> {
    let nodes = graph.get("nodes")?.as_array()?;
    let edges = graph.get("edges")?.as_array()?;

    let known: HashSet<&str> = nodes.iter().filter_map(node_id).collect();
    if !known.contains(focus) {
        return None;
    }

    // Undirected adjacency (evidence and lineage edges are directed, but a
    // neighborhood reaches through them both ways).
    let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in edges {
        let (Some(source), Some(target)) = (
            edge.get("source").and_then(Value::as_str),
            edge.get("target").and_then(Value::as_str),
        ) else {
            continue;
        };
        adjacency.entry(source).or_default().push(target);
        adjacency.entry(target).or_default().push(source);
    }

    let mut reached: HashSet<&str> = HashSet::from([focus]);
    let mut frontier: Vec<&str> = vec![focus];
    for _ in 0..hops {
        let mut next: Vec<&str> = Vec::new();
        for id in &frontier {
            if let Some(neighbors) = adjacency.get(id) {
                for neighbor in neighbors {
                    if reached.insert(neighbor) {
                        next.push(neighbor);
                    }
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }

    let out_nodes: Vec<&Value> = nodes
        .iter()
        .filter(|node| node_id(node).is_some_and(|id| reached.contains(id)))
        .collect();
    let out_edges: Vec<&Value> = edges
        .iter()
        .filter(|edge| {
            let source = edge.get("source").and_then(Value::as_str);
            let target = edge.get("target").and_then(Value::as_str);
            source.is_some_and(|s| reached.contains(s))
                && target.is_some_and(|t| reached.contains(t))
        })
        .collect();

    Some(json!({
        "seq": graph.get("seq").cloned().unwrap_or(Value::Null),
        "nodes": out_nodes,
        "edges": out_edges,
    }))
}

/// A store's census for the viewer's Trunk landing cards: node counts by
/// kind. Artifacts and beliefs count live heads only (a superseded version is
/// still a node of the full graph, but it is history, not inventory); facts
/// are keyed current-only by the fold; topics are live by definition.
/// Deterministic.
pub fn store_counts(folded: &Fold) -> Value {
    json!({
        "topics": folded.topics.len(),
        "artifacts": folded.artifacts.values().filter(|a| a.current).count(),
        "beliefs": folded.beliefs.values().filter(|b| b.current).count(),
        "facts": folded.facts.values().filter(|f| is_user_fact(f.kind)).count(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::{Artifact, Belief, Fact, Link, Topic};
    use bonsai_substrate::events::{ArtifactKind, FactKind, LinkRelation};
    use bonsai_substrate::identity::{claim_id, Span};

    fn named(id: &str, name: &str) -> Topic {
        Topic {
            id: id.into(),
            name: Some(name.into()),
            subtopics: HashSet::new(),
            see_also: HashSet::new(),
        }
    }

    /// The graph invariant: every edge endpoint is a node.
    fn assert_endpoints_exist(g: &Value) {
        let ids: HashSet<&str> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        for edge in g["edges"].as_array().unwrap() {
            let source = edge["source"].as_str().unwrap();
            let target = edge["target"].as_str().unwrap();
            assert!(ids.contains(source), "edge source {source:?} is not a node");
            assert!(ids.contains(target), "edge target {target:?} is not a node");
        }
    }

    #[test]
    fn knowledge_graph_is_deterministic_and_complete() {
        let mut folded = Fold {
            seq: 42,
            ..Fold::default()
        };

        let mut t1 = named("t1", "Topic One");
        t1.subtopics.insert("t2".into());
        folded.topics.insert("t1".into(), t1);
        folded.topics.insert("t2".into(), named("t2", "Topic Two"));

        let art = "a".repeat(64);
        let bel = "b".repeat(64);
        folded.artifacts.insert(
            art.clone(),
            Artifact {
                digest: art.clone(),
                size: None,
                mime: Some("text/markdown".into()),
                source_uri: Some("vault/note.md".into()),
                kind: Some(ArtifactKind::Note),
                author: "human".into(),
                seq: 3,
                supersedes: None,
                current: true,
            },
        );
        folded.beliefs.insert(
            bel.clone(),
            Belief {
                digest: bel.clone(),
                author: "human".into(),
                seq: 4,
                standing: "substantiated".into(),
                supersedes: None,
                current: true,
                scarred_by: None,
            },
        );
        folded.facts.insert(
            (FactKind::Value, "claim1".into()),
            Fact {
                claim_id: "claim1".into(),
                claim: "color".into(),
                kind: FactKind::Value,
                value: json!("blue"),
                cites: Some(vec![Span {
                    hash: art.clone(),
                    offset: 0,
                    length: 4,
                    trunk: None,
                }]),
                author: "human".into(),
                seq: 5,
                reason_text: None,
            },
        );
        folded.membership.insert(
            "t1".into(),
            [art.clone(), bel.clone()].into_iter().collect(),
        );
        // A membership fact is internal plumbing: filed edges come from it, but
        // it must not surface as a fact node of its own.
        folded.facts.insert(
            (FactKind::Membership, "m1".into()),
            Fact {
                claim_id: "m1".into(),
                claim: "[\"t1\",\"x\"]".into(),
                kind: FactKind::Membership,
                value: json!(true),
                cites: None,
                author: "human".into(),
                seq: 7,
                reason_text: None,
            },
        );
        folded.links.push(Link {
            claim: bel.clone(),
            target: Span {
                hash: art.clone(),
                offset: 0,
                length: 4,
                trunk: None,
            },
            relation: LinkRelation::Supports,
            author: "human".into(),
            seq: 6,
            target_kind: Some(ArtifactKind::Note),
        });

        let g = knowledge_graph(&folded, true);
        assert_eq!(g, knowledge_graph(&folded, true), "deterministic");
        assert_endpoints_exist(&g);

        let ids: Vec<String> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect();
        assert!(ids.contains(&"topic:t1".to_string()));
        assert!(ids.contains(&"topic:t2".to_string()));
        assert!(ids.contains(&format!("artifact:{art}")));
        assert!(ids.contains(&format!("belief:{bel}")));
        assert!(ids.contains(&"fact:value:claim1".to_string()));
        assert!(
            !ids.iter().any(|id| id.starts_with("fact:membership:")),
            "membership facts must not become nodes"
        );

        let kinds: Vec<&str> = g["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect();
        for kind in ["subtopic", "filed", "supports", "cites"] {
            assert!(kinds.contains(&kind), "missing edge kind {kind}");
        }
    }

    #[test]
    fn unresolved_targets_become_missing_stubs() {
        let mut folded = Fold::default();
        let ghost = "c".repeat(64);
        folded
            .membership
            .insert("t1".into(), [ghost.clone()].into_iter().collect());
        let g = knowledge_graph(&folded, true);
        assert_endpoints_exist(&g);
        let ids: Vec<&str> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&format!("missing:{ghost}").as_str()));
    }

    #[test]
    fn one_claim_under_two_kinds_is_two_nodes() {
        // `claim_id` hashes only the claim text; the fold keys facts by
        // (kind, claim_id). Distinct kinds must be distinct nodes, and the
        // result must not depend on HashMap iteration order.
        let mut folded = Fold::default();
        let cid = claim_id("same claim");
        for (kind, seq, reason) in [
            (FactKind::Value, 1u64, None),
            (FactKind::Choice, 2u64, Some("because".to_string())),
        ] {
            folded.facts.insert(
                (kind, cid.clone()),
                Fact {
                    claim_id: cid.clone(),
                    claim: "same claim".into(),
                    kind,
                    value: json!("x"),
                    cites: None,
                    author: "human".into(),
                    seq,
                    reason_text: reason,
                },
            );
        }
        let g = knowledge_graph(&folded, true);
        assert_endpoints_exist(&g);
        let ids: Vec<&str> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&format!("fact:value:{cid}").as_str()));
        assert!(ids.contains(&format!("fact:choice:{cid}").as_str()));
        assert_eq!(ids.len(), 2, "both kinds are distinct nodes");
    }

    #[test]
    fn topic_graph_is_the_dag_with_member_counts() {
        let mut folded = Fold {
            seq: 42,
            ..Fold::default()
        };
        let mut t1 = named("t1", "Topic One");
        t1.subtopics.insert("t2".into());
        folded.topics.insert("t1".into(), t1);
        folded.topics.insert("t2".into(), named("t2", "Topic Two"));

        let art = "a".repeat(64);
        let bel = "b".repeat(64);
        folded.artifacts.insert(
            art.clone(),
            Artifact {
                digest: art.clone(),
                size: None,
                mime: Some("text/markdown".into()),
                source_uri: Some("vault/note.md".into()),
                kind: Some(ArtifactKind::Note),
                author: "human".into(),
                seq: 3,
                supersedes: None,
                current: true,
            },
        );
        folded.beliefs.insert(
            bel.clone(),
            Belief {
                digest: bel.clone(),
                author: "human".into(),
                seq: 4,
                standing: "substantiated".into(),
                supersedes: None,
                current: true,
                scarred_by: None,
            },
        );
        folded.facts.insert(
            (FactKind::Value, "claim1".into()),
            Fact {
                claim_id: "claim1".into(),
                claim: "color".into(),
                kind: FactKind::Value,
                value: json!("blue"),
                cites: None,
                author: "human".into(),
                seq: 5,
                reason_text: None,
            },
        );
        // One artifact, one belief, one fact under t1; one artifact and a
        // withdrawn target under t2. A topic filed under a topic is the
        // subtopic relation, not a member.
        folded.membership.insert(
            "t1".into(),
            [art.clone(), bel.clone(), "claim1".into()]
                .into_iter()
                .collect(),
        );
        folded.membership.insert(
            "t2".into(),
            [art.clone(), "ghost".into()].into_iter().collect(),
        );

        let g = topic_graph(&folded, true);
        assert_eq!(g, topic_graph(&folded, true), "deterministic");
        assert_endpoints_exist(&g);

        let nodes = g["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 2, "only topics are nodes");
        let t1 = nodes.iter().find(|n| n["id"] == "topic:t1").unwrap();
        assert_eq!(t1["members"]["artifact"], 1);
        assert_eq!(t1["members"]["belief"], 1);
        assert_eq!(t1["members"]["fact"], 1);
        let t2 = nodes.iter().find(|n| n["id"] == "topic:t2").unwrap();
        assert_eq!(t2["members"]["artifact"], 1, "the ghost is not a member");

        let edge_kinds: Vec<&str> = g["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect();
        assert_eq!(edge_kinds, vec!["subtopic"], "no filed/supports/… edges");
    }

    #[test]
    fn local_graph_bounds_the_walk() {
        // A chain: t1 -subtopic-> t2 -subtopic-> t3, artifact filed under t2.
        let mut folded = Fold {
            seq: 9,
            ..Fold::default()
        };
        let mut t1 = named("t1", "One");
        t1.subtopics.insert("t2".into());
        let mut t2 = named("t2", "Two");
        t2.subtopics.insert("t3".into());
        folded.topics.insert("t1".into(), t1);
        folded.topics.insert("t2".into(), t2);
        folded.topics.insert("t3".into(), named("t3", "Three"));
        let art = "a".repeat(64);
        folded.artifacts.insert(
            art.clone(),
            Artifact {
                digest: art.clone(),
                size: None,
                mime: None,
                source_uri: Some("vault/note.md".into()),
                kind: None,
                author: "human".into(),
                seq: 2,
                supersedes: None,
                current: true,
            },
        );
        folded
            .membership
            .insert("t2".into(), [art].into_iter().collect());

        let g = knowledge_graph(&folded, true);

        // hops=0: the focus alone.
        let zero = local_graph(&g, "topic:t1", 0).unwrap();
        assert_eq!(zero["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(zero["edges"].as_array().unwrap().len(), 0);

        // hops=1 from t1: t1 + t2, but not t3 or the artifact under t2.
        let one = local_graph(&g, "topic:t1", 1).unwrap();
        let ids: Vec<&str> = one["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["topic:t1", "topic:t2"]);
        assert_endpoints_exist(&one);

        // hops=2 from t1 reaches through t2 to the artifact and t3.
        let two = local_graph(&g, "topic:t1", 2).unwrap();
        let count = two["nodes"].as_array().unwrap().len();
        assert_eq!(count, 4);

        // The walk is undirected: from the artifact back up to t2 in one hop.
        let from_art = local_graph(&g, &format!("artifact:{}", "a".repeat(64)), 1).unwrap();
        let ids: Vec<&str> = from_art["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"topic:t2"));

        // An unknown focus is a bad reference, not an empty view.
        assert!(local_graph(&g, "topic:nope", 1).is_none());

        // Deterministic.
        assert_eq!(two, local_graph(&g, "topic:t1", 2).unwrap());
    }

    #[test]
    fn store_counts_live_heads_only() {
        let mut folded = Fold {
            seq: 9,
            ..Fold::default()
        };
        folded.topics.insert("t1".into(), named("t1", "One"));
        let live = "a".repeat(64);
        let old = "b".repeat(64);
        folded.artifacts.insert(
            live.clone(),
            Artifact {
                digest: live.clone(),
                size: None,
                mime: None,
                source_uri: None,
                kind: None,
                author: "human".into(),
                seq: 1,
                supersedes: None,
                current: true,
            },
        );
        // A superseded arrival is history, not inventory.
        folded.artifacts.insert(
            old.clone(),
            Artifact {
                digest: old.clone(),
                size: None,
                mime: None,
                source_uri: None,
                kind: None,
                author: "human".into(),
                seq: 2,
                supersedes: Some(live.clone()),
                current: false,
            },
        );
        folded.beliefs.insert(
            "c".repeat(64),
            Belief {
                digest: "c".repeat(64),
                author: "human".into(),
                seq: 3,
                standing: "substantiated".into(),
                supersedes: None,
                current: false,
                scarred_by: None,
            },
        );
        folded.facts.insert(
            (FactKind::Value, "claim1".into()),
            Fact {
                claim_id: "claim1".into(),
                claim: "color".into(),
                kind: FactKind::Value,
                value: json!("blue"),
                cites: None,
                author: "human".into(),
                seq: 4,
                reason_text: None,
            },
        );
        // Membership facts are plumbing, not census rows.
        folded.facts.insert(
            (FactKind::Membership, "m1".into()),
            Fact {
                claim_id: "m1".into(),
                claim: "[\"t1\",\"x\"]".into(),
                kind: FactKind::Membership,
                value: json!(true),
                cites: None,
                author: "human".into(),
                seq: 5,
                reason_text: None,
            },
        );

        let counts = store_counts(&folded);
        assert_eq!(counts, store_counts(&folded), "deterministic");
        assert_eq!(counts["topics"], 1);
        assert_eq!(counts["artifacts"], 1, "the superseded arrival is excluded");
        assert_eq!(counts["beliefs"], 0, "a non-current belief is excluded");
        assert_eq!(counts["facts"], 1, "membership facts are excluded");
    }

    #[test]
    fn output_is_sorted_and_covers_peer_and_lineage_edges() {
        // The determinism guarantee rests on BTreeMap/BTreeSet ordering, so
        // pin it directly rather than comparing two same-process calls (whose
        // HashMap iteration order coincides).
        let mut folded = Fold::default();
        let mut t1 = named("t1", "One");
        t1.see_also.insert("t2".into());
        folded.topics.insert("t1".into(), t1);
        folded.topics.insert("t2".into(), named("t2", "Two"));

        let old = "b".repeat(64);
        let new = "a".repeat(64);
        folded.artifacts.insert(
            old.clone(),
            Artifact {
                digest: old.clone(),
                size: None,
                mime: None,
                source_uri: Some("vault/old.md".into()),
                kind: None,
                author: "human".into(),
                seq: 1,
                supersedes: None,
                current: false,
            },
        );
        folded.artifacts.insert(
            new.clone(),
            Artifact {
                digest: new.clone(),
                size: None,
                mime: None,
                source_uri: Some("vault/new.md".into()),
                kind: None,
                author: "human".into(),
                seq: 2,
                supersedes: Some(old.clone()),
                current: true,
            },
        );

        let g = knowledge_graph(&folded, true);
        assert_endpoints_exist(&g);

        let ids: Vec<&str> = g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();
        assert_eq!(ids, sorted_ids, "nodes must be emitted sorted by id");

        let edges: Vec<(&str, &str, &str)> = g["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["kind"].as_str().unwrap(),
                    e["source"].as_str().unwrap(),
                    e["target"].as_str().unwrap(),
                )
            })
            .collect();
        let mut sorted_edges = edges.clone();
        sorted_edges.sort();
        assert_eq!(
            edges, sorted_edges,
            "edges must be sorted by (kind, source, target)"
        );

        let kinds: Vec<&str> = edges.iter().map(|(kind, _, _)| *kind).collect();
        assert!(kinds.contains(&"see_also"), "see_also edge present");
        assert!(kinds.contains(&"supersedes"), "supersedes edge present");
    }
}
