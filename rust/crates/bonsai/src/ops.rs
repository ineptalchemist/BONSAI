//! Library operations shared by the CLI and the watcher. The mirror's refresh
//! lives here so `bonsai refresh` and `bonsai-watch` run the exact same logic.

use std::collections::HashSet;
use std::path::Path;

use bonsai_substrate::events::FactKind;
use bonsai_substrate::identity::sha256_hex;
use bonsai_substrate::log::AppendResult;
use bonsai_substrate::trunk::{path_for_uri, TrunkRegistry};
use serde_json::{json, Value};

use crate::cli::common::CliError;
use crate::cli::resolve::latest_arrivals;
use crate::cli::write::guess_mime;
use crate::Contract;

/// Mirror every tracked source that has drifted from the disk, as the
/// ``system`` actor. Idempotent: unchanged bytes record nothing.
pub fn refresh(root: &Path, trunk: Option<&str>) -> Result<(), CliError> {
    let registry = TrunkRegistry::load(None).map_err(|e| CliError(e.to_string()))?;
    let trunk_name = trunk
        .map(str::to_string)
        .or_else(|| std::env::var("BONSAI_TRUNK").ok())
        .or_else(|| registry.current.clone())
        .unwrap_or_default();
    let roots = registry.roots_for(&trunk_name);
    let mut contract = Contract::new(root.join("log.db"), bonsai_substrate::cas::Cas::local(root.join("cas")));
    let folded = contract.fold(None);
    let tracked: HashSet<String> = folded
        .facts
        .iter()
        .filter(|((kind, _), _)| *kind == FactKind::Track)
        .map(|((_, _), fact)| fact.claim.clone())
        .collect();
    let latest = latest_arrivals(contract.log());

    let mut uris: Vec<&String> = tracked.iter().collect();
    uris.sort();

    // Collect the arrivals first (deterministic order), then pre-flight the
    // whole batch before the first append, so a refusal commits nothing.
    let mut events: Vec<(Value, String)> = Vec::new();
    for uri in uris {
        let Some(path) = path_for_uri(uri, &roots) else {
            continue;
        };
        if !path.is_file() {
            continue;
        }
        let data = std::fs::read(&path).map_err(|e| CliError(e.to_string()))?;
        let digest = sha256_hex(&data);
        let head = latest.get(uri).cloned();
        if head.as_deref() == Some(digest.as_str()) {
            continue;
        }
        let inherited = head
            .as_ref()
            .and_then(|h| folded.artifacts.get(h))
            .and_then(|a| a.kind)
            .map(|k| k.as_str().to_string());
        let mut payload = json!({
            "sha256": contract.put(&data),
            "size": data.len(),
            "source_uri": uri.clone(),
        });
        if let Some(m) = guess_mime(path.file_name().and_then(|n| n.to_str()).unwrap_or("")) {
            payload["mime"] = Value::String(m.to_string());
        }
        if let Some(h) = &head {
            payload["supersedes"] = Value::String(h.clone());
        }
        if let Some(k) = &inherited {
            payload["kind"] = Value::String(k.clone());
        }
        events.push((json!({"type": "artifact-arrived", "payload": payload}), uri.clone()));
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
    }
    Ok(())
}
