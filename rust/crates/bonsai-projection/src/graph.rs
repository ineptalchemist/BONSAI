//! The topic DAG as a picture: a deterministic renderer of fold structure to
//! Mermaid, Graphviz DOT, or a plain-text tree. Node keys are internal
//! (``t0..tN`` in sorted topic-id order); a withdrawn member endpoint becomes a
//! ``(missing)`` stub. Output is byte-identical for one fold.

use std::collections::{HashMap, HashSet};

use crate::fold::Fold;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicNode {
    pub key: String,
    pub label: String,
    pub orphaned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicGraph {
    pub nodes: Vec<TopicNode>,
    pub subtopic_edges: Vec<(String, String)>,
    pub see_also_edges: Vec<(String, String)>,
}

fn short(value: &str, full: bool) -> String {
    if full {
        value.to_string()
    } else {
        value.chars().take(12).collect()
    }
}

fn label_of(folded: &Fold, topic_id: &str, full: bool) -> String {
    match folded.topics[topic_id].name.as_deref() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => short(topic_id, full),
    }
}

/// Build the topic DAG for rendering; deterministic for one fold.
pub fn topic_graph(folded: &Fold, full: bool) -> TopicGraph {
    let mut topic_ids: Vec<&String> = folded.topics.keys().collect();
    topic_ids.sort();
    let mut keys: HashMap<String, String> = HashMap::new();
    for (index, topic_id) in topic_ids.iter().enumerate() {
        keys.insert((*topic_id).clone(), format!("t{index}"));
    }

    let mut subtopic_pairs: HashSet<(String, String)> = HashSet::new();
    let mut see_also_pairs: HashSet<(String, String)> = HashSet::new();
    for topic_id in &topic_ids {
        let topic = &folded.topics[*topic_id];
        for child in &topic.subtopics {
            subtopic_pairs.insert(((**topic_id).clone(), child.clone()));
        }
        for peer in &topic.see_also {
            let pair = if topic_id.as_str() < peer.as_str() {
                ((**topic_id).clone(), peer.clone())
            } else {
                (peer.clone(), (**topic_id).clone())
            };
            see_also_pairs.insert(pair);
        }
    }

    let mut referenced: HashSet<String> = HashSet::new();
    for (a, b) in subtopic_pairs.iter().chain(see_also_pairs.iter()) {
        referenced.insert(a.clone());
        referenced.insert(b.clone());
    }
    let mut missing: Vec<String> = referenced
        .into_iter()
        .filter(|id| !keys.contains_key(id))
        .collect();
    missing.sort();

    let mut nodes: Vec<TopicNode> = topic_ids
        .iter()
        .map(|topic_id| TopicNode {
            key: keys[*topic_id].clone(),
            label: label_of(folded, topic_id, full),
            orphaned: false,
        })
        .collect();
    for (index, topic_id) in missing.iter().enumerate() {
        let key = format!("t{}", topic_ids.len() + index);
        keys.insert(topic_id.clone(), key.clone());
        nodes.push(TopicNode {
            key,
            label: format!("{} (missing)", short(topic_id, full)),
            orphaned: true,
        });
    }

    let mut subtopic_pairs_sorted: Vec<&(String, String)> = subtopic_pairs.iter().collect();
    subtopic_pairs_sorted.sort();
    let subtopic_edges: Vec<(String, String)> = subtopic_pairs_sorted
        .iter()
        .map(|(p, c)| (keys[p].clone(), keys[c].clone()))
        .collect();
    let mut see_also_pairs_sorted: Vec<&(String, String)> = see_also_pairs.iter().collect();
    see_also_pairs_sorted.sort();
    let see_also_edges: Vec<(String, String)> = see_also_pairs_sorted
        .iter()
        .map(|(a, b)| (keys[a].clone(), keys[b].clone()))
        .collect();

    TopicGraph {
        nodes,
        subtopic_edges,
        see_also_edges,
    }
}

fn mermaid_text(label: &str) -> String {
    let text = label.split_whitespace().collect::<Vec<_>>().join(" ");
    text.replace('#', "#35;")
        .replace('\\', "#92;")
        .replace('"', "#34;")
        .replace('&', "#38;")
        .replace('<', "#60;")
        .replace('>', "#62;")
        .replace('[', "#91;")
        .replace(']', "#93;")
}

pub fn to_mermaid(graph: &TopicGraph, seq: Option<u64>) -> String {
    let mut provenance = "%% bonsai graph - topic DAG".to_string();
    if let Some(seq) = seq {
        provenance.push_str(&format!(" (fold at seq {seq})"));
    }
    let mut lines = vec!["flowchart TD".to_string(), format!("    {provenance}")];
    for node in &graph.nodes {
        lines.push(format!("    {}[\"{}\"]", node.key, mermaid_text(&node.label)));
    }
    for (parent, child) in &graph.subtopic_edges {
        lines.push(format!("    {parent} --> {child}"));
    }
    for (a, b) in &graph.see_also_edges {
        lines.push(format!("    {a} -.- {b}"));
    }
    if graph.nodes.is_empty() {
        lines.push("    %% no topics".to_string());
    }
    lines.join("\n")
}

fn dot_text(label: &str) -> String {
    let text = label.split_whitespace().collect::<Vec<_>>().join(" ");
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn to_dot(graph: &TopicGraph, seq: Option<u64>) -> String {
    let mut provenance = "// bonsai graph - topic DAG".to_string();
    if let Some(seq) = seq {
        provenance.push_str(&format!(" (fold at seq {seq})"));
    }
    let mut lines = vec![
        "digraph bonsai {".to_string(),
        format!("    {provenance}"),
        "    rankdir=TB;".to_string(),
        "    node [shape=box];".to_string(),
    ];
    for node in &graph.nodes {
        let mut attributes = format!("label=\"{}\"", dot_text(&node.label));
        if node.orphaned {
            attributes.push_str(", style=dashed");
        }
        lines.push(format!("    {} [{attributes}];", node.key));
    }
    for (parent, child) in &graph.subtopic_edges {
        lines.push(format!("    {parent} -> {child};"));
    }
    for (a, b) in &graph.see_also_edges {
        lines.push(format!("    {a} -> {b} [dir=none, style=dotted];"));
    }
    if graph.nodes.is_empty() {
        lines.push("    empty [label=\"no topics\"];".to_string());
    }
    lines.push("}".to_string());
    lines.join("\n")
}

pub fn to_tree(graph: &TopicGraph, seq: Option<u64>) -> String {
    let mut header = "topic DAG".to_string();
    if let Some(seq) = seq {
        header.push_str(&format!(" (fold at seq {seq})"));
    }

    let labels: HashMap<&str, String> = graph
        .nodes
        .iter()
        .map(|n| (n.key.as_str(), n.label.split_whitespace().collect::<Vec<_>>().join(" ")))
        .collect();
    let mut children: HashMap<&str, Vec<&str>> =
        graph.nodes.iter().map(|n| (n.key.as_str(), Vec::new())).collect();
    let mut has_parent: HashMap<&str, bool> =
        graph.nodes.iter().map(|n| (n.key.as_str(), false)).collect();
    for (parent, child) in &graph.subtopic_edges {
        children.get_mut(parent.as_str()).unwrap().push(child.as_str());
        *has_parent.get_mut(child.as_str()).unwrap() = true;
    }

    let mut lines: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();

    fn walk<'a>(
        key: &'a str,
        prefix: &str,
        last: bool,
        labels: &HashMap<&str, String>,
        children: &HashMap<&str, Vec<&'a str>>,
        seen: &mut HashSet<&'a str>,
        lines: &mut Vec<String>,
    ) {
        let shared = seen.contains(key);
        let suffix = if shared { "  (shared)" } else { "" };
        let branch = if last { "└── " } else { "├── " };
        lines.push(format!("{prefix}{branch}{}{suffix}", labels[key]));
        if shared {
            return;
        }
        seen.insert(key);
        let kids = children.get(key).cloned().unwrap_or_default();
        for (index, kid) in kids.iter().enumerate() {
            let child_prefix = if last { "    " } else { "│   " };
            walk(kid, &format!("{prefix}{child_prefix}"), index == kids.len() - 1, labels, children, seen, lines);
        }
    }

    fn group<'a>(
        key: &'a str,
        marker: &str,
        labels: &HashMap<&str, String>,
        children: &HashMap<&str, Vec<&'a str>>,
        seen: &mut HashSet<&'a str>,
        lines: &mut Vec<String>,
    ) {
        lines.push(format!("{}{marker}", labels[key]));
        seen.insert(key);
        let kids = children.get(key).cloned().unwrap_or_default();
        for (index, kid) in kids.iter().enumerate() {
            walk(kid, "", index == kids.len() - 1, labels, children, seen, lines);
        }
    }

    let roots: Vec<&str> = graph
        .nodes
        .iter()
        .map(|n| n.key.as_str())
        .filter(|k| !has_parent[k])
        .collect();
    for (index, root) in roots.iter().enumerate() {
        if index > 0 {
            lines.push(String::new());
        }
        group(root, "", &labels, &children, &mut seen, &mut lines);
    }

    for node in &graph.nodes {
        if seen.contains(node.key.as_str()) {
            continue;
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        group(node.key.as_str(), "  (cycle)", &labels, &children, &mut seen, &mut lines);
    }

    if !graph.see_also_edges.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        let peers = graph
            .see_also_edges
            .iter()
            .map(|(a, b)| format!("{} <-> {}", labels[a.as_str()], labels[b.as_str()]))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("peers: {peers}"));
    }

    if lines.is_empty() {
        lines.push("no topics".to_string());
    }
    let mut out = vec![header, String::new()];
    out.extend(lines);
    out.join("\n")
}
