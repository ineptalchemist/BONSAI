//! Read-only commands: navigation, search, projections, and the log.

use std::collections::HashSet;

use bonsai_projection::checkpoint::fold_to_json;
use bonsai_projection::conventions::{check, check_topic};
use bonsai_projection::fold::resolved_items;
use bonsai_projection::graph::{to_dot, to_mermaid, to_tree, topic_graph};
use bonsai_retrieval::recall::recall_result;

use crate::pyjson::dumps;

use super::common::{open, short, store_root, CliError, EXIT_OK, EXIT_REFUSED};
use super::format::{format_fold, recall_hit_json, recall_line, search_hit_json, search_line, summarize_event};
use super::resolve::resolve_topic;

fn not_implemented(name: &str) -> Result<i32, CliError> {
    eprintln!("error: `{name}` is not implemented in the Rust port yet");
    Ok(crate::cli::common::EXIT_INTERNAL)
}

pub fn cmd_verify(root: Option<&str>, trunk: Option<&str>) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    if !contract.verify(false) {
        println!("CHAIN BROKEN: verify() failed");
        return Ok(EXIT_REFUSED);
    }
    let folded = contract.fold(None);
    let head = contract.head_hash();
    let suffix = head.as_deref().map(|h| format!(", head {}", &h[..12])).unwrap_or_default();
    if !contract.verify(true) {
        println!("chain ok: {} events{suffix}", folded.seq);
        println!("CONTENT BROKEN: a stored blob does not hash to its digest");
        return Ok(EXIT_REFUSED);
    }
    println!("chain ok: {} events{suffix}", folded.seq);
    println!("content ok: every artifact and belief blob hashes to its digest");
    Ok(EXIT_OK)
}

pub fn cmd_fold(root: Option<&str>, trunk: Option<&str>, seq: Option<u64>, json: bool, full: bool) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    if json {
        println!("{}", dumps(&fold_to_json(&contract.fold(seq))));
        return Ok(EXIT_OK);
    }
    let folded = contract.fold(seq);
    println!("{}", format_fold(&folded, &contract, full));
    Ok(EXIT_OK)
}

pub fn cmd_graph(root: Option<&str>, trunk: Option<&str>, seq: Option<u64>, format: &str, full: bool) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(seq);
    let graph = topic_graph(&folded, full);
    let rendered = match format {
        "mermaid" => to_mermaid(&graph, Some(folded.seq)),
        "dot" => to_dot(&graph, Some(folded.seq)),
        "tree" => to_tree(&graph, Some(folded.seq)),
        _ => to_mermaid(&graph, Some(folded.seq)),
    };
    println!("{rendered}");
    Ok(EXIT_OK)
}

pub fn cmd_log(root: Option<&str>, trunk: Option<&str>, tail: Option<i64>, full: bool) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let mut events = contract.log().events();
    if let Some(tail) = tail {
        if tail >= 0 {
            let skip = events.len().saturating_sub(tail as usize);
            events = events.into_iter().skip(skip).collect();
        }
    }
    for event in events {
        println!(
            "{:>4}  {:<16} {:<6} {}  {}",
            event.seq,
            event.event_type.as_str(),
            event.author,
            short(&event.hash, full),
            summarize_event(event.event_type, &event.payload, full)
        );
    }
    Ok(EXIT_OK)
}

pub fn cmd_names(root: Option<&str>, trunk: Option<&str>, name: Option<&str>, json: bool) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    if name.is_none() {
        if json {
            let mut sorted: Vec<(&String, &String)> = folded.names.iter().collect();
            sorted.sort();
            let names: serde_json::Map<String, serde_json::Value> = sorted
                .into_iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect();
            println!("{}", dumps(&serde_json::json!({"seq": folded.seq, "names": serde_json::Value::Object(names)})));
            return Ok(EXIT_OK);
        }
        if folded.names.is_empty() {
            println!("name registry is empty");
            return Ok(EXIT_OK);
        }
        println!("names ({})", folded.names.len());
        let mut names: Vec<(&String, &String)> = folded.names.iter().collect();
        names.sort();
        for (n, id) in names {
            println!("  {n:?} -> {id}");
        }
        return Ok(EXIT_OK);
    }
    let name = name.unwrap();
    let mut target = folded.names.get(name).cloned();
    if target.is_none() {
        let matches = super::resolve::topic_matches(&folded, name);
        if matches.len() > 1 {
            return Err(CliError(format!("ambiguous name {name:?}; matches topics: {}", matches.join(", "))));
        }
        target = matches.into_iter().next();
    }
    let target = target.ok_or_else(|| CliError(format!("no name or topic matches {name:?}")))?;
    if json {
        println!("{}", dumps(&serde_json::json!({"name": name, "id": target})));
    } else {
        println!("{target}");
    }
    Ok(EXIT_OK)
}

pub fn cmd_topics(root: Option<&str>, trunk: Option<&str>, json: bool, full: bool) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let schemas = bonsai_projection::schema::schema_filings(&folded);
    if json {
        let mut topic_ids: Vec<&String> = folded.topics.keys().collect();
        topic_ids.sort();
        let topics: Vec<serde_json::Value> = topic_ids
            .iter()
            .map(|id| {
                let topic = &folded.topics[*id];
                let mut subtopics: Vec<&String> = topic.subtopics.iter().collect();
                subtopics.sort();
                let mut see_also: Vec<&String> = topic.see_also.iter().collect();
                see_also.sort();
                let schema_heads: Vec<String> = schemas
                    .get(*id)
                    .map(|f| f.iter().map(|x| x.head.clone()).collect())
                    .unwrap_or_default();
                serde_json::json!({
                    "id": id,
                    "name": topic.name,
                    "items": resolved_items(&folded, id).len(),
                    "schemas": schema_heads,
                    "subtopics": subtopics,
                    "see_also": see_also,
                    "parents": super::format::topic_parents(&folded, id),
                })
            })
            .collect();
        println!("{}", dumps(&serde_json::json!({"seq": folded.seq, "topics": topics, "misc": folded.misc})));
        return Ok(EXIT_OK);
    }
    if folded.topics.is_empty() {
        println!("no topics");
        return Ok(EXIT_OK);
    }
    println!("topics ({})", folded.topics.len());
    let mut ordered: Vec<&String> = folded.topics.keys().collect();
    ordered.sort_by(|a, b| {
        let an = folded.topics[*a].name.clone().unwrap_or_else(|| (*a).clone());
        let bn = folded.topics[*b].name.clone().unwrap_or_else(|| (*b).clone());
        an.cmp(&bn).then((*a).cmp(*b))
    });
    for topic_id in ordered {
        let topic = &folded.topics[topic_id];
        let mut bits = vec![format!("{} items", resolved_items(&folded, topic_id).len())];
        if let Some(filings) = schemas.get(topic_id) {
            let count = filings.len();
            bits.push(if count == 1 { "schema".to_string() } else { format!("schemas x{count}") });
        }
        if !topic.subtopics.is_empty() {
            bits.push(format!("{} subtopics", topic.subtopics.len()));
        }
        if !topic.see_also.is_empty() {
            bits.push(format!("{} see-also", topic.see_also.len()));
        }
        let parents = super::format::topic_parents(&folded, topic_id);
        if !parents.is_empty() {
            bits.push(format!("parents: {}", parents.join(", ")));
        }
        let label = topic.name.as_deref().map(|n| format!(" \"{n}\"")).unwrap_or_default();
        println!("  {topic_id}{label}  ({})", bits.join(", "));
    }
    if !folded.misc.is_empty() {
        println!("\nmisc: {} unlinked items (see `bonsai fold`)", folded.misc.len());
    }
    let _ = full;
    Ok(EXIT_OK)
}

pub fn cmd_search(
    root: Option<&str>, trunk: Option<&str>, query: &str,
    only: Vec<String>, origin: Vec<String>, approved: bool, unapproved: bool,
    kind: Vec<String>, match_: &str, any: bool, limit: i64,
    case_sensitive: bool, json: bool, full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let only_set = (!only.is_empty()).then(|| only.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let kind_set = (!kind.is_empty()).then(|| kind.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let origin_set = (!origin.is_empty()).then(|| origin.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let approved_opt = if approved { Some(true) } else if unapproved { Some(false) } else { None };
    let hits = contract.search(query, only_set.as_ref(), kind_set.as_ref(), origin_set.as_ref(), approved_opt, match_, any, case_sensitive);
    let hits: Vec<_> = hits.into_iter().take(limit.max(0) as usize).collect();
    if json {
        let results: Vec<serde_json::Value> = hits.iter().map(search_hit_json).collect();
        println!("{}", dumps(&serde_json::json!({"seq": folded.seq, "query": query, "results": results})));
        return Ok(EXIT_OK);
    }
    if hits.is_empty() {
        println!("no matches for \"{query}\"");
        return Ok(EXIT_OK);
    }
    println!("search \"{query}\" ({})", hits.len());
    for hit in &hits {
        println!("  {}", search_line(hit, full));
    }
    Ok(EXIT_OK)
}

pub fn cmd_recall(
    root: Option<&str>, trunk: Option<&str>, query: &str, require_all: bool,
    only: Vec<String>, kind: Vec<String>, limit: i64, json: bool, full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let only_set = (!only.is_empty()).then(|| only.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let kind_set = (!kind.is_empty()).then(|| kind.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let resolve = |d: &str| contract.resolve(d);
    let result = recall_result(&folded, &resolve, query, only_set.as_ref(), kind_set.as_ref(), require_all);
    let hits = &result.results[..result.results.len().min(limit.max(0) as usize)];
    let hint = bonsai_substrate::text::tokens(query).is_empty();
    if json {
        let results: Vec<serde_json::Value> = hits.iter().map(recall_hit_json).collect();
        println!("{}", dumps(&serde_json::json!({
            "seq": folded.seq, "query": query, "method": "scan",
            "analyzer_version": result.analyzer_version,
            "params": {"k1": 1.2, "b": 0.75, "weights": {"prose": 1.0, "source_uri": 2.0, "claim": 2.0, "value": 1.5, "reasonText": 1.5, "name": 2.0, "id": 2.0}},
            "corpus": {"documents": result.stats.documents, "bytes": result.stats.corpus_bytes, "max_document_bytes": result.stats.max_document_bytes},
            "results": results,
        })));
        return Ok(EXIT_OK);
    }
    if hint {
        eprintln!("query has no analyzable tokens; use `search --phrase` for a literal match");
    }
    if hits.is_empty() {
        println!("no matches for \"{query}\"");
        return Ok(EXIT_OK);
    }
    println!("recall \"{query}\" ({})", hits.len());
    for hit in hits {
        println!("  {}", recall_line(hit, full));
    }
    Ok(EXIT_OK)
}

pub fn cmd_check(root: Option<&str>, trunk: Option<&str>, topic: Option<&str>, strict: bool, json: bool, full: bool) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let (topic_id, violations, scope) = match topic {
        Some(t) => {
            let id = resolve_topic(&folded, t)?;
            let v = check_topic(&folded, &id);
            let scope = format!("topic {id}");
            (Some(id), v, scope)
        }
        None => {
            let v = check(&folded, Some(contract.log()));
            let scope = format!("{} topics", folded.topics.len());
            (None, v, scope)
        }
    };
    let failing = violations.iter().any(|v| v.severity == "error") || (strict && !violations.is_empty());
    if json {
        let list: Vec<serde_json::Value> = violations
            .iter()
            .map(|v| serde_json::json!({"code": v.code, "subject": v.subject, "message": v.message, "severity": v.severity}))
            .collect();
        println!("{}", dumps(&serde_json::json!({"seq": folded.seq, "topic": topic_id, "violations": list})));
        return Ok(if failing { EXIT_REFUSED } else { EXIT_OK });
    }
    if violations.is_empty() {
        println!("conventions check ok ({scope})");
        return Ok(EXIT_OK);
    }
    let count = violations.len();
    println!("conventions check ({scope}, {count} finding{})", if count != 1 { "s" } else { "" });
    for v in &violations {
        println!("  {:<7} {:<20} {:<14} {}", v.severity, v.code, short(&v.subject, full), v.message);
    }
    Ok(if failing { EXIT_REFUSED } else { EXIT_OK })
}

// Stubs for the remaining read commands (ported next increment).
pub fn cmd_edges(_r: Option<&str>, _t: Option<&str>, _topic: Option<&str>, _j: bool, _f: bool) -> Result<i32, CliError> { not_implemented("edges") }
pub fn cmd_forks(_r: Option<&str>, _t: Option<&str>, _j: bool, _f: bool) -> Result<i32, CliError> { not_implemented("forks") }
pub fn cmd_scars(_r: Option<&str>, _t: Option<&str>, _j: bool, _f: bool) -> Result<i32, CliError> { not_implemented("scars") }
pub fn cmd_queue(_r: Option<&str>, _t: Option<&str>, _a: bool, _ty: Option<&str>, _u: Option<&str>, _l: Option<i64>, _i: bool, _j: bool, _f: bool) -> Result<i32, CliError> { not_implemented("queue") }
pub fn cmd_view(_r: Option<&str>, _t: Option<&str>, _ref: &str, _ty: Option<&str>, _fk: Option<&str>, _j: bool, _f: bool) -> Result<i32, CliError> { not_implemented("view") }
pub fn cmd_links(_r: Option<&str>, _t: Option<&str>, _ref: &str, _ty: Option<&str>, _j: bool, _f: bool) -> Result<i32, CliError> { not_implemented("links") }
pub fn cmd_show(_r: Option<&str>, _t: Option<&str>, _d: Option<&str>, _u: Option<&str>, _o: Option<&str>) -> Result<i32, CliError> { not_implemented("show") }
pub fn cmd_diff(_r: Option<&str>, _t: Option<&str>, _a: &str, _b: &str) -> Result<i32, CliError> { not_implemented("diff") }
pub fn cmd_history(_r: Option<&str>, _t: Option<&str>, _u: &str, _f: bool) -> Result<i32, CliError> { not_implemented("history") }
pub fn cmd_tracked(_r: Option<&str>, _t: Option<&str>, _s: bool, _d: bool, _j: bool) -> Result<i32, CliError> { not_implemented("tracked") }
