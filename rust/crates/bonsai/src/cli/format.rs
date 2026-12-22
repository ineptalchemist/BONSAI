//! Text and JSON renderers for CLI records (presentation only, never mutates).

use bonsai_projection::fold::{
    artifact_provenance_key, belief_provenance_key, event_provenance, fact_provenance_key,
    parse_membership_key, resolved_items, Fold, Link, Provenance, Scar,
};
use bonsai_projection::schema::schema_filings;
use bonsai_substrate::events::{EventType, FactKind, LinkRelation};
use bonsai_substrate::identity::{claim_id, py_repr_str, py_repr_value, Span};
use bonsai_substrate::log::Log;
use serde_json::{json, Value};

use crate::cross::{CrossResolver, CrossStatus, ResolveContext};
use crate::pyjson::dumps_compact_utf8;
use crate::Contract;

use super::common::short;

pub fn excerpt(contract: &Contract, digest: &str) -> String {
    match contract.resolve(digest) {
        Some(bytes) => {
            let text: String = String::from_utf8_lossy(&bytes)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if text.chars().count() > 64 {
                format!("{}...", text.chars().take(64).collect::<String>())
            } else {
                text
            }
        }
        None => "(prose missing from the CAS)".to_string(),
    }
}

fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() > limit {
        format!("{}...", text.chars().take(limit).collect::<String>())
    } else {
        text.to_string()
    }
}

pub fn span_text(
    contract: &Contract,
    resolver: &CrossResolver,
    span: &Span,
    context: ResolveContext,
    limit: usize,
) -> String {
    if !span.is_local() {
        let res = resolver.resolve(span, context);
        return match res.excerpt {
            Some(text) => clip(&text, limit),
            None => res.placeholder(),
        };
    }
    match contract.read_span(&span.hash, span.offset, span.length) {
        Some(data) => clip(
            &String::from_utf8_lossy(&data)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            limit,
        ),
        None => "(blob missing from the CAS)".to_string(),
    }
}

pub fn sensitivity_label(folded: &Fold, digest: &str) -> Option<String> {
    match folded.sensitivity.get(digest) {
        None => None,
        Some(Some(level)) => Some(format!("marked ({level})")),
        Some(None) => Some("marked".to_string()),
    }
}

fn sensitivity_suffix(sensitivity: Option<&str>) -> String {
    match sensitivity {
        None => String::new(),
        Some("") => "  (marked)".to_string(),
        Some(level) => format!("  (marked ({level}))"),
    }
}

fn link_context(log: &Log, link: &Link) -> ResolveContext {
    let historical = log
        .event_at(link.seq)
        .map(|e| {
            e.payload
                .get("historical")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .unwrap_or(false);
    ResolveContext::Link {
        relation: link.relation,
        historical,
    }
}

pub fn link_target_label(folded: &Fold, link: &Link) -> &'static str {
    if !link.target.is_local() {
        return "external";
    }
    if let Some(kind) = link.target_kind {
        return kind.as_str();
    }
    if folded.beliefs.contains_key(&link.target.hash) {
        "belief"
    } else if folded.artifacts.contains_key(&link.target.hash) {
        "artifact"
    } else {
        "unresolved"
    }
}

/// Display form of a link/cite target: `trunk:short(hash)` for a foreign
/// pointer, plain `short(hash)` for a local one (byte-identical to the old
/// local output).
fn short_target(span: &Span, full: bool) -> String {
    if !span.is_local() {
        format!(
            "{}:{}",
            span.trunk.as_deref().unwrap_or(""),
            short(&span.hash, full)
        )
    } else {
        short(&span.hash, full)
    }
}

pub fn provenance_label(folded: &Fold, prov: Option<&Provenance>) -> String {
    let Some(prov) = prov else {
        return "unknown provenance".to_string();
    };
    let label = if prov.authority == "none" || prov.origin == "system" {
        "mirror (no authority)".to_string()
    } else if prov.origin == "co-authored" {
        format!("co-authored, {}-approved", prov.authority)
    } else if prov.origin == "agent" {
        if prov.approved_by.is_some() {
            format!("agent-authored, {}-approved", prov.authority)
        } else {
            "agent-authored (direct)".to_string()
        }
    } else if prov.approved_by.is_some() {
        format!("human-authored, {}-approved", prov.authority)
    } else if prov.authority == "root" {
        "human-authored (root)".to_string()
    } else {
        "human-authored".to_string()
    };
    if let Some(batch) = &prov.batch {
        let landed = folded.batch_counts.get(batch).copied().unwrap_or(0);
        let planned = prov.batch_size.unwrap_or(landed as i64) as u64;
        format!("{label} (batch {landed} of {planned})")
    } else {
        label
    }
}

pub fn provenance_fields(prov: Option<&Provenance>) -> Value {
    match prov {
        Some(p) => json!({
            "origin": p.origin,
            "authority": p.authority,
            "approved_by": p.approved_by,
            "proposal": p.proposal,
            "batch": p.batch,
            "batch_size": p.batch_size,
            "role": p.role,
            "note": p.note,
        }),
        None => json!({
            "origin": null, "authority": null, "approved_by": null, "proposal": null,
            "batch": null, "batch_size": null, "role": null, "note": null,
        }),
    }
}

#[allow(unused_assignments)]
pub fn summarize_event(type_: EventType, payload: &Value, full: bool) -> String {
    // The initial json.dumps fallback is unreachable for the 12 known types but
    // mirrors the reference's defensive default.
    let mut summary = dumps_compact_utf8(payload);
    match type_ {
        EventType::RejectedClaim => {
            let embedded = payload
                .get("event")
                .cloned()
                .unwrap_or(Value::Object(Default::default()));
            let refused = embedded.get("type").and_then(Value::as_str);
            summary = format!(
                "{}  (refused {})",
                payload.get("reason").and_then(Value::as_str).unwrap_or("?"),
                refused.unwrap_or("None")
            );
            if refused == Some(EventType::Approval.as_str()) {
                let proposal = embedded
                    .get("payload")
                    .and_then(|p| p.get("proposal"))
                    .and_then(Value::as_str);
                if let Some(p) = proposal {
                    summary.push_str(&format!("  proposal {}", short(p, full)));
                }
            }
        }
        EventType::Approval => {
            let proposal = payload
                .get("proposal")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let event = payload.get("event").and_then(Value::as_str).unwrap_or("?");
            summary = format!(
                "approves {} -> {}",
                short(proposal, full),
                short(event, full)
            );
            if payload.get("role").and_then(Value::as_str) == Some("coauthor") {
                summary.push_str("  [coauthor]");
            }
            if let Some(batch) = payload.get("batch").and_then(Value::as_str) {
                summary.push_str(&format!("  [batch {}]", short(batch, full)));
            }
            if let Some(note) = payload.get("note").and_then(Value::as_str) {
                summary.push_str(&format!("  \"{note}\""));
            }
        }
        EventType::ProposalDeclined => {
            let proposal = payload
                .get("proposal")
                .and_then(Value::as_str)
                .unwrap_or("?");
            summary = format!("declines {}", short(proposal, full));
            if let Some(t) = payload.get("reasonText").and_then(Value::as_str) {
                summary.push_str(&format!("  \"{t}\""));
            }
        }
        EventType::PolicySet => {
            summary = format!(
                "agent -> {}",
                payload.get("agent").and_then(Value::as_str).unwrap_or("?")
            );
        }
        EventType::FactAdded | EventType::FactReplaced => {
            let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("?");
            let claim = payload.get("claim").and_then(Value::as_str).unwrap_or("?");
            let value = payload.get("value").unwrap_or(&Value::Null);
            summary = format!("{kind}  {claim} = {}", py_repr(value));
            if let Some(reason) = payload.get("reasonText").and_then(Value::as_str) {
                summary.push_str(&format!(
                    "  -- {}",
                    py_repr(&Value::String(reason.to_string()))
                ));
            }
            if kind == "membership" {
                if let Some(pair) = parse_membership_key(claim) {
                    summary = format!("membership  {} <- {}", pair.0, short(&pair.1, full));
                }
            }
        }
        EventType::ArtifactArrived => {
            let uri = payload
                .get("source_uri")
                .and_then(Value::as_str)
                .unwrap_or("");
            let suffix = if uri.is_empty() {
                String::new()
            } else {
                format!("  {uri}")
            };
            summary = format!(
                "{}{suffix}",
                short(
                    payload.get("sha256").and_then(Value::as_str).unwrap_or("?"),
                    full
                )
            );
        }
        EventType::BeliefAdded => {
            summary = short(
                payload.get("sha256").and_then(Value::as_str).unwrap_or("?"),
                full,
            );
        }
        EventType::Withdraw => {
            summary = format!(
                "{}  ({})",
                short(
                    payload.get("target").and_then(Value::as_str).unwrap_or("?"),
                    full
                ),
                payload.get("reason").and_then(Value::as_str).unwrap_or("?")
            );
        }
        EventType::Edge => {
            summary = format!(
                "{} -> {}  ({})",
                payload.get("from").and_then(Value::as_str).unwrap_or("?"),
                payload.get("to").and_then(Value::as_str).unwrap_or("?"),
                payload
                    .get("relation")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            );
        }
        EventType::Link => {
            let target = payload
                .get("target")
                .and_then(|t| t.get("hash"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            summary = format!(
                "{} -> {}  ({})",
                short(
                    payload.get("claim").and_then(Value::as_str).unwrap_or("?"),
                    full
                ),
                short(target, full),
                payload
                    .get("relation")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            );
        }
        EventType::TopicCreate => {
            let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
            summary = payload
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            if !name.is_empty() {
                summary.push_str(&format!("  \"{name}\""));
            }
        }
        EventType::SensitivityMark => {
            let level = payload.get("level").and_then(Value::as_str).unwrap_or("");
            let suffix = if level.is_empty() {
                String::new()
            } else {
                format!("  ({level})")
            };
            summary = format!(
                "{}{suffix}",
                short(
                    payload.get("target").and_then(Value::as_str).unwrap_or("?"),
                    full
                )
            );
        }
    }
    if full {
        summary
    } else {
        summary.chars().take(80).collect()
    }
}

fn py_repr(v: &Value) -> String {
    py_repr_value(v)
}

pub fn format_fold(folded: &Fold, contract: &Contract, full: bool) -> String {
    let mut lines: Vec<String> = vec![format!("fold at seq {}", folded.seq)];

    if !folded.topics.is_empty() {
        lines.push(format!("\ntopics ({})", folded.topics.len()));
        let mut topic_ids: Vec<&String> = folded.topics.keys().collect();
        topic_ids.sort();
        for topic_id in topic_ids {
            let topic = &folded.topics[topic_id];
            let label = topic
                .name
                .as_deref()
                .map(|n| format!(" \"{n}\""))
                .unwrap_or_default();
            let mut bits: Vec<String> = Vec::new();
            if !topic.subtopics.is_empty() {
                let mut st: Vec<&String> = topic.subtopics.iter().collect();
                st.sort();
                bits.push(format!(
                    "subtopics: {}",
                    st.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                ));
            }
            if !topic.see_also.is_empty() {
                let mut sa: Vec<&String> = topic.see_also.iter().collect();
                sa.sort();
                bits.push(format!(
                    "see-also: {}",
                    sa.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                ));
            }
            let extra = if bits.is_empty() {
                String::new()
            } else {
                format!("  ({})", bits.join("; "))
            };
            lines.push(format!("  {topic_id}{label}{extra}"));
        }
    }

    if !folded.beliefs.is_empty() {
        lines.push(format!("\nbeliefs ({})", folded.beliefs.len()));
        let mut superseded_by: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for (digest, belief) in &folded.beliefs {
            if let Some(sup) = &belief.supersedes {
                superseded_by.insert(sup.clone(), digest.clone());
            }
        }
        let mut digests: Vec<&String> = folded.beliefs.keys().collect();
        digests.sort_by_key(|d| folded.beliefs[*d].seq);
        for digest in digests {
            let belief = &folded.beliefs[digest];
            let mut mark = if belief.current {
                "[current]".to_string()
            } else {
                format!(
                    "[superseded by {}]",
                    short(
                        superseded_by.get(digest).map(|s| s.as_str()).unwrap_or(""),
                        full
                    )
                )
            };
            if belief.scarred_by.is_some() {
                mark = format!("[scar] {mark}");
            }
            lines.push(format!(
                "  {:<15} {}  {}  \"{}\"",
                belief.standing,
                short(digest, full),
                mark,
                excerpt(contract, digest)
            ));
        }
    }

    if !folded.scars.is_empty() {
        lines.push(format!("\nscars ({})", folded.scars.len()));
        for scar in &folded.scars {
            lines.push(scar_line(scar, full));
        }
    }

    if !folded.links.is_empty() {
        lines.push(format!("\nlinks ({})", folded.links.len()));
        for link in &folded.links {
            lines.push(format!(
                "  {:<12} {} -> {}  [{}]",
                link.relation.as_str(),
                short(&link.claim, full),
                short_target(&link.target, full),
                link_target_label(folded, link)
            ));
        }
    }

    if !folded.artifacts.is_empty() {
        lines.push(format!("\nartifacts ({})", folded.artifacts.len()));
        let mut digests: Vec<&String> = folded.artifacts.keys().collect();
        digests.sort();
        for digest in digests {
            let artifact = &folded.artifacts[digest];
            let mut parts: Vec<String> = Vec::new();
            if let Some(kind) = artifact.kind {
                parts.push(format!("[{kind}]"));
            }
            if let Some(mime) = &artifact.mime {
                parts.push(mime.clone());
            }
            if let Some(size) = &artifact.size {
                parts.push(format!("{size} B"));
            }
            if let Some(uri) = &artifact.source_uri {
                parts.push(uri.clone());
            }
            lines.push(
                format!("  {}  {}", short(digest, full), parts.join("  "))
                    .trim_end()
                    .to_string(),
            );
        }
    }

    if !folded.facts.is_empty() {
        lines.push(format!("\nregistry ({})", folded.facts.len()));
        let mut keys: Vec<(&FactKind, &String)> =
            folded.facts.keys().map(|(k, c)| (k, c)).collect();
        keys.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()).then(a.1.cmp(b.1)));
        for (kind, fact_id) in keys {
            let fact = &folded.facts[&(*kind, fact_id.clone())];
            let label = &fact.claim;
            if *kind == FactKind::Membership {
                if let Some(pair) = parse_membership_key(label) {
                    lines.push(format!(
                        "  membership {} <- {}",
                        pair.0,
                        short(&pair.1, full)
                    ));
                    continue;
                }
            }
            let mut line = format!("  {:<10} {label} = {}", kind.as_str(), py_repr(&fact.value));
            if let Some(reason) = &fact.reason_text {
                let r = if reason.chars().count() > 100 {
                    format!("{}...", reason.chars().take(97).collect::<String>())
                } else {
                    reason.clone()
                };
                line.push_str(&format!("  -- {r}"));
            }
            lines.push(line);
        }
    }

    if !folded.membership.is_empty() {
        lines.push("\nmembership".to_string());
        let mut topic_ids: Vec<&String> = folded.membership.keys().collect();
        topic_ids.sort();
        for topic_id in topic_ids {
            let mut items: Vec<&String> = folded.membership[topic_id].iter().collect();
            items.sort();
            let joined = items
                .iter()
                .map(|i| short(i, full))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("  {topic_id}: {joined}"));
        }
    }

    if !folded.names.is_empty() {
        lines.push("\nnames".to_string());
        let mut names: Vec<&String> = folded.names.keys().collect();
        names.sort();
        for name in names {
            lines.push(format!("  {} -> {}", py_repr_str(name), folded.names[name]));
        }
    }

    if !folded.sensitivity.is_empty() {
        lines.push("\nsensitivity".to_string());
        let mut digests: Vec<&String> = folded.sensitivity.keys().collect();
        digests.sort();
        for digest in digests {
            let level = &folded.sensitivity[digest];
            let suffix = level
                .as_ref()
                .map(|l| format!("  ({l})"))
                .unwrap_or_default();
            lines.push(format!("  {}{suffix}", short(digest, full)));
        }
    }

    if !folded.misc.is_empty() {
        let count = folded.misc.len();
        let shown = folded
            .misc
            .iter()
            .take(10)
            .map(|i| short(i, full))
            .collect::<Vec<_>>()
            .join(", ");
        let more = if count > 10 {
            format!(" (+{} more)", count - 10)
        } else {
            String::new()
        };
        lines.push(format!("\nmisc ({count}): {shown}{more}"));
    }

    lines.join("\n")
}

pub fn scar_line(scar: &Scar, full: bool) -> String {
    let reason = scar
        .reason_text
        .as_deref()
        .map(|r| format!("  \"{r}\""))
        .unwrap_or_default();
    let reversals = if scar.reversals.is_empty() {
        String::new()
    } else {
        format!(
            "  reversed by {}",
            scar.reversals
                .iter()
                .map(|r| short(r, full))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "  seq {:<5} {:<12} -> {:<12} {:<6}{reason}{reversals}",
        scar.seq,
        short(&scar.event, full),
        short(&scar.target, full),
        scar.author
    )
}

pub fn search_line(hit: &crate::SearchHit, full: bool) -> String {
    match hit.r#type {
        "belief" => format!(
            "belief    {:<12} {:<15} \"{}\"{}",
            short(hit.digest.as_deref().unwrap_or(""), full),
            hit.standing.as_deref().unwrap_or(""),
            hit.snippet,
            sensitivity_suffix(hit.sensitivity.as_deref())
        ),
        "artifact" => {
            let kind = hit
                .kind
                .as_deref()
                .map(|k| format!("[{k}]"))
                .unwrap_or_else(|| "[artifact]".to_string());
            let uri = hit.source_uri.as_deref().unwrap_or("");
            format!(
                "artifact  {:<12} {kind:<12} {uri}  \"{}\"{}",
                short(hit.digest.as_deref().unwrap_or(""), full),
                hit.snippet,
                sensitivity_suffix(hit.sensitivity.as_deref())
            )
        }
        "fact" => {
            let detail = if hit.matched_field == "reasonText" {
                format!("  \"{}\"", hit.snippet)
            } else {
                String::new()
            };
            format!(
                "fact      {} = {}{detail}{}",
                hit.claim.as_deref().unwrap_or(""),
                py_repr(hit.value.as_ref().unwrap_or(&Value::Null)),
                sensitivity_suffix(hit.sensitivity.as_deref())
            )
        }
        _ => {
            let name = hit
                .name
                .as_deref()
                .map(|n| format!("\"{n}\""))
                .unwrap_or_default();
            format!(
                "topic     {:<12} {name}",
                short(hit.topic_id.as_deref().unwrap_or(""), full)
            )
            .trim_end()
            .to_string()
        }
    }
}

pub fn search_hit_json(hit: &crate::SearchHit) -> Value {
    json!({
        "type": hit.r#type, "seq": hit.seq, "matched_field": hit.matched_field, "snippet": hit.snippet,
        "digest": hit.digest, "claim": hit.claim, "claim_id": hit.claim_id, "topic_id": hit.topic_id,
        "standing": hit.standing, "value": hit.value, "name": hit.name, "source_uri": hit.source_uri,
        "kind": hit.kind, "sensitivity": hit.sensitivity, "origin": hit.origin, "authority": hit.authority,
        "approved_by": hit.approved_by,
    })
}

pub fn recall_hit_json(rated: &crate::RecallRated) -> Value {
    let mut payload = search_hit_json(&rated.hit);
    if let Value::Object(map) = &mut payload {
        map.insert("score".to_string(), json!(rated.score));
        map.insert(
            "matched_terms".to_string(),
            Value::Array(
                rated
                    .matched_terms
                    .iter()
                    .map(|t| Value::String(t.clone()))
                    .collect(),
            ),
        );
    }
    payload
}

pub fn recall_line(rated: &crate::RecallRated, full: bool) -> String {
    format!("{:>8.3}  {}", rated.score, search_line(&rated.hit, full))
}

pub fn topic_parents(folded: &Fold, topic_id: &str) -> Vec<String> {
    let mut parents: Vec<String> = folded
        .topics
        .iter()
        .filter(|(_, t)| t.subtopics.contains(topic_id))
        .map(|(id, _)| id.clone())
        .collect();
    parents.sort();
    parents
}

pub fn linked_in(folded: &Fold, item_id: &str) -> Vec<String> {
    let mut topics: Vec<String> = folded
        .membership
        .iter()
        .filter(|(_, items)| items.contains(item_id))
        .map(|(t, _)| t.clone())
        .collect();
    topics.sort();
    topics
}

fn sensitivity_json(folded: &Fold, digest: &str) -> Value {
    match folded.sensitivity.get(digest) {
        None => Value::Null,
        Some(level) => json!({"level": level}),
    }
}

pub fn link_json(
    link: &Link,
    folded: &Fold,
    contract: &Contract,
    resolver: &CrossResolver,
) -> Value {
    let historical = contract
        .log()
        .event_at(link.seq)
        .map(|e| {
            e.payload
                .get("historical")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if !link.target.is_local() {
        let res = resolver.resolve(
            &link.target,
            ResolveContext::Link {
                relation: link.relation,
                historical,
            },
        );
        let mut value = json!({
            "claim": link.claim,
            "relation": link.relation.as_str(),
            "target": link.target.to_pointer(),
            "target_kind": link.target_kind.map(|k| k.as_str()),
            "target_type": Value::Null,
            "stale": res.status == CrossStatus::DriftedStale,
            "historical": historical,
            "current_heads": res.current_heads,
            "author": link.author,
            "event_seq": link.seq,
            "trunk": res.trunk,
            "status": res.status.as_str(),
        });
        if res.status == CrossStatus::Dangling {
            value["dangling"] = Value::String(
                res.dangling
                    .map(|r| r.as_str())
                    .unwrap_or("access-denied")
                    .to_string(),
            );
        }
        if let Some(uri) = &res.target_uri {
            value["target_uri"] = Value::String(uri.clone());
        }
        if let Some(excerpt) = &res.excerpt {
            value["excerpt"] = Value::String(excerpt.clone());
        }
        if let Some(level) = &res.sensitivity {
            value["target_sensitivity"] = json!({ "level": level });
        }
        return value;
    }
    let target_type = if folded.artifacts.contains_key(&link.target.hash) {
        "artifact"
    } else if folded.beliefs.contains_key(&link.target.hash) {
        "belief"
    } else {
        ""
    };
    let (stale, current_heads) = bonsai_projection::stale::link_staleness(folded, link);
    json!({
        "claim": link.claim,
        "relation": link.relation.as_str(),
        "target": link.target.to_pointer(),
        "target_kind": link.target_kind.map(|k| k.as_str()),
        "target_type": if target_type.is_empty() { Value::Null } else { Value::String(target_type.to_string()) },
        "stale": stale,
        "historical": historical,
        "current_heads": current_heads,
        "excerpt": span_text(contract, resolver, &link.target, ResolveContext::Link { relation: link.relation, historical }, 120),
        "author": link.author,
        "event_seq": link.seq,
    })
}

fn belief_links<'a>(folded: &'a Fold, digest: &str) -> Vec<&'a Link> {
    folded.links.iter().filter(|l| l.claim == digest).collect()
}

fn superseding(folded: &Fold, digest: &str) -> Vec<String> {
    let mut out: Vec<String> = folded
        .beliefs
        .values()
        .filter(|b| b.supersedes.as_deref() == Some(digest))
        .map(|b| b.digest.clone())
        .collect();
    out.sort();
    out
}

fn belief_prose(contract: &Contract, digest: &str) -> String {
    contract
        .resolve(digest)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_else(|| "(prose missing from the CAS)".to_string())
}

fn stale_supports<'a>(folded: &'a Fold, claim: &str) -> Vec<&'a Link> {
    folded
        .links
        .iter()
        .filter(|l| {
            l.claim == claim
                && l.relation == LinkRelation::Supports
                && l.target.is_local()
                && folded.artifacts.contains_key(&l.target.hash)
                && !folded.artifacts[&l.target.hash].current
        })
        .collect()
}

fn topic_ref(folded: &Fold, topic_id: &str) -> String {
    if folded.topics.contains_key(topic_id) {
        topic_id.to_string()
    } else {
        format!("{topic_id} (orphaned)")
    }
}

fn artifact_versions(log: &Log, folded: &Fold, uri: &str) -> Vec<Value> {
    let mut versions: Vec<Value> = log
        .events()
        .iter()
        .filter(|e| {
            e.event_type == EventType::ArtifactArrived
                && e.payload.get("source_uri").and_then(Value::as_str) == Some(uri)
        })
        .map(|e| {
            let digest = e.payload["sha256"].as_str().unwrap_or("").to_string();
            json!({
                "seq": e.seq,
                "digest": digest,
                "size": e.payload.get("size").cloned().unwrap_or(Value::Null),
                "created_at": e.created_at,
                "live": folded.artifacts.contains_key(&digest),
            })
        })
        .collect();
    versions.sort_by(|a, b| b["seq"].as_u64().cmp(&a["seq"].as_u64()));
    versions
}

fn provenance_lines(
    folded: &Fold,
    prov: Option<&Provenance>,
    log: &Log,
    full: bool,
) -> Vec<String> {
    let mut lines = vec![format!("  provenance: {}", provenance_label(folded, prov))];
    if let Some(prov) = prov {
        if let Some(proposal_hash) = &prov.proposal {
            let seq_text = log
                .get_by_hash(proposal_hash)
                .map(|p| format!(" (seq {})", p.seq))
                .unwrap_or_default();
            lines.push(format!(
                "  proposal: {}{seq_text}",
                short(proposal_hash, full)
            ));
        }
        if prov.role.as_deref() == Some("coauthor") {
            lines.push("  co-authorship: the accepted content differs from the draft".to_string());
        }
        if let Some(note) = &prov.note {
            lines.push(format!("  note: \"{note}\""));
        }
    }
    lines
}

type TopicItems = (
    Vec<(Value, Vec<String>)>,
    Vec<String>,
    Vec<String>,
    Vec<String>,
);

fn topic_items(folded: &Fold, topic_id: &str) -> TopicItems {
    let resolved = resolved_items(folded, topic_id);
    let mut items: Vec<(&String, &std::collections::HashSet<String>)> = resolved.iter().collect();
    items.sort_by(|a, b| a.0.cmp(b.0));
    let mut artifacts = Vec::new();
    let mut beliefs = Vec::new();
    let mut facts = Vec::new();
    let mut unresolved = Vec::new();
    for (item, filed) in items {
        if let Some(artifact) = folded.artifacts.get(item) {
            let mut filed_sorted: Vec<String> = filed.iter().cloned().collect();
            filed_sorted.sort();
            artifacts.push((
                json!({
                    "digest": artifact.digest, "kind": artifact.kind.map(|k| k.as_str()),
                    "mime": artifact.mime, "size": artifact.size, "source_uri": artifact.source_uri,
                }),
                filed_sorted,
            ));
        } else if folded.beliefs.contains_key(item) {
            beliefs.push(item.clone());
        } else {
            let matched: Vec<&String> = folded
                .facts
                .values()
                .filter(|f| &f.claim_id == item)
                .map(|f| &f.claim_id)
                .collect();
            if matched.is_empty() {
                unresolved.push(item.clone());
            } else {
                facts.extend(matched.into_iter().cloned());
            }
        }
    }
    (artifacts, beliefs, facts, unresolved)
}

pub fn topic_json(
    topic: &bonsai_projection::fold::Topic,
    folded: &Fold,
    contract: &Contract,
) -> Value {
    let (artifacts_raw, beliefs_raw, facts_raw, unresolved) = topic_items(folded, &topic.id);
    let mut subtopics: Vec<&String> = topic.subtopics.iter().collect();
    subtopics.sort();
    let mut see_also: Vec<&String> = topic.see_also.iter().collect();
    see_also.sort();
    let mut orphans: Vec<String> = topic
        .subtopics
        .union(&topic.see_also)
        .filter(|id| !folded.topics.contains_key(*id))
        .cloned()
        .collect();
    orphans.sort();
    let mut ancestors: Vec<String> = topic.ancestors(&folded.topics).into_iter().collect();
    ancestors.sort();
    let schemas: Vec<String> = schema_filings(folded)
        .get(&topic.id)
        .map(|f| f.iter().map(|x| x.head.clone()).collect())
        .unwrap_or_default();

    let artifacts: Vec<Value> = artifacts_raw
        .iter()
        .map(|(a, filed)| {
            let mut v = a.clone();
            if let Value::Object(map) = &mut v {
                map.insert(
                    "filed_as".to_string(),
                    Value::Array(filed.iter().cloned().map(Value::String).collect()),
                );
            }
            v
        })
        .collect();
    let beliefs: Vec<Value> = beliefs_raw
        .iter()
        .map(|digest| {
            let b = &folded.beliefs[digest];
            json!({"digest": digest, "standing": b.standing, "current": b.current, "excerpt": excerpt(contract, digest)})
        })
        .collect();
    let facts: Vec<Value> = facts_raw
        .iter()
        .filter_map(|claim_id| {
            folded.facts.values().find(|f| &f.claim_id == claim_id).map(|f| {
                json!({"claim_id": f.claim_id, "claim": f.claim, "kind": f.kind.as_str(), "value": f.value})
            })
        })
        .collect();

    json!({
        "seq": folded.seq,
        "type": "topic",
        "id": topic.id,
        "name": topic.name,
        "parents": topic_parents(folded, &topic.id),
        "ancestors": ancestors,
        "subtopics": subtopics,
        "see_also": see_also,
        "orphaned": orphans,
        "schemas": schemas,
        "artifacts": artifacts,
        "beliefs": beliefs,
        "facts": facts,
        "unresolved": unresolved,
    })
}

fn scar_for<'a>(folded: &'a Fold, target: &str) -> Option<&'a Scar> {
    folded.scars.iter().find(|s| s.target == target)
}

pub fn scar_json(scar: &Scar) -> Value {
    json!({
        "event": scar.event,
        "target": scar.target,
        "author": scar.author,
        "event_seq": scar.seq,
        "reason_text": scar.reason_text,
        "claim_key": scar.claim_key.clone().unwrap_or_default(),
        "reversals": scar.reversals,
    })
}

pub fn belief_json(
    belief: &bonsai_projection::fold::Belief,
    folded: &Fold,
    contract: &Contract,
    resolver: &CrossResolver,
) -> Value {
    let prov = folded
        .provenance
        .get(&belief_provenance_key(&belief.digest));
    let stale: Vec<Value> = stale_supports(folded, &belief.digest)
        .iter()
        .map(|l| {
            json!({
                "target": l.target.hash,
                "superseded_by": folded.superseded_by.get(&l.target.hash).cloned().unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "seq": folded.seq, "type": "belief", "digest": belief.digest,
        "author": belief.author, "event_seq": belief.seq,
        "standing": belief.standing, "current": belief.current,
        "supersedes": belief.supersedes, "scarred_by": belief.scarred_by,
        "superseded_by": superseding(folded, &belief.digest),
        "stale_supports": stale,
        "sensitivity": sensitivity_json(folded, &belief.digest),
        "prose": belief_prose(contract, &belief.digest),
        "linked_in": linked_in(folded, &belief.digest),
        "links": belief_links(folded, &belief.digest).iter().map(|l| link_json(l, folded, contract, resolver)).collect::<Vec<_>>(),
        "links_in": folded.links.iter().filter(|l| l.target.is_local() && l.target.hash == belief.digest).map(|l| link_json(l, folded, contract, resolver)).collect::<Vec<_>>(),
    }).pipe_provenance(prov)
}

pub fn artifact_json(
    artifact: &bonsai_projection::fold::Artifact,
    folded: &Fold,
    log: &Log,
    contract: &Contract,
    resolver: &CrossResolver,
) -> Value {
    let prov = folded
        .provenance
        .get(&artifact_provenance_key(&artifact.digest));
    let incoming: Vec<&Link> = folded
        .links
        .iter()
        .filter(|l| l.target.is_local() && l.target.hash == artifact.digest)
        .collect();
    json!({
        "seq": folded.seq, "type": "artifact", "digest": artifact.digest,
        "author": artifact.author, "event_seq": artifact.seq,
        "kind": artifact.kind.map(|k| k.as_str()), "mime": artifact.mime, "size": artifact.size,
        "source_uri": artifact.source_uri, "supersedes": artifact.supersedes, "current": artifact.current,
        "superseded_by": folded.superseded_by.get(&artifact.digest).cloned().unwrap_or_default(),
        "sensitivity": sensitivity_json(folded, &artifact.digest),
        "linked_in": linked_in(folded, &artifact.digest),
        "links_in": incoming.iter().map(|l| link_json(l, folded, contract, resolver)).collect::<Vec<_>>(),
        "versions": artifact.source_uri.as_deref().map(|uri| artifact_versions(log, folded, uri)).unwrap_or_default(),
    }).pipe_provenance(prov)
}

/// Every add/replace event behind one fact (the fold keeps only the latest).
fn fact_history(folded: &Fold, log: &Log, fact: &bonsai_projection::fold::Fact) -> Vec<Value> {
    let withdrawn = log.withdrawn();
    let mut history = Vec::new();
    for event in log.events() {
        if !matches!(
            event.event_type,
            EventType::FactAdded | EventType::FactReplaced
        ) {
            continue;
        }
        let payload = &event.payload;
        if FactKind::from_str(payload.get("kind").and_then(Value::as_str).unwrap_or(""))
            != Some(fact.kind)
        {
            continue;
        }
        if claim_id(payload.get("claim").and_then(Value::as_str).unwrap_or("")) != fact.claim_id {
            continue;
        }
        let (prov_label, prov_fields) = if matches!(
            fact.kind,
            FactKind::Value | FactKind::Choice | FactKind::Decision
        ) {
            let prov = event_provenance(log, &event);
            (
                provenance_label(folded, Some(&prov)),
                provenance_fields(Some(&prov)),
            )
        } else {
            (event.author.clone(), provenance_fields(None))
        };
        let mut row = serde_json::json!({
            "seq": event.seq,
            "type": event.event_type.as_str(),
            "value": payload.get("value").cloned().unwrap_or(Value::Null),
            "reasonText": payload.get("reasonText").cloned().unwrap_or(Value::Null),
            "author": event.author,
            "created_at": event.created_at,
            "live": !withdrawn.contains(&event.hash),
            "provenance": prov_label,
        });
        if let Value::Object(map) = &mut row {
            for (k, v) in prov_fields.as_object().unwrap() {
                map.insert(k.clone(), v.clone());
            }
        }
        history.push(row);
    }
    history
}

pub fn fact_json(
    fact: &bonsai_projection::fold::Fact,
    folded: &Fold,
    log: &Log,
    contract: &Contract,
    resolver: &CrossResolver,
) -> Value {
    let pair = if fact.kind == FactKind::Membership {
        parse_membership_key(&fact.claim)
    } else {
        None
    };
    let prov = folded
        .provenance
        .get(&fact_provenance_key(fact.kind, &fact.claim_id));
    let cites: Vec<Value> = fact
        .cites
        .as_ref()
        .map(|c| {
            c.iter()
                .map(|s| {
                    let mut p = s.to_pointer();
                    if s.is_local() {
                        let text = span_text(contract, resolver, s, ResolveContext::FactCite, 120);
                        if let Value::Object(map) = &mut p {
                            map.insert("text".to_string(), Value::String(text));
                        }
                    } else {
                        let res = resolver.resolve(s, ResolveContext::FactCite);
                        let text = res.excerpt.clone().unwrap_or_else(|| res.placeholder());
                        if let Value::Object(map) = &mut p {
                            map.insert("text".to_string(), Value::String(text));
                            map.insert(
                                "status".to_string(),
                                Value::String(res.status.as_str().to_string()),
                            );
                            if res.status == CrossStatus::Dangling {
                                map.insert(
                                    "dangling".to_string(),
                                    Value::String(
                                        res.dangling
                                            .map(|r| r.as_str())
                                            .unwrap_or("access-denied")
                                            .to_string(),
                                    ),
                                );
                            }
                        }
                    }
                    p
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "seq": folded.seq, "type": "fact", "claim_id": fact.claim_id, "claim": fact.claim,
        "kind": fact.kind.as_str(), "value": fact.value, "reasonText": fact.reason_text,
        "membership": pair.map(|(t, i)| json!({"topic": t, "item": i})),
        "author": fact.author, "event_seq": fact.seq,
        "sensitivity": sensitivity_json(folded, &fact.claim_id),
        "linked_in": linked_in(folded, &fact.claim_id),
        "cites": cites,
        "links": folded.links.iter().filter(|l| l.claim == fact.claim_id).map(|l| link_json(l, folded, contract, resolver)).collect::<Vec<_>>(),
        "history": fact_history(folded, log, fact),
    }).pipe_provenance(prov)
}

trait PipeProvenance {
    fn pipe_provenance(self, prov: Option<&Provenance>) -> Value;
}

impl PipeProvenance for Value {
    fn pipe_provenance(mut self, prov: Option<&Provenance>) -> Value {
        if let Value::Object(map) = &mut self {
            for (k, v) in provenance_fields(prov).as_object().unwrap() {
                map.insert(k.clone(), v.clone());
            }
        }
        self
    }
}

pub fn topic_text(
    topic: &bonsai_projection::fold::Topic,
    folded: &Fold,
    contract: &Contract,
    full: bool,
) -> String {
    let mut lines = vec![
        format!("topic {}", topic.id)
            + &topic
                .name
                .as_deref()
                .map(|n| format!("  \"{n}\""))
                .unwrap_or_default(),
    ];
    let parents = topic_parents(folded, &topic.id);
    if !parents.is_empty() {
        lines.push(format!("  parents: {}", parents.join(", ")));
    }
    if !topic.subtopics.is_empty() {
        let mut st: Vec<&String> = topic.subtopics.iter().collect();
        st.sort();
        lines.push(format!(
            "  subtopics: {}",
            st.iter()
                .map(|c| topic_ref(folded, c))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !topic.see_also.is_empty() {
        let mut sa: Vec<&String> = topic.see_also.iter().collect();
        sa.sort();
        lines.push(format!(
            "  see-also: {}",
            sa.iter()
                .map(|p| topic_ref(folded, p))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let schema_heads: Vec<String> = schema_filings(folded)
        .get(&topic.id)
        .map(|f| f.iter().map(|x| x.head.clone()).collect())
        .unwrap_or_default();
    if schema_heads.len() == 1 {
        lines.push(format!("  schema: {}", short(&schema_heads[0], full)));
    } else if !schema_heads.is_empty() {
        lines.push(format!(
            "  schema: ambiguous ({}): {}",
            schema_heads.len(),
            schema_heads
                .iter()
                .map(|h| short(h, full))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let (artifacts, beliefs, facts, unresolved) = topic_items(folded, &topic.id);
    if artifacts.is_empty() && beliefs.is_empty() && facts.is_empty() && unresolved.is_empty() {
        lines.push("  (no linked items)".to_string());
    }
    if !artifacts.is_empty() {
        lines.push(format!("  artifacts ({})", artifacts.len()));
        for (artifact, filed) in &artifacts {
            let kind = artifact["kind"]
                .as_str()
                .map(|k| format!("[{k}]"))
                .unwrap_or_else(|| "[artifact]".to_string());
            let digest = artifact["digest"].as_str().unwrap_or("");
            let mut bits = vec![kind];
            if let Some(size) = artifact["size"]
                .as_u64()
                .or(artifact["size"].as_i64().map(|v| v as u64))
            {
                bits.push(format!("{size} B"));
            }
            if let Some(mime) = artifact["mime"].as_str() {
                bits.push(mime.to_string());
            }
            if let Some(uri) = artifact["source_uri"].as_str() {
                bits.push(uri.to_string());
            }
            let mut line = format!("    {}  {}", short(digest, full), bits.join("  "));
            let filed_other: Vec<&String> = filed.iter().filter(|d| d.as_str() != digest).collect();
            if !filed_other.is_empty() {
                line.push_str(&format!(
                    "  (filed as {})",
                    filed_other
                        .iter()
                        .map(|d| short(d, full))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            lines.push(line);
        }
    }
    if !beliefs.is_empty() {
        lines.push(format!("  beliefs ({})", beliefs.len()));
        for digest in &beliefs {
            let belief = &folded.beliefs[digest];
            let mark = if belief.current {
                "[current]"
            } else {
                "[superseded]"
            };
            lines.push(format!(
                "    {:<15} {}  {mark}  \"{}\"",
                belief.standing,
                short(digest, full),
                excerpt(contract, digest)
            ));
        }
    }
    if !facts.is_empty() {
        lines.push(format!("  facts ({})", facts.len()));
        for claim_id in &facts {
            for fact in folded.facts.values() {
                if &fact.claim_id == claim_id {
                    if fact.kind == FactKind::Membership {
                        if let Some(pair) = parse_membership_key(&fact.claim) {
                            lines.push(format!(
                                "    membership  {} <- {}",
                                pair.0,
                                short(&pair.1, full)
                            ));
                        }
                    } else {
                        lines.push(format!(
                            "    {:<10} {} = {}",
                            fact.kind.as_str(),
                            fact.claim,
                            py_repr(&fact.value)
                        ));
                    }
                }
            }
        }
    }
    if !unresolved.is_empty() {
        lines.push(format!("  unresolved ({})", unresolved.len()));
        for item in &unresolved {
            lines.push(format!("    {}", short(item, full)));
        }
    }
    lines.join("\n")
}

pub fn belief_text(
    belief: &bonsai_projection::fold::Belief,
    folded: &Fold,
    log: &Log,
    contract: &Contract,
    resolver: &CrossResolver,
    full: bool,
) -> String {
    let mut lines = vec![format!(
        "belief {}  (event seq {})",
        short(&belief.digest, full),
        belief.seq
    )];
    let prov = folded
        .provenance
        .get(&belief_provenance_key(&belief.digest));
    lines.extend(provenance_lines(folded, prov, log, full));
    lines.push(format!("  standing: {}", belief.standing));
    if let Some(scarred_by) = &belief.scarred_by {
        let reason = scar_for(folded, scarred_by)
            .and_then(|s| s.reason_text.clone())
            .map(|r| format!(" — \"{r}\""))
            .unwrap_or_default();
        lines.push(format!(
            "  [scar] re-asserts refuted {}{reason}",
            short(scarred_by, full)
        ));
    }
    if belief.current {
        lines.push("  current: yes".to_string());
    } else {
        lines.push(format!(
            "  current: no — superseded by {}",
            superseding(folded, &belief.digest)
                .iter()
                .map(|d| short(d, full))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(sup) = &belief.supersedes {
        lines.push(format!("  supersedes: {}", short(sup, full)));
    }
    let stale = stale_supports(folded, &belief.digest);
    if !stale.is_empty() {
        lines.push(format!(
            "  stale supports: {} (citing superseded artifact versions)",
            stale.len()
        ));
    }
    if let Some(mark) = sensitivity_label(folded, &belief.digest) {
        lines.push(format!("  sensitivity: {mark}"));
    }
    let linked = linked_in(folded, &belief.digest);
    if !linked.is_empty() {
        lines.push(format!("  linked in: {}", linked.join(", ")));
    }
    lines.push("  prose:".to_string());
    for line in belief_prose(contract, &belief.digest).lines() {
        lines.push(format!("    {line}"));
    }
    let links = belief_links(folded, &belief.digest);
    lines.push(format!("  links out ({})", links.len()));
    for link in links {
        let span = format!(
            "[{}..{})",
            link.target.offset,
            link.target.offset + link.target.length
        );
        lines.push(format!(
            "    {:<12} -> {}  [{}]  {span}  \"{}\"",
            link.relation.as_str(),
            short_target(&link.target, full),
            link_target_label(folded, link),
            span_text(
                contract,
                resolver,
                &link.target,
                link_context(log, link),
                120
            )
        ));
    }
    let incoming: Vec<&Link> = folded
        .links
        .iter()
        .filter(|l| l.target.is_local() && l.target.hash == belief.digest)
        .collect();
    lines.push(format!("  links in ({})", incoming.len()));
    for link in incoming {
        let span = format!(
            "[{}..{})",
            link.target.offset,
            link.target.offset + link.target.length
        );
        lines.push(format!(
            "    {:<12} <- {}  {span}  \"{}\"",
            link.relation.as_str(),
            short(&link.claim, full),
            span_text(
                contract,
                resolver,
                &link.target,
                link_context(log, link),
                120
            )
        ));
    }
    lines.join("\n")
}

pub fn artifact_text(
    artifact: &bonsai_projection::fold::Artifact,
    folded: &Fold,
    log: &Log,
    contract: &Contract,
    resolver: &CrossResolver,
    full: bool,
) -> String {
    let mut lines = vec![format!(
        "artifact {}  (event seq {})",
        short(&artifact.digest, full),
        artifact.seq
    )];
    let mut head = Vec::new();
    if let Some(kind) = artifact.kind {
        head.push(format!("kind: {kind}"));
    }
    if let Some(mime) = &artifact.mime {
        head.push(format!("mime: {mime}"));
    }
    if let Some(size) = &artifact.size {
        head.push(format!("size: {size} B"));
    }
    if !head.is_empty() {
        lines.push(format!("  {}", head.join("  ")));
    }
    if let Some(uri) = &artifact.source_uri {
        lines.push(format!("  uri: {uri}"));
    }
    if let Some(sup) = &artifact.supersedes {
        lines.push(format!("  supersedes: {}", short(sup, full)));
    }
    let successors = folded
        .superseded_by
        .get(&artifact.digest)
        .cloned()
        .unwrap_or_default();
    if !successors.is_empty() {
        lines.push(format!(
            "  current: no — superseded by {}",
            successors
                .iter()
                .map(|d| short(d, full))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    } else {
        lines.push("  current: yes".to_string());
    }
    let prov = folded
        .provenance
        .get(&artifact_provenance_key(&artifact.digest));
    lines.extend(provenance_lines(folded, prov, log, full));
    if let Some(mark) = sensitivity_label(folded, &artifact.digest) {
        lines.push(format!("  sensitivity: {mark}"));
    }
    let linked = linked_in(folded, &artifact.digest);
    if !linked.is_empty() {
        lines.push(format!("  linked in: {}", linked.join(", ")));
    }
    let incoming: Vec<&Link> = folded
        .links
        .iter()
        .filter(|l| l.target.is_local() && l.target.hash == artifact.digest)
        .collect();
    lines.push(format!("  links in ({})", incoming.len()));
    for link in incoming {
        let span = format!(
            "[{}..{})",
            link.target.offset,
            link.target.offset + link.target.length
        );
        lines.push(format!(
            "    {:<12} {} -> {span}  \"{}\"",
            link.relation.as_str(),
            short(&link.claim, full),
            span_text(
                contract,
                resolver,
                &link.target,
                link_context(log, link),
                120
            )
        ));
    }
    if let Some(uri) = &artifact.source_uri {
        let versions = artifact_versions(log, folded, uri);
        if versions.len() > 1 {
            lines.push(format!("  versions ({})", versions.len()));
            for row in &versions {
                let size = row["size"]
                    .as_u64()
                    .or(row["size"].as_i64().map(|v| v as u64))
                    .map(|s| format!("{s} B"))
                    .unwrap_or_else(|| "-".to_string());
                let status = if row["live"].as_bool().unwrap_or(false) {
                    "live"
                } else {
                    "withdrawn"
                };
                lines.push(format!(
                    "    seq {:<5} {}  {:>9}  {status}",
                    row["seq"].as_u64().unwrap_or(0),
                    short(row["digest"].as_str().unwrap_or(""), full),
                    size
                ));
            }
        }
    }
    lines.join("\n")
}

pub fn fact_text(
    fact: &bonsai_projection::fold::Fact,
    folded: &Fold,
    log: &Log,
    contract: &Contract,
    resolver: &CrossResolver,
    full: bool,
) -> String {
    let pair = if fact.kind == FactKind::Membership {
        parse_membership_key(&fact.claim)
    } else {
        None
    };
    let title = if let Some(pair) = &pair {
        format!("fact membership  {} <- {}", pair.0, short(&pair.1, full))
    } else if fact.kind == FactKind::Name {
        format!(
            "fact name  {} -> {}",
            py_repr(&Value::String(fact.claim.clone())),
            py_repr(&fact.value)
        )
    } else {
        format!("fact {}  {}", fact.kind.as_str(), fact.claim)
    };
    let mut lines = vec![format!("{title}  (event seq {})", fact.seq)];
    lines.push(format!("  value: {}", py_repr(&fact.value)));
    if let Some(reason) = &fact.reason_text {
        lines.push(format!(
            "  reason: {}",
            py_repr(&Value::String(reason.clone()))
        ));
    }
    let prov = folded
        .provenance
        .get(&fact_provenance_key(fact.kind, &fact.claim_id));
    if prov.is_none() {
        lines.push(format!("  author: {}", fact.author));
    } else {
        lines.extend(provenance_lines(folded, prov, log, full));
    }
    if let Some(mark) = sensitivity_label(folded, &fact.claim_id) {
        lines.push(format!("  sensitivity: {mark}"));
    }
    let linked = linked_in(folded, &fact.claim_id);
    if !linked.is_empty() {
        lines.push(format!("  linked in: {}", linked.join(", ")));
    }
    if let Some(cites) = &fact.cites {
        lines.push(format!("  cites ({})", cites.len()));
        for span in cites {
            lines.push(format!(
                "    {} [{}..{})  \"{}\"",
                short_target(span, full),
                span.offset,
                span.offset + span.length,
                span_text(contract, resolver, span, ResolveContext::FactCite, 120)
            ));
        }
    }
    let links: Vec<&Link> = folded
        .links
        .iter()
        .filter(|l| l.claim == fact.claim_id)
        .collect();
    if !links.is_empty() {
        lines.push(format!("  links out ({})", links.len()));
        for link in links {
            let span = format!(
                "[{}..{})",
                link.target.offset,
                link.target.offset + link.target.length
            );
            lines.push(format!(
                "    {:<12} -> {}  [{}]  {span}  \"{}\"",
                link.relation.as_str(),
                short_target(&link.target, full),
                link_target_label(folded, link),
                span_text(
                    contract,
                    resolver,
                    &link.target,
                    link_context(log, link),
                    120
                )
            ));
        }
    }
    lines.join("\n")
}
