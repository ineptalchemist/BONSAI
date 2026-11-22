//! Text and JSON renderers for CLI records (presentation only, never mutates).

use bonsai_projection::fold::{parse_membership_key, Fold, Link, Provenance, Scar};
use bonsai_substrate::events::{EventType, FactKind};
use bonsai_substrate::identity::{py_repr_value, Span};
use serde_json::{json, Value};

use crate::Contract;
use crate::pyjson::dumps_compact_utf8;

use super::common::short;

pub fn excerpt(contract: &Contract, digest: &str) -> String {
    match contract.resolve(digest) {
        Some(bytes) => {
            let text: String = String::from_utf8_lossy(&bytes).split_whitespace().collect::<Vec<_>>().join(" ");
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

pub fn span_text(contract: &Contract, span: &Span, limit: usize) -> String {
    match contract.read_span(&span.hash, span.offset, span.length) {
        Some(data) => clip(
            &String::from_utf8_lossy(&data).split_whitespace().collect::<Vec<_>>().join(" "),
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

pub fn link_target_label(folded: &Fold, link: &Link) -> &'static str {
    if link.target_kind.is_some() {
        return link.target_kind.unwrap().as_str();
    }
    if folded.beliefs.contains_key(&link.target.hash) {
        "belief"
    } else if folded.artifacts.contains_key(&link.target.hash) {
        "artifact"
    } else {
        "unresolved"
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
            let embedded = payload.get("event").cloned().unwrap_or(Value::Object(Default::default()));
            let refused = embedded.get("type").and_then(Value::as_str);
            summary = format!(
                "{}  (refused {})",
                payload.get("reason").and_then(Value::as_str).unwrap_or("?"),
                refused.unwrap_or("None")
            );
            if refused == Some(EventType::Approval.as_str()) {
                let proposal = embedded.get("payload").and_then(|p| p.get("proposal")).and_then(Value::as_str);
                if let Some(p) = proposal {
                    summary.push_str(&format!("  proposal {}", short(p, full)));
                }
            }
        }
        EventType::Approval => {
            let proposal = payload.get("proposal").and_then(Value::as_str).unwrap_or("?");
            let event = payload.get("event").and_then(Value::as_str).unwrap_or("?");
            summary = format!("approves {} -> {}", short(proposal, full), short(event, full));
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
        EventType::PolicySet => {
            summary = format!("agent -> {}", payload.get("agent").and_then(Value::as_str).unwrap_or("?"));
        }
        EventType::FactAdded | EventType::FactReplaced => {
            let kind = payload.get("kind").and_then(Value::as_str).unwrap_or("?");
            let claim = payload.get("claim").and_then(Value::as_str).unwrap_or("?");
            let value = payload.get("value").unwrap_or(&Value::Null);
            summary = format!("{kind}  {claim} = {}", py_repr(value));
            if let Some(reason) = payload.get("reasonText").and_then(Value::as_str) {
                summary.push_str(&format!("  -- {}", py_repr(&Value::String(reason.to_string()))));
            }
            if kind == "membership" {
                if let Some(pair) = parse_membership_key(claim) {
                    summary = format!("membership  {} <- {}", pair.0, short(&pair.1, full));
                }
            }
        }
        EventType::ArtifactArrived => {
            let uri = payload.get("source_uri").and_then(Value::as_str).unwrap_or("");
            let suffix = if uri.is_empty() { String::new() } else { format!("  {uri}") };
            summary = format!("{}{suffix}", short(payload.get("sha256").and_then(Value::as_str).unwrap_or("?"), full));
        }
        EventType::BeliefAdded => {
            summary = short(payload.get("sha256").and_then(Value::as_str).unwrap_or("?"), full);
        }
        EventType::Withdraw => {
            summary = format!(
                "{}  ({})",
                short(payload.get("target").and_then(Value::as_str).unwrap_or("?"), full),
                payload.get("reason").and_then(Value::as_str).unwrap_or("?")
            );
        }
        EventType::Edge => {
            summary = format!(
                "{} -> {}  ({})",
                payload.get("from").and_then(Value::as_str).unwrap_or("?"),
                payload.get("to").and_then(Value::as_str).unwrap_or("?"),
                payload.get("relation").and_then(Value::as_str).unwrap_or("?")
            );
        }
        EventType::Link => {
            let target = payload.get("target").and_then(|t| t.get("hash")).and_then(Value::as_str).unwrap_or("?");
            summary = format!(
                "{} -> {}  ({})",
                short(payload.get("claim").and_then(Value::as_str).unwrap_or("?"), full),
                short(target, full),
                payload.get("relation").and_then(Value::as_str).unwrap_or("?")
            );
        }
        EventType::TopicCreate => {
            let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
            summary = payload.get("id").and_then(Value::as_str).unwrap_or("?").to_string();
            if !name.is_empty() {
                summary.push_str(&format!("  \"{name}\""));
            }
        }
        EventType::SensitivityMark => {
            let level = payload.get("level").and_then(Value::as_str).unwrap_or("");
            let suffix = if level.is_empty() { String::new() } else { format!("  ({level})") };
            summary = format!("{}{suffix}", short(payload.get("target").and_then(Value::as_str).unwrap_or("?"), full));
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
            let label = topic.name.as_deref().map(|n| format!(" \"{n}\"")).unwrap_or_default();
            let mut bits: Vec<String> = Vec::new();
            if !topic.subtopics.is_empty() {
                let mut st: Vec<&String> = topic.subtopics.iter().collect();
                st.sort();
                bits.push(format!("subtopics: {}", st.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
            }
            if !topic.see_also.is_empty() {
                let mut sa: Vec<&String> = topic.see_also.iter().collect();
                sa.sort();
                bits.push(format!("see-also: {}", sa.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
            }
            let extra = if bits.is_empty() { String::new() } else { format!("  ({})", bits.join("; ")) };
            lines.push(format!("  {topic_id}{label}{extra}"));
        }
    }

    if !folded.beliefs.is_empty() {
        lines.push(format!("\nbeliefs ({})", folded.beliefs.len()));
        let mut superseded_by: std::collections::HashMap<String, String> = std::collections::HashMap::new();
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
                format!("[superseded by {}]", short(superseded_by.get(digest).map(|s| s.as_str()).unwrap_or(""), full))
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
                short(&link.target.hash, full),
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
            lines.push(format!("  {}  {}", short(digest, full), parts.join("  ")).trim_end().to_string());
        }
    }

    if !folded.facts.is_empty() {
        lines.push(format!("\nregistry ({})", folded.facts.len()));
        let mut keys: Vec<(&FactKind, &String)> = folded.facts.keys().map(|(k, c)| (k, c)).collect();
        keys.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()).then(a.1.cmp(b.1)));
        for (kind, fact_id) in keys {
            let fact = &folded.facts[&(*kind, fact_id.clone())];
            let label = &fact.claim;
            if *kind == FactKind::Membership {
                if let Some(pair) = parse_membership_key(label) {
                    lines.push(format!("  membership {} <- {}", pair.0, short(&pair.1, full)));
                    continue;
                }
            }
            let mut line = format!("  {:<10} {label} = {}", kind.as_str(), py_repr(&fact.value));
            if let Some(reason) = &fact.reason_text {
                let r = if reason.chars().count() > 100 { format!("{}...", reason.chars().take(97).collect::<String>()) } else { reason.clone() };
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
            let joined = items.iter().map(|i| short(i, full)).collect::<Vec<_>>().join(", ");
            lines.push(format!("  {topic_id}: {joined}"));
        }
    }

    if !folded.names.is_empty() {
        lines.push("\nnames".to_string());
        let mut names: Vec<&String> = folded.names.keys().collect();
        names.sort();
        for name in names {
            lines.push(format!("  {name:?} -> {}", folded.names[name]));
        }
    }

    if !folded.sensitivity.is_empty() {
        lines.push("\nsensitivity".to_string());
        let mut digests: Vec<&String> = folded.sensitivity.keys().collect();
        digests.sort();
        for digest in digests {
            let level = &folded.sensitivity[digest];
            let suffix = level.as_ref().map(|l| format!("  ({l})")).unwrap_or_default();
            lines.push(format!("  {}{suffix}", short(digest, full)));
        }
    }

    if !folded.misc.is_empty() {
        let count = folded.misc.len();
        let shown = folded.misc.iter().take(10).map(|i| short(i, full)).collect::<Vec<_>>().join(", ");
        let more = if count > 10 { format!(" (+{} more)", count - 10) } else { String::new() };
        lines.push(format!("\nmisc ({count}): {shown}{more}"));
    }

    lines.join("\n")
}

pub fn scar_line(scar: &Scar, full: bool) -> String {
    let reason = scar.reason_text.as_deref().map(|r| format!("  \"{r}\"")).unwrap_or_default();
    let reversals = if scar.reversals.is_empty() {
        String::new()
    } else {
        format!(
            "  reversed by {}",
            scar.reversals.iter().map(|r| short(r, full)).collect::<Vec<_>>().join(", ")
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
            let kind = hit.kind.as_deref().map(|k| format!("[{k}]")).unwrap_or_else(|| "[artifact]".to_string());
            let uri = hit.source_uri.as_deref().unwrap_or("");
            format!(
                "artifact  {:<12} {kind:<12} {uri}  \"{}\"{}",
                short(hit.digest.as_deref().unwrap_or(""), full),
                hit.snippet,
                sensitivity_suffix(hit.sensitivity.as_deref())
            )
        }
        "fact" => {
            let detail = if hit.matched_field == "reasonText" { format!("  \"{}\"", hit.snippet) } else { String::new() };
            format!("fact      {} = {}{detail}{}", hit.claim.as_deref().unwrap_or(""), py_repr(hit.value.as_ref().unwrap_or(&Value::Null)), sensitivity_suffix(hit.sensitivity.as_deref()))
        }
        _ => {
            let name = hit.name.as_deref().map(|n| format!("\"{n}\"")).unwrap_or_default();
            format!("topic     {:<12} {name}", short(hit.topic_id.as_deref().unwrap_or(""), full)).trim_end().to_string()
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
        map.insert("matched_terms".to_string(), Value::Array(rated.matched_terms.iter().map(|t| Value::String(t.clone())).collect()));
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
