//! Writes and store administration.
// CLI commands take their flags as flat parameters, matching the clap entry
// points; grouping them into structs buys nothing here.
#![allow(clippy::too_many_arguments)]

type Arrival = (
    String,
    String,
    String,
    usize,
    Option<&'static str>,
    Option<String>,
    Option<String>,
);

use bonsai_substrate::identity::py_repr_str;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use bonsai_projection::batch::{batch_conflicts, batch_token};
use bonsai_projection::fold::{lineage_component, membership_key, resolved_items};
use bonsai_substrate::events::{
    content_id, identity_projection, EventType, FactKind, RejectReason, NOTE_MAX,
};
use bonsai_substrate::identity::{
    canonical_json, claim_id, is_canonical_number, is_digest, py_repr_value, sha256_hex, Span,
};
use bonsai_substrate::log::{event_count, AppendResult, Log};
use bonsai_substrate::trunk::{
    default_store_path, path_for_uri, uri_for_path, valid_name, valid_root_label, TrunkRegistry,
};
use serde_json::Value;

use crate::cross::{
    foreign_refs_in_event, not_citable_error, CrossResolver, CrossStatus, Dangling, Resolution,
};
use crate::query::guess_mime;
use crate::Contract;

use super::common::{
    author, open, open_with_shared, read_bytes, registry, short, store_root, write, CliError,
    EXIT_INTERNAL, EXIT_OK, EXIT_REFUSED,
};
use super::format::summarize_event;
use super::resolve::{
    approved_proposals, embedded_event, embedded_payload, head_digest, latest_arrivals,
    live_arrivals_by_uri, match_digest_prefix, proposal_label, proposals, resolve_item,
    resolve_proposal, resolve_topic, uri_key,
};

// guess_mime lives in `crate::query` (shared by ops and the MCP server).

/// Python ``fnmatch.fnmatch`` for ``*``, ``?``, and ``[seq]``/``[!seq]``
/// character classes (``*`` matches ``/`` too, as the reference's regex
/// translation does).
fn fnmatch(pattern: &str, text: &str) -> bool {
    fn match_class(pattern: &[char], negate: bool, c: char) -> bool {
        let contains = pattern.contains(&c);
        if negate {
            !contains
        } else {
            contains
        }
    }
    fn m(p: &[char], t: &[char]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some(('*', rest)) => (0..=t.len()).any(|i| m(rest, &t[i..])),
            Some(('?', rest)) => !t.is_empty() && m(rest, &t[1..]),
            Some(('[', rest)) => {
                // Parse a character class: [seq], [!seq], with a-z ranges.
                let mut i = 0usize;
                let mut negate = false;
                if i < rest.len() && (rest[i] == '!' || rest[i] == '^') {
                    negate = true;
                    i += 1;
                }
                let mut chars: Vec<char> = Vec::new();
                let mut closed = false;
                while i < rest.len() {
                    if rest[i] == ']' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    if i + 2 < rest.len() && rest[i + 1] == '-' && rest[i + 2] != ']' {
                        for cp in (rest[i] as u32)..=(rest[i + 2] as u32) {
                            chars.push(char::from_u32(cp).unwrap_or(rest[i]));
                        }
                        i += 3;
                    } else {
                        chars.push(rest[i]);
                        i += 1;
                    }
                }
                if !closed {
                    // Unterminated class: treat '[' literally.
                    return !t.is_empty() && t[0] == '[' && m(rest, &t[1..]);
                }
                !t.is_empty() && match_class(&chars, negate, t[0]) && m(&rest[i..], &t[1..])
            }
            Some((c, rest)) => !t.is_empty() && t[0] == *c && m(rest, &t[1..]),
        }
    }
    m(
        &pattern.chars().collect::<Vec<_>>(),
        &text.chars().collect::<Vec<_>>(),
    )
}

/// Walk ``root`` (no symlink descent), skip hidden dirs/files, apply the
/// include/exclude globs, return matching files in path order.
fn scan(root: &Path, include: &[String], exclude: &[String]) -> Result<Vec<PathBuf>, CliError> {
    let mut found: Vec<PathBuf> = Vec::new();
    fn walk(
        dir: &Path,
        root: &Path,
        include: &[String],
        exclude: &[String],
        found: &mut Vec<PathBuf>,
    ) -> Result<(), CliError> {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .map_err(|e| CliError(e.to_string()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for path in entries {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let symlink = path.is_symlink();
            if path.is_dir() && !symlink {
                if name.starts_with('.') {
                    continue;
                }
                walk(&path, root, include, exclude, found)?;
            } else if path.is_file() && !symlink {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|_| CliError("path".into()))?;
                let rel_str = rel.to_string_lossy();
                if rel
                    .components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
                {
                    continue;
                }
                if !include.iter().any(|p| fnmatch(p, &rel_str)) {
                    continue;
                }
                if exclude.iter().any(|p| fnmatch(p, &rel_str)) {
                    continue;
                }
                found.push(path);
            }
        }
        Ok(())
    }
    walk(root, root, include, exclude, &mut found)?;
    Ok(found)
}

fn parse_scalar(text: &str) -> Result<Value, CliError> {
    // Python's json.loads accepts these constants as non-finite floats; refuse
    // them before a write, as the reference does.
    let trimmed = text.trim();
    if matches!(trimmed, "NaN" | "Infinity" | "-Infinity") {
        return Err(CliError(format!(
            "{} is not a finite JSON number (quote it to store the literal text)",
            py_repr_str(text)
        )));
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Number(n)) if !is_canonical_number(&n) => Err(CliError(format!(
            "{} is not a finite JSON number (quote it to store the literal text)",
            py_repr_str(text)
        ))),
        Ok(v @ (Value::Null | Value::Bool(_) | Value::String(_) | Value::Number(_))) => Ok(v),
        _ => Ok(Value::String(text.to_string())),
    }
}

#[derive(Debug, Clone)]
struct CiteSpec {
    trunk: Option<String>,
    hash: String,
    offset: i64,
    length: Option<i64>,
}

/// Parse `[TRUNK:]HASH[:OFFSET[:LENGTH]]`. A 64-hex digest never contains
/// `:`, so a non-digest leading segment before a digest is the Trunk prefix.
/// Malformed specs without a Trunk prefix keep the legacy diagnostics.
fn parse_cite_spec(spec: &str) -> Result<CiteSpec, CliError> {
    let parts: Vec<&str> = spec.split(':').collect();
    let first = parts.first().copied().unwrap_or("");
    let (trunk, hash, offset_raw, length_raw) = if is_digest(first) {
        if parts.len() > 3 {
            return Err(CliError(format!(
                "bad --cite {} (expected HASH[:OFFSET[:LENGTH]])",
                py_repr_str(spec)
            )));
        }
        (None, first, parts.get(1).copied(), parts.get(2).copied())
    } else if parts.len() >= 2 && is_digest(parts[1]) {
        let name = parts[0];
        if !valid_name(name) {
            return Err(CliError(format!(
                "bad --cite {} (invalid Trunk name {:?}; expected TRUNK:HASH[:OFFSET[:LENGTH]])",
                py_repr_str(spec),
                name
            )));
        }
        if parts.len() > 4 {
            return Err(CliError(format!(
                "bad --cite {} (expected TRUNK:HASH[:OFFSET[:LENGTH]])",
                py_repr_str(spec)
            )));
        }
        (
            Some(name.to_string()),
            parts[1],
            parts.get(2).copied(),
            parts.get(3).copied(),
        )
    } else if parts.len() >= 2 && valid_name(first) && parts[1].trim().parse::<i64>().is_err() {
        // A valid Trunk name followed by something that is not a digest
        // (e.g. an uppercase or malformed digest) is a trunk-qualified spec
        // with a bad digest, not a local pointer with a bad offset.
        return Err(CliError(format!(
            "bad --cite {} (HASH must be a 64-character lowercase hex digest; expected TRUNK:HASH[:OFFSET[:LENGTH]])",
            py_repr_str(spec)
        )));
    } else {
        if parts.len() > 3 {
            return Err(CliError(format!(
                "bad --cite {} (expected HASH[:OFFSET[:LENGTH]])",
                py_repr_str(spec)
            )));
        }
        (None, first, parts.get(1).copied(), parts.get(2).copied())
    };
    let offset = if let Some(raw) = offset_raw {
        if raw.is_empty() {
            0
        } else {
            raw.trim().parse::<i64>().map_err(|_| {
                CliError(format!(
                    "bad --cite {} (offsets must be integers)",
                    py_repr_str(spec)
                ))
            })?
        }
    } else {
        0
    };
    let length = if let Some(raw) = length_raw {
        if raw.is_empty() {
            None
        } else {
            Some(raw.trim().parse::<i64>().map_err(|_| {
                CliError(format!(
                    "bad --cite {} (offsets must be integers)",
                    py_repr_str(spec)
                ))
            })?)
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

fn parse_cite(contract: &Contract, spec: &str) -> Result<Value, CliError> {
    let parsed = parse_cite_spec(spec)?;
    let length = match parsed.length {
        Some(length) => length,
        None => super::common::blob_size(contract, &parsed.hash)? as i64 - parsed.offset,
    };
    Ok(serde_json::json!({
        "hash": parsed.hash,
        "offset": parsed.offset,
        "length": length
    }))
}

fn dangling_cli_error(trunk: &str, dangling: &Dangling) -> CliError {
    CliError(format!(
        "Trunk {:?}: dangling: {} ({})",
        trunk,
        dangling.reason.as_str(),
        dangling.detail
    ))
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
            "cross-Trunk target {short_hash} in Trunk {:?} is drifted-stale: target is not current; re-cite a current head or pass --historical --text for a link",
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
        "cross-Trunk target {} in Trunk {:?} is marked sensitive; pass --allow-sensitive on cite, fact, or approve to override",
        short(&res.hash, false),
        trunk
    )
}

fn validate_foreign_pointers(
    event: &Value,
    resolver: &CrossResolver,
    author: &str,
    allow_sensitive: bool,
) -> Result<(), String> {
    if allow_sensitive && author == "agent" {
        return Err("an agent may never pass --allow-sensitive".to_string());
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

fn resolve_cite_target_local(contract: &Contract, target: &str) -> Result<String, CliError> {
    if is_digest(target) {
        return Ok(target.to_string());
    }
    let folded = contract.fold(None);
    let live = live_arrivals_by_uri(contract.log());
    if !live.contains_key(target) {
        return Err(CliError(format!(
            "cite target must be a lowercase artifact digest or an exact source URI (no suffix matching); no live artifact matches {target:?}"
        )));
    }
    head_digest(&folded, &live, target)
}

fn resolve_artifact_ref(
    folded: &bonsai_projection::fold::Fold,
    spec: &str,
) -> Result<String, CliError> {
    if spec.len() == 64 && spec.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(spec.to_string());
    }
    let candidates: Vec<String> = folded.artifacts.keys().cloned().collect();
    match_digest_prefix(&candidates, spec, "artifact")
}

fn auto_supersedes(
    folded: &bonsai_projection::fold::Fold,
    uri: Option<&str>,
    digest: &str,
) -> Option<String> {
    let uri = uri?;
    folded
        .artifacts
        .values()
        .filter(|a| a.source_uri.as_deref() == Some(uri) && a.digest != digest)
        .max_by_key(|a| a.seq)
        .map(|a| a.digest.clone())
}

// ---------------------------------------------------------------- store admin

pub fn cmd_init(root: Option<&str>, trunk: Option<&str>, shared: bool) -> i32 {
    match store_root(root, trunk) {
        Ok(r) => {
            let contract = open_with_shared(&r, shared);
            let n = contract.log().head().map(|h| h.seq).unwrap_or(0);
            println!("store ready: {} (events: {n})", r.display());
            EXIT_OK
        }
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_put(root: Option<&str>, trunk: Option<&str>, file: &str) -> i32 {
    match (|| -> Result<_, CliError> {
        let r = store_root(root, trunk)?;
        let contract = open(&r);
        let data = read_bytes(file)?;
        println!("{}", contract.put(&data));
        Ok(())
    })() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_plant(trunk: Option<&str>, name: &str, path: Option<&str>, shared: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        if trunk.is_some() {
            return Err(CliError("--trunk selects a store for a data command; plant/climb/chop take the Trunk name positionally".into()));
        }
        if !valid_name(name) {
            return Err(CliError(format!(
                "invalid Trunk name {} (letters, digits, '.', '_', '-')",
                py_repr_str(name)
            )));
        }
        let mut registry = registry()?;
        if let Some(target) = registry.aliases.get(name).cloned() {
            return Err(CliError(format!(
                "cannot plant {}: it is an alias for Trunk {}; remove the alias first with `bonsai alias {} --remove`",
                py_repr_str(name),
                py_repr_str(&target),
                name
            )));
        }
        if let Some(existing) = registry.get(name).cloned() {
            return Err(CliError(format!(
                "a Trunk named {} is already registered at {}",
                py_repr_str(name),
                existing.display()
            )));
        }
        let path = match path {
            Some(p) => PathBuf::from(super::common::expanduser(p))
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(super::common::expanduser(p))),
            None => default_store_path(name),
        };
        let contract = open_with_shared(&path, shared);
        registry.add(name.to_string(), path.clone());
        registry.set_current(name.to_string());
        registry.save().map_err(|e| CliError(e.to_string()))?;
        let n = contract.log().head().map(|h| h.seq).unwrap_or(0);
        println!(
            "planted {} at {} ({n} events)",
            py_repr_str(name),
            path.display()
        );
        println!("climbed into {}", py_repr_str(name));
        Ok(())
    })() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_climb(trunk: Option<&str>, name: Option<&str>, json: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        if trunk.is_some() {
            return Err(CliError("--trunk selects a store for a data command; plant/climb/chop take the Trunk name positionally".into()));
        }
        let mut registry = registry()?;
        if let Some(name) = name {
            let canonical = registry.resolve_name(name).to_string();
            let path = registry.get(&canonical).cloned().ok_or_else(|| {
                if canonical != name {
                    CliError(format!(
                        "no Trunk named {} (alias -> {}); run `climb` to list them",
                        py_repr_str(name),
                        py_repr_str(&canonical)
                    ))
                } else {
                    CliError(format!(
                        "no Trunk named {}; run `climb` to list them",
                        py_repr_str(name)
                    ))
                }
            })?;
            if !path.is_dir() {
                return Err(CliError(format!(
                    "Trunk {} points at a missing directory: {}",
                    py_repr_str(name),
                    path.display()
                )));
            }
            registry.set_current(canonical.clone());
            registry.save().map_err(|e| CliError(e.to_string()))?;
            println!(
                "climbed into {} ({})",
                py_repr_str(&canonical),
                path.display()
            );
            return Ok(());
        }
        let mut rows: Vec<(String, PathBuf)> = registry
            .trunks
            .iter()
            .map(|(n, p)| (n.clone(), p.clone()))
            .collect();
        rows.sort();
        if json {
            let list: Vec<Value> = rows
                .iter()
                .map(|(n, p)| {
                    serde_json::json!({
                        "name": n, "path": p.display().to_string(),
                        "current": Some(n) == registry.current.as_ref(),
                        "exists": p.is_dir(),
                    })
                })
                .collect();
            println!(
                "{}",
                crate::pyjson::dumps(
                    &serde_json::json!({"current": registry.current, "trunks": list})
                )
            );
            return Ok(());
        }
        if rows.is_empty() {
            println!("no Trunks yet; plant one");
            return Ok(());
        }
        println!("Trunks ({})", rows.len());
        for (n, p) in &rows {
            let mark = if Some(n) == registry.current.as_ref() {
                "*"
            } else {
                " "
            };
            let missing = if p.is_dir() { "" } else { "  (missing)" };
            println!(" {mark} {n:<16} {}{missing}", p.display());
        }
        if rows.iter().any(|(_, p)| !p.is_dir()) {
            println!("hint: a (missing) Trunk's store is gone — `chop <name>` to unregister it");
        }
        Ok(())
    })() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_chop(trunk: Option<&str>, name: &str, delete: bool, force: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        if trunk.is_some() {
            return Err(CliError("--trunk selects a store for a data command; plant/climb/chop take the Trunk name positionally".into()));
        }
        let mut registry = registry()?;
        if let Some(target) = registry.aliases.get(name).cloned() {
            return Err(CliError(format!(
                "cannot chop {}: it is an alias for Trunk {}; chop the target name or remove the alias with `bonsai alias {} --remove`",
                py_repr_str(name),
                py_repr_str(&target),
                name
            )));
        }
        let path = registry
            .get(name)
            .cloned()
            .ok_or_else(|| CliError(format!("no Trunk named {}", py_repr_str(name))))?;
        if force && !delete {
            return Err(CliError("--force requires --delete".into()));
        }
        if delete {
            if path.is_symlink() {
                return Err(CliError(format!(
                    "refusing to delete {}: it is a symlink",
                    path.display()
                )));
            }
            let resolved = path.canonicalize().unwrap_or_else(|_| path.clone());
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            let home_resolved = home.canonicalize().unwrap_or(home);
            if resolved == home_resolved || resolved == Path::new("/") {
                return Err(CliError(format!(
                    "refusing to delete {}",
                    resolved.display()
                )));
            }
            if !(path.join("log.db")).exists() {
                return Err(CliError(format!(
                    "{} does not look like a bonsai store (no log.db); not deleting",
                    path.display()
                )));
            }
            let events = event_count(path.join("log.db")).map_err(|e| {
                CliError(format!(
                    "cannot read the event count from {}: {e}",
                    path.join("log.db").display()
                ))
            })?;
            println!(
                "chopping {} — will permanently delete {} ({events} events)",
                py_repr_str(name),
                path.display()
            );
            if !force {
                return Err(CliError(format!(
                    "pass --force to confirm deleting {}",
                    path.display()
                )));
            }
        }
        let was_current = registry.current.as_deref() == Some(name);
        registry.remove(name);
        if registry.current.is_none() && !registry.trunks.is_empty() {
            let next = registry.trunks.keys().min().cloned();
            registry.current = next;
        }
        registry.save().map_err(|e| CliError(e.to_string()))?;
        if delete {
            std::fs::remove_dir_all(&path)
                .map_err(|e| CliError(format!("could not delete {}: {e}", path.display())))?;
            println!(
                "chopped {} and deleted {}",
                py_repr_str(name),
                path.display()
            );
        } else {
            println!(
                "chopped {} (store left at {})",
                py_repr_str(name),
                path.display()
            );
        }
        if was_current {
            if let Some(cur) = &registry.current {
                println!("now in {}", py_repr_str(cur));
            } else {
                println!("no Trunks left; bare commands now use the default store (~/.bonsai)");
            }
        }
        Ok(())
    })() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

/// Registry aliases: list, add/update, or remove an old-name → target mapping.
/// Registry-level like `plant`/`climb`/`chop`: it takes the name positionally
/// and ignores `--trunk`.
pub fn cmd_alias(
    trunk: Option<&str>,
    name: Option<&str>,
    target: Option<&str>,
    remove: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        if trunk.is_some() {
            return Err(CliError(
                "--trunk selects a store for a data command; `alias` manages the registry directly"
                    .into(),
            ));
        }
        let mut registry = registry()?;
        match (name, target, remove) {
            (None, None, false) => {
                if registry.aliases.is_empty() {
                    println!("no aliases");
                } else {
                    for (old, new) in &registry.aliases {
                        println!("{old} -> {new}");
                    }
                }
                Ok(())
            }
            (Some(old), Some(new), false) => {
                registry
                    .add_alias(old, new)
                    .map_err(|e| CliError(e.to_string()))?;
                registry.save().map_err(|e| CliError(e.to_string()))?;
                println!("alias {old} -> {new}");
                Ok(())
            }
            (Some(old), None, true) => {
                let Some(new) = registry.remove_alias(old) else {
                    return Err(CliError(format!("no alias named {}", py_repr_str(old))));
                };
                registry.save().map_err(|e| CliError(e.to_string()))?;
                println!("removed alias {old} -> {new}");
                Ok(())
            }
            (Some(_), None, false) => Err(CliError(
                "`alias <old>` needs a target: `bonsai alias <old> <target>` or `bonsai alias <old> --remove`"
                    .into(),
            )),
            (Some(_), Some(_), true) => {
                Err(CliError("give a target or --remove, not both".into()))
            }
            (None, Some(_), _) => Err(CliError(
                "`alias` needs an old name first: `bonsai alias <old> <target>`".into(),
            )),
            (None, None, true) => Err(CliError(
                "`--remove` needs an alias name: `bonsai alias <old> --remove`".into(),
            )),
        }
    })() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_roots(
    root: Option<&str>,
    trunk: Option<&str>,
    action: Option<&str>,
    label: Option<&str>,
    path: Option<&str>,
    json: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        if root.is_some() {
            return Err(CliError(
                "roots are registered per Trunk; use --trunk, not --root".into(),
            ));
        }
        let mut registry = registry()?;
        let trunk = trunk
            .map(str::to_string)
            .or_else(|| std::env::var("BONSAI_TRUNK").ok())
            .or_else(|| registry.current.clone())
            .ok_or_else(|| CliError("no current Trunk; climb into one or pass --trunk".into()))?;
        // Per-Trunk maps (`roots`, `watch`, `mirror`) are keyed by the
        // canonical name; writing under an alias key would be ignored once
        // `roots_for` resolves the alias. Pre-existing entries under an old
        // name are left untouched (and ignored once the alias resolves).
        let requested = trunk;
        let trunk = registry.resolve_name(&requested).to_string();
        if registry.get(&trunk).is_none() {
            return Err(CliError(if trunk != requested {
                format!(
                    "no Trunk named {} (alias -> {}); run `climb` to list them",
                    py_repr_str(&requested),
                    py_repr_str(&trunk)
                )
            } else {
                format!(
                    "no Trunk named {}; run `climb` to list them",
                    py_repr_str(&trunk)
                )
            }));
        }
        let mapping = registry.roots_for(&trunk);
        if action.is_none() {
            if json {
                let map: serde_json::Map<String, Value> = mapping
                    .iter()
                    .map(|(l, p)| (l.clone(), Value::String(p.display().to_string())))
                    .collect();
                println!("{}", crate::pyjson::dumps(&Value::Object(map)));
                return Ok(());
            }
            if mapping.is_empty() {
                println!(
                    "no roots registered for {}; add one: bonsai roots add <label> <path>",
                    py_repr_str(&trunk)
                );
                return Ok(());
            }
            println!("roots for {} ({})", py_repr_str(&trunk), mapping.len());
            for (l, p) in &mapping {
                println!("  {l:<20} {}", p.display());
            }
            return Ok(());
        }
        let (label, path) = (
            label
                .ok_or_else(|| CliError("`roots add` needs a label and an absolute path".into()))?,
            path.ok_or_else(|| CliError("`roots add` needs a label and an absolute path".into()))?,
        );
        if !valid_root_label(label) {
            return Err(CliError(format!(
                "invalid root label {} (one path component: letters, digits, '.', '_', '-')",
                py_repr_str(label)
            )));
        }
        let p = PathBuf::from(super::common::expanduser(path));
        if !p.is_absolute() {
            return Err(CliError(format!("root path must be absolute: {path}")));
        }
        if !p.is_dir() {
            return Err(CliError(format!("root path is not a directory: {path}")));
        }
        let resolved = p.canonicalize().map_err(|e| CliError(e.to_string()))?;
        if let Some(existing) = mapping.get(label) {
            if existing.canonicalize().ok() != Some(resolved.clone()) {
                return Err(CliError(format!(
                    "Trunk {} already has root {} at {}; choose another label",
                    py_repr_str(trunk),
                    py_repr_str(label),
                    existing.display()
                )));
            }
        }
        registry.add_root(trunk.clone(), label.to_string(), resolved.clone());
        registry.save().map_err(|e| CliError(e.to_string()))?;
        println!(
            "root {} -> {} ({})",
            py_repr_str(label),
            resolved.display(),
            py_repr_str(&trunk)
        );
        Ok(())
    })() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

// ---------------------------------------------------------------- content writes

pub fn cmd_arrive(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    file: &str,
    uri: Option<&str>,
    mime: Option<&str>,
    kind: Option<&str>,
    supersedes: Option<&str>,
    no_supersede: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let data = read_bytes(file)?;
        if data.is_empty() {
            return Err(CliError("content must be non-empty".to_string()));
        }
        let digest = contract.put(&data);
        let mut payload = serde_json::json!({"sha256": digest, "size": data.len()});
        let mime = mime
            .map(str::to_string)
            .or_else(|| guess_mime(file).map(str::to_string));
        if let Some(m) = &mime {
            payload["mime"] = Value::String(m.clone());
        }
        let uri = uri.unwrap_or(file).to_string();
        payload["source_uri"] = Value::String(uri.clone());
        let folded = contract.fold(None);
        let mut prior: Option<String> = None;
        if let Some(sup) = supersedes {
            let target = resolve_artifact_ref(&folded, sup)?;
            payload["supersedes"] = Value::String(target.clone());
            if folded.artifacts.contains_key(&target) {
                prior = Some(target);
            }
        } else if !no_supersede {
            if let Some(prev) = auto_supersedes(&folded, Some(&uri), digest.as_str()) {
                payload["supersedes"] = Value::String(prev);
            }
        }
        if prior.is_none() {
            prior = latest_arrivals(contract.log()).get(&uri).cloned();
        }
        let mut effective = kind.map(str::to_string);
        if effective.is_none() {
            if let Some(p) = &prior {
                if let Some(a) = folded.artifacts.get(p) {
                    effective = a.kind.map(|k| k.as_str().to_string());
                }
            }
        }
        if let Some(k) = &effective {
            payload["kind"] = Value::String(k.clone());
        }
        Ok(write(
            &mut contract,
            &serde_json::json!({"type": "artifact-arrived", "payload": payload}),
            &author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_rekind(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    reference: &str,
    kind: &str,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let digest = resolve_item(
            &folded,
            reference,
            true,
            Some(&live_arrivals_by_uri(contract.log())),
        )?;
        if !folded.artifacts.contains_key(&digest) {
            return Err(CliError(format!(
                "{} is not a live artifact",
                py_repr_str(reference)
            )));
        }
        let code = write(
            &mut contract,
            &serde_json::json!({"type": "artifact-arrived", "payload": {"sha256": digest.clone(), "kind": kind}}),
            &author,
            &r,
        );
        if code == EXIT_OK {
            println!("re-kinded {} -> {kind}", &digest[..12]);
        }
        Ok(code)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_believe(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    text: &str,
    supersedes: Option<&str>,
    rescinds: Option<&str>,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        if text.is_empty() {
            return Err(CliError("content must be non-empty".to_string()));
        }
        let digest = contract.put(text.as_bytes());
        let mut payload = serde_json::json!({"sha256": digest});
        if let Some(s) = supersedes {
            payload["supersedes"] = Value::String(s.to_string());
        }
        if let Some(res) = rescinds {
            payload["rescinds"] = Value::String(res.to_string());
        }
        Ok(write(
            &mut contract,
            &serde_json::json!({"type": "belief-added", "payload": payload}),
            &author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_cite(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    claim: &str,
    target: &str,
    offset: Option<i64>,
    length: Option<i64>,
    relation: Option<&str>,
    historical: bool,
    text: Option<&str>,
    target_trunk: Option<&str>,
    allow_sensitive: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        if allow_sensitive && author == "agent" {
            return Err(CliError("an agent may never pass --allow-sensitive".into()));
        }
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let offset = offset.unwrap_or(0);
        let relation = relation.unwrap_or("supports");
        let mut resolver: Option<CrossResolver> = None;
        let target_pointer;
        if let Some(trunk_name) = target_trunk {
            let resolver_instance = CrossResolver::load_best_effort();
            // New pointers store the canonical target name; aliases resolve
            // for the self-store check and the cited lookups.
            let canonical_trunk = resolver_instance.canonical_trunk(trunk_name);
            let same_store = resolver_instance
                .is_same_store_root(trunk_name, &r)
                .map_err(|d| dangling_cli_error(trunk_name, &d))?;
            if same_store {
                // Self-Trunk canonicalization: store the local 3-key pointer.
                let digest = resolve_cite_target_local(&contract, target)?;
                let length = match length {
                    Some(length) => length,
                    None => super::common::blob_size(&contract, &digest)? as i64 - offset,
                };
                target_pointer = serde_json::json!({
                    "hash": digest, "offset": offset, "length": length
                });
            } else {
                let digest = resolver_instance
                    .resolve_target_digest(trunk_name, target)
                    .map_err(|e| CliError(format!("Trunk {:?}: {}", trunk_name, e)))?;
                let offset_u = usize::try_from(offset).map_err(|_| {
                    CliError(format!(
                        "cross-Trunk target {} in Trunk {:?} is target-dead: span out of bounds",
                        short(&digest, false),
                        trunk_name
                    ))
                })?;
                let length_i = match length {
                    Some(length) => length,
                    None => match resolver_instance
                        .blob_size(trunk_name, &digest)
                        .map_err(|d| dangling_cli_error(trunk_name, &d))?
                    {
                        Some(size) => size as i64 - offset,
                        None => 0,
                    },
                };
                if length_i < 0 {
                    return Err(CliError(format!(
                        "cross-Trunk target {} in Trunk {:?} is target-dead: span out of bounds",
                        short(&digest, false),
                        trunk_name
                    )));
                }
                let span = Span::foreign(digest, offset_u, length_i as usize, canonical_trunk)
                    .map_err(|e| CliError(format!("Trunk {:?}: {}", trunk_name, e)))?;
                target_pointer = span.to_pointer();
            }
            resolver = Some(resolver_instance);
        } else {
            let length = match length {
                Some(length) => length,
                None => super::common::blob_size(&contract, target)? as i64 - offset,
            };
            target_pointer = serde_json::json!({
                "hash": target, "offset": offset, "length": length
            });
        }
        let mut payload = serde_json::json!({
            "claim": claim,
            "target": target_pointer,
            "relation": relation
        });
        if historical {
            let reason = text.unwrap_or("").trim();
            if reason.is_empty() {
                return Err(CliError(
                    "--historical requires a non-empty --text reason".into(),
                ));
            }
            payload["historical"] = serde_json::json!(true);
            payload["reasonText"] = serde_json::json!(reason);
        } else if text.is_some() {
            return Err(CliError("--text is only valid with --historical".into()));
        }
        let event = serde_json::json!({"type": "link", "payload": payload});
        if let Some(resolver) = &resolver {
            validate_foreign_pointers(&event, resolver, &author, allow_sensitive)
                .map_err(CliError)?;
        }
        Ok(write(&mut contract, &event, &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_topic(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    id: &str,
    name: Option<&str>,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let mut payload = serde_json::json!({"id": id});
        if let Some(n) = name {
            payload["name"] = Value::String(n.to_string());
        }
        Ok(write(
            &mut contract,
            &serde_json::json!({"type": "topic-create", "payload": payload}),
            &author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_subtopic(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    parent: &str,
    child: &str,
) -> i32 {
    append_edge(root, trunk, author_, parent, child, "subtopic")
}

pub fn cmd_see_also(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    a: &str,
    b: &str,
) -> i32 {
    append_edge(root, trunk, author_, a, b, "see-also")
}

fn append_edge(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    first: &str,
    second: &str,
    relation: &str,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let source = resolve_topic(&folded, first)?;
        let target = resolve_topic(&folded, second)?;
        let payload = serde_json::json!({"from": source, "to": target, "relation": relation});
        Ok(write(
            &mut contract,
            &serde_json::json!({"type": "edge", "payload": payload}),
            &author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_fact(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    claim: &str,
    kind: &str,
    value: &str,
    cite: Vec<String>,
    reason: Option<&str>,
    allow_sensitive: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        if allow_sensitive && author == "agent" {
            return Err(CliError("an agent may never pass --allow-sensitive".into()));
        }
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let mut payload =
            serde_json::json!({"claim": claim, "kind": kind, "value": parse_scalar(value)?});
        if let Some(reason) = reason {
            payload["reasonText"] = Value::String(reason.to_string());
        }
        let mut resolver: Option<CrossResolver> = None;
        if !cite.is_empty() {
            let mut cites: Vec<Value> = Vec::new();
            let mut maybe_resolver: Option<CrossResolver> = None;
            for spec in &cite {
                let parsed = parse_cite_spec(spec)?;
                if let Some(trunk_name) = &parsed.trunk {
                    let resolver_instance =
                        maybe_resolver.get_or_insert_with(CrossResolver::load_best_effort);
                    // New pointers store the canonical target name; aliases
                    // resolve for the self-store check and cited lookups.
                    let canonical_trunk = resolver_instance.canonical_trunk(trunk_name);
                    let same_store = resolver_instance
                        .is_same_store_root(trunk_name, &r)
                        .map_err(|d| dangling_cli_error(trunk_name, &d))?;
                    if same_store {
                        let length = match parsed.length {
                            Some(length) => length,
                            None => {
                                super::common::blob_size(&contract, &parsed.hash)? as i64
                                    - parsed.offset
                            }
                        };
                        cites.push(serde_json::json!({
                            "hash": parsed.hash,
                            "offset": parsed.offset,
                            "length": length
                        }));
                    } else {
                        let offset_u = usize::try_from(parsed.offset).map_err(|_| {
                            CliError(format!(
                                "cross-Trunk target {} in Trunk {:?} is target-dead: span out of bounds",
                                short(&parsed.hash, false),
                                trunk_name
                            ))
                        })?;
                        let length_i = match parsed.length {
                            Some(length) => length,
                            None => match resolver_instance
                                .blob_size(trunk_name, &parsed.hash)
                                .map_err(|d| dangling_cli_error(trunk_name, &d))?
                            {
                                Some(size) => size as i64 - parsed.offset,
                                None => 0,
                            },
                        };
                        if length_i < 0 {
                            return Err(CliError(format!(
                                "cross-Trunk target {} in Trunk {:?} is target-dead: span out of bounds",
                                short(&parsed.hash, false),
                                trunk_name
                            )));
                        }
                        let span = Span::foreign(
                            parsed.hash.clone(),
                            offset_u,
                            length_i as usize,
                            canonical_trunk,
                        )
                        .map_err(|e| CliError(format!("Trunk {:?}: {}", trunk_name, e)))?;
                        cites.push(span.to_pointer());
                    }
                } else {
                    cites.push(parse_cite(&contract, spec)?);
                }
            }
            resolver = maybe_resolver;
            payload["cites"] = Value::Array(cites);
        }
        let event = serde_json::json!({"type": "fact-added", "payload": payload});
        if let Some(resolver) = &resolver {
            validate_foreign_pointers(&event, resolver, &author, allow_sensitive)
                .map_err(CliError)?;
        }
        Ok(write(&mut contract, &event, &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_link(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    topic: &str,
    item: Option<&str>,
    under: Vec<String>,
    except: Vec<String>,
    dry_run: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        if item.is_none() && under.is_empty() {
            return Err(CliError("link needs an item or --under".into()));
        }
        if item.is_some() && !under.is_empty() {
            return Err(CliError("pass an item or --under, not both".into()));
        }
        if !except.is_empty() && under.is_empty() {
            return Err(CliError("--except requires --under".into()));
        }
        if dry_run && under.is_empty() {
            return Err(CliError("--dry-run is only valid with --under".into()));
        }
        let author = author(author_)?.to_string();
        if !under.is_empty() {
            return link_many(root, trunk, &author, topic, &under, &except, dry_run);
        }
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let topic_id = resolve_topic(&folded, topic)?;
        let item = item.ok_or_else(|| CliError("link needs an item or --under".into()))?;
        let resolved = resolve_item(
            &folded,
            item,
            false,
            Some(&live_arrivals_by_uri(contract.log())),
        )?;
        let payload = serde_json::json!({"claim": membership_key(&topic_id, &resolved), "kind": "membership", "value": resolved});
        Ok(write(
            &mut contract,
            &serde_json::json!({"type": "fact-added", "payload": payload}),
            &author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

fn uri_under(uri: &str, selector: &str) -> bool {
    uri == selector || uri.starts_with(&format!("{selector}/"))
}

fn selectors(values: &[String], flag: &str) -> Result<Vec<String>, CliError> {
    let mut out = Vec::new();
    for value in values {
        let selector = value.trim_end_matches('/');
        if selector.is_empty() {
            return Err(CliError(format!("{flag} needs a non-empty URI")));
        }
        out.push(selector.to_string());
    }
    Ok(out)
}

/// File every live document under one or more URI subtrees (D73).
fn link_many(
    root: Option<&str>,
    trunk: Option<&str>,
    author: &str,
    topic: &str,
    under: &[String],
    except: &[String],
    dry_run: bool,
) -> Result<i32, CliError> {
    let r = store_root(root, trunk)?;
    let mut contract = open(&r);
    if author == "agent" && contract.policy() != "first-party" {
        return Err(CliError("bulk link is human/root only outside first-party: one command would queue N agent proposals; link items individually or have a human run it".into()));
    }
    let folded = contract.fold(None);
    let topic_id = resolve_topic(&folded, topic)?;
    let include = selectors(under, "--under")?;
    let exclude = selectors(except, "--except")?;
    if include.is_empty() {
        return Err(CliError("link --under needs at least one URI".into()));
    }
    let live = live_arrivals_by_uri(contract.log());

    let mut matched: HashMap<String, bool> = include.iter().map(|s| (s.clone(), false)).collect();
    let mut selected: Vec<String> = Vec::new();
    let mut excluded = 0usize;
    let mut sorted_live: Vec<&String> = live.keys().collect();
    sorted_live.sort();
    for uri in sorted_live {
        let hits: Vec<&String> = include.iter().filter(|s| uri_under(uri, s)).collect();
        if hits.is_empty() {
            continue;
        }
        if exclude.iter().any(|s| uri_under(uri, s)) {
            excluded += 1;
            continue;
        }
        for selector in &hits {
            matched.insert((*selector).clone(), true);
        }
        selected.push(uri.clone());
    }
    for selector in &include {
        if !matched.get(selector).copied().unwrap_or(false) {
            eprintln!("warning: no live artifacts under {selector} (after excludes)");
        }
    }
    if !matched.values().any(|v| *v) {
        return Err(CliError(
            "no live artifacts under any --under selector".into(),
        ));
    }

    let mut heads: Vec<(String, String)> = Vec::new();
    let mut ambiguous = 0usize;
    let mut cyclic = 0usize;
    for uri in &selected {
        let arrivals = &live[uri];
        let mut digests: Vec<&String> = arrivals.iter().map(|(_, d)| d).collect();
        digests.dedup();
        let current: Vec<&String> = digests
            .iter()
            .filter(|d| {
                folded
                    .artifacts
                    .get(d.as_str())
                    .map(|a| a.current)
                    .unwrap_or(false)
            })
            .copied()
            .collect();
        if current.len() == 1 {
            heads.push((uri.clone(), current[0].clone()));
            continue;
        }
        if current.len() > 1 {
            ambiguous += 1;
            eprintln!(
                "warning: {uri:?} has {} current heads; skipped (pass a digest or declare lineage)",
                current.len()
            );
            continue;
        }
        let latest = arrivals.last().map(|(_, d)| d.clone()).unwrap();
        if folded.artifacts.contains_key(&latest) {
            heads.push((uri.clone(), latest));
            cyclic += 1;
        } else {
            eprintln!("warning: no live artifact for {uri:?}; skipped");
        }
    }

    let resolved: HashSet<String> = resolved_items(&folded, &topic_id).keys().cloned().collect();
    let raw: HashSet<String> = folded
        .membership
        .get(&topic_id)
        .cloned()
        .unwrap_or_default();
    let mut candidates: Vec<(String, String)> = Vec::new();
    let mut already = 0usize;
    for (uri, head) in &heads {
        if raw.contains(uri)
            || !resolved.is_disjoint(&lineage_component(head, &folded.superseded_by))
        {
            already += 1;
            continue;
        }
        candidates.push((uri.clone(), head.clone()));
    }
    candidates.sort();
    let mut by_digest: HashMap<String, Vec<String>> = HashMap::new();
    for (uri, head) in &candidates {
        by_digest.entry(head.clone()).or_default().push(uri.clone());
    }
    let mut primaries: Vec<(String, Vec<String>)> = by_digest.into_iter().collect();
    primaries.sort_by(|a, b| a.1[0].cmp(&b.1[0]));
    let duplicate: usize = primaries.iter().map(|(_, uris)| uris.len() - 1).sum();

    let summary = format!(
        "linked {}, already filed {already}, excluded {excluded}, ambiguous {ambiguous}, cyclic {cyclic}, duplicate digest {duplicate}",
        primaries.len()
    );
    if dry_run {
        for (digest, uris) in primaries.iter().take(40) {
            let kind = folded
                .artifacts
                .get(digest)
                .and_then(|a| a.kind)
                .map(|k| k.as_str().to_string())
                .unwrap_or_else(|| "-".to_string());
            let extra = if uris.len() > 1 {
                format!("  (+{} more)", uris.len() - 1)
            } else {
                String::new()
            };
            println!(
                "  would link  {}  -> {}  [{kind}]{extra}",
                uris[0],
                &digest[..12]
            );
        }
        if primaries.len() > 40 {
            println!("  ... (+{} more)", primaries.len() - 40);
        }
        println!("would link {}, already filed {already}, excluded {excluded}, ambiguous {ambiguous}, cyclic {cyclic}, duplicate digest {duplicate}; dry run, nothing committed", primaries.len());
        return Ok(EXIT_OK);
    }
    if primaries.is_empty() {
        println!("{summary}");
        return Ok(EXIT_OK);
    }
    for (digest, uris) in &primaries {
        let payload = serde_json::json!({"claim": membership_key(&topic_id, digest), "kind": "membership", "value": digest});
        if let AppendResult::Reject(rej) = contract.append(
            &serde_json::json!({"type": "fact-added", "payload": payload}),
            author,
        ) {
            super::common::print_reject(
                rej.reason,
                rej.detail.as_deref(),
                rej.proposal.as_deref(),
                Some(&r),
                &format!(" for {}", uris[0]),
            );
            return Ok(EXIT_REFUSED);
        }
    }
    println!("{summary}");
    Ok(EXIT_OK)
}

pub fn cmd_unlink(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    topic: &str,
    item: &str,
    reason: &str,
    text: Option<&str>,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let topic_id = resolve_topic(&folded, topic)?;
        let candidates = unlink_candidates(&folded, contract.log(), item);
        let claim_ids: HashSet<String> = candidates
            .iter()
            .map(|c| claim_id(&membership_key(&topic_id, c)))
            .collect();
        let withdrawn = contract.log().withdrawn();
        let targets: Vec<String> = contract
            .log()
            .events()
            .iter()
            .filter(|e| {
                matches!(e.event_type, EventType::FactAdded | EventType::FactReplaced)
                    && e.payload.get("kind").and_then(Value::as_str)
                        == Some(FactKind::Membership.as_str())
                    && claim_ids.contains(&claim_id(e.payload["claim"].as_str().unwrap_or("")))
                    && !withdrawn.contains(&e.hash)
            })
            .map(|e| e.hash.clone())
            .collect();
        if targets.is_empty() {
            return Err(CliError(format!(
                "no link of {} in topic {}",
                py_repr_str(item),
                py_repr_str(topic_id)
            )));
        }
        for target in &targets {
            let mut payload = serde_json::json!({"target": target, "reason": reason});
            if let Some(t) = text {
                payload["reasonText"] = Value::String(t.to_string());
            }
            let code = write(
                &mut contract,
                &serde_json::json!({"type": "withdraw", "payload": payload}),
                &author,
                &r,
            );
            if code != EXIT_OK {
                return Ok(code);
            }
        }
        println!(
            "unlinked {} from {} ({} event(s) withdrawn)",
            py_repr_str(item),
            py_repr_str(&topic_id),
            targets.len()
        );
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

fn unlink_candidates(
    folded: &bonsai_projection::fold::Fold,
    log: &bonsai_substrate::log::Log,
    reference: &str,
) -> HashSet<String> {
    let live = live_arrivals_by_uri(log);
    let mut candidates: HashSet<String> = HashSet::from([reference.to_string()]);
    let uri = uri_key(&live, reference, true).ok().flatten();
    if let Some(uri) = uri {
        let digests: HashSet<String> = live
            .get(&uri)
            .map(|a| a.iter().map(|(_, d)| d.clone()).collect())
            .unwrap_or_default();
        for d in &digests {
            candidates.insert(d.clone());
            candidates.extend(lineage_component(d, &folded.superseded_by));
        }
        return candidates;
    }
    if let Ok(item) = resolve_item(folded, reference, false, Some(&live)) {
        candidates.insert(item);
    }
    candidates
}

pub fn cmd_withdraw(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    target: &str,
    reason: &str,
    text: Option<&str>,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let target = resolve_withdraw_target(&contract, target)?;
        let mut payload = serde_json::json!({"target": target, "reason": reason});
        if let Some(t) = text {
            payload["reasonText"] = Value::String(t.to_string());
        }
        Ok(write(
            &mut contract,
            &serde_json::json!({"type": "withdraw", "payload": payload}),
            &author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

fn resolve_withdraw_target(contract: &Contract, spec: &str) -> Result<String, CliError> {
    if contract.log().get_by_hash(spec).is_some() {
        return Ok(spec.to_string());
    }
    let folded = contract.fold(None);
    if let Some(a) = folded.artifacts.get(spec) {
        return contract
            .log()
            .event_at(a.seq)
            .map(|e| e.hash)
            .ok_or_else(|| {
                CliError(format!(
                    "the live event for {} is missing from the log",
                    py_repr_str(spec)
                ))
            });
    }
    if let Some(b) = folded.beliefs.get(spec) {
        return contract
            .log()
            .event_at(b.seq)
            .map(|e| e.hash)
            .ok_or_else(|| {
                CliError(format!(
                    "the live event for {} is missing from the log",
                    py_repr_str(spec)
                ))
            });
    }
    Err(CliError(format!(
        "no event or live artifact/belief matches {} (pass an event hash from `bonsai log --full`)",
        py_repr_str(spec)
    )))
}

pub fn cmd_mark(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    target: &str,
    level: Option<&str>,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let mut payload = serde_json::json!({"target": target});
        if let Some(l) = level {
            payload["level"] = Value::String(l.to_string());
        }
        Ok(write(
            &mut contract,
            &serde_json::json!({"type": "sensitivity-mark", "payload": payload}),
            &author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_policy(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    set: Option<&str>,
    json: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        if set.is_none() {
            if json {
                println!(
                    "{}",
                    crate::pyjson::dumps_opts(
                        &serde_json::json!({"agent": contract.policy()}),
                        None,
                        true,
                        true
                    )
                );
            } else {
                println!("agent: {}", contract.policy());
            }
            return Ok(EXIT_OK);
        }
        let author = author(author_)?.to_string();
        let code = write(
            &mut contract,
            &serde_json::json!({"type": "policy-set", "payload": {"agent": set}}),
            &author,
            &r,
        );
        if code == EXIT_OK {
            println!("policy: agent -> {}", set.unwrap());
        }
        Ok(code)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

// ------------------------------------------------------------ note tracking + sync

fn current_trunk_name(registry: &TrunkRegistry, trunk: Option<&str>) -> String {
    trunk
        .map(str::to_string)
        .or_else(|| std::env::var("BONSAI_TRUNK").ok())
        .or_else(|| registry.current.clone())
        .unwrap_or_default()
}

pub fn cmd_track(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    reference: &str,
    kind: Option<&str>,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let registry = registry()?;
        let roots = registry.roots_for(&current_trunk_name(&registry, trunk));
        let candidate = PathBuf::from(super::common::expanduser(reference));
        let (uri, path) = if candidate.is_absolute() || candidate.exists() {
            let m = uri_for_path(&candidate, &roots).ok_or_else(|| {
                CliError(format!(
                    "{} is under no registered root; run `roots add <label> <path>` first",
                    py_repr_str(reference)
                ))
            })?;
            (m.1, candidate.canonicalize().ok())
        } else {
            let live: HashMap<String, Vec<(u64, String)>> = live_arrivals_by_uri(contract.log());
            let keys: HashMap<String, ()> = live.keys().map(|k| (k.clone(), ())).collect();
            let m = uri_key(&keys, reference, true)?;
            match m {
                Some(m) => {
                    let p = path_for_uri(&m, &roots);
                    (m, p)
                }
                None => return Err(CliError(format!("{} is neither an existing path under a registered root nor a recorded source URI", py_repr_str(reference)))),
            }
        };
        let folded = contract.fold(None);
        let tracked: HashSet<String> = folded
            .facts
            .iter()
            .filter(|((k, _), _)| *k == FactKind::Track)
            .map(|((_, _), f)| f.claim.clone())
            .collect();
        if tracked.contains(&uri) {
            println!("already tracked: {uri}");
            return Ok(EXIT_OK);
        }
        let head = latest_arrivals(contract.log()).get(&uri).cloned();
        let is_agent = author == "agent";
        let first_party = contract.policy() == "first-party";
        if is_agent && head.is_none() && !first_party {
            return Err(CliError(format!("{} has no live arrival; an agent may only track an existing document outside first-party (a human must arrive the first version)", py_repr_str(&uri))));
        }
        let mut arrived = false;
        if !is_agent || first_party {
            let mut data: Option<Vec<u8>> = None;
            if head.is_none() {
                let p = path.clone().ok_or_else(|| CliError(format!("{} has no live arrival and no readable file; register a root or arrive the bytes first", py_repr_str(&uri))))?;
                if !p.is_file() {
                    return Err(CliError(format!("{} has no live arrival and no readable file; register a root or arrive the bytes first", py_repr_str(&uri))));
                }
                data = Some(std::fs::read(&p).map_err(|e| CliError(e.to_string()))?);
            } else if let Some(p) = &path {
                if p.is_file() {
                    let candidate = std::fs::read(p).map_err(|e| CliError(e.to_string()))?;
                    if sha256_hex(&candidate) != head.clone().unwrap() {
                        data = Some(candidate);
                    }
                }
            }
            if let Some(data) = data {
                // The same secret gate the watcher and `sync` apply (D7).
                if let Some(shape) = crate::ops::secret_shape(&data) {
                    return Err(CliError(format!(
                        "{} matches {shape}; redact the credential, or arrive it explicitly with `bonsai arrive` if intentional",
                        py_repr_str(&uri)
                    )));
                }
                let mut k = kind.map(str::to_string);
                if k.is_none() {
                    k = head
                        .as_ref()
                        .and_then(|h| folded.artifacts.get(h))
                        .and_then(|a| a.kind)
                        .map(|kk| kk.as_str().to_string())
                        .or_else(|| Some("note".to_string()));
                }
                let mut payload = serde_json::json!({"sha256": contract.put(&data), "size": data.len(), "source_uri": uri.clone()});
                if let Some(m) = path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .and_then(guess_mime)
                {
                    payload["mime"] = Value::String(m.to_string());
                }
                if let Some(k) = &k {
                    payload["kind"] = Value::String(k.clone());
                }
                if let Some(h) = &head {
                    payload["supersedes"] = Value::String(h.clone());
                }
                if let AppendResult::Reject(rej) = contract.append(
                    &serde_json::json!({"type": "artifact-arrived", "payload": payload}),
                    &author,
                ) {
                    super::common::print_reject(
                        rej.reason,
                        rej.detail.as_deref(),
                        rej.proposal.as_deref(),
                        Some(&r),
                        "",
                    );
                    return Ok(EXIT_REFUSED);
                }
                arrived = true;
            }
        }
        if let AppendResult::Reject(rej) = contract.append(&serde_json::json!({"type": "fact-added", "payload": {"claim": uri.clone(), "kind": "track", "value": true}}), &author) {
            super::common::print_reject(rej.reason, rej.detail.as_deref(), rej.proposal.as_deref(), Some(&r), "");
            return Ok(EXIT_REFUSED);
        }
        let suffix = if arrived { " (mirrored)" } else { "" };
        println!("tracked: {uri}{suffix}");
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_untrack(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    uri: &str,
    reason: &str,
    text: Option<&str>,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let tracked: HashMap<String, ()> = folded
            .facts
            .iter()
            .filter(|((k, _), _)| *k == FactKind::Track)
            .map(|((_, _), f)| (f.claim.clone(), ()))
            .collect();
        let match_ = uri_key(&tracked, uri, true)?
            .ok_or_else(|| CliError(format!("not tracked: {}", py_repr_str(uri))))?;
        let withdrawn = contract.log().withdrawn();
        let targets: Vec<String> = contract
            .log()
            .events()
            .iter()
            .filter(|e| {
                matches!(e.event_type, EventType::FactAdded | EventType::FactReplaced)
                    && e.payload.get("kind").and_then(Value::as_str)
                        == Some(FactKind::Track.as_str())
                    && e.payload.get("claim").and_then(Value::as_str) == Some(&match_)
                    && !withdrawn.contains(&e.hash)
            })
            .map(|e| e.hash.clone())
            .collect();
        if targets.is_empty() {
            return Err(CliError(format!("not tracked: {}", py_repr_str(match_))));
        }
        for target in &targets {
            let mut payload = serde_json::json!({"target": target, "reason": reason});
            if let Some(t) = text {
                payload["reasonText"] = Value::String(t.to_string());
            }
            let code = write(
                &mut contract,
                &serde_json::json!({"type": "withdraw", "payload": payload}),
                &author,
                &r,
            );
            if code != EXIT_OK {
                return Ok(code);
            }
        }
        println!("untracked: {match_}");
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_refresh(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    dry_run: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let registry = registry()?;
        let trunk_name = trunk
            .map(str::to_string)
            .or_else(|| std::env::var("BONSAI_TRUNK").ok())
            .or_else(|| registry.current.clone())
            .unwrap_or_default();
        let roots = registry.roots_for(&trunk_name);
        let folded = contract.fold(None);
        let tracked: HashSet<String> = folded
            .facts
            .iter()
            .filter(|((k, _), _)| *k == FactKind::Track)
            .map(|((_, _), f)| f.claim.clone())
            .collect();
        let latest = latest_arrivals(contract.log());
        let live = live_arrivals_by_uri(contract.log());

        let mut would: Vec<(String, Value)> = Vec::new();
        let mut current = 0usize;
        let mut unrefreshable: Vec<(String, String)> = Vec::new();
        let mut rollbacks: Vec<String> = Vec::new();
        let mut forks: Vec<String> = Vec::new();
        for uri in {
            let mut v: Vec<&String> = tracked.iter().collect();
            v.sort();
            v
        } {
            let path = path_for_uri(uri, &roots);
            if path.is_none() {
                unrefreshable.push((uri.clone(), "unresolvable".to_string()));
                continue;
            }
            let path = path.unwrap();
            if !path.is_file() {
                unrefreshable.push((uri.clone(), "source-gone".to_string()));
                continue;
            }
            let data = std::fs::read(&path).map_err(|e| CliError(e.to_string()))?;
            let digest = sha256_hex(&data);
            let arrivals = live.get(uri);
            if arrivals.map(|a| a.len()).unwrap_or(0) > 1 {
                forks.push(uri.clone());
            }
            let head = latest.get(uri).cloned();
            if head.as_deref() == Some(digest.as_str()) {
                current += 1;
                continue;
            }
            // A file matching an older stored version is a rollback: recording
            // it forward would close a live cycle. `rewind` performs it.
            if head.is_some() && arrivals.is_some_and(|a| a.iter().any(|(_, d)| d == &digest)) {
                rollbacks.push(uri.clone());
                continue;
            }
            let inherited = head
                .as_ref()
                .and_then(|h| folded.artifacts.get(h))
                .and_then(|a| a.kind)
                .map(|k| k.as_str().to_string());
            let mut payload = serde_json::json!({
                "sha256": if dry_run { digest.clone() } else { contract.put(&data) },
                "size": data.len(),
                "source_uri": uri.clone(),
            });
            if let Some(m) = guess_mime(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref(),
            ) {
                payload["mime"] = Value::String(m.to_string());
            }
            if let Some(h) = &head {
                payload["supersedes"] = Value::String(h.clone());
            }
            if let Some(k) = &inherited {
                payload["kind"] = Value::String(k.clone());
            }
            would.push((uri.clone(), payload));
        }

        for (uri, status) in &unrefreshable {
            println!("  {status:<12} {uri}");
        }
        for (uri, _) in &would {
            println!("  {:<12} {uri}", "behind");
        }
        for uri in &rollbacks {
            println!("  {:<12} {uri}", "rollback");
        }
        for uri in &forks {
            println!("  {:<12} {uri}", "fork");
        }

        if dry_run {
            println!("{} would refresh; dry run, nothing committed", would.len());
            return Ok(EXIT_OK);
        }

        let events: Vec<(Value, String)> = would
            .iter()
            .map(|(uri, payload)| {
                (
                    serde_json::json!({"type": "artifact-arrived", "payload": payload}),
                    uri.clone(),
                )
            })
            .collect();
        for (event, uri) in &events {
            if let Some(refusal) = contract.preflight(event, &author) {
                super::common::print_reject(
                    refusal.reason,
                    refusal.detail.as_deref(),
                    refusal.proposal.as_deref(),
                    Some(&r),
                    &format!(" for {uri}"),
                );
                eprintln!("nothing committed; pre-flight refused the batch");
                return Ok(EXIT_REFUSED);
            }
        }
        for (event, uri) in &events {
            if let AppendResult::Reject(rej) = contract.append(event, &author) {
                super::common::print_reject(
                    rej.reason,
                    rej.detail.as_deref(),
                    rej.proposal.as_deref(),
                    Some(&r),
                    &format!(" for {uri}"),
                );
                eprintln!(
                    "internal: a pre-flighted arrival was refused; earlier arrivals are committed"
                );
                return Ok(EXIT_INTERNAL);
            }
        }
        println!(
            "{} refreshed, {current} current, {} unrefreshable, {} rollback(s), {} fork(s)",
            would.len(),
            unrefreshable.len(),
            rollbacks.len(),
            forks.len()
        );
        if !rollbacks.is_empty() {
            println!(
                "a rollback needs `bonsai rewind <uri>`: the file matches an older stored version"
            );
        }
        if !forks.is_empty() {
            println!("a fork needs `bonsai rewind <uri>` after checking the file; multiple versions are live");
        }
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_sync(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    directory: &str,
    include: Vec<String>,
    exclude: Vec<String>,
    uri_prefix: Option<&str>,
    kind: Option<&str>,
    kind_all: Option<&str>,
    dry_run: bool,
    propose: bool,
    no_supersede: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        if kind.is_some() && kind_all.is_some() {
            return Err(CliError("pass --kind or --kind-all, not both".into()));
        }
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let sync_author = if propose {
            let a = author(author_)?.to_string();
            if a != "agent" {
                return Err(CliError("sync --propose requires --author agent".into()));
            }
            if contract.policy() != "suggestions" {
                return Err(CliError(format!(
                    "sync --propose requires the 'suggestions' policy (current: {})",
                    contract.policy()
                )));
            }
            a
        } else if !dry_run && author(author_)? == "agent" && contract.policy() != "first-party" {
            return Err(CliError("bulk sync is human/root only outside first-party: one command would queue N agent proposals; use --propose to queue them deliberately".into()));
        } else {
            author(author_)?.to_string()
        };
        let root_dir = PathBuf::from(super::common::expanduser(directory))
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(super::common::expanduser(directory)));
        if !root_dir.is_dir() {
            return Err(CliError(format!("not a directory: {}", root_dir.display())));
        }
        let prefix = uri_prefix.map(str::to_string).unwrap_or_else(|| {
            root_dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
        });
        let include = if include.is_empty() {
            vec!["*.md".to_string()]
        } else {
            include
        };
        let latest = latest_arrivals(contract.log());
        let folded = contract.fold(None);
        let files = scan(&root_dir, &include, &exclude)?;

        let mut arrivals: Vec<Arrival> = Vec::new();
        let mut rekinds: HashMap<String, (Option<String>, Vec<String>)> = HashMap::new();
        let mut skipped_secrets = 0usize;
        for path in &files {
            let data = std::fs::read(path).map_err(|e| CliError(e.to_string()))?;
            let rel = path
                .strip_prefix(&root_dir)
                .map_err(|_| CliError("path".into()))?
                .to_string_lossy()
                .to_string();
            let uri = if prefix.is_empty() {
                rel.clone()
            } else {
                format!("{prefix}/{rel}")
            };
            // The same secret gate the watcher applies (D7): a credential
            // shape never enters the store through a bulk sync; the file is
            // skipped and reported, the batch continues.
            if let Some(shape) = crate::ops::secret_shape(&data) {
                eprintln!(
                    "skipped {uri}: matches {shape} — redact, or arrive explicitly if intentional"
                );
                skipped_secrets += 1;
                continue;
            }
            let digest = if dry_run {
                sha256_hex(&data)
            } else {
                contract.put(&data)
            };
            let previous = latest.get(&uri).cloned();
            let prior_kind = previous
                .as_ref()
                .and_then(|p| folded.artifacts.get(p))
                .and_then(|a| a.kind);
            let prior = prior_kind.map(|k| k.as_str().to_string());
            if previous.as_deref() == Some(digest.as_str()) {
                if let Some(ka) = kind_all {
                    if prior.as_deref() != Some(ka) {
                        let entry = rekinds
                            .entry(digest.clone())
                            .or_insert((prior.clone(), Vec::new()));
                        entry.1.push(uri.clone());
                    }
                }
                continue;
            }
            let mime = guess_mime(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref(),
            );
            let supersedes = if previous.is_some() && !no_supersede {
                previous.clone()
            } else {
                None
            };
            let effective = if kind_all.is_some() {
                kind_all.map(str::to_string)
            } else if prior.is_some() {
                prior.clone()
            } else {
                kind.map(str::to_string)
            };
            let status = if previous.is_some() { "changed" } else { "new" };
            arrivals.push((
                status.to_string(),
                uri,
                digest,
                data.len(),
                mime,
                supersedes,
                effective,
            ));
        }
        if kind_all.is_some() {
            let covered: HashSet<&String> =
                arrivals.iter().map(|(_, _, d, _, _, _, _)| d).collect();
            rekinds.retain(|digest, _| !covered.contains(digest));
        }

        println!(
            "scanning {}  ({} files match)",
            root_dir.display(),
            files.len()
        );
        let mut lines: Vec<String> = arrivals
            .iter()
            .map(|(status, uri, _d, _s, _m, _sup, k)| {
                format!("  {status:<8} {uri}  [{}]", k.as_deref().unwrap_or("-"))
            })
            .collect();
        for digest in {
            let mut v: Vec<&String> = rekinds.keys().collect();
            v.sort();
            v
        } {
            let (prior, uris) = &rekinds[digest];
            lines.push(format!(
                "  rekind   {}  [{} -> {}]  {}",
                &digest[..12],
                prior.as_deref().unwrap_or("-"),
                kind_all.unwrap_or(""),
                uris.to_vec().join(", ")
            ));
        }
        for line in lines.iter().take(40) {
            println!("{line}");
        }
        if lines.len() > 40 {
            println!("  ... (+{} more)", lines.len() - 40);
        }

        let mut seqs: Vec<u64> = Vec::new();
        if !dry_run {
            let mut events: Vec<(Value, String)> = Vec::new();
            for (status, uri, digest, size, mime, supersedes, kind) in &arrivals {
                let mut payload = serde_json::json!({"sha256": digest, "size": size});
                if let Some(m) = mime {
                    payload["mime"] = Value::String(m.to_string());
                }
                if let Some(k) = kind {
                    payload["kind"] = Value::String(k.clone());
                }
                if let Some(s) = supersedes {
                    payload["supersedes"] = Value::String(s.clone());
                }
                payload["source_uri"] = Value::String(uri.clone());
                let _ = status;
                events.push((
                    serde_json::json!({"type": "artifact-arrived", "payload": payload}),
                    uri.clone(),
                ));
            }
            for digest in {
                let mut v: Vec<&String> = rekinds.keys().collect();
                v.sort();
                v
            } {
                let (_prior, uris) = &rekinds[digest];
                let label = uris.to_vec().join(", ");
                events.push((serde_json::json!({"type": "artifact-arrived", "payload": {"sha256": digest, "kind": kind_all}}), label));
            }

            if propose {
                let pending: HashSet<Vec<u8>> = proposals(contract.log(), false)
                    .iter()
                    .map(|e| canonical_json(&embedded_event(e)).unwrap_or_default())
                    .collect();
                let mut pending = pending;
                let mut proposed = 0usize;
                let mut skipped = 0usize;
                let mut failures = 0usize;
                for (event, label) in &events {
                    let key = canonical_json(event).unwrap_or_default();
                    if pending.contains(&key) {
                        skipped += 1;
                        continue;
                    }
                    pending.insert(key);
                    match contract.append(event, &sync_author) {
                        AppendResult::Reject(rej)
                            if rej.reason == RejectReason::ApprovalRequired =>
                        {
                            proposed += 1
                        }
                        AppendResult::Reject(rej) if rej.reason == RejectReason::Forbidden => {
                            failures += 1;
                            eprintln!(
                                "  forbidden {label}: {}",
                                rej.detail.as_deref().unwrap_or("")
                            );
                        }
                        AppendResult::Reject(rej) => {
                            failures += 1;
                            eprintln!(
                                "  refused {label}: {}: {}",
                                rej.reason.as_str(),
                                rej.detail.as_deref().unwrap_or("")
                            );
                        }
                        AppendResult::Accept(_) => {
                            failures += 1;
                            eprintln!("  landed {label} unexpectedly; the policy allowed it");
                        }
                    }
                }
                println!("{proposed} proposals recorded; {skipped} already pending; {} blobs cached (unreferenced until approved)", arrivals.len());
                return Ok(if failures > 0 { EXIT_REFUSED } else { EXIT_OK });
            }

            for (event, label) in &events {
                if let Some(refusal) = contract.preflight(event, &sync_author) {
                    super::common::print_reject(
                        refusal.reason,
                        refusal.detail.as_deref(),
                        refusal.proposal.as_deref(),
                        Some(&r),
                        &format!(" for {label}"),
                    );
                    eprintln!("nothing committed; pre-flight refused the batch");
                    return Ok(EXIT_REFUSED);
                }
            }
            for (event, label) in &events {
                match contract.append(event, &sync_author) {
                    AppendResult::Reject(rej) => {
                        super::common::print_reject(
                            rej.reason,
                            rej.detail.as_deref(),
                            rej.proposal.as_deref(),
                            Some(&r),
                            &format!(" for {label}"),
                        );
                        eprintln!("internal: a pre-flighted arrival was refused; earlier arrivals are committed");
                        return Ok(EXIT_INTERNAL);
                    }
                    AppendResult::Accept(a) => seqs.push(a.event.seq),
                }
            }
        }

        let new_count = arrivals.iter().filter(|(s, ..)| s == "new").count();
        let changed_count = arrivals.len() - new_count;
        let unchanged = files.len() - arrivals.len() - skipped_secrets;
        let summary = format!(
            "{unchanged} unchanged, {new_count} new, {changed_count} changed, {} kind-only{}",
            rekinds.len(),
            if skipped_secrets > 0 {
                format!(", {skipped_secrets} secret-skipped")
            } else {
                String::new()
            }
        );
        if dry_run {
            println!("{summary}; dry run, nothing committed");
        } else if !seqs.is_empty() {
            println!(
                "{summary}; committed {} arrivals (seq {}..{})",
                seqs.len(),
                seqs[0],
                seqs[seqs.len() - 1]
            );
        } else {
            println!("{summary}; nothing to commit");
        }
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

// ------------------------------------------------------------ approval

pub fn cmd_decline(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    proposal: &str,
    text: Option<&str>,
) -> i32 {
    match (|| -> Result<i32, CliError> {
        let author = author(author_)?;
        if author == "agent" {
            return Err(CliError("decline requires --author human or root".into()));
        }
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let proposal = resolve_proposal(contract.log(), Some(proposal), None, None, false)?;
        let mut payload = serde_json::json!({ "proposal": proposal });
        if let Some(t) = text {
            payload["reasonText"] = Value::String(t.to_string());
        }
        Ok(write(
            &mut contract,
            &serde_json::json!({ "type": "proposal-declined", "payload": payload }),
            author,
            &r,
        ))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_review(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>) -> i32 {
    use std::io::Write;
    match (|| -> Result<i32, CliError> {
        author(author_)?;
        let r = store_root(root, trunk)?;
        let contract = open(&r);
        let pending = proposals(contract.log(), false);
        if pending.is_empty() {
            println!("queue empty: no proposals awaiting approval");
            return Ok(EXIT_OK);
        }
        let stdin = std::io::stdin();
        let (mut approved, mut declined, mut skipped) = (0usize, 0usize, 0usize);
        for (i, e) in pending.iter().enumerate() {
            let embedded = super::resolve::embedded_event(e);
            let mut label = proposal_label(e);
            if matches!(
                embedded.get("type").and_then(Value::as_str),
                Some("belief-added") | Some("artifact-arrived")
            ) {
                if let Some(d) = embedded
                    .get("payload")
                    .and_then(|p| p.get("sha256"))
                    .and_then(Value::as_str)
                {
                    if let Some(bytes) = contract.resolve(d) {
                        let text = String::from_utf8_lossy(&bytes);
                        let snip: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        let snip: String = snip.chars().take(200).collect();
                        label.push_str(&format!("  \"{snip}\""));
                    }
                }
            }
            println!("\n[{}/{}] {label}", i + 1, pending.len());
            let submitter = e
                .payload
                .get("author")
                .and_then(Value::as_str)
                .unwrap_or("?");
            println!(
                "      proposal {}  (submitted by {submitter})",
                &e.hash[..12.min(e.hash.len())]
            );
            print!("  [a]pprove  [d]ecline  [s]kip  [q]uit > ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            if stdin.read_line(&mut line).map(|n| n == 0).unwrap_or(true) {
                break;
            }
            match line.trim().chars().next() {
                Some('a') | Some('A') => {
                    let code = cmd_approve(
                        root,
                        trunk,
                        author_,
                        Some(e.hash.as_str()),
                        None,
                        None,
                        false,
                        None,
                        None,
                        None,
                        None,
                        false,
                        None,
                        None,
                        false,
                        None,
                        false,
                        false,
                    );
                    if code == EXIT_OK {
                        approved += 1;
                    }
                }
                Some('d') | Some('D') => {
                    let code = cmd_decline(root, trunk, author_, &e.hash, None);
                    if code == EXIT_OK {
                        declined += 1;
                    }
                }
                Some('q') | Some('Q') => break,
                _ => skipped += 1,
            }
        }
        let remaining = pending.len() - approved - declined - skipped;
        println!(
            "\nreview: approved {approved}, declined {declined}, skipped {skipped}, remaining {remaining}"
        );
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

fn approval_payload(
    proposal: &str,
    accepted: &str,
    role: Option<&str>,
    batch: Option<&str>,
    batch_size: Option<i64>,
    note: Option<&str>,
) -> Value {
    let mut payload = serde_json::json!({"proposal": proposal, "event": accepted});
    if let Some(r) = role {
        payload["role"] = Value::String(r.to_string());
    }
    if let Some(b) = batch {
        payload["batch"] = Value::String(b.to_string());
        payload["batch_size"] = serde_json::json!(batch_size.unwrap_or(0));
    }
    if let Some(n) = note {
        payload["note"] = Value::String(n.to_string());
    }
    payload
}

pub fn cmd_approve(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    proposal: Option<&str>,
    uri: Option<&str>,
    digest: Option<&str>,
    last: bool,
    edit: Option<&str>,
    mime: Option<&str>,
    kind: Option<&str>,
    note: Option<&str>,
    batch: bool,
    ty: Option<&str>,
    limit: Option<i64>,
    dry_run: bool,
    plan: Option<&str>,
    full: bool,
    allow_sensitive: bool,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        if allow_sensitive && author == "agent" {
            return Err(CliError("an agent may never pass --allow-sensitive".into()));
        }
        if author == "agent" {
            return Err(CliError("approve requires --author human or root".into()));
        }
        if let Some(n) = note {
            if n.chars().count() > NOTE_MAX {
                return Err(CliError(format!(
                    "--note must be at most {NOTE_MAX} characters"
                )));
            }
        }
        if batch {
            return approve_batch(
                root,
                trunk,
                &author,
                uri,
                ty,
                limit,
                dry_run,
                plan,
                note,
                full,
                edit,
                proposal,
                digest,
                last,
                allow_sensitive,
            );
        }
        if plan.is_some() || dry_run {
            return Err(CliError(
                "--plan/--dry-run are only valid with --batch".into(),
            ));
        }
        if ty.is_some() || limit.is_some() {
            return Err(CliError(
                "--type/--limit are only valid with --batch".into(),
            ));
        }
        if (mime.is_some() || kind.is_some()) && edit.is_none() {
            return Err(CliError("--mime/--kind require --edit".into()));
        }
        let selectors =
            proposal.is_some() as u8 + uri.is_some() as u8 + digest.is_some() as u8 + last as u8;
        if selectors != 1 {
            return Err(CliError(
                "name the proposal once: a hash, --uri, --digest, or --last".into(),
            ));
        }
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let proposal_hash = resolve_proposal(contract.log(), proposal, uri, digest, last)?;
        let proposal_event = contract
            .log()
            .get_by_hash(&proposal_hash)
            .ok_or_else(|| CliError(format!("no event matches {}", &proposal_hash[..12])))?;
        if proposal_event.event_type != EventType::RejectedClaim
            || proposal_event.payload.get("reason").and_then(Value::as_str)
                != Some(RejectReason::ApprovalRequired.as_str())
        {
            return Err(CliError(format!(
                "{} is not a proposal awaiting approval",
                &proposal_hash[..12]
            )));
        }
        if approved_proposals(contract.log()).contains(&proposal_hash) {
            return Err(CliError(format!(
                "proposal {} is already approved",
                &proposal_hash[..12]
            )));
        }
        let embedded = proposal_event
            .payload
            .get("event")
            .cloned()
            .unwrap_or(Value::Object(Default::default()));
        if !embedded.is_object() {
            return Err(CliError(format!(
                "proposal {} carries no embedded event",
                &proposal_hash[..12]
            )));
        }
        // Warn when another pending proposal would collide with this one.
        let pending_conflicts = batch_conflicts(
            &proposals(contract.log(), false)
                .iter()
                .map(|e| (e.hash.clone(), embedded_event(e)))
                .collect::<Vec<_>>(),
        );
        for (key, hashes) in &pending_conflicts {
            if hashes.contains(&proposal_hash) {
                eprintln!(
                    "warning: other {} are pending; approving both would fork the document or overwrite the value. Approve one and leave the others queued.",
                    conflict_label(key)
                );
                break;
            }
        }
        let role = edit.map(|_| "coauthor");
        let event = match edit {
            Some(path) => coauthor_event(&mut contract, &embedded, path, mime, kind)?,
            None => embedded.clone(),
        };
        // Pre-validate the gate's lineage-currency check before the first append.
        if let Some(stale) = stale_lineage(
            &contract.fold(None),
            contract.log(),
            &event,
            proposal_event.seq,
        ) {
            let mut attempt = serde_json::json!({"type": "approval", "payload": {"proposal": proposal_hash.clone()}});
            if let Some(role) = role {
                attempt["payload"]["role"] = Value::String(role.to_string());
            }
            let recorded = contract.record_refusal(
                &attempt,
                &author,
                RejectReason::ApprovalLineageStale,
                Some(&stale),
            );
            let rec_hash = match &recorded {
                AppendResult::Reject(r) => r
                    .proposal
                    .as_deref()
                    .map(|p| &p[..p.len().min(12)])
                    .unwrap_or(""),
                AppendResult::Accept(_) => "",
            };
            eprintln!("refused (approval-lineage-stale): {stale}; re-propose against the current head (recorded {rec_hash})");
            return Ok(EXIT_REFUSED);
        }
        // Re-run the cross-Trunk validity/currency/sensitivity check on the
        // proposal payload before accepting it: a foreign cite that drifted
        // while queued must not land as unlinked accepted content.
        let cross_resolver = CrossResolver::load_best_effort();
        if let Err(detail) =
            validate_foreign_pointers(&event, &cross_resolver, &author, allow_sensitive)
        {
            let mut attempt = serde_json::json!({"type": "approval", "payload": {"proposal": proposal_hash.clone()}});
            if let Some(role) = role {
                attempt["payload"]["role"] = Value::String(role.to_string());
            }
            let recorded = contract.record_refusal(
                &attempt,
                &author,
                RejectReason::ApprovalLineageStale,
                Some(&detail),
            );
            let rec_hash = match &recorded {
                AppendResult::Reject(r) => r
                    .proposal
                    .as_deref()
                    .map(|p| &p[..p.len().min(12)])
                    .unwrap_or(""),
                AppendResult::Accept(_) => "",
            };
            eprintln!("refused (approval-lineage-stale): {detail} (recorded {rec_hash})");
            // A dangling cited store is reported as a usage-style failure
            // while still recording the refusal above.
            return Ok(if detail.contains(": dangling: ") {
                super::common::EXIT_USAGE
            } else {
                EXIT_REFUSED
            });
        }
        println!(
            "proposal {}: {}",
            &proposal_hash[..12],
            summarize_event(
                EventType::from_str(embedded.get("type").and_then(Value::as_str).unwrap_or(""))
                    .unwrap_or(EventType::RejectedClaim),
                embedded
                    .get("payload")
                    .unwrap_or(&Value::Object(Default::default())),
                true
            )
        );
        if role == Some("coauthor") {
            println!("co-authorship: the accepted content is your edited version");
        }
        if let AppendResult::Reject(rej) = contract.append(&event, &author) {
            super::common::print_reject(
                rej.reason,
                rej.detail.as_deref(),
                rej.proposal.as_deref(),
                None,
                "",
            );
            return Ok(EXIT_REFUSED);
        }
        let accepted = match contract.log().head() {
            Some(h) => h,
            None => return Ok(EXIT_INTERNAL),
        };
        let link_payload = approval_payload(&proposal_hash, &accepted.hash, role, None, None, note);
        if let AppendResult::Reject(rej) = contract.append(
            &serde_json::json!({"type": "approval", "payload": link_payload}),
            &author,
        ) {
            super::common::print_reject(
                rej.reason,
                rej.detail.as_deref(),
                rej.proposal.as_deref(),
                None,
                "",
            );
            return Ok(EXIT_REFUSED);
        }
        let approval_seq = contract.log().head().map(|h| h.seq).unwrap_or(0);
        println!(
            "approved: seq {}  {}  — {}  (approval seq {approval_seq})",
            accepted.seq,
            &accepted.hash[..12],
            proposal_label(&proposal_event)
        );
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

fn coauthor_event(
    contract: &mut Contract,
    embedded: &Value,
    edit_path: &str,
    mime: Option<&str>,
    kind: Option<&str>,
) -> Result<Value, CliError> {
    let event_type = embedded.get("type").and_then(Value::as_str).unwrap_or("");
    let payload_in = embedded
        .get("payload")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    if event_type == "artifact-arrived" {
        if payload_in
            .get("source_uri")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            return Err(CliError(
                "a rekind proposal has no document identity; approve it verbatim".into(),
            ));
        }
        let data = read_bytes(edit_path)?;
        let mut payload = serde_json::json!({"sha256": contract.put(&data), "size": data.len(), "source_uri": payload_in.get("source_uri").cloned().unwrap_or(Value::Null)});
        if let Some(sup) = payload_in.get("supersedes").and_then(Value::as_str) {
            payload["supersedes"] = Value::String(sup.to_string());
        }
        let mime_effective = mime
            .or_else(|| payload_in.get("mime").and_then(Value::as_str))
            .or_else(|| guess_mime(edit_path));
        if let Some(m) = mime_effective {
            payload["mime"] = Value::String(m.to_string());
        }
        let kind_effective = kind.or_else(|| payload_in.get("kind").and_then(Value::as_str));
        if let Some(k) = kind_effective {
            payload["kind"] = Value::String(k.to_string());
        }
        let amended = serde_json::json!({"type": "artifact-arrived", "payload": payload});
        if identity_projection("artifact-arrived", &payload_in)
            != identity_projection("artifact-arrived", &amended["payload"])
        {
            return Err(CliError(
                "the edit changed the proposal's identity; re-propose instead".into(),
            ));
        }
        if content_id("artifact-arrived", &payload_in)
            == content_id("artifact-arrived", &amended["payload"])
        {
            return Err(CliError(
                "the edited file is identical to the proposal; approve it verbatim".into(),
            ));
        }
        Ok(amended)
    } else if event_type == "belief-added" {
        if mime.is_some() || kind.is_some() {
            return Err(CliError(
                "--mime/--kind apply to an edited artifact only".into(),
            ));
        }
        let data = read_bytes(edit_path)?;
        let mut payload = serde_json::json!({"sha256": contract.put(&data)});
        if let Some(sup) = payload_in.get("supersedes").and_then(Value::as_str) {
            payload["supersedes"] = Value::String(sup.to_string());
        }
        if let Some(res) = payload_in.get("rescinds").and_then(Value::as_str) {
            payload["rescinds"] = Value::String(res.to_string());
        }
        let amended = serde_json::json!({"type": "belief-added", "payload": payload});
        if identity_projection("belief-added", &payload_in)
            != identity_projection("belief-added", &amended["payload"])
        {
            return Err(CliError(
                "the edit changed the proposal's identity; re-propose instead".into(),
            ));
        }
        if content_id("belief-added", &payload_in)
            == content_id("belief-added", &amended["payload"])
        {
            return Err(CliError(
                "the edited file is identical to the proposal; approve it verbatim".into(),
            ));
        }
        Ok(amended)
    } else if event_type == "fact-added" || event_type == "fact-replaced" {
        if mime.is_some() || kind.is_some() {
            return Err(CliError(
                "--mime/--kind apply to an edited artifact only".into(),
            ));
        }
        let edited: Value =
            serde_json::from_str(&String::from_utf8(read_bytes(edit_path)?).map_err(|_| {
                CliError("a fact edit file must be UTF-8 JSON: {value, reasonText, cites}".into())
            })?)
            .map_err(|_| {
                CliError("a fact edit file must be UTF-8 JSON: {value, reasonText, cites}".into())
            })?;
        if !edited.is_object() {
            return Err(CliError("a fact edit file must hold a JSON object".into()));
        }
        let allowed = ["value", "reasonText", "cites"];
        let unknown: Vec<String> = edited
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| !allowed.contains(&k.as_str()))
            .cloned()
            .collect();
        if !unknown.is_empty() {
            let mut sorted = unknown.clone();
            sorted.sort();
            let list = Value::Array(sorted.into_iter().map(Value::String).collect());
            return Err(CliError(format!("a fact edit may set only value, reasonText, cites (claim and kind are fixed by the proposal); got: {}", py_repr_value(&list))));
        }
        let kind = payload_in
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| CliError("the proposal carries no editable fact kind".into()))?;
        if !matches!(
            FactKind::from_str(kind),
            Some(FactKind::Value) | Some(FactKind::Choice)
        ) {
            return Err(CliError(format!(
                "a {kind} fact is organizational; approve it verbatim"
            )));
        }
        let mut payload = serde_json::json!({"claim": payload_in.get("claim").cloned().unwrap_or(Value::Null), "kind": payload_in.get("kind").cloned().unwrap_or(Value::Null)});
        for field in ["value", "reasonText"] {
            if let Some(v) = edited.get(field) {
                payload[field] = v.clone();
            }
        }
        // Pass cites through unchanged (including foreign pointers with a
        // `trunk` qualifier); keep the proposal's cites when the edit omits
        // the field.
        if let Some(cites) = edited.get("cites") {
            payload["cites"] = cites.clone();
        } else if let Some(cites) = payload_in.get("cites") {
            payload["cites"] = cites.clone();
        }
        if canonical_json(&payload).is_err() {
            return Err(CliError(
                "a fact edit contains a number that is not a finite JSON number (quote it to store the literal text)".into(),
            ));
        }
        let amended = serde_json::json!({"type": event_type, "payload": payload});
        if identity_projection(event_type, &payload_in)
            != identity_projection(event_type, &amended["payload"])
        {
            return Err(CliError(
                "the edit changed the proposal's identity; re-propose instead".into(),
            ));
        }
        if content_id(event_type, &payload_in) == content_id(event_type, &amended["payload"]) {
            return Err(CliError(
                "the edited file is identical to the proposal; approve it verbatim".into(),
            ));
        }
        Ok(amended)
    } else {
        Err(CliError(format!(
            "a {event_type} proposal cannot be edited; approve it verbatim"
        )))
    }
}

// ------------------------------------------------------------ batch approval

fn stale_supersedes(folded: &bonsai_projection::fold::Fold, embedded: &Value) -> Option<String> {
    let payload = embedded
        .get("payload")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    let target = payload.get("supersedes").and_then(Value::as_str)?;
    let own_digest = payload.get("sha256").and_then(Value::as_str);
    let event_type = embedded.get("type").and_then(Value::as_str).unwrap_or("");
    let successors: Vec<String> = match EventType::from_str(event_type) {
        Some(EventType::ArtifactArrived) => folded
            .superseded_by
            .get(target)
            .map(|v| {
                v.iter()
                    .filter(|d| Some(d.as_str()) != own_digest)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
        Some(EventType::BeliefAdded) => folded
            .beliefs
            .values()
            .filter(|b| {
                b.supersedes.as_deref() == Some(target)
                    && b.digest.as_str() != own_digest.unwrap_or("")
            })
            .map(|b| b.digest.clone())
            .collect(),
        _ => Vec::new(),
    };
    if successors.is_empty() {
        None
    } else {
        Some(target.to_string())
    }
}

fn stale_lineage(
    folded: &bonsai_projection::fold::Fold,
    log: &Log,
    embedded: &Value,
    proposal_seq: u64,
) -> Option<String> {
    let payload = embedded
        .get("payload")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    if payload.get("supersedes").and_then(Value::as_str).is_some() {
        let stale = stale_supersedes(folded, embedded);
        if let Some(s) = stale {
            return Some(format!(
                "the supersedes target {} already has a live successor",
                &s[..s.len().min(12)]
            ));
        }
        return None;
    }
    if embedded.get("type").and_then(Value::as_str) != Some(EventType::ArtifactArrived.as_str()) {
        return None;
    }
    let uri = payload.get("source_uri").and_then(Value::as_str)?;
    if uri.is_empty() {
        return None;
    }
    if log.newer_uri_version(
        uri,
        proposal_seq,
        payload.get("sha256").and_then(Value::as_str),
        "",
    ) {
        return Some(format!(
            "the document {} gained a version after this proposal",
            py_repr_str(uri)
        ));
    }
    None
}

fn conflict_label(key: &str) -> String {
    if let Some(uri) = key.strip_prefix("artifact:") {
        format!("versions of {}", py_repr_str(uri))
    } else if let Some(rest) = key.strip_prefix("fact:") {
        let (kind, claim) = rest.split_once(':').unwrap_or(("?", rest));
        format!(
            "{kind} proposals for claim {}",
            &claim[..claim.len().min(12)]
        )
    } else {
        key.to_string()
    }
}

fn print_batch_plan(selected: &[bonsai_substrate::log::Event], token: &str, full: bool) {
    println!("batch plan ({} proposals)", selected.len());
    for event in selected {
        let embedded = embedded_event(event);
        let ty = EventType::from_str(embedded.get("type").and_then(Value::as_str).unwrap_or(""))
            .unwrap_or(EventType::RejectedClaim);
        println!(
            "  seq {:<5} {:<12} {}",
            event.seq,
            short(&event.hash, full),
            summarize_event(
                ty,
                embedded
                    .get("payload")
                    .unwrap_or(&Value::Object(Default::default())),
                full
            )
        );
    }
    println!("batch token: {token}");
}

#[allow(clippy::too_many_arguments)]
fn batch_command(
    root: Option<&str>,
    trunk: Option<&str>,
    author: &str,
    ty: &str,
    uri: Option<&str>,
    limit: Option<i64>,
    note: Option<&str>,
    token: &str,
    allow_sensitive: bool,
) -> String {
    let mut parts: Vec<String> = vec!["bonsai".to_string()];
    if let Some(root) = root {
        parts.push("--root".to_string());
        parts.push(root.to_string());
    } else if let Some(trunk) = trunk {
        parts.push("--trunk".to_string());
        parts.push(trunk.to_string());
    }
    parts.push("--author".to_string());
    parts.push(author.to_string());
    parts.push("approve".to_string());
    parts.push("--batch".to_string());
    parts.push("--type".to_string());
    parts.push(ty.to_string());
    if let Some(uri) = uri {
        parts.push("--uri".to_string());
        parts.push(uri.to_string());
    }
    if let Some(limit) = limit {
        parts.push("--limit".to_string());
        parts.push(limit.to_string());
    }
    if let Some(note) = note {
        parts.push("--note".to_string());
        parts.push(note.to_string());
    }
    if allow_sensitive {
        parts.push("--allow-sensitive".to_string());
    }
    parts.push("--plan".to_string());
    parts.push(token.to_string());
    parts
        .iter()
        .map(|p| super::common::shell_quote(p))
        .collect::<Vec<_>>()
        .join(" ")
}

#[allow(clippy::too_many_arguments)]
fn approve_batch(
    root: Option<&str>,
    trunk: Option<&str>,
    author: &str,
    uri: Option<&str>,
    ty: Option<&str>,
    limit: Option<i64>,
    dry_run: bool,
    plan: Option<&str>,
    note: Option<&str>,
    full: bool,
    edit: Option<&str>,
    proposal: Option<&str>,
    digest: Option<&str>,
    last: bool,
    allow_sensitive: bool,
) -> Result<i32, CliError> {
    if edit.is_some() {
        return Err(CliError(
            "--edit is per item; it cannot be combined with --batch".into(),
        ));
    }
    let ty =
        ty.ok_or_else(|| CliError("--batch requires --type (one content type per batch)".into()))?;
    if proposal.is_some() || digest.is_some() || last {
        return Err(CliError(
            "--batch selects by --type/--uri/--limit; drop the single selector".into(),
        ));
    }
    if !matches!(
        EventType::from_str(ty),
        Some(EventType::ArtifactArrived)
            | Some(EventType::BeliefAdded)
            | Some(EventType::FactAdded)
            | Some(EventType::FactReplaced)
    ) {
        return Err(CliError(format!(
            "--batch approves content only; {ty} is not a content type"
        )));
    }
    if uri.is_some() && ty != EventType::ArtifactArrived.as_str() {
        return Err(CliError(
            "--uri filters artifact proposals; omit it for this type".into(),
        ));
    }
    let r = store_root(root, trunk)?;
    let mut contract = open(&r);
    let pending = proposals(contract.log(), false);
    let mut matched: Vec<bonsai_substrate::log::Event> = pending
        .iter()
        .filter(|e| embedded_event(e).get("type").and_then(Value::as_str) == Some(ty))
        .cloned()
        .collect();
    if let Some(prefix) = uri {
        matched.retain(|e| {
            embedded_payload(e)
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
        matched.truncate(limit as usize);
    }
    if matched.is_empty() {
        println!("no pending proposals match; nothing to approve");
        return Ok(EXIT_OK);
    }

    let all_conflicts = batch_conflicts(
        &pending
            .iter()
            .map(|e| (e.hash.clone(), embedded_event(e)))
            .collect::<Vec<_>>(),
    );
    let selected_hashes: HashSet<String> = matched.iter().map(|e| e.hash.clone()).collect();
    let mut conflict_for: HashMap<String, String> = HashMap::new();
    for (key, hashes) in &all_conflicts {
        for h in hashes {
            if selected_hashes.contains(h) {
                conflict_for.insert(h.clone(), key.clone());
            }
        }
    }
    let conflicted: HashSet<String> = conflict_for.keys().cloned().collect();
    let shown: Vec<(&String, &Vec<String>)> = all_conflicts
        .iter()
        .filter(|(_, hashes)| hashes.iter().any(|h| selected_hashes.contains(h)))
        .collect();
    let mut shown = shown;
    shown.sort();
    let token = batch_token(
        &{
            let mut v: Vec<String> = selected_hashes.iter().cloned().collect();
            v.sort();
            v
        },
        &{
            let mut v: Vec<String> = conflicted.iter().cloned().collect();
            v.sort();
            v
        },
    );

    if dry_run {
        print_batch_plan(&matched, &token, full);
        for (key, hashes) in shown {
            eprintln!(
                "warning: {} {}; this batch refuses the selected ones — approve one by hash and leave the rest queued",
                hashes.len(),
                conflict_label(key)
            );
        }
        let safe: Vec<&bonsai_substrate::log::Event> = matched
            .iter()
            .filter(|e| !conflicted.contains(&e.hash))
            .collect();
        if !safe.is_empty() {
            println!(
                "dry run, nothing approved; next: {}",
                batch_command(
                    root,
                    trunk,
                    author,
                    ty,
                    uri,
                    limit,
                    note,
                    &token,
                    allow_sensitive
                )
            );
        } else {
            println!("dry run, nothing approved; resolve the conflicts first");
        }
        return Ok(EXIT_OK);
    }
    let plan = plan
        .ok_or_else(|| CliError("run --dry-run first; pass the printed --plan <token>".into()))?;
    if plan != token {
        print_batch_plan(&matched, &token, full);
        return Err(CliError("the pending set changed since the dry run; review the new plan and re-run with its token".into()));
    }

    let folded = contract.fold(None);
    let cross_resolver = CrossResolver::load_best_effort();
    let mut claimed: HashSet<String> = HashSet::new();
    let mut landed = 0usize;
    let mut failures: Vec<(String, String)> = Vec::new();
    for event in &matched {
        let embedded = embedded_event(event);
        if conflicted.contains(&event.hash) {
            let detail = format!(
                "{}; approve one",
                conflict_label(&conflict_for[&event.hash])
            );
            contract.record_refusal(
                &serde_json::json!({"type": "approval", "payload": {"proposal": event.hash}}),
                author,
                RejectReason::ApprovalBatchConflict,
                Some(&detail),
            );
            failures.push((event.hash.clone(), detail));
            continue;
        }
        let target = embedded
            .get("payload")
            .and_then(|p| p.get("supersedes"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let attempt = serde_json::json!({"type": "approval", "payload": {"proposal": event.hash}});
        if let Some(t) = &target {
            if claimed.contains(t) {
                let detail = format!(
                    "supersedes target {} claimed twice in this batch",
                    &t[..t.len().min(12)]
                );
                contract.record_refusal(
                    &attempt,
                    author,
                    RejectReason::ApprovalBatchConflict,
                    Some(&detail),
                );
                failures.push((event.hash.clone(), detail));
                continue;
            }
        }
        if let Some(stale) = stale_lineage(&folded, contract.log(), &embedded, event.seq) {
            contract.record_refusal(
                &attempt,
                author,
                RejectReason::ApprovalLineageStale,
                Some(&stale),
            );
            failures.push((event.hash.clone(), stale));
            continue;
        }
        if let Err(detail) =
            validate_foreign_pointers(&embedded, &cross_resolver, author, allow_sensitive)
        {
            contract.record_refusal(
                &attempt,
                author,
                RejectReason::ApprovalLineageStale,
                Some(&detail),
            );
            failures.push((event.hash.clone(), detail));
            continue;
        }
        if let Some(t) = &target {
            claimed.insert(t.clone());
        }
        match contract.append(&embedded, author) {
            AppendResult::Reject(rej) => {
                failures.push((
                    event.hash.clone(),
                    format!("accepted: {}", rej.reason.as_str()),
                ));
                continue;
            }
            AppendResult::Accept(a) => {
                let link = contract.append(
                    &serde_json::json!({"type": "approval", "payload": approval_payload(&event.hash, &a.event.hash, None, Some(&token), Some(matched.len() as i64), note)}),
                    author,
                );
                match link {
                    AppendResult::Reject(rej) => failures.push((
                        event.hash.clone(),
                        format!("approval: {}", rej.reason.as_str()),
                    )),
                    AppendResult::Accept(_) => landed += 1,
                }
            }
        }
    }
    println!(
        "approved {landed} of {} (batch {})",
        matched.len(),
        &token[..12]
    );
    for (proposal_hash, detail) in &failures {
        eprintln!("  failed {}: {detail}", &proposal_hash[..12]);
    }
    Ok(if failures.is_empty() {
        EXIT_OK
    } else {
        EXIT_REFUSED
    })
}

pub fn cmd_rewind(
    root: Option<&str>,
    trunk: Option<&str>,
    author_: Option<&str>,
    uri: &str,
) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let report = crate::ops::rewind(&r, trunk, &author, uri)?;
        println!(
            "rewound {uri} to {} ({} version(s) withdrawn)",
            &report.digest[..12.min(report.digest.len())],
            report.withdrawn.len()
        );
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}
