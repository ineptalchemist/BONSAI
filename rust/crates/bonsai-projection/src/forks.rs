//! Forks as a derived view over the topic DAG (D89). A fork is an open design
//! question: the direct subtopics of the topic whose display name is ``forks``.
//! A decision closes a fork by being filed under its topic (D63 lineage rule).

use bonsai_substrate::events::ArtifactKind;

use crate::fold::{artifact_heads, Fold};

/// The name convention for the fork root topic.
pub const FORK_ROOT_NAME: &str = "forks";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkDecision {
    pub digest: String,
    pub author: String,
    pub filed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fork {
    pub topic_id: String,
    pub name: Option<String>,
    pub decisions: Vec<ForkDecision>,
}

impl Fork {
    pub fn closed(&self) -> bool {
        !self.decisions.is_empty()
    }
}

/// Every topic id whose display name is ``forks``, sorted.
pub fn fork_roots(folded: &Fold) -> Vec<String> {
    let mut roots: Vec<String> = folded
        .topics
        .iter()
        .filter(|(_, t)| t.name.as_deref() == Some(FORK_ROOT_NAME))
        .map(|(id, _)| id.clone())
        .collect();
    roots.sort();
    roots
}

/// The unique topic named ``forks``; None when there is none or several.
pub fn fork_root(folded: &Fold) -> Option<String> {
    let roots = fork_roots(folded);
    if roots.len() == 1 {
        Some(roots[0].clone())
    } else {
        None
    }
}

fn filed_heads(folded: &Fold, topic_id: &str) -> Vec<(String, Vec<String>)> {
    let mut resolved: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for item in folded.membership.get(topic_id).cloned().unwrap_or_default() {
        for head in artifact_heads(folded, &item) {
            resolved.entry(head).or_default().push(item.clone());
        }
    }
    let mut out: Vec<(String, Vec<String>)> = resolved.into_iter().collect();
    for (_, filed) in out.iter_mut() {
        filed.sort();
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Every fork as ``(topic, name, closing decisions)``, ordered by name then id.
pub fn forks(folded: &Fold) -> Vec<Fork> {
    let Some(root) = fork_root(folded) else {
        return Vec::new();
    };
    let mut out: Vec<Fork> = Vec::new();
    for topic_id in folded.topics.get(&root).map(|t| &t.subtopics).cloned().unwrap_or_default() {
        let Some(topic) = folded.topics.get(&topic_id) else {
            continue;
        };
        let decisions: Vec<ForkDecision> = filed_heads(folded, &topic_id)
            .into_iter()
            .filter_map(|(head, filed)| {
                let artifact = folded.artifacts.get(&head)?;
                if artifact.kind == Some(ArtifactKind::Decision) {
                    Some(ForkDecision {
                        digest: head,
                        author: artifact.author.clone(),
                        filed,
                    })
                } else {
                    None
                }
            })
            .collect();
        out.push(Fork {
            topic_id,
            name: topic.name.clone(),
            decisions,
        });
    }
    out.sort_by(|a, b| {
        let an = a.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| a.topic_id.clone());
        let bn = b.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| b.topic_id.clone());
        an.cmp(&bn).then_with(|| a.topic_id.cmp(&b.topic_id))
    });
    out
}
