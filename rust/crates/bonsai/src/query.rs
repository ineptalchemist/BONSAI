//! Resolve human references to fold and log objects: ids, unique names, digest
//! prefixes, spans, source URIs, and event hashes. Deterministic; refuses
//! ambiguity rather than guessing.

use bonsai_substrate::identity::py_repr_str;
use std::collections::HashMap;

use bonsai_projection::fold::{Artifact, Fold};
use bonsai_substrate::events::{EventType, FactKind, RejectReason};
use bonsai_substrate::identity::Span;
use bonsai_substrate::log::{Event, Log};
use serde_json::Value;

use crate::Contract;

use crate::error::{short, CliError};

const PREFIX_MIN: usize = 4;

/// Blob length for a digest, or a user-facing error when absent.
fn blob_size(contract: &Contract, digest: &str) -> Result<usize, CliError> {
    contract
        .blob_size(digest)
        .ok_or_else(|| CliError(format!("no blob {} in the CAS", short(digest, false))))
}

/// Python ``mimetypes.guess_type`` (strict table subset). ``mime`` is chained, so
/// this must match CPython 3.12's ``types_map`` for the extensions it covers;
/// the full table is not vendored (see the port plan's known approximations).
pub fn guess_mime(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    Some(match ext.as_str() {
        "md" | "markdown" => "text/markdown",
        "txt" | "c" | "h" | "bat" | "ksh" | "pl" => "text/plain",
        "py" => "text/x-python",
        "pyc" => "application/x-python-code",
        "sh" => "application/x-sh",
        "json" => "application/json",
        "xml" => "text/xml",
        "xsl" | "rdf" => "application/xml",
        "rst" => "text/x-rst",
        "tex" => "text/x-tex",
        "srt" => "application/x-subrip",
        "tsv" => "text/tab-separated-values",
        "vtt" => "text/vtt",
        "vcf" => "text/vcard",
        "eml" => "message/rfc822",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" | "jpe" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "tiff" | "tif" => "image/tiff",
        "ico" => "image/x-icon",
        "heic" => "image/heic",
        "avif" => "image/avif",
        "svg" | "svgz" => "image/svg+xml",
        "mp4" => "video/mp4",
        "mov" | "qt" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mpeg" | "mpg" | "m1v" | "mpa" | "mpe" => "video/mpeg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/x-wav",
        "webm" => "video/webm",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        "zip" => "application/zip",
        "tar" | "gtar" | "tgz" => "application/x-tar",
        "tbz2" => "application/x-bzip2",
        "txz" => "application/x-xz",
        "xls" => "application/vnd.ms-excel",
        "doc" => "application/msword",
        "ppt" => "application/vnd.ms-powerpoint",
        "ps" | "ai" | "eps" => "application/postscript",
        "swf" => "application/x-shockwave-flash",
        "exe" | "bin" | "so" | "o" | "dll" => "application/octet-stream",
        _ => return None,
    })
}

fn is_hex_prefix(value: &str) -> bool {
    value.len() >= PREFIX_MIN && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn matches_id(reference: &str, ident: &str) -> bool {
    reference == ident || (is_hex_prefix(reference) && ident.starts_with(&reference.to_lowercase()))
}

pub fn topic_matches(folded: &Fold, reference: &str) -> Vec<String> {
    let mut exact: Vec<String> = folded
        .topics
        .iter()
        .filter(|(id, t)| reference == id.as_str() || t.name.as_deref() == Some(reference))
        .map(|(id, _)| id.clone())
        .collect();
    for (name, topic_id) in &folded.names {
        if name == reference && folded.topics.contains_key(topic_id) && !exact.contains(topic_id) {
            exact.push(topic_id.clone());
        }
    }
    if !exact.is_empty() {
        exact.sort();
        return exact;
    }
    let lowered = reference.to_lowercase();
    let mut loose: Vec<String> = folded
        .topics
        .iter()
        .filter(|(_, t)| {
            t.name
                .as_deref()
                .map(|n| n.to_lowercase() == lowered)
                .unwrap_or(false)
        })
        .map(|(id, _)| id.clone())
        .collect();
    for (name, topic_id) in &folded.names {
        if name.to_lowercase() == lowered
            && folded.topics.contains_key(topic_id)
            && !loose.contains(topic_id)
        {
            loose.push(topic_id.clone());
        }
    }
    loose.sort();
    loose
}

pub fn resolve_topic(folded: &Fold, reference: &str) -> Result<String, CliError> {
    if folded.topics.contains_key(reference) {
        return Ok(reference.to_string());
    }
    let matches = topic_matches(folded, reference);
    if matches.is_empty() {
        return Err(CliError(format!(
            "no topic matches {}",
            py_repr_str(reference)
        )));
    }
    if matches.len() > 1 {
        return Err(CliError(format!(
            "ambiguous topic {}; candidates: {}",
            py_repr_str(reference),
            matches.join(", ")
        )));
    }
    Ok(matches[0].clone())
}

pub fn uri_key<T>(
    candidates: &HashMap<String, T>,
    reference: &str,
    missing_ok: bool,
) -> Result<Option<String>, CliError> {
    if candidates.contains_key(reference) {
        return Ok(Some(reference.to_string()));
    }
    let suffix: Vec<String> = candidates
        .keys()
        .filter(|uri| uri.ends_with(&format!("/{reference}")))
        .cloned()
        .collect();
    let mut suffix = suffix;
    suffix.sort();
    if suffix.len() > 1 {
        let mut lines = vec![format!(
            "{} source uris match {}:",
            suffix.len(),
            py_repr_str(reference)
        )];
        lines.extend(suffix.iter().map(|uri| format!("  {uri}")));
        lines.push("pass the full uri".to_string());
        return Err(CliError(lines.join("\n")));
    }
    if suffix.is_empty() {
        if missing_ok {
            return Ok(None);
        }
        return Err(CliError(format!(
            "no live artifact source matches {}",
            py_repr_str(reference)
        )));
    }
    Ok(Some(suffix[0].clone()))
}

fn artifact_by_uri<'a>(folded: &'a Fold, reference: &str) -> Option<&'a Artifact> {
    let mut by_uri: HashMap<String, Vec<&Artifact>> = HashMap::new();
    for artifact in folded.artifacts.values() {
        if let Some(uri) = &artifact.source_uri {
            by_uri.entry(uri.clone()).or_default().push(artifact);
        }
    }
    let uri = uri_key(&by_uri, reference, true).ok().flatten()?;
    by_uri[&uri].iter().max_by_key(|a| a.seq).copied()
}

fn live_item_ids(folded: &Fold, artifacts_only: bool) -> Vec<String> {
    let mut ids: Vec<String> = folded.artifacts.keys().cloned().collect();
    if !artifacts_only {
        ids.extend(folded.beliefs.keys().cloned());
        ids.extend(
            folded
                .facts
                .iter()
                .filter(|((kind, _), _)| {
                    matches!(
                        kind,
                        FactKind::Value | FactKind::Choice | FactKind::Decision
                    )
                })
                .map(|((_, claim_id), _)| claim_id.clone()),
        );
    }
    ids.sort();
    ids.dedup();
    ids
}

pub fn match_digest_prefix(
    candidates: &[String],
    reference: &str,
    noun: &str,
) -> Result<String, CliError> {
    let lowered = reference.to_lowercase();
    let mut matches: Vec<String> = candidates
        .iter()
        .filter(|d| d.starts_with(&lowered))
        .cloned()
        .collect();
    matches.sort();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    if matches.is_empty() {
        return Err(CliError(format!(
            "no live {noun} digest matches {}",
            py_repr_str(reference)
        )));
    }
    let mut lines = vec![format!(
        "{} live {noun} digests match {}; pass more characters:",
        matches.len(),
        py_repr_str(reference)
    )];
    lines.extend(matches.iter().map(|d| format!("  {d}")));
    Err(CliError(lines.join("\n")))
}

pub fn live_arrivals_by_uri(log: &Log) -> HashMap<String, Vec<(u64, String)>> {
    let dead = log.withdrawn();
    let mut by_uri: HashMap<String, HashMap<String, u64>> = HashMap::new();
    for event in log.events() {
        if event.event_type == EventType::ArtifactArrived && !dead.contains(&event.hash) {
            if let Some(uri) = event.payload.get("source_uri").and_then(Value::as_str) {
                if !uri.is_empty() {
                    let digest = event.payload["sha256"].as_str().unwrap_or("").to_string();
                    by_uri
                        .entry(uri.to_string())
                        .or_default()
                        .insert(digest, event.seq);
                }
            }
        }
    }
    let mut out = HashMap::new();
    for (uri, digests) in by_uri {
        let mut arrivals: Vec<(u64, String)> = digests.into_iter().map(|(d, s)| (s, d)).collect();
        arrivals.sort();
        out.insert(uri, arrivals);
    }
    out
}

/// The most recent *live* arrival digest per source_uri.
pub fn latest_arrivals(log: &Log) -> HashMap<String, String> {
    live_arrivals_by_uri(log)
        .into_iter()
        .map(|(uri, arrivals)| (uri, arrivals.last().unwrap().1.clone()))
        .collect()
}

pub fn head_digest(
    folded: &Fold,
    live: &HashMap<String, Vec<(u64, String)>>,
    uri: &str,
) -> Result<String, CliError> {
    let arrivals = live.get(uri).ok_or_else(|| {
        CliError(format!(
            "no live artifact for source uri {}",
            py_repr_str(uri)
        ))
    })?;
    let mut digests: Vec<&String> = arrivals.iter().map(|(_, d)| d).collect();
    digests.dedup();
    let current: Vec<&String> = digests
        .into_iter()
        .filter(|d| folded.artifacts.get(*d).map(|a| a.current).unwrap_or(false))
        .collect();
    if current.len() == 1 {
        return Ok(current[0].clone());
    }
    if current.len() > 1 {
        let mut lines = vec![format!(
            "{} current heads for {}; pass a digest:",
            current.len(),
            py_repr_str(uri)
        )];
        lines.extend(current.iter().map(|d| format!("  {d}")));
        lines.push("view/history show the versions".to_string());
        return Err(CliError(lines.join("\n")));
    }
    // No current head: the document is in a contradictory fork (e.g. a rollback
    // that re-arrived old bytes over a newer version). Do not resolve to a
    // version the gate would refuse; name the state instead.
    Err(CliError(format!(
        "no current version of {} — the document was rolled back or forked; pass a digest with `historical`, or withdraw the conflicting arrival",
        py_repr_str(uri)
    )))
}

pub fn resolve_item(
    folded: &Fold,
    reference: &str,
    artifacts_only: bool,
    live_by_uri: Option<&HashMap<String, Vec<(u64, String)>>>,
) -> Result<String, CliError> {
    let ids = live_item_ids(folded, artifacts_only);
    let hex = is_hex_prefix(reference);
    let lowered = if hex {
        reference.to_lowercase()
    } else {
        reference.to_string()
    };
    if reference.len() == 64 && hex && ids.contains(&lowered) {
        return Ok(lowered);
    }
    if hex && reference.len() < 64 {
        return match_digest_prefix(&ids, reference, "item");
    }
    if let Some(live) = live_by_uri {
        if let Some(uri) = uri_key(live, reference, true)? {
            return head_digest(folded, live, &uri);
        }
    }
    let kinds = if artifacts_only {
        "artifact"
    } else {
        "artifact, belief, or fact"
    };
    Err(CliError(format!(
        "unresolved item: no live {kinds} matches {}",
        py_repr_str(reference)
    )))
}

pub fn resolve_event_hash(log: &Log, spec: &str) -> Result<String, CliError> {
    if log.get_by_hash(spec).is_some() {
        return Ok(spec.to_string());
    }
    if !is_hex_prefix(spec) {
        return Err(CliError(format!(
            "not an event hash or unique prefix: {}",
            py_repr_str(spec)
        )));
    }
    let lowered = spec.to_lowercase();
    let mut matches: Vec<String> = log
        .events()
        .iter()
        .filter(|e| e.hash.starts_with(&lowered))
        .map(|e| e.hash.clone())
        .collect();
    matches.sort();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    if matches.is_empty() {
        return Err(CliError(format!(
            "no event hash starts with {}",
            py_repr_str(spec)
        )));
    }
    let mut lines = vec![format!(
        "{} event hashes start with {}; pass more characters:",
        matches.len(),
        py_repr_str(spec)
    )];
    lines.extend(matches.iter().map(|h| format!("  {h}")));
    Err(CliError(lines.join("\n")))
}

pub fn resolve_blob_digest(folded: &Fold, spec: &str) -> Result<String, CliError> {
    if spec.len() == 64 && is_hex_prefix(spec) {
        return Ok(spec.to_string());
    }
    if !is_hex_prefix(spec) {
        return Err(CliError(format!(
            "not a digest or unique digest prefix: {}",
            py_repr_str(spec)
        )));
    }
    let mut candidates: Vec<String> = folded.artifacts.keys().cloned().collect();
    candidates.extend(folded.beliefs.keys().cloned());
    candidates.sort();
    candidates.dedup();
    let lowered = spec.to_lowercase();
    let matches: Vec<String> = candidates
        .into_iter()
        .filter(|d| d.starts_with(&lowered))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].clone());
    }
    if matches.is_empty() {
        return Err(CliError(format!(
            "no live artifact or belief digest starts with {}",
            py_repr_str(spec)
        )));
    }
    let mut lines = vec![format!(
        "{} live digests start with {}; pass more characters:",
        matches.len(),
        py_repr_str(spec)
    )];
    lines.extend(matches.iter().map(|d| format!("  {d}")));
    Err(CliError(lines.join("\n")))
}

pub fn span_from_spec(contract: &Contract, folded: &Fold, spec: &str) -> Result<Span, CliError> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() > 3 {
        return Err(CliError(format!(
            "bad span {} (expected HASH[:OFFSET[:LENGTH]])",
            py_repr_str(spec)
        )));
    }
    let digest = resolve_blob_digest(folded, parts[0])?;
    let offset = if parts.len() > 1 && !parts[1].is_empty() {
        parts[1].parse::<i64>().map_err(|_| {
            CliError(format!(
                "bad span {} (offsets must be integers)",
                py_repr_str(spec)
            ))
        })?
    } else {
        0
    };
    let length = if parts.len() > 2 && !parts[2].is_empty() {
        Some(parts[2].parse::<i64>().map_err(|_| {
            CliError(format!(
                "bad span {} (offsets must be integers)",
                py_repr_str(spec)
            ))
        })?)
    } else {
        None
    };
    if offset < 0 || length.map(|l| l < 0).unwrap_or(false) {
        return Err(CliError(
            "span offset and length must be non-negative".into(),
        ));
    }
    let length = match length {
        Some(l) => l as usize,
        None => {
            let size = blob_size(contract, &digest)? as i64;
            let l = size - offset;
            if l < 0 {
                return Err(CliError(format!(
                    "offset {offset} is past the end of the blob"
                )));
            }
            l as usize
        }
    };
    Span::new(digest, offset as usize, length).map_err(|_| CliError("bad span".into()))
}

pub fn approved_proposals(log: &Log) -> Vec<String> {
    log.events()
        .iter()
        .filter(|e| e.event_type == EventType::Approval)
        .filter_map(|e| {
            e.payload
                .get("proposal")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// The proposals a human/root has declined (their `proposal-declined` targets).
pub fn declined_proposals(log: &Log) -> Vec<String> {
    log.events()
        .iter()
        .filter(|e| e.event_type == EventType::ProposalDeclined)
        .filter_map(|e| {
            e.payload
                .get("proposal")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// Pending proposals (`approval-required` rejections). Resolved ones —
/// approved or declined — are included only when `include_resolved` is set.
pub fn proposals(log: &Log, include_resolved: bool) -> Vec<Event> {
    let approved: std::collections::HashSet<String> = approved_proposals(log).into_iter().collect();
    let declined: std::collections::HashSet<String> = declined_proposals(log).into_iter().collect();
    log.events()
        .into_iter()
        .filter(|e| {
            e.event_type == EventType::RejectedClaim
                && e.payload.get("reason").and_then(Value::as_str)
                    == Some(RejectReason::ApprovalRequired.as_str())
                && (include_resolved
                    || (!approved.contains(&e.hash) && !declined.contains(&e.hash)))
        })
        .collect()
}

pub fn embedded_event(proposal: &Event) -> Value {
    proposal
        .payload
        .get("event")
        .cloned()
        .unwrap_or(Value::Object(Default::default()))
}

pub fn embedded_payload(proposal: &Event) -> Value {
    embedded_event(proposal)
        .get("payload")
        .cloned()
        .unwrap_or(Value::Object(Default::default()))
}

pub fn proposal_label(proposal: &Event) -> String {
    let embedded = embedded_event(proposal);
    let payload = embedded_payload(proposal);
    let mut bits = vec![embedded
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string()];
    if let Some(kind) = payload.get("kind").and_then(Value::as_str) {
        bits.push(kind.to_string());
    }
    if let Some(preset) = payload.get("agent").and_then(Value::as_str) {
        bits.push(preset.to_string());
    }
    if let Some(uri) = payload.get("source_uri").and_then(Value::as_str) {
        bits.push(uri.to_string());
    } else if let Some(sha) = payload.get("sha256").and_then(Value::as_str) {
        bits.push(short(sha, false));
    }
    bits.join(", ")
}

/// Resolve a navigation reference to ``(kind, object)``. Returns a small
/// enum-free representation: the resolved kind string and the item's identity.
pub enum Resolved {
    Topic { id: String },
    Belief { digest: String },
    Artifact { digest: String },
    Fact { kind: FactKind, claim_id: String },
}

pub fn resolve_ref(
    folded: &Fold,
    reference: &str,
    kind_hint: Option<&str>,
    fact_kind: Option<&str>,
    collapse_facts: bool,
) -> Result<Resolved, CliError> {
    let mut matches: Vec<(String, String)> = Vec::new(); // (kind, identity)
    fn add(matches: &mut Vec<(String, String)>, kind: &str, id: &str) {
        if !matches.iter().any(|(k, i)| k == kind && i == id) {
            matches.push((kind.to_string(), id.to_string()));
        }
    }

    let effective_hint = if fact_kind.is_some() {
        if kind_hint.is_some() && kind_hint != Some("fact") {
            return Err(CliError(
                "--fact-kind applies to facts; use --type fact or drop --type".into(),
            ));
        }
        Some("fact")
    } else {
        kind_hint
    };

    if effective_hint.is_none() || effective_hint == Some("topic") {
        for topic_id in topic_matches(folded, reference) {
            add(&mut matches, "topic", &topic_id);
        }
    }
    if effective_hint.is_none() || effective_hint == Some("belief") {
        for digest in folded.beliefs.keys() {
            if matches_id(reference, digest.as_str()) {
                add(&mut matches, "belief", digest);
            }
        }
    }
    if effective_hint.is_none() || effective_hint == Some("artifact") {
        for digest in folded.artifacts.keys() {
            if matches_id(reference, digest.as_str()) {
                add(&mut matches, "artifact", digest);
            }
        }
    }
    if effective_hint.is_none() || effective_hint == Some("fact") {
        for ((fkind, claim_id), fact) in &folded.facts {
            if effective_hint.is_none() && matches!(fkind, FactKind::Name | FactKind::Track) {
                continue;
            }
            if let Some(fk) = fact_kind {
                if FactKind::from_str(fk) != Some(*fkind) {
                    continue;
                }
            }
            if fact.claim == reference || matches_id(reference, claim_id.as_str()) {
                // Include the fact kind in the identity: two facts sharing a
                // claim id with different kinds are an ambiguity, not one match.
                add(
                    &mut matches,
                    "fact",
                    &format!("{}:{}", fkind.as_str(), claim_id),
                );
            }
        }
    }
    if collapse_facts && !matches.is_empty() && matches.iter().all(|(k, _)| k == "fact") {
        matches.truncate(1);
    }
    if matches.is_empty() && (effective_hint.is_none() || effective_hint == Some("artifact")) {
        if let Some(artifact) = artifact_by_uri(folded, reference) {
            add(&mut matches, "artifact", &artifact.digest);
        }
    }

    if matches.len() > 1 {
        let mut lines = vec![format!(
            "ambiguous reference {}; it matches:",
            py_repr_str(reference)
        )];
        for (kind, id) in &matches {
            lines.push(match kind.as_str() {
                "topic" => {
                    let t = &folded.topics[id];
                    match &t.name {
                        Some(n) => format!("  topic {} \"{n}\"", t.id),
                        None => format!("  topic {}", t.id),
                    }
                }
                "belief" => format!("  belief {}", short(id, false)),
                "artifact" => {
                    let a = &folded.artifacts[id];
                    match &a.source_uri {
                        Some(u) => format!("  artifact {}  {u}", short(id, false)),
                        None => format!("  artifact {}", short(id, false)),
                    }
                }
                "fact" => {
                    let (k, cid) = id.split_once(':').unwrap_or(("?", id));
                    format!("  fact {k} {}", py_repr_str(cid))
                }
                _ => format!("  {kind} {id}"),
            });
        }
        lines.push("narrow it with --type topic|artifact|belief|fact".to_string());
        return Err(CliError(lines.join("\n")));
    }
    if matches.is_empty() {
        let wanted = match effective_hint {
            Some(k) => format!("no {k} matches"),
            None => "no record matches".to_string(),
        };
        return Err(CliError(format!("{wanted} {}", py_repr_str(reference))));
    }
    match matches[0].0.as_str() {
        "topic" => Ok(Resolved::Topic {
            id: matches[0].1.clone(),
        }),
        "belief" => Ok(Resolved::Belief {
            digest: matches[0].1.clone(),
        }),
        "artifact" => Ok(Resolved::Artifact {
            digest: matches[0].1.clone(),
        }),
        "fact" => {
            let id = matches[0].1.clone();
            let (kind_str, claim_id) = id.split_once(':').unwrap_or(("?", id.as_str()));
            let kind = FactKind::from_str(kind_str)
                .ok_or_else(|| CliError(format!("no fact matches {}", py_repr_str(reference))))?;
            Ok(Resolved::Fact {
                kind,
                claim_id: claim_id.to_string(),
            })
        }
        _ => unreachable!(),
    }
}

/// The pending proposal event hash named by exactly one selector.
pub fn resolve_proposal(
    log: &Log,
    proposal: Option<&str>,
    uri: Option<&str>,
    digest: Option<&str>,
    last: bool,
) -> Result<String, CliError> {
    if let Some(proposal) = proposal {
        return resolve_event_hash(log, proposal);
    }
    let pending = proposals(log, false);
    if pending.is_empty() {
        return Err(CliError(
            "queue empty: no proposals awaiting approval".into(),
        ));
    }
    if last {
        return Ok(pending.last().unwrap().hash.clone());
    }
    if let Some(uri) = uri {
        let mut by_uri: HashMap<String, Vec<Event>> = HashMap::new();
        for event in &pending {
            if let Some(source) = embedded_payload(event)
                .get("source_uri")
                .and_then(Value::as_str)
            {
                by_uri
                    .entry(source.to_string())
                    .or_default()
                    .push(event.clone());
            }
        }
        let keys: HashMap<String, ()> = by_uri.keys().map(|k| (k.clone(), ())).collect();
        let key = uri_key(&keys, uri, true)?.ok_or_else(|| {
            CliError(format!(
                "no pending proposal carries a source uri matching {}",
                py_repr_str(uri)
            ))
        })?;
        let matches = &by_uri[&key];
        if matches.len() > 1 {
            let mut lines = vec![format!(
                "{} pending proposals carry {}; approve by hash:",
                matches.len(),
                py_repr_str(key)
            )];
            lines.extend(
                matches
                    .iter()
                    .map(|e| format!("  {}  seq {}", &e.hash[..12], e.seq)),
            );
            return Err(CliError(lines.join("\n")));
        }
        return Ok(matches[0].hash.clone());
    }
    if let Some(digest) = digest {
        if !is_hex_prefix(digest) {
            return Err(CliError(format!(
                "not a digest or unique digest prefix: {}",
                py_repr_str(digest)
            )));
        }
        let wanted = digest.to_lowercase();
        let matches: Vec<&Event> = pending
            .iter()
            .filter(|e| {
                embedded_payload(e)
                    .get("sha256")
                    .and_then(Value::as_str)
                    .map(|s| s.starts_with(&wanted))
                    .unwrap_or(false)
            })
            .collect();
        if matches.is_empty() {
            return Err(CliError(format!(
                "no pending proposal carries a digest matching {}",
                py_repr_str(digest)
            )));
        }
        if matches.len() > 1 {
            let mut lines = vec![format!(
                "{} pending proposals match {}; pass more characters:",
                matches.len(),
                py_repr_str(digest)
            )];
            lines.extend(
                matches
                    .iter()
                    .map(|e| format!("  {}  seq {}", &e.hash[..12], e.seq)),
            );
            return Err(CliError(lines.join("\n")));
        }
        return Ok(matches[0].hash.clone());
    }
    Err(CliError(
        "name the proposal once: a hash, --uri, --digest, or --last".into(),
    ))
}
