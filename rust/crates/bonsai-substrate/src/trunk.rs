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
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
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
        None => home()
            .join(".local")
            .join("share")
            .join("bonsai")
            .join(name),
    }
}

#[derive(Debug, Clone, Default)]
pub struct TrunkRegistry {
    pub path: PathBuf,
    pub current: Option<String>,
    pub trunks: BTreeMap<String, PathBuf>,
    pub roots: BTreeMap<String, BTreeMap<String, PathBuf>>,
    /// Optional per-trunk watch roots (the ingest selection, vault → bonsai):
    /// ordered rules with globs and a default kind. Absent → the watcher falls
    /// back to the trunk's `roots` paths with no selection rules (D96 behavior).
    pub watch: BTreeMap<String, Vec<WatchRoot>>,
    /// Optional per-trunk mirror output (bonsai → Obsidian). Absent → `export`
    /// needs an explicit `--out`.
    pub mirror: BTreeMap<String, PathBuf>,
    /// Optional per-trunk citability flag for new cross-Trunk cites. Missing
    /// names are citable (true); false refuses new foreign writes while old
    /// cites keep resolving.
    pub citable: BTreeMap<String, bool>,
    /// Optional old-name → target-name aliases for renamed Trunks. Chains are
    /// followed to the final name; targets may be unregistered (the alias
    /// dangles at use time). An alias key may not collide with a registered
    /// Trunk name and the map must stay acyclic (both enforced at load).
    pub aliases: BTreeMap<String, String>,
}

/// One ingest watch-root rule: a directory to scan, glob filters over
/// vault-relative paths (`*`/`**`), and the default kind for ingested notes.
/// The path must live under (or be) one of the trunk's registered roots, so
/// uris stay resolvable by `refresh`'s `path_for_uri`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchRoot {
    pub path: PathBuf,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub kind: Option<String>,
}

impl TrunkRegistry {
    pub fn load(path: Option<PathBuf>) -> Result<TrunkRegistry, TrunkError> {
        let path = path.unwrap_or_else(default_config_path);
        if !path.exists() {
            return Ok(TrunkRegistry {
                path,
                ..Default::default()
            });
        }
        let text = std::fs::read_to_string(&path).map_err(|e| {
            TrunkError(format!(
                "cannot read the trunk registry {}: {e}",
                path.display()
            ))
        })?;
        let data: Value = serde_json::from_str(&text).map_err(|e| {
            TrunkError(format!(
                "cannot read the trunk registry {}: {e}",
                path.display()
            ))
        })?;
        if !data.is_object() {
            return Err(TrunkError(format!(
                "the trunk registry {} is not a JSON object",
                path.display()
            )));
        }
        let mut trunks = BTreeMap::new();
        match data.get("trunks") {
            None | Some(Value::Null) => {}
            Some(Value::Object(raw)) => {
                for (name, value) in raw {
                    let Some(value) = value.as_str() else {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has a malformed entry {name:?}: {value:?}",
                            path.display()
                        )));
                    };
                    if value.is_empty() {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has a malformed entry {name:?}: {value:?}",
                            path.display()
                        )));
                    }
                    trunks.insert(name.clone(), PathBuf::from(expanduser(value)));
                }
            }
            Some(_) => {
                return Err(TrunkError(format!(
                    "the trunk registry {} has a malformed 'trunks' (expected an object)",
                    path.display()
                )));
            }
        }
        let mut roots = BTreeMap::new();
        match data.get("roots") {
            None | Some(Value::Null) => {}
            Some(Value::Object(raw_roots)) => {
                for (trunk_name, mapping) in raw_roots {
                    let Some(mapping) = mapping.as_object() else {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has a malformed roots entry {trunk_name:?}",
                            path.display()
                        )));
                    };
                    let mut labels = BTreeMap::new();
                    for (label, value) in mapping {
                        let Some(value) = value.as_str() else {
                            return Err(TrunkError(format!("the trunk registry {} has a malformed root {trunk_name:?}/{label:?}", path.display())));
                        };
                        if value.is_empty() {
                            return Err(TrunkError(format!("the trunk registry {} has a malformed root {trunk_name:?}/{label:?}", path.display())));
                        }
                        labels.insert(label.clone(), PathBuf::from(expanduser(value)));
                    }
                    roots.insert(trunk_name.clone(), labels);
                }
            }
            Some(_) => {
                return Err(TrunkError(format!(
                    "the trunk registry {} has a malformed 'roots' (expected an object)",
                    path.display()
                )));
            }
        }
        let current = data
            .get("current")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut watch = BTreeMap::new();
        match data.get("watch") {
            None | Some(Value::Null) => {}
            Some(Value::Object(raw)) => {
                for (trunk_name, rules) in raw {
                    let Some(rules) = rules.as_array() else {
                        return Err(TrunkError(format!("the trunk registry {} has a malformed watch entry {trunk_name:?} (expected an array of rules)", path.display())));
                    };
                    let mut parsed = Vec::new();
                    for rule in rules {
                        let Some(rule) = rule.as_object() else {
                            return Err(TrunkError(format!("the trunk registry {} has a malformed watch rule for {trunk_name:?} (expected an object)", path.display())));
                        };
                        let Some(p) = rule.get("path").and_then(Value::as_str) else {
                            return Err(TrunkError(format!("the trunk registry {} has a watch rule for {trunk_name:?} without a \"path\"", path.display())));
                        };
                        if p.is_empty() {
                            return Err(TrunkError(format!("the trunk registry {} has a watch rule for {trunk_name:?} with an empty \"path\"", path.display())));
                        }
                        let strings = |key: &str| -> Result<Vec<String>, TrunkError> {
                            match rule.get(key) {
                                None | Some(Value::Null) => Ok(Vec::new()),
                                Some(Value::Array(items)) => {
                                    let mut out = Vec::new();
                                    for item in items {
                                        let Some(s) = item.as_str() else {
                                            return Err(TrunkError(format!("the trunk registry {} has a malformed watch {key:?} for {trunk_name:?} (expected strings)", path.display())));
                                        };
                                        out.push(s.to_string());
                                    }
                                    Ok(out)
                                }
                                Some(_) => Err(TrunkError(format!("the trunk registry {} has a malformed watch {key:?} for {trunk_name:?} (expected an array of strings)", path.display()))),
                            }
                        };
                        let kind = match rule.get("kind") {
                            None | Some(Value::Null) => None,
                            Some(Value::String(k)) if matches!(k.as_str(), "source" | "note" | "decision" | "schema") => Some(k.clone()),
                            Some(other) => {
                                return Err(TrunkError(format!("the trunk registry {} has a malformed watch kind for {trunk_name:?}: {other:?}", path.display())))
                            }
                        };
                        parsed.push(WatchRoot {
                            path: PathBuf::from(expanduser(p)),
                            include: strings("include")?,
                            exclude: strings("exclude")?,
                            kind,
                        });
                    }
                    watch.insert(trunk_name.clone(), parsed);
                }
            }
            Some(_) => {
                return Err(TrunkError(format!(
                    "the trunk registry {} has a malformed 'watch' (expected an object)",
                    path.display()
                )));
            }
        }
        let mut mirror = BTreeMap::new();
        match data.get("mirror") {
            None | Some(Value::Null) => {}
            Some(Value::Object(raw)) => {
                for (trunk_name, value) in raw {
                    let Some(value) = value.as_str() else {
                        return Err(TrunkError(format!("the trunk registry {} has a malformed mirror entry {trunk_name:?} (expected a path string)", path.display())));
                    };
                    if value.is_empty() {
                        return Err(TrunkError(format!("the trunk registry {} has a malformed mirror entry {trunk_name:?} (empty path)", path.display())));
                    }
                    mirror.insert(trunk_name.clone(), PathBuf::from(expanduser(value)));
                }
            }
            Some(_) => {
                return Err(TrunkError(format!(
                    "the trunk registry {} has a malformed 'mirror' (expected an object)",
                    path.display()
                )));
            }
        }
        let mut citable = BTreeMap::new();
        match data.get("citable") {
            None | Some(Value::Null) => {}
            Some(Value::Object(raw)) => {
                for (trunk_name, value) in raw {
                    let Some(flag) = value.as_bool() else {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has a malformed citable entry {trunk_name:?} (expected true or false)",
                            path.display()
                        )));
                    };
                    citable.insert(trunk_name.clone(), flag);
                }
            }
            Some(_) => {
                return Err(TrunkError(format!(
                    "the trunk registry {} has a malformed 'citable' (expected an object)",
                    path.display()
                )));
            }
        }
        let mut aliases = BTreeMap::new();
        match data.get("aliases") {
            None | Some(Value::Null) => {}
            Some(Value::Object(raw)) => {
                for (name, value) in raw {
                    let Some(target) = value.as_str() else {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has a malformed alias entry {name:?} (expected a target Trunk name string)",
                            path.display()
                        )));
                    };
                    if !valid_name(name) {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has an invalid alias name {name:?} (letters, digits, '.', '_', '-')",
                            path.display()
                        )));
                    }
                    if !valid_name(target) {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has an invalid alias target {target:?} for {name:?} (letters, digits, '.', '_', '-')",
                            path.display()
                        )));
                    }
                    if let Some(existing) = trunks.get(name) {
                        return Err(TrunkError(format!(
                            "the trunk registry {} has an alias {name:?} -> {target:?} that collides with a registered Trunk {name:?} at {}",
                            path.display(),
                            existing.display()
                        )));
                    }
                    aliases.insert(name.clone(), target.to_string());
                }
            }
            Some(_) => {
                return Err(TrunkError(format!(
                    "the trunk registry {} has a malformed 'aliases' (expected an object)",
                    path.display()
                )));
            }
        }
        // Reject alias cycles up front: a self-alias is the shortest cycle.
        for start in aliases.keys() {
            let mut chain: Vec<&str> = vec![start.as_str()];
            let mut current = start.as_str();
            while let Some(next) = aliases.get(current) {
                if chain.contains(&next.as_str()) {
                    chain.push(next.as_str());
                    return Err(TrunkError(format!(
                        "the trunk registry {} has an alias cycle ({})",
                        path.display(),
                        chain.join(" -> ")
                    )));
                }
                chain.push(next.as_str());
                current = next.as_str();
            }
        }
        Ok(TrunkRegistry {
            path,
            current,
            trunks,
            roots,
            watch,
            mirror,
            citable,
            aliases,
        })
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
        let mut watch_map = serde_json::Map::new();
        for (trunk, rules) in &self.watch {
            let mut rows = Vec::new();
            for rule in rules {
                let mut row = serde_json::Map::new();
                row.insert(
                    "path".into(),
                    Value::String(rule.path.display().to_string()),
                );
                if !rule.include.is_empty() {
                    row.insert(
                        "include".into(),
                        serde_json::to_value(&rule.include)
                            .map_err(|e| TrunkError(e.to_string()))?,
                    );
                }
                if !rule.exclude.is_empty() {
                    row.insert(
                        "exclude".into(),
                        serde_json::to_value(&rule.exclude)
                            .map_err(|e| TrunkError(e.to_string()))?,
                    );
                }
                if let Some(k) = &rule.kind {
                    row.insert("kind".into(), Value::String(k.clone()));
                }
                rows.push(Value::Object(row));
            }
            watch_map.insert(trunk.clone(), Value::Array(rows));
        }
        let mut mirror_map = serde_json::Map::new();
        for (trunk, path) in &self.mirror {
            mirror_map.insert(trunk.clone(), Value::String(path.display().to_string()));
        }
        let mut doc = serde_json::json!({
            "current": self.current,
            "roots": Value::Object(root_map),
            "trunks": Value::Object(trunk_map),
            "watch": Value::Object(watch_map),
            "mirror": Value::Object(mirror_map),
        });
        if !self.citable.is_empty() {
            let mut citable_map = serde_json::Map::new();
            for (trunk, flag) in &self.citable {
                citable_map.insert(trunk.clone(), Value::Bool(*flag));
            }
            doc["citable"] = Value::Object(citable_map);
        }
        if !self.aliases.is_empty() {
            let mut alias_map = serde_json::Map::new();
            for (old, target) in &self.aliases {
                alias_map.insert(old.clone(), Value::String(target.clone()));
            }
            doc["aliases"] = Value::Object(alias_map);
        }
        let mut text = serde_json::to_string_pretty(&doc).map_err(|e| TrunkError(e.to_string()))?;
        text.push('\n');
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| TrunkError(format!("cannot create {}: {e}", parent.display())))?;
        }
        std::fs::write(&self.path, text).map_err(|e| {
            TrunkError(format!(
                "cannot write the trunk registry {}: {e}",
                self.path.display()
            ))
        })
    }

    /// The path registered under the exact name (`None` for an alias key or
    /// an unregistered name; use [`Self::get_resolved`] to follow aliases).
    pub fn get(&self, name: &str) -> Option<&PathBuf> {
        self.trunks.get(name)
    }

    /// Follow aliases to the final name. Registered names and unregistered
    /// names pass through unchanged; loop-safe if an in-memory map cycles.
    pub fn resolve_name<'a>(&'a self, name: &'a str) -> &'a str {
        let mut current = name;
        let limit = self.aliases.len() + 1;
        for _ in 0..limit {
            let Some(next) = self.aliases.get(current) else {
                break;
            };
            current = next.as_str();
        }
        current
    }

    /// Resolve aliases and return the registered store path.
    pub fn get_resolved(&self, name: &str) -> Option<&PathBuf> {
        self.trunks.get(self.resolve_name(name))
    }

    /// Register a Trunk (or replace its path). A real registration wins over
    /// a stale alias of the same name (the CLI refuses `plant` on an alias;
    /// load would reject the collision).
    pub fn add(&mut self, name: String, path: PathBuf) {
        self.aliases.remove(&name);
        self.trunks.insert(name, path);
    }

    /// The trunk's root mapping, following aliases.
    pub fn roots_for(&self, trunk: &str) -> BTreeMap<String, PathBuf> {
        self.roots
            .get(self.resolve_name(trunk))
            .cloned()
            .unwrap_or_default()
    }

    /// The trunk's ingest watch rules, or an empty list when unconfigured.
    pub fn watch_for(&self, trunk: &str) -> Vec<WatchRoot> {
        self.watch
            .get(self.resolve_name(trunk))
            .cloned()
            .unwrap_or_default()
    }

    /// The trunk's mirror output directory, when configured (aliases resolve
    /// to the target's setting).
    pub fn mirror_for(&self, trunk: &str) -> Option<PathBuf> {
        self.mirror.get(self.resolve_name(trunk)).cloned()
    }

    /// Whether new cross-Trunk cites into `name` are allowed (default true).
    /// The flag is read from the canonical target: an alias resolves to the
    /// target, and a `citable` entry keyed by an alias name is not consulted.
    pub fn is_citable(&self, name: &str) -> bool {
        self.citable
            .get(self.resolve_name(name))
            .copied()
            .unwrap_or(true)
    }

    /// Add or update an alias `from -> to` (in memory; the caller saves).
    /// Rejects invalid names, a `from` that collides with a registered Trunk
    /// name, a self-alias, and a chain that would cycle back to `from`.
    pub fn add_alias(&mut self, from: &str, to: &str) -> Result<(), TrunkError> {
        if !valid_name(from) {
            return Err(TrunkError(format!(
                "invalid alias name {from:?} (letters, digits, '.', '_', '-')"
            )));
        }
        if !valid_name(to) {
            return Err(TrunkError(format!(
                "invalid alias target {to:?} for {from:?} (letters, digits, '.', '_', '-')"
            )));
        }
        if self.trunks.contains_key(from) {
            return Err(TrunkError(format!(
                "cannot alias {from:?} -> {to:?}: {from:?} is a registered Trunk name"
            )));
        }
        if from == to {
            return Err(TrunkError(format!(
                "cannot alias {from:?} -> {to:?}: that would create an alias cycle ({from} -> {from})"
            )));
        }
        // A cycle appears when following `to` through existing aliases
        // reaches `from`; existing maps are acyclic, so this walk terminates.
        let mut chain = vec![from.to_string(), to.to_string()];
        let mut current = to;
        let limit = self.aliases.len() + 1;
        for _ in 0..limit {
            let Some(next) = self.aliases.get(current) else {
                break;
            };
            if next == from {
                chain.push(from.to_string());
                return Err(TrunkError(format!(
                    "cannot alias {from:?} -> {to:?}: that would create an alias cycle ({})",
                    chain.join(" -> ")
                )));
            }
            chain.push(next.clone());
            current = next.as_str();
        }
        self.aliases.insert(from.to_string(), to.to_string());
        Ok(())
    }

    /// Remove the alias keyed by `from`, returning its target when present.
    pub fn remove_alias(&mut self, from: &str) -> Option<String> {
        self.aliases.remove(from)
    }

    pub fn add_root(&mut self, trunk: String, label: String, path: PathBuf) {
        self.roots.entry(trunk).or_default().insert(label, path);
    }

    pub fn remove(&mut self, name: &str) -> Option<PathBuf> {
        self.roots.remove(name);
        self.citable.remove(name);
        // Drop an alias under this key (load forbids one on a registered
        // name, but keep the invariant if the map is edited directly). Inbound
        // aliases are left alone and dangle until the name is replanted.
        self.aliases.remove(name);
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

/// Expand a leading ``~`` / ``~/`` (Python ``Path.expanduser``).
fn expanduser(s: &str) -> String {
    if s == "~" {
        return home().to_string_lossy().into_owned();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return home().join(rest).to_string_lossy().into_owned();
    }
    s.to_string()
}

/// Python ``Path.resolve()`` (strict=False): resolve the deepest existing
/// ancestor lexically, then append the missing tail — so a missing file still
/// resolves to its would-be absolute path.
fn lexical_resolve(path: &Path) -> PathBuf {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        match cur.canonicalize() {
            Ok(resolved) => {
                let mut out = resolved;
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return out;
            }
            Err(_) => {
                if let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) {
                    tail.push(name.to_os_string());
                    cur = parent.to_path_buf();
                } else {
                    return path.to_path_buf();
                }
            }
        }
    }
}

/// Resolve an absolute path through the registered roots (longest first).
/// Returns ``(label, uri)`` or None when the path is under no registered root.
pub fn uri_for_path(path: &Path, roots: &BTreeMap<String, PathBuf>) -> Option<(String, String)> {
    let resolved = lexical_resolve(&PathBuf::from(expanduser(&path.to_string_lossy())));
    let mut best: Option<(usize, &str, &PathBuf)> = None;
    for (label, root) in roots {
        let root_resolved = lexical_resolve(&PathBuf::from(expanduser(&root.to_string_lossy())));
        if resolved.starts_with(&root_resolved) {
            let depth = root_resolved.components().count();
            if best.map(|(d, _, _)| depth > d).unwrap_or(true) {
                best = Some((depth, label.as_str(), root));
            }
        }
    }
    let (_depth, label, root) = best?;
    let root_resolved = lexical_resolve(&PathBuf::from(expanduser(&root.to_string_lossy())));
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
    let root_resolved = lexical_resolve(&PathBuf::from(expanduser(&root.to_string_lossy())));
    let resolved = lexical_resolve(&root_resolved.join(rest));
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

    fn registry_fixture(tag: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("bonsai-registry-{}-{tag}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn citable_load_default_is_citable_and_round_trips() {
        let path = registry_fixture("citable-round-trip");
        std::fs::write(
            &path,
            r#"{"trunks":{"work":"/tmp/work","personal":"/tmp/personal"},"citable":{"personal":false}}"#,
        )
        .unwrap();
        let mut registry = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert!(!registry.is_citable("personal"));
        assert!(registry.is_citable("work"));
        assert!(registry.is_citable("unregistered"));

        registry.citable.insert("work".to_string(), true);
        registry.save().unwrap();
        let reloaded = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert_eq!(reloaded.citable, registry.citable);
        assert!(!reloaded.is_citable("personal"));
        assert!(reloaded.is_citable("work"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"citable\""), "text={text}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn citable_empty_map_is_omitted_from_json() {
        let path = registry_fixture("citable-omitted");
        let mut registry = TrunkRegistry {
            path: path.clone(),
            current: Some("work".to_string()),
            ..Default::default()
        };
        registry.add("work".to_string(), PathBuf::from("/tmp/work"));
        registry.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("citable"), "text={text}");
        let reloaded = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert!(reloaded.citable.is_empty());
        reloaded.save().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn citable_malformed_values_error_clearly() {
        for (content, needle) in [
            (r#"{"citable":[]}"#, "malformed 'citable'"),
            (r#"{"citable":"no"}"#, "malformed 'citable'"),
            (
                r#"{"citable":{"personal":"no"}}"#,
                "malformed citable entry",
            ),
            (r#"{"citable":{"personal":1}}"#, "malformed citable entry"),
        ] {
            let path = registry_fixture("citable-malformed");
            std::fs::write(&path, content).unwrap();
            let error =
                TrunkRegistry::load(Some(path.clone())).expect_err("malformed citable must fail");
            let message = error.to_string();
            assert!(
                message.contains(needle),
                "content={content} message={message}"
            );
            if needle.contains("entry") {
                assert!(message.contains("personal"), "message={message}");
            }
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn aliases_parse_resolve_chain_and_round_trip() {
        let path = registry_fixture("aliases-round-trip");
        std::fs::write(
            &path,
            r#"{"trunks":{"work":"/tmp/work","personal":"/tmp/personal"},"aliases":{"old":"work","older":"old","ghost":"retired"},"unknown-extra":{"ignored":true}}"#,
        )
        .unwrap();
        let registry = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert_eq!(registry.aliases.len(), 3);
        assert_eq!(registry.resolve_name("old"), "work");
        assert_eq!(registry.resolve_name("older"), "work"); // chain a -> b -> c
        assert_eq!(registry.resolve_name("ghost"), "retired"); // unregistered target allowed
        assert_eq!(registry.resolve_name("work"), "work");
        assert_eq!(registry.resolve_name("nowhere"), "nowhere");
        assert!(registry.get("old").is_none(), "get stays exact");
        assert_eq!(
            registry.get_resolved("old"),
            registry.get("work"),
            "get_resolved follows aliases"
        );
        assert_eq!(registry.get_resolved("older"), registry.get("work"));
        assert!(registry.get_resolved("ghost").is_none());
        assert_eq!(
            resolve_name_chain(&registry, "older"),
            "work",
            "in-memory chains resolve through resolve_name"
        );

        registry.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"aliases\""), "text={text}");
        let reloaded = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert_eq!(reloaded.aliases, registry.aliases);
        reloaded.save().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_file(&path);
    }

    fn resolve_name_chain<'a>(registry: &'a TrunkRegistry, name: &'a str) -> &'a str {
        registry.resolve_name(name)
    }

    #[test]
    fn aliases_invalid_shapes_and_names_error_clearly() {
        for (content, needle) in [
            (r#"{"aliases":[]}"#, "malformed 'aliases'"),
            (r#"{"aliases":"no"}"#, "malformed 'aliases'"),
            (r#"{"aliases":{"old":1}}"#, "malformed alias entry"),
            (r#"{"aliases":{"old":null}}"#, "malformed alias entry"),
            (
                r#"{"aliases":{"-bad":"work"}}"#,
                "invalid alias name \"-bad\"",
            ),
            (
                r#"{"aliases":{"old":"bad/name"}}"#,
                "invalid alias target \"bad/name\"",
            ),
        ] {
            let path = registry_fixture("aliases-malformed");
            std::fs::write(&path, content).unwrap();
            let error =
                TrunkRegistry::load(Some(path.clone())).expect_err("malformed aliases must fail");
            let message = error.to_string();
            assert!(
                message.contains(needle),
                "content={content} message={message}"
            );
            let _ = std::fs::remove_file(&path);
        }
    }

    #[test]
    fn alias_colliding_with_registered_trunk_errors_at_load() {
        let path = registry_fixture("aliases-collision");
        std::fs::write(
            &path,
            r#"{"trunks":{"work":"/tmp/work"},"aliases":{"work":"other"}}"#,
        )
        .unwrap();
        let error = TrunkRegistry::load(Some(path.clone())).expect_err("collision must fail");
        let message = error.to_string();
        assert!(message.contains("alias"), "message={message}");
        assert!(
            message.contains("\"work\"") && message.contains("\"other\""),
            "message={message}"
        );
        assert!(message.contains("/tmp/work"), "message={message}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn alias_cycles_error_at_load() {
        for (content, needles) in [
            (r#"{"aliases":{"a":"a"}}"#, vec!["alias cycle", "a -> a"]),
            (
                r#"{"aliases":{"a":"b","b":"a"}}"#,
                vec!["alias cycle", "a", "b"],
            ),
            (
                r#"{"aliases":{"a":"b","b":"c","c":"a"}}"#,
                vec!["alias cycle", "a"],
            ),
        ] {
            let path = registry_fixture("aliases-cycle");
            std::fs::write(&path, content).unwrap();
            let error = TrunkRegistry::load(Some(path.clone())).expect_err("cycle must fail");
            let message = error.to_string();
            assert!(
                message.contains("alias cycle"),
                "content={content} message={message}"
            );
            for needle in needles {
                assert!(
                    message.contains(needle),
                    "content={content} needle={needle} message={message}"
                );
            }
            let _ = std::fs::remove_file(&path);
        }
        // A chain is not a cycle.
        let path = registry_fixture("aliases-chain-ok");
        std::fs::write(&path, r#"{"aliases":{"a":"b","b":"c"}}"#).unwrap();
        let registry = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert_eq!(registry.resolve_name("a"), "c");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn aliases_round_trip_and_are_omitted_when_empty() {
        let path = registry_fixture("aliases-omitted");
        let mut registry = TrunkRegistry {
            path: path.clone(),
            current: Some("work".to_string()),
            ..Default::default()
        };
        registry.add("work".to_string(), PathBuf::from("/tmp/work"));
        registry.save().unwrap();
        let without_aliases = std::fs::read_to_string(&path).unwrap();
        assert!(!without_aliases.contains("aliases"), "{without_aliases}");
        let reloaded = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert!(reloaded.aliases.is_empty());
        reloaded.save().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), without_aliases);

        registry.add_alias("old", "work").unwrap();
        registry.add_alias("older", "old").unwrap();
        registry.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"aliases\""), "text={text}");
        let reloaded = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert_eq!(reloaded.aliases, registry.aliases);
        assert_eq!(reloaded.resolve_name("older"), "work");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn citable_via_alias_uses_canonical_target_only() {
        let path = registry_fixture("aliases-citable");
        std::fs::write(
            &path,
            r#"{"trunks":{"work":"/tmp/work","personal":"/tmp/personal"},"citable":{"personal":false,"aliasname":false},"aliases":{"old":"personal","aliasname":"work"}}"#,
        )
        .unwrap();
        let registry = TrunkRegistry::load(Some(path.clone())).unwrap();
        assert!(!registry.is_citable("old"), "alias -> non-citable target");
        assert!(!registry.is_citable("personal"));
        assert!(
            registry.is_citable("aliasname"),
            "a citable flag under an alias key name is not consulted"
        );
        assert!(registry.is_citable("work"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn add_alias_validates_and_remove_leaves_inbound_aliases() {
        let mut registry = TrunkRegistry::default();
        registry.add("work".to_string(), PathBuf::from("/tmp/work"));
        registry.add("other".to_string(), PathBuf::from("/tmp/other"));

        // Validation: invalid names, collision, self-alias, cycle.
        for (from, to, needle) in [
            ("-bad", "work", "invalid alias name"),
            ("old", "bad/name", "invalid alias target"),
            ("work", "other", "registered Trunk name"),
            ("self", "self", "alias cycle"),
        ] {
            let error = registry.add_alias(from, to).expect_err("invalid alias");
            assert!(
                error.to_string().contains(needle),
                "from={from} to={to} error={error}"
            );
        }
        registry.add_alias("a", "b").unwrap();
        registry.add_alias("b", "c").unwrap();
        let error = registry.add_alias("c", "a").unwrap_err();
        assert!(
            error.to_string().contains("alias cycle")
                && error.to_string().contains("c -> a -> b -> c"),
            "error={error}"
        );
        // Updating an existing alias replaces its target.
        registry.add_alias("a", "other").unwrap();
        assert_eq!(registry.resolve_name("a"), "other");

        // remove drops an alias keyed by the name but leaves inbound aliases.
        registry.add_alias("old", "work").unwrap();
        registry.remove("work");
        assert_eq!(
            registry.aliases.get("old").map(String::as_str),
            Some("work"),
            "inbound alias dangles until the target is replanted"
        );
        assert!(registry.get_resolved("old").is_none());
        registry
            .aliases
            .insert("work".to_string(), "other".to_string());
        registry.remove("work");
        assert!(!registry.aliases.contains_key("work"));
        assert!(registry.aliases.contains_key("old"));

        // Adding a real Trunk name clears a stale alias under that key.
        registry
            .aliases
            .insert("newt".to_string(), "other".to_string());
        registry.add("newt".to_string(), PathBuf::from("/tmp/newt"));
        assert!(!registry.aliases.contains_key("newt"));

        assert_eq!(registry.remove_alias("old").as_deref(), Some("work"));
        assert!(registry.remove_alias("old").is_none());
    }

    #[test]
    fn remove_drops_citable_and_alias_keyed_by_name() {
        let mut registry = TrunkRegistry::default();
        registry.add("work".to_string(), PathBuf::from("/tmp/work"));
        registry.add("other".to_string(), PathBuf::from("/tmp/other"));
        registry.citable.insert("work".to_string(), false);
        registry.citable.insert("other".to_string(), false);
        registry
            .aliases
            .insert("old".to_string(), "work".to_string());
        // Load forbids this shape, but remove must keep the invariant even if
        // the map is edited directly.
        registry
            .aliases
            .insert("work".to_string(), "other".to_string());

        registry.remove("work");

        assert!(!registry.citable.contains_key("work"));
        assert_eq!(registry.citable.get("other"), Some(&false));
        assert!(
            registry.is_citable("work"),
            "removed Trunk defaults to citable"
        );
        assert!(!registry.aliases.contains_key("work"));
        assert_eq!(
            registry.aliases.get("old").map(String::as_str),
            Some("work"),
            "inbound alias is left dangling"
        );
    }
}
