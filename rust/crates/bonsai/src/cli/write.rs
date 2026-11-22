//! Writes and store administration.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use bonsai_projection::fold::{lineage_component, membership_key};
use bonsai_substrate::events::{content_id, identity_projection, EventType, FactKind, RejectReason, NOTE_MAX};
use bonsai_substrate::identity::{claim_id, sha256_hex};
use bonsai_substrate::log::{event_count, AppendResult};
use bonsai_substrate::trunk::{
    default_store_path, path_for_uri, uri_for_path, valid_name, valid_root_label, TrunkRegistry,
};
use serde_json::Value;

use crate::Contract;

use super::common::{
    author, open, read_bytes, registry, store_root, write, CliError, EXIT_INTERNAL, EXIT_OK,
    EXIT_REFUSED,
};
use super::format::summarize_event;
use super::resolve::{
    approved_proposals, latest_arrivals, live_arrivals_by_uri, match_digest_prefix, proposal_label,
    resolve_item, resolve_proposal, resolve_topic, uri_key,
};

fn guess_mime(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    Some(match ext.as_str() {
        "md" | "markdown" => "text/markdown",
        "txt" => "text/plain",
        "json" => "application/json",
        "toml" => "application/toml",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" => "text/javascript",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "webm" => "video/webm",
        _ => return None,
    })
}

fn parse_scalar(text: &str) -> Result<Value, CliError> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Number(n)) if n.as_f64().map(|f| !f.is_finite()).unwrap_or(false) => Err(CliError(
            format!("{text:?} is not a finite JSON number (quote it to store the literal text)"),
        )),
        Ok(v @ (Value::Null | Value::Bool(_) | Value::String(_) | Value::Number(_))) => Ok(v),
        _ => Ok(Value::String(text.to_string())),
    }
}

fn parse_cite(contract: &Contract, spec: &str) -> Result<Value, CliError> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() > 3 {
        return Err(CliError(format!("bad --cite {spec:?} (expected HASH[:OFFSET[:LENGTH]])")));
    }
    let offset = if parts.len() > 1 && !parts[1].is_empty() {
        parts[1].parse::<i64>().map_err(|_| CliError(format!("bad --cite {spec:?} (offsets must be integers)")))?
    } else {
        0
    };
    let length = if parts.len() > 2 && !parts[2].is_empty() {
        Some(parts[2].parse::<i64>().map_err(|_| CliError(format!("bad --cite {spec:?} (offsets must be integers)")))?)
    } else {
        None
    };
    let length = length.unwrap_or(super::common::blob_size(contract, parts[0])? as i64 - offset);
    Ok(serde_json::json!({"hash": parts[0], "offset": offset, "length": length}))
}

fn resolve_artifact_ref(folded: &bonsai_projection::fold::Fold, spec: &str) -> Result<String, CliError> {
    if spec.len() == 64 && spec.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(spec.to_string());
    }
    let candidates: Vec<String> = folded.artifacts.keys().cloned().collect();
    match_digest_prefix(&candidates, spec, "artifact")
}

fn auto_supersedes(folded: &bonsai_projection::fold::Fold, uri: Option<&str>, digest: &str) -> Option<String> {
    let uri = uri?;
    folded
        .artifacts
        .values()
        .filter(|a| a.source_uri.as_deref() == Some(uri) && a.digest != digest)
        .max_by_key(|a| a.seq)
        .map(|a| a.digest.clone())
}

// ---------------------------------------------------------------- store admin

pub fn cmd_init(root: Option<&str>, trunk: Option<&str>) -> i32 {
    match store_root(root, trunk) {
        Ok(r) => {
            let contract = open(&r);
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
        let contract = open(&store_root(root, trunk)?);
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

pub fn cmd_plant(name: &str, path: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        if !valid_name(name) {
            return Err(CliError(format!("invalid Trunk name {name:?} (letters, digits, '.', '_', '-')")));
        }
        let mut registry = registry()?;
        if let Some(existing) = registry.get(name).cloned() {
            return Err(CliError(format!("a Trunk named {name:?} is already registered at {}", existing.display())));
        }
        let path = match path {
            Some(p) => PathBuf::from(p),
            None => default_store_path(name),
        };
        let contract = open(&path);
        registry.add(name.to_string(), path.clone());
        registry.set_current(name.to_string());
        registry.save().map_err(|e| CliError(e.to_string()))?;
        let n = contract.log().head().map(|h| h.seq).unwrap_or(0);
        println!("planted {name:?} at {} ({n} events)", path.display());
        println!("climbed into {name:?}");
        Ok(())
    })() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_climb(name: Option<&str>, json: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        let mut registry = registry()?;
        if let Some(name) = name {
            let path = registry.get(name).cloned().ok_or_else(|| CliError(format!("no Trunk named {name:?}; run `climb` to list them")))?;
            if !path.is_dir() {
                return Err(CliError(format!("Trunk {name:?} points at a missing directory: {}", path.display())));
            }
            registry.set_current(name.to_string());
            registry.save().map_err(|e| CliError(e.to_string()))?;
            println!("climbed into {name:?} ({})", path.display());
            return Ok(());
        }
        let mut rows: Vec<(String, PathBuf)> = registry.trunks.iter().map(|(n, p)| (n.clone(), p.clone())).collect();
        rows.sort();
        if json {
            let list: Vec<Value> = rows.iter().map(|(n, p)| serde_json::json!({
                "name": n, "path": p.display().to_string(),
                "current": Some(n) == registry.current.as_ref(),
                "exists": p.is_dir(),
            })).collect();
            println!("{}", crate::pyjson::dumps(&serde_json::json!({"current": registry.current, "trunks": list})));
            return Ok(());
        }
        if rows.is_empty() {
            println!("no Trunks yet; plant one");
            return Ok(());
        }
        println!("Trunks ({})", rows.len());
        for (n, p) in &rows {
            let mark = if Some(n) == registry.current.as_ref() { "*" } else { " " };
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

pub fn cmd_chop(name: &str, delete: bool, force: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        let mut registry = registry()?;
        let path = registry.get(name).cloned().ok_or_else(|| CliError(format!("no Trunk named {name:?}")))?;
        if force && !delete {
            return Err(CliError("--force requires --delete".into()));
        }
        if delete {
            if path.is_symlink() {
                return Err(CliError(format!("refusing to delete {}: it is a symlink", path.display())));
            }
            if !(path.join("log.db")).exists() {
                return Err(CliError(format!("{} does not look like a bonsai store (no log.db); not deleting", path.display())));
            }
            let events = event_count(path.join("log.db")).map_err(|e| CliError(e.to_string()))?;
            println!("chopping {name:?} — will permanently delete {} ({events} events)", path.display());
            if !force {
                return Err(CliError(format!("pass --force to confirm deleting {}", path.display())));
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
            std::fs::remove_dir_all(&path).map_err(|e| CliError(format!("could not delete {}: {e}", path.display())))?;
            println!("chopped {name:?} and deleted {}", path.display());
        } else {
            println!("chopped {name:?} (store left at {})", path.display());
        }
        if was_current {
            if let Some(cur) = &registry.current {
                println!("now in {cur:?}");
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

pub fn cmd_roots(action: Option<&str>, label: Option<&str>, path: Option<&str>, json: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        let mut registry = registry()?;
        let trunk = registry.current.clone().ok_or_else(|| CliError("no current Trunk; climb into one or pass --trunk".into()))?;
        if registry.get(&trunk).is_none() {
            return Err(CliError(format!("no Trunk named {trunk:?}; run `climb` to list them")));
        }
        let mapping = registry.roots_for(&trunk);
        if action.is_none() {
            if json {
                let map: serde_json::Map<String, Value> = mapping.iter().map(|(l, p)| (l.clone(), Value::String(p.display().to_string()))).collect();
                println!("{}", crate::pyjson::dumps(&Value::Object(map)));
                return Ok(());
            }
            if mapping.is_empty() {
                println!("no roots registered for {trunk:?}; add one: bonsai roots add <label> <path>");
                return Ok(());
            }
            println!("roots for {trunk:?} ({})", mapping.len());
            for (l, p) in &mapping {
                println!("  {l:<20} {}", p.display());
            }
            return Ok(());
        }
        let (label, path) = (label.ok_or_else(|| CliError("`roots add` needs a label and an absolute path".into()))?, path.ok_or_else(|| CliError("`roots add` needs a label and an absolute path".into()))?);
        if !valid_root_label(label) {
            return Err(CliError(format!("invalid root label {label:?} (one path component: letters, digits, '.', '_', '-')")));
        }
        let p = PathBuf::from(path);
        if !p.is_absolute() {
            return Err(CliError(format!("root path must be absolute: {path}")));
        }
        if !p.is_dir() {
            return Err(CliError(format!("root path is not a directory: {path}")));
        }
        let resolved = p.canonicalize().map_err(|e| CliError(e.to_string()))?;
        if let Some(existing) = mapping.get(label) {
            if existing.canonicalize().ok() != Some(resolved.clone()) {
                return Err(CliError(format!("Trunk {trunk:?} already has root {label:?} at {}; choose another label", existing.display())));
            }
        }
        registry.add_root(trunk.clone(), label.to_string(), resolved.clone());
        registry.save().map_err(|e| CliError(e.to_string()))?;
        println!("root {label:?} -> {} ({trunk:?})", resolved.display());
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

pub fn cmd_arrive(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, file: &str, uri: Option<&str>, mime: Option<&str>, kind: Option<&str>, supersedes: Option<&str>, no_supersede: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let data = read_bytes(file)?;
        let digest = contract.put(&data);
        let mut payload = serde_json::json!({"sha256": digest, "size": data.len()});
        let mime = mime.map(str::to_string).or_else(|| guess_mime(file).map(str::to_string));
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
        Ok(write(&mut contract, &serde_json::json!({"type": "artifact-arrived", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_rekind(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, reference: &str, kind: &str) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let digest = resolve_item(&folded, reference, true, Some(&live_arrivals_by_uri(contract.log())))?;
        if !folded.artifacts.contains_key(&digest) {
            return Err(CliError(format!("{reference:?} is not a live artifact")));
        }
        let code = write(&mut contract, &serde_json::json!({"type": "artifact-arrived", "payload": {"sha256": digest.clone(), "kind": kind}}), &author, &r);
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

pub fn cmd_believe(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, text: &str, supersedes: Option<&str>, rescinds: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let digest = contract.put(text.as_bytes());
        let mut payload = serde_json::json!({"sha256": digest});
        if let Some(s) = supersedes {
            payload["supersedes"] = Value::String(s.to_string());
        }
        if let Some(res) = rescinds {
            payload["rescinds"] = Value::String(res.to_string());
        }
        Ok(write(&mut contract, &serde_json::json!({"type": "belief-added", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_cite(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, claim: &str, target: &str, offset: Option<i64>, length: Option<i64>, relation: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let offset = offset.unwrap_or(0);
        let length = length.unwrap_or(super::common::blob_size(&contract, target)? as i64 - offset);
        let relation = relation.unwrap_or("supports");
        let payload = serde_json::json!({"claim": claim, "target": {"hash": target, "offset": offset, "length": length}, "relation": relation});
        Ok(write(&mut contract, &serde_json::json!({"type": "link", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_topic(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, id: &str, name: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let mut payload = serde_json::json!({"id": id});
        if let Some(n) = name {
            payload["name"] = Value::String(n.to_string());
        }
        Ok(write(&mut contract, &serde_json::json!({"type": "topic-create", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_subtopic(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, parent: &str, child: &str) -> i32 {
    append_edge(root, trunk, author_, parent, child, "subtopic")
}

pub fn cmd_see_also(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, a: &str, b: &str) -> i32 {
    append_edge(root, trunk, author_, a, b, "see-also")
}

fn append_edge(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, first: &str, second: &str, relation: &str) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let source = resolve_topic(&folded, first)?;
        let target = resolve_topic(&folded, second)?;
        let payload = serde_json::json!({"from": source, "to": target, "relation": relation});
        Ok(write(&mut contract, &serde_json::json!({"type": "edge", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_fact(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, claim: &str, kind: &str, value: &str, cite: Vec<String>, reason: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let mut payload = serde_json::json!({"claim": claim, "kind": kind, "value": parse_scalar(value)?});
        if let Some(reason) = reason {
            payload["reasonText"] = Value::String(reason.to_string());
        }
        if !cite.is_empty() {
            let cites: Vec<Value> = cite.iter().map(|c| parse_cite(&contract, c)).collect::<Result<_, _>>()?;
            payload["cites"] = Value::Array(cites);
        }
        Ok(write(&mut contract, &serde_json::json!({"type": "fact-added", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_link(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, topic: &str, item: Option<&str>, _under: Vec<String>, _except: Vec<String>, _dry_run: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let topic_id = resolve_topic(&folded, topic)?;
        let item = item.ok_or_else(|| CliError("link needs an item or --under".into()))?;
        let resolved = resolve_item(&folded, item, false, Some(&live_arrivals_by_uri(contract.log())))?;
        let payload = serde_json::json!({"claim": membership_key(&topic_id, &resolved), "kind": "membership", "value": resolved});
        Ok(write(&mut contract, &serde_json::json!({"type": "fact-added", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_unlink(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, topic: &str, item: &str, reason: &str, text: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let topic_id = resolve_topic(&folded, topic)?;
        let candidates = unlink_candidates(&folded, contract.log(), item);
        let claim_ids: HashSet<String> = candidates.iter().map(|c| claim_id(&membership_key(&topic_id, c))).collect();
        let withdrawn = contract.log().withdrawn();
        let targets: Vec<String> = contract.log().events().iter()
            .filter(|e| {
                matches!(e.event_type, EventType::FactAdded | EventType::FactReplaced)
                    && e.payload.get("kind").and_then(Value::as_str) == Some(FactKind::Membership.as_str())
                    && claim_ids.contains(&claim_id(e.payload["claim"].as_str().unwrap_or("")))
                    && !withdrawn.contains(&e.hash)
            })
            .map(|e| e.hash.clone())
            .collect();
        if targets.is_empty() {
            return Err(CliError(format!("no link of {item:?} in topic {topic_id:?}")));
        }
        for target in &targets {
            let mut payload = serde_json::json!({"target": target, "reason": reason});
            if let Some(t) = text {
                payload["reasonText"] = Value::String(t.to_string());
            }
            let code = write(&mut contract, &serde_json::json!({"type": "withdraw", "payload": payload}), &author, &r);
            if code != EXIT_OK {
                return Ok(code);
            }
        }
        println!("unlinked {item:?} from {topic_id:?} ({} event(s) withdrawn)", targets.len());
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

fn unlink_candidates(folded: &bonsai_projection::fold::Fold, log: &bonsai_substrate::log::Log, reference: &str) -> HashSet<String> {
    let live = live_arrivals_by_uri(log);
    let mut candidates: HashSet<String> = HashSet::from([reference.to_string()]);
    let uri = uri_key(&live, reference, true).ok().flatten();
    if let Some(uri) = uri {
        let digests: HashSet<String> = live.get(&uri).map(|a| a.iter().map(|(_, d)| d.clone()).collect()).unwrap_or_default();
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

pub fn cmd_withdraw(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, target: &str, reason: &str, text: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let target = resolve_withdraw_target(&contract, target)?;
        let mut payload = serde_json::json!({"target": target, "reason": reason});
        if let Some(t) = text {
            payload["reasonText"] = Value::String(t.to_string());
        }
        Ok(write(&mut contract, &serde_json::json!({"type": "withdraw", "payload": payload}), &author, &r))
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
        return contract.log().event_at(a.seq).map(|e| e.hash).ok_or_else(|| CliError(format!("the live event for {spec:?} is missing from the log")));
    }
    if let Some(b) = folded.beliefs.get(spec) {
        return contract.log().event_at(b.seq).map(|e| e.hash).ok_or_else(|| CliError(format!("the live event for {spec:?} is missing from the log")));
    }
    Err(CliError(format!("no event or live artifact/belief matches {spec:?} (pass an event hash from `bonsai log --full`)")))
}

pub fn cmd_mark(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, target: &str, level: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let mut payload = serde_json::json!({"target": target});
        if let Some(l) = level {
            payload["level"] = Value::String(l.to_string());
        }
        Ok(write(&mut contract, &serde_json::json!({"type": "sensitivity-mark", "payload": payload}), &author, &r))
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

pub fn cmd_policy(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, set: Option<&str>, json: bool) -> i32 {
    match (|| -> Result<_, CliError> {
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        if set.is_none() {
            if json {
                println!("{}", crate::pyjson::dumps(&serde_json::json!({"agent": contract.policy()})));
            } else {
                println!("agent: {}", contract.policy());
            }
            return Ok(EXIT_OK);
        }
        let author = author(author_)?.to_string();
        let code = write(&mut contract, &serde_json::json!({"type": "policy-set", "payload": {"agent": set}}), &author, &r);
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
    trunk.map(str::to_string).or_else(|| std::env::var("BONSAI_TRUNK").ok()).or_else(|| registry.current.clone()).unwrap_or_default()
}

pub fn cmd_track(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, reference: &str, kind: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let registry = registry()?;
        let roots = registry.roots_for(&current_trunk_name(&registry, trunk));
        let candidate = PathBuf::from(reference);
        let (uri, path) = if candidate.is_absolute() || candidate.exists() {
            let m = uri_for_path(&candidate, &roots).ok_or_else(|| CliError(format!("{reference:?} is under no registered root; run `roots add <label> <path>` first")))?;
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
                None => return Err(CliError(format!("{reference:?} is neither an existing path under a registered root nor a recorded source URI"))),
            }
        };
        let folded = contract.fold(None);
        let tracked: HashSet<String> = folded.facts.iter().filter(|((k, _), _)| *k == FactKind::Track).map(|((_, _), f)| f.claim.clone()).collect();
        if tracked.contains(&uri) {
            println!("already tracked: {uri}");
            return Ok(EXIT_OK);
        }
        let head = latest_arrivals(contract.log()).get(&uri).cloned();
        let is_agent = author == "agent";
        if is_agent && head.is_none() {
            return Err(CliError(format!("{uri:?} has no live arrival; an agent may only track an existing document (a human must arrive the first version)")));
        }
        let mut arrived = false;
        if !is_agent {
            let mut data: Option<Vec<u8>> = None;
            if head.is_none() {
                let p = path.ok_or_else(|| CliError(format!("{uri:?} has no live arrival and no readable file; register a root or arrive the bytes first")))?;
                if !p.is_file() {
                    return Err(CliError(format!("{uri:?} has no live arrival and no readable file; register a root or arrive the bytes first")));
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
                let mut k = kind.map(str::to_string);
                if k.is_none() {
                    k = head.as_ref().and_then(|h| folded.artifacts.get(h)).and_then(|a| a.kind).map(|kk| kk.as_str().to_string()).or_else(|| Some("note".to_string()));
                }
                let mut payload = serde_json::json!({"sha256": contract.put(&data), "size": data.len(), "source_uri": uri.clone()});
                if let Some(k) = &k {
                    payload["kind"] = Value::String(k.clone());
                }
                if let Some(h) = &head {
                    payload["supersedes"] = Value::String(h.clone());
                }
                if let AppendResult::Reject(rej) = contract.append(&serde_json::json!({"type": "artifact-arrived", "payload": payload}), &author) {
                    super::common::print_reject(rej.reason, rej.detail.as_deref(), rej.proposal.as_deref(), Some(&r), "");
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

pub fn cmd_untrack(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, uri: &str, reason: &str, text: Option<&str>) -> i32 {
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let folded = contract.fold(None);
        let tracked: HashMap<String, ()> = folded.facts.iter().filter(|((k, _), _)| *k == FactKind::Track).map(|((_, _), f)| (f.claim.clone(), ())).collect();
        let match_ = uri_key(&tracked, uri, true)?.ok_or_else(|| CliError(format!("not tracked: {uri:?}")))?;
        let withdrawn = contract.log().withdrawn();
        let targets: Vec<String> = contract.log().events().iter()
            .filter(|e| {
                matches!(e.event_type, EventType::FactAdded | EventType::FactReplaced)
                    && e.payload.get("kind").and_then(Value::as_str) == Some(FactKind::Track.as_str())
                    && e.payload.get("claim").and_then(Value::as_str) == Some(&match_)
                    && !withdrawn.contains(&e.hash)
            })
            .map(|e| e.hash.clone())
            .collect();
        if targets.is_empty() {
            return Err(CliError(format!("not tracked: {match_:?}")));
        }
        for target in &targets {
            let mut payload = serde_json::json!({"target": target, "reason": reason});
            if let Some(t) = text {
                payload["reasonText"] = Value::String(t.to_string());
            }
            let code = write(&mut contract, &serde_json::json!({"type": "withdraw", "payload": payload}), &author, &r);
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

pub fn cmd_refresh(_root: Option<&str>, _trunk: Option<&str>, _dry_run: bool) -> i32 {
    eprintln!("error: `refresh` is not implemented in the Rust port yet");
    EXIT_INTERNAL
}

pub fn cmd_sync(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _directory: &str, _include: Vec<String>, _exclude: Vec<String>, _uri_prefix: Option<&str>, _kind: Option<&str>, _kind_all: Option<&str>, _dry_run: bool, _propose: bool, _no_supersede: bool) -> i32 {
    eprintln!("error: `sync` is not implemented in the Rust port yet");
    EXIT_INTERNAL
}

// ------------------------------------------------------------ approval

fn approval_payload(proposal: &str, accepted: &str, role: Option<&str>, batch: Option<&str>, batch_size: Option<i64>, note: Option<&str>) -> Value {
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

pub fn cmd_approve(root: Option<&str>, trunk: Option<&str>, author_: Option<&str>, proposal: Option<&str>, uri: Option<&str>, digest: Option<&str>, last: bool, edit: Option<&str>, _mime: Option<&str>, _kind: Option<&str>, note: Option<&str>, batch: bool, _ty: Option<&str>, _limit: Option<i64>, _dry_run: bool, _plan: Option<&str>, _full: bool) -> i32 {
    if batch || _ty.is_some() || _limit.is_some() || _dry_run || _plan.is_some() {
        eprintln!("error: `approve --batch` is not implemented in the Rust port yet (single approve works)");
        return EXIT_INTERNAL;
    }
    match (|| -> Result<_, CliError> {
        let author = author(author_)?.to_string();
        if author == "agent" {
            return Err(CliError("approve requires --author human or root".into()));
        }
        if let Some(n) = note {
            if n.chars().count() > NOTE_MAX {
                return Err(CliError(format!("--note must be at most {NOTE_MAX} characters")));
            }
        }
        let selectors = proposal.is_some() as u8 + uri.is_some() as u8 + digest.is_some() as u8 + last as u8;
        if selectors != 1 {
            return Err(CliError("name the proposal once: a hash, --uri, --digest, or --last".into()));
        }
        let r = store_root(root, trunk)?;
        let mut contract = open(&r);
        let proposal_hash = resolve_proposal(contract.log(), proposal, uri, digest, last)?;
        let proposal_event = contract.log().get_by_hash(&proposal_hash).ok_or_else(|| CliError(format!("no event matches {}", &proposal_hash[..12])))?;
        if proposal_event.event_type != EventType::RejectedClaim || proposal_event.payload.get("reason").and_then(Value::as_str) != Some(RejectReason::ApprovalRequired.as_str()) {
            return Err(CliError(format!("{} is not a proposal awaiting approval", &proposal_hash[..12])));
        }
        if approved_proposals(contract.log()).contains(&proposal_hash) {
            return Err(CliError(format!("proposal {} is already approved", &proposal_hash[..12])));
        }
        let embedded = proposal_event.payload.get("event").cloned().unwrap_or(Value::Object(Default::default()));
        if !embedded.is_object() {
            return Err(CliError(format!("proposal {} carries no embedded event", &proposal_hash[..12])));
        }
        let event = match edit {
            Some(path) => {
                let amended = coauthor_event(&mut contract, &embedded, path)?;
                amended
            }
            None => embedded.clone(),
        };
        let role = edit.map(|_| "coauthor");
        println!("proposal {}: {}", &proposal_hash[..12], summarize_event(EventType::from_str(event.get("type").and_then(Value::as_str).unwrap_or("")).unwrap_or(EventType::RejectedClaim), event.get("payload").unwrap_or(&Value::Object(Default::default())), true));
        if role == Some("coauthor") {
            println!("co-authorship: the accepted content is your edited version");
        }
        if let AppendResult::Reject(rej) = contract.append(&event, &author) {
            super::common::print_reject(rej.reason, rej.detail.as_deref(), rej.proposal.as_deref(), Some(&r), "");
            return Ok(EXIT_REFUSED);
        }
        let accepted = match contract.log().head() {
            Some(h) => h,
            None => return Ok(EXIT_INTERNAL),
        };
        let link_payload = approval_payload(&proposal_hash, &accepted.hash, role, None, None, note);
        if let AppendResult::Reject(rej) = contract.append(&serde_json::json!({"type": "approval", "payload": link_payload}), &author) {
            super::common::print_reject(rej.reason, rej.detail.as_deref(), rej.proposal.as_deref(), Some(&r), "");
            return Ok(EXIT_REFUSED);
        }
        let approval_seq = contract.log().head().map(|h| h.seq).unwrap_or(0);
        println!("approved: seq {}  {}  — {}  (approval seq {approval_seq})", accepted.seq, &accepted.hash[..12], proposal_label(&proposal_event));
        Ok(EXIT_OK)
    })() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            super::common::EXIT_USAGE
        }
    }
}

fn coauthor_event(contract: &mut Contract, embedded: &Value, edit_path: &str) -> Result<Value, CliError> {
    let event_type = embedded.get("type").and_then(Value::as_str).unwrap_or("");
    let payload_in = embedded.get("payload").cloned().unwrap_or(Value::Object(Default::default()));
    if event_type == "artifact-arrived" {
        if payload_in.get("source_uri").and_then(Value::as_str).unwrap_or("").is_empty() {
            return Err(CliError("a rekind proposal has no document identity; approve it verbatim".into()));
        }
        let data = read_bytes(edit_path)?;
        let mut payload = serde_json::json!({"sha256": contract.put(&data), "size": data.len(), "source_uri": payload_in.get("source_uri").cloned().unwrap_or(Value::Null)});
        if let Some(sup) = payload_in.get("supersedes").and_then(Value::as_str) {
            payload["supersedes"] = Value::String(sup.to_string());
        }
        if let Some(m) = payload_in.get("mime").and_then(Value::as_str).or_else(|| guess_mime(edit_path)) {
            payload["mime"] = Value::String(m.to_string());
        }
        if let Some(k) = payload_in.get("kind").and_then(Value::as_str) {
            payload["kind"] = Value::String(k.to_string());
        }
        let amended = serde_json::json!({"type": "artifact-arrived", "payload": payload});
        if identity_projection("artifact-arrived", &payload_in) != identity_projection("artifact-arrived", &amended["payload"]) {
            return Err(CliError("the edit changed the proposal's identity; re-propose instead".into()));
        }
        if content_id("artifact-arrived", &payload_in) == content_id("artifact-arrived", &amended["payload"]) {
            return Err(CliError("the edited file is identical to the proposal; approve it verbatim".into()));
        }
        Ok(amended)
    } else if event_type == "belief-added" {
        let data = read_bytes(edit_path)?;
        let mut payload = serde_json::json!({"sha256": contract.put(&data)});
        if let Some(sup) = payload_in.get("supersedes").and_then(Value::as_str) {
            payload["supersedes"] = Value::String(sup.to_string());
        }
        if let Some(res) = payload_in.get("rescinds").and_then(Value::as_str) {
            payload["rescinds"] = Value::String(res.to_string());
        }
        let amended = serde_json::json!({"type": "belief-added", "payload": payload});
        if identity_projection("belief-added", &payload_in) != identity_projection("belief-added", &amended["payload"]) {
            return Err(CliError("the edit changed the proposal's identity; re-propose instead".into()));
        }
        if content_id("belief-added", &payload_in) == content_id("belief-added", &amended["payload"]) {
            return Err(CliError("the edited file is identical to the proposal; approve it verbatim".into()));
        }
        Ok(amended)
    } else if event_type == "fact-added" || event_type == "fact-replaced" {
        let edited: Value = serde_json::from_str(&String::from_utf8(read_bytes(edit_path)?).map_err(|_| CliError("a fact edit file must be UTF-8 JSON: {value, reasonText, cites}".into()))?).map_err(|_| CliError("a fact edit file must be UTF-8 JSON: {value, reasonText, cites}".into()))?;
        if !edited.is_object() {
            return Err(CliError("a fact edit file must hold a JSON object".into()));
        }
        let allowed = ["value", "reasonText", "cites"];
        let unknown: Vec<String> = edited.as_object().unwrap().keys().filter(|k| !allowed.contains(&k.as_str())).cloned().collect();
        if !unknown.is_empty() {
            return Err(CliError(format!("a fact edit may set only value, reasonText, cites (claim and kind are fixed by the proposal); got: {:?}", unknown)));
        }
        let kind = payload_in.get("kind").and_then(Value::as_str).ok_or_else(|| CliError("the proposal carries no editable fact kind".into()))?;
        if !matches!(FactKind::from_str(kind), Some(FactKind::Value) | Some(FactKind::Choice)) {
            return Err(CliError(format!("a {kind} fact is organizational; approve it verbatim")));
        }
        let mut payload = serde_json::json!({"claim": payload_in.get("claim").cloned().unwrap_or(Value::Null), "kind": payload_in.get("kind").cloned().unwrap_or(Value::Null)});
        for field in ["value", "reasonText", "cites"] {
            if let Some(v) = edited.get(field) {
                payload[field] = v.clone();
            }
        }
        let amended = serde_json::json!({"type": event_type, "payload": payload});
        if identity_projection(event_type, &payload_in) != identity_projection(event_type, &amended["payload"]) {
            return Err(CliError("the edit changed the proposal's identity; re-propose instead".into()));
        }
        if content_id(event_type, &payload_in) == content_id(event_type, &amended["payload"]) {
            return Err(CliError("the edited file is identical to the proposal; approve it verbatim".into()));
        }
        Ok(amended)
    } else {
        Err(CliError(format!("a {event_type} proposal cannot be edited; approve it verbatim")))
    }
}
