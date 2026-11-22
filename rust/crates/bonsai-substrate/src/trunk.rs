//! Trunk management: named, fully independent bonsai stores. A thin registry
//! over the store roots the CLI accepts with ``--root``, plus the path/URI
//! resolution the watcher and CLI share.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// A user-facing registry problem (reported, no traceback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkError(pub String);

impl std::fmt::Display for TrunkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A Trunk name is a filesystem-safe label, not a path.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        None => false,
        Some(first) => {
            first.is_ascii_alphanumeric()
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        }
    }
}

/// A source-root label is one clean path component (same shape as a Trunk name).
pub fn valid_root_label(label: &str) -> bool {
    valid_name(label)
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn default_config_path() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(base) => PathBuf::from(base).join("bonsai").join("trunks.json"),
        None => home().join(".config").join("bonsai").join("trunks.json"),
    }
}

pub fn default_store_path(name: &str) -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(base) => PathBuf::from(base).join("bonsai").join(name),
        None => home().join(".local").join("share").join("bonsai").join(name),
    }
}

#[derive(Debug, Clone, Default)]
pub struct TrunkRegistry {
    pub path: PathBuf,
    pub current: Option<String>,
    pub trunks: BTreeMap<String, PathBuf>,
    pub roots: BTreeMap<String, BTreeMap<String, PathBuf>>,
}

impl TrunkRegistry {
    pub fn load(path: Option<PathBuf>) -> Result<TrunkRegistry, TrunkError> {
        let path = path.unwrap_or_else(default_config_path);
        if !path.exists() {
            return Ok(TrunkRegistry { path, ..Default::default() });
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| TrunkError(format!("cannot read the trunk registry {}: {e}", path.display())))?;
        let data: Value =
            serde_json::from_str(&text).map_err(|e| TrunkError(format!("cannot read the trunk registry {}: {e}", path.display())))?;
        if !data.is_object() {
            return Err(TrunkError(format!("the trunk registry {} is not a JSON object", path.display())));
        }
        let mut trunks = BTreeMap::new();
        if let Some(raw) = data.get("trunks").and_then(Value::as_object) {
            for (name, value) in raw {
                let Some(value) = value.as_str() else {
                    return Err(TrunkError(format!("the trunk registry {} has a malformed entry {name:?}: {value:?}", path.display())));
                };
                if value.is_empty() {
                    return Err(TrunkError(format!("the trunk registry {} has a malformed entry {name:?}: {value:?}", path.display())));
                }
                trunks.insert(name.clone(), PathBuf::from(value));
            }
        }
        let mut roots = BTreeMap::new();
        if let Some(raw_roots) = data.get("roots").and_then(Value::as_object) {
            for (trunk_name, mapping) in raw_roots {
                let Some(mapping) = mapping.as_object() else {
                    return Err(TrunkError(format!("the trunk registry {} has a malformed roots entry {trunk_name:?}", path.display())));
                };
                let mut labels = BTreeMap::new();
                for (label, value) in mapping {
                    let Some(value) = value.as_str() else {
                        return Err(TrunkError(format!("the trunk registry {} has a malformed root {trunk_name:?}/{label:?}", path.display())));
                    };
                    if value.is_empty() {
                        return Err(TrunkError(format!("the trunk registry {} has a malformed root {trunk_name:?}/{label:?}", path.display())));
                    }
                    labels.insert(label.clone(), PathBuf::from(value));
                }
                roots.insert(trunk_name.clone(), labels);
            }
        }
        let current = data.get("current").and_then(Value::as_str).map(str::to_string);
        Ok(TrunkRegistry { path, current, trunks, roots })
    }

    pub fn save(&self) -> Result<(), TrunkError> {
        let mut root_map = serde_json::Map::new();
        for (trunk, mapping) in &self.roots {
            let mut labels = serde_json::Map::new();
            for (label, root) in mapping {
                labels.insert(label.clone(), Value::String(root.display().to_string()));
            }
            root_map.insert(trunk.clone(), Value::Object(labels));
        }
        let mut trunk_map = serde_json::Map::new();
        for (name, path) in &self.trunks {
            trunk_map.insert(name.clone(), Value::String(path.display().to_string()));
        }
        let doc = serde_json::json!({
            "current": self.current,
            "trunks": Value::Object(trunk_map),
            "roots": Value::Object(root_map),
        });
        let mut text = serde_json::to_string_pretty(&doc).map_err(|e| TrunkError(e.to_string()))?;
        text.push('\n');
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| TrunkError(format!("cannot create {}: {e}", parent.display())))?;
        }
        std::fs::write(&self.path, text)
            .map_err(|e| TrunkError(format!("cannot write the trunk registry {}: {e}", self.path.display())))
    }

    pub fn get(&self, name: &str) -> Option<&PathBuf> {
        self.trunks.get(name)
    }

    pub fn add(&mut self, name: String, path: PathBuf) {
        self.trunks.insert(name, path);
    }

    pub fn roots_for(&self, trunk: &str) -> BTreeMap<String, PathBuf> {
        self.roots.get(trunk).cloned().unwrap_or_default()
    }

    pub fn add_root(&mut self, trunk: String, label: String, path: PathBuf) {
        self.roots.entry(trunk).or_default().insert(label, path);
    }

    pub fn remove(&mut self, name: &str) -> Option<PathBuf> {
        self.roots.remove(name);
        let path = self.trunks.remove(name);
        if self.current.as_deref() == Some(name) {
            self.current = None;
        }
        path
    }

    pub fn set_current(&mut self, name: String) {
        self.current = Some(name);
    }
}

/// Resolve an absolute path through the registered roots (longest first).
/// Returns ``(label, uri)`` or None when the path is under no registered root.
pub fn uri_for_path(path: &Path, roots: &BTreeMap<String, PathBuf>) -> Option<(String, String)> {
    let resolved = path.canonicalize().ok()?;
    let mut best: Option<(usize, &str, &PathBuf)> = None;
    for (label, root) in roots {
        let Ok(root_resolved) = root.canonicalize() else {
            continue;
        };
        if resolved.starts_with(&root_resolved) {
            let depth = root_resolved.components().count();
            if best.map(|(d, _, _)| depth > d).unwrap_or(true) {
                best = Some((depth, label.as_str(), root));
            }
        }
    }
    let (_depth, label, root) = best?;
    let root_resolved = root.canonicalize().ok()?;
    let rel = resolved.strip_prefix(&root_resolved).ok()?;
    let rel = rel.to_string_lossy();
    if rel.is_empty() || rel == "." {
        Some((label.to_string(), label.to_string()))
    } else {
        Some((label.to_string(), format!("{label}/{rel}")))
    }
}

/// Resolve a recorded URI back to disk via its first path component.
pub fn path_for_uri(uri: &str, roots: &BTreeMap<String, PathBuf>) -> Option<PathBuf> {
    let (label, rest) = uri.split_once('/')?;
    if rest.is_empty() {
        return None;
    }
    let root = roots.get(label)?;
    let root_resolved = root.canonicalize().ok()?;
    let resolved = root_resolved.join(rest).canonicalize().ok()?;
    if resolved != root_resolved && !resolved.starts_with(&root_resolved) {
        return None;
    }
    Some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_rules() {
        assert!(valid_name("work"));
        assert!(valid_name("my.trunk-1"));
        assert!(!valid_name(""));
        assert!(!valid_name("-work"));
        assert!(!valid_name("a/b"));
    }
}
