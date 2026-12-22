//! The agent-facing write/read surface over the bonsai Contract.
//!
//! Every tool maps to a `Contract` method; nothing here re-implements the
//! substrate. Writes are server-stamped with `BONSAI_AUTHOR` (default `agent`)
//! and the gate decides — refusals are returned as tool results, never as
//! protocol errors, so the model can act on the reason.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bonsai::cross::{
    cross_trunk_report, foreign_refs_in_event, not_citable_error, CrossResolver, CrossStatus,
    Dangling, Resolution, ResolveContext,
};
use bonsai::error::short;
use bonsai::query::{
    approved_proposals, declined_proposals, embedded_event, embedded_payload, head_digest,
    live_arrivals_by_uri, proposals, resolve_item, resolve_ref, resolve_topic, Resolved,
};
use bonsai::{
    is_canonical_number, is_digest, membership_key, valid_name, ActivityOpts, AppendResult,
    Contract, ContractFold, SearchHit, Span, TrunkRegistry,
};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::schemars;
use rmcp::{tool, tool_router};
use serde::Deserialize;
use serde_json::{json, Value};

// ---------------------------------------------------------------- params

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SearchParams {
    /// Free-text query; every token must match by default.
    query: String,
    /// Restrict to record kinds: belief, artifact, fact, topic.
    #[serde(rename = "in")]
    only: Option<Vec<String>>,
    /// Restrict artifact hits to these kinds: source, note, decision, schema.
    kind: Option<Vec<String>>,
    /// Restrict by provenance origin: human, agent, co-authored, system.
    origin: Option<Vec<String>>,
    /// Only approved (true) / unapproved (false) writes.
    approved: Option<bool>,
    /// Include both current and superseded versions (default: current only).
    /// Facts and topics have no currency concept and are always kept.
    all: Option<bool>,
    /// Return only superseded versions (default: current only).
    /// Facts and topics have no currency concept and are always kept.
    superseded: Option<bool>,
    /// "terms" (default, all tokens) or "phrase" (literal substring).
    #[serde(rename = "match")]
    match_: Option<String>,
    /// Match any token instead of all.
    any: Option<bool>,
    case_sensitive: Option<bool>,
    /// Max hits across the result set.
    limit: Option<i64>,
    /// A Trunk name, or "all" to search every Trunk (hits tagged with `trunk`).
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct RecallParams {
    query: String,
    #[serde(rename = "in")]
    only: Option<Vec<String>>,
    kind: Option<Vec<String>>,
    /// Require all query terms (default: any term contributes).
    require_all: Option<bool>,
    /// Include both current and superseded versions (default: current only).
    /// Facts and topics have no currency concept and are always kept.
    all: Option<bool>,
    /// Return only superseded versions (default: current only).
    /// Facts and topics have no currency concept and are always kept.
    superseded: Option<bool>,
    limit: Option<i64>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct FoldParams {
    /// Fold the log prefix up to this seq (default: the whole log).
    seq: Option<u64>,
    /// Return the full projection (can be large); default is a compact summary.
    full: Option<bool>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ShowParams {
    /// Digest (sha256 hex), source URI, or unique digest prefix to read back
    /// from the CAS.
    digest: String,
    /// Max bytes of text to return (default 65536; negative = unlimited).
    max_bytes: Option<i64>,
    /// Span offset in bytes; with offset/length set, show reads the span.
    offset: Option<i64>,
    /// Span length in bytes (defaults to the rest of the blob).
    length: Option<i64>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ViewParams {
    /// A digest, source URI, claim id, or topic id/name to resolve.
    reference: String,
    /// Optional type hint: artifact, belief, fact, topic.
    kind_hint: Option<String>,
    /// Optional fact-kind hint when resolving a fact.
    fact_kind: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct LinksParams {
    /// A digest, source URI, claim id, or topic name to anchor on.
    reference: String,
    /// Optional type hint: artifact, belief, fact, topic.
    kind_hint: Option<String>,
    /// A Trunk name (default: BONSAI_TRUNK).
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct HistoryParams {
    /// An artifact source URI, or a unique path suffix (e.g. a filename).
    uri: String,
    /// A Trunk name (default: BONSAI_TRUNK).
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct VerifyParams {
    /// A Trunk name (default: BONSAI_TRUNK).
    trunk: Option<String>,
    /// Also verify every cited foreign Trunk read-only (chain + blobs + cited
    /// spans), adding a `cross_trunk` report field.
    cross_trunk: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct StaleEvidenceParams {
    /// A Trunk name (default: BONSAI_TRUNK).
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct QueueParams {
    /// Filter by proposed event type, e.g. belief-added, artifact-arrived.
    #[serde(rename = "type")]
    type_: Option<String>,
    limit: Option<i64>,
    /// Include already-approved proposals.
    all: Option<bool>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TopicParams {
    /// Opaque topic id (or an existing name to resolve).
    id: String,
    /// Optional display name to register for the topic.
    name: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ArriveParams {
    /// UTF-8 document content (a note, decision, source excerpt, or schema).
    content: String,
    /// Kind: source, note, decision, schema. `schema` = guidance on how best to
    /// conceive of and interact with a topic, Trunk, or group of topics: keep to
    /// Purpose / Boundary / Shape / Traps / How-to-act, and describe shape, not
    /// census.
    kind: Option<String>,
    /// Stable source URI (e.g. "vault/bonsai/foo.md").
    source_uri: Option<String>,
    mime: Option<String>,
    /// Content digest of the version this supersedes (not an event hash).
    supersedes: Option<String>,
    /// Do not auto-supersede a prior live artifact with the same source_uri.
    no_supersede: Option<bool>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BelieveParams {
    /// The falsifiable prose claim.
    text: String,
    /// Content digest of the belief this supersedes (not an event hash).
    supersedes: Option<String>,
    /// Event hash of a refuted belief this rescinds.
    rescinds: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct FactParams {
    /// The fact's claim key (e.g. "platform.impl").
    claim: String,
    /// Fact kind: value, choice, or name. Membership facts come from `file`;
    /// track facts are written by the watcher (system actor).
    kind: String,
    /// The value as a string; JSON scalars are parsed (true, 3, "x"), else literal.
    value: String,
    /// Required for `choice`.
    reason: Option<String>,
    /// Evidence refs, each "[TRUNK:]HASH[:OFFSET[:LENGTH]]". A Trunk prefix
    /// cites content in that registered Trunk (validated resolved/current and
    /// sensitivity-gated); a same-store prefix canonicalizes to a local pointer.
    cites: Option<Vec<String>>,
    /// Permit citing a target marked sensitive in a cited Trunk. Refused for
    /// the stamped `agent` author.
    allow_sensitive: Option<bool>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct FileParams {
    /// Topic id or name to file under.
    topic: String,
    /// Item to file: an artifact digest, belief, or fact reference.
    item: String,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct CiteParams {
    /// The claim id (belief/artifact/fact) being grounded.
    claim: String,
    /// The evidence: an artifact digest, or an exact source URI resolved to
    /// the current head (a fork is an error listing the heads). Resolved in
    /// `target_trunk` when given, otherwise in the citing Trunk.
    target: String,
    /// Cite evidence in another registered Trunk: `target` is resolved to a
    /// digest/head there and spans are read from its CAS. A target resolving
    /// to the citing Trunk's own store canonicalizes to a local pointer.
    target_trunk: Option<String>,
    offset: Option<i64>,
    length: Option<i64>,
    /// "supports" (default) or "contradicts".
    relation: Option<String>,
    /// Cite a superseded version deliberately — the "a claim about an old
    /// version" pattern (D63). Requires `reason_text`; the gate refuses a
    /// non-historical cite of a superseded version.
    historical: Option<bool>,
    /// Why a historical cite is legitimate (recorded as the link's reasonText).
    reason_text: Option<String>,
    /// Permit citing a target marked sensitive in a cited Trunk. Refused for
    /// the stamped `agent` author.
    allow_sensitive: Option<bool>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct EdgeParams {
    /// Source topic id or name.
    from: String,
    /// Target topic id or name.
    to: String,
    /// "subtopic" (default) or "see-also".
    relation: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct WithdrawParams {
    /// Event hash (or a live artifact/belief digest) to withdraw.
    target: String,
    /// "replaced" or "false".
    reason: String,
    reason_text: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct PreflightParams {
    /// The write tool to check: arrive, believe, cite, edge, fact, file, topic,
    /// withdraw.
    tool: String,
    /// The tool's arguments (the same object that tool takes, minus `trunk`).
    args: Value,
    /// A Trunk name (default: BONSAI_TRUNK).
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SchemaParams {
    /// Topic id or name to read the schema for; defaults to the store root `_root`.
    topic: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct CheckParams {
    /// Optional topic id or name to scope the audit to one topic's schema state.
    topic: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct OrientParams {
    /// Optional topic id or name to scope schema + check to one topic.
    topic: Option<String>,
    trunk: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct RecentActivityParams {
    /// A Trunk name, or "all" (default) to span every Trunk.
    trunk: Option<String>,
    /// Window start: "7d"/"24h"/"30m", "today", "yesterday", or an ISO date/datetime.
    since: Option<String>,
    /// Filter by type: artifact, topic, belief, fact, edge, link, or relation
    /// (edges + links + membership/track/name facts). Default: content only
    /// (artifacts, topics, beliefs, value/choice facts).
    types: Option<Vec<String>>,
    /// Filter events by author (e.g. human, agent).
    author: Option<String>,
    /// Max items after collapse (default 50, max 200).
    limit: Option<i64>,
}

// ---------------------------------------------------------------- helpers

// ---------------------------------------------------------------- helpers

/// A write event built but not yet appended — exactly what the matching tool
/// sends to the gate, so `preflight` and the write tools cannot drift.
struct Prepared {
    event: Value,
    /// Extra result fields the tool surfaces on success (e.g. the digest).
    extra: Option<Value>,
    /// Whether the MCP schema gate guards this write.
    schema_gated: bool,
}

fn ok(v: Value) -> String {
    serde_json::to_string(&json!({ "ok": true, "result": v })).unwrap()
}

fn err(msg: impl Into<String>) -> String {
    serde_json::to_string(&json!({ "ok": false, "error": msg.into() })).unwrap()
}

/// Resolve an artifact digest to its live heads, walking the supersedes chain.
/// Mirrors `bonsai-projection::fold::artifact_heads` over the fold's public
/// `superseded_by` map (the MCP depends only on the facade).
fn artifact_heads(folded: &ContractFold, digest: &str) -> Vec<String> {
    let mut reachable: HashSet<String> = HashSet::new();
    reachable.insert(digest.to_string());
    let mut frontier = vec![digest.to_string()];
    while let Some(node) = frontier.pop() {
        for successor in folded.superseded_by.get(&node).cloned().unwrap_or_default() {
            if reachable.insert(successor.clone()) {
                frontier.push(successor);
            }
        }
    }
    let mut heads: Vec<String> = reachable
        .iter()
        .filter(|node| !folded.superseded_by.contains_key(*node))
        .cloned()
        .collect();
    heads.sort();
    if heads.is_empty() {
        let mut all: Vec<String> = reachable.into_iter().collect();
        all.sort();
        all
    } else {
        heads
    }
}

/// The items filed under a topic, resolved to current heads — the read the CLI
/// gets from `view <topic>`. Artifacts whose filed digest was superseded surface
/// at their head; unresolved ids are reported rather than dropped.
fn topic_members(folded: &ContractFold, topic_id: &str) -> Value {
    let mut artifacts: Vec<Value> = Vec::new();
    let mut beliefs: Vec<Value> = Vec::new();
    let mut facts: Vec<Value> = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut seen_artifacts: HashSet<String> = HashSet::new();
    let mut seen_beliefs: HashSet<String> = HashSet::new();

    let mut items: Vec<String> = folded
        .membership
        .get(topic_id)
        .map(|s| s.iter().cloned().collect())
        .unwrap_or_default();
    items.sort();

    for item in items {
        if folded.artifacts.contains_key(&item) {
            for head in artifact_heads(folded, &item) {
                if !seen_artifacts.insert(head.clone()) {
                    continue; // two filed versions resolving to the same head
                }
                if let Some(a) = folded.artifacts.get(&head) {
                    artifacts.push(json!({
                        "digest": a.digest.clone(),
                        "kind": a.kind.map(|k| k.as_str()),
                        "source_uri": a.source_uri.clone(),
                        "mime": a.mime.clone(),
                        "current": a.current,
                    }));
                }
            }
        } else if folded.beliefs.contains_key(&item) {
            if !seen_beliefs.insert(item.clone()) {
                continue;
            }
            if let Some(b) = folded.beliefs.get(&item) {
                beliefs.push(json!({
                    "digest": b.digest.clone(),
                    "standing": b.standing.clone(),
                    "current": b.current,
                }));
            }
        } else {
            let matched: Vec<Value> = folded
                .facts
                .values()
                .filter(|f| f.claim_id == item)
                .map(|f| {
                    json!({
                        "kind": f.kind.as_str(),
                        "claim_id": f.claim_id,
                        "claim": f.claim,
                        "value": f.value,
                    })
                })
                .collect();
            if matched.is_empty() {
                unresolved.push(item);
            } else {
                facts.extend(matched);
            }
        }
    }

    let counts = json!({
        "artifacts": artifacts.len(),
        "beliefs": beliefs.len(),
        "facts": facts.len(),
        "unresolved": unresolved.len(),
    });
    json!({
        "artifacts": artifacts,
        "beliefs": beliefs,
        "facts": facts,
        "unresolved": unresolved,
        "counts": counts,
    })
}

fn hit_json(h: &SearchHit) -> Value {
    let h = h.clone();
    json!({
        "type": h.r#type,
        "seq": h.seq,
        "matched_field": h.matched_field,
        "snippet": h.snippet,
        "digest": h.digest,
        "claim": h.claim,
        "claim_id": h.claim_id,
        "topic_id": h.topic_id,
        "standing": h.standing,
        "value": h.value,
        "name": h.name,
        "source_uri": h.source_uri,
        "kind": h.kind,
        "sensitivity": h.sensitivity,
        "origin": h.origin,
        "authority": h.authority,
        "approved_by": h.approved_by,
        "current": h.current,
    })
}

/// The currency of a hit's head, when the record has a version concept.
fn hit_current(folded: &ContractFold, h: &SearchHit) -> Option<bool> {
    match (h.r#type, h.digest.as_deref()) {
        ("artifact", Some(d)) => folded.artifacts.get(d).map(|a| a.current),
        ("belief", Some(d)) => folded.beliefs.get(d).map(|b| b.current),
        _ => None,
    }
}

fn parse_scalar(text: &str) -> Value {
    let trimmed = text.trim();
    if matches!(trimmed, "NaN" | "Infinity" | "-Infinity") {
        return Value::String(text.to_string());
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Number(n)) if !is_canonical_number(&n) => Value::String(text.to_string()),
        Ok(v @ (Value::Null | Value::Bool(_) | Value::String(_) | Value::Number(_))) => v,
        _ => Value::String(text.to_string()),
    }
}

/// Truncate to at most `cap` bytes without splitting a UTF-8 character.
fn truncate_utf8(s: &str, cap: usize) -> &str {
    if s.len() <= cap {
        return s;
    }
    let mut end = cap.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[derive(Debug, Clone)]
struct CiteSpec {
    trunk: Option<String>,
    hash: String,
    offset: i64,
    length: Option<i64>,
}

/// Parse `[TRUNK:]HASH[:OFFSET[:LENGTH]]` (mirrors the CLI parser, with the
/// tool's `bad cite` diagnostics). A 64-hex digest never contains `:`, so a
/// non-digest leading segment before a digest is the Trunk prefix. Malformed
/// specs without a Trunk prefix keep the legacy local-pointer diagnostics.
fn parse_cite_spec(spec: &str) -> Result<CiteSpec, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    let first = parts.first().copied().unwrap_or("");
    let (trunk, hash, offset_raw, length_raw) = if is_digest(first) {
        if parts.len() > 3 {
            return Err(format!(
                "bad cite {spec:?} (expected HASH[:OFFSET[:LENGTH]])"
            ));
        }
        (None, first, parts.get(1).copied(), parts.get(2).copied())
    } else if parts.len() >= 2 && is_digest(parts[1]) {
        let name = parts[0];
        if !valid_name(name) {
            return Err(format!(
                "bad cite {spec:?} (invalid Trunk name {name:?}; expected TRUNK:HASH[:OFFSET[:LENGTH]])"
            ));
        }
        if parts.len() > 4 {
            return Err(format!(
                "bad cite {spec:?} (expected TRUNK:HASH[:OFFSET[:LENGTH]])"
            ));
        }
        (
            Some(name.to_string()),
            parts[1],
            parts.get(2).copied(),
            parts.get(3).copied(),
        )
    } else if parts.len() >= 2 && valid_name(first) && parts[1].trim().parse::<i64>().is_err() {
        return Err(format!(
            "bad cite {spec:?} (HASH must be a 64-character lowercase hex digest; expected TRUNK:HASH[:OFFSET[:LENGTH]])"
        ));
    } else {
        if parts.len() > 3 {
            return Err(format!(
                "bad cite {spec:?} (expected HASH[:OFFSET[:LENGTH]])"
            ));
        }
        (None, first, parts.get(1).copied(), parts.get(2).copied())
    };
    let offset = if let Some(raw) = offset_raw {
        if raw.is_empty() {
            0
        } else {
            raw.trim()
                .parse::<i64>()
                .map_err(|_| format!("bad cite {spec:?} (offsets must be integers)"))?
        }
    } else {
        0
    };
    let length = if let Some(raw) = length_raw {
        if raw.is_empty() {
            None
        } else {
            Some(
                raw.trim()
                    .parse::<i64>()
                    .map_err(|_| format!("bad cite {spec:?} (offsets must be integers)"))?,
            )
        }
    } else {
        None
    };
    Ok(CiteSpec {
        trunk,
        hash: hash.to_string(),
        offset,
        length,
    })
}

fn cite_spec(c: &Contract, spec: &str) -> Result<Value, String> {
    let parsed = parse_cite_spec(spec)?;
    let length = match parsed.length {
        Some(l) => l,
        None => {
            c.blob_size(&parsed.hash)
                .ok_or_else(|| format!("no blob {} in the CAS", parsed.hash))? as i64
                - parsed.offset
        }
    };
    Ok(json!({ "hash": parsed.hash, "offset": parsed.offset, "length": length }))
}

fn dangling_error(trunk: &str, dangling: &Dangling) -> String {
    format!(
        "Trunk {:?}: dangling: {} ({})",
        trunk,
        dangling.reason.as_str(),
        dangling.detail
    )
}

fn target_dead_span_error(trunk: &str, hash: &str) -> String {
    format!(
        "cross-Trunk target {} in Trunk {:?} is target-dead: span out of bounds",
        short(hash, false),
        trunk
    )
}

fn resolution_error(trunk: &str, res: &Resolution) -> String {
    let short_hash = short(&res.hash, false);
    match res.status {
        CrossStatus::Dangling => format!(
            "Trunk {:?}: dangling: {} ({})",
            trunk,
            res.dangling
                .map(|r| r.as_str())
                .unwrap_or("access-denied"),
            res.detail.as_deref().unwrap_or("")
        ),
        CrossStatus::DriftedStale => format!(
            "cross-Trunk target {short_hash} in Trunk {:?} is drifted-stale: target is not current; re-cite a current head or pass historical + reason_text for a link",
            trunk
        ),
        CrossStatus::TargetDead => format!(
            "cross-Trunk target {short_hash} in Trunk {:?} is target-dead: {}",
            trunk,
            res.detail.as_deref().unwrap_or("target is not usable")
        ),
        CrossStatus::Resolved => String::new(),
    }
}

fn sensitivity_error(trunk: &str, res: &Resolution) -> String {
    format!(
        "cross-Trunk target {} in Trunk {:?} is marked sensitive; pass allow_sensitive: true on cite or fact to override",
        short(&res.hash, false),
        trunk
    )
}

/// Validate every foreign pointer in a prepared event against the resolver:
/// it must be `resolved` and not marked sensitive unless `allow_sensitive`.
/// An agent author may never pass `allow_sensitive`.
fn validate_foreign_event(
    event: &Value,
    resolver: &CrossResolver,
    author: &str,
    allow_sensitive: bool,
) -> Result<(), String> {
    if allow_sensitive && author == "agent" {
        return Err("an agent may never pass allow_sensitive".to_string());
    }
    for (trunk, span, context) in foreign_refs_in_event(event) {
        // The citable flag is read from the canonical target: `is_citable`
        // resolves aliases, and a `citable` entry under an alias key name is
        // never consulted. Name the canonical target in the refusal.
        if !resolver.is_citable(&trunk) {
            let canonical = resolver.canonical_trunk(&trunk);
            return Err(not_citable_error(&canonical));
        }
        let res = resolver.resolve(&span, context);
        if !res.status.is_resolved() {
            return Err(resolution_error(&trunk, &res));
        }
        if res.is_marked_sensitive() && !allow_sensitive {
            return Err(sensitivity_error(&trunk, &res));
        }
    }
    Ok(())
}

/// Resolve a cite target: a 64-hex digest as-is, or an exact source URI to the
/// current head. Fork → error listing the heads; no filename-suffix matching,
/// so an agent cannot silently cite the wrong note that shares a suffix.
fn resolve_cite_target(c: &mut Contract, spec: &str) -> Result<String, String> {
    // Digests are lowercase 64-hex; anything else is treated as a source URI.
    if spec.len() == 64
        && spec
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Ok(spec.to_string());
    }
    let folded = c.fold(None);
    let live = live_arrivals_by_uri(c.log());
    if !live.contains_key(spec) {
        let shown = if spec.chars().count() > 80 {
            format!("{}…", spec.chars().take(80).collect::<String>())
        } else {
            spec.to_string()
        };
        return Err(format!(
            "cite target must be a lowercase artifact digest or an exact source URI (no suffix matching); no live artifact matches {shown:?}"
        ));
    }
    head_digest(&folded, &live, spec).map_err(|e| e.to_string())
}

fn resolve_withdraw_target(c: &Contract, spec: &str) -> Result<String, String> {
    if c.log().get_by_hash(spec).is_some() {
        return Ok(spec.to_string());
    }
    let folded = c.fold(None);
    if let Some(a) = folded.artifacts.get(spec) {
        return c
            .log()
            .event_at(a.seq)
            .map(|e| e.hash)
            .ok_or_else(|| format!("the live event for {spec} is missing from the log"));
    }
    if let Some(b) = folded.beliefs.get(spec) {
        return c
            .log()
            .event_at(b.seq)
            .map(|e| e.hash)
            .ok_or_else(|| format!("the live event for {spec} is missing from the log"));
    }
    Err(format!(
        "no event or live artifact/belief matches {spec} (pass an event hash)"
    ))
}

/// Append an event and render the outcome. `extra` fields merge into the
/// accept result (e.g. the stored digest). A gate refusal is a *successful*
/// tool call carrying the reason, not a protocol error.
fn append_json(c: &mut Contract, event: &Value, author: &str, extra: Option<Value>) -> String {
    let mut v = match c.append(event, author) {
        AppendResult::Accept(a) => {
            json!({ "accepted": true, "seq": a.event.seq, "hash": a.event.hash })
        }
        AppendResult::Reject(r) => json!({
            "accepted": false,
            "rejected": true,
            "reason": r.reason.as_str(),
            "detail": r.detail,
            "proposal": r.proposal,
        }),
    };
    if let (Some(Value::Object(extra_map)), Value::Object(map)) = (extra, &mut v) {
        for (k, val) in extra_map {
            map.insert(k, val);
        }
    }
    ok(v)
}

/// Resolve the governing schema for a scope to a JSON value. `topic` of None
/// means the store root `_root`; a topic name/id resolves via `resolve_topic`.
fn schema_value(c: &mut Contract, topic: Option<&str>) -> Result<Value, String> {
    let folded = c.fold(None);
    let topic_id = match topic {
        Some(t) => resolve_topic(&folded, t).map_err(|e| e.to_string())?,
        None => "_root".to_string(),
    };
    let name = folded.topics.get(&topic_id).and_then(|t| t.name.clone());
    let topic_exists = folded.topics.contains_key(&topic_id);
    match c.effective_schema(&topic_id) {
        Err(amb) => Ok(json!({
            "status": "ambiguous",
            "topic_id": amb.topic_id,
            "heads": amb.heads,
        })),
        Ok(None) => Ok(json!({
            "status": "missing",
            "topic_id": topic_id,
            "name": name,
            "topic_exists": topic_exists,
        })),
        Ok(Some(effective)) => {
            let filing = effective.filing;
            let scope = effective.scope;
            let own = scope == topic_id;
            let scope_name = folded.topics.get(&scope).and_then(|t| t.name.clone());
            let head = filing.head.clone();
            let source_uri = folded
                .artifacts
                .get(&filing.head)
                .and_then(|a| a.source_uri.clone());
            let Some(bytes) = c.resolve(&filing.head) else {
                return Err(format!(
                    "schema head {} is missing from the CAS",
                    filing.head
                ));
            };
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let shown = truncate_utf8(&text, 65536);
            Ok(json!({
                "status": "ok",
                "topic_id": topic_id,
                "name": name,
                "scope": scope,
                "scope_name": scope_name,
                "own": own,
                "head": head,
                "source_uri": source_uri,
                "size": text.len(),
                "truncated": shown.len() < text.len(),
                "text": shown,
            }))
        }
    }
}

/// The schema-convention audit as a JSON value; `topic` of None is store-wide.
fn check_value(c: &mut Contract, topic: Option<&str>) -> Result<Value, String> {
    let findings = match topic {
        Some(t) => {
            let folded = c.fold(None);
            let id = resolve_topic(&folded, t).map_err(|e| e.to_string())?;
            c.check_topic(&id)
        }
        None => c.check(),
    };
    let rows: Vec<Value> = findings
        .iter()
        .map(|v| {
            json!({
                "code": v.code,
                "severity": v.severity,
                "subject": v.subject,
                "message": v.message,
            })
        })
        .collect();
    Ok(json!({ "findings": rows }))
}

/// The first paragraph under a schema's `## Purpose` heading, on one line.
fn purpose_excerpt(text: &str) -> Option<String> {
    let mut in_purpose = false;
    let mut buf: Vec<&str> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t == "## Purpose" {
            in_purpose = true;
            continue;
        }
        if !in_purpose {
            continue;
        }
        if t.starts_with("## ") {
            break;
        }
        if !t.is_empty() {
            buf.push(t);
        }
    }
    if buf.is_empty() {
        None
    } else {
        Some(buf.join(" "))
    }
}

// ---------------------------------------------------------------- server

/// Canonical Trunk name + registered store path.
type ContractKey = (String, PathBuf);

#[derive(Clone)]
pub struct BonsaiServer {
    author: String,
    /// One lock per Trunk (keyed by canonical name and store path): different
    /// Trunks never serialize against each other, and a panic in one Trunk's
    /// handler poisons only that Trunk. Keying by path lets a long-lived server
    /// follow an alias repointed to another store instead of reusing a stale
    /// `Contract` for the old path.
    contracts: Arc<Mutex<HashMap<ContractKey, Arc<Mutex<Contract>>>>>,
    /// Session-scoped schema acknowledgments (v1 schema gate): canonical
    /// Trunk name + store path -> the `_root` schema head digest the caller has
    /// seen via `schema`/`orient`. In-process by design: a server restart clears
    /// acks, so the first write after one refuses until the Trunk is
    /// re-oriented — which is the point. The path keeps a repointed alias from
    /// reusing an ack from a different store.
    schema_acks: Arc<Mutex<HashMap<ContractKey, String>>>,
}

impl BonsaiServer {
    pub fn from_env() -> Result<Self, String> {
        // Load once to fail fast, but do not cache: Trunks are planted and
        // chopped on disk, so every call re-reads the registry via `registry()`.
        TrunkRegistry::load(None).map_err(|e| format!("cannot load the Trunk registry: {e}"))?;
        let author = std::env::var("BONSAI_AUTHOR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "agent".to_string());
        Ok(BonsaiServer {
            author,
            contracts: Arc::new(Mutex::new(HashMap::new())),
            schema_acks: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    fn registry(&self) -> Result<TrunkRegistry, String> {
        TrunkRegistry::load(None).map_err(|e| format!("cannot load the Trunk registry: {e}"))
    }

    fn all_trunk_names(&self) -> Vec<String> {
        self.registry()
            .map(|r| r.trunks.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn is_all(trunk: Option<&str>) -> bool {
        matches!(trunk, Some("all") | Some("*"))
    }

    fn trunk_name(&self, trunk: Option<&str>) -> Result<String, String> {
        let registry = self.registry()?;
        let name = trunk
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("BONSAI_TRUNK").ok().filter(|s| !s.is_empty()))
            .or_else(|| registry.current.clone())
            .ok_or_else(|| "no trunk given; pass `trunk` or set BONSAI_TRUNK".to_string())?;
        let canonical = registry.resolve_name(&name);
        if !registry.trunks.contains_key(canonical) {
            return Err(if canonical != name {
                format!(
                    "no Trunk named {name:?} (alias -> {canonical:?}); run `bonsai climb` to list them"
                )
            } else {
                format!("no Trunk named {name:?}; run `bonsai climb` to list them")
            });
        }
        // Keep the requested name for output fields; lookups use
        // `get_resolved`, which follows the alias to the canonical store.
        Ok(name)
    }

    /// The registered store path of a Trunk (used for self-Trunk
    /// canonicalization comparisons; no store is opened or created).
    fn citing_root(&self, name: &str) -> Result<PathBuf, String> {
        self.registry()?
            .get_resolved(name)
            .cloned()
            .ok_or_else(|| format!("no Trunk named {name:?}; run `bonsai climb` to list them"))
    }

    /// Resolve a requested (possibly alias) Trunk name to its canonical name
    /// and registered store path.
    fn resolve_target(&self, name: &str) -> Result<(String, PathBuf), String> {
        let registry = self.registry()?;
        let canonical = registry.resolve_name(name).to_string();
        let path = registry.get(&canonical).cloned().ok_or_else(|| {
            if canonical != name {
                format!(
                    "no Trunk named {name:?} (alias -> {canonical:?}); run `bonsai climb` to list them"
                )
            } else {
                format!("no Trunk named {name:?}; run `bonsai climb` to list them")
            }
        })?;
        Ok((canonical, path))
    }

    fn with_contract<T>(
        &self,
        trunk: Option<&str>,
        f: impl FnOnce(&mut Contract) -> T,
    ) -> Result<T, String> {
        let name = self.trunk_name(trunk)?;
        let (canonical, path) = self.resolve_target(&name)?;
        let key = (canonical, path.clone());
        // Fetch (or create) this Trunk's own lock, then drop the map lock so
        // different Trunks never serialize against each other.
        let contract = {
            let mut map = self
                .contracts
                .lock()
                .map_err(|_| "contract cache poisoned".to_string())?;
            // If a Trunk was repointed to a different store, drop its stale
            // cache entry so the next request reopens the new path.
            map.retain(|k, _| k.0 != key.0 || k.1 == key.1);
            map.entry(key)
                .or_insert_with(|| Arc::new(Mutex::new(Contract::open(&path))))
                .clone()
        };
        let mut guard = contract
            .lock()
            .map_err(|_| "contract lock poisoned".to_string())?;
        Ok(f(&mut guard))
    }

    /// Cross-Trunk orientation row: one Trunk's `_root` schema head + Purpose
    /// line, plus its agent policy.
    fn trunk_summary(&self, name: &str) -> Value {
        match self.with_contract(Some(name), |c| {
            let policy = c.policy().to_string();
            match c.effective_schema("_root") {
                Err(amb) => json!({
                    "trunk": name, "policy": policy, "status": "ambiguous", "heads": amb.heads,
                }),
                Ok(None) => json!({ "trunk": name, "policy": policy, "status": "missing" }),
                Ok(Some(effective)) => {
                    let purpose = c
                        .resolve(&effective.filing.head)
                        .map(|b| String::from_utf8_lossy(&b).into_owned())
                        .and_then(|t| purpose_excerpt(&t));
                    // Deliberately no ack here: a cross-Trunk row shows only
                    // the head and Purpose line, not the schema text — it is
                    // a map, not the schema. Only a single-Trunk read acks.
                    json!({
                        "trunk": name,
                        "policy": policy,
                        "status": "ok",
                        "head": effective.filing.head,
                        "purpose": purpose,
                    })
                }
            }
        }) {
            Ok(v) => v,
            Err(e) => json!({ "trunk": name, "status": "error", "error": e }),
        }
    }

    /// Record an ack of `name`'s current `_root` schema head. Keyed by the
    /// canonical Trunk name + store path so alias and canonical requests share
    /// one ack and a repointed alias cannot reuse an ack from another store.
    fn ack_schema(&self, name: &str, head: &str) {
        let Ok(key) = self.resolve_target(name) else {
            return;
        };
        if let Ok(mut acks) = self.schema_acks.lock() {
            acks.insert(key, head.to_string());
        }
    }

    /// Ack `name`'s `_root` schema when a read returned exactly that schema.
    /// A topic-scoped read acks too when its effective head *is* the `_root`
    /// head (own-or-inherited means the same text was shown); a topic with a
    /// schema of its own does not ack the store schema.
    fn ack_from_read(&self, name: &str, c: &mut Contract, returned_head: Option<&str>) {
        let Some(head) = returned_head else { return };
        let root_head = match c.effective_schema("_root") {
            Ok(Some(eff)) => eff.filing.head,
            _ => return,
        };
        if head == root_head {
            self.ack_schema(name, &root_head);
        }
    }

    /// v1 schema gate: agent writes to a Trunk whose `_root` schema exists
    /// require a current ack — the head digest recorded by a `schema`/`orient`
    /// read of that Trunk. Returns `Some((reason, detail))` to refuse.
    /// Exemptions live with the callers: human authors, schema-kind arrivals
    /// (an agent must be able to propose a store's first or superseding
    /// schema), and `withdraw` (corrective). A missing or ambiguous store
    /// schema does not gate — the convention audit flags those instead.
    fn schema_refusal(&self, name: &str, c: &mut Contract) -> Option<(String, String)> {
        if self.author != "agent" {
            return None;
        }
        let head = match c.effective_schema("_root") {
            Ok(Some(eff)) => eff.filing.head,
            _ => return None,
        };
        let key = self.resolve_target(name).ok();
        let acked = key.and_then(|key| {
            self.schema_acks
                .lock()
                .ok()
                .and_then(|acks| acks.get(&key).cloned())
        });
        match acked {
            Some(h) if h == head => None,
            Some(_) => Some((
                "schema-stale".to_string(),
                format!(
                    "the `_root` schema of Trunk {name:?} changed (head {head}); call `schema` or `orient` for this Trunk, then re-submit"
                ),
            )),
            None => Some((
                "schema-unread".to_string(),
                format!(
                    "read the `_root` schema of Trunk {name:?} before writing to it: call `schema` or `orient` for this Trunk, then re-submit"
                ),
            )),
        }
    }
}

/// A gate refusal, in the same shape as `append_json`'s `Reject`: nothing was
/// committed and nothing was queued, so there is no proposal hash.
fn refusal_json(reason: &str, detail: String) -> String {
    ok(json!({
        "accepted": false,
        "rejected": true,
        "reason": reason,
        "detail": detail,
        "proposal": Value::Null,
    }))
}

/// `believe` prose that is really key=value: a line `domain.aspect = value`
/// with a dotted, lowercase key. A strong signal the agent should use `fact`.
fn looks_like_key_value(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        let Some(eq) = line.find('=') else {
            return false;
        };
        let key = line[..eq].trim();
        let val = line[eq + 1..].trim();
        if key.is_empty() || val.is_empty() || val.starts_with('=') || val.starts_with('>') {
            return false;
        }
        // An identifier-shaped key: no spaces, and either a dotted
        // `domain.aspect` or a bare snake_case name (`num_ctx`, `presence_penalty`).
        let ident = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        };
        key.chars().all(|c| !c.is_whitespace() && c != ':')
            && (key.contains('.') || key.contains('_'))
            && key.split('.').all(ident)
    })
}

/// A valid `domain.aspect` fact claim: dot-separated, lowercase, hyphens within
/// a token (e.g. `n8n.db.backend`, `vidpipe.cut-min-gap`).
fn valid_fact_claim(claim: &str) -> bool {
    !claim.is_empty()
        && claim.contains('.')
        && claim.split('.').all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

/// Advisory representation hints (never a gate): a cheap kind-check that catches
/// the common misrepresentation before a write queues.
fn lint_hints(tool: &str, args: &Value) -> Vec<String> {
    let mut hints = Vec::new();
    match tool {
        "believe" => {
            if let Some(text) = args.get("text").and_then(Value::as_str) {
                if looks_like_key_value(text) {
                    hints.push(
                        "this reads as key=value prose — if it is keyed state, use `fact` (`value` for observed, `choice` for chosen) instead of `believe`"
                            .to_string(),
                    );
                }
            }
        }
        "fact" => {
            if let Some(claim) = args.get("claim").and_then(Value::as_str) {
                if !valid_fact_claim(claim) {
                    hints.push(
                        "fact claim should be `domain.aspect` (dot-separated, lowercase, hyphens within a token), e.g. `opencode.version`"
                            .to_string(),
                    );
                }
            }
            let cites_missing = match args.get("cites") {
                Some(c) => c.as_array().is_none_or(|a| a.is_empty()),
                None => true,
            };
            if args.get("kind").and_then(Value::as_str) == Some("value") && cites_missing {
                hints.push(
                    "a `value` fact needs a cite — a whole-document cite (target = the source digest) is fine unless the claim is contested"
                        .to_string(),
                );
            }
        }
        _ => {}
    }
    hints
}

#[tool_router]
impl BonsaiServer {
    // ------------------------------------------------------------ read tools

    #[tool(
        description = "Deterministic tokenized search. Search one Trunk, or all Trunks when trunk=\"all\" (each hit tagged with its Trunk). `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn search(&self, Parameters(p): Parameters<SearchParams>) -> String {
        let all = Self::is_all(p.trunk.as_deref());
        let trunks = if all {
            self.all_trunk_names()
        } else {
            match self.trunk_name(p.trunk.as_deref()) {
                Ok(n) => vec![n],
                Err(e) => return err(e),
            }
        };
        let only_v = p.only.clone().unwrap_or_default();
        let kind_v = p.kind.clone().unwrap_or_default();
        let origin_v = p.origin.clone().unwrap_or_default();
        let only: Option<HashSet<&str>> = if only_v.is_empty() {
            None
        } else {
            Some(only_v.iter().map(String::as_str).collect())
        };
        let kinds: Option<HashSet<&str>> = if kind_v.is_empty() {
            None
        } else {
            Some(kind_v.iter().map(String::as_str).collect())
        };
        let origins: Option<HashSet<&str>> = if origin_v.is_empty() {
            None
        } else {
            Some(origin_v.iter().map(String::as_str).collect())
        };
        let match_ = p.match_.clone().unwrap_or_else(|| "terms".to_string());
        let any = p.any.unwrap_or(false);
        let cs = p.case_sensitive.unwrap_or(false);
        let limit = p.limit.unwrap_or(if all { 20 } else { 50 });
        let take = if limit >= 0 {
            limit as usize
        } else {
            usize::MAX
        };
        let mut out: Vec<Value> = Vec::new();
        let want_current = if p.all.unwrap_or(false) {
            None
        } else if p.superseded.unwrap_or(false) {
            Some(false)
        } else {
            Some(true)
        };
        for name in trunks {
            let res = self.with_contract(Some(&name), |c| {
                let hits = c.search(
                    &p.query,
                    only.as_ref(),
                    kinds.as_ref(),
                    origins.as_ref(),
                    p.approved,
                    &match_,
                    any,
                    cs,
                );
                match want_current {
                    None => hits,
                    Some(want) => {
                        let folded = c.fold(None);
                        hits.into_iter()
                            .filter(|h| {
                                hit_current(&folded, h)
                                    .map(|cur| cur == want)
                                    .unwrap_or(true)
                            })
                            .collect()
                    }
                }
            });
            match res {
                Ok(hits) => {
                    let per = if all { take } else { usize::MAX };
                    for h in hits.iter().take(per) {
                        let mut v = hit_json(h);
                        if all {
                            v["trunk"] = json!(name);
                        }
                        out.push(v);
                    }
                }
                Err(e) => return err(e),
            }
        }
        if !all {
            out.truncate(take);
        }
        ok(json!({ "hits": out }))
    }

    #[tool(
        description = "BM25F ranked candidates (never authoritative). One Trunk, or all when trunk=\"all\" (cross-Trunk scores are per-corpus, not comparable)."
    )]
    fn recall(&self, Parameters(p): Parameters<RecallParams>) -> String {
        let all = Self::is_all(p.trunk.as_deref());
        let trunks = if all {
            self.all_trunk_names()
        } else {
            match self.trunk_name(p.trunk.as_deref()) {
                Ok(n) => vec![n],
                Err(e) => return err(e),
            }
        };
        let only_v = p.only.clone().unwrap_or_default();
        let kind_v = p.kind.clone().unwrap_or_default();
        let only: Option<HashSet<&str>> = if only_v.is_empty() {
            None
        } else {
            Some(only_v.iter().map(String::as_str).collect())
        };
        let kinds: Option<HashSet<&str>> = if kind_v.is_empty() {
            None
        } else {
            Some(kind_v.iter().map(String::as_str).collect())
        };
        let require_all = p.require_all.unwrap_or(false);
        let limit = p.limit.unwrap_or(if all { 20 } else { 50 });
        let take = if limit >= 0 {
            limit as usize
        } else {
            usize::MAX
        };
        let mut out: Vec<Value> = Vec::new();
        let want_current = if p.all.unwrap_or(false) {
            None
        } else if p.superseded.unwrap_or(false) {
            Some(false)
        } else {
            Some(true)
        };
        for name in trunks {
            let res = self.with_contract(Some(&name), |c| {
                let rated = c.recall(&p.query, only.as_ref(), kinds.as_ref(), require_all);
                match want_current {
                    None => rated,
                    Some(want) => {
                        let folded = c.fold(None);
                        rated
                            .into_iter()
                            .filter(|r| {
                                hit_current(&folded, &r.hit)
                                    .map(|cur| cur == want)
                                    .unwrap_or(true)
                            })
                            .collect()
                    }
                }
            });
            match res {
                Ok(rated) => {
                    let per = if all { take } else { usize::MAX };
                    for r in rated.iter().take(per) {
                        let mut v = json!({
                            "score": r.score,
                            "matched_terms": r.matched_terms.clone(),
                            "hit": hit_json(&r.hit),
                        });
                        if all {
                            v["trunk"] = json!(name);
                        }
                        out.push(v);
                    }
                }
                Err(e) => return err(e),
            }
        }
        if !all {
            out.truncate(take);
        }
        let mut result = json!({ "hits": out });
        if all {
            result["note"] = json!(
                "cross-Trunk recall: results are concatenated per Trunk and BM25F scores are per-corpus, not comparable across Trunks."
            );
        }
        ok(result)
    }

    #[tool(
        description = "The current fold (view = fold(log)). Default: a compact summary (counts + topic list). Set full=true for the whole projection (can be large). `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn fold(&self, Parameters(p): Parameters<FoldParams>) -> String {
        match self.with_contract(p.trunk.as_deref(), |c| {
            if p.full.unwrap_or(false) {
                return ok(c.fold_json(p.seq));
            }
            let f = c.fold(p.seq);
            let schemas = if p.seq.is_none() {
                c.schema_filings()
            } else {
                HashMap::new()
            };
            let mut topics: Vec<_> = f.topics.values().collect();
            topics.sort_by(|a, b| a.id.cmp(&b.id));
            let rows: Vec<Value> = topics
                .iter()
                .map(|t| {
                    let schema = schemas.get(&t.id).and_then(|fs| {
                        if fs.len() == 1 {
                            fs.first().map(|s| s.head.as_str())
                        } else {
                            None
                        }
                    });
                    json!({
                        "id": &t.id,
                        "name": t.name.as_deref(),
                        "members": f.membership.get(&t.id).map(|s| s.len()).unwrap_or(0),
                        "subtopics": t.subtopics.len(),
                        "see_also": t.see_also.len(),
                        "schema": schema,
                    })
                })
                .collect();
            ok(json!({
                "seq": f.seq,
                "counts": {
                    "topics": f.topics.len(),
                    "artifacts": f.artifacts.len(),
                    "beliefs": f.beliefs.len(),
                    "facts": f.facts.len(),
                    "links": f.links.len(),
                    "misc": f.misc.len(),
                },
                "topics": rows,
            }))
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Read content bytes back from the CAS by digest, source URI, or unique digest prefix (UTF-8 text). Capped at 64 KiB by default; set max_bytes (negative = unlimited) for more. Set offset/length to read a span."
    )]
    fn show(&self, Parameters(p): Parameters<ShowParams>) -> String {
        let cap = match p.max_bytes {
            Some(v) if v >= 0 => v as usize,
            Some(_) => usize::MAX,
            None => 65536,
        };
        let span = p.offset.is_some() || p.length.is_some();
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| {
            let folded = c.fold(None);
            let digest = match resolve_ref(&folded, &p.digest, None, None, true) {
                Ok(Resolved::Artifact { digest }) | Ok(Resolved::Belief { digest }) => digest,
                Ok(Resolved::Topic { id }) => {
                    return err(format!("{id} is a topic, not content — use view"));
                }
                Ok(Resolved::Fact { kind, claim_id }) => {
                    return err(format!(
                        "fact {} {claim_id} is not content — use view",
                        kind.as_str()
                    ));
                }
                Err(e) => {
                    // Backward compatibility: a raw digest can be in the CAS
                    // without being in the fold (an unapproved proposal's blob
                    // is put before its event lands). Accept it as-is.
                    if c.resolve(&p.digest).is_some() {
                        p.digest.clone()
                    } else {
                        return err(e.to_string());
                    }
                }
            };
            let Some(full) = c.resolve(&digest) else {
                return err(format!("no blob {digest} in the CAS"));
            };
            let size = full.len();
            let bytes = if span {
                let offset = p.offset.unwrap_or(0).max(0) as usize;
                if offset > size {
                    return err(format!("offset {offset} beyond blob size {size}"));
                }
                let length = match p.length {
                    Some(l) if l >= 0 => (l as usize).min(size - offset),
                    _ => size - offset,
                };
                match c.read_span(&digest, offset, length) {
                    Some(b) => b,
                    None => return err(format!("span {offset}+{length} out of range")),
                }
            } else {
                full
            };
            let text = String::from_utf8_lossy(&bytes);
            let shown = truncate_utf8(&text, cap);
            let mut out = json!({
                "digest": digest,
                "size": size,
                "returned": shown.len(),
                "truncated": shown.len() < text.len(),
                "text": shown,
            });
            if let Some(uri) = folded
                .artifacts
                .get(&digest)
                .and_then(|a| a.source_uri.clone())
            {
                out["freshness"] = bonsai::ops::freshness(&folded, &name, &uri);
            }
            ok(out)
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Resolve a reference (digest, source URI, claim id, or topic id/name) to its current fold entry. Beliefs include their text; topics include their filed members (artifacts, beliefs, facts, unresolved) resolved to current heads."
    )]
    fn view(&self, Parameters(p): Parameters<ViewParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| {
            let folded = c.fold(None);
            let resolved = match resolve_ref(
                &folded,
                &p.reference,
                p.kind_hint.as_deref(),
                p.fact_kind.as_deref(),
                true,
            ) {
                Ok(r) => r,
                Err(e) => return err(e.to_string()),
            };
            let doc = c.fold_json(None);
            match resolved {
                Resolved::Topic { id } => {
                    match doc.get("topics").and_then(|t| t.get(id.as_str())).cloned() {
                        Some(v) => {
                            let members = topic_members(&folded, &id);
                            ok(json!({ "type": "topic", "id": id, "entry": v, "members": members }))
                        }
                        None => err(format!("topic {id} not in the fold")),
                    }
                }
                Resolved::Artifact { digest } => {
                    match doc.get("artifacts").and_then(|a| a.get(digest.as_str())) {
                        Some(v) => {
                            let mut out =
                                json!({ "type": "artifact", "digest": digest, "entry": v });
                            if let Some(uri) = folded
                                .artifacts
                                .get(&digest)
                                .and_then(|a| a.source_uri.clone())
                            {
                                out["freshness"] = bonsai::ops::freshness(&folded, &name, &uri);
                            }
                            ok(out)
                        }
                        None => err(format!("artifact {digest} not in the fold")),
                    }
                }
                Resolved::Belief { digest } => {
                    let entry = doc
                        .get("beliefs")
                        .and_then(|b| b.get(digest.as_str()))
                        .cloned();
                    let text = c
                        .resolve(&digest)
                        .map(|b| String::from_utf8_lossy(&b).into_owned());
                    match entry {
                        Some(v) => ok(
                            json!({ "type": "belief", "digest": digest, "entry": v, "text": text }),
                        ),
                        None => err(format!("belief {digest} not in the fold")),
                    }
                }
                Resolved::Fact { kind, claim_id } => {
                    let found = doc
                        .get("facts")
                        .and_then(|f| f.as_array())
                        .and_then(|arr| {
                            arr.iter().find(|f| {
                                f.get("claim_id").and_then(Value::as_str) == Some(claim_id.as_str())
                                    && f.get("kind").and_then(Value::as_str) == Some(kind.as_str())
                            })
                        })
                        .cloned();
                    match found {
                        Some(mut v) => {
                            let mut out = json!({ "type": "fact", "entry": v.clone() });
                            // Foreign cites resolve read-only in their own Trunk
                            // (excerpt or placeholder + status), never through this
                            // Trunk's CAS. Local-only facts keep their old shape.
                            let fact = folded.facts.values().find(|f| {
                                f.claim_id == claim_id && f.kind.as_str() == kind.as_str()
                            });
                            if let Some(cites) = fact.and_then(|f| f.cites.as_ref()) {
                                if cites.iter().any(|s| !s.is_local()) {
                                    let resolver = CrossResolver::load_best_effort();
                                    let rendered: Vec<Value> = cites
                                        .iter()
                                        .map(|span| {
                                            let mut pointer = span.to_pointer();
                                            if !span.is_local() {
                                                let res = resolver
                                                    .resolve(span, ResolveContext::FactCite);
                                                let text = res
                                                    .excerpt
                                                    .clone()
                                                    .unwrap_or_else(|| res.placeholder());
                                                if let Value::Object(map) = &mut pointer {
                                                    map.insert(
                                                        "text".to_string(),
                                                        Value::String(text),
                                                    );
                                                    map.insert(
                                                        "status".to_string(),
                                                        Value::String(
                                                            res.status.as_str().to_string(),
                                                        ),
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
                                            pointer
                                        })
                                        .collect();
                                    if let Value::Object(map) = &mut v {
                                        map.insert("cites".to_string(), json!(rendered.clone()));
                                    }
                                    out["entry"] = v;
                                    out["cites"] = json!(rendered);
                                }
                            }
                            ok(out)
                        }
                        None => err(format!(
                            "fact {}/{} not in the fold",
                            kind.as_str(),
                            claim_id
                        )),
                    }
                }
            }
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Outgoing and incoming evidence links anchored at a belief, artifact, or fact — who grounds what. A topic has no link anchor; use `view`. `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn links(&self, Parameters(p): Parameters<LinksParams>) -> String {
        match self.with_contract(p.trunk.as_deref(), |c| {
            match c.links(&p.reference, p.kind_hint.as_deref()) {
                Ok(v) => ok(v),
                Err(e) => err(e),
            }
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Version history for an artifact source URI: every arrival, newest first, with seq/created_at/digest/size and whether it is the current head. A bare filename resolves by unique path suffix; ambiguity lists the candidates. `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn history(&self, Parameters(p): Parameters<HistoryParams>) -> String {
        match self.with_contract(p.trunk.as_deref(), |c| match c.history(&p.uri) {
            Ok(v) => ok(v),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Verify the hash chain and every stored blob against its digest — a cheap health check. Returns chain_ok, content_ok, the folded event count, and the head hash. Set `cross_trunk: true` to also check every cited foreign Trunk read-only (chain, blobs, cited spans), adding a `cross_trunk` report `{trunks: {<name>: \"resolved\" | {dangling: <reason>} | {cited_verify_failed: <why>}}, ok}`; chain_ok/content_ok/events/head stay local. `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn verify(&self, Parameters(p): Parameters<VerifyParams>) -> String {
        match self.with_contract(p.trunk.as_deref(), |c| {
            let chain_ok = c.verify(false);
            let content_ok = chain_ok && c.verify(true);
            let mut out = json!({
                "chain_ok": chain_ok,
                "content_ok": content_ok,
                "events": c.fold(None).seq,
                "head": c.head_hash(),
            });
            if p.cross_trunk.unwrap_or(false) {
                let resolver = CrossResolver::load_best_effort();
                out["cross_trunk"] = cross_trunk_report(c.log(), &resolver);
            }
            ok(out)
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Standing groundings whose cited target has drifted from its current head, or whose vault file has been deleted — the re-grounding worklist. Each row carries claim/claim_kind/target/target_uri/current_heads/disposition (`re-cite`, `fact-replaced`, `historical`, `target-dead`, `belief-superseded`, `no-citable-head`, `file-gone`) and the link or fact event to withdraw. Derived; nothing stored. `trunk` defaults to BONSAI_TRUNK unless passed."
    )]
    fn stale_evidence(&self, Parameters(p): Parameters<StaleEvidenceParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| ok(c.stale_evidence_for(&name))) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "List pending agent proposals (queue). Read-only; approve/decline stay a human/CLI action. Set all=true to include resolved proposals, each with a status field (pending/approved/declined)."
    )]
    fn queue(&self, Parameters(p): Parameters<QueueParams>) -> String {
        match self.with_contract(p.trunk.as_deref(), |c| {
            let approved: HashSet<String> = approved_proposals(c.log()).into_iter().collect();
            let declined: HashSet<String> = declined_proposals(c.log()).into_iter().collect();
            let show_all = p.all.unwrap_or(false);
            let props = proposals(c.log(), show_all);
            let mut out: Vec<Value> = Vec::new();
            for e in props {
                let embedded = embedded_event(&e);
                let ty = embedded.get("type").and_then(Value::as_str).unwrap_or("");
                if let Some(want) = &p.type_ {
                    if ty != want {
                        continue;
                    }
                }
                let status = if approved.contains(&e.hash) {
                    "approved"
                } else if declined.contains(&e.hash) {
                    "declined"
                } else {
                    "pending"
                };
                out.push(json!({
                    "seq": e.seq,
                    "proposal": e.hash,
                    "proposed": ty,
                    "status": status,
                    "payload": embedded_payload(&e),
                }));
                if let Some(l) = p.limit {
                    if l >= 0 && out.len() >= l as usize {
                        break;
                    }
                }
            }
            ok(json!({ "proposals": out }))
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Read the schema that governs a scope — a topic, a Trunk, or a group of topics — which tells an agent how best to conceive of and interact with it. Defaults to the store-level `_root` schema; pass `topic` for a topic (or a group's umbrella topic). Falls back to the nearest ancestor's schema (flagged `own:false`, with its `scope`) when the topic has none of its own. Returns the schema text, its head digest, and missing/ambiguous states. With `trunk:\"all\"`, lists every Trunk's `_root` schema head and Purpose line instead. `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn schema(&self, Parameters(p): Parameters<SchemaParams>) -> String {
        if Self::is_all(p.trunk.as_deref()) {
            let mut names = self.all_trunk_names();
            names.sort();
            let trunks: Vec<Value> = names.iter().map(|n| self.trunk_summary(n)).collect();
            return ok(json!({ "trunks": trunks }));
        }
        match self.with_contract(p.trunk.as_deref(), |c| {
            let name = match self.trunk_name(p.trunk.as_deref()) {
                Ok(n) => n,
                Err(e) => return err(e),
            };
            let v = match schema_value(c, p.topic.as_deref()) {
                Ok(v) => v,
                Err(e) => return err(e),
            };
            self.ack_from_read(&name, c, v["head"].as_str());
            ok(v)
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "The schema-convention audit (read-only, model-free). Store-wide by default; pass `topic` to scope it to one topic's schema state. Findings carry code/severity/subject/message."
    )]
    fn check(&self, Parameters(p): Parameters<CheckParams>) -> String {
        match self.with_contract(p.trunk.as_deref(), |c| {
            match check_value(c, p.topic.as_deref()) {
                Ok(v) => ok(v),
                Err(e) => err(e),
            }
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "One-call session orientation: the authority preset, the governing schema (how to conceive of and interact with the scope, own or inherited from an ancestor), the schema-convention audit, and the topic map. Pass `topic` to scope schema + check to one topic. With `trunk:\"all\"`, returns a per-Trunk `{policy, purpose}` orientation list instead. `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn orient(&self, Parameters(p): Parameters<OrientParams>) -> String {
        if Self::is_all(p.trunk.as_deref()) {
            let mut names = self.all_trunk_names();
            names.sort();
            let trunks: Vec<Value> = names.iter().map(|n| self.trunk_summary(n)).collect();
            return ok(json!({ "trunks": trunks }));
        }
        match self.with_contract(p.trunk.as_deref(), |c| {
            let name = match self.trunk_name(p.trunk.as_deref()) {
                Ok(n) => n,
                Err(e) => return err(e),
            };
            let policy = c.policy().to_string();
            let schema = match schema_value(c, p.topic.as_deref()) {
                Ok(v) => v,
                Err(e) => return err(e),
            };
            let check = match check_value(c, p.topic.as_deref()) {
                Ok(v) => v,
                Err(e) => return err(e),
            };
            // Ack only on the success path: a failed check leaves the call an
            // error, and an error result must not open the write gate.
            self.ack_from_read(&name, c, schema["head"].as_str());
            let folded = c.fold(None);
            let mut topics: Vec<_> = folded.topics.values().collect();
            topics.sort_by(|a, b| a.id.cmp(&b.id));
            let rows: Vec<Value> = topics
                .iter()
                .map(|t| {
                    json!({
                        "id": &t.id,
                        "name": t.name.as_deref(),
                        "members": folded.membership.get(&t.id).map(|s| s.len()).unwrap_or(0),
                        "subtopics": t.subtopics.len(),
                        "see_also": t.see_also.len(),
                    })
                })
                .collect();
            ok(json!({
                "trunk": {
                    "policy": policy,
                    "topics": rows,
                },
                "schema": schema,
                "check": check,
            }))
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Recent activity over the log tail — a derived projection, nothing stored. Collapses window events to one row per item, newest first, each typed in bonsai's vocabulary: `artifact`, `topic`, `belief`, `fact`, `edge`, `link`. `types` filters by those names, plus `relation` (edges + links + membership/track/name facts); the default is content only (artifacts, topics, beliefs, value/choice facts) — structural facts are opt-in. Withdrawals and authority changes (policy, sensitivity) are always included. `counts` cover the whole window and partition it: artifacts + topics + beliefs + facts + relations + withdrawals + authority == items, where `relations` = edges + links + fact_relations (so never add those three on top of `relations`), and `facts` counts value/choice facts only. `types` and `limit` only filter `items`. `trunk:\"all\"` (the default) spans every Trunk; `since` takes 7d/24h/today/yesterday or an ISO date. `created_at` is arrival time and is not part of the hash chain, so the window is advisory; `seq` remains the authoritative order."
    )]
    fn recent_activity(&self, Parameters(p): Parameters<RecentActivityParams>) -> String {
        let trunks = if p.trunk.is_none() || Self::is_all(p.trunk.as_deref()) {
            self.all_trunk_names()
        } else {
            match self.trunk_name(p.trunk.as_deref()) {
                Ok(n) => vec![n],
                Err(e) => return err(e),
            }
        };
        let opts = ActivityOpts {
            since: p.since.clone().unwrap_or_else(|| "7d".into()),
            until: None,
            types: p.types.clone().unwrap_or_default(),
            author: p.author.clone(),
            limit: p.limit.map(|l| l.clamp(1, 200) as usize).unwrap_or(50),
        };
        let mut items: Vec<Value> = Vec::new();
        let mut totals: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
        let mut window: Option<Value> = None;
        let mut trunks_used: Vec<String> = Vec::new();
        for name in trunks {
            match self.with_contract(Some(&name), |c| c.recent_activity(&opts)) {
                Ok(Ok(v)) => {
                    if window.is_none() {
                        window = v.get("window").cloned();
                    }
                    if let Some(counts) = v.get("counts").and_then(Value::as_object) {
                        for (k, val) in counts {
                            if k == "items" {
                                continue;
                            }
                            if let Some(n) = val.as_u64() {
                                *totals.entry(k.clone()).or_insert(0) += n;
                            }
                        }
                    }
                    if let Some(rows) = v.get("items").and_then(Value::as_array) {
                        for row in rows {
                            let mut row = row.clone();
                            row["trunk"] = json!(name);
                            items.push(row);
                        }
                    }
                    trunks_used.push(name.clone());
                }
                Err(e) => return err(e),
                Ok(Err(e)) => return err(e),
            }
        }
        items.sort_by(|a, b| {
            let al = a["last"].as_str().unwrap_or("");
            let bl = b["last"].as_str().unwrap_or("");
            bl.cmp(al)
                .then_with(|| {
                    a["trunk"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["trunk"].as_str().unwrap_or(""))
                })
                .then_with(|| {
                    b["seq"]
                        .as_u64()
                        .unwrap_or(0)
                        .cmp(&a["seq"].as_u64().unwrap_or(0))
                })
        });
        items.truncate(opts.limit);
        let mut counts = json!(totals);
        counts["items"] = json!(items.len());
        let mut window = window.unwrap_or_else(|| json!({}));
        window["trunks"] = json!(trunks_used);
        ok(json!({
            "window": window,
            "counts": counts,
            "items": items,
        }))
    }

    // ----------------------------------------------------------- write tools

    /// Build the event a write tool would append. This is the one place the
    /// payloads are constructed, so `preflight` and the write tools cannot
    /// drift. It performs only the reads (and the `put` for arrive/believe)
    /// the real write performs.
    fn prepare_topic(&self, _c: &mut Contract, p: &TopicParams) -> Prepared {
        let mut payload = json!({ "id": p.id });
        if let Some(n) = &p.name {
            payload["name"] = json!(n);
        }
        Prepared {
            event: json!({ "type": "topic-create", "payload": payload }),
            extra: None,
            schema_gated: true,
        }
    }

    fn prepare_arrive(&self, c: &mut Contract, p: &ArriveParams) -> Result<Prepared, String> {
        if p.content.is_empty() {
            return Err("content must be non-empty".to_string());
        }
        let data = p.content.as_bytes();
        let digest = c.put(data);
        let mut payload = json!({ "sha256": digest, "size": data.len() });
        if let Some(k) = &p.kind {
            payload["kind"] = json!(k);
        }
        if let Some(u) = &p.source_uri {
            payload["source_uri"] = json!(u);
        }
        if let Some(m) = &p.mime {
            payload["mime"] = json!(m);
        }
        // Mirror the CLI: an explicit supersedes wins; otherwise a re-arrival
        // of the same source_uri links the latest live prior version, keeping
        // lineage (and `file`'s current-head resolution) intact — the D98
        // latest-wins note model depends on it.
        let supersede = match &p.supersedes {
            Some(s) => Some(s.clone()),
            None if !p.no_supersede.unwrap_or(false) => p.source_uri.as_ref().and_then(|uri| {
                let folded = c.fold(None);
                folded
                    .artifacts
                    .values()
                    .filter(|a| a.source_uri.as_deref() == Some(uri.as_str()) && a.digest != digest)
                    .max_by_key(|a| a.seq)
                    .map(|a| a.digest.clone())
            }),
            None => None,
        };
        if let Some(s) = supersede {
            payload["supersedes"] = json!(s);
        }
        Ok(Prepared {
            event: json!({ "type": "artifact-arrived", "payload": payload }),
            extra: Some(json!({ "digest": digest })),
            // A schema-kind arrival is exempt: an agent must be able to
            // propose a store's first `_root` schema or supersede one.
            schema_gated: p.kind.as_deref() != Some("schema"),
        })
    }

    fn prepare_believe(&self, c: &mut Contract, p: &BelieveParams) -> Result<Prepared, String> {
        if p.text.is_empty() {
            return Err("content must be non-empty".to_string());
        }
        let digest = c.put(p.text.as_bytes());
        let mut payload = json!({ "sha256": digest });
        if let Some(s) = &p.supersedes {
            payload["supersedes"] = json!(s);
        }
        if let Some(r) = &p.rescinds {
            payload["rescinds"] = json!(r);
        }
        Ok(Prepared {
            event: json!({ "type": "belief-added", "payload": payload }),
            extra: Some(json!({ "digest": digest })),
            schema_gated: true,
        })
    }

    fn prepare_fact(
        &self,
        c: &mut Contract,
        p: &FactParams,
        citing_trunk: &str,
    ) -> Result<Prepared, String> {
        let allow_sensitive = p.allow_sensitive.unwrap_or(false);
        if allow_sensitive && self.author == "agent" {
            return Err("an agent may never pass allow_sensitive".to_string());
        }
        // Mirror the CLI's `fact` verb: membership and track facts have
        // dedicated writers (`file`; the watcher's system actor), so an agent
        // must not hand-build one with an arbitrary claim key.
        if !matches!(p.kind.as_str(), "value" | "choice" | "name") {
            return Err(
                "kind must be one of: value, choice, name — use `file` for membership and the watcher for track facts"
                    .to_string(),
            );
        }
        let mut payload = json!({
            "claim": p.claim,
            "kind": p.kind,
            "value": parse_scalar(&p.value),
        });
        if let Some(r) = &p.reason {
            payload["reasonText"] = json!(r);
        }
        let mut maybe_resolver: Option<CrossResolver> = None;
        if let Some(cites) = &p.cites {
            let mut arr = Vec::new();
            for spec in cites {
                let parsed = parse_cite_spec(spec)?;
                if let Some(trunk_name) = parsed.trunk.as_deref() {
                    if maybe_resolver.is_none() {
                        maybe_resolver = Some(CrossResolver::load_best_effort());
                    }
                    let resolver = maybe_resolver.as_ref().expect("resolver loaded");
                    // New pointers store the canonical target name; aliases
                    // resolve for the self-store check and cited lookups.
                    let canonical_trunk = resolver.canonical_trunk(trunk_name);
                    let root = self.citing_root(citing_trunk)?;
                    let same_store = resolver
                        .is_same_store_root(trunk_name, &root)
                        .map_err(|d| dangling_error(trunk_name, &d))?;
                    if same_store {
                        // Self-Trunk canonicalization: local 3-key pointer.
                        let length = match parsed.length {
                            Some(length) => length,
                            None => match c.blob_size(&parsed.hash) {
                                Some(sz) => sz as i64 - parsed.offset,
                                None => return Err(format!("no blob {} in the CAS", parsed.hash)),
                            },
                        };
                        arr.push(json!({
                            "hash": parsed.hash,
                            "offset": parsed.offset,
                            "length": length,
                        }));
                    } else {
                        let offset_u = usize::try_from(parsed.offset)
                            .map_err(|_| target_dead_span_error(trunk_name, &parsed.hash))?;
                        let length_i = match parsed.length {
                            Some(length) => length,
                            None => match resolver
                                .blob_size(trunk_name, &parsed.hash)
                                .map_err(|d| dangling_error(trunk_name, &d))?
                            {
                                Some(size) => size as i64 - parsed.offset,
                                None => 0,
                            },
                        };
                        if length_i < 0 {
                            return Err(target_dead_span_error(trunk_name, &parsed.hash));
                        }
                        let span = Span::foreign(
                            parsed.hash.clone(),
                            offset_u,
                            length_i as usize,
                            canonical_trunk,
                        )
                        .map_err(|e| format!("Trunk {:?}: {}", trunk_name, e))?;
                        arr.push(span.to_pointer());
                    }
                } else {
                    arr.push(cite_spec(c, spec)?);
                }
            }
            if !arr.is_empty() {
                payload["cites"] = Value::Array(arr);
            }
        }
        let event = json!({ "type": "fact-added", "payload": payload });
        if let Some(resolver) = &maybe_resolver {
            validate_foreign_event(&event, resolver, &self.author, allow_sensitive)?;
        }
        Ok(Prepared {
            event,
            extra: None,
            schema_gated: true,
        })
    }

    fn prepare_file(&self, c: &mut Contract, p: &FileParams) -> Result<Prepared, String> {
        let folded = c.fold(None);
        let topic_id = resolve_topic(&folded, &p.topic).map_err(|e| e.to_string())?;
        let live = live_arrivals_by_uri(c.log());
        let resolved =
            resolve_item(&folded, &p.item, false, Some(&live)).map_err(|e| e.to_string())?;
        let payload = json!({
            "claim": membership_key(&topic_id, &resolved),
            "kind": "membership",
            "value": resolved,
        });
        Ok(Prepared {
            event: json!({ "type": "fact-added", "payload": payload }),
            extra: None,
            schema_gated: true,
        })
    }

    fn prepare_cite(
        &self,
        c: &mut Contract,
        p: &CiteParams,
        citing_trunk: &str,
    ) -> Result<Prepared, String> {
        let allow_sensitive = p.allow_sensitive.unwrap_or(false);
        if allow_sensitive && self.author == "agent" {
            return Err("an agent may never pass allow_sensitive".to_string());
        }
        let historical = p.historical.unwrap_or(false);
        let reason_ok = p
            .reason_text
            .as_deref()
            .map(|r| !r.trim().is_empty())
            .unwrap_or(false);
        if historical && !reason_ok {
            return Err("historical: true requires a non-empty reason_text".to_string());
        }
        if !historical && p.reason_text.is_some() {
            return Err("reason_text is only valid with historical: true".to_string());
        }
        let offset = p.offset.unwrap_or(0);
        let relation = p.relation.clone().unwrap_or_else(|| "supports".to_string());
        let mut maybe_resolver: Option<CrossResolver> = None;
        let target_pointer;
        if let Some(trunk_name) = p.target_trunk.as_deref() {
            let resolver = CrossResolver::load_best_effort();
            // New pointers store the canonical target name; aliases resolve
            // for the self-store check and cited lookups.
            let canonical_trunk = resolver.canonical_trunk(trunk_name);
            let root = self.citing_root(citing_trunk)?;
            let same_store = resolver
                .is_same_store_root(trunk_name, &root)
                .map_err(|d| dangling_error(trunk_name, &d))?;
            if same_store {
                // Self-Trunk canonicalization: local 3-key pointer.
                let target = resolve_cite_target(c, &p.target)?;
                let length = match p.length {
                    Some(l) => l,
                    None => match c.blob_size(&target) {
                        Some(sz) => sz as i64 - offset,
                        None => return Err(format!("no blob {} in the CAS", target)),
                    },
                };
                target_pointer = json!({ "hash": target, "offset": offset, "length": length });
            } else {
                let digest = resolver
                    .resolve_target_digest(trunk_name, &p.target)
                    .map_err(|e| format!("Trunk {:?}: {}", trunk_name, e))?;
                let offset_u = usize::try_from(offset)
                    .map_err(|_| target_dead_span_error(trunk_name, &digest))?;
                let length_i = match p.length {
                    Some(length) => length,
                    None => match resolver
                        .blob_size(trunk_name, &digest)
                        .map_err(|d| dangling_error(trunk_name, &d))?
                    {
                        Some(size) => size as i64 - offset,
                        None => 0,
                    },
                };
                if length_i < 0 {
                    return Err(target_dead_span_error(trunk_name, &digest));
                }
                let span = Span::foreign(digest, offset_u, length_i as usize, canonical_trunk)
                    .map_err(|e| format!("Trunk {:?}: {}", trunk_name, e))?;
                target_pointer = span.to_pointer();
            }
            maybe_resolver = Some(resolver);
        } else {
            let target = resolve_cite_target(c, &p.target)?;
            let length = match p.length {
                Some(l) => l,
                None => match c.blob_size(&target) {
                    Some(sz) => sz as i64 - offset,
                    None => return Err(format!("no blob {} in the CAS", target)),
                },
            };
            target_pointer = json!({ "hash": target, "offset": offset, "length": length });
        }
        let mut payload = json!({
            "claim": p.claim,
            "target": target_pointer,
            "relation": relation,
        });
        if historical {
            payload["historical"] = json!(true);
            payload["reasonText"] = json!(p.reason_text.clone().unwrap_or_default());
        }
        let event = json!({ "type": "link", "payload": payload });
        if let Some(resolver) = &maybe_resolver {
            validate_foreign_event(&event, resolver, &self.author, allow_sensitive)?;
        }
        Ok(Prepared {
            event,
            extra: None,
            schema_gated: true,
        })
    }

    fn prepare_edge(&self, c: &mut Contract, p: &EdgeParams) -> Result<Prepared, String> {
        let folded = c.fold(None);
        let source = resolve_topic(&folded, &p.from).map_err(|e| e.to_string())?;
        let target = resolve_topic(&folded, &p.to).map_err(|e| e.to_string())?;
        let relation = p.relation.clone().unwrap_or_else(|| "subtopic".to_string());
        let payload = json!({ "from": source, "to": target, "relation": relation });
        Ok(Prepared {
            event: json!({ "type": "edge", "payload": payload }),
            extra: None,
            schema_gated: true,
        })
    }

    fn prepare_withdraw(&self, c: &mut Contract, p: &WithdrawParams) -> Result<Prepared, String> {
        let target = resolve_withdraw_target(c, &p.target)?;
        let mut payload = json!({ "target": target, "reason": p.reason });
        if let Some(t) = &p.reason_text {
            payload["reasonText"] = json!(t);
        }
        Ok(Prepared {
            event: json!({ "type": "withdraw", "payload": payload }),
            extra: None,
            // Withdraw is corrective: it must work even when the schema moved.
            schema_gated: false,
        })
    }

    /// Dispatch a `preflight` request to the matching `prepare_*`.
    fn prepare_by_tool(
        &self,
        c: &mut Contract,
        tool: &str,
        args: &Value,
        citing_trunk: &str,
    ) -> Result<Prepared, String> {
        fn parse<T: serde::de::DeserializeOwned>(tool: &str, args: &Value) -> Result<T, String> {
            serde_json::from_value(args.clone())
                .map_err(|e| format!("invalid args for {tool}: {e}"))
        }
        match tool {
            "topic" => Ok(self.prepare_topic(c, &parse(tool, args)?)),
            "arrive" => self.prepare_arrive(c, &parse(tool, args)?),
            "believe" => self.prepare_believe(c, &parse(tool, args)?),
            "fact" => self.prepare_fact(c, &parse(tool, args)?, citing_trunk),
            "file" => self.prepare_file(c, &parse(tool, args)?),
            "cite" => self.prepare_cite(c, &parse(tool, args)?, citing_trunk),
            "edge" => self.prepare_edge(c, &parse(tool, args)?),
            "withdraw" => self.prepare_withdraw(c, &parse(tool, args)?),
            other => Err(format!(
                "unknown write tool {other:?}; expected one of: arrive, believe, cite, edge, fact, file, topic, withdraw"
            )),
        }
    }

    /// Gate + append a prepared event. The schema-gate refusal keeps the same
    /// shape as a gate refusal.
    fn commit(&self, name: &str, c: &mut Contract, prep: Prepared) -> String {
        if prep.schema_gated {
            if let Some((reason, detail)) = self.schema_refusal(name, c) {
                return refusal_json(&reason, detail);
            }
        }
        append_json(c, &prep.event, &self.author, prep.extra)
    }

    #[tool(
        description = "Create a topic (the index), optionally with a display name. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn topic(&self, Parameters(p): Parameters<TopicParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| {
            let prep = self.prepare_topic(c, &p);
            self.commit(&name, c, prep)
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Ingest a document as an artifact (kind: source/note/decision/schema). Returns the digest. For kind `schema`, write guidance on how best to conceive of and interact with a scope — a topic, a Trunk, or a group of topics. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn arrive(&self, Parameters(p): Parameters<ArriveParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| match self.prepare_arrive(c, &p) {
            Ok(prep) => self.commit(&name, c, prep),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Add a belief (a falsifiable prose claim). Returns the digest. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn believe(&self, Parameters(p): Parameters<BelieveParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| match self.prepare_believe(c, &p) {
            Ok(prep) => self.commit(&name, c, prep),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Add a keyed fact (kind: value/choice/name). value requires a cite; choice requires a reason. Each `cites` entry is `[TRUNK:]HASH[:OFFSET[:LENGTH]]`; a Trunk prefix cites content in that registered Trunk (validated resolved/current, length from its CAS, and sensitivity-gated unless `allow_sensitive: true`, which agents may never pass; a same-store prefix canonicalizes to a local pointer). Use `file` for membership facts and let the watcher write track facts. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn fact(&self, Parameters(p): Parameters<FactParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| match self.prepare_fact(c, &p, &name) {
            Ok(prep) => self.commit(&name, c, prep),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "File an item into a topic (membership). Resolves topic names and item references. Filing a `schema` sets its scope: `_root` governs the whole Trunk, an umbrella topic governs that group of topics. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn file(&self, Parameters(p): Parameters<FileParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| match self.prepare_file(c, &p) {
            Ok(prep) => self.commit(&name, c, prep),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Ground a claim in a span of an artifact (supports/contradicts). Defaults to the whole blob. Pass `target_trunk` to cite evidence in another registered Trunk: `target` may be a digest or an exact source URI resolved to that Trunk's current head (a fork is an error), the span length comes from its CAS, and the target must resolve (not drifted-stale/target-dead/dangling) and not be marked sensitive unless `allow_sensitive: true` (agents may never pass it). A target resolving to the citing Trunk's own store canonicalizes to a local pointer. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn cite(&self, Parameters(p): Parameters<CiteParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| match self.prepare_cite(c, &p, &name) {
            Ok(prep) => self.commit(&name, c, prep),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Add a topic edge (subtopic hierarchy, cycle-gated; or see-also peer). Resolves topic names. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn edge(&self, Parameters(p): Parameters<EdgeParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| match self.prepare_edge(c, &p) {
            Ok(prep) => self.commit(&name, c, prep),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Withdraw an earlier event (reason: replaced|false). Monotonic. A refusal is not an error — the result carries `accepted:false` plus a `proposal` hash when queued for human approval."
    )]
    fn withdraw(&self, Parameters(p): Parameters<WithdrawParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| match self.prepare_withdraw(c, &p) {
            Ok(prep) => self.commit(&name, c, prep),
            Err(e) => err(e),
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }

    #[tool(
        description = "Check whether a write would be accepted, without appending anything. Pass the write tool's name (`arrive`, `believe`, `cite`, `edge`, `fact`, `file`, `topic`, `withdraw`) and its arguments (same shape as that tool). Returns `accepted:true`, or `accepted:false` with the same reason/detail a real write would return — including the MCP schema gate (`schema-unread` / `schema-stale`). `arrive`/`believe` store their content blob in the CAS as the real write does, but append no event. `trunk` defaults to `BONSAI_TRUNK` unless passed."
    )]
    fn preflight(&self, Parameters(p): Parameters<PreflightParams>) -> String {
        let name = match self.trunk_name(p.trunk.as_deref()) {
            Ok(n) => n,
            Err(e) => return err(e),
        };
        match self.with_contract(Some(&name), |c| {
            let hints = lint_hints(&p.tool, &p.args);
            let prep = match self.prepare_by_tool(c, &p.tool, &p.args, &name) {
                Ok(prep) => prep,
                // Input guards keep the tools' error shape, but still carry the
                // representation hints — bad input is where they are most useful.
                Err(e) => {
                    return serde_json::to_string(&json!({
                        "ok": false,
                        "error": e,
                        "hints": hints,
                    }))
                    .unwrap();
                }
            };
            if prep.schema_gated {
                if let Some((reason, detail)) = self.schema_refusal(&name, c) {
                    return ok(json!({
                        "accepted": false,
                        "rejected": true,
                        "reason": reason,
                        "detail": detail,
                        "proposal": Value::Null,
                        "hints": hints,
                    }));
                }
            }
            match c.preflight(&prep.event, &self.author) {
                None => ok(json!({
                    "accepted": true,
                    "would_append": prep.event["type"],
                    "hints": hints,
                })),
                Some(r) => ok(json!({
                    "accepted": false,
                    "rejected": true,
                    "reason": r.reason.as_str(),
                    "detail": r.detail,
                    "proposal": r.proposal,
                    "hints": hints,
                })),
            }
        }) {
            Ok(s) => s,
            Err(e) => err(e),
        }
    }
}

#[::rmcp::tool_handler(
    name = "bonsai-mcp",
    instructions = "Bonsai is the local-first knowledge store — independent Trunks (research, projects, system, personal, agents), each its own CAS + log. Start with `orient` for the authority preset, the governing schema (how to conceive of and interact with the scope), the convention audit, and the topic map — or `schema` for a single scope. Always pass `trunk` explicitly: it defaults to BONSAI_TRUNK (currently `agents`), so a bare read returns only that Trunk; use `trunk:\"all\"` to search across Trunks. The one exception is `recent_activity` (what changed since a time): it defaults to every Trunk; use it after `orient` to catch up. `view` resolves a digest, source URI, or topic name; `view <topic>` also lists its filed members. `show` accepts the same handles (digest, source URI, or unique prefix) and reads the bytes. `search` marks each hit `current` so a superseded version is visible. `links` answers who grounds what (evidence in and out); `history` lists a document's versions; `verify` is a chain/content health check; `stale_evidence` lists standing groundings whose cited target has drifted from its current head; `view`/`show` add a warn-only `freshness` field for notes mirrored from the vault. A cite must name the current head of a document — a superseded version is refused (`cite-target-stale`); pass `historical` with `reason_text` to cite an old version deliberately. Writes are gate-mediated — a refusal is a successful result carrying `accepted:false` (plus a `proposal` hash when queued for approval), never a protocol error; `preflight` runs the same gate check on a prospective write without appending it. Read a Trunk's `_root` schema before writing to it: agent writes to a Trunk with a `_root` schema are refused (`schema-unread`, then `schema-stale` after the schema changes) until a single-Trunk `schema` or `orient` read of that Trunk records the current head — a cross-Trunk `trunk:\"all\"` row is a map, not the schema. Schema-kind arrivals and `withdraw` are exempt. When recording knowledge, pick the form and cite per `~/bonsai/docs/agent-guide.md` (`Which form?`, fact keys `domain.aspect`, whole-document cite by default — a span only for contested or research claims); reuse an existing fact key before writing a new one."
)]
impl ::rmcp::ServerHandler for BonsaiServer {}
