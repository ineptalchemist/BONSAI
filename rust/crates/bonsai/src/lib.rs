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
use bonsai_projection::fold::{fold, Fold};
use bonsai_projection::schema::{
    effective_schema as effective_schema_proj, schema_filings as schema_filings_proj,
    schema_for as schema_for_proj, store_schema as store_schema_proj,
};
use bonsai_retrieval::recall::{recall as recall_records, Rated};
use bonsai_retrieval::search::{search as search_records, Hit};
use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::EventType;
use bonsai_substrate::log::Log;
use serde_json::Value;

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
        let root = root.as_ref();
        Contract::new(root.join("log.db"), Cas::local(root.join("cas")))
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
pub use bonsai_substrate::log::AppendResult;
pub use bonsai_substrate::trunk::{default_config_path, TrunkRegistry};

pub mod cli;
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
