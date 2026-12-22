//! The hash-chained append-only log and its write-gate.
//!
//! ``view = fold(log)``: the log is the durable truth. Every accepted event is
//! chained — sha256 over canonical bytes including seq, type, payload, prev_hash
//! and author — so history is tamper-evident and writes are serialized into one
//! total order. The gate validates *before* chaining; a refused write is
//! recorded as a ``rejected-claim`` event, never silently dropped. Detail
//! strings are transcribed verbatim from the Python reference — they are
//! conformance goldens.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use fs2::FileExt;
use rusqlite::{params, Connection};
use serde_json::Value;

use crate::authority::{effective_policy, policy_decision, Policy};
use crate::cas::Cas;
use crate::events::{
    content_id, identity_projection, primary_reason, validate_event, ApprovalRole, EdgeRelation,
    EventType, FactKind, LinkRelation, Preset, RejectReason, WithdrawReason,
};
use crate::identity::{
    canonical_json, claim_id, is_canonical_number, normalize_json, py_repr_str, py_repr_value,
    sha256_hex,
};
use crate::text::claim_key;

const DDL: &str = "
CREATE TABLE IF NOT EXISTS events (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    type       TEXT    NOT NULL,
    payload    TEXT    NOT NULL,
    author     TEXT    NOT NULL,
    prev_hash  TEXT    NOT NULL,
    hash       TEXT    NOT NULL,
    created_at TEXT    NOT NULL DEFAULT (datetime('now'))
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_events_hash ON events(hash);
";

const SELECT: &str = "SELECT seq, type, payload, author, prev_hash, hash, created_at FROM events";

/// The store's high-water event seq, read without opening a full ``Log``.
pub fn event_count(path: impl AsRef<Path>) -> Result<u64, rusqlite::Error> {
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let n: i64 = conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
    Ok(n as u64)
}

/// A chained event. ``created_at`` is wall-clock metadata, deliberately not
/// chained (and excluded from goldens).
#[derive(Debug, Clone)]
pub struct Event {
    pub seq: u64,
    pub event_type: EventType,
    pub payload: Value,
    pub author: String,
    pub prev_hash: String,
    pub hash: String,
    pub created_at: String,
}

impl Event {
    /// The deterministic projection of a chained event (no wall-clock field).
    pub fn to_golden(&self) -> Value {
        serde_json::json!({
            "seq": self.seq,
            "type": self.event_type.as_str(),
            "payload": self.payload,
            "author": self.author,
            "prev_hash": self.prev_hash,
            "hash": self.hash,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Accept {
    pub event: Event,
}

#[derive(Debug, Clone)]
pub struct Reject {
    pub reason: RejectReason,
    pub detail: Option<String>,
    /// The hash of the ``rejected-claim`` this refusal recorded, when one was.
    pub proposal: Option<String>,
}

/// The result of ``append`` (and ``record_refusal``, which always rejects).
#[derive(Debug, Clone)]
pub enum AppendResult {
    Accept(Accept),
    Reject(Reject),
}

type Ledger = HashMap<String, HashSet<String>>;

/// How a writable store chooses its shared (setgid) permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedMode {
    /// Derive shared mode from setgid bits: the store directory itself (kept
    /// setgid after a `--shared` plant) or its parent directory (a shared
    /// parent that a private store was moved under).
    Auto,
    /// Force shared modes (`02770` dirs / `0660` files), independent of the
    /// parent directory.
    Shared,
}

pub struct Log {
    cas: Cas,
    anchor_path: PathBuf,
    conn: Connection,
    /// The cross-process write lock: an advisory `flock` on `<store>.lock`,
    /// held across `sync_if_stale -> gate -> chain -> apply` so two writers on
    /// one Trunk cannot race on `seq`, fork the chain, or bypass the gate's
    /// exclusivity checks. `None` for read-only handles (the viewer), which
    /// never write and must have no filesystem side effects.
    lock_file: Option<Arc<std::fs::File>>,
    /// Whether the store lives in a `setgid` (`02000`) shared directory: keeps
    /// directories `02770` and files `0660` instead of owner-only `0700`/`0600`.
    shared: bool,
    artifacts: Ledger,
    beliefs: Ledger,
    content_facts: Ledger,
    tracked: Ledger,
    topics: HashSet<String>,
    edges: HashSet<(String, String)>,
    approved_proposals: HashSet<String>,
    declined_proposals: HashSet<String>,
    approved_events: HashSet<String>,
    artifact_superseded_by: Ledger,
    belief_superseded_by: Ledger,
    /// Lineage edges over ALL arrival events (superseded digest -> superseding
    /// digests), withdrawn arrivals included: lineage is historical fact, so
    /// withdrawing a middle-of-chain arrival cannot resurrect an ancient
    /// version as current.
    artifact_lineage: Ledger,
    belief_lineage: Ledger,
    scarred_events: HashSet<String>,
    scarred_content: Ledger,
    scarred_keys: HashMap<Vec<String>, HashSet<String>>,
    scarred_seq: HashMap<String, u64>,
    preset: &'static str,
    policy: Policy,
    policy_seq: u64,
    /// Hash of the last on-disk event the in-memory caches reflect. Compared
    /// against the live head on each write so a second process (the CLI) that
    /// appends to the same Trunk cannot leave the gate's caches stale.
    synced_head: Option<String>,
}

/// Seconds since the Unix epoch (UTC); 0 if the clock predates it.
pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Format epoch seconds as the fixed-width UTC `YYYY-MM-DD HH:MM:SS` that
/// `created_at` uses, so string order is chronological. Shared with the
/// activity projection's timeframe bounds.
pub fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        sod / 3_600,
        (sod % 3_600) / 60,
        sod % 60
    )
}

fn utc_timestamp() -> String {
    format_utc(now_secs())
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn chaining_bytes(
    seq: u64,
    type_: &str,
    payload: &Value,
    prev_hash: &str,
    author: &str,
) -> Vec<u8> {
    let envelope = serde_json::json!({
        "seq": seq,
        "type": type_,
        "payload": payload,
        "prev_hash": prev_hash,
        "author": author,
    });
    canonical_json(&envelope).expect("chaining envelope is canonicalizable")
}

/// The hash of a chained event: sha256 over its canonical envelope.
fn chaining_hash(seq: u64, type_: &str, payload: &Value, prev_hash: &str, author: &str) -> String {
    sha256_hex(&chaining_bytes(seq, type_, payload, prev_hash, author))
}

/// The `(seq, prev_hash)` a new event links to, from the current chain head.
fn next_link(head: Option<&Event>) -> (u64, String) {
    match head {
        Some(h) => (h.seq + 1, h.hash.clone()),
        None => (1, String::new()),
    }
}

/// Build a chained event for a fixed `created_at` without persisting it.
fn chained_event(
    head: Option<&Event>,
    event_type: EventType,
    payload: &Value,
    author: &str,
    created_at: String,
) -> Event {
    let (seq, prev_hash) = next_link(head);
    let hash = chaining_hash(seq, event_type.as_str(), payload, &prev_hash, author);
    Event {
        seq,
        event_type,
        payload: payload.clone(),
        author: author.to_string(),
        prev_hash,
        hash,
        created_at,
    }
}

fn reject(reason: RejectReason, detail: impl Into<String>) -> Reject {
    Reject {
        reason,
        detail: Some(detail.into()),
        proposal: None,
    }
}

/// Marker key replacing a non-canonicalizable number inside a copied refusal
/// `event`. See `record_refusal_internal` for the representation rationale.
const NON_CANONICAL_NUMBER_MARKER: &str = "$nonCanonicalizableNumber";

/// Copy `value`, replacing only numbers that cannot be canonicalized with the
/// deterministic marker object `{"$nonCanonicalizableNumber": "<literal>"}`.
/// Canonical numbers and every other JSON value are preserved as-is.
fn canonicalizable_refusal_value(value: &Value) -> Value {
    match value {
        Value::Number(n) if !is_canonical_number(n) => {
            let mut marker = serde_json::Map::new();
            marker.insert(
                NON_CANONICAL_NUMBER_MARKER.to_string(),
                Value::String(n.to_string()),
            );
            Value::Object(marker)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(canonicalizable_refusal_value).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, val)| (key.clone(), canonicalizable_refusal_value(val)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The stateless tier of the gate: event shape and type, author presence,
/// payload normalization, structural validation, and canonicalizability. No
/// store state is consulted, so it is testable without opening a `Log`.
fn validate_write(event: &Value, author: &str) -> Result<(EventType, Value), Reject> {
    if !event.is_object() {
        return Err(reject(RejectReason::InvalidPayload, "event must be a dict"));
    }
    let type_value = event.get("type");
    let type_str = type_value.and_then(Value::as_str).unwrap_or("");
    let event_type = match EventType::from_str(type_str) {
        Some(t) => t,
        None => {
            let detail = match type_value {
                None => "unknown event type: None".to_string(),
                Some(v) => format!("unknown event type: {}", py_repr_value(v)),
            };
            return Err(reject(RejectReason::UnknownType, detail));
        }
    };
    if author.is_empty() {
        return Err(reject(
            RejectReason::MissingAuthor,
            "author must be a non-empty string",
        ));
    }
    let payload = match event.get("payload") {
        Some(p) if p.is_object() => normalize_json(p),
        _ => {
            return Err(reject(
                RejectReason::InvalidPayload,
                "payload must be a dict",
            ))
        }
    };
    let errors = validate_event(type_str, &payload);
    if !errors.is_empty() {
        let detail = errors
            .iter()
            .map(|e| e.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(reject(primary_reason(&errors), detail));
    }
    if canonical_json(&payload).is_err() {
        return Err(reject(
            RejectReason::InvalidPayload,
            "payload is not JSON-serializable: non-finite float",
        ));
    }
    Ok((event_type, payload))
}

/// The authority tier of the gate: whether `author` may write this event type
/// under `policy`. Pure in the policy and payload; no store state is read.
fn authorize(
    policy: &Policy,
    author: &str,
    event_type: EventType,
    payload: &Value,
) -> Result<(), Reject> {
    let relation = match event_type {
        EventType::Edge => payload.get("relation").and_then(Value::as_str),
        EventType::FactAdded | EventType::FactReplaced => {
            payload.get("kind").and_then(Value::as_str)
        }
        _ => None,
    };
    if author == "system" {
        if event_type != EventType::ArtifactArrived {
            return Err(reject(
                RejectReason::Forbidden,
                format!(
                    "actor {} may only write artifact-arrived",
                    py_repr_str(author)
                ),
            ));
        }
    } else {
        match policy_decision(policy, author, event_type.as_str(), relation) {
            None => {
                return Err(reject(
                    RejectReason::Forbidden,
                    format!(
                        "actor {} may not write {}",
                        py_repr_str(author),
                        event_type.as_str()
                    ),
                ))
            }
            Some("require-approval") => {
                return Err(reject(
                    RejectReason::ApprovalRequired,
                    format!(
                        "{} by {} requires approval; resubmit as human",
                        event_type.as_str(),
                        py_repr_str(author)
                    ),
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

/// An advisory write lock that releases on drop (including on unwind), so a
/// panic in the write path cannot leave the store locked against other writers.
/// Owns an `Arc` clone of the lock file so holding the guard across
/// `sync_if_stale -> gate -> chain -> apply` does not borrow `&self`.
struct WriteLock(Arc<std::fs::File>);

impl WriteLock {
    fn acquire(file: &Arc<std::fs::File>) -> WriteLock {
        FileExt::lock_exclusive(file.as_ref()).expect("lock store for write");
        WriteLock(Arc::clone(file))
    }
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(self.0.as_ref());
    }
}

impl Log {
    pub fn new(path: impl AsRef<Path>, cas: Cas) -> Log {
        Log::with_mode(path, cas, SharedMode::Auto)
    }

    /// Open a store with an explicit shared-mode choice (`Auto` derives it from
    /// setgid bits; `Shared` forces shared modes for stores whose parent is not
    /// setgid). When a private store is opened under a setgid parent, the
    /// mismatch is repaired (including existing CAS blobs) and warned about
    /// rather than silently staying private.
    pub fn with_mode(path: impl AsRef<Path>, cas: Cas, shared_mode: SharedMode) -> Log {
        let path = path.as_ref().to_path_buf();
        let anchor_path = PathBuf::from(format!("{}.head", path.display()));
        let forced_shared = matches!(shared_mode, SharedMode::Shared);
        let mut shared = forced_shared;
        if let Some(store_dir) = path.parent() {
            let existed = store_dir.exists();
            let _ = std::fs::create_dir_all(store_dir);
            #[cfg(unix)]
            {
                let own_setgid = std::fs::metadata(store_dir)
                    .map(|m| m.mode() & 0o2000 != 0)
                    .unwrap_or(false);
                let parent_setgid = store_dir
                    .parent()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| m.mode() & 0o2000 != 0)
                    .unwrap_or(false);
                shared = forced_shared || own_setgid || parent_setgid;
                if parent_setgid && !own_setgid && existed && !forced_shared {
                    let parent = store_dir
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    eprintln!(
                        "warning: store {} is under setgid parent {} but has private \
                         permissions; switching to shared modes (directories 02770, \
                         files 0660)",
                        store_dir.display(),
                        parent
                    );
                }
                if shared && (forced_shared || !own_setgid) {
                    cas.ensure_shared_permissions();
                }
                let dir_mode = if shared { 0o2770 } else { 0o700 };
                let _ =
                    std::fs::set_permissions(store_dir, std::fs::Permissions::from_mode(dir_mode));
            }
        }
        let file_mode = if shared { 0o660 } else { 0o600 };
        let conn = Connection::open(&path).expect("open log database");
        // Writers (CLI, MCP server, and the watcher) contend on this one file;
        // without a busy window a transient lock panics the writer.
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        #[cfg(unix)]
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(file_mode));
        conn.execute_batch(DDL).expect("run DDL");
        // The write lock lives next to the database. It is opened here, once,
        // and never renamed/replaced, so the `flock` identity is stable for the
        // lifetime of the store.
        let lock_path = PathBuf::from(format!("{}.lock", path.display()));
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .expect("open store lock file");
        #[cfg(unix)]
        {
            let _ =
                std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(file_mode));
            let _ =
                std::fs::set_permissions(&anchor_path, std::fs::Permissions::from_mode(file_mode));
        }
        Log::from_conn(cas, anchor_path, conn, Some(Arc::new(lock_file)), shared)
    }

    /// Open an existing store read-only: no directory creation, no permission
    /// changes, no DDL, and no write lock. Read-only consumers (the viewer) use
    /// this so a GET has no filesystem side effects and never blocks a writer.
    pub fn open_readonly(path: impl AsRef<Path>, cas: Cas) -> Result<Log, rusqlite::Error> {
        let path = path.as_ref().to_path_buf();
        let anchor_path = PathBuf::from(format!("{}.head", path.display()));
        let conn = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        // SQLite opens lazily: a file with a valid header but a corrupt body
        // would open fine here and only fail (or panic) on the first read.
        // Probe the events table now so a corrupt store is a clean error.
        conn.prepare(SELECT)?;
        Ok(Log::from_conn(cas, anchor_path, conn, None, false))
    }

    fn from_conn(
        cas: Cas,
        anchor_path: PathBuf,
        conn: Connection,
        lock_file: Option<Arc<std::fs::File>>,
        shared: bool,
    ) -> Log {
        let mut log = Log {
            cas,
            anchor_path,
            conn,
            lock_file,
            shared,
            artifacts: Ledger::new(),
            beliefs: Ledger::new(),
            content_facts: Ledger::new(),
            tracked: Ledger::new(),
            topics: HashSet::new(),
            edges: HashSet::new(),
            approved_proposals: HashSet::new(),
            declined_proposals: HashSet::new(),
            approved_events: HashSet::new(),
            artifact_superseded_by: Ledger::new(),
            belief_superseded_by: Ledger::new(),
            artifact_lineage: Ledger::new(),
            belief_lineage: Ledger::new(),
            scarred_events: HashSet::new(),
            scarred_content: Ledger::new(),
            scarred_keys: HashMap::new(),
            scarred_seq: HashMap::new(),
            preset: Preset::Suggestions.as_str(),
            policy: effective_policy(Preset::Suggestions),
            policy_seq: 0,
            synced_head: None,
        };
        log.rebuild_state();
        log
    }

    pub fn close(self) {
        drop(self.conn);
    }

    // ------------------------------------------------------------------ append

    pub fn append(&mut self, event: &Value, author: &str) -> AppendResult {
        let _write_lock = self.lock_file.as_ref().map(WriteLock::acquire);
        self.sync_if_stale();
        match self.gate(event, author) {
            Ok((event_type, payload)) => {
                let chained = self.chain(event_type, &payload, author);
                self.apply(&chained);
                AppendResult::Accept(Accept { event: chained })
            }
            Err(r) => AppendResult::Reject(self.record_refusal_internal(event, author, r)),
        }
    }

    /// Whether a write would be accepted, without appending or recording.
    pub fn preflight(&mut self, event: &Value, author: &str) -> Option<Reject> {
        self.sync_if_stale();
        self.gate(event, author).err()
    }

    /// Record an approval-preflight refusal the caller determined.
    pub fn record_refusal(
        &mut self,
        event: &Value,
        author: &str,
        reason: RejectReason,
        detail: Option<&str>,
    ) -> AppendResult {
        let _write_lock = self.lock_file.as_ref().map(WriteLock::acquire);
        self.sync_if_stale();
        let is_approval = event
            .get("type")
            .and_then(Value::as_str)
            .map(|t| EventType::from_str(t) == Some(EventType::Approval))
            .unwrap_or(false);
        let has_proposal = event
            .get("payload")
            .and_then(|p| p.get("proposal"))
            .and_then(Value::as_str)
            .is_some();
        assert!(
            is_approval && has_proposal,
            "record_refusal records an approval attempt with a proposal only"
        );
        assert!(
            matches!(
                reason,
                RejectReason::ApprovalLineageStale | RejectReason::ApprovalBatchConflict
            ),
            "record_refusal is limited to approval preflights"
        );
        let r = Reject {
            reason,
            detail: detail.map(str::to_string),
            proposal: None,
        };
        AppendResult::Reject(self.record_refusal_internal(event, author, r))
    }

    fn record_refusal_internal(&mut self, event: &Value, author: &str, r: Reject) -> Reject {
        // The original event may carry a non-canonicalizable number literal
        // (e.g. `1e999` under `arbitrary_precision`). The refusal record is
        // chained and hashed through canonical JSON, so the *copy* embedded
        // here must be canonicalizable; the caller's `event` is never mutated.
        // When the original is canonical it is cloned byte-for-byte. Otherwise
        // each such number becomes a deterministic marker object
        // `{"$nonCanonicalizableNumber": "<literal text>"}`: auditable (literal
        // preserved) and JSON-safe instead of dropped or `null`.
        let embedded = if canonical_json(event).is_ok() {
            event.clone()
        } else {
            canonicalizable_refusal_value(event)
        };
        let recorded = self.chain(
            EventType::RejectedClaim,
            &serde_json::json!({
                "event": embedded,
                "author": author,
                "reason": r.reason.as_str(),
            }),
            "root",
        );
        Reject {
            reason: r.reason,
            detail: r.detail,
            proposal: Some(recorded.hash),
        }
    }

    /// The gate's checks, without chaining or recording a refusal.
    fn gate(&mut self, event: &Value, author: &str) -> Result<(EventType, Value), Reject> {
        let (event_type, payload) = validate_write(event, author)?;
        self.refresh_policy();
        authorize(&self.policy, author, event_type, &payload)?;
        if let Some((reason, detail)) = self.stateful_check(event_type, &payload, author) {
            return Err(Reject {
                reason,
                detail: Some(detail),
                proposal: None,
            });
        }
        Ok((event_type, payload))
    }

    // ------------------------------------------------------------- gate details

    fn stateful_check(
        &self,
        event_type: EventType,
        payload: &Value,
        author: &str,
    ) -> Option<(RejectReason, String)> {
        if author == "system" {
            if let Some(r) = self.mirror_check(payload) {
                return Some(r);
            }
        }
        match event_type {
            EventType::ArtifactArrived | EventType::BeliefAdded => {
                let digest = payload["sha256"].as_str().unwrap_or("");
                if !self.cas.has(digest) {
                    return Some((
                        RejectReason::ContentMissing,
                        format!("{} digest is not in the CAS: {digest}", event_type.as_str()),
                    ));
                }
                if self.cas.get(digest).map(|b| b.is_empty()).unwrap_or(false) {
                    return Some((
                        RejectReason::ContentEmpty,
                        format!("{} content must be non-empty", event_type.as_str()),
                    ));
                }
                if payload.get("supersedes").and_then(Value::as_str) == Some(digest) {
                    return Some((
                        RejectReason::SupersedesSelf,
                        format!(
                            "a {} cannot supersede itself: {digest}",
                            event_type.as_str()
                        ),
                    ));
                }
                if let Some(supersedes) = payload.get("supersedes").and_then(Value::as_str) {
                    if author == "agent"
                        && self
                            .supersedes_not_owned(supersedes, event_type == EventType::BeliefAdded)
                    {
                        return Some((
                            RejectReason::TargetNotOwned,
                            format!(
                                "an agent may supersede only its own content: {} is not agent-authored",
                                &supersedes[..12.min(supersedes.len())]
                            ),
                        ));
                    }
                    // Lineage integrity (D102): the target must name real
                    // content (the approvals workflow legitimately supersedes
                    // a digest that exists as a queued proposal but has not
                    // landed yet, so liveness is not required — CAS presence
                    // is), and the edge must not close a cycle among live
                    // digestes (an edge through a withdrawn intermediate is
                    // harmless and is allowed).
                    let (live, lineage, label) = if event_type == EventType::ArtifactArrived {
                        (&self.artifacts, &self.artifact_lineage, "artifact")
                    } else {
                        (&self.beliefs, &self.belief_lineage, "belief")
                    };
                    if !self.cas.has(supersedes) {
                        return Some((
                            RejectReason::SupersedesTargetMissing,
                            format!(
                                "supersedes must name a {label} content digest present in the CAS (not an event hash or a typo): {}",
                                &supersedes[..12.min(supersedes.len())]
                            ),
                        ));
                    }
                    if Self::lineage_reaches(lineage, live, digest, supersedes) {
                        return Some((
                            RejectReason::SupersedesCycle,
                            format!(
                                "supersedes would close a lineage cycle: {} -> {}",
                                &digest[..12.min(digest.len())],
                                &supersedes[..12.min(supersedes.len())]
                            ),
                        ));
                    }
                }
                if event_type == EventType::BeliefAdded {
                    if let Some(r) = self.scar_check(payload) {
                        return Some(r);
                    }
                }
            }
            EventType::FactAdded | EventType::FactReplaced => {
                // Any fact kind may carry cites (the CLI attaches them for any
                // --kind); the grounding is validated and currency-checked
                // regardless of kind, so a stale cite cannot hide behind a
                // non-evidence kind.
                for pointer in payload
                    .get("cites")
                    .and_then(Value::as_array)
                    .map(|a| a.as_slice())
                    .unwrap_or(&[])
                {
                    // A pointer into another Trunk is never resolved locally:
                    // the gate stays strictly single-Trunk and offline.
                    if pointer.get("trunk").is_some() {
                        continue;
                    }
                    let hash = pointer.get("hash").and_then(Value::as_str).unwrap_or("");
                    if !self.artifacts.contains_key(hash) {
                        return Some((
                            RejectReason::CitesUnresolvable,
                            format!("cite target is not a live artifact: {hash}"),
                        ));
                    }
                    if !self.span_in_bounds(pointer) {
                        return Some((
                            RejectReason::CitesUnresolvable,
                            format!("cite span out of range: {}", py_repr_value(pointer)),
                        ));
                    }
                    // Evidence currency (D102): facts cite current versions.
                    if let Some(reason) = self.stale_target_reason(hash) {
                        return Some((RejectReason::CiteTargetStale, reason));
                    }
                }
            }
            EventType::Link => {
                let claim = payload["claim"].as_str().unwrap_or("");
                if !self.beliefs.contains_key(claim) && !self.content_facts.contains_key(claim) {
                    return Some((
                        RejectReason::ClaimUnresolvable,
                        format!("link subject does not resolve to a live belief, value, or choice fact: {claim}"),
                    ));
                }
                let target = payload.get("target").expect("target validated");
                let target_hash = target.get("hash").and_then(Value::as_str).unwrap_or("");
                let relation = LinkRelation::from_str(
                    payload
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
                .expect("relation validated");
                // Local targets keep the full liveness/currency checks; a
                // cross-Trunk target is only structurally validated (above)
                // and its subject claim must still resolve locally.
                if target.get("trunk").is_none() {
                    let live = if relation == LinkRelation::Supports {
                        self.artifacts.contains_key(target_hash)
                    } else {
                        self.artifacts.contains_key(target_hash)
                            || self.beliefs.contains_key(target_hash)
                    };
                    if !live {
                        return Some((
                            RejectReason::TargetUnresolvable,
                            format!("link target is not a live artifact or belief: {target_hash}"),
                        ));
                    }
                    if !self.span_in_bounds(target) {
                        return Some((
                            RejectReason::TargetUnresolvable,
                            format!("link target span out of range: {}", py_repr_value(target)),
                        ));
                    }
                    // Evidence currency (D102): a cite must name a current version
                    // unless it is deliberately historical — D63's "a claim about
                    // an old version" pattern, marked with a reason.
                    let historical = payload
                        .get("historical")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !historical && self.artifacts.contains_key(target_hash) {
                        if let Some(reason) = self.stale_target_reason(target_hash) {
                            return Some((RejectReason::CiteTargetStale, reason));
                        }
                    }
                }
            }
            EventType::Edge => {
                let from = payload["from"].as_str().unwrap_or("");
                let to = payload["to"].as_str().unwrap_or("");
                if !self.topics.contains(from) || !self.topics.contains(to) {
                    return Some((
                        RejectReason::TopicMissing,
                        format!(
                            "edge endpoints must be existing topics: {}, {}",
                            py_repr_str(from),
                            py_repr_str(to)
                        ),
                    ));
                }
                let relation = EdgeRelation::from_str(
                    payload
                        .get("relation")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
                .expect("relation validated");
                if relation == EdgeRelation::Subtopic && (from == to || self.reaches(to, from)) {
                    return Some((
                        RejectReason::SubtopicCycle,
                        format!(
                            "subtopic edge would close a cycle: {} -> {}",
                            py_repr_str(from),
                            py_repr_str(to)
                        ),
                    ));
                }
            }
            EventType::Withdraw => {
                let target_hash = payload["target"].as_str().unwrap_or("");
                let target = self.get_by_hash(target_hash);
                if target.is_none() {
                    return Some((
                        RejectReason::WithdrawTargetMissing,
                        format!("no such event: {target_hash}"),
                    ));
                }
                let target = target.unwrap();
                if matches!(
                    target.event_type,
                    EventType::Withdraw
                        | EventType::RejectedClaim
                        | EventType::Approval
                        | EventType::ProposalDeclined
                        | EventType::PolicySet
                ) {
                    return Some((
                        RejectReason::WithdrawTargetInvalid,
                        format!(
                            "a {} is not revocable: withdrawal is monotonic, and the audit scar stays",
                            target.event_type.as_str()
                        ),
                    ));
                }
                if author == "agent" && target.author != "agent" {
                    return Some((
                        RejectReason::TargetNotOwned,
                        format!(
                            "an agent may withdraw only its own writes: {} is {}",
                            &target.hash[..12.min(target.hash.len())],
                            py_repr_str(&target.author)
                        ),
                    ));
                }
                if target.event_type == EventType::SensitivityMark && author != "root" {
                    return Some((
                        RejectReason::Forbidden,
                        "withdrawing a sensitivity-mark is root-only".to_string(),
                    ));
                }
            }
            EventType::Approval => {
                if let Some(r) = self.approval_check(payload) {
                    return Some(r);
                }
            }
            EventType::ProposalDeclined => {
                if let Some(r) = self.decline_check(payload) {
                    return Some(r);
                }
            }
            _ => {}
        }
        None
    }

    fn decline_check(&self, payload: &Value) -> Option<(RejectReason, String)> {
        let proposal_hash = payload["proposal"].as_str().unwrap_or("");
        let Some(proposal) = self.get_by_hash(proposal_hash) else {
            return Some((
                RejectReason::DeclineProposalMissing,
                format!("no such proposal: {proposal_hash}"),
            ));
        };
        let is_proposal = proposal.event_type == EventType::RejectedClaim
            && proposal.payload.get("reason").and_then(Value::as_str)
                == Some(RejectReason::ApprovalRequired.as_str());
        if !is_proposal {
            return Some((
                RejectReason::DeclineProposalInvalid,
                format!("not a proposal awaiting approval: {proposal_hash}"),
            ));
        }
        if self.approved_proposals.contains(proposal_hash) {
            return Some((
                RejectReason::ProposalAlreadyApproved,
                format!("proposal is already approved: {proposal_hash}"),
            ));
        }
        if self.declined_proposals.contains(proposal_hash) {
            return Some((
                RejectReason::ProposalAlreadyDeclined,
                format!("proposal is already declined: {proposal_hash}"),
            ));
        }
        None
    }

    fn approval_check(&self, payload: &Value) -> Option<(RejectReason, String)> {
        let proposal_hash = payload["proposal"].as_str().unwrap_or("");
        let proposal = self.get_by_hash(proposal_hash);
        if proposal.is_none() {
            return Some((
                RejectReason::ApprovalProposalMissing,
                format!("no such approval proposal: {proposal_hash}"),
            ));
        }
        let proposal = proposal.unwrap();
        let is_proposal = proposal.event_type == EventType::RejectedClaim
            && proposal.payload.get("reason").and_then(Value::as_str)
                == Some(RejectReason::ApprovalRequired.as_str());
        if !is_proposal {
            return Some((
                RejectReason::ApprovalProposalInvalid,
                format!("not a proposal awaiting approval: {proposal_hash}"),
            ));
        }
        if self.approved_proposals.contains(proposal_hash) {
            return Some((
                RejectReason::ApprovalProposalInvalid,
                format!("proposal is already approved: {proposal_hash}"),
            ));
        }
        let event_hash = payload["event"].as_str().unwrap_or("");
        let accepted = self.get_by_hash(event_hash);
        if accepted.is_none() {
            return Some((
                RejectReason::ApprovalEventInvalid,
                format!("no such accepted event: {event_hash}"),
            ));
        }
        let accepted = accepted.unwrap();
        let embedded = proposal
            .payload
            .get("event")
            .cloned()
            .unwrap_or(Value::Null);
        if !embedded.is_object() || accepted.seq <= proposal.seq {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "the accepted event does not match the proposal's embedded event".to_string(),
            ));
        }
        let embedded_payload = embedded.get("payload");
        if !embedded_payload.is_some_and(Value::is_object) {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "the proposal carries no embedded event payload".to_string(),
            ));
        }
        let role = payload
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or(ApprovalRole::Approver.as_str());
        if role == ApprovalRole::Coauthor.as_str() {
            if let Some(r) = self.coauthor_check(&embedded, &accepted) {
                return Some(r);
            }
        } else {
            let accepted_envelope = serde_json::json!({
                "type": accepted.event_type.as_str(),
                "payload": accepted.payload,
            });
            let embedded_normalized = normalize_json(&embedded);
            if canonical_json(&accepted_envelope).ok() != canonical_json(&embedded_normalized).ok()
            {
                return Some((
                    RejectReason::ApprovalEventInvalid,
                    "the accepted event does not match the proposal's embedded event".to_string(),
                ));
            }
        }
        if self.approved_events.contains(event_hash) {
            return Some((
                RejectReason::ApprovalEventClaimed,
                format!("the accepted event is already approved: {event_hash}"),
            ));
        }
        let embedded_type = embedded.get("type").and_then(Value::as_str).unwrap_or("");
        let embedded_payload = embedded_payload.unwrap();
        if let Some(supersedes) = embedded_payload.get("supersedes").and_then(Value::as_str) {
            if matches!(
                EventType::from_str(embedded_type),
                Some(EventType::ArtifactArrived) | Some(EventType::BeliefAdded)
            ) {
                let pool = if EventType::from_str(embedded_type) == Some(EventType::ArtifactArrived)
                {
                    &self.artifact_superseded_by
                } else {
                    &self.belief_superseded_by
                };
                if !self
                    .successor_digests(pool.get(supersedes).cloned().unwrap_or_default(), &accepted)
                    .is_empty()
                {
                    return Some((
                        RejectReason::ApprovalLineageStale,
                        format!(
                            "the supersedes target {} already has a live successor",
                            &supersedes[..12.min(supersedes.len())]
                        ),
                    ));
                }
            }
        } else if EventType::from_str(embedded_type) == Some(EventType::ArtifactArrived) {
            if let Some(uri) = embedded_payload.get("source_uri").and_then(Value::as_str) {
                let own_digest = embedded_payload.get("sha256").and_then(Value::as_str);
                if self.newer_uri_version(uri, proposal.seq, own_digest, &accepted.hash) {
                    return Some((
                        RejectReason::ApprovalLineageStale,
                        format!(
                            "the document {} gained a version after this proposal",
                            py_repr_str(uri)
                        ),
                    ));
                }
            }
        }
        None
    }

    fn coauthor_check(&self, embedded: &Value, accepted: &Event) -> Option<(RejectReason, String)> {
        let embedded_type_str = embedded.get("type").and_then(Value::as_str).unwrap_or("");
        let embedded_type = EventType::from_str(embedded_type_str);
        let embedded_payload = embedded.get("payload");
        if embedded_type.is_none() {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "the proposal carries an invalid event type".to_string(),
            ));
        }
        let embedded_type = embedded_type.unwrap();
        if !embedded_payload.is_some_and(Value::is_object) {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "the proposal carries no embedded event payload".to_string(),
            ));
        }
        let embedded_payload = embedded_payload.unwrap();
        if embedded_type != accepted.event_type {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "a co-authored approval must keep the proposed event type".to_string(),
            ));
        }
        if !crate::events::CONTENT_EVENT_TYPES.contains(&embedded_type) {
            return Some((
                RejectReason::ApprovalEventInvalid,
                format!("a {} cannot be co-authored", embedded_type.as_str()),
            ));
        }
        if embedded_type == EventType::ArtifactArrived
            && embedded_payload
                .get("source_uri")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
        {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "a rekind proposal cannot be edited; approve it verbatim".to_string(),
            ));
        }
        if identity_projection(embedded_type.as_str(), embedded_payload)
            != identity_projection(accepted.event_type.as_str(), &accepted.payload)
        {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "the edited event changed its identity (uri, claim, kind, or lineage)".to_string(),
            ));
        }
        if content_id(embedded_type.as_str(), embedded_payload)
            == content_id(accepted.event_type.as_str(), &accepted.payload)
        {
            return Some((
                RejectReason::ApprovalEventInvalid,
                "a co-authored approval must change the content".to_string(),
            ));
        }
        None
    }

    fn scar_check(&self, payload: &Value) -> Option<(RejectReason, String)> {
        let digest = payload["sha256"].as_str().unwrap_or("");
        let key = self.claim_key_for(digest);
        if let Some(rescinds) = payload.get("rescinds").and_then(Value::as_str) {
            let target = self.get_by_hash(rescinds);
            if target.is_none() {
                return Some((
                    RejectReason::RescindsTargetMissing,
                    format!("no such event: {rescinds}"),
                ));
            }
            if !self.scarred_events.contains(rescinds) {
                return Some((
                    RejectReason::RescindsTargetNotScarred,
                    format!("{rescinds} was not withdrawn as false"),
                ));
            }
            let target = target.unwrap();
            let target_digest = target.payload["sha256"].as_str().unwrap_or("");
            if key != self.claim_key_for(target_digest) {
                return Some((
                    RejectReason::RescindsContentMismatch,
                    "the rescinding claim does not match the scarred claim".to_string(),
                ));
            }
            if key.is_empty() && digest != target_digest {
                return Some((
                    RejectReason::RescindsContentMismatch,
                    "a tokenless claim can only be rescinded by exact content".to_string(),
                ));
            }
            let latest = self.latest_scar(digest, &key);
            if latest.as_deref() != Some(rescinds) {
                return Some((
                    RejectReason::RescindsNotLatest,
                    format!(
                        "a later verdict on this claim stands ({}); rescind that one instead",
                        latest.unwrap_or_default()
                    ),
                ));
            }
            return None;
        }
        if self.scarred_events.is_empty() {
            return None;
        }
        if self.scarred_content.contains_key(digest) {
            let scarred = self.scarred_content[digest].iter().min().cloned().unwrap();
            return Some((
                RejectReason::ScarConflict,
                format!(
                    "this content was withdrawn as false ({scarred}); add `rescinds` to reverse it"
                ),
            ));
        }
        if !key.is_empty() && self.scarred_keys.contains_key(&key) {
            let scarred = self.scarred_keys[&key].iter().min().cloned().unwrap();
            return Some((
                RejectReason::ScarConflict,
                format!("matches the scarred claim {scarred}; add `rescinds` to reverse it"),
            ));
        }
        None
    }

    fn claim_key_for(&self, digest: &str) -> Vec<String> {
        match self.cas.get(digest) {
            Ok(bytes) => {
                let prose = String::from_utf8_lossy(&bytes);
                claim_key(&prose)
            }
            Err(_) => Vec::new(),
        }
    }

    fn latest_scar(&self, digest: &str, key: &[String]) -> Option<String> {
        let mut candidates: HashSet<String> = self
            .scarred_content
            .get(digest)
            .cloned()
            .unwrap_or_default();
        if !key.is_empty() {
            if let Some(extra) = self.scarred_keys.get(key) {
                candidates.extend(extra.iter().cloned());
            }
        }
        candidates
            .into_iter()
            .max_by_key(|event| self.scarred_seq.get(event).copied().unwrap_or(0))
    }

    fn mirror_check(&self, payload: &Value) -> Option<(RejectReason, String)> {
        let uri = payload
            .get("source_uri")
            .and_then(Value::as_str)
            .unwrap_or("");
        if uri.is_empty() {
            return Some((
                RejectReason::Forbidden,
                "a system mirror arrival requires a source_uri".to_string(),
            ));
        }
        if !self.tracked.contains_key(uri) {
            return Some((
                RejectReason::Forbidden,
                format!("source is not tracked: {}", py_repr_str(uri)),
            ));
        }
        if let Some(supersedes) = payload.get("supersedes").and_then(Value::as_str) {
            if !self.is_version_of(supersedes, uri) {
                return Some((
                    RejectReason::Forbidden,
                    format!(
                        "the mirror may only supersede a version of {}",
                        py_repr_str(uri)
                    ),
                ));
            }
        }
        if let Some(kind) = payload.get("kind").and_then(Value::as_str) {
            // Only a *restamp* is refused: the first arrival may stamp the
            // document's kind (that is how `sync --kind` and the watcher give
            // a fresh document its kind); a later arrival must keep it.
            if let Some(current) = self.document_kind(uri) {
                if current != kind {
                    return Some((
                        RejectReason::Forbidden,
                        format!(
                            "the mirror may not restamp a kind: {} is {}, not {}",
                            py_repr_str(uri),
                            py_repr_str(&current),
                            py_repr_str(kind)
                        ),
                    ));
                }
            }
        }
        None
    }

    fn supersedes_not_owned(&self, digest: &str, belief: bool) -> bool {
        let pool = if belief {
            &self.beliefs
        } else {
            &self.artifacts
        };
        let Some(hashes) = pool.get(digest) else {
            return false;
        };
        hashes.iter().any(|event_hash| {
            self.get_by_hash(event_hash)
                .map(|e| e.author != "agent")
                .unwrap_or(false)
        })
    }

    fn span_in_bounds(&self, pointer: &Value) -> bool {
        let hash = pointer.get("hash").and_then(Value::as_str).unwrap_or("");
        let offset = pointer.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let length = pointer.get("length").and_then(Value::as_u64).unwrap_or(0) as usize;
        self.cas.read_span(hash, offset, length).is_ok()
    }

    fn reaches(&self, source: &str, target: &str) -> bool {
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for (parent, child) in &self.edges {
            children
                .entry(parent.as_str())
                .or_default()
                .push(child.as_str());
        }
        let mut seen = HashSet::from([source]);
        let mut stack = vec![source];
        while let Some(node) = stack.pop() {
            for child in children.get(node).into_iter().flatten() {
                if *child == target {
                    return true;
                }
                if seen.insert(*child) {
                    stack.push(child);
                }
            }
        }
        false
    }

    fn successor_digests(
        &self,
        event_hashes: HashSet<String>,
        accepted: &Event,
    ) -> HashSet<String> {
        let accepted_digest = accepted
            .payload
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut digests = HashSet::new();
        for event_hash in event_hashes {
            if event_hash == accepted.hash {
                continue;
            }
            if let Some(event) = self.get_by_hash(&event_hash) {
                if let Some(digest) = event.payload.get("sha256").and_then(Value::as_str) {
                    if digest != accepted_digest {
                        digests.insert(digest.to_string());
                    }
                }
            }
        }
        digests
    }

    pub fn newer_uri_version(
        &self,
        uri: &str,
        after_seq: u64,
        own_digest: Option<&str>,
        exclude: &str,
    ) -> bool {
        let dead = self.withdrawn();
        for event in self.events() {
            if dead.contains(&event.hash) || event.hash == exclude {
                continue;
            }
            if event.event_type != EventType::ArtifactArrived {
                continue;
            }
            let payload = &event.payload;
            if payload.get("source_uri").and_then(Value::as_str) != Some(uri)
                || event.seq <= after_seq
            {
                continue;
            }
            if payload.get("sha256").and_then(Value::as_str) != own_digest {
                return true;
            }
        }
        false
    }

    fn latest_arrival_digest(&self, uri: &str) -> Option<String> {
        let dead = self.withdrawn();
        let mut latest_seq: i64 = -1;
        let mut latest_digest = None;
        for event in self.events() {
            if dead.contains(&event.hash) || event.event_type != EventType::ArtifactArrived {
                continue;
            }
            if event.payload.get("source_uri").and_then(Value::as_str) != Some(uri) {
                continue;
            }
            if (event.seq as i64) > latest_seq {
                latest_seq = event.seq as i64;
                latest_digest = event
                    .payload
                    .get("sha256")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
        latest_digest
    }

    /// The digest's source URI: the latest live arrival that carries one
    /// (deterministic — a digest re-arrived under a new URI takes the latest,
    /// matching the fold's merge).
    fn artifact_source_uri(&self, digest: &str) -> Option<String> {
        let mut best: Option<(u64, String)> = None;
        for hash in self.artifacts.get(digest)? {
            if let Some(e) = self.get_by_hash(hash) {
                if let Some(uri) = e.payload.get("source_uri").and_then(Value::as_str) {
                    if best.as_ref().map(|(seq, _)| e.seq > *seq).unwrap_or(true) {
                        best = Some((e.seq, uri.to_string()));
                    }
                }
            }
        }
        best.map(|(_, uri)| uri)
    }

    /// Live digests reachable from ``digest`` along the historical lineage
    /// (withdrawn arrivals included), excluding itself.
    fn live_descendants(&self, digest: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::from([digest.to_string()]);
        let mut stack = vec![digest.to_string()];
        while let Some(node) = stack.pop() {
            for succ in self.artifact_lineage.get(&node).into_iter().flatten() {
                if seen.insert(succ.clone()) {
                    if self.artifacts.contains_key(succ) {
                        out.push(succ.clone());
                    }
                    stack.push(succ.clone());
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Why an artifact digest is not citable as current evidence, or None when
    /// it is current: a live digest with no live descendant (via the historical
    /// lineage) and the latest live arrival of its source URI. Liveness is
    /// assumed checked already.
    fn stale_target_reason(&self, digest: &str) -> Option<String> {
        let descendants = self.live_descendants(digest);
        if !descendants.is_empty() {
            // Cap the detail: it is embedded verbatim in the chained refusal.
            let mut listed = descendants
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            if descendants.len() > 3 {
                listed.push_str(&format!(" …(+{} more)", descendants.len() - 3));
            }
            return Some(format!(
                "cite target {} is superseded by {}; resolve the current head, re-read, then re-cite (or mark the cite historical with a reason)",
                digest, listed
            ));
        }
        if let Some(uri) = self.artifact_source_uri(digest) {
            if let Some(latest) = self.latest_arrival_digest(&uri) {
                if latest != digest {
                    return Some(format!(
                        "cite target {} is not the latest version of {} (latest live arrival: {}); re-read the current version, then re-cite",
                        digest, uri, latest
                    ));
                }
            }
        }
        None
    }

    /// Whether ``from`` reaches ``to`` through **live** digests along lineage
    /// edges, so adding ``to -> from`` would close a live cycle. Dead
    /// intermediates are not traversed: they cannot be cited, and a withdrawn
    /// successor's edge must not block a rollback (see the currency tests).
    fn lineage_reaches(lineage: &Ledger, live: &Ledger, from: &str, to: &str) -> bool {
        let mut seen: HashSet<String> = HashSet::from([from.to_string()]);
        let mut stack = vec![from.to_string()];
        while let Some(node) = stack.pop() {
            for succ in lineage.get(&node).into_iter().flatten() {
                if succ == to && live.contains_key(succ) {
                    return true;
                }
                if live.contains_key(succ) && seen.insert(succ.clone()) {
                    stack.push(succ.clone());
                }
            }
        }
        false
    }

    fn document_kind(&self, uri: &str) -> Option<String> {
        let digest = self.latest_arrival_digest(uri)?;
        let dead = self.withdrawn();
        let mut best_seq: i64 = -1;
        let mut best_kind: Option<String> = None;
        for event in self.events() {
            if dead.contains(&event.hash) || event.event_type != EventType::ArtifactArrived {
                continue;
            }
            if event.payload.get("sha256").and_then(Value::as_str) != Some(digest.as_str()) {
                continue;
            }
            let Some(kind) = event.payload.get("kind").and_then(Value::as_str) else {
                continue;
            };
            if (event.seq as i64) > best_seq {
                best_seq = event.seq as i64;
                best_kind = Some(kind.to_string());
            }
        }
        best_kind
    }

    fn is_version_of(&self, digest: &str, uri: &str) -> bool {
        let dead = self.withdrawn();
        self.events().into_iter().any(|event| {
            if dead.contains(&event.hash) || event.event_type != EventType::ArtifactArrived {
                return false;
            }
            event.payload.get("sha256").and_then(Value::as_str) == Some(digest)
                && event.payload.get("source_uri").and_then(Value::as_str) == Some(uri)
        })
    }

    fn record_scar(&mut self, target_hash: &str, seq: u64) {
        let Some(target) = self.get_by_hash(target_hash) else {
            return;
        };
        if target.event_type != EventType::BeliefAdded {
            return;
        }
        let digest = target.payload["sha256"].as_str().unwrap_or("").to_string();
        self.scarred_events.insert(target_hash.to_string());
        self.scarred_content
            .entry(digest.clone())
            .or_default()
            .insert(target_hash.to_string());
        let seq_prior = self.scarred_seq.get(target_hash).copied().unwrap_or(0);
        self.scarred_seq
            .insert(target_hash.to_string(), seq.max(seq_prior));
        let key = self.claim_key_for(&digest);
        if !key.is_empty() {
            self.scarred_keys
                .entry(key)
                .or_default()
                .insert(target_hash.to_string());
        }
    }

    fn refresh_policy(&mut self) {
        let row = self
            .conn
            .query_row(
                "SELECT seq, author, payload FROM events WHERE type = ?1 ORDER BY seq DESC LIMIT 1",
                params![EventType::PolicySet.as_str()],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .ok();
        let seq = row.as_ref().map(|r| r.0).unwrap_or(0) as u64;
        if seq == self.policy_seq {
            return;
        }
        self.policy_seq = seq;
        match row {
            None => {
                self.preset = Preset::Suggestions.as_str();
                self.policy = effective_policy(Preset::Suggestions);
            }
            Some((_seq, author, payload_text)) => {
                let payload: Value = serde_json::from_str(&payload_text).unwrap_or(Value::Null);
                self.adopt_policy(&author, &payload);
            }
        }
    }

    fn adopt_policy(&mut self, author: &str, payload: &Value) {
        let name = payload.get("agent").and_then(Value::as_str).unwrap_or("");
        let valid_author = author == "root" || author == "human";
        let preset = Preset::from_str(name);
        if !valid_author || preset.is_none() {
            self.preset = Preset::Forbidden.as_str();
            self.policy = effective_policy(Preset::Forbidden);
            return;
        }
        let preset = preset.unwrap();
        self.preset = preset.as_str();
        self.policy = effective_policy(preset);
    }

    // ------------------------------------------------------------ chain writing

    fn chain(&mut self, event_type: EventType, payload: &Value, author: &str) -> Event {
        let head = self.head();
        let event = chained_event(head.as_ref(), event_type, payload, author, utc_timestamp());
        let payload_text =
            String::from_utf8(canonical_json(payload).expect("canonical")).expect("utf8");
        self.conn
            .execute(
                "INSERT INTO events (seq, type, payload, author, prev_hash, hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    event.seq as i64,
                    event.event_type.as_str(),
                    payload_text,
                    event.author,
                    event.prev_hash,
                    event.hash,
                    event.created_at
                ],
            )
            .expect("insert event");
        self.write_anchor(event.seq, &event.hash);
        self.synced_head = Some(event.hash.clone());
        event
    }

    fn write_anchor(&self, seq: u64, hash: &str) {
        let data = canonical_json(&serde_json::json!({"seq": seq, "hash": hash})).expect("anchor");
        let tmp = self
            .anchor_path
            .with_file_name(format!(".head-{}", std::process::id()));
        std::fs::write(&tmp, &data).expect("write anchor tmp");
        std::fs::rename(&tmp, &self.anchor_path).expect("rename anchor");
        #[cfg(unix)]
        {
            let file_mode = if self.shared { 0o660 } else { 0o600 };
            let _ = std::fs::set_permissions(
                &self.anchor_path,
                std::fs::Permissions::from_mode(file_mode),
            );
        }
    }

    fn anchor_ok(&self, seq: u64, _hash: &str) -> bool {
        let data = match std::fs::read(&self.anchor_path) {
            Ok(d) => d,
            Err(_) => return true,
        };
        let anchor: Value = match serde_json::from_slice(&data) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let (Some(anchor_seq), Some(anchor_hash)) = (
            anchor.get("seq").and_then(Value::as_u64),
            anchor.get("hash").and_then(Value::as_str),
        ) else {
            return false;
        };
        if anchor_seq == 0 {
            return true;
        }
        if seq < anchor_seq {
            return false;
        }
        self.get_by_hash(anchor_hash)
            .map(|e| e.seq == anchor_seq)
            .unwrap_or(false)
    }

    // ------------------------------------------------------------- derived state

    /// Re-read the on-disk log if another process has appended since the last
    /// sync, so the gate's caches (topics, artifacts, beliefs, …) can't go
    /// stale when the CLI and the MCP write to the same Trunk. Reads
    /// (`events`, `head`) are already fresh; only the caches lag.
    fn sync_if_stale(&mut self) {
        let disk_head = self.head().map(|h| h.hash);
        if disk_head != self.synced_head {
            self.rebuild_state();
        }
    }

    fn rebuild_state(&mut self) {
        self.artifacts.clear();
        self.beliefs.clear();
        self.content_facts.clear();
        self.tracked.clear();
        self.topics.clear();
        self.edges.clear();
        self.approved_proposals.clear();
        self.declined_proposals.clear();
        self.approved_events.clear();
        self.artifact_superseded_by.clear();
        self.belief_superseded_by.clear();
        self.artifact_lineage.clear();
        self.belief_lineage.clear();
        self.scarred_events.clear();
        self.scarred_content.clear();
        self.scarred_keys.clear();
        self.scarred_seq.clear();
        self.preset = Preset::Suggestions.as_str();
        self.policy = effective_policy(Preset::Suggestions);
        self.policy_seq = 0;
        let events = self.events();
        let synced_head = events.last().map(|e| e.hash.clone());
        for event in events {
            self.apply(&event);
        }
        self.synced_head = synced_head;
    }

    fn apply(&mut self, event: &Event) {
        let payload = &event.payload;
        match event.event_type {
            EventType::ArtifactArrived => {
                let digest = payload["sha256"].as_str().unwrap_or("").to_string();
                self.artifacts
                    .entry(digest.clone())
                    .or_default()
                    .insert(event.hash.clone());
                if let Some(supersedes) = payload.get("supersedes").and_then(Value::as_str) {
                    self.artifact_superseded_by
                        .entry(supersedes.to_string())
                        .or_default()
                        .insert(event.hash.clone());
                    // Lineage is historical: this edge is never removed, so a
                    // withdrawn middle arrival cannot resurrect an ancestor.
                    self.artifact_lineage
                        .entry(supersedes.to_string())
                        .or_default()
                        .insert(digest);
                }
            }
            EventType::BeliefAdded => {
                let digest = payload["sha256"].as_str().unwrap_or("").to_string();
                self.beliefs
                    .entry(digest.clone())
                    .or_default()
                    .insert(event.hash.clone());
                if let Some(supersedes) = payload.get("supersedes").and_then(Value::as_str) {
                    self.belief_superseded_by
                        .entry(supersedes.to_string())
                        .or_default()
                        .insert(event.hash.clone());
                    self.belief_lineage
                        .entry(supersedes.to_string())
                        .or_default()
                        .insert(digest);
                }
            }
            EventType::FactAdded | EventType::FactReplaced => {
                let kind =
                    FactKind::from_str(payload.get("kind").and_then(Value::as_str).unwrap_or(""))
                        .expect("fact kind");
                let claim = payload["claim"].as_str().unwrap_or("");
                match kind {
                    FactKind::Value | FactKind::Choice => {
                        self.content_facts
                            .entry(claim_id(claim))
                            .or_default()
                            .insert(event.hash.clone());
                    }
                    FactKind::Track => {
                        self.tracked
                            .entry(claim.to_string())
                            .or_default()
                            .insert(event.hash.clone());
                    }
                    _ => {}
                }
            }
            EventType::TopicCreate => {
                let id = payload["id"].as_str().unwrap_or("").to_string();
                self.topics.insert(id);
            }
            EventType::Edge
                if payload.get("relation").and_then(Value::as_str)
                    == Some(EdgeRelation::Subtopic.as_str()) =>
            {
                let from = payload["from"].as_str().unwrap_or("").to_string();
                let to = payload["to"].as_str().unwrap_or("").to_string();
                self.edges.insert((from, to));
            }
            EventType::Withdraw => {
                let target = payload["target"].as_str().unwrap_or("").to_string();
                self.unapply(&target);
                if payload.get("reason").and_then(Value::as_str)
                    == Some(WithdrawReason::False.as_str())
                {
                    self.record_scar(&target, event.seq);
                }
            }
            EventType::Approval => {
                if let Some(p) = payload.get("proposal").and_then(Value::as_str) {
                    self.approved_proposals.insert(p.to_string());
                }
                if let Some(e) = payload.get("event").and_then(Value::as_str) {
                    self.approved_events.insert(e.to_string());
                }
            }
            EventType::ProposalDeclined => {
                if let Some(p) = payload.get("proposal").and_then(Value::as_str) {
                    self.declined_proposals.insert(p.to_string());
                }
            }
            EventType::PolicySet => {
                self.policy_seq = event.seq;
                self.adopt_policy(&event.author, payload);
            }
            _ => {}
        }
    }

    fn unapply(&mut self, target_hash: &str) {
        let Some(target) = self.get_by_hash(target_hash) else {
            return;
        };
        let payload = &target.payload;
        match target.event_type {
            EventType::ArtifactArrived => {
                let digest = payload["sha256"].as_str().unwrap_or("");
                Self::drop_entry(&mut self.artifacts, digest, &target.hash);
                if let Some(s) = payload.get("supersedes").and_then(Value::as_str) {
                    Self::drop_entry(&mut self.artifact_superseded_by, s, &target.hash);
                }
            }
            EventType::BeliefAdded => {
                let digest = payload["sha256"].as_str().unwrap_or("");
                Self::drop_entry(&mut self.beliefs, digest, &target.hash);
                if let Some(s) = payload.get("supersedes").and_then(Value::as_str) {
                    Self::drop_entry(&mut self.belief_superseded_by, s, &target.hash);
                }
            }
            EventType::FactAdded | EventType::FactReplaced => {
                let kind =
                    FactKind::from_str(payload.get("kind").and_then(Value::as_str).unwrap_or(""))
                        .expect("fact kind");
                let claim = payload["claim"].as_str().unwrap_or("");
                match kind {
                    FactKind::Value | FactKind::Choice => {
                        Self::drop_entry(&mut self.content_facts, &claim_id(claim), &target.hash);
                    }
                    FactKind::Track => {
                        Self::drop_entry(&mut self.tracked, claim, &target.hash);
                    }
                    _ => {}
                }
            }
            EventType::TopicCreate => {
                let id = payload["id"].as_str().unwrap_or("").to_string();
                self.topics.remove(&id);
            }
            EventType::Edge
                if payload.get("relation").and_then(Value::as_str)
                    == Some(EdgeRelation::Subtopic.as_str()) =>
            {
                let from = payload["from"].as_str().unwrap_or("").to_string();
                let to = payload["to"].as_str().unwrap_or("").to_string();
                self.edges.remove(&(from, to));
            }
            _ => {}
        }
    }

    fn drop_entry(ledger: &mut Ledger, key: &str, event_hash: &str) {
        if let Some(entries) = ledger.get_mut(key) {
            entries.remove(event_hash);
            if entries.is_empty() {
                ledger.remove(key);
            }
        }
    }

    // -------------------------------------------------------------------- reads

    pub fn verify(&self) -> bool {
        let mut prev_hash = String::new();
        let mut last_seq: u64 = 0;
        let mut last_hash = String::new();
        let mut stmt = self.conn.prepare(SELECT).expect("prepare select");
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .expect("query");
        for (expected_seq, row) in (1_u64..).zip(rows) {
            let (seq, type_, payload_text, author, stored_prev, stored_hash) = row.expect("row");
            let seq = seq as u64;
            if seq != expected_seq || stored_prev != prev_hash {
                return false;
            }
            let Ok(payload) = serde_json::from_str::<Value>(&payload_text) else {
                return false;
            };
            if chaining_hash(seq, &type_, &payload, &stored_prev, &author) != stored_hash {
                return false;
            }
            prev_hash = stored_hash.clone();
            last_seq = seq;
            last_hash = stored_hash;
        }
        self.anchor_ok(last_seq, &last_hash)
    }

    pub fn events(&self) -> Vec<Event> {
        let mut stmt = self.conn.prepare(SELECT).expect("prepare select");
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .expect("query");
        rows.filter_map(Result::ok).map(Self::to_event).collect()
    }

    pub fn withdrawn(&self) -> HashSet<String> {
        self.events()
            .into_iter()
            .filter(|e| e.event_type == EventType::Withdraw)
            .filter_map(|e| {
                e.payload
                    .get("target")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    pub fn head(&self) -> Option<Event> {
        self.conn
            .query_row(&format!("{SELECT} ORDER BY seq DESC LIMIT 1"), [], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .ok()
            .map(Self::to_event)
    }

    pub fn cas(&self) -> &Cas {
        &self.cas
    }

    pub fn get_by_hash(&self, event_hash: &str) -> Option<Event> {
        self.conn
            .query_row(
                &format!("{SELECT} WHERE hash = ?1"),
                params![event_hash],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .ok()
            .map(Self::to_event)
    }

    pub fn event_at(&self, seq: u64) -> Option<Event> {
        self.conn
            .query_row(
                &format!("{SELECT} WHERE seq = ?1"),
                params![seq as i64],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .ok()
            .map(Self::to_event)
    }

    pub fn policy_preset(&mut self) -> &'static str {
        self.refresh_policy();
        self.preset
    }

    pub fn may_write(&mut self, author: &str, type_: &str, relation: Option<&str>) -> bool {
        self.refresh_policy();
        policy_decision(&self.policy, author, type_, relation) == Some("allow")
    }

    fn to_event(row: (i64, String, String, String, String, String, String)) -> Event {
        let (seq, type_, payload_text, author, prev_hash, hash, created_at) = row;
        Event {
            seq: seq as u64,
            event_type: EventType::from_str(&type_).expect("stored type"),
            payload: serde_json::from_str(&payload_text).expect("stored payload parses"),
            author,
            prev_hash,
            hash,
            created_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_write_enforces_stateless_shape_rules() {
        let non_object = validate_write(&json!("not an object"), "human").unwrap_err();
        assert_eq!(non_object.reason, RejectReason::InvalidPayload);
        assert_eq!(non_object.detail.as_deref(), Some("event must be a dict"));

        let missing_type = validate_write(&json!({"payload": {}}), "human").unwrap_err();
        assert_eq!(missing_type.reason, RejectReason::UnknownType);
        assert_eq!(
            missing_type.detail.as_deref(),
            Some("unknown event type: None")
        );

        let empty_author = validate_write(
            &json!({"type": "topic-create", "payload": {"id": "work"}}),
            "",
        )
        .unwrap_err();
        assert_eq!(empty_author.reason, RejectReason::MissingAuthor);

        let bad_payload =
            validate_write(&json!({"type": "topic-create", "payload": []}), "human").unwrap_err();
        assert_eq!(bad_payload.reason, RejectReason::InvalidPayload);
        assert_eq!(
            bad_payload.detail.as_deref(),
            Some("payload must be a dict")
        );
    }

    #[test]
    fn validate_write_accepts_and_normalizes_a_valid_event() {
        let (event_type, payload) = validate_write(
            &json!({"type": "topic-create", "payload": {"id": "work"}}),
            "human",
        )
        .expect("valid event passes the stateless gate");
        assert_eq!(event_type, EventType::TopicCreate);
        assert_eq!(payload, json!({"id": "work"}));
    }

    #[test]
    fn authorize_checks_policy_and_the_system_channel_without_store_state() {
        let policy = effective_policy(Preset::Suggestions);
        let payload = json!({"id": "work"});
        assert!(authorize(&policy, "human", EventType::TopicCreate, &payload).is_ok());

        let system = authorize(&policy, "system", EventType::TopicCreate, &payload).unwrap_err();
        assert_eq!(system.reason, RejectReason::Forbidden);
        assert_eq!(
            system.detail.as_deref(),
            Some("actor 'system' may only write artifact-arrived")
        );

        let agent = authorize(&policy, "agent", EventType::ArtifactArrived, &payload).unwrap_err();
        assert_eq!(agent.reason, RejectReason::ApprovalRequired);
    }

    #[test]
    fn chained_event_links_to_head_and_hashes_the_canonical_envelope() {
        let payload = json!({"id": "work"});
        let first = chained_event(
            None,
            EventType::TopicCreate,
            &payload,
            "human",
            "2026-01-01 00:00:00".to_string(),
        );
        assert_eq!(first.seq, 1);
        assert_eq!(first.prev_hash, "");
        assert_eq!(first.created_at, "2026-01-01 00:00:00");
        assert_eq!(
            first.hash,
            sha256_hex(&chaining_bytes(1, "topic-create", &payload, "", "human"))
        );

        let second = chained_event(
            Some(&first),
            EventType::TopicCreate,
            &payload,
            "human",
            "2026-01-01 00:00:01".to_string(),
        );
        assert_eq!(second.seq, 2);
        assert_eq!(second.prev_hash, first.hash);
        assert_eq!(
            second.hash,
            chaining_hash(2, "topic-create", &payload, &first.hash, "human")
        );
        assert_ne!(second.hash, first.hash);
        assert_ne!(
            second.hash,
            chaining_hash(2, "topic-create", &payload, "", "human")
        );
        assert_eq!(next_link(None), (1, String::new()));
        assert_eq!(next_link(Some(&first)), (2, first.hash.clone()));
    }
}
