//! bonsai: the read/write contract facade — the only surface a consumer
//! (taproot) couples to. Read side: ``fold``, ``resolve``, ``verify``,
//! ``verify_checkpoint``, plus the derived ``search``/``recall``. Write side:
//! ``put``, ``append`` — the gate decides, a consumer forwards. The CLI is a
//! thin shell over this library so it and ``bonsai-watch`` share operations.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use bonsai_projection::activity::recent_activity as recent_activity_proj;
use bonsai_projection::checkpoint::fold_to_json;
use bonsai_projection::checkpoint::{save_checkpoint, verify_checkpoint};
use bonsai_projection::conventions::{check as check_proj, check_topic as check_topic_proj};
use bonsai_projection::fold::{fold, Fold, Link};
use bonsai_projection::kgraph::knowledge_graph as knowledge_graph_proj;
use bonsai_projection::kgraph::topic_graph as topic_graph_proj;
pub use bonsai_projection::kgraph::{local_graph, store_counts};
use bonsai_projection::schema::{
    effective_schema as effective_schema_proj, schema_filings as schema_filings_proj,
    schema_for as schema_for_proj, store_schema as store_schema_proj,
};
use bonsai_projection::stale::{link_staleness, stale_evidence as stale_evidence_proj};
use bonsai_retrieval::recall::{recall as recall_records, Rated};
use bonsai_retrieval::search::{search as search_records, Hit};
use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::EventType;
use bonsai_substrate::log::{Log, SharedMode};
use serde_json::Value;

use crate::cross::{CrossResolver, CrossStatus, ResolveContext};

/// Longest node excerpt the knowledge graph carries for artifacts and beliefs.
const GRAPH_EXCERPT_CHARS: usize = 180;

/// A single-line preview of text: whitespace collapsed, cut at `limit` chars
/// with an ellipsis when longer. `None` for blank content.
fn text_excerpt(text: &str, limit: usize) -> Option<String> {
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for word in text.split_whitespace() {
        if !out.is_empty() {
            if count >= limit {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= limit {
                truncated = true;
                break;
            }
            out.push(ch);
            count += 1;
        }
        if truncated {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        if truncated {
            out.push('…');
        }
        Some(out)
    }
}

/// The read/write split over a CAS and a Log.
pub struct Contract {
    cas: Cas,
    log: Log,
}

impl Contract {
    pub fn new(path: impl AsRef<Path>, cas: Cas) -> Contract {
        Contract {
            cas: cas.clone(),
            log: Log::new(path, cas),
        }
    }

    /// Open the store rooted at ``root`` (``root/log.db`` + ``root/cas``).
    pub fn open(root: impl AsRef<Path>) -> Contract {
        Contract::open_with_mode(root, SharedMode::Auto)
    }

    /// Open the store rooted at ``root`` with an explicit shared-mode choice.
    pub fn open_with_mode(root: impl AsRef<Path>, shared_mode: SharedMode) -> Contract {
        let root = root.as_ref();
        let cas = Cas::local(root.join("cas"));
        Contract {
            cas: cas.clone(),
            log: Log::with_mode(root.join("log.db"), cas, shared_mode),
        }
    }

    /// Open the store rooted at ``root`` with shared (setgid) modes forced,
    /// even when its parent directory is not setgid.
    pub fn open_shared(root: impl AsRef<Path>) -> Contract {
        Contract::open_with_mode(root, SharedMode::Shared)
    }

    /// Open an existing store read-only: no DDL, no permission changes, no
    /// write lock. A GET through this handle has no filesystem side effects and
    /// never blocks a writer. Errors when the store cannot be opened read-only.
    pub fn open_readonly(root: impl AsRef<Path>) -> Result<Contract, String> {
        let root = root.as_ref();
        let cas = Cas::local(root.join("cas"));
        let log = Log::open_readonly(root.join("log.db"), cas.clone())
            .map_err(|e| format!("cannot open {} read-only: {e}", root.display()))?;
        Ok(Contract { cas, log })
    }

    /// The blob's length in bytes, when the digest is present.
    pub fn blob_size(&self, digest: &str) -> Option<usize> {
        self.resolve(digest).map(|b| b.len())
    }

    pub fn cas(&self) -> &Cas {
        &self.cas
    }

    pub fn log(&self) -> &Log {
        &self.log
    }

    // ------------------------------------------------------------ read side

    /// The fold of the log prefix ``[0..seq]`` (inclusive); None folds all.
    pub fn fold(&self, seq: Option<u64>) -> Fold {
        fold(&self.log, seq)
    }

    /// The fold as JSON-native data — the checkpoint's own rendering.
    pub fn fold_json(&self, seq: Option<u64>) -> Value {
        fold_to_json(&self.fold(seq))
    }

    /// The full knowledge graph as graph-native JSON: typed `nodes` (topics,
    /// artifacts, beliefs, facts) and typed `edges` (subtopic, see-also, filed,
    /// supports, contradicts, supersedes, cites). Deterministic for one fold.
    /// Belief labels are enriched with the first line of their text — the fold
    /// carries only digests — read from the CAS. Artifact and belief nodes also
    /// carry an `excerpt` of their text so the viewer can preview a topic's
    /// members without fetching each blob separately.
    pub fn knowledge_graph(&self, seq: Option<u64>, full: bool) -> Value {
        let folded = self.fold(seq);
        let mut graph = knowledge_graph_proj(&folded, full);
        let limit = if full { 120 } else { 48 };
        if let Some(nodes) = graph.get_mut("nodes").and_then(Value::as_array_mut) {
            for node in nodes.iter_mut() {
                let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
                if kind != "artifact" && kind != "belief" {
                    continue;
                }
                let Some(digest) = node.get("digest").and_then(Value::as_str) else {
                    continue;
                };
                let digest = digest.to_string();
                let Some(bytes) = self.resolve(&digest) else {
                    continue;
                };
                let Some(text) = std::str::from_utf8(&bytes).ok() else {
                    continue;
                };
                if kind == "belief" {
                    let first = text
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .unwrap_or("");
                    if !first.is_empty() {
                        let label: String = first.chars().take(limit).collect();
                        if let Some(object) = node.as_object_mut() {
                            object.insert("label".into(), Value::String(label));
                        }
                    }
                }
                if let Some(excerpt) = text_excerpt(text, GRAPH_EXCERPT_CHARS) {
                    if let Some(object) = node.as_object_mut() {
                        object.insert("excerpt".into(), Value::String(excerpt));
                    }
                }
            }
        }
        graph
    }

    /// The topic DAG alone — the trunk-level graph view: topics are nodes
    /// carrying `members` counts by kind, `subtopic` and `see_also` are the
    /// only edges. Deterministic for one fold. Members are reached with
    /// [`local_graph`] over this or the full [`Contract::knowledge_graph`].
    pub fn topic_graph(&self, seq: Option<u64>, full: bool) -> Value {
        let folded = self.fold(seq);
        topic_graph_proj(&folded, full)
    }

    /// The head event's hash, or None on an empty log.
    pub fn head_hash(&self) -> Option<String> {
        self.log.head().map(|h| h.hash)
    }

    /// Serialize a checkpoint of the fold at ``seq`` (default: the whole log).
    pub fn checkpoint(&self, seq: Option<u64>) -> Vec<u8> {
        let folded = self.fold(seq);
        let anchor = if folded.seq == 0 {
            String::new()
        } else {
            self.log
                .event_at(folded.seq)
                .map(|e| e.hash)
                .unwrap_or_default()
        };
        save_checkpoint(&folded, &anchor)
    }

    /// Bytes for a digest; ``None`` when absent.
    pub fn resolve(&self, digest: &str) -> Option<Vec<u8>> {
        self.cas.get(digest).ok()
    }

    /// The exact sub-slice a span names; ``None`` when absent or out of range.
    pub fn read_span(&self, hash: &str, offset: usize, length: usize) -> Option<Vec<u8>> {
        self.cas.read_span(hash, offset, length).ok()
    }

    /// Whether the chain (and, with ``blobs``, its content) is intact.
    pub fn verify(&self, blobs: bool) -> bool {
        if !self.log.verify() {
            return false;
        }
        if !blobs {
            return true;
        }
        let mut digests: HashSet<String> = HashSet::new();
        for event in self.log.events() {
            if matches!(
                event.event_type,
                EventType::ArtifactArrived | EventType::BeliefAdded
            ) {
                if let Some(d) = event.payload.get("sha256").and_then(Value::as_str) {
                    digests.insert(d.to_string());
                }
            }
        }
        digests.iter().all(|d| self.cas.verify(d))
    }

    /// Whether a checkpoint matches a fresh re-fold of this log.
    pub fn verify_checkpoint(&self, data: &[u8]) -> bool {
        verify_checkpoint(data, &self.log)
    }

    /// The Trunk's current agent privilege preset (D85).
    pub fn policy(&mut self) -> &'static str {
        self.log.policy_preset()
    }

    /// Whether ``actor`` may author this event under the current policy.
    pub fn may_write(&mut self, actor: &str, type_: &str, relation: Option<&str>) -> bool {
        self.log.may_write(actor, type_, relation)
    }

    /// Find records matching ``query`` in a fixed order; never ranked.
    #[allow(clippy::too_many_arguments)]
    pub fn search(
        &self,
        query: &str,
        only: Option<&HashSet<&str>>,
        kinds: Option<&HashSet<&str>>,
        origins: Option<&HashSet<&str>>,
        approved: Option<bool>,
        match_: &str,
        any_terms: bool,
        case_sensitive: bool,
    ) -> Vec<Hit> {
        let folded = self.fold(None);
        let resolve = |d: &str| self.resolve(d);
        search_records(
            &folded,
            &resolve,
            query,
            only,
            kinds,
            origins,
            approved,
            match_,
            any_terms,
            case_sensitive,
        )
    }

    /// Rank records matching ``query``; candidate generation, not an answer.
    pub fn recall(
        &self,
        query: &str,
        only: Option<&HashSet<&str>>,
        kinds: Option<&HashSet<&str>>,
        require_all: bool,
    ) -> Vec<Rated> {
        let folded = self.fold(None);
        let resolve = |d: &str| self.resolve(d);
        recall_records(&folded, &resolve, query, only, kinds, require_all)
    }

    // --------------------------------------------------- schema & conventions

    /// The store-level schema (the one filed at the `_root` topic), if present.
    /// A schema tells an agent how best to conceive of and interact with its
    /// scope — a topic, a Trunk, or a group of topics. Ambiguous when two or
    /// more schema heads are filed at `_root`.
    pub fn store_schema(&self) -> Result<Option<SchemaFiling>, AmbiguousSchema> {
        store_schema_proj(&self.fold(None))
    }

    /// The single schema filed in a topic (scope = membership), if present:
    /// guidance on how best to conceive of and interact with that topic (or the
    /// group of topics it names).
    pub fn schema_for(&self, topic_id: &str) -> Result<Option<SchemaFiling>, AmbiguousSchema> {
        schema_for_proj(&self.fold(None), topic_id)
    }

    /// The schema governing a topic: its own, else the nearest ancestor's (the
    /// group's umbrella, then `_root`), with the topic it is filed at.
    pub fn effective_schema(
        &self,
        topic_id: &str,
    ) -> Result<Option<EffectiveSchema>, AmbiguousSchema> {
        effective_schema_proj(&self.fold(None), topic_id)
    }

    /// Every topic's schema filings, each resolved to its current head.
    pub fn schema_filings(&self) -> HashMap<String, Vec<SchemaFiling>> {
        schema_filings_proj(&self.fold(None))
    }

    /// The store-wide schema-convention audit. Read-only and model-free:
    /// findings carry `code`, `severity`, `subject`, and `message`.
    pub fn check(&self) -> Vec<Violation> {
        check_proj(&self.fold(None), Some(&self.log))
    }

    /// The per-topic schema audit: exactly one schema document, or a report.
    pub fn check_topic(&self, topic_id: &str) -> Vec<Violation> {
        check_topic_proj(&self.fold(None), topic_id)
    }

    /// Recent activity over the log tail: a derived projection (nothing stored).
    /// Collapses in-window events to one row per entity, resolved to its head.
    pub fn recent_activity(&self, opts: &ActivityOpts) -> Result<Value, String> {
        recent_activity_proj(&self.log, &self.fold(None), opts)
    }

    /// Standing groundings whose cited target has drifted from its current
    /// head — the re-grounding worklist (derived; nothing stored). Historical
    /// cites are included, marked so they are not actioned. Foreign pointers
    /// add rows for non-resolved statuses (drifted-stale, target-dead,
    /// dangling); local projection rows are unchanged.
    pub fn stale_evidence(&self) -> Value {
        let folded = self.fold(None);
        let mut report = stale_evidence_proj(&self.log, &folded);
        let resolver = CrossResolver::load_best_effort();
        let foreign_rows = self.cross_stale_rows(&folded, &resolver);
        if foreign_rows.is_empty() {
            return report;
        }
        if let Some(rows) = report.get_mut("rows").and_then(Value::as_array_mut) {
            rows.extend(foreign_rows);
            rows.sort_by(|a, b| {
                let key = |row: &Value| {
                    (
                        row["claim_kind"].as_str().unwrap_or("").to_string(),
                        row["claim"].as_str().unwrap_or("").to_string(),
                        row["target"].as_str().unwrap_or("").to_string(),
                        row.get("trunk")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        row.get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    )
                };
                key(a).cmp(&key(b))
            });
        }
        report
    }

    /// The full stale-evidence worklist for a Trunk: the local projection plus
    /// foreign-pointer rows (`stale_evidence`) plus deleted-vault rows
    /// (`gone_rows`), sorted by `(claim_kind, claim, target)`. Shared by MCP and
    /// the CLI so their JSON cannot drift.
    pub fn stale_evidence_for(&self, trunk: &str) -> Value {
        let mut report = self.stale_evidence();
        let gone = crate::ops::gone_rows(self.log(), &self.fold(None), trunk);
        if !gone.is_empty() {
            if let Some(rows) = report.get_mut("rows").and_then(Value::as_array_mut) {
                rows.extend(gone);
                rows.sort_by(|a, b| {
                    let ak = (
                        a["claim_kind"].as_str().unwrap_or(""),
                        a["claim"].as_str().unwrap_or(""),
                        a["target"].as_str().unwrap_or(""),
                    );
                    let bk = (
                        b["claim_kind"].as_str().unwrap_or(""),
                        b["claim"].as_str().unwrap_or(""),
                        b["target"].as_str().unwrap_or(""),
                    );
                    ak.cmp(&bk)
                });
            }
        }
        report
    }

    /// Foreign link/fact-cite rows whose resolution status is not `resolved`.
    fn cross_stale_rows(&self, folded: &Fold, resolver: &CrossResolver) -> Vec<Value> {
        let mut rows: Vec<Value> = Vec::new();
        let fact_claims: HashSet<&str> =
            folded.facts.values().map(|f| f.claim_id.as_str()).collect();

        let push_row = |claim: &str,
                        claim_kind: &str,
                        span: &Span,
                        seq: u64,
                        fact_kind: Option<&str>,
                        context: ResolveContext,
                        rows: &mut Vec<Value>| {
            let res = resolver.resolve(span, context);
            if res.status == CrossStatus::Resolved {
                return;
            }
            let (disposition, dangling) = match res.status {
                CrossStatus::DriftedStale => ("re-cite", None),
                CrossStatus::TargetDead => ("target-dead", None),
                CrossStatus::Dangling => (
                    "dangling",
                    Some(res.dangling.map(|r| r.as_str()).unwrap_or("access-denied")),
                ),
                CrossStatus::Resolved => return,
            };
            let mut row = serde_json::json!({
                "claim": claim,
                "claim_kind": claim_kind,
                "target": span.hash,
                "target_kind": res.target_kind.unwrap_or("dead"),
                "target_uri": res.target_uri,
                "current_heads": res.current_heads,
                "conflicts": [],
                "disposition": disposition,
                "event": self.log.event_at(seq).map(|e| e.hash).unwrap_or_default(),
                "seq": seq,
                "trunk": res.trunk,
                "status": res.status.as_str(),
            });
            if let Some(reason) = dangling {
                row["dangling"] = Value::String(reason.to_string());
            }
            if let Some(kind) = fact_kind {
                row["fact_kind"] = Value::String(kind.to_string());
                row["citable"] = Value::Bool(
                    !row["current_heads"]
                        .as_array()
                        .map(|a| a.is_empty())
                        .unwrap_or(true),
                );
            }
            rows.push(row);
        };

        for link in &folded.links {
            if link.target.is_local() {
                continue;
            }
            let claim_kind = if folded.beliefs.contains_key(&link.claim) {
                "belief"
            } else if fact_claims.contains(link.claim.as_str()) {
                "fact"
            } else {
                continue;
            };
            let historical = self
                .log
                .event_at(link.seq)
                .map(|e| {
                    e.payload
                        .get("historical")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            push_row(
                &link.claim,
                claim_kind,
                &link.target,
                link.seq,
                None,
                ResolveContext::Link {
                    relation: link.relation,
                    historical,
                },
                &mut rows,
            );
        }
        for fact in folded.facts.values() {
            let Some(cites) = &fact.cites else {
                continue;
            };
            for span in cites {
                if span.is_local() {
                    continue;
                }
                push_row(
                    &fact.claim_id,
                    "fact",
                    span,
                    fact.seq,
                    Some(fact.kind.as_str()),
                    ResolveContext::FactCite,
                    &mut rows,
                );
            }
        }
        rows
    }

    /// Outgoing and incoming evidence links anchored at a belief, artifact, or
    /// fact — the "who grounds what" question. Mirrors `bonsai links --json`;
    /// a topic has no link anchor (use ``view``). Incoming rows only include
    /// local pointers; foreign rows resolve read-only against the cited Trunk.
    pub fn links(&self, reference: &str, kind_hint: Option<&str>) -> Result<Value, String> {
        let folded = self.fold(None);
        let resolved = crate::query::resolve_ref(&folded, reference, kind_hint, None, true)
            .map_err(|e| e.to_string())?;
        let (anchor, type_) = match resolved {
            crate::query::Resolved::Topic { .. } => {
                return Err(
                    "links works for a belief, artifact, or fact; use `view` for a topic".into(),
                )
            }
            crate::query::Resolved::Belief { digest } => (digest, "belief"),
            crate::query::Resolved::Artifact { digest } => (digest, "artifact"),
            crate::query::Resolved::Fact { claim_id, .. } => (claim_id, "fact"),
        };
        let resolver = CrossResolver::load_best_effort();
        let outgoing: Vec<Value> = folded
            .links
            .iter()
            .filter(|l| l.claim == anchor)
            .map(|l| self.link_json(l, &folded, &resolver))
            .collect();
        let incoming: Vec<Value> = folded
            .links
            .iter()
            .filter(|l| l.target.is_local() && l.target.hash == anchor)
            .map(|l| self.link_json(l, &folded, &resolver))
            .collect();
        Ok(serde_json::json!({
            "seq": folded.seq,
            "ref": anchor,
            "type": type_,
            "outgoing": outgoing,
            "incoming": incoming,
        }))
    }

    /// One evidence link rendered the way `bonsai links --json` renders it.
    fn link_json(&self, link: &Link, folded: &Fold, resolver: &CrossResolver) -> Value {
        let historical = self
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
            let mut value = serde_json::json!({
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
                value["target_sensitivity"] = serde_json::json!({ "level": level });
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
        let (stale, current_heads) = link_staleness(folded, link);
        serde_json::json!({
            "claim": link.claim,
            "relation": link.relation.as_str(),
            "target": link.target.to_pointer(),
            "target_kind": link.target_kind.map(|k| k.as_str()),
            "target_type": if target_type.is_empty() { Value::Null } else { Value::String(target_type.to_string()) },
            "stale": stale,
            "historical": historical,
            "current_heads": current_heads,
            "excerpt": self.span_text(&link.target, 120),
            "author": link.author,
            "event_seq": link.seq,
        })
    }

    /// Whitespace-collapsed text of a local span, clipped to ``limit`` chars.
    fn span_text(&self, span: &Span, limit: usize) -> String {
        if !span.is_local() {
            return "(foreign target unavailable)".to_string();
        }
        match self.read_span(&span.hash, span.offset, span.length) {
            Some(data) => {
                let text = String::from_utf8_lossy(&data)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if text.chars().count() > limit {
                    format!("{}...", text.chars().take(limit).collect::<String>())
                } else {
                    text
                }
            }
            None => "(blob missing from the CAS)".to_string(),
        }
    }

    /// Version history for an artifact source URI: every arrival, newest first,
    /// each with its seq/created_at/digest/size and whether it is the current
    /// head. A bare filename resolves by unique path suffix; ambiguity lists the
    /// candidates.
    pub fn history(&self, uri: &str) -> Result<Value, String> {
        let folded = self.fold(None);
        let events = self.log.events();
        let mut candidates: Vec<String> = events
            .iter()
            .filter(|e| e.event_type == EventType::ArtifactArrived)
            .filter_map(|e| e.payload.get("source_uri").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        candidates.sort();
        candidates.dedup();
        let target = if candidates.iter().any(|u| u == uri) {
            uri.to_string()
        } else {
            let suffix = format!("/{uri}");
            let matches: Vec<&String> =
                candidates.iter().filter(|u| u.ends_with(&suffix)).collect();
            match matches.len() {
                1 => matches[0].clone(),
                0 => return Err(format!("no recorded source matches {uri:?}")),
                n => {
                    return Err(format!(
                        "{n} sources match {uri:?}: {}",
                        matches
                            .iter()
                            .map(|u| u.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
        };
        let mut versions: Vec<Value> = events
            .iter()
            .filter(|e| e.event_type == EventType::ArtifactArrived)
            .filter(|e| {
                e.payload.get("source_uri").and_then(Value::as_str) == Some(target.as_str())
            })
            .map(|e| {
                let digest = e
                    .payload
                    .get("sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                serde_json::json!({
                    "seq": e.seq,
                    "created_at": e.created_at,
                    "digest": digest,
                    "size": e.payload.get("size").and_then(Value::as_i64),
                    "current": folded
                        .artifacts
                        .get(&digest)
                        .map(|a| a.current)
                        .unwrap_or(false),
                })
            })
            .collect();
        versions.sort_by(|a, b| b["seq"].as_u64().cmp(&a["seq"].as_u64()));
        Ok(serde_json::json!({ "uri": target, "versions": versions }))
    }

    // ----------------------------------------------------------- write side

    /// Store bytes in the CAS; returns the digest.
    pub fn put(&self, data: &[u8]) -> String {
        self.cas.put(data)
    }

    /// Relay a write to the gate. The gate decides; refusals are recorded.
    pub fn append(&mut self, event: &Value, author: &str) -> AppendResult {
        self.log.append(event, author)
    }

    /// Whether a write would be accepted, without appending or recording.
    pub fn preflight(
        &mut self,
        event: &Value,
        author: &str,
    ) -> Option<bonsai_substrate::log::Reject> {
        self.log.preflight(event, author)
    }

    /// Record an approval-preflight refusal the caller determined.
    pub fn record_refusal(
        &mut self,
        event: &Value,
        author: &str,
        reason: bonsai_substrate::events::RejectReason,
        detail: Option<&str>,
    ) -> AppendResult {
        self.log.record_refusal(event, author, reason, detail)
    }
}

pub use bonsai_projection::activity::ActivityOpts;
pub use bonsai_projection::conventions::Violation;
pub use bonsai_projection::fold::{membership_key, Fold as ContractFold};
pub use bonsai_projection::schema::{AmbiguousSchema, EffectiveSchema, SchemaFiling};
pub use bonsai_retrieval::recall::Rated as RecallRated;
pub use bonsai_retrieval::search::Hit as SearchHit;
pub use bonsai_substrate::identity::{is_canonical_number, is_digest, Span};
pub use bonsai_substrate::log::AppendResult;
pub use bonsai_substrate::trunk::{default_config_path, valid_name, TrunkRegistry};

pub mod cli;
pub mod cross;
pub mod error;
pub mod ops;
pub mod pyjson;
pub mod query;

#[cfg(test)]
mod tests {
    use super::*;
    use bonsai_substrate::log::AppendResult;

    fn temp_store(name: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("bonsai-contract-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn contract_round_trip() {
        let dir = temp_store("smoke");
        let cas = Cas::local(dir.join("cas"));
        let mut contract = Contract::new(dir.join("log.db"), cas);
        let digest = contract.put(b"hello world");
        let event = serde_json::json!({
            "type": "artifact-arrived",
            "payload": {"sha256": digest, "source_uri": "vault/x.md", "kind": "note"},
        });
        match contract.append(&event, "human") {
            AppendResult::Accept(_) => {}
            AppendResult::Reject(r) => panic!("unexpected reject: {:?}", r.reason),
        }
        assert!(contract.verify(true));
        assert_eq!(contract.fold(None).artifacts.len(), 1);
        let cp = contract.checkpoint(None);
        assert!(contract.verify_checkpoint(&cp));
        assert_eq!(
            contract
                .search("hello", None, None, None, None, "terms", false, false)
                .len(),
            1
        );
    }

    #[test]
    fn graph_excerpts_artifact_and_belief_text() {
        let dir = temp_store("excerpts");
        let cas = Cas::local(dir.join("cas"));
        let mut contract = Contract::new(dir.join("log.db"), cas);
        let artifact_text = "A short note about retrieval.\n\nIt spans lines and   spaces.";
        let artifact = contract.put(artifact_text.as_bytes());
        let belief_text = "Mixing tasks hurts retrieval quality.";
        let belief = contract.put(belief_text.as_bytes());
        let binary = contract.put(&[0x00, 0xff, 0x80, 0x81]);
        for event in [
            serde_json::json!({
                "type": "artifact-arrived",
                "payload": {"sha256": artifact, "source_uri": "vault/note.md", "kind": "note"},
            }),
            serde_json::json!({
                "type": "artifact-arrived",
                "payload": {"sha256": binary, "source_uri": "vault/data.bin", "kind": "source"},
            }),
            serde_json::json!({
                "type": "belief-added",
                "payload": {"sha256": belief},
            }),
        ] {
            assert!(matches!(
                contract.append(&event, "human"),
                AppendResult::Accept(_)
            ));
        }

        let graph = contract.knowledge_graph(None, true);
        let nodes = graph["nodes"].as_array().expect("nodes");
        let by_uri = |uri: &str| {
            nodes
                .iter()
                .find(|node| node.get("source_uri").and_then(Value::as_str) == Some(uri))
                .unwrap_or_else(|| panic!("missing node for {uri}"))
        };
        let note = by_uri("vault/note.md");
        assert_eq!(
            note.get("excerpt").and_then(Value::as_str),
            Some("A short note about retrieval. It spans lines and spaces.")
        );
        let belief_node = nodes
            .iter()
            .find(|node| node["kind"] == "belief")
            .expect("belief node");
        assert_eq!(
            belief_node.get("label").and_then(Value::as_str),
            Some(belief_text)
        );
        assert_eq!(
            belief_node.get("excerpt").and_then(Value::as_str),
            Some(belief_text)
        );
        let binary_node = by_uri("vault/data.bin");
        assert_eq!(binary_node["kind"], "artifact");
        assert!(binary_node.get("excerpt").is_none());
    }

    #[test]
    fn text_excerpt_truncates_on_char_boundary() {
        assert_eq!(text_excerpt("  \n\t ", 10), None);
        assert_eq!(text_excerpt("a  b\nc", 10).as_deref(), Some("a b c"));
        assert_eq!(
            text_excerpt("ééééé", 3).as_deref(),
            Some("ééé…"),
            "multi-byte chars are counted as chars"
        );
    }

    #[test]
    fn verify_rejects_a_corrupted_blob() {
        let dir = temp_store("verify-blobs");
        let cas = Cas::local(dir.join("cas"));
        let mut contract = Contract::new(dir.join("log.db"), cas);
        let digest = contract.put(b"hello world");
        let event = serde_json::json!({
            "type": "artifact-arrived",
            "payload": {"sha256": digest, "source_uri": "vault/x.md", "kind": "note"},
        });
        assert!(matches!(
            contract.append(&event, "human"),
            AppendResult::Accept(_)
        ));
        assert!(contract.verify(true), "a clean store verifies its blobs");

        // Flip the stored blob's bytes: the digest no longer matches, so the
        // opt-in blob check must fail. This is the whole point of `--blobs`.
        let blob = dir.join("cas").join(&digest[..2]).join(&digest[2..]);
        std::fs::write(&blob, b"tampered").expect("corrupt the blob");
        assert!(!contract.verify(true), "a tampered blob must not verify");
        assert!(contract.verify(false), "blob checking stays opt-in");
    }
}
