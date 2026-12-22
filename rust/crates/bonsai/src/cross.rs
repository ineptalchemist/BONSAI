//! Read-only cross-Trunk evidence resolution.
//!
//! A pointer with a `trunk` qualifier names content in another Trunk. The
//! substrate and projection stay single-Trunk and offline: they validate the
//! shape, isolate local lookups, and emit external graph nodes. This module is
//! the facade's read-only resolver over the Trunk registry and cited stores.
//!
//! Reads never create or mutate a cited store: the store directory and
//! `log.db` must already exist and the store is opened with
//! [`Contract::open_readonly`] (no DDL, no locks, no permission changes).
//! Opened stores are cached per resolver (one operation), never across one.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use bonsai_projection::fold::{artifact_heads, Fold};
use bonsai_substrate::events::{EventType, LinkRelation};
use bonsai_substrate::identity::{is_digest, Span};
use bonsai_substrate::log::Log;
use bonsai_substrate::trunk::TrunkRegistry;
use serde_json::{json, Value};

use crate::query::{head_digest, live_arrivals_by_uri};
use crate::Contract;

/// Detail text the resolver sets when a foreign target was once arrived or
/// believed in the cited Trunk but has since been withdrawn.
pub const WITHDRAWN_DETAIL: &str = "target is not current (withdrawn)";

/// Why a foreign pointer could not be resolved to a readable cited store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DanglingReason {
    TrunkUnregistered,
    StoreMissing,
    AccessDenied,
}

impl DanglingReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            DanglingReason::TrunkUnregistered => "trunk-unregistered",
            DanglingReason::StoreMissing => "store-missing",
            DanglingReason::AccessDenied => "access-denied",
        }
    }
}

/// A dangling result plus the human-readable detail behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dangling {
    pub reason: DanglingReason,
    pub detail: String,
}

/// Resolution status for one foreign span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrossStatus {
    Resolved,
    DriftedStale,
    TargetDead,
    Dangling,
}

impl CrossStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            CrossStatus::Resolved => "resolved",
            CrossStatus::DriftedStale => "drifted-stale",
            CrossStatus::TargetDead => "target-dead",
            CrossStatus::Dangling => "dangling",
        }
    }

    pub fn is_resolved(&self) -> bool {
        *self == CrossStatus::Resolved
    }
}

/// What the pointer is being used as. Currency is required for fact cites and
/// ordinary links; a deliberately historical link may cite a superseded live
/// version. A `supports` link targets an artifact; a `contradicts` link may
/// target a live artifact or belief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveContext {
    Link {
        relation: LinkRelation,
        historical: bool,
    },
    FactCite,
}

impl ResolveContext {
    pub fn supports() -> ResolveContext {
        ResolveContext::Link {
            relation: LinkRelation::Supports,
            historical: false,
        }
    }

    pub fn contradicts() -> ResolveContext {
        ResolveContext::Link {
            relation: LinkRelation::Contradicts,
            historical: false,
        }
    }

    pub fn fact_cite() -> ResolveContext {
        ResolveContext::FactCite
    }
}

/// The outcome of resolving one foreign pointer against its cited Trunk.
#[derive(Debug, Clone)]
pub struct Resolution {
    pub status: CrossStatus,
    pub trunk: String,
    pub hash: String,
    pub offset: usize,
    pub length: usize,
    /// Present when `status` is `Dangling`.
    pub dangling: Option<DanglingReason>,
    /// Extra problem detail (dangling detail, dead reason, drift disposition).
    pub detail: Option<String>,
    /// `artifact` or `belief` when the target exists in the cited fold.
    pub target_kind: Option<&'static str>,
    /// The target artifact's source URI when known in the cited fold.
    pub target_uri: Option<String>,
    /// Citable current head(s) for a drifted-stale target.
    pub current_heads: Vec<String>,
    /// Whitespace-collapsed span text (clipped to 120 chars) when readable
    /// from the cited CAS.
    pub excerpt: Option<String>,
    /// `Some(level)` (or `Some(None)` for an unlevelled mark) when the target
    /// is marked sensitive in the cited fold.
    pub sensitivity: Option<Option<String>>,
    /// Whether the span was in bounds in the cited CAS.
    pub span_readable: bool,
}

impl Resolution {
    pub fn is_marked_sensitive(&self) -> bool {
        self.sensitivity.is_some()
    }

    /// Whether the target exists in the cited Trunk but was withdrawn
    /// (reported as drifted-stale with [`WITHDRAWN_DETAIL`]).
    pub fn is_withdrawn(&self) -> bool {
        self.status == CrossStatus::DriftedStale && self.detail.as_deref() == Some(WITHDRAWN_DETAIL)
    }

    /// A clear placeholder for a foreign target that cannot be excerpted.
    pub fn placeholder(&self) -> String {
        match self.status {
            CrossStatus::Dangling => {
                let detail = match &self.detail {
                    Some(detail) if !detail.is_empty() => format!(" ({detail})"),
                    _ => String::new(),
                };
                format!(
                    "(cross-Trunk target unavailable in Trunk {:?}: dangling: {}{detail})",
                    self.trunk,
                    self.dangling.map(|r| r.as_str()).unwrap_or("access-denied")
                )
            }
            CrossStatus::TargetDead => format!(
                "(cross-Trunk target unavailable in Trunk {:?}: target-dead)",
                self.trunk
            ),
            CrossStatus::DriftedStale => format!(
                "(cross-Trunk target unavailable in Trunk {:?}: drifted-stale)",
                self.trunk
            ),
            CrossStatus::Resolved => {
                format!("(cross-Trunk target unavailable in Trunk {:?})", self.trunk)
            }
        }
    }
}

/// Result of checking one cited Trunk for `verify --cross-trunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrunkCheck {
    Resolved,
    Dangling(Dangling),
    CitedVerifyFailed(String),
}

struct OpenTrunk {
    contract: Contract,
    fold: Fold,
    known_artifacts: HashSet<String>,
    known_beliefs: HashSet<String>,
}

enum CachedTrunk {
    Open(Box<OpenTrunk>),
    Dangling(Dangling),
}

/// A reusable read-only resolver over the Trunk registry. Holds one cached
/// read-only handle per cited Trunk for the lifetime of the operation.
pub struct CrossResolver {
    registry: TrunkRegistry,
    registry_error: Option<String>,
    cache: RefCell<HashMap<String, CachedTrunk>>,
}

impl CrossResolver {
    /// Load the default registry (`TrunkRegistry::load(None)`, honoring
    /// `XDG_CONFIG_HOME`).
    pub fn load() -> Result<CrossResolver, String> {
        let registry = TrunkRegistry::load(None).map_err(|e| e.to_string())?;
        Ok(CrossResolver::from_registry(registry))
    }

    /// Load from an explicit registry path (or the default when `None`).
    pub fn from_registry_path(path: Option<PathBuf>) -> Result<CrossResolver, String> {
        let registry = TrunkRegistry::load(path).map_err(|e| e.to_string())?;
        Ok(CrossResolver::from_registry(registry))
    }

    /// Build from an explicit registry instance (tests, or a caller that
    /// already loaded it).
    pub fn from_registry(registry: TrunkRegistry) -> CrossResolver {
        CrossResolver {
            registry,
            registry_error: None,
            cache: RefCell::new(HashMap::new()),
        }
    }

    /// Never fail construction: an unreadable registry becomes a resolver
    /// where every foreign pointer is dangling (`access-denied`).
    pub fn load_best_effort() -> CrossResolver {
        match CrossResolver::load() {
            Ok(resolver) => resolver,
            Err(error) => CrossResolver {
                registry: TrunkRegistry::default(),
                registry_error: Some(error),
                cache: RefCell::new(HashMap::new()),
            },
        }
    }

    pub fn registry(&self) -> &TrunkRegistry {
        &self.registry
    }

    /// Whether new cross-Trunk cites into `trunk` are allowed. Missing names
    /// default to citable; an unreadable registry also defaults to true so
    /// normal resolution reports `dangling: access-denied`. Aliases resolve
    /// to the canonical target's flag (a flag under an alias key name is not
    /// consulted).
    pub fn is_citable(&self, trunk: &str) -> bool {
        if self.registry_error.is_some() {
            return true;
        }
        self.registry.is_citable(trunk)
    }

    /// The final Trunk name for writes: follow aliases to the canonical name.
    /// On a registry load error the requested name is returned unchanged.
    pub fn canonical_trunk(&self, name: &str) -> String {
        if self.registry_error.is_some() {
            return name.to_string();
        }
        self.registry.resolve_name(name).to_string()
    }

    fn registry_lookup(&self, trunk: &str) -> Result<PathBuf, Dangling> {
        if let Some(error) = &self.registry_error {
            return Err(Dangling {
                reason: DanglingReason::AccessDenied,
                detail: format!("cannot read the trunk registry: {error}"),
            });
        }
        resolve_registered(&self.registry, trunk)
    }

    fn check_store(path: &Path) -> Result<(), Dangling> {
        if !path.is_dir() {
            return Err(Dangling {
                reason: DanglingReason::StoreMissing,
                detail: format!("{} is not a directory", path.display()),
            });
        }
        let db = path.join("log.db");
        if !db.is_file() {
            return Err(Dangling {
                reason: DanglingReason::StoreMissing,
                detail: format!("{} has no log.db", path.display()),
            });
        }
        // Read-only sanity check before opening: a permission failure or a
        // non-SQLite file is access-denied, and this also keeps SQLite from
        // touching anything on a corrupt path.
        let mut header = [0u8; 16];
        match std::fs::File::open(&db).and_then(|mut file| file.read_exact(&mut header)) {
            Ok(()) if &header == b"SQLite format 3\0" => Ok(()),
            Ok(()) => Err(Dangling {
                reason: DanglingReason::AccessDenied,
                detail: format!("{} is not a readable SQLite database", db.display()),
            }),
            Err(error) => Err(Dangling {
                reason: DanglingReason::AccessDenied,
                detail: format!("cannot read {}: {error}", db.display()),
            }),
        }
    }

    fn open_trunk(
        registry: &TrunkRegistry,
        registry_error: Option<&str>,
        trunk: &str,
    ) -> CachedTrunk {
        if let Some(error) = registry_error {
            return CachedTrunk::Dangling(Dangling {
                reason: DanglingReason::AccessDenied,
                detail: format!("cannot read the trunk registry: {error}"),
            });
        }
        let path = match resolve_registered(registry, trunk) {
            Ok(path) => path,
            Err(dangling) => return CachedTrunk::Dangling(dangling),
        };
        if let Err(dangling) = Self::check_store(&path) {
            return CachedTrunk::Dangling(dangling);
        }
        let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let contract = Contract::open_readonly(path)?;
            let fold = contract.fold(None);
            let mut known_artifacts = HashSet::new();
            let mut known_beliefs = HashSet::new();
            for event in contract.log().events() {
                let digest = event
                    .payload
                    .get("sha256")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                match (event.event_type, digest) {
                    (EventType::ArtifactArrived, Some(digest)) => {
                        known_artifacts.insert(digest);
                    }
                    (EventType::BeliefAdded, Some(digest)) => {
                        known_beliefs.insert(digest);
                    }
                    _ => {}
                }
            }
            Ok::<OpenTrunk, String>(OpenTrunk {
                contract,
                fold,
                known_artifacts,
                known_beliefs,
            })
        }));
        match opened {
            Ok(Ok(open)) => CachedTrunk::Open(Box::new(open)),
            Ok(Err(error)) => CachedTrunk::Dangling(Dangling {
                reason: DanglingReason::AccessDenied,
                detail: error,
            }),
            Err(_) => CachedTrunk::Dangling(Dangling {
                reason: DanglingReason::AccessDenied,
                detail: "the cited store could not be read".to_string(),
            }),
        }
    }

    fn ensure(&self, trunk: &str) {
        if !self.cache.borrow().contains_key(trunk) {
            let state = Self::open_trunk(&self.registry, self.registry_error.as_deref(), trunk);
            self.cache.borrow_mut().insert(trunk.to_string(), state);
        }
    }

    fn with_open<R>(&self, trunk: &str, f: impl FnOnce(&OpenTrunk) -> R) -> Result<R, Dangling> {
        self.ensure(trunk);
        let cache = self.cache.borrow();
        match cache.get(trunk) {
            Some(CachedTrunk::Open(open)) => Ok(f(open)),
            Some(CachedTrunk::Dangling(dangling)) => Err(dangling.clone()),
            None => unreachable!("cache entry was just ensured"),
        }
    }

    /// Whether a target Trunk resolves to the same store root as `root`
    /// (self-Trunk canonicalization compares resolved paths).
    pub fn is_same_store_root(&self, trunk: &str, root: &Path) -> Result<bool, Dangling> {
        let target = self.registry_lookup(trunk)?;
        Ok(same_path(&target, root))
    }

    /// The blob length in the cited Trunk's CAS (`None` when the blob or log
    /// is unreadable; dangling errors surface as `Err`).
    pub fn blob_size(&self, trunk: &str, hash: &str) -> Result<Option<usize>, Dangling> {
        self.with_open(trunk, |open| open.contract.blob_size(hash))
    }

    /// Resolve a cite target (a digest, or an exact source URI) to its
    /// current head in the cited Trunk's fold. Fork ambiguity is an error
    /// listing the heads.
    pub fn resolve_target_digest(&self, trunk: &str, target: &str) -> Result<String, String> {
        if is_digest(target) {
            return Ok(target.to_string());
        }
        let opened = self.with_open(trunk, |open| {
            let folded = &open.fold;
            let live = live_arrivals_by_uri(open.contract.log());
            if !live.contains_key(target) {
                return Err(format!(
                    "cite target must be a lowercase artifact digest or an exact source URI (no suffix matching); no live artifact matches {target:?}"
                ));
            }
            head_digest(folded, &live, target).map_err(|e| e.to_string())
        });
        match opened {
            Ok(result) => result,
            Err(dangling) => Err(format!(
                "dangling: {}: {}",
                dangling.reason.as_str(),
                dangling.detail
            )),
        }
    }

    /// Resolve a foreign span in the context of a link or fact cite.
    ///
    /// `span.trunk` must be present; a local span is returned as `Resolved`
    /// with no cross-Trunk work (callers should not pass local spans).
    pub fn resolve(&self, span: &Span, context: ResolveContext) -> Resolution {
        let Some(trunk) = span.trunk.clone() else {
            return Resolution {
                status: CrossStatus::Resolved,
                trunk: String::new(),
                hash: span.hash.clone(),
                offset: span.offset,
                length: span.length,
                dangling: None,
                detail: Some("local pointer".to_string()),
                target_kind: None,
                target_uri: None,
                current_heads: Vec::new(),
                excerpt: None,
                sensitivity: None,
                span_readable: true,
            };
        };
        self.ensure(&trunk);
        let cache = self.cache.borrow();
        let state = cache.get(&trunk).expect("ensured");
        let open = match state {
            CachedTrunk::Dangling(dangling) => {
                return Resolution {
                    status: CrossStatus::Dangling,
                    trunk,
                    hash: span.hash.clone(),
                    offset: span.offset,
                    length: span.length,
                    dangling: Some(dangling.reason),
                    detail: Some(dangling.detail.clone()),
                    target_kind: None,
                    target_uri: None,
                    current_heads: Vec::new(),
                    excerpt: None,
                    sensitivity: None,
                    span_readable: false,
                };
            }
            CachedTrunk::Open(open) => open,
        };

        let hash = span.hash.as_str();
        let folded = &open.fold;
        let artifact = folded.artifacts.get(hash);
        let belief = folded.beliefs.get(hash);
        let target_kind = if artifact.is_some() {
            Some("artifact")
        } else if belief.is_some() {
            Some("belief")
        } else {
            None
        };
        let target_uri = artifact.and_then(|a| a.source_uri.clone());
        let sensitivity = folded.sensitivity.get(hash).cloned();

        let bytes = open.contract.read_span(hash, span.offset, span.length);
        let span_readable = bytes.is_some();
        let excerpt = bytes.as_deref().map(|data| span_excerpt(data, 120));

        let (want_artifact, want_belief, historical) = match context {
            ResolveContext::FactCite => (true, false, false),
            ResolveContext::Link {
                relation: LinkRelation::Supports,
                historical,
            } => (true, false, historical),
            ResolveContext::Link {
                relation: LinkRelation::Contradicts,
                historical,
            } => (true, true, historical),
        };

        let live_selection = if want_artifact && artifact.is_some() {
            Some(("artifact", artifact.map(|a| a.current).unwrap_or(false)))
        } else if want_belief && belief.is_some() {
            Some(("belief", belief.map(|b| b.current).unwrap_or(false)))
        } else {
            None
        };

        if let Some((kind, current)) = live_selection {
            if !span_readable {
                let detail = if open.contract.resolve(hash).is_none() {
                    "blob missing from the cited CAS"
                } else {
                    "span out of bounds"
                };
                return Resolution {
                    status: CrossStatus::TargetDead,
                    trunk,
                    hash: span.hash.clone(),
                    offset: span.offset,
                    length: span.length,
                    dangling: None,
                    detail: Some(detail.to_string()),
                    target_kind: Some(kind),
                    target_uri,
                    current_heads: Vec::new(),
                    excerpt,
                    sensitivity,
                    span_readable,
                };
            }
            if !current && !historical {
                let mut heads = if kind == "artifact" {
                    artifact_heads(folded, hash)
                        .into_iter()
                        .filter(|d| folded.artifacts.get(d).map(|a| a.current).unwrap_or(false))
                        .collect::<Vec<_>>()
                } else {
                    belief_successors(folded, hash)
                };
                heads.sort();
                heads.dedup();
                return Resolution {
                    status: CrossStatus::DriftedStale,
                    trunk,
                    hash: span.hash.clone(),
                    offset: span.offset,
                    length: span.length,
                    dangling: None,
                    detail: Some("target is not current (superseded)".to_string()),
                    target_kind: Some(kind),
                    target_uri,
                    current_heads: heads,
                    excerpt,
                    sensitivity,
                    span_readable,
                };
            }
            return Resolution {
                status: CrossStatus::Resolved,
                trunk,
                hash: span.hash.clone(),
                offset: span.offset,
                length: span.length,
                dangling: None,
                detail: None,
                target_kind: Some(kind),
                target_uri,
                current_heads: Vec::new(),
                excerpt,
                sensitivity,
                span_readable,
            };
        }

        // Not live in the fold. A withdrawn target still "exists in the cited
        // Trunk but is not current": report drifted-stale when we saw an
        // arrival/belief event for it. Otherwise the target is dead.
        let known = (want_artifact && open.known_artifacts.contains(hash))
            || (want_belief && open.known_beliefs.contains(hash));
        if known {
            let mut heads = if want_artifact && open.known_artifacts.contains(hash) {
                artifact_heads(folded, hash)
                    .into_iter()
                    .filter(|d| folded.artifacts.get(d).map(|a| a.current).unwrap_or(false))
                    .collect::<Vec<_>>()
            } else {
                belief_successors(folded, hash)
            };
            heads.sort();
            heads.dedup();
            return Resolution {
                status: CrossStatus::DriftedStale,
                trunk,
                hash: span.hash.clone(),
                offset: span.offset,
                length: span.length,
                dangling: None,
                detail: Some(WITHDRAWN_DETAIL.to_string()),
                target_kind,
                target_uri,
                current_heads: heads,
                excerpt,
                sensitivity,
                span_readable,
            };
        }

        let detail = if want_belief {
            "target is not a live artifact or belief"
        } else {
            "target is not a live artifact"
        };
        Resolution {
            status: CrossStatus::TargetDead,
            trunk,
            hash: span.hash.clone(),
            offset: span.offset,
            length: span.length,
            dangling: None,
            detail: Some(detail.to_string()),
            target_kind,
            target_uri,
            current_heads: Vec::new(),
            excerpt,
            sensitivity,
            span_readable,
        }
    }

    /// Verify a cited Trunk read-only: `verify(true)` plus every cited span
    /// readable in its CAS.
    pub fn verify_trunk(&self, trunk: &str, spans: &[Span]) -> TrunkCheck {
        let checked = self.with_open(trunk, |open| {
            if !open.contract.verify(true) {
                return TrunkCheck::CitedVerifyFailed(
                    "verify(true) failed on the cited Trunk".to_string(),
                );
            }
            for span in spans {
                if open
                    .contract
                    .read_span(&span.hash, span.offset, span.length)
                    .is_none()
                {
                    return TrunkCheck::CitedVerifyFailed(format!(
                        "cited span not readable: {} [{}..{})",
                        span.hash,
                        span.offset,
                        span.offset.saturating_add(span.length)
                    ));
                }
            }
            TrunkCheck::Resolved
        });
        match checked {
            Ok(check) => check,
            Err(dangling) => TrunkCheck::Dangling(dangling),
        }
    }

    /// The raw cited store path for a Trunk name (registry only, no store
    /// checks), used by diagnostics and write canonicalization.
    pub fn registered_path(&self, trunk: &str) -> Result<PathBuf, Dangling> {
        self.registry_lookup(trunk)
    }
}

/// The registered store path for `trunk`, following aliases. An alias whose
/// chain ends at an unregistered name is `trunk-unregistered` with a detail
/// naming both the alias and the missing target.
fn resolve_registered(registry: &TrunkRegistry, trunk: &str) -> Result<PathBuf, Dangling> {
    let canonical = registry.resolve_name(trunk);
    match registry.get(canonical) {
        Some(path) => Ok(path.clone()),
        None if canonical != trunk => Err(Dangling {
            reason: DanglingReason::TrunkUnregistered,
            detail: format!(
                "alias {trunk:?} -> {canonical:?}: no Trunk named {canonical:?} in the registry"
            ),
        }),
        None => Err(Dangling {
            reason: DanglingReason::TrunkUnregistered,
            detail: format!("no Trunk named {trunk:?} in the registry"),
        }),
    }
}

/// Consistent refusal for a new cross-Trunk cite into a Trunk marked
/// `citable: false` in the registry.
pub fn not_citable_error(trunk: &str) -> String {
    format!(
        "Trunk {:?} is not citable: set \"citable\": {{{:?}: true}} in the Trunk registry to allow new cross-Trunk cites",
        trunk, trunk
    )
}

/// Foreign pointer references in one prospective event (`link`, or
/// `fact-added` / `fact-replaced`), in the order the event carries them.
/// Shared by the CLI and MCP write validation so both apply the same rules.
pub fn foreign_refs_in_event(event: &Value) -> Vec<(String, Span, ResolveContext)> {
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    let payload = event
        .get("payload")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    let mut refs = Vec::new();
    if event_type == "link" {
        if let Some(span) = payload.get("target").and_then(Span::from_pointer) {
            if let Some(trunk) = span.trunk.clone() {
                let relation = LinkRelation::from_str(
                    payload
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or("supports"),
                )
                .unwrap_or(LinkRelation::Supports);
                let historical = payload
                    .get("historical")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                refs.push((
                    trunk,
                    span,
                    ResolveContext::Link {
                        relation,
                        historical,
                    },
                ));
            }
        }
    } else if event_type == "fact-added" || event_type == "fact-replaced" {
        for pointer in payload
            .get("cites")
            .and_then(Value::as_array)
            .map(|a| a.as_slice())
            .unwrap_or(&[])
        {
            if let Some(span) = Span::from_pointer(pointer) {
                if let Some(trunk) = span.trunk.clone() {
                    refs.push((trunk, span, ResolveContext::FactCite));
                }
            }
        }
    }
    refs
}

/// Distinct foreign Trunks referenced by a log's link targets and fact cites,
/// with their cited spans sorted and deduped. Read-only; used by
/// `verify --cross-trunk` in both the CLI and the MCP server.
pub fn foreign_trunks(log: &Log) -> BTreeMap<String, Vec<Span>> {
    let mut referenced: BTreeMap<String, Vec<Span>> = BTreeMap::new();
    for event in log.events() {
        match event.event_type {
            EventType::Link => {
                if let Some(span) = event
                    .payload
                    .get("target")
                    .and_then(Span::from_pointer)
                    .filter(|s| !s.is_local())
                {
                    if let Some(name) = span.trunk.clone() {
                        referenced.entry(name).or_default().push(span);
                    }
                }
            }
            EventType::FactAdded | EventType::FactReplaced => {
                for pointer in event
                    .payload
                    .get("cites")
                    .and_then(Value::as_array)
                    .map(|a| a.as_slice())
                    .unwrap_or(&[])
                {
                    if let Some(span) = Span::from_pointer(pointer).filter(|s| !s.is_local()) {
                        if let Some(name) = span.trunk.clone() {
                            referenced.entry(name).or_default().push(span);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for spans in referenced.values_mut() {
        spans.sort_by(|a, b| (&a.hash, a.offset, a.length).cmp(&(&b.hash, b.offset, b.length)));
        spans.dedup_by(|a, b| a.hash == b.hash && a.offset == b.offset && a.length == b.length);
    }
    referenced
}

/// The `cross_trunk` verification report for a log: one entry per distinct
/// cited foreign Trunk, checked read-only (chain + blobs + cited spans).
pub fn cross_trunk_report(log: &Log, resolver: &CrossResolver) -> Value {
    let mut trunks = serde_json::Map::new();
    let mut ok = true;
    for (name, spans) in foreign_trunks(log) {
        let entry = match resolver.verify_trunk(&name, &spans) {
            TrunkCheck::Resolved => json!("resolved"),
            TrunkCheck::Dangling(dangling) => {
                ok = false;
                json!({ "dangling": dangling.reason.as_str(), "detail": dangling.detail })
            }
            TrunkCheck::CitedVerifyFailed(why) => {
                ok = false;
                json!({ "cited_verify_failed": why })
            }
        };
        trunks.insert(name, entry);
    }
    json!({ "trunks": Value::Object(trunks), "ok": ok })
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(left), Ok(right)) => left == right,
        _ => {
            let absolute = |p: &Path| -> PathBuf {
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    std::env::current_dir()
                        .map(|cwd| cwd.join(p))
                        .unwrap_or_else(|_| p.to_path_buf())
                }
            };
            absolute(a) == absolute(b)
        }
    }
}

fn belief_successors(folded: &Fold, digest: &str) -> Vec<String> {
    let mut out: Vec<String> = folded
        .beliefs
        .values()
        .filter(|b| b.supersedes.as_deref() == Some(digest) && b.current)
        .map(|b| b.digest.clone())
        .collect();
    out.sort();
    out
}

fn span_excerpt(data: &[u8], limit: usize) -> String {
    let text = String::from_utf8_lossy(data)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() > limit {
        format!("{}...", text.chars().take(limit).collect::<String>())
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolution(status: CrossStatus, detail: Option<&str>) -> Resolution {
        Resolution {
            status,
            trunk: "other".to_string(),
            hash: "a".repeat(64),
            offset: 0,
            length: 4,
            dangling: None,
            detail: detail.map(str::to_string),
            target_kind: Some("artifact"),
            target_uri: None,
            current_heads: Vec::new(),
            excerpt: None,
            sensitivity: None,
            span_readable: true,
        }
    }

    #[test]
    fn is_withdrawn_requires_drifted_stale_and_withdrawn_detail() {
        assert!(resolution(CrossStatus::DriftedStale, Some(WITHDRAWN_DETAIL)).is_withdrawn());
        assert!(!resolution(
            CrossStatus::DriftedStale,
            Some("target is not current (superseded)")
        )
        .is_withdrawn());
        assert!(!resolution(CrossStatus::DriftedStale, None).is_withdrawn());
        assert!(!resolution(CrossStatus::TargetDead, Some(WITHDRAWN_DETAIL)).is_withdrawn());
        assert!(!resolution(CrossStatus::Resolved, None).is_withdrawn());
        assert!(!resolution(CrossStatus::Dangling, Some(WITHDRAWN_DETAIL)).is_withdrawn());
    }
}
