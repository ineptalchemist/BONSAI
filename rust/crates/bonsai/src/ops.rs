//! Library operations shared by the CLI and the watcher. The mirror's refresh
//! lives here so `bonsai refresh` and `bonsai-watch` run the exact same logic.

use std::collections::HashSet;
use std::path::Path;

use bonsai_substrate::events::{EventType, FactKind};
use bonsai_substrate::identity::sha256_hex;
use bonsai_substrate::log::AppendResult;
use bonsai_substrate::trunk::{path_for_uri, TrunkRegistry};
use serde_json::{json, Value};

use crate::error::CliError;
use crate::query::{guess_mime, latest_arrivals, live_arrivals_by_uri};
use crate::Contract;

/// Mirror every tracked source that has drifted from the disk, as the
/// ``system`` actor. Idempotent: unchanged bytes record nothing.
pub fn refresh(root: &Path, trunk: Option<&str>) -> Result<RefreshReport, CliError> {
    let registry = TrunkRegistry::load(None).map_err(|e| CliError(e.to_string()))?;
    let trunk_name = trunk
        .map(str::to_string)
        .or_else(|| std::env::var("BONSAI_TRUNK").ok())
        .or_else(|| registry.current.clone())
        .unwrap_or_default();
    let roots = registry.roots_for(&trunk_name);
    let contract = Contract::open(root);
    let folded = contract.fold(None);
    let tracked: HashSet<String> = folded
        .facts
        .iter()
        .filter(|((kind, _), _)| *kind == FactKind::Track)
        .map(|((_, _), fact)| fact.claim.clone())
        .collect();
    refresh_uris(root, &roots, tracked, &BTreeMap::new())
}

/// What one refresh pass did.
#[derive(Debug, Default)]
pub struct RefreshReport {
    /// uris that drifted and were re-arrived (superseding their head).
    pub arrived: Vec<String>,
    /// uris skipped because the content matched a credential shape; the batch
    /// still commits for the rest.
    pub skipped_secrets: Vec<(String, &'static str)>,
    /// uris whose file matches an older stored version: a rollback, which
    /// needs a withdraw first (`bonsai rewind <uri>`); nothing committed.
    pub rollbacks: Vec<String>,
    /// uris with more than one live version (a pre-existing fork).
    pub forks: Vec<String>,
}

/// The refresh core over an explicit uri set: map each uri to disk, arrive on
/// digest drift, skip secret-shaped content, pre-flight the whole batch so a
/// refusal commits nothing.
fn refresh_uris(
    root: &Path,
    roots: &BTreeMap<String, PathBuf>,
    uris: HashSet<String>,
    kinds: &BTreeMap<String, String>,
) -> Result<RefreshReport, CliError> {
    let mut report = RefreshReport::default();
    let mut contract = Contract::open(root);
    let folded = contract.fold(None);
    let latest = latest_arrivals(contract.log());
    let live = live_arrivals_by_uri(contract.log());

    let mut ordered: Vec<&String> = uris.iter().collect();
    ordered.sort();

    // Collect the arrivals first (deterministic order), then pre-flight the
    // whole batch before the first append, so a refusal commits nothing.
    let mut events: Vec<(Value, String)> = Vec::new();
    for uri in ordered {
        let Some(path) = path_for_uri(uri, roots) else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        let data = std::fs::read(&path).map_err(|e| CliError(e.to_string()))?;
        if let Some(shape) = secret_shape(&data) {
            report.skipped_secrets.push((uri.clone(), shape));
            continue;
        }
        let digest = sha256_hex(&data);
        let arrivals = live.get(uri);
        if arrivals.map(|a| a.len()).unwrap_or(0) > 1 {
            report.forks.push(uri.clone());
        }
        let head = latest.get(uri).cloned();
        if head.as_deref() == Some(digest.as_str()) {
            continue;
        }
        // The file matches an older stored version: recording it as a forward
        // supersede would close a live cycle. Report it; `bonsai rewind`
        // performs the withdraw-then-arrive.
        if head.is_some() && arrivals.is_some_and(|a| a.iter().any(|(_, d)| d == &digest)) {
            report.rollbacks.push(uri.clone());
            continue;
        }
        let inherited = head
            .as_ref()
            .and_then(|h| folded.artifacts.get(h))
            .and_then(|a| a.kind)
            .map(|k| k.as_str().to_string())
            .or_else(|| kinds.get(uri).cloned());
        let mut payload = json!({
            "sha256": contract.put(&data),
            "size": data.len(),
            "source_uri": uri.clone(),
        });
        if let Some(m) = guess_mime(path.file_name().and_then(|n| n.to_str()).unwrap_or("")) {
            payload["mime"] = Value::String(m.into());
        }
        if let Some(h) = &head {
            payload["supersedes"] = Value::String(h.clone());
        }
        if let Some(k) = &inherited {
            payload["kind"] = Value::String(k.clone());
        }
        events.push((
            json!({"type": "artifact-arrived", "payload": payload}),
            uri.clone(),
        ));
    }

    for (event, uri) in &events {
        if let Some(rej) = contract.preflight(event, "system") {
            return Err(CliError(format!(
                "mirror refused for {uri}: {}",
                rej.reason.as_str()
            )));
        }
    }
    for (event, uri) in &events {
        if let AppendResult::Reject(rej) = contract.append(event, "system") {
            return Err(CliError(format!(
                "mirror refused for {uri}: {}",
                rej.reason.as_str()
            )));
        }
        report.arrived.push(uri.clone());
    }
    Ok(report)
}

// ------------------------------------------------ Obsidian integration
//
// The ingest selection (vault → bonsai) and the read-only mirror (bonsai →
// vault), per the 2026-11-29 bonsai-watch spec. Both directions are shared
// library ops: the CLI and the watcher run the exact same code.

use std::collections::BTreeMap;
use std::path::PathBuf;

use bonsai_projection::graph::{to_mermaid, topic_graph};

/// High-confidence credential shapes (the `brain-secret-scan` port), matched
/// without a regex dependency. Returns the shape label on the first hit.
pub fn secret_shape(data: &[u8]) -> Option<&'static str> {
    fn is_token(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
    }
    /// `prefix` present, then >= min tail chars from `allowed`, and the char
    /// before the prefix is not a token char (so prose words don't merge in).
    fn after_prefix(data: &[u8], prefix: &[u8], min_tail: usize, allowed: fn(u8) -> bool) -> bool {
        let mut start = 0;
        while let Some(at) = data[start..]
            .windows(prefix.len())
            .position(|w| w == prefix)
        {
            let at = start + at;
            let boundary = at == 0 || !allowed(data[at - 1]);
            let mut tail = 0;
            while at + prefix.len() + tail < data.len() && allowed(data[at + prefix.len() + tail]) {
                tail += 1;
            }
            if boundary && tail >= min_tail {
                return true;
            }
            start = at + prefix.len();
        }
        false
    }
    let upper = data.to_ascii_uppercase();
    if after_prefix(data, b"github_pat_", 20, is_token) {
        return Some("github fine-grained PAT");
    }
    if after_prefix(data, b"gh_", 30, is_token) || after_prefix(data, b"ghp_", 30, is_token) {
        return Some("github token");
    }
    for p in [b"gho_", b"ghu_", b"ghs_", b"ghr_"] {
        if after_prefix(data, p, 30, is_token) {
            return Some("github token");
        }
    }
    if after_prefix(data, b"sk-", 32, is_token) {
        return Some("openai-style key");
    }
    if after_prefix(data, b"sk-ant-", 20, is_token) {
        return Some("anthropic key");
    }
    if after_prefix(data, b"AKIA", 16, |b| b.is_ascii_alphanumeric()) {
        return Some("aws access key id");
    }
    if after_prefix(data, b"AIza", 35, |b| {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
    }) {
        return Some("google api key");
    }
    if after_prefix(data, b"xox", 13, |b| b.is_ascii_alphanumeric() || b == b'-') {
        return Some("slack token");
    }
    // -----BEGIN [A-Z ]*PRIVATE KEY-----
    if let Some(at) = upper.windows(11).position(|w| w == b"-----BEGIN ") {
        let rest = &upper[at + 11..];
        let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        let head = &rest[..end.min(rest.len())];
        if head.ends_with(b"PRIVATE KEY-----")
            && head[..head.len() - 16]
                .iter()
                .all(|b| b.is_ascii_uppercase() || *b == b' ')
        {
            return Some("private key block");
        }
    }
    None
}

/// Paths the ingest selection never touches: VCS/obsidian internals and
/// sync-tool debris. Dot-prefixed dirs (`.stversions`, `.trash`, `.obsidian`)
/// are handled by the dot rule below.
pub fn is_junk_rel(rel: &str) -> bool {
    rel.split('/').any(|component| {
        component.starts_with('.')
            || component.contains(".sync-conflict-")
            || component.ends_with(".tmp")
    })
}

/// Glob match over a `/`-relative path: `**` spans any number of segments,
/// `*` spans within one segment, `?` is one non-separator char.
pub fn glob_match(pattern: &str, rel: &str) -> bool {
    fn seg_match(pattern: &str, text: &str) -> bool {
        // Iterative wildcard match within one segment (no '/' in either).
        let p: Vec<char> = pattern.chars().collect();
        let t: Vec<char> = text.chars().collect();
        let (mut pi, mut ti) = (0usize, 0usize);
        let (mut star, mut mark) = (None::<usize>, 0usize);
        while ti < t.len() {
            if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == '*' {
                star = Some(pi);
                pi += 1;
                mark = ti;
            } else if let Some(s) = star {
                pi = s + 1;
                mark += 1;
                ti = mark;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == '*' {
            pi += 1;
        }
        pi == p.len()
    }
    let pat: Vec<&str> = pattern.split('/').collect();
    let text: Vec<&str> = rel.split('/').collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    while pi < pat.len() {
        if pat[pi] == "**" {
            if pi == pat.len() - 1 {
                return true;
            }
            for skip in ti..=text.len() {
                if glob_tail(&pat[pi + 1..], &text[skip..]) {
                    return true;
                }
            }
            return false;
        }
        if ti >= text.len() || !seg_match(pat[pi], text[ti]) {
            return false;
        }
        pi += 1;
        ti += 1;
    }
    ti == text.len()
}

fn glob_tail(pat: &[&str], text: &[&str]) -> bool {
    if pat.len() != text.len() {
        return false;
    }
    pat.iter()
        .zip(text)
        .all(|(p, t)| t.split('/').count() == 1 && glob_match(p, t))
}

/// The first YAML frontmatter block's scalar value for `key`, unquoted and
/// trimmed. Only the opening block is parsed; a value on its own `key: value`
/// line. No YAML dependency — vault notes are machine-simple by convention.
pub fn frontmatter_scalar(text: &str, key: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let needle = format!("{key}:");
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            return None; // closing fence; the block is over
        }
        if let Some(rest) = trimmed.strip_prefix(&needle) {
            let value = rest.trim().trim_matches('"').trim_matches('\'');
            return Some(value.to_string());
        }
    }
    None
}

/// The outcome of the ingest selection scan.
#[derive(Debug, Default, PartialEq)]
pub struct Selection {
    /// Every selected uri this pass (tracked or not).
    pub selected: Vec<String>,
    /// Selected and not yet tracked: (uri, path, kind).
    pub to_track: Vec<(String, PathBuf, Option<String>)>,
    /// Tracked uris that no longer select (file still exists) — reported; the
    /// watcher stops mirroring them, a human decides on `untrack`.
    pub deselected: Vec<String>,
    /// Tracked uris whose file is gone.
    pub missing: Vec<String>,
    /// Selected files under no registered root (setup hint, never tracked).
    pub unresolvable: Vec<PathBuf>,
}

/// Scan the trunk's watch rules and diff the selection against the tracked
/// set. Folder rules select matching `.md` files; a note's own frontmatter
/// overrides the folder in both directions (`bonsai: true` opts in,
/// `bonsai: false` opts out; explicit excludes always win). Mirrors of this
/// same selection (the reverse direction's output) are never selected.
pub fn select(
    contract: &Contract,
    registry: &TrunkRegistry,
    trunk: &str,
) -> Result<Selection, CliError> {
    let mut selection = Selection::default();
    let rules = registry.watch_for(trunk);
    if rules.is_empty() {
        return Ok(selection); // legacy behavior: refresh-only, no selection
    }
    let roots = registry.roots_for(trunk);
    let mirror_roots: Vec<PathBuf> = registry
        .mirror_for(trunk)
        .into_iter()
        .chain(registry.mirror.values().cloned())
        .collect();
    let folded = contract.fold(None);
    let tracked: HashSet<String> = folded
        .facts
        .iter()
        .filter(|((k, _), _)| *k == FactKind::Track)
        .map(|((_, _), f)| f.claim.clone())
        .collect();
    let mut selected: BTreeMap<String, (PathBuf, Option<String>)> = BTreeMap::new();
    let mut selected_uris: Vec<String> = Vec::new();
    for rule in &rules {
        if !rule.path.is_dir() {
            return Err(CliError(format!(
                "watch root is not a directory: {}",
                rule.path.display()
            )));
        }
        let mut stack = vec![rule.path.clone()];
        while let Some(dir) = stack.pop() {
            let mut entries: Vec<PathBuf> = match std::fs::read_dir(&dir) {
                Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
                Err(_) => continue,
            };
            entries.sort();
            for path in entries {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                if path.is_dir() {
                    if !name.starts_with('.') {
                        stack.push(path);
                    }
                    continue;
                }
                if !path.is_file() || path.is_symlink() || !name.ends_with(".md") {
                    continue;
                }
                let Ok(rel) = path.strip_prefix(&rule.path) else {
                    continue;
                };
                let rel = rel.to_string_lossy().to_string();
                if is_junk_rel(&rel) {
                    continue;
                }
                let abs = path.canonicalize().unwrap_or_else(|_| path.clone());
                if mirror_roots.iter().any(|m| {
                    let m = m.canonicalize().unwrap_or_else(|_| m.clone());
                    abs.starts_with(&m)
                }) {
                    continue; // a mirror is never a source (D15)
                }
                // Frontmatter lives at the head of the file; a bounded read
                // keeps huge documents from being parsed whole on every pass.
                let head_bytes = {
                    use std::io::Read as _;
                    let mut buf = Vec::new();
                    std::fs::File::open(&path)
                        .and_then(|mut f| f.by_ref().take(64 * 1024).read_to_end(&mut buf))
                        .ok();
                    buf
                };
                let Ok(text) = std::str::from_utf8(&head_bytes) else {
                    continue;
                };
                // A mirror file is never a source, wherever it turns up (D15):
                // the configured mirror roots above, and the marker itself.
                if frontmatter_scalar(text, "bonsai-mirror").as_deref() == Some("true") {
                    continue;
                }
                let opted = frontmatter_scalar(text, "bonsai");
                // Scalar `true` opts in; a `{...}` map (with per-note
                // overrides) opts in too; `false` opts out and always wins.
                let opt_in = opted.as_deref() == Some("true")
                    || opted.as_deref().is_some_and(|v| v.starts_with('{'));
                let opt_out = opted.as_deref() == Some("false");
                if opt_out {
                    continue;
                }
                let included =
                    rule.include.is_empty() || rule.include.iter().any(|g| glob_match(g, &rel));
                let excluded = rule.exclude.iter().any(|g| glob_match(g, &rel));
                if excluded || !(included || opt_in) {
                    continue;
                }
                // A note tagged for another trunk belongs to that trunk's
                // watcher, not this one.
                if let Some(want) = frontmatter_scalar(text, "bonsai-trunk") {
                    if want != trunk {
                        continue;
                    }
                }
                let Some((_, uri)) = bonsai_substrate::trunk::uri_for_path(&path, &roots) else {
                    selection.unresolvable.push(path.clone());
                    continue;
                };
                let kind = frontmatter_scalar(text, "bonsai-kind")
                    .or_else(|| rule.kind.clone())
                    .filter(|k| matches!(k.as_str(), "note" | "source"));
                selected.entry(uri).or_insert_with(|| (path, kind));
            }
        }
    }
    for (uri, (path, kind)) in selected {
        selected_uris.push(uri.clone());
        if !tracked.contains(&uri) {
            selection.to_track.push((uri, path, kind));
        }
    }
    selection.selected = selected_uris;
    for uri in tracked {
        match bonsai_substrate::trunk::path_for_uri(&uri, &roots) {
            None => selection.missing.push(uri),
            Some(p) => {
                if !p.is_file() {
                    selection.missing.push(uri);
                } else if !selection.selected.contains(&uri) {
                    // Tracked but no longer selected: reported once; the
                    // watcher stops mirroring it, a human decides on untrack.
                    selection.deselected.push(uri);
                }
            }
        }
    }
    Ok(selection)
}

/// One watcher pass: select → track new selections → refresh the selected
/// tracked set → export the mirror. All steps are idempotent; the summary is
/// for the watcher's stderr. Runs as the `system` actor throughout (D6).
pub fn watch_pass(
    root: &Path,
    trunk: &str,
    registry: &TrunkRegistry,
) -> Result<Vec<String>, CliError> {
    let mut lines: Vec<String> = Vec::new();
    let mut contract = Contract::open(root);
    let selection = select(&contract, registry, trunk)?;

    // Track new selections (batch) before refreshing, so the refresh sees
    // them. Track facts record as `human`: they are the human's configured
    // watch rules made explicit (the default preset forbids system fact
    // writes); the arrivals themselves stay `system` (D6).
    if !selection.to_track.is_empty() {
        let mut events: Vec<(Value, String)> = Vec::new();
        for (uri, _path, _kind) in &selection.to_track {
            events.push((
                json!({"type": "fact-added", "payload": {"claim": uri, "kind": "track", "value": true}}),
                uri.clone(),
            ));
        }
        for (event, uri) in &events {
            if let Some(rej) = contract.preflight(event, "human") {
                return Err(CliError(format!(
                    "track refused for {uri}: {}",
                    rej.reason.as_str()
                )));
            }
        }
        for (event, uri) in &events {
            if let AppendResult::Reject(rej) = contract.append(event, "human") {
                return Err(CliError(format!(
                    "track refused for {uri}: {}",
                    rej.reason.as_str()
                )));
            }
        }
        lines.push(format!("tracked {} new note(s)", selection.to_track.len()));
    }

    // Refresh: selected tracked uris + the new tracks.
    let roots = registry.roots_for(trunk);
    let mut uris: HashSet<String> = HashSet::new();
    let mut kinds: BTreeMap<String, String> = BTreeMap::new();
    for (uri, _, kind) in &selection.to_track {
        uris.insert(uri.clone());
        if let Some(k) = kind {
            kinds.insert(uri.clone(), k.clone());
        }
    }
    let folded = contract.fold(None);
    for (kind_claim, fact) in folded.facts.iter() {
        let (kind, _) = kind_claim;
        if *kind == FactKind::Track && selection.selected.contains(&fact.claim) {
            uris.insert(fact.claim.clone());
        }
    }
    let report = refresh_uris(root, &roots, uris, &kinds)?;
    if !report.arrived.is_empty() {
        lines.push(format!("arrived {} update(s)", report.arrived.len()));
    }
    for (uri, shape) in &report.skipped_secrets {
        lines.push(format!("SKIPPED {uri}: matches {shape} — not ingested"));
    }
    for uri in &report.rollbacks {
        lines.push(format!(
            "ROLLBACK {uri}: the file matches an older version; `bonsai rewind {uri}` records it"
        ));
    }
    for uri in &report.forks {
        lines.push(format!(
            "FORK {uri}: multiple live versions; `bonsai rewind {uri}` after checking the file"
        ));
    }
    for uri in &selection.deselected {
        lines.push(format!(
            "deselected {uri}: no longer selected; `bonsai untrack` to remove"
        ));
    }
    for uri in &selection.missing {
        lines.push(format!(
            "missing {uri}: file gone; `bonsai untrack` to remove"
        ));
    }
    if !selection.unresolvable.is_empty() {
        lines.push(format!(
            "{} selected file(s) under no registered root; add the vault as a root first",
            selection.unresolvable.len()
        ));
    }

    // Mirror the top layer out (D13): only when configured.
    if let Some(out) = registry.mirror_for(trunk) {
        let er = export(root, trunk, &out)?;
        if er.written > 0 || er.removed > 0 {
            lines.push(format!(
                "exported {} file(s), removed {}",
                er.written, er.removed
            ));
        }
    }
    Ok(lines)
}

/// What one export pass did.
#[derive(Debug, Default)]
pub struct ExportReport {
    pub written: usize,
    pub unchanged: usize,
    pub removed: usize,
}

/// Render the mirror (bonsai → Obsidian, read-only, D9–D17): the topic DAG as
/// `MOC.md` with a Mermaid block, one note per live topic, the current head of
/// every note-kind artifact with a source_uri, and current schema documents.
/// Regenerated wholesale; files carry `bonsai-mirror: true` and are derived
/// state — the log keeps the history.
pub fn export(root: &Path, trunk: &str, out: &Path) -> Result<ExportReport, CliError> {
    let mut report = ExportReport::default();
    let contract = Contract::open(root);
    let folded = contract.fold(None);

    let mut expected: BTreeMap<PathBuf, String> = BTreeMap::new();
    let topics_dir = out.join("topics");
    let notes_dir = out.join("notes");
    let schemas_dir = out.join("schemas");

    // ---- slugs (deterministic, collision-suffixed)
    let mut topic_ids: Vec<&String> = folded.topics.keys().collect();
    topic_ids.sort();
    let mut topic_slug: BTreeMap<String, String> = BTreeMap::new();
    let mut used: HashSet<String> = HashSet::new();
    for id in &topic_ids {
        let topic = &folded.topics[*id];
        let base = topic
            .name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(id);
        let mut slug = slugify(base);
        if slug.is_empty() {
            slug = format!("topic-{id}");
        }
        if used.contains(&slug) {
            slug = format!("{}-{}", slug, short_digest(id));
            let mut n = 0;
            while used.contains(&slug) {
                n += 1;
                slug = format!("{slug}-{n}");
            }
        }
        used.insert(slug.clone());
        topic_slug.insert((*id).clone(), slug);
    }
    // current note-kind artifacts keyed by digest, sorted by uri then digest
    let mut notes: Vec<(&String, &bonsai_projection::fold::Artifact)> = folded
        .artifacts
        .iter()
        .filter(|(_, a)| {
            a.current
                && a.kind == Some(bonsai_substrate::events::ArtifactKind::Note)
                && a.source_uri.is_some()
        })
        .collect();
    notes.sort_by(|a, b| a.1.source_uri.cmp(&b.1.source_uri).then(a.0.cmp(b.0)));
    let mut note_slug: BTreeMap<String, String> = BTreeMap::new(); // digest -> slug
    let mut note_used: HashSet<String> = HashSet::new();
    for (digest, a) in &notes {
        let uri = a.source_uri.as_deref().unwrap_or("");
        let stem = uri.rsplit('/').next().unwrap_or(uri);
        let stem = stem.strip_suffix(".md").unwrap_or(stem);
        let mut slug = slugify(stem);
        if slug.is_empty() {
            slug = format!("note-{}", short_digest(digest));
        }
        if note_used.contains(&slug) {
            slug = format!("{}-{}", slug, short_digest(digest));
            let mut n = 0;
            while note_used.contains(&slug) {
                n += 1;
                slug = format!("{slug}-{n}");
            }
        }
        note_used.insert(slug.clone());
        note_slug.insert((*digest).clone(), slug);
    }

    // reverse index: digest -> topic slugs listing it
    let mut in_topics: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (topic_id, members) in &folded.membership {
        let Some(slug) = topic_slug.get(topic_id) else {
            continue;
        };
        for member in members {
            in_topics
                .entry(member.clone())
                .or_default()
                .push(slug.clone());
        }
    }

    // ---- notes/<slug>.md
    for (digest, artifact) in &notes {
        let Some(blob) = contract.resolve(digest) else {
            continue;
        };
        let body = String::from_utf8_lossy(&blob).into_owned();
        let uri = artifact.source_uri.as_deref().unwrap_or("");
        let mut fm = format!(
            "---\nbonsai-mirror: true\nbonsai-digest: {digest}\nsource_uri: {}\nkind: note\n",
            yaml_value(uri)
        );
        if let Some(prev) = &artifact.supersedes {
            fm.push_str(&format!("supersedes: {prev}\n"));
        }
        fm.push_str("topics: [");
        fm.push_str(
            &in_topics
                .get(*digest)
                .map(|v| v.join(", "))
                .unwrap_or_default(),
        );
        fm.push_str("]\n---\n");
        let path = notes_dir.join(format!("{}.md", note_slug[*digest]));
        expected.insert(
            path,
            format!("<!-- bonsai mirror of {uri} @ {digest} -->\n{fm}{body}"),
        );
    }

    // ---- schemas/<slug>.md for unambiguous topic filings
    let filings = contract.schema_filings();
    for (topic_id, heads) in &filings {
        if heads.len() != 1 {
            continue; // ambiguous: the audit flags it; mirror nothing
        }
        let filing = &heads[0];
        let Some(blob) = contract.resolve(&filing.head) else {
            continue;
        };
        let body = String::from_utf8_lossy(&blob).into_owned();
        let slug = topic_slug
            .get(topic_id)
            .cloned()
            .unwrap_or_else(|| short_digest(topic_id));
        let fm = format!(
            "---\nbonsai-mirror: true\nbonsai-digest: {}\nkind: schema\ntopic: {}\n---\n",
            filing.head,
            yaml_value(topic_id)
        );
        expected.insert(
            schemas_dir.join(format!("{slug}.md")),
            format!("<!-- bonsai schema for topic {topic_id} -->\n{fm}{body}"),
        );
    }

    // ---- topics/<slug>.md
    for id in &topic_ids {
        let topic = &folded.topics[*id];
        let slug = &topic_slug[*id];
        let mut body = String::new();
        let label = topic
            .name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(id);
        let mut fm = format!(
            "---\nbonsai-mirror: true\nbonsai-topic: {}\ntitle: {}\n---\n\n# {}\n\n",
            yaml_value(id),
            yaml_value(label),
            wikilink_text(label)
        );
        let mut subtopics: Vec<&String> = topic.subtopics.iter().collect();
        subtopics.sort();
        let mut see_also: Vec<&String> = topic.see_also.iter().collect();
        see_also.sort();
        if !subtopics.is_empty() {
            body.push_str("## Subtopics\n");
            for child in subtopics {
                match topic_slug.get(child) {
                    Some(s) => body.push_str(&format!("- [[topics/{s}]]\n")),
                    None => body.push_str(&format!("- (missing) {child}\n")),
                }
            }
            body.push('\n');
        }
        if !see_also.is_empty() {
            body.push_str("## See also\n");
            for peer in see_also {
                match topic_slug.get(peer) {
                    Some(s) => body.push_str(&format!("- [[topics/{s}]]\n")),
                    None => body.push_str(&format!("- (missing) {peer}\n")),
                }
            }
            body.push('\n');
        }
        if filings.get(*id).map(|f| f.len()).unwrap_or(0) == 1 {
            body.push_str("## Schema\n\n- [[schemas/");
            body.push_str(slug);
            body.push_str("]]\n\n");
        }
        let mut members: Vec<&String> = folded
            .membership
            .get(*id)
            .map(|m| m.iter().collect())
            .unwrap_or_default();
        members.sort();
        if !members.is_empty() {
            body.push_str("## Members\n");
            for member in members {
                if let Some(artifact) = folded.artifacts.get(member) {
                    let kind = artifact
                        .kind
                        .as_ref()
                        .map(|k| k.as_str())
                        .unwrap_or("artifact");
                    match (kind, note_slug.get(member)) {
                        ("note", Some(s)) => body.push_str(&format!("- [[notes/{s}]]\n")),
                        ("schema", _) => body.push_str(&format!("- [[schemas/{slug}]]\n")),
                        _ => body.push_str(&format!(
                            "- artifact {} ({})\n",
                            short_digest(member),
                            kind
                        )),
                    }
                } else if let Some(belief) = folded.beliefs.get(member) {
                    body.push_str(&format!(
                        "- belief {} (standing: {})\n",
                        short_digest(member),
                        belief.standing
                    ));
                } else {
                    body.push_str(&format!("- fact {}\n", member.replace(':', " / ")));
                }
            }
            body.push('\n');
        }
        fm.push_str(&body);
        expected.insert(topics_dir.join(format!("{slug}.md")), fm);
    }

    // ---- MOC.md: the DAG + index + headless tracked uris
    let graph = topic_graph(&folded, false);
    let mut moc = String::from("---\nbonsai-mirror: true\nbonsai-trunk: ");
    moc.push_str(trunk);
    moc.push_str("\n---\n\n# Bonsai — ");
    moc.push_str(trunk);
    moc.push_str(
        "\n\n> Regenerated by `bonsai export` — edit the source, not the mirror.\n\n```mermaid\n",
    );
    moc.push_str(&to_mermaid(&graph, None));
    moc.push_str("```\n\n## Topics\n");
    for id in &topic_ids {
        let slug = &topic_slug[*id];
        let members = folded.membership.get(*id).map(|m| m.len()).unwrap_or(0);
        let label = folded.topics[*id]
            .name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(id);
        moc.push_str(&format!(
            "- [[topics/{slug}|{}]] ({members})\n",
            wikilink_text(label)
        ));
    }
    let headless = headless_tracked(&contract);
    if !headless.is_empty() {
        moc.push_str("\n## No current version\n\n");
        for uri in headless {
            moc.push_str(&format!(
                "- {uri} — withdrawn or untrackable; the log keeps the history\n"
            ));
        }
    }
    expected.insert(out.join("MOC.md"), moc);

    // ---- write with digest-skip, then remove stale managed files
    std::fs::create_dir_all(&topics_dir).map_err(|e| CliError(e.to_string()))?;
    std::fs::create_dir_all(&notes_dir).map_err(|e| CliError(e.to_string()))?;
    std::fs::create_dir_all(&schemas_dir).map_err(|e| CliError(e.to_string()))?;
    for (path, content) in &expected {
        if let Ok(existing) = std::fs::read(path) {
            if sha256_hex(&existing) == sha256_hex(content.as_bytes()) {
                report.unchanged += 1;
                continue;
            }
        }
        std::fs::write(path, content).map_err(|e| CliError(e.to_string()))?;
        report.written += 1;
    }
    for dir in [&topics_dir, &notes_dir, &schemas_dir] {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.filter_map(|e| e.ok().map(|e| e.path())) {
            let is_md = entry.extension().map(|e| e == "md").unwrap_or(false);
            if is_md && !expected.contains_key(&entry) {
                std::fs::remove_file(&entry).map_err(|e| CliError(e.to_string()))?;
                report.removed += 1;
            }
        }
    }
    Ok(report)
}

/// Tracked uris with no live head (every arrival withdrawn): the MOC's
/// "No current version" section, so absence is never silent (D12).
fn headless_tracked(contract: &Contract) -> Vec<String> {
    let folded = contract.fold(None);
    let tracked: Vec<String> = folded
        .facts
        .iter()
        .filter(|((k, _), _)| *k == FactKind::Track)
        .map(|((_, _), f)| f.claim.clone())
        .collect();
    let latest = latest_arrivals(contract.log());
    let mut out: Vec<String> = tracked
        .into_iter()
        .filter(|uri| !latest.contains_key(uri))
        .collect();
    out.sort();
    out
}

fn short_digest(digest: &str) -> String {
    digest.chars().take(6).collect()
}

/// A frontmatter value safe to emit inside double quotes: control characters
/// and backslashes dropped, quotes escaped. Digests and kinds are already
/// safe; this guards uri/label/title, which come from user paths and names.
fn yaml_value(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// Display text inside a `[[wikilink|...]]`: the link-breaking characters
/// (`]]`, `|`, newlines) can never appear.
fn wikilink_text(text: &str) -> String {
    text.replace("]]", ")")
        .replace("[[", "(")
        .replace('|', "/")
        .replace('\n', " ")
}

/// Obsidian-safe, deterministic: keep alphanumerics/space/dash/underscore,
/// drop `:/#^[]|` and friends, collapse separators, trim.
fn slugify(text: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        let keep = ch.is_alphanumeric() || ch == '-' || ch == '_';
        if keep {
            let is_space = ch == ' ' || ch == '_';
            if is_space {
                if !last_dash && !out.is_empty() {
                    out.push('-');
                }
                last_dash = true;
            } else {
                out.push(ch);
                last_dash = false;
            }
        } else {
            last_dash = false;
        }
    }
    out.trim_matches('-').to_string()
}

/// Best-effort freshness of an artifact's vault file against its ingest (D102).
/// Warn-only: the read path never writes, and the watcher remains the single
/// ingestion authority. States: `current`, `vault-newer`, `vault-missing`,
/// `untracked`, `no-roots`, `unknown` (registry unreadable).
///
/// Maps the artifact's `source_uri` through the Trunk's ingest `roots` (what
/// `refresh` uses) — never the mirror, which is the regenerated export and is
/// current by construction. Hashes the file unconditionally: mtimes are
/// preserved by Syncthing and rewritten by editors, so they cannot be trusted
/// as a freshness signal.
pub fn freshness(folded: &bonsai_projection::fold::Fold, trunk: &str, uri: &str) -> Value {
    let registry = match TrunkRegistry::load(None) {
        Ok(r) => r,
        Err(_) => return json!({ "state": "unknown" }),
    };
    let roots = registry.roots_for(trunk);
    if roots.is_empty() {
        return json!({ "state": "no-roots" });
    }
    let Some(path) = path_for_uri(uri, &roots) else {
        return json!({ "state": "untracked", "uri": uri });
    };
    if !path.is_file() {
        return json!({
            "state": "vault-missing",
            "uri": uri,
            "path": path.display().to_string(),
        });
    }
    // A read path must not return arbitrary bytes: cap pathologically large
    // files, and refuse a symlink that escapes the vault (canonical resolution
    // must still end with the URI's vault-relative path).
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 64 * 1024 * 1024 {
        return json!({
            "state": "unknown",
            "uri": uri,
            "detail": "file exceeds the 64 MiB freshness cap",
        });
    }
    // Canonical containment: the resolved file must stay inside its registered
    // root (a symlink may not escape the vault). Lexical `..` is already handled
    // by `path_for_uri`, so compare canonical paths.
    let label = uri.split_once('/').map(|(l, _)| l).unwrap_or("");
    let Some(root) = roots.get(label) else {
        return json!({ "state": "untracked", "uri": uri });
    };
    let (Ok(root_canon), Ok(canon)) = (std::fs::canonicalize(root), std::fs::canonicalize(&path))
    else {
        return json!({ "state": "untracked", "uri": uri });
    };
    if !canon.starts_with(&root_canon) {
        return json!({ "state": "untracked", "uri": uri });
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return json!({
            "state": "unknown",
            "uri": uri,
            "path": path.display().to_string(),
        });
    };
    let digest = sha256_hex(&bytes);
    let head = folded
        .artifacts
        .values()
        .find(|a| a.source_uri.as_deref() == Some(uri) && a.current);
    let state = match head {
        Some(a) if a.digest == digest => "current",
        Some(_) => "vault-newer",
        None => "untracked",
    };
    json!({
        "state": state,
        "uri": uri,
        "path": path.display().to_string(),
        "ingested_seq": head.map(|a| a.seq),
    })
}

/// Rows for standing groundings whose vault file no longer exists (D102).
/// Only targets that are otherwise *current* are reported — a drifted target
/// already has a stale row. Derived, warn-only; no writes.
pub fn gone_rows(
    log: &bonsai_substrate::log::Log,
    folded: &bonsai_projection::fold::Fold,
    trunk: &str,
) -> Vec<Value> {
    let Ok(registry) = TrunkRegistry::load(None) else {
        return Vec::new();
    };
    let roots = registry.roots_for(trunk);
    if roots.is_empty() {
        return Vec::new();
    }
    let mut cache: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut is_gone = |uri: &str| -> bool {
        if let Some(v) = cache.get(uri) {
            return *v;
        }
        let gone = match path_for_uri(uri, &roots) {
            Some(p) => !p.is_file(),
            None => false,
        };
        cache.insert(uri.to_string(), gone);
        gone
    };
    let fact_claims: HashSet<&str> = folded.facts.values().map(|f| f.claim_id.as_str()).collect();
    let mut rows: Vec<Value> = Vec::new();

    let mut push = |claim: &str,
                    claim_kind: &str,
                    target: &str,
                    seq: u64,
                    fact_kind: Option<&str>,
                    rows: &mut Vec<Value>| {
        let Some(artifact) = folded.artifacts.get(target) else {
            return;
        };
        if !artifact.current {
            return; // drift rows already cover a non-current target
        }
        let Some(uri) = artifact.source_uri.clone() else {
            return;
        };
        if !is_gone(&uri) {
            return;
        }
        let heads: Vec<String> = bonsai_projection::fold::artifact_heads(folded, target)
            .into_iter()
            .filter(|d| folded.artifacts.get(d).map(|a| a.current).unwrap_or(false))
            .collect();
        let mut row = json!({
            "claim": claim,
            "claim_kind": claim_kind,
            "target": target,
            "target_kind": "artifact",
            "target_uri": uri,
            "current_heads": heads,
            "conflicts": [],
            "disposition": "file-gone",
            "event": log.event_at(seq).map(|e| e.hash).unwrap_or_default(),
            "seq": seq,
        });
        if let Some(k) = fact_kind {
            row["fact_kind"] = json!(k);
        }
        rows.push(row);
    };

    for link in &folded.links {
        if !link.target.is_local() {
            continue;
        }
        let claim_kind = if folded.beliefs.contains_key(&link.claim) {
            "belief"
        } else if fact_claims.contains(link.claim.as_str()) {
            "fact"
        } else {
            continue;
        };
        push(
            &link.claim,
            claim_kind,
            &link.target.hash,
            link.seq,
            None,
            &mut rows,
        );
    }
    for fact in folded.facts.values() {
        let Some(cites) = &fact.cites else {
            continue;
        };
        for span in cites {
            if !span.is_local() {
                continue;
            }
            push(
                &fact.claim_id,
                "fact",
                &span.hash,
                fact.seq,
                Some(fact.kind.as_str()),
                &mut rows,
            );
        }
    }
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
    rows
}

/// What one `rewind` did.
#[derive(Debug)]
pub struct RewindReport {
    pub uri: String,
    pub digest: String,
    pub withdrawn: Vec<String>,
}

/// Make a URI's live state match the file on disk when the file is an older
/// *stored* version (a rollback) or the URI has forked versions: withdraw every
/// live arrival whose digest is not the file's. History is preserved (withdraw
/// is monotonic); a human/root act — the watcher detects, the human decides.
pub fn rewind(
    root: &Path,
    trunk: Option<&str>,
    author: &str,
    uri: &str,
) -> Result<RewindReport, CliError> {
    let registry = TrunkRegistry::load(None).map_err(|e| CliError(e.to_string()))?;
    let trunk_name = trunk
        .map(str::to_string)
        .or_else(|| std::env::var("BONSAI_TRUNK").ok())
        .or_else(|| registry.current.clone())
        .unwrap_or_default();
    let roots = registry.roots_for(&trunk_name);
    let path = path_for_uri(uri, &roots)
        .ok_or_else(|| CliError(format!("no registered root maps {uri:?}")))?;
    if !path.is_file() {
        return Err(CliError(format!("{uri} is not a file on disk")));
    }
    let data = std::fs::read(&path).map_err(|e| CliError(e.to_string()))?;
    let digest = sha256_hex(&data);
    let mut contract = Contract::open(root);
    let live = live_arrivals_by_uri(contract.log());
    let arrivals = live
        .get(uri)
        .cloned()
        .ok_or_else(|| CliError(format!("no live version for {uri:?}")))?;
    if !arrivals.iter().any(|(_, d)| d == &digest) {
        return Err(CliError(format!(
            "the file's content is not a live stored version of {uri:?}; run `bonsai refresh` to record it"
        )));
    }
    let mut withdrawn: Vec<String> = Vec::new();
    for (_, stale) in &arrivals {
        if stale == &digest {
            continue;
        }
        loop {
            let dead = contract.log().withdrawn();
            let event = contract.log().events().into_iter().find(|e| {
                e.event_type == EventType::ArtifactArrived
                    && e.payload.get("sha256").and_then(Value::as_str) == Some(stale.as_str())
                    && !dead.contains(&e.hash)
            });
            let Some(event) = event else { break };
            match contract.append(
                &json!({"type": "withdraw", "payload": {"target": event.hash, "reason": "replaced"}}),
                author,
            ) {
                AppendResult::Accept(_) => withdrawn.push(event.hash),
                AppendResult::Reject(rej) => {
                    return Err(CliError(format!(
                        "withdraw refused for {uri}: {}",
                        rej.reason.as_str()
                    )))
                }
            }
        }
    }
    Ok(RewindReport {
        uri: uri.to_string(),
        digest,
        withdrawn,
    })
}
