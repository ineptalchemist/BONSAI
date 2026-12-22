//! Read-only commands: navigation, search, projections, and the log.
// CLI commands take their flags as flat parameters, matching the clap entry
// points; grouping them into structs buys nothing here.
#![allow(clippy::too_many_arguments)]

use bonsai_substrate::identity::py_repr_str;
use std::collections::HashSet;
use std::path::PathBuf;

use bonsai_projection::checkpoint::fold_to_json;
use bonsai_projection::conventions::{check, check_topic};
use bonsai_projection::fold::{resolved_items, Link};
use bonsai_projection::forks::{fork_roots, forks, FORK_ROOT_NAME};
use bonsai_projection::graph::{to_dot, to_mermaid, to_tree, topic_graph};
use bonsai_retrieval::recall::recall_result;
use bonsai_substrate::events::{EventType, FactKind};
use serde_json::Value;

use crate::cross::{foreign_trunks, CrossResolver, TrunkCheck};
use crate::pyjson::dumps;

use super::common::{open, short, store_root, CliError, EXIT_OK, EXIT_REFUSED, EXIT_USAGE};
use super::format::{
    format_fold, recall_hit_json, recall_line, scar_json, search_hit_json, search_line,
    summarize_event,
};
use super::resolve::{
    live_arrivals_by_uri, resolve_blob_digest, resolve_topic, span_from_spec, Resolved,
};

/// A minimal unified diff (for identical inputs it yields no lines, matching
/// `difflib.unified_diff(..., lineterm="")`).
/// A unified diff with 3 lines of context (LCS-based). Format matches
/// `difflib.unified_diff` for the common cases; complex multi-hunk diffs may
/// choose different hunk boundaries than Python's SequenceMatcher.
fn unified_diff(left: &str, right: &str, fromfile: &str, tofile: &str) -> Vec<String> {
    let a: Vec<&str> = left.lines().collect();
    let b: Vec<&str> = right.lines().collect();
    if a == b {
        return Vec::new();
    }

    // Longest common subsequence (DP), then backtrack into an edit script.
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    // ops carry the left/right line index at the moment of each op.
    let mut ops: Vec<(u8, usize, usize)> = Vec::new(); // (0=eq,1=del,2=ins, left, right)
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push((0, i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push((1, i, j));
            i += 1;
        } else {
            ops.push((2, i, j));
            j += 1;
        }
    }
    while i < n {
        ops.push((1, i, j));
        i += 1;
    }
    while j < m {
        ops.push((2, i, j));
        j += 1;
    }

    // Changed line indices, then expand each run by 3 lines of context.
    let mut changed_l: Vec<bool> = vec![false; n];
    let mut changed_r: Vec<bool> = vec![false; m];
    for (op, li, rj) in &ops {
        match op {
            1 => changed_l[*li] = true,
            2 => changed_r[*rj] = true,
            _ => {}
        }
    }
    let ctx = 3usize;
    let mut hunk_l: Vec<bool> = vec![false; n];
    let mut hunk_r: Vec<bool> = vec![false; m];
    for (idx, changed) in changed_l.iter().enumerate() {
        if *changed {
            let start = idx.saturating_sub(ctx);
            let end = (idx + ctx).min(n.saturating_sub(1));
            for flag in hunk_l.iter_mut().take(end + 1).skip(start) {
                *flag = true;
            }
        }
    }
    for (idx, changed) in changed_r.iter().enumerate() {
        if *changed {
            let start = idx.saturating_sub(ctx);
            let end = (idx + ctx).min(m.saturating_sub(1));
            for flag in hunk_r.iter_mut().take(end + 1).skip(start) {
                *flag = true;
            }
        }
    }

    // Emit: walk the ops; when the left or right line is in a hunk, print it.
    // Split into hunks whenever a gap of non-hunk lines is crossed.
    let mut out = vec![format!("--- {fromfile}"), format!("+++ {tofile}")];
    let mut in_hunk = false;
    let mut body: Vec<String> = Vec::new();
    let (mut l_start, mut r_start) = (0usize, 0usize);

    fn flush_hunk(
        out: &mut Vec<String>,
        body: &mut Vec<String>,
        l_start: &mut usize,
        r_start: &mut usize,
    ) {
        if body.is_empty() {
            return;
        }
        let mut lc = 0usize;
        let mut rc = 0usize;
        for l in body.iter() {
            if !l.starts_with('+') {
                lc += 1;
            }
            if !l.starts_with('-') {
                rc += 1;
            }
        }
        let lrange = if lc == 1 {
            format!("{}", *l_start + 1)
        } else if lc == 0 {
            format!("{},0", *l_start)
        } else {
            format!("{},{}", *l_start + 1, lc)
        };
        let rrange = if rc == 1 {
            format!("{}", *r_start + 1)
        } else if rc == 0 {
            format!("{},0", *r_start)
        } else {
            format!("{},{}", *r_start + 1, rc)
        };
        out.push(format!("@@ -{} +{} @@", lrange, rrange));
        out.append(body);
        body.clear();
    }

    for (op, li, rj) in &ops {
        let show_l = *li < n && hunk_l[*li];
        let show_r = *rj < m && hunk_r[*rj];
        let show = match op {
            0 => show_l && show_r,
            1 => show_l,
            2 => show_r,
            _ => false,
        };
        if !show {
            if in_hunk {
                flush_hunk(&mut out, &mut body, &mut l_start, &mut r_start);
                in_hunk = false;
            }
            continue;
        }
        if !in_hunk {
            in_hunk = true;
            l_start = *li;
            r_start = *rj;
        }
        match op {
            0 => body.push(format!(" {}", a[*li])),
            1 => body.push(format!("-{}", a[*li])),
            2 => body.push(format!("+{}", b[*rj])),
            _ => {}
        }
    }
    flush_hunk(&mut out, &mut body, &mut l_start, &mut r_start);
    out
}

pub fn cmd_verify(
    root: Option<&str>,
    trunk: Option<&str>,
    cross_trunk: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    if !contract.verify(false) {
        println!("CHAIN BROKEN: verify() failed");
        return Ok(EXIT_REFUSED);
    }
    let folded = contract.fold(None);
    let head = contract.head_hash();
    let suffix = head
        .as_deref()
        .map(|h| format!(", head {}", &h[..12]))
        .unwrap_or_default();
    if !contract.verify(true) {
        println!("chain ok: {} events{suffix}", folded.seq);
        println!("CONTENT BROKEN: a stored blob does not hash to its digest");
        return Ok(EXIT_REFUSED);
    }
    println!("chain ok: {} events{suffix}", folded.seq);
    println!("content ok: every artifact and belief blob hashes to its digest");
    if !cross_trunk {
        return Ok(EXIT_OK);
    }
    let resolver = CrossResolver::load_best_effort();
    let mut failed = false;
    for (name, spans) in foreign_trunks(contract.log()) {
        match resolver.verify_trunk(&name, &spans) {
            TrunkCheck::Resolved => println!("cross-trunk {name}: resolved"),
            TrunkCheck::Dangling(dangling) => {
                println!(
                    "cross-trunk {name}: dangling: {} ({})",
                    dangling.reason.as_str(),
                    dangling.detail
                );
                failed = true;
            }
            TrunkCheck::CitedVerifyFailed(why) => {
                println!("cross-trunk {name}: cited-verify-failed: {why}");
                failed = true;
            }
        }
    }
    Ok(if failed { EXIT_REFUSED } else { EXIT_OK })
}

pub fn cmd_fold(
    root: Option<&str>,
    trunk: Option<&str>,
    seq: Option<u64>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    if json {
        println!("{}", dumps(&fold_to_json(&contract.fold(seq))));
        return Ok(EXIT_OK);
    }
    let folded = contract.fold(seq);
    println!("{}", format_fold(&folded, &contract, full));
    Ok(EXIT_OK)
}

pub fn cmd_graph(
    root: Option<&str>,
    trunk: Option<&str>,
    seq: Option<u64>,
    format: &str,
    full: bool,
) -> Result<i32, CliError> {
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

pub fn cmd_log(
    root: Option<&str>,
    trunk: Option<&str>,
    tail: Option<i64>,
    full: bool,
) -> Result<i32, CliError> {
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

pub fn cmd_names(
    root: Option<&str>,
    trunk: Option<&str>,
    name: Option<&str>,
    json: bool,
) -> Result<i32, CliError> {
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
            println!(
                "{}",
                dumps(
                    &serde_json::json!({"seq": folded.seq, "names": serde_json::Value::Object(names)})
                )
            );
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
            println!("  {} -> {id}", py_repr_str(n));
        }
        return Ok(EXIT_OK);
    }
    let name = name.unwrap();
    let mut target = folded.names.get(name).cloned();
    if target.is_none() {
        let matches = super::resolve::topic_matches(&folded, name);
        if matches.len() > 1 {
            return Err(CliError(format!(
                "ambiguous name {}; matches topics: {}",
                py_repr_str(name),
                matches.join(", ")
            )));
        }
        target = matches.into_iter().next();
    }
    let target = target
        .ok_or_else(|| CliError(format!("no name or topic matches {}", py_repr_str(name))))?;
    if json {
        println!(
            "{}",
            dumps(&serde_json::json!({"name": name, "id": target}))
        );
    } else {
        println!("{target}");
    }
    Ok(EXIT_OK)
}

pub fn cmd_topics(
    root: Option<&str>,
    trunk: Option<&str>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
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
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "topics": topics, "misc": folded.misc}))
        );
        return Ok(EXIT_OK);
    }
    if folded.topics.is_empty() {
        println!("no topics");
        return Ok(EXIT_OK);
    }
    println!("topics ({})", folded.topics.len());
    let mut ordered: Vec<&String> = folded.topics.keys().collect();
    ordered.sort_by(|a, b| {
        let an = folded.topics[*a]
            .name
            .clone()
            .unwrap_or_else(|| (*a).clone());
        let bn = folded.topics[*b]
            .name
            .clone()
            .unwrap_or_else(|| (*b).clone());
        an.cmp(&bn).then((*a).cmp(*b))
    });
    for topic_id in ordered {
        let topic = &folded.topics[topic_id];
        let mut bits = vec![format!("{} items", resolved_items(&folded, topic_id).len())];
        if let Some(filings) = schemas.get(topic_id) {
            let count = filings.len();
            bits.push(if count == 1 {
                "schema".to_string()
            } else {
                format!("schemas x{count}")
            });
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
        let label = topic
            .name
            .as_deref()
            .map(|n| format!(" \"{n}\""))
            .unwrap_or_default();
        println!("  {topic_id}{label}  ({})", bits.join(", "));
    }
    if !folded.misc.is_empty() {
        println!(
            "\nmisc: {} unlinked items (see `bonsai fold`)",
            folded.misc.len()
        );
    }
    let _ = full;
    Ok(EXIT_OK)
}

/// List topics an agent created, as a review surface: the notify/prompt for
/// direct topic creation. Read-only; the human reviews and renames/withdraws.
/// Live topics by default; `all` also includes withdrawn ones (history).
pub fn cmd_review_topics(
    root: Option<&str>,
    trunk: Option<&str>,
    json: bool,
    all: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let mut rows: Vec<(u64, String, String, Option<String>, bool, usize)> = Vec::new();
    let mut has_withdrawn = false;
    for event in contract.log().events() {
        if event.event_type == EventType::TopicCreate && event.author == "agent" {
            let id = event
                .payload
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = folded.topics.get(&id).and_then(|t| t.name.clone());
            let live = folded.topics.contains_key(&id);
            if live {
                let members = folded.membership.get(&id).map(|s| s.len()).unwrap_or(0);
                rows.push((event.seq, event.hash.clone(), id, name, live, members));
            } else {
                has_withdrawn = true;
                if all {
                    rows.push((event.seq, event.hash.clone(), id, name, live, 0));
                }
            }
        }
    }
    rows.sort_by_key(|(seq, _, _, _, _, _)| *seq);

    if json {
        let topics: Vec<serde_json::Value> = rows
            .iter()
            .map(|(seq, hash, id, name, live, members)| serde_json::json!({"seq": seq, "hash": hash, "id": id, "name": name, "live": live, "members": members}))
            .collect();
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "topics": topics}))
        );
        return Ok(EXIT_OK);
    }

    if rows.is_empty() {
        if all || !has_withdrawn {
            println!("no agent-created topics");
        } else {
            println!("no live agent-created topics (use --all to include withdrawn)");
        }
        return Ok(EXIT_OK);
    }
    let label = if all {
        "agent-created topics"
    } else {
        "live agent-created topics"
    };
    println!("{label} ({}):", rows.len());
    for (seq, _hash, id, name, live, _members) in &rows {
        let status = if *live { "live" } else { "withdrawn" };
        match name {
            Some(n) => println!("  {seq:<6} {status:<9} {id}  \"{n}\""),
            None => println!("  {seq:<6} {status:<9} {id}"),
        }
    }
    Ok(EXIT_OK)
}

pub fn cmd_search(
    root: Option<&str>,
    trunk: Option<&str>,
    query: &str,
    only: Vec<String>,
    origin: Vec<String>,
    approved: bool,
    unapproved: bool,
    kind: Vec<String>,
    match_: &str,
    any: bool,
    limit: i64,
    case_sensitive: bool,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let only_set =
        (!only.is_empty()).then(|| only.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let kind_set =
        (!kind.is_empty()).then(|| kind.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let origin_set =
        (!origin.is_empty()).then(|| origin.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let approved_opt = if approved {
        Some(true)
    } else if unapproved {
        Some(false)
    } else {
        None
    };
    // The reference's search() validation, raised before any results.
    if match_ != "terms" && match_ != "phrase" {
        return Err(CliError(format!(
            "unknown match mode {}; use terms or phrase",
            py_repr_str(match_)
        )));
    }
    if case_sensitive && match_ != "phrase" {
        return Err(CliError(
            "--case-sensitive is phrase-only; add --phrase".into(),
        ));
    }
    if any && match_ != "terms" {
        return Err(CliError("--any is terms-only".into()));
    }
    if kind_set.is_some()
        && only_set
            .as_ref()
            .is_some_and(|o| o.iter().any(|t| *t != "artifact"))
    {
        return Err(CliError(
            "--kind is artifact-only; use --in artifact or omit --in".into(),
        ));
    }
    let hits = contract.search(
        query,
        only_set.as_ref(),
        kind_set.as_ref(),
        origin_set.as_ref(),
        approved_opt,
        match_,
        any,
        case_sensitive,
    );
    let hits: Vec<_> = hits.into_iter().take(limit.max(0) as usize).collect();
    if json {
        let results: Vec<serde_json::Value> = hits.iter().map(search_hit_json).collect();
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "query": query, "results": results}))
        );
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
    root: Option<&str>,
    trunk: Option<&str>,
    query: &str,
    require_all: bool,
    only: Vec<String>,
    kind: Vec<String>,
    limit: i64,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let only_set =
        (!only.is_empty()).then(|| only.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    let kind_set =
        (!kind.is_empty()).then(|| kind.iter().map(|s| s.as_str()).collect::<HashSet<_>>());
    if kind_set.is_some()
        && only_set
            .as_ref()
            .is_some_and(|o| o.iter().any(|t| *t != "artifact"))
    {
        return Err(CliError(
            "--kind is artifact-only; use --in artifact or omit --in".into(),
        ));
    }
    let resolve = |d: &str| contract.resolve(d);
    let result = recall_result(
        &folded,
        &resolve,
        query,
        only_set.as_ref(),
        kind_set.as_ref(),
        require_all,
    );
    let hits = &result.results[..result.results.len().min(limit.max(0) as usize)];
    let hint = bonsai_substrate::text::tokens(query).is_empty();
    if json {
        let results: Vec<serde_json::Value> = hits.iter().map(recall_hit_json).collect();
        println!(
            "{}",
            dumps(&serde_json::json!({
                "seq": folded.seq, "query": query, "method": "scan",
                "analyzer_version": result.analyzer_version,
                "params": {"k1": 1.2, "b": 0.75, "weights": {"prose": 1.0, "source_uri": 2.0, "claim": 2.0, "value": 1.5, "reasonText": 1.5, "name": 2.0, "id": 2.0}},
                "corpus": {"documents": result.stats.documents, "bytes": result.stats.corpus_bytes, "max_document_bytes": result.stats.max_document_bytes},
                "results": results,
            }))
        );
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

pub fn cmd_check(
    root: Option<&str>,
    trunk: Option<&str>,
    topic: Option<&str>,
    strict: bool,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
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
    let failing =
        violations.iter().any(|v| v.severity == "error") || (strict && !violations.is_empty());
    if json {
        let list: Vec<serde_json::Value> = violations
            .iter()
            .map(|v| serde_json::json!({"code": v.code, "subject": v.subject, "message": v.message, "severity": v.severity}))
            .collect();
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "topic": topic_id, "violations": list}))
        );
        return Ok(if failing { EXIT_REFUSED } else { EXIT_OK });
    }
    if violations.is_empty() {
        println!("conventions check ok ({scope})");
        return Ok(EXIT_OK);
    }
    let count = violations.len();
    println!(
        "conventions check ({scope}, {count} finding{})",
        if count != 1 { "s" } else { "" }
    );
    for v in &violations {
        println!(
            "  {:<7} {:<20} {:<14} {}",
            v.severity,
            v.code,
            short(&v.subject, full),
            v.message
        );
    }
    Ok(if failing { EXIT_REFUSED } else { EXIT_OK })
}

/// The canonical registered Trunk whose store path equals `root`, or an empty
/// name when zero or multiple registered Trunks match (or the path cannot be
/// canonicalized). Used by `stale-evidence --root` so a vault gone-row check
/// never falls back to an unrelated registry `current` Trunk.
fn trunk_for_store_root(root: &std::path::Path) -> String {
    let Ok(registry) = super::common::registry() else {
        return String::new();
    };
    let Ok(root_canon) = std::fs::canonicalize(root) else {
        return String::new();
    };
    let mut matches: Vec<String> = registry
        .trunks
        .iter()
        .filter(|(_, path)| {
            std::fs::canonicalize(path)
                .map(|path_canon| path_canon == root_canon)
                .unwrap_or(false)
        })
        .map(|(name, _)| name.clone())
        .collect();
    if matches.len() == 1 {
        matches.pop().unwrap_or_default()
    } else {
        String::new()
    }
}

pub fn cmd_stale_evidence(
    root: Option<&str>,
    trunk: Option<&str>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let store = store_root(root, trunk)?;
    let contract = open(&store);
    let trunk_name = if root.is_some() {
        // `--root` names a store directly (and cannot be combined with
        // `--trunk`): BONSAI_TRUNK still wins, otherwise match the store path
        // against registered Trunks. Never fall back to `registry.current`.
        std::env::var("BONSAI_TRUNK")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| trunk_for_store_root(&store))
    } else {
        trunk
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| std::env::var("BONSAI_TRUNK").ok().filter(|s| !s.is_empty()))
            .or_else(|| super::common::registry().ok().and_then(|r| r.current))
            .unwrap_or_default()
    };
    let report = contract.stale_evidence_for(&trunk_name);
    if json {
        println!("{}", dumps(&report));
        return Ok(EXIT_OK);
    }
    let rows = report
        .get("rows")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        println!("no stale evidence");
        return Ok(EXIT_OK);
    }
    println!("stale evidence ({})", rows.len());
    for row in &rows {
        let disposition = row["disposition"].as_str().unwrap_or("");
        let claim_kind = row["claim_kind"].as_str().unwrap_or("");
        let claim = short(row["claim"].as_str().unwrap_or(""), full);
        let hash = row["target"].as_str().unwrap_or("");
        let target = match row.get("trunk").and_then(serde_json::Value::as_str) {
            Some(t) => format!("{t}:{}", short(hash, full)),
            None => short(hash, full),
        };
        let mut line = format!("  {disposition:<15} {claim_kind:<6} {claim} -> {target}");
        if let Some(status) = row.get("status").and_then(serde_json::Value::as_str) {
            line.push_str(&format!("  [{status}]"));
        }
        if let Some(reason) = row.get("dangling").and_then(serde_json::Value::as_str) {
            line.push_str(&format!("  dangling: {reason}"));
        }
        if let Some(uri) = row.get("target_uri").and_then(serde_json::Value::as_str) {
            line.push_str(&format!("  uri: {uri}"));
        }
        if let Some(heads) = row
            .get("current_heads")
            .and_then(serde_json::Value::as_array)
        {
            if !heads.is_empty() {
                let listed = heads
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(|h| short(h, full))
                    .collect::<Vec<_>>()
                    .join(", ");
                line.push_str(&format!("  heads: {listed}"));
            }
        }
        println!("{line}");
    }
    Ok(EXIT_OK)
}

pub fn cmd_edges(
    root: Option<&str>,
    trunk: Option<&str>,
    topic: Option<&str>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let topic = match topic {
        Some(t) => Some(resolve_topic(&folded, t)?),
        None => None,
    };
    let withdrawn = contract.log().withdrawn();
    let mut rows: Vec<serde_json::Value> = Vec::new();
    for event in contract.log().events() {
        if event.event_type != EventType::Edge || withdrawn.contains(&event.hash) {
            continue;
        }
        let source = event.payload["from"].as_str().unwrap_or("").to_string();
        let target = event.payload["to"].as_str().unwrap_or("").to_string();
        if let Some(t) = &topic {
            if t != &source && t != &target {
                continue;
            }
        }
        rows.push(serde_json::json!({
            "hash": event.hash, "seq": event.seq,
            "relation": event.payload["relation"].as_str().unwrap_or(""),
            "from": source, "to": target, "author": event.author,
            "orphaned": !folded.topics.contains_key(&source) || !folded.topics.contains_key(&target),
        }));
    }
    if json {
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "topic": topic, "edges": rows}))
        );
        return Ok(EXIT_OK);
    }
    let header = match &topic {
        None => format!("edges ({})", rows.len()),
        Some(t) => format!("edges for {t} ({})", rows.len()),
    };
    println!("{header}");
    for row in &rows {
        let orphan = if row["orphaned"].as_bool().unwrap_or(false) {
            "  (orphaned)"
        } else {
            ""
        };
        println!(
            "  seq {:<5} {:<12} {:<9} {} -> {}  {}{orphan}",
            row["seq"].as_u64().unwrap_or(0),
            short(row["hash"].as_str().unwrap_or(""), full),
            row["relation"].as_str().unwrap_or(""),
            row["from"].as_str().unwrap_or(""),
            row["to"].as_str().unwrap_or(""),
            row["author"].as_str().unwrap_or(""),
        );
    }
    Ok(EXIT_OK)
}

pub fn cmd_forks(
    root: Option<&str>,
    trunk: Option<&str>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let roots = fork_roots(&folded);
    if roots.is_empty() {
        println!("no `{FORK_ROOT_NAME}` topic; nothing to derive");
        return Ok(EXIT_OK);
    }
    if roots.len() > 1 {
        let listed = roots
            .iter()
            .map(|r| short(r, full))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(CliError(format!(
            "{} topics are named `{FORK_ROOT_NAME}` ({listed}); rename or withdraw all but one",
            roots.len()
        )));
    }
    let items = forks(&folded);
    if json {
        let list: Vec<serde_json::Value> = items.iter().map(|f| serde_json::json!({
            "id": f.topic_id, "name": f.name, "closed": f.closed(),
            "decisions": f.decisions.iter().map(|d| serde_json::json!({"digest": d.digest, "author": d.author, "filed": d.filed})).collect::<Vec<_>>(),
        })).collect();
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "forks": list}))
        );
        return Ok(EXIT_OK);
    }
    if items.is_empty() {
        println!("no forks");
        return Ok(EXIT_OK);
    }
    let open_forks: Vec<_> = items.iter().filter(|f| !f.closed()).collect();
    let closed: Vec<_> = items.iter().filter(|f| f.closed()).collect();
    println!(
        "forks ({}): {} open, {} closed",
        items.len(),
        open_forks.len(),
        closed.len()
    );
    for f in &open_forks {
        println!(
            "{}",
            format!(
                "  open    {:<8} {}",
                f.topic_id,
                f.name.as_deref().unwrap_or("")
            )
            .trim_end()
        );
    }
    for f in &closed {
        let decisions = f
            .decisions
            .iter()
            .map(|d| format!("{} ({})", short(&d.digest, full), d.author))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "{}",
            format!(
                "  closed  {:<8} {}  <- {decisions}",
                f.topic_id,
                f.name.as_deref().unwrap_or("")
            )
            .trim_end()
        );
    }
    Ok(EXIT_OK)
}

pub fn cmd_scars(
    root: Option<&str>,
    trunk: Option<&str>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    if json {
        let scars: Vec<serde_json::Value> = folded.scars.iter().map(scar_json).collect();
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "scar_key_version": 1, "scars": scars}))
        );
        return Ok(EXIT_OK);
    }
    if folded.scars.is_empty() {
        println!("no scars: nothing has been withdrawn as false");
        return Ok(EXIT_OK);
    }
    println!("scars ({})", folded.scars.len());
    for scar in &folded.scars {
        println!("{}", super::format::scar_line(scar, full));
    }
    Ok(EXIT_OK)
}

/// A one-line excerpt of a proposal's embedded content: the belief/artifact
/// text (whitespace-collapsed, capped at 160 characters, with a trailing `…`
/// when it was cut), or a summary for facts/edges/etc.
fn proposal_excerpt(contract: &crate::Contract, event: &bonsai_substrate::log::Event) -> String {
    const CAP: usize = 160;
    let embedded = event.payload.get("event").cloned().unwrap_or(Value::Null);
    let ty = embedded.get("type").and_then(Value::as_str).unwrap_or("");
    let payload = embedded.get("payload").cloned().unwrap_or(Value::Null);
    if matches!(ty, "belief-added" | "artifact-arrived") {
        if let Some(digest) = payload.get("sha256").and_then(Value::as_str) {
            if let Some(bytes) = contract.resolve(digest) {
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    // A PDF or image has no text to show; say so rather than
                    // handing a dialog a line of replacement characters.
                    return format!("(binary artifact, {} bytes)", bytes.len());
                };
                // Whitespace collapses to single spaces, and control characters
                // (an ESC in a note, say) are dropped: this text is rendered
                // verbatim in a review dialog's message.
                let flat: String = text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .filter(|c| !c.is_control())
                    .collect();
                if flat.chars().count() > CAP {
                    // One character of the cap buys the reader a "this is a
                    // prefix" signal; the excerpt is otherwise presented as the
                    // whole proposal in a review dialog.
                    return format!("{}…", flat.chars().take(CAP - 1).collect::<String>());
                }
                return flat;
            }
        }
    }
    super::format::summarize_event(
        EventType::from_str(ty).unwrap_or(EventType::RejectedClaim),
        &payload,
        false,
    )
}

pub fn cmd_queue(
    root: Option<&str>,
    trunk: Option<&str>,
    show_all: bool,
    proposal_type: Option<&str>,
    uri: Option<&str>,
    limit: Option<i64>,
    ids: bool,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let approved: HashSet<String> = super::resolve::approved_proposals(contract.log())
        .into_iter()
        .collect();
    let declined: HashSet<String> = super::resolve::declined_proposals(contract.log())
        .into_iter()
        .collect();
    let mut proposals = super::resolve::proposals(contract.log(), show_all);
    if let Some(ty) = proposal_type {
        proposals.retain(|e| {
            super::resolve::embedded_event(e)
                .get("type")
                .and_then(Value::as_str)
                == Some(ty)
        });
    }
    if let Some(prefix) = uri {
        proposals.retain(|e| {
            super::resolve::embedded_payload(e)
                .get("source_uri")
                .and_then(Value::as_str)
                .unwrap_or("")
                .starts_with(prefix)
        });
    }
    if let Some(limit) = limit {
        if limit < 0 {
            return Err(CliError("--limit must not be negative".into()));
        }
        proposals.truncate(limit as usize);
    }
    if ids {
        for event in &proposals {
            println!("{}", event.hash);
        }
        return Ok(EXIT_OK);
    }
    if json {
        let rows: Vec<serde_json::Value> = proposals.iter().map(|event| serde_json::json!({
            "seq": event.seq, "proposal": event.hash,
            "proposed": event.payload.get("event").and_then(|e| e.get("type")).and_then(Value::as_str),
            "submitter": event.payload.get("author").and_then(Value::as_str),
            "created_at": event.created_at,
            "status": if approved.contains(&event.hash) { "approved" } else if declined.contains(&event.hash) { "declined" } else { "pending" },
            "excerpt": proposal_excerpt(&contract, event),
        })).collect();
        println!(
            "{}",
            dumps(&serde_json::json!({"seq": folded.seq, "proposals": rows}))
        );
        return Ok(EXIT_OK);
    }
    if proposals.is_empty() {
        println!("queue empty: no proposals awaiting approval");
        return Ok(EXIT_OK);
    }
    println!("proposals ({})", proposals.len());
    for event in &proposals {
        let embedded = event
            .payload
            .get("event")
            .cloned()
            .unwrap_or(Value::Object(Default::default()));
        let proposed = embedded.get("type").and_then(Value::as_str).unwrap_or("?");
        let submitter = event
            .payload
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let status = if approved.contains(&event.hash) {
            "approved"
        } else if declined.contains(&event.hash) {
            "declined"
        } else {
            "pending"
        };
        let summary = super::format::summarize_event(
            EventType::from_str(proposed).unwrap_or(EventType::RejectedClaim),
            embedded
                .get("payload")
                .unwrap_or(&Value::Object(Default::default())),
            full,
        );
        println!(
            "  seq {:<5} {:<12} {status:<8} {submitter:<6} {proposed:<16} {summary}",
            event.seq,
            short(&event.hash, full)
        );
    }
    Ok(EXIT_OK)
}

pub fn cmd_view(
    root: Option<&str>,
    trunk: Option<&str>,
    reference: &str,
    ty: Option<&str>,
    fact_kind: Option<&str>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let resolver = CrossResolver::load_best_effort();
    let resolved = super::resolve::resolve_ref(&folded, reference, ty, fact_kind, false)?;
    let is_tracked = match &resolved {
        Resolved::Artifact { digest } => {
            let a = &folded.artifacts[digest];
            a.source_uri
                .as_ref()
                .map(|uri| {
                    folded
                        .facts
                        .values()
                        .any(|f| f.kind == FactKind::Track && &f.claim == uri)
                })
                .unwrap_or(false)
        }
        _ => false,
    };
    if json {
        let payload = match &resolved {
            Resolved::Topic { id } => {
                super::format::topic_json(&folded.topics[id], &folded, &contract)
            }
            Resolved::Belief { digest } => {
                super::format::belief_json(&folded.beliefs[digest], &folded, &contract, &resolver)
            }
            Resolved::Artifact { digest } => {
                let mut p = super::format::artifact_json(
                    &folded.artifacts[digest],
                    &folded,
                    contract.log(),
                    &contract,
                    &resolver,
                );
                if let Value::Object(map) = &mut p {
                    map.insert("tracked".to_string(), serde_json::Value::Bool(is_tracked));
                }
                p
            }
            Resolved::Fact { kind, claim_id } => {
                let fact = &folded.facts[&(*kind, claim_id.clone())];
                super::format::fact_json(fact, &folded, contract.log(), &contract, &resolver)
            }
        };
        println!("{}", dumps(&payload));
        return Ok(EXIT_OK);
    }
    match &resolved {
        Resolved::Topic { id } => println!(
            "{}",
            super::format::topic_text(&folded.topics[id], &folded, &contract, full)
        ),
        Resolved::Belief { digest } => println!(
            "{}",
            super::format::belief_text(
                &folded.beliefs[digest],
                &folded,
                contract.log(),
                &contract,
                &resolver,
                full
            )
        ),
        Resolved::Artifact { digest } => {
            println!(
                "{}",
                super::format::artifact_text(
                    &folded.artifacts[digest],
                    &folded,
                    contract.log(),
                    &contract,
                    &resolver,
                    full
                )
            );
            if is_tracked {
                println!("  tracked: yes");
            }
        }
        Resolved::Fact { kind, claim_id } => {
            let fact = &folded.facts[&(*kind, claim_id.clone())];
            println!(
                "{}",
                super::format::fact_text(fact, &folded, contract.log(), &contract, &resolver, full)
            );
        }
    }
    Ok(EXIT_OK)
}

pub fn cmd_links(
    root: Option<&str>,
    trunk: Option<&str>,
    reference: &str,
    ty: Option<&str>,
    json: bool,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let resolver = CrossResolver::load_best_effort();
    let resolved = super::resolve::resolve_ref(&folded, reference, ty, None, true)?;
    let anchor = match &resolved {
        Resolved::Topic { .. } => {
            return Err(CliError(
                "links works for a belief, artifact, or fact; use `view` for a topic".into(),
            ))
        }
        Resolved::Belief { digest } => digest.clone(),
        Resolved::Artifact { digest } => digest.clone(),
        Resolved::Fact { claim_id, .. } => claim_id.clone(),
    };
    let outgoing: Vec<&Link> = folded.links.iter().filter(|l| l.claim == anchor).collect();
    let incoming: Vec<&Link> = folded
        .links
        .iter()
        .filter(|l| l.target.is_local() && l.target.hash == anchor)
        .collect();
    if json {
        let payload = serde_json::json!({
            "seq": folded.seq, "ref": anchor,
            "type": match &resolved { Resolved::Fact{..} => "fact", Resolved::Belief{..} => "belief", Resolved::Artifact{..} => "artifact", _ => "" },
            "outgoing": outgoing.iter().map(|l| super::format::link_json(l, &folded, &contract, &resolver)).collect::<Vec<_>>(),
            "incoming": incoming.iter().map(|l| super::format::link_json(l, &folded, &contract, &resolver)).collect::<Vec<_>>(),
        });
        println!("{}", dumps(&payload));
        return Ok(EXIT_OK);
    }
    let label = match &resolved {
        Resolved::Fact { kind, .. } => kind.as_str().to_string(),
        Resolved::Belief { .. } => "belief".to_string(),
        _ => "artifact".to_string(),
    };
    let mut lines = vec![format!("links for {}  ({label})", short(&anchor, full))];
    lines.push(format!("  outgoing ({})", outgoing.len()));
    for link in &outgoing {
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
        let context = crate::cross::ResolveContext::Link {
            relation: link.relation,
            historical,
        };
        if link.target.is_local() {
            lines.push(format!(
                "    {:<12} -> {}  [{}]  seq {}  \"{}\"",
                link.relation.as_str(),
                short(&link.target.hash, full),
                super::format::link_target_label(&folded, link),
                link.seq,
                super::format::span_text(&contract, &resolver, &link.target, context, 120)
            ));
        } else {
            let res = resolver.resolve(&link.target, context);
            lines.push(format!(
                "    {:<12} -> {}:{}  [{}]  seq {}  \"{}\"",
                link.relation.as_str(),
                link.target.trunk.as_deref().unwrap_or(""),
                short(&link.target.hash, full),
                res.status.as_str(),
                link.seq,
                super::format::span_text(&contract, &resolver, &link.target, context, 120)
            ));
        }
    }
    lines.push(format!("  incoming ({})", incoming.len()));
    for link in &incoming {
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
        let context = crate::cross::ResolveContext::Link {
            relation: link.relation,
            historical,
        };
        lines.push(format!(
            "    {:<12} <- {}  seq {}  \"{}\"",
            link.relation.as_str(),
            short(&link.claim, full),
            link.seq,
            super::format::span_text(&contract, &resolver, &link.target, context, 120)
        ));
    }
    println!("{}", lines.join("\n"));
    Ok(EXIT_OK)
}

pub fn cmd_show(
    root: Option<&str>,
    trunk: Option<&str>,
    digest: Option<&str>,
    uri: Option<&str>,
    out: Option<&str>,
) -> Result<i32, CliError> {
    if digest.is_some() == uri.is_some() {
        return Err(CliError(
            "give exactly one of a digest/span or --uri".into(),
        ));
    }
    let contract = open(&store_root(root, trunk)?);
    let data = if let Some(uri) = uri {
        let folded = contract.fold(None);
        let live = live_arrivals_by_uri(contract.log());
        let key = super::resolve::uri_key(&live, uri, true)?.ok_or_else(|| {
            CliError(format!(
                "no live artifact source matches {}",
                py_repr_str(uri)
            ))
        })?;
        let head = super::resolve::head_digest(&folded, &live, &key)?;
        super::common::resolve_blob(&contract, &head)?
    } else {
        let spec = digest.unwrap();
        if spec.contains(':') {
            let folded = contract.fold(None);
            let span = span_from_spec(&contract, &folded, spec)?;
            match contract.read_span(&span.hash, span.offset, span.length) {
                Some(data) => data,
                None => match contract.resolve(&span.hash) {
                    None => {
                        return Err(CliError(format!(
                            "no blob {} in the CAS",
                            short(&span.hash, false)
                        )))
                    }
                    Some(blob) => {
                        return Err(CliError(format!(
                            "span out of range: offset={}, length={}, blob size={}",
                            span.offset,
                            span.length,
                            blob.len()
                        )))
                    }
                },
            }
        } else if spec.len() == 64 && spec.bytes().all(|b| b.is_ascii_hexdigit()) {
            super::common::resolve_blob(&contract, spec)?
        } else {
            let folded = contract.fold(None);
            let digest = resolve_blob_digest(&folded, spec)?;
            super::common::resolve_blob(&contract, &digest)?
        }
    };
    if let Some(out) = out {
        super::common::write_restored(out, &data)?;
        println!("wrote {} bytes to {out}", data.len());
    } else {
        use std::io::Write;
        std::io::stdout()
            .write_all(&data)
            .map_err(|e| CliError(e.to_string()))?;
    }
    Ok(EXIT_OK)
}

pub fn cmd_diff(
    root: Option<&str>,
    trunk: Option<&str>,
    a: &str,
    b: &str,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let left = super::common::resolve_blob(&contract, a)?;
    let right = super::common::resolve_blob(&contract, b)?;
    let left_text = String::from_utf8(left)
        .map_err(|_| CliError("one or both blobs are not UTF-8 text; diff not available".into()))?;
    let right_text = String::from_utf8(right)
        .map_err(|_| CliError("one or both blobs are not UTF-8 text; diff not available".into()))?;
    let lines = unified_diff(&left_text, &right_text, &short(a, false), &short(b, false));
    if lines.is_empty() {
        println!("no differences");
    } else {
        for line in lines {
            println!("{line}");
        }
    }
    Ok(EXIT_OK)
}

pub fn cmd_history(
    root: Option<&str>,
    trunk: Option<&str>,
    uri: &str,
    full: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let mut arrivals: Vec<(String, bonsai_substrate::log::Event)> = Vec::new();
    for event in contract.log().events() {
        if event.event_type == EventType::ArtifactArrived {
            if let Some(u) = event.payload.get("source_uri").and_then(Value::as_str) {
                arrivals.push((u.to_string(), event));
            }
        }
    }
    let mut candidates: Vec<String> = arrivals.iter().map(|(u, _)| u.clone()).collect();
    candidates.sort();
    candidates.dedup();
    let mut target = uri.to_string();
    if !candidates.contains(&target) {
        let suffix_matches: Vec<&String> = candidates
            .iter()
            .filter(|u| u.ends_with(&format!("/{target}")))
            .collect();
        if suffix_matches.len() == 1 {
            target = suffix_matches[0].clone();
        } else if suffix_matches.len() > 1 {
            eprintln!(
                "{} sources match {}:",
                suffix_matches.len(),
                py_repr_str(uri)
            );
            for u in &suffix_matches {
                eprintln!("  {u}");
            }
            return Ok(EXIT_USAGE);
        } else {
            return Err(CliError(format!(
                "no recorded source matches {}",
                py_repr_str(uri)
            )));
        }
    }
    let mut versions: Vec<(u64, String, String, Option<i64>)> = arrivals
        .iter()
        .filter(|(u, _)| u == &target)
        .map(|(_, e)| {
            (
                e.seq,
                e.created_at.clone(),
                e.payload["sha256"].as_str().unwrap_or("").to_string(),
                e.payload.get("size").and_then(Value::as_i64),
            )
        })
        .collect();
    versions.sort_by(|a, b| b.cmp(a));
    println!("{target}  ({} versions)", versions.len());
    for (seq, created_at, digest, size) in versions {
        let size_text = size
            .map(|s| format!("{s} B"))
            .unwrap_or_else(|| "-".to_string());
        println!(
            "  seq {seq:<5} {created_at}  {size_text:>9}  {}",
            short(&digest, full)
        );
    }
    Ok(EXIT_OK)
}

pub fn cmd_tracked(
    root: Option<&str>,
    trunk: Option<&str>,
    stale: bool,
    deep: bool,
    json: bool,
) -> Result<i32, CliError> {
    let contract = open(&store_root(root, trunk)?);
    let folded = contract.fold(None);
    let tracked: Vec<(&String, &bonsai_projection::fold::Fact)> = folded
        .facts
        .iter()
        .filter(|((kind, _), _)| *kind == FactKind::Track)
        .map(|((_, _), fact)| (&fact.claim, fact))
        .collect();
    let live = live_arrivals_by_uri(contract.log());
    let registry = super::common::registry()?;
    let trunk_name = trunk
        .map(str::to_string)
        .or_else(|| std::env::var("BONSAI_TRUNK").ok())
        .or_else(|| registry.current.clone())
        .unwrap_or_default();
    let roots = registry.roots_for(&trunk_name);

    let mut uris: Vec<&String> = tracked.iter().map(|(uri, _)| *uri).collect();
    uris.sort();
    let mut rows: Vec<serde_json::Value> = Vec::new();
    for uri in uris {
        let mut row = serde_json::json!({"uri": uri, "state": Value::Null, "head": Value::Null, "path": Value::Null, "date": Value::Null});
        let arrivals = live.get(uri.as_str());
        if arrivals.is_none() {
            row["state"] = serde_json::json!("no-version");
            rows.push(row);
            continue;
        }
        let arrivals = arrivals.unwrap();
        if let Some(event) = contract.log().event_at(arrivals[arrivals.len() - 1].0) {
            row["date"] = serde_json::json!(&event.created_at[..event.created_at.len().min(10)]);
        }
        let head = match super::resolve::head_digest(&folded, &live, uri) {
            Ok(h) => h,
            Err(_) => {
                row["state"] = serde_json::json!("ambiguous");
                rows.push(row);
                continue;
            }
        };
        row["head"] = serde_json::json!(head);
        let path = bonsai_substrate::trunk::path_for_uri(uri, &roots);
        if path.is_none() {
            row["state"] = serde_json::json!("unresolvable");
            rows.push(row);
            continue;
        }
        let path = path.unwrap();
        row["path"] = serde_json::json!(path.display().to_string());
        if path.is_file() {
            let digest = bonsai_substrate::identity::sha256_hex(
                &std::fs::read(&path).map_err(|e| CliError(e.to_string()))?,
            );
            row["state"] = serde_json::json!(if digest == head { "current" } else { "behind" });
            rows.push(row);
            continue;
        }
        row["state"] = serde_json::json!("source-gone");
        if deep {
            let label = uri.split('/').next().unwrap_or("").to_string();
            if let Some(root) = roots.get(&label) {
                if let Some(moved) = find_digest(root, &head, &path) {
                    row["state"] = serde_json::json!("moved");
                    row["path"] = serde_json::json!(moved.display().to_string());
                }
            }
        }
        rows.push(row);
    }
    let selected: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|r| !stale || r["state"].as_str() != Some("current"))
        .collect();
    if json {
        println!("{}", dumps(&serde_json::json!({"tracked": selected})));
        return Ok(EXIT_OK);
    }
    if tracked.is_empty() {
        println!("no tracked sources; mark one with `track <path>`");
        return Ok(EXIT_OK);
    }
    if selected.is_empty() {
        println!("all tracked sources are current");
        return Ok(EXIT_OK);
    }
    println!("tracked ({})", selected.len());
    for row in &selected {
        let head = row["head"]
            .as_str()
            .map(|h| h[..h.len().min(12)].to_string())
            .unwrap_or_else(|| "-".to_string());
        let date = row["date"].as_str().unwrap_or("-");
        println!(
            "  {:<12} {:<40} {date}  {head}",
            row["state"].as_str().unwrap_or(""),
            row["uri"].as_str().unwrap_or("")
        );
        let state = row["state"].as_str().unwrap_or("");
        if state == "moved" {
            println!("      moved to {}", row["path"].as_str().unwrap_or(""));
            println!(
                "      re-bind: track {}",
                row["path"].as_str().unwrap_or("")
            );
            println!(
                "      then:    untrack {} --reason replaced",
                row["uri"].as_str().unwrap_or("")
            );
        } else if state == "source-gone" || state == "no-version" {
            println!(
                "      stop:    untrack {} --reason false",
                row["uri"].as_str().unwrap_or("")
            );
        }
    }
    Ok(EXIT_OK)
}

/// Find a file under ``root`` whose bytes hash to ``digest`` (the `moved` state).
fn find_digest(
    root: &std::path::Path,
    digest: &str,
    exclude: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if path.is_dir() {
                if !path.is_symlink() {
                    stack.push(path);
                }
            } else if path.is_file() && !path.is_symlink() {
                if path == *exclude {
                    continue;
                }
                if let Ok(data) = std::fs::read(&path) {
                    if bonsai_substrate::identity::sha256_hex(&data) == digest {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

/// `bonsai export`: render the read-only Obsidian mirror for a Trunk. The
/// output defaults to the Trunk registry's `mirror` entry; `--out` overrides.
pub fn cmd_export(root: Option<&str>, trunk: Option<&str>, out: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let registry = super::common::registry()?;
        let trunk_name = trunk
            .map(str::to_string)
            .or_else(|| std::env::var("BONSAI_TRUNK").ok())
            .or_else(|| registry.current.clone())
            .unwrap_or_default();
        let r = store_root(root, Some(&trunk_name))?;
        let dest = match out {
            Some(o) => PathBuf::from(super::common::expanduser(o)),
            None => registry
                .mirror_for(&trunk_name)
                .ok_or_else(|| CliError(format!(
                    "no mirror configured for {trunk_name:?}; add a \"mirror\" entry to the registry or pass --out"
                )))?,
        };
        let report = crate::ops::export(&r, &trunk_name, &dest)?;
        println!(
            "exported {}: {} written, {} unchanged, {} removed",
            dest.display(),
            report.written,
            report.unchanged,
            report.removed
        );
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            EXIT_USAGE
        }
    }
}
