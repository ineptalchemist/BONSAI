//! Generated-history property tests for the write gate and the fold.
//!
//! Every case applies a short generated history to a fresh temporary store
//! (`Cas::local` + `Log::new`) authored by `"human"`, and pins four contracts:
//! chain/refusal accounting, gate-vs-fold artifact currency, live-lineage
//! acyclicity, and fold determinism across prefixes, checkpoints and reopen.
//! Deterministic templates additionally pin the contested lineage states
//! (same-URI fork, withdrawn middle arrival, reciprocal supersedes, historical
//! cite escape hatch) and checkpoint negative verification.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use bonsai_projection::checkpoint::{load_checkpoint, save_checkpoint, verify_checkpoint};
use bonsai_projection::fold::{fold, fold_events, membership_key, Fold};
use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::{EventType, FactKind, LinkRelation, RejectReason};
use bonsai_substrate::identity::claim_id;
use bonsai_substrate::log::{AppendResult, Event, Log};
use proptest::prelude::*;
use serde_json::{json, Value};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// A 64-hex digest / event hash that is never present in the store.
const MISSING: &str = "0000000000000000000000000000000000000000000000000000000000000000";

const TOPICS: [&str; 3] = ["t0", "t1", "t2"];
const ARTIFACT_BODIES: [&str; 3] = [
    "artifact alpha: first note body",
    "artifact beta: second note body",
    "artifact gamma: replacement decision body",
];
const BELIEF_BODIES: [&str; 3] = [
    "the moon is made of cheese",
    "of cheese the moon is made",
    "another distinct claim about storage",
];
const URIS: [Option<&str>; 4] = [
    Some("vault/a.md"),
    Some("vault/b.md"),
    None,
    Some("vault/a.md"),
];
const VALUE_CLAIMS: [&str; 3] = ["gen.value.a", "gen.value.b", "gen.value.a"];
const CHOICE_CLAIMS: [&str; 2] = ["gen.choice.a", "gen.choice.b"];
const NAME_CLAIMS: [&str; 2] = ["alias-zero", "alias-one"];
const TRACK_URIS: [&str; 2] = ["vault/a.md", "vault/b.md"];

#[derive(Debug, Clone)]
enum Op {
    TopicCreate {
        topic: u8,
        name: u8,
    },
    ArtifactArrive {
        blob: u8,
        kind: u8,
        uri: u8,
        supersedes: u8,
        supersedes_mode: u8,
    },
    BeliefAdd {
        blob: u8,
        supersedes: u8,
        supersedes_mode: u8,
        rescinds: u8,
        rescinds_mode: u8,
    },
    FactAdd {
        kind: u8,
        claim: u8,
        value: u8,
        cite_target: u8,
        cite_mode: u8,
        replaced: bool,
    },
    Link {
        claim_kind: u8,
        claim_idx: u8,
        target_kind: u8,
        target_idx: u8,
        relation: u8,
        historical: u8,
        span_mode: u8,
    },
    Edge {
        from: u8,
        to: u8,
        relation: u8,
    },
    Withdraw {
        category: u8,
        idx: u8,
        reason: u8,
        missing: bool,
        with_reason_text: bool,
    },
    Sensitivity {
        target_kind: u8,
        idx: u8,
        level: u8,
    },
    Invalid {
        variant: u8,
    },
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u8..4, 0u8..4).prop_map(|(topic, name)| Op::TopicCreate { topic, name }),
        (0u8..4, 0u8..4, 0u8..4, 0u8..8, 0u8..3).prop_map(
            |(blob, kind, uri, supersedes, supersedes_mode)| Op::ArtifactArrive {
                blob,
                kind,
                uri,
                supersedes,
                supersedes_mode,
            }
        ),
        (0u8..4, 0u8..8, 0u8..3, 0u8..8, 0u8..3).prop_map(
            |(blob, supersedes, supersedes_mode, rescinds, rescinds_mode)| Op::BeliefAdd {
                blob,
                supersedes,
                supersedes_mode,
                rescinds,
                rescinds_mode,
            }
        ),
        (0u8..5, 0u8..4, 0u8..8, 0u8..8, 0u8..7, prop::bool::ANY).prop_map(
            |(kind, claim, value, cite_target, cite_mode, replaced)| Op::FactAdd {
                kind,
                claim,
                value,
                cite_target,
                cite_mode,
                replaced,
            }
        ),
        (0u8..3, 0u8..8, 0u8..3, 0u8..8, 0u8..2, 0u8..3, 0u8..3).prop_map(
            |(claim_kind, claim_idx, target_kind, target_idx, relation, historical, span_mode)| {
                Op::Link {
                    claim_kind,
                    claim_idx,
                    target_kind,
                    target_idx,
                    relation,
                    historical,
                    span_mode,
                }
            }
        ),
        (0u8..4, 0u8..4, 0u8..2).prop_map(|(from, to, relation)| Op::Edge { from, to, relation }),
        (0u8..6, 0u8..8, 0u8..2, prop::bool::ANY, prop::bool::ANY).prop_map(
            |(category, idx, reason, missing, with_reason_text)| Op::Withdraw {
                category,
                idx,
                reason,
                missing,
                with_reason_text,
            }
        ),
        (0u8..3, 0u8..8, 0u8..4).prop_map(|(target_kind, idx, level)| Op::Sensitivity {
            target_kind,
            idx,
            level
        }),
        (0u8..13).prop_map(|variant| Op::Invalid { variant }),
    ]
}

fn history(min: usize, max: usize) -> impl Strategy<Value = Vec<Op>> {
    prop::collection::vec(op_strategy(), min..=max)
}

fn property_config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(32);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Checks {
    accounting: bool,
    currency: bool,
    lineage_acyclic: bool,
    determinism: bool,
}

struct TempStore {
    path: PathBuf,
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fresh_store(tag: &str) -> (TempStore, Log, Cas) {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "bonsai-history-props-{}-{tag}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("create temp store");
    let cas = Cas::local(path.join("cas"));
    let log = Log::new(path.join("log.db"), cas.clone());
    (TempStore { path }, log, cas)
}

fn put_pool(cas: &Cas, bodies: &[&str]) -> Vec<(String, usize)> {
    bodies
        .iter()
        .map(|body| (cas.put(body.as_bytes()), body.len()))
        .collect()
}

fn accept_or_panic(log: &mut Log, event: &Value, what: &str) {
    match log.append(event, "human") {
        AppendResult::Accept(_) => {}
        AppendResult::Reject(rejected) => {
            panic!(
                "seed step {what} was rejected: {:?} {:?}",
                rejected.reason, rejected.detail
            )
        }
    }
}

fn append_accept(log: &mut Log, event: &Value, what: &str) -> String {
    match log.append(event, "human") {
        AppendResult::Accept(accepted) => accepted.event.hash,
        AppendResult::Reject(rejected) => panic!(
            "expected {what} to be accepted, rejected: {:?} {:?}",
            rejected.reason, rejected.detail
        ),
    }
}

fn append_reject(log: &mut Log, event: &Value, expected: RejectReason, what: &str) {
    let before_len = log.events().len();
    let planned = log
        .preflight(event, "human")
        .unwrap_or_else(|| panic!("preflight accepted {what}, expected {expected:?}"));
    assert_eq!(
        planned.reason, expected,
        "preflight reject reason for {what}"
    );
    match log.append(event, "human") {
        AppendResult::Reject(rejected) => {
            assert_eq!(rejected.reason, expected, "append reject reason for {what}");
            let events = log.events();
            assert_eq!(
                events.len(),
                before_len + 1,
                "refusal did not add exactly one event for {what}"
            );
            let last = events.last().expect("a refusal records rejected-claim");
            assert_eq!(
                last.event_type,
                EventType::RejectedClaim,
                "refusal event type for {what}"
            );
            assert_eq!(
                last.payload.get("reason").and_then(Value::as_str),
                Some(expected.as_str()),
                "refusal payload reason for {what}"
            );
            assert_eq!(
                rejected.proposal.as_deref(),
                Some(last.hash.as_str()),
                "refusal proposal must equal the rejected-claim hash for {what}"
            );
            assert!(log.verify(), "log.verify() failed after refusal for {what}");
        }
        AppendResult::Accept(accepted) => panic!(
            "append accepted {what} as {}, expected {expected:?}",
            accepted.event.hash
        ),
    }
}

fn arrive_with(
    log: &mut Log,
    cas: &Cas,
    body: &str,
    uri: Option<&str>,
    supersedes: Option<&str>,
) -> (String, String) {
    let digest = cas.put(body.as_bytes());
    let mut payload = json!({"sha256": digest, "size": body.len(), "kind": "note"});
    if let Some(uri) = uri {
        payload["source_uri"] = json!(uri);
    }
    if let Some(supersedes) = supersedes {
        payload["supersedes"] = json!(supersedes);
    }
    let event_hash = append_accept(
        log,
        &json!({"type": "artifact-arrived", "payload": payload}),
        "artifact arrival",
    );
    (digest, event_hash)
}

fn add_belief(log: &mut Log, cas: &Cas, body: &str) -> String {
    let digest = cas.put(body.as_bytes());
    append_accept(
        log,
        &json!({"type": "belief-added", "payload": {"sha256": digest}}),
        "belief arrival",
    );
    digest
}

fn link_event(
    claim: &str,
    target: &str,
    len: usize,
    relation: LinkRelation,
    historical: Option<bool>,
    reason_text: Option<&str>,
) -> Value {
    let mut payload = json!({
        "claim": claim,
        "target": {"hash": target, "offset": 0, "length": len},
        "relation": relation.as_str(),
    });
    if let Some(historical) = historical {
        payload["historical"] = json!(historical);
    }
    if let Some(reason_text) = reason_text {
        payload["reasonText"] = json!(reason_text);
    }
    json!({"type": "link", "payload": payload})
}

fn assert_fold_gate_agree(log: &mut Log, cas: &Cas, folded: &Fold, claim: &str, label: &str) {
    let mut digests: Vec<&String> = folded.artifacts.keys().collect();
    digests.sort();
    assert!(
        !digests.is_empty(),
        "gate/fold currency check at {label} has no artifacts to probe"
    );
    for digest in digests {
        let len = cas
            .get(digest)
            .expect("a live artifact blob is in the CAS")
            .len();
        let event = link_event(claim, digest, len, LinkRelation::Supports, None, None);
        let gate_ok = log.preflight(&event, "human").is_none();
        assert_eq!(
            gate_ok, folded.artifacts[digest].current,
            "gate/fold currency disagreement at {label} for artifact {digest}"
        );
    }
}

#[derive(Debug, Clone)]
enum AcceptEffect {
    None,
    Artifact {
        digest: String,
    },
    Belief {
        digest: String,
    },
    Fact {
        claim_id: String,
        is_content: bool,
    },
    Withdraw {
        target: String,
        reason_false: bool,
        target_is_belief: bool,
    },
    Other,
}

struct Ctx {
    cas: Cas,
    artifact_blobs: Vec<(String, usize)>,
    belief_blobs: Vec<(String, usize)>,
    empty_digest: String,
    known_artifacts: Vec<String>,
    known_beliefs: Vec<String>,
    content_fact_claims: Vec<String>,
    artifact_events: Vec<String>,
    belief_events: Vec<String>,
    fact_events: Vec<String>,
    other_events: Vec<String>,
    withdraw_events: Vec<String>,
    refused_events: Vec<String>,
    scarred_belief_events: Vec<String>,
}

fn pick(pool: &[String], idx: u8, missing_ok: bool) -> Option<&str> {
    if pool.is_empty() {
        return None;
    }
    if missing_ok {
        let i = idx as usize % (pool.len() + 1);
        if i == pool.len() {
            return None;
        }
        Some(pool[i].as_str())
    } else {
        Some(pool[idx as usize % pool.len()].as_str())
    }
}

fn edge_topic(idx: u8) -> &'static str {
    match idx % 4 {
        0 => TOPICS[0],
        1 => TOPICS[1],
        2 => TOPICS[2],
        _ => "ghost-topic",
    }
}

impl Ctx {
    fn cite_pointer(&self, target: u8, mode: u8) -> Value {
        let digest = match mode % 4 {
            0 => pick(&self.known_artifacts, target, false)
                .unwrap_or(MISSING)
                .to_string(),
            1 => self.artifact_blobs[target as usize % self.artifact_blobs.len()]
                .0
                .clone(),
            2 => MISSING.to_string(),
            _ => pick(&self.known_artifacts, target, false)
                .unwrap_or(MISSING)
                .to_string(),
        };
        let len = self.cas.get(&digest).map(|bytes| bytes.len()).unwrap_or(0);
        let (offset, length) = if mode % 4 == 3 {
            (0usize, len + 5)
        } else {
            (0usize, len)
        };
        json!({"hash": digest, "offset": offset, "length": length})
    }

    fn add_cites(&self, payload: &mut Value, mode: u8, target: u8) {
        match mode % 7 {
            0 => {}
            1 => payload["cites"] = json!([self.cite_pointer(target, 0)]),
            2 => payload["cites"] = json!([self.cite_pointer(target, 1)]),
            3 => payload["cites"] = json!([self.cite_pointer(target, 2)]),
            4 => payload["cites"] = json!([self.cite_pointer(target, 3)]),
            5 => payload["cites"] = json!([]),
            _ => {
                payload["cites"] =
                    json!([self.cite_pointer(target, 0), self.cite_pointer(target, 1)])
            }
        }
    }

    fn plan(&self, op: &Op) -> (Value, AcceptEffect) {
        match op {
            Op::TopicCreate { topic, name } => {
                let id = TOPICS[*topic as usize % TOPICS.len()];
                let mut payload = json!({"id": id});
                match name % 3 {
                    1 => payload["name"] = json!(format!("Topic {id}")),
                    2 => payload["name"] = json!(id),
                    _ => {}
                }
                (
                    json!({"type": "topic-create", "payload": payload}),
                    AcceptEffect::Other,
                )
            }
            Op::ArtifactArrive {
                blob,
                kind,
                uri,
                supersedes,
                supersedes_mode,
            } => {
                let (digest, len) =
                    &self.artifact_blobs[*blob as usize % self.artifact_blobs.len()];
                let digest = digest.clone();
                let len = *len;
                let kind_name = ["note", "source", "decision", "schema"][*kind as usize % 4];
                let mut payload = json!({"sha256": digest, "size": len, "kind": kind_name});
                if let Some(uri) = URIS[*uri as usize % URIS.len()] {
                    payload["source_uri"] = json!(uri);
                }
                match supersedes_mode % 3 {
                    1 => {
                        let sup = pick(&self.known_artifacts, *supersedes, true).unwrap_or(MISSING);
                        payload["supersedes"] = json!(sup);
                    }
                    2 => payload["supersedes"] = json!(digest),
                    _ => {}
                }
                (
                    json!({"type": "artifact-arrived", "payload": payload}),
                    AcceptEffect::Artifact { digest },
                )
            }
            Op::BeliefAdd {
                blob,
                supersedes,
                supersedes_mode,
                rescinds,
                rescinds_mode,
            } => {
                let (digest, _) = &self.belief_blobs[*blob as usize % self.belief_blobs.len()];
                let digest = digest.clone();
                let mut payload = json!({"sha256": digest});
                match supersedes_mode % 3 {
                    1 => {
                        let sup = pick(&self.known_beliefs, *supersedes, true).unwrap_or(MISSING);
                        payload["supersedes"] = json!(sup);
                    }
                    2 => payload["supersedes"] = json!(digest),
                    _ => {}
                }
                match rescinds_mode % 3 {
                    1 => {
                        let target =
                            pick(&self.scarred_belief_events, *rescinds, true).unwrap_or(MISSING);
                        payload["rescinds"] = json!(target);
                    }
                    2 => {
                        let target = pick(&self.belief_events, *rescinds, true).unwrap_or(MISSING);
                        payload["rescinds"] = json!(target);
                    }
                    _ => {}
                }
                (
                    json!({"type": "belief-added", "payload": payload}),
                    AcceptEffect::Belief { digest },
                )
            }
            Op::FactAdd {
                kind,
                claim,
                value,
                cite_target,
                cite_mode,
                replaced,
            } => {
                let event_type = if *replaced {
                    "fact-replaced"
                } else {
                    "fact-added"
                };
                let (payload, effect) = match kind % 5 {
                    0 => {
                        let claim_text = VALUE_CLAIMS[*claim as usize % VALUE_CLAIMS.len()];
                        let mut payload = json!({
                            "kind": "value",
                            "claim": claim_text,
                            "value": (*value as i64) % 7,
                        });
                        self.add_cites(&mut payload, *cite_mode, *cite_target);
                        (
                            payload,
                            AcceptEffect::Fact {
                                claim_id: claim_id(claim_text),
                                is_content: true,
                            },
                        )
                    }
                    1 => {
                        let claim_text = CHOICE_CLAIMS[*claim as usize % CHOICE_CLAIMS.len()];
                        let mut payload = json!({
                            "kind": "choice",
                            "claim": claim_text,
                            "value": (*value as i64) % 5,
                            "reasonText": "chosen for the test history",
                        });
                        self.add_cites(&mut payload, *cite_mode, *cite_target);
                        (
                            payload,
                            AcceptEffect::Fact {
                                claim_id: claim_id(claim_text),
                                is_content: true,
                            },
                        )
                    }
                    2 => {
                        let topic = TOPICS[*claim as usize % TOPICS.len()];
                        let item = pick(&self.known_artifacts, *cite_target, false)
                            .unwrap_or("item-0")
                            .to_string();
                        let key = membership_key(topic, &item);
                        let payload = json!({"kind": "membership", "claim": key, "value": item});
                        (
                            payload,
                            AcceptEffect::Fact {
                                claim_id: claim_id(&key),
                                is_content: false,
                            },
                        )
                    }
                    3 => {
                        let claim_text = NAME_CLAIMS[*claim as usize % NAME_CLAIMS.len()];
                        let target = TOPICS[*cite_target as usize % TOPICS.len()];
                        let payload = json!({"kind": "name", "claim": claim_text, "value": target});
                        (
                            payload,
                            AcceptEffect::Fact {
                                claim_id: claim_id(claim_text),
                                is_content: false,
                            },
                        )
                    }
                    _ => {
                        let uri = TRACK_URIS[*claim as usize % TRACK_URIS.len()];
                        let payload = json!({"kind": "track", "claim": uri, "value": true});
                        (
                            payload,
                            AcceptEffect::Fact {
                                claim_id: claim_id(uri),
                                is_content: false,
                            },
                        )
                    }
                };
                (json!({"type": event_type, "payload": payload}), effect)
            }
            Op::Link {
                claim_kind,
                claim_idx,
                target_kind,
                target_idx,
                relation,
                historical,
                span_mode,
            } => {
                let claim = if claim_kind % 2 == 0 {
                    pick(&self.known_beliefs, *claim_idx, true)
                        .unwrap_or(MISSING)
                        .to_string()
                } else {
                    pick(&self.content_fact_claims, *claim_idx, true)
                        .unwrap_or(MISSING)
                        .to_string()
                };
                let target_hash = match target_kind % 3 {
                    0 | 2 => pick(&self.known_artifacts, *target_idx, true)
                        .unwrap_or(MISSING)
                        .to_string(),
                    _ => pick(&self.known_beliefs, *target_idx, true)
                        .unwrap_or(MISSING)
                        .to_string(),
                };
                let len = self
                    .cas
                    .get(&target_hash)
                    .map(|bytes| bytes.len())
                    .unwrap_or(0);
                let (offset, length) = match span_mode % 3 {
                    0 => (0usize, len),
                    1 => (0usize, usize::from(len > 0)),
                    _ => (0usize, len + 5),
                };
                let relation_name = if relation % 2 == 0 {
                    "supports"
                } else {
                    "contradicts"
                };
                let mut payload = json!({
                    "claim": claim,
                    "target": {"hash": target_hash, "offset": offset, "length": length},
                    "relation": relation_name,
                });
                match historical % 3 {
                    1 => {
                        payload["historical"] = json!(true);
                        payload["reasonText"] = json!("citing an earlier version");
                    }
                    2 => {
                        payload["historical"] = json!(true);
                        payload["reasonText"] = json!("");
                    }
                    _ => {}
                }
                (
                    json!({"type": "link", "payload": payload}),
                    AcceptEffect::Other,
                )
            }
            Op::Edge { from, to, relation } => {
                let relation_name = if relation % 2 == 0 {
                    "subtopic"
                } else {
                    "see-also"
                };
                let payload = json!({
                    "from": edge_topic(*from),
                    "to": edge_topic(*to),
                    "relation": relation_name,
                });
                (
                    json!({"type": "edge", "payload": payload}),
                    AcceptEffect::Other,
                )
            }
            Op::Withdraw {
                category,
                idx,
                reason,
                missing,
                with_reason_text,
            } => {
                let cat = category % 6;
                let pool: &[String] = match cat {
                    0 => &self.artifact_events,
                    1 => &self.belief_events,
                    2 => &self.fact_events,
                    3 => &self.other_events,
                    4 => &self.refused_events,
                    _ => &self.withdraw_events,
                };
                let target = if *missing {
                    MISSING.to_string()
                } else {
                    pick(pool, *idx, true).unwrap_or(MISSING).to_string()
                };
                let reason_name = if reason % 2 == 0 { "replaced" } else { "false" };
                let mut payload = json!({"target": target, "reason": reason_name});
                if *with_reason_text {
                    payload["reasonText"] = json!("why this withdrawal");
                }
                let effect = AcceptEffect::Withdraw {
                    target: target.clone(),
                    reason_false: reason % 2 == 1,
                    target_is_belief: cat == 1,
                };
                (json!({"type": "withdraw", "payload": payload}), effect)
            }
            Op::Sensitivity {
                target_kind,
                idx,
                level,
            } => {
                let digest = match target_kind % 3 {
                    0 => pick(&self.known_artifacts, *idx, true)
                        .unwrap_or(MISSING)
                        .to_string(),
                    1 => pick(&self.known_beliefs, *idx, true)
                        .unwrap_or(MISSING)
                        .to_string(),
                    _ => MISSING.to_string(),
                };
                let level_name = ["private", "public", "secret", ""][*level as usize % 4];
                let payload = json!({"target": digest, "level": level_name});
                (
                    json!({"type": "sensitivity-mark", "payload": payload}),
                    AcceptEffect::Other,
                )
            }
            Op::Invalid { variant } => {
                let event = match variant % 13 {
                    0 => json!({"type": "no-such-type", "payload": {}}),
                    1 => json!({"type": "artifact-arrived", "payload": {"sha256": "not-a-digest"}}),
                    2 => json!({
                        "type": "artifact-arrived",
                        "payload": {"sha256": MISSING, "size": 0, "kind": "note"}
                    }),
                    3 => json!({"type": "belief-added", "payload": {"sha256": MISSING}}),
                    4 => json!({
                        "type": "artifact-arrived",
                        "payload": {"sha256": self.empty_digest, "size": 0, "kind": "note"}
                    }),
                    5 => json!({
                        "type": "fact-added",
                        "payload": {"kind": "value", "claim": "invalid.value", "value": 1}
                    }),
                    6 => json!({
                        "type": "fact-added",
                        "payload": {
                            "kind": "choice",
                            "claim": "invalid.choice",
                            "value": 1,
                            "reasonText": "   "
                        }
                    }),
                    7 => json!({
                        "type": "fact-added",
                        "payload": {"kind": "decision", "claim": "invalid.decision", "value": 1}
                    }),
                    8 => json!({
                        "type": "withdraw",
                        "payload": {"target": MISSING, "reason": "replaced"}
                    }),
                    9 => json!({
                        "type": "edge",
                        "payload": {"from": "ghost-topic", "to": TOPICS[0], "relation": "subtopic"}
                    }),
                    10 => json!({
                        "type": "topic-create",
                        "payload": {"id": "t1", "name": "t1"}
                    }),
                    11 => json!({
                        "type": "link",
                        "payload": {
                            "claim": MISSING,
                            "target": {"hash": MISSING, "offset": 0, "length": 0},
                            "relation": "supports"
                        }
                    }),
                    _ => json!({"type": "topic-create", "payload": []}),
                };
                (event, AcceptEffect::None)
            }
        }
    }
}

fn record_accept(ctx: &mut Ctx, effect: &AcceptEffect, event_hash: &str) {
    match effect {
        AcceptEffect::None => {}
        AcceptEffect::Artifact { digest } => {
            ctx.known_artifacts.push(digest.clone());
            ctx.artifact_events.push(event_hash.to_string());
        }
        AcceptEffect::Belief { digest } => {
            ctx.known_beliefs.push(digest.clone());
            ctx.belief_events.push(event_hash.to_string());
        }
        AcceptEffect::Fact {
            claim_id,
            is_content,
        } => {
            ctx.fact_events.push(event_hash.to_string());
            if *is_content {
                ctx.content_fact_claims.push(claim_id.clone());
            }
        }
        AcceptEffect::Withdraw {
            target,
            reason_false,
            target_is_belief,
        } => {
            ctx.withdraw_events.push(event_hash.to_string());
            if *reason_false && *target_is_belief {
                ctx.scarred_belief_events.push(target.clone());
            }
        }
        AcceptEffect::Other => ctx.other_events.push(event_hash.to_string()),
    }
}

fn active_claim(folded: &Fold) -> Option<String> {
    let mut beliefs: Vec<&String> = folded.beliefs.keys().collect();
    beliefs.sort();
    if let Some(digest) = beliefs.first() {
        return Some((*digest).clone());
    }
    let mut facts: Vec<&String> = folded
        .facts
        .iter()
        .filter(|((kind, _), _)| matches!(kind, FactKind::Value | FactKind::Choice))
        .map(|((_, cid), _)| cid)
        .collect();
    facts.sort();
    facts.first().map(|cid| (*cid).clone())
}

fn supports_link(claim: &str, digest: &str, len: usize) -> Value {
    json!({
        "type": "link",
        "payload": {
            "claim": claim,
            "target": {"hash": digest, "offset": 0, "length": len},
            "relation": "supports",
        }
    })
}

fn check_currency(log: &mut Log, ctx: &Ctx, folded: &Fold, label: &str) {
    // Non-vacuity guard: the seed history always leaves at least one belief or
    // content fact and one artifact, so a silent skip would hide a generator bug.
    let claim = active_claim(folded)
        .unwrap_or_else(|| panic!("currency check at {label} has no active claim to probe with"));
    let mut digests: Vec<&String> = folded.artifacts.keys().collect();
    digests.sort();
    assert!(
        !digests.is_empty(),
        "currency check at {label} has no artifacts to probe"
    );
    for digest in digests {
        let len = ctx
            .cas
            .get(digest)
            .expect("a live artifact blob is in the CAS")
            .len();
        let event = supports_link(&claim, digest, len);
        let gate_ok = log.preflight(&event, "human").is_none();
        assert_eq!(
            gate_ok, folded.artifacts[digest].current,
            "gate/fold currency disagreement at {label} for artifact {digest} via claim {claim}"
        );
    }
}

fn assert_live_lineage_acyclic(folded: &Fold, label: &str) {
    let live: HashSet<&str> = folded.artifacts.keys().map(String::as_str).collect();
    let mut state: HashMap<&str, u8> = HashMap::new();
    for start in &live {
        if state.get(*start).copied().unwrap_or(0) != 0 {
            continue;
        }
        state.insert(*start, 1);
        let mut stack: Vec<(&str, usize)> = vec![(*start, 0)];
        while let Some((node, next_idx)) = stack.pop() {
            let successors: Vec<&str> = folded
                .lineage
                .get(node)
                .map(|succs| {
                    succs
                        .iter()
                        .map(String::as_str)
                        .filter(|succ| live.contains(succ))
                        .collect()
                })
                .unwrap_or_default();
            if next_idx < successors.len() {
                stack.push((node, next_idx + 1));
                let next = successors[next_idx];
                match state.get(next).copied().unwrap_or(0) {
                    1 => panic!("live artifact lineage cycle at {label}: {node} -> {next}"),
                    0 => {
                        state.insert(next, 1);
                        stack.push((next, 0));
                    }
                    _ => {}
                }
            } else {
                state.insert(node, 2);
            }
        }
    }
}

fn assert_seq_contiguous(events: &[Event], label: &str) {
    for (index, event) in events.iter().enumerate() {
        assert_eq!(
            event.seq,
            index as u64 + 1,
            "non-contiguous event seq at index {index} for {label}"
        );
    }
}

fn apply_step(
    log: &mut Log,
    ctx: &mut Ctx,
    event: &Value,
    effect: AcceptEffect,
    checks: Checks,
    label: &str,
) {
    let before_len = if checks.accounting {
        Some(log.events().len())
    } else {
        None
    };
    let before_head = if checks.accounting {
        Some(log.head().map(|head| head.hash))
    } else {
        None
    };
    let pre = log.preflight(event, "human");
    if checks.accounting {
        assert_eq!(
            Some(log.events().len()),
            before_len,
            "preflight changed events().len() for {label}"
        );
        assert_eq!(
            Some(log.head().map(|head| head.hash)),
            before_head,
            "preflight changed head() for {label}"
        );
    }
    let fold_before = if checks.accounting && pre.is_some() {
        Some(fold(log, None))
    } else {
        None
    };
    let accepted_hash = match (&pre, log.append(event, "human")) {
        (None, AppendResult::Accept(accepted)) => {
            if checks.accounting {
                let events_after = log.events();
                assert_eq!(
                    events_after.len(),
                    before_len.expect("accounting captured length") + 1,
                    "accept did not add exactly one event for {label}"
                );
                assert_seq_contiguous(&events_after, label);
                assert!(log.verify(), "log.verify() failed after accept for {label}");
                let last = events_after.last().expect("accepted log is non-empty");
                assert_eq!(
                    accepted.event.to_golden(),
                    last.to_golden(),
                    "accepted event is not the last event for {label}"
                );
                let head = log.head().expect("accepted log has a head");
                assert_eq!(last.hash, head.hash, "head hash mismatch for {label}");
                assert_eq!(last.seq, head.seq, "head seq mismatch for {label}");
            }
            Some(accepted.event.hash)
        }
        (Some(planned), AppendResult::Reject(rejected)) => {
            if checks.accounting {
                let events_after = log.events();
                assert_eq!(
                    planned.reason, rejected.reason,
                    "preflight/append reject reason mismatch for {label}"
                );
                assert_eq!(
                    planned.detail, rejected.detail,
                    "preflight/append reject detail mismatch for {label}"
                );
                assert_eq!(
                    events_after.len(),
                    before_len.expect("accounting captured length") + 1,
                    "refusal did not add exactly one event for {label}"
                );
                assert_seq_contiguous(&events_after, label);
                assert!(
                    log.verify(),
                    "log.verify() failed after refusal for {label}"
                );
                let last = events_after.last().expect("refused log is non-empty");
                assert_eq!(
                    last.event_type,
                    EventType::RejectedClaim,
                    "refusal last event is not rejected-claim for {label}"
                );
                // Deliberate contract pin: refusals are recorded under the
                // fixed "root" author (see log.rs refusal persistence).
                assert_eq!(last.author, "root", "refusal author for {label}");
                assert_eq!(
                    last.payload.get("reason").and_then(Value::as_str),
                    Some(rejected.reason.as_str()),
                    "refusal payload reason mismatch for {label}"
                );
                assert_eq!(
                    rejected.proposal.as_deref(),
                    Some(last.hash.as_str()),
                    "refusal proposal must equal the rejected-claim hash for {label}"
                );
                let after = fold(log, None);
                let mut normalized = fold_before.expect("fold captured before refusal");
                normalized.seq = after.seq;
                assert_eq!(
                    normalized, after,
                    "refusal changed live fold pools for {label}"
                );
            }
            let proposal = rejected
                .proposal
                .as_deref()
                .expect("a refusal records a rejected-claim event");
            ctx.refused_events.push(proposal.to_string());
            None
        }
        (None, AppendResult::Reject(rejected)) => {
            panic!(
                "preflight accepted but append rejected ({:?}) for {label}",
                rejected.reason
            );
        }
        (Some(planned), AppendResult::Accept(accepted)) => {
            panic!(
                "preflight rejected ({:?}) but append accepted {} for {label}",
                planned.reason, accepted.event.hash
            );
        }
    };

    let accepted = accepted_hash.is_some();
    if let Some(hash) = &accepted_hash {
        record_accept(ctx, &effect, hash);
    }

    if checks.currency || (checks.lineage_acyclic && accepted) {
        let folded = fold(log, None);
        if checks.lineage_acyclic && accepted {
            assert_live_lineage_acyclic(&folded, label);
        }
        if checks.currency {
            check_currency(log, ctx, &folded, label);
        }
    }
}

fn run_history(tag: &str, ops: &[Op], checks: Checks, shuffle_seed: u64) {
    let (guard, mut log, cas) = fresh_store(tag);
    let artifact_blobs = put_pool(&cas, &ARTIFACT_BODIES);
    let belief_blobs = put_pool(&cas, &BELIEF_BODIES);
    let empty_digest = cas.put(b"");

    let seed_artifact_body = "seed artifact body: standing evidence";
    let seed_artifact = cas.put(seed_artifact_body.as_bytes());
    accept_or_panic(
        &mut log,
        &json!({"type": "topic-create", "payload": {"id": TOPICS[0]}}),
        "topic",
    );
    accept_or_panic(
        &mut log,
        &json!({
            "type": "artifact-arrived",
            "payload": {
                "sha256": seed_artifact,
                "size": seed_artifact_body.len(),
                "kind": "note",
                "source_uri": "seed.md"
            }
        }),
        "standing artifact",
    );
    let seed_belief_body = "seed belief: the log is append only";
    let seed_belief = cas.put(seed_belief_body.as_bytes());
    accept_or_panic(
        &mut log,
        &json!({"type": "belief-added", "payload": {"sha256": seed_belief}}),
        "standing belief",
    );
    accept_or_panic(
        &mut log,
        &json!({
            "type": "fact-added",
            "payload": {
                "kind": "value",
                "claim": "seed.value",
                "value": 1,
                "cites": [{
                    "hash": seed_artifact,
                    "offset": 0,
                    "length": seed_artifact_body.len()
                }]
            }
        }),
        "standing value fact",
    );

    let mut ctx = Ctx {
        cas: cas.clone(),
        artifact_blobs,
        belief_blobs,
        empty_digest,
        known_artifacts: vec![seed_artifact],
        known_beliefs: vec![seed_belief],
        content_fact_claims: vec![claim_id("seed.value")],
        artifact_events: Vec::new(),
        belief_events: Vec::new(),
        fact_events: Vec::new(),
        other_events: Vec::new(),
        withdraw_events: Vec::new(),
        refused_events: Vec::new(),
        scarred_belief_events: Vec::new(),
    };

    for (index, op) in ops.iter().enumerate() {
        let (event, effect) = ctx.plan(op);
        let label = format!("op[{index}] {op:?}");
        apply_step(&mut log, &mut ctx, &event, effect, checks, &label);
    }

    if checks.determinism {
        let expected = fold(&log, None);
        let head = log.head().expect("seed steps leave a non-empty log");
        assert_eq!(expected.seq, head.seq, "fold.seq must equal head.seq");
        let ordered = log.events();
        assert_eq!(
            ordered.len(),
            head.seq as usize,
            "every chained event has a contiguous seq"
        );

        let mut shuffled = ordered.clone();
        let n = shuffled.len();
        let mut state = shuffle_seed;
        for i in (1..n).rev() {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let j = ((state >> 33) as usize) % (i + 1);
            shuffled.swap(i, j);
        }
        assert_eq!(
            fold_events(&log, &shuffled, None),
            expected,
            "full fold differs over a shuffled event permutation"
        );
        for k in 0..=n as u64 {
            assert_eq!(
                fold(&log, Some(k)),
                fold_events(&log, &shuffled, Some(k)),
                "prefix fold {k} differs over a shuffled event permutation"
            );
        }

        let mut anchors = vec![0u64, n as u64 / 2, n as u64];
        anchors.sort_unstable();
        anchors.dedup();
        for k in anchors {
            let prefix = fold(&log, Some(k));
            assert_eq!(prefix.seq, k, "prefix fold seq mismatch");
            let anchor = log.event_at(k).map(|event| event.hash).unwrap_or_default();
            if k == 0 {
                assert!(anchor.is_empty(), "empty prefix has an empty anchor");
            }
            let bytes = save_checkpoint(&prefix, &anchor);
            assert!(
                verify_checkpoint(&bytes, &log),
                "checkpoint at prefix {k} did not verify"
            );
            let loaded = load_checkpoint(&bytes, &log).expect("valid checkpoint loads");
            assert_eq!(loaded.seq, k, "loaded checkpoint seq mismatch");
            assert_eq!(
                loaded, prefix,
                "loaded checkpoint at prefix {k} must match the fresh fold"
            );
        }

        let before_reopen = fold(&log, None);
        drop(log);
        let mut reopened = Log::new(guard.path.join("log.db"), cas.clone());
        assert!(reopened.verify(), "reopened log failed verify()");
        let after_reopen = fold(&reopened, None);
        assert_eq!(
            after_reopen, before_reopen,
            "reopened fold differs from the in-memory fold"
        );
        if let Some(claim) = active_claim(&after_reopen) {
            let mut digests: Vec<&String> = after_reopen.artifacts.keys().collect();
            digests.sort();
            for digest in digests {
                let len = cas
                    .get(digest)
                    .expect("a live artifact blob is in the CAS")
                    .len();
                let event = supports_link(&claim, digest, len);
                let gate_ok = reopened.preflight(&event, "human").is_none();
                assert_eq!(
                    gate_ok, after_reopen.artifacts[digest].current,
                    "reopened preflight disagrees with fold currency for {digest}"
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(property_config())]

    #[test]
    fn generated_histories_keep_chain_and_refusal_accounting(ops in history(6, 20)) {
        run_history(
            "accounting",
            &ops,
            Checks {
                accounting: true,
                ..Checks::default()
            },
            0,
        );
    }

    #[test]
    fn generated_histories_gate_and_fold_agree_on_artifact_currency(ops in history(6, 16)) {
        run_history(
            "currency",
            &ops,
            Checks {
                currency: true,
                ..Checks::default()
            },
            0,
        );
    }

    #[test]
    fn generated_histories_live_lineage_is_acyclic(ops in history(6, 20)) {
        run_history(
            "acyclic",
            &ops,
            Checks {
                lineage_acyclic: true,
                ..Checks::default()
            },
            0,
        );
    }

    #[test]
    fn generated_histories_fold_prefixes_checkpoints_and_reopen(
        ops in history(5, 15),
        shuffle_seed in any::<u64>(),
    ) {
        run_history(
            "determinism",
            &ops,
            Checks {
                determinism: true,
                ..Checks::default()
            },
            shuffle_seed,
        );
    }
}

/// D102 fold currency (`fold.rs` URI-latest rule): among live arrivals of one
/// source URI only the latest seq is current, and the gate agrees. A same-URI
/// fork is a deterministic template so it runs at the default case count.
#[test]
fn same_uri_fork_marks_only_latest_arrival_current() {
    let (_guard, mut log, cas) = fresh_store("uri-fork");
    let claim = add_belief(&mut log, &cas, "same-uri fork claim");
    let older_body = "same-uri fork older arrival";
    let newer_body = "same-uri fork newer arrival";
    let (older, _) = arrive_with(&mut log, &cas, older_body, Some("vault/a.md"), None);
    let (newer, _) = arrive_with(&mut log, &cas, newer_body, Some("vault/a.md"), None);

    let folded = fold(&log, None);
    assert!(
        !folded.artifacts[&older].current,
        "older same-URI arrival must not be current"
    );
    assert!(
        folded.artifacts[&newer].current,
        "latest same-URI arrival must be current"
    );
    let (latest_seq, latest_digest) = folded
        .uri_latest
        .get("vault/a.md")
        .expect("uri_latest records the fork");
    assert_eq!(*latest_seq, folded.artifacts[&newer].seq);
    assert_eq!(latest_digest, &newer);

    let stale_link = link_event(
        &claim,
        &older,
        older_body.len(),
        LinkRelation::Supports,
        None,
        None,
    );
    assert_eq!(
        log.preflight(&stale_link, "human").map(|r| r.reason),
        Some(RejectReason::CiteTargetStale),
        "gate must refuse a non-historical cite of the older fork"
    );
    append_reject(
        &mut log,
        &stale_link,
        RejectReason::CiteTargetStale,
        "older same-URI cite",
    );
    let current_link = link_event(
        &claim,
        &newer,
        newer_body.len(),
        LinkRelation::Supports,
        None,
        None,
    );
    assert_eq!(
        log.preflight(&current_link, "human").map(|r| r.reason),
        None,
        "gate must accept a cite of the latest fork"
    );
    append_accept(&mut log, &current_link, "latest same-URI cite");
    assert_fold_gate_agree(&mut log, &cas, &folded, &claim, "same-uri fork");
}

/// D102 historical lineage (`fold.rs`): lineage edges are built from all
/// arrival events, withdrawn included, so withdrawing a middle arrival cannot
/// resurrect its ancestor.
#[test]
fn withdrawn_middle_arrival_preserves_historical_lineage_currency() {
    let (_guard, mut log, cas) = fresh_store("middle-withdraw");
    let claim = add_belief(&mut log, &cas, "middle withdrawal claim");
    let (ancestor, _) = arrive_with(&mut log, &cas, "chain generation one", None, None);
    let (middle, middle_event) = arrive_with(
        &mut log,
        &cas,
        "chain generation two",
        None,
        Some(&ancestor),
    );
    let (head, _) = arrive_with(
        &mut log,
        &cas,
        "chain generation three",
        None,
        Some(&middle),
    );
    append_accept(
        &mut log,
        &json!({"type": "withdraw", "payload": {"target": middle_event, "reason": "replaced"}}),
        "middle arrival withdrawal",
    );

    let folded = fold(&log, None);
    assert!(
        !folded.artifacts.contains_key(&middle),
        "withdrawn middle arrival leaves the live artifact pool"
    );
    assert!(
        !folded.artifacts[&ancestor].current,
        "ancestor stays non-current across a withdrawn middle arrival"
    );
    assert!(
        folded.artifacts[&head].current,
        "chain head stays current across a withdrawn middle arrival"
    );
    assert!(
        folded
            .lineage
            .get(&ancestor)
            .is_some_and(|succs| succs.contains(&middle)),
        "lineage must retain the withdrawn middle arrival's edge"
    );

    let stale_link = link_event(
        &claim,
        &ancestor,
        "chain generation one".len(),
        LinkRelation::Supports,
        None,
        None,
    );
    assert_eq!(
        log.preflight(&stale_link, "human").map(|r| r.reason),
        Some(RejectReason::CiteTargetStale),
        "gate must refuse the ancestor of a withdrawn middle arrival"
    );
    append_reject(
        &mut log,
        &stale_link,
        RejectReason::CiteTargetStale,
        "ancestor of withdrawn middle arrival",
    );
    let head_link = link_event(
        &claim,
        &head,
        "chain generation three".len(),
        LinkRelation::Supports,
        None,
        None,
    );
    assert_eq!(log.preflight(&head_link, "human").map(|r| r.reason), None);
    assert_fold_gate_agree(&mut log, &cas, &folded, &claim, "middle withdrawal");
}

/// Issue #47: a verified checkpoint must load to the exact fresh fold, even
/// when a withdrawn middle arrival leaves historical lineage and currency that
/// the checkpoint's serialized payload cannot reconstruct.
#[test]
fn checkpoint_load_matches_fold_after_withdrawn_middle_arrival() {
    let (_guard, mut log, cas) = fresh_store("checkpoint-withdrawn-middle");
    append_accept(
        &mut log,
        &json!({"type": "topic-create", "payload": {"id": "t0", "name": "History Topic"}}),
        "seed topic",
    );
    let _belief = add_belief(&mut log, &cas, "withdrawn middle checkpoint claim");
    let body_a = "chain generation one";
    let body_c = "chain generation three";
    let (a, _) = arrive_with(&mut log, &cas, body_a, Some("vault/chain.md"), None);
    let (b, b_event) = arrive_with(&mut log, &cas, "chain generation two", None, Some(&a));
    let (c, _) = arrive_with(&mut log, &cas, body_c, None, Some(&b));
    append_accept(
        &mut log,
        &json!({
            "type": "fact-added",
            "payload": {
                "kind": "value",
                "claim": "chain.head",
                "value": "three",
                "cites": [{"hash": c, "offset": 0, "length": body_c.len()}]
            }
        }),
        "seed fact",
    );
    append_accept(
        &mut log,
        &json!({"type": "withdraw", "payload": {"target": b_event, "reason": "replaced"}}),
        "middle arrival withdrawal",
    );

    let folded = fold(&log, None);
    // Preconditions: the fresh fold retains the historical edge A -> B -> C,
    // so A is not current even though its only live descendant is C.
    assert!(
        !folded.artifacts.contains_key(&b),
        "withdrawn middle arrival is not a live artifact"
    );
    assert!(
        !folded.artifacts[&a].current,
        "ancestor stays non-current through the withdrawn middle arrival"
    );
    assert!(folded.artifacts[&c].current, "chain head stays current");
    assert_eq!(
        folded.lineage.get(&a),
        Some(&vec![b.clone()]),
        "lineage retains A -> B"
    );
    assert_eq!(
        folded.lineage.get(&b),
        Some(&vec![c.clone()]),
        "lineage retains B -> C"
    );
    assert_eq!(
        folded.superseded_by.get(&a).map(|v| v.contains(&b)),
        Some(true),
        "superseded_by retains the withdrawn middle successor"
    );

    let head = log.head().expect("non-empty log has a head");
    let cp = save_checkpoint(&folded, &head.hash);
    assert!(
        verify_checkpoint(&cp, &log),
        "checkpoint over a withdrawn middle arrival must verify"
    );
    let loaded = load_checkpoint(&cp, &log).expect("verified checkpoint loads");
    assert_eq!(
        loaded, folded,
        "loaded checkpoint must equal the fresh fold exactly (issue #47)"
    );
    assert!(
        !loaded.artifacts[&a].current,
        "loaded ancestor must remain non-current"
    );
    assert_eq!(
        loaded.lineage.get(&a),
        Some(&vec![b.clone()]),
        "loaded fold must keep historical A -> B lineage"
    );

    // Prefix behavior, including the empty seq-0 prefix, stays exact too.
    for k in 0..=head.seq {
        let prefix = fold(&log, Some(k));
        let anchor = log.event_at(k).map(|e| e.hash).unwrap_or_default();
        let prefix_cp = save_checkpoint(&prefix, &anchor);
        assert!(verify_checkpoint(&prefix_cp, &log), "prefix {k} verifies");
        assert_eq!(
            load_checkpoint(&prefix_cp, &log).expect("prefix checkpoint loads"),
            prefix,
            "loaded prefix {k} matches fresh fold"
        );
    }
}

/// Gate lineage integrity (`log.rs`): a reciprocal supersedes edge must be
/// refused as `SupersedesCycle` and recorded as a rejected-claim.
#[test]
fn reciprocal_supersedes_cycle_is_refused_and_recorded() {
    let (_guard, mut log, cas) = fresh_store("supersedes-cycle");
    let body_a = "cycle artifact alpha";
    let body_b = "cycle artifact beta";
    let (a, _) = arrive_with(&mut log, &cas, body_a, None, None);
    let (b, _) = arrive_with(&mut log, &cas, body_b, None, Some(&a));
    let before = fold(&log, None);
    assert!(!before.artifacts[&a].current);
    assert!(before.artifacts[&b].current);

    let reciprocal = json!({
        "type": "artifact-arrived",
        "payload": {
            "sha256": &a,
            "size": body_a.len(),
            "kind": "note",
            "supersedes": &b,
        }
    });
    append_reject(
        &mut log,
        &reciprocal,
        RejectReason::SupersedesCycle,
        "reciprocal supersedes cycle",
    );
    let after = fold(&log, None);
    assert!(!after.artifacts[&a].current);
    assert!(after.artifacts[&b].current);
    assert_live_lineage_acyclic(&after, "reciprocal supersedes refusal");
}

/// Gate historical escape hatch (`log.rs`): a stale target is refused unless
/// `historical: true` with a non-empty `reasonText`, which must be accepted and
/// appear in `fold.links`. A blank or whitespace-only `reasonText` on a
/// historical cite, and any `reasonText` on a non-historical link, are refused
/// as `InvalidPayload`.
#[test]
fn historical_cite_escape_hatch_is_pinned() {
    let (_guard, mut log, cas) = fresh_store("historical");
    let claim = add_belief(&mut log, &cas, "historical cite claim");
    let old_body = "historical artifact old version";
    let new_body = "historical artifact current version";
    let (old, _) = arrive_with(&mut log, &cas, old_body, None, None);
    let (new, _) = arrive_with(&mut log, &cas, new_body, None, Some(&old));

    let folded = fold(&log, None);
    assert!(!folded.artifacts[&old].current);
    assert!(folded.artifacts[&new].current);

    let plain = link_event(
        &claim,
        &old,
        old_body.len(),
        LinkRelation::Supports,
        None,
        None,
    );
    assert_eq!(
        log.preflight(&plain, "human").map(|r| r.reason),
        Some(RejectReason::CiteTargetStale),
        "a stale target is refused without historical: true"
    );
    append_reject(
        &mut log,
        &plain,
        RejectReason::CiteTargetStale,
        "non-historical stale cite",
    );

    let explicit_false = link_event(
        &claim,
        &old,
        old_body.len(),
        LinkRelation::Supports,
        Some(false),
        None,
    );
    assert_eq!(
        log.preflight(&explicit_false, "human").map(|r| r.reason),
        Some(RejectReason::CiteTargetStale),
        "historical: false must not bypass currency"
    );
    append_reject(
        &mut log,
        &explicit_false,
        RejectReason::CiteTargetStale,
        "historical: false stale cite",
    );

    for (label, reason_text) in [("empty", ""), ("whitespace-only", "  \t\n ")] {
        let blank_reason = link_event(
            &claim,
            &old,
            old_body.len(),
            LinkRelation::Supports,
            Some(true),
            Some(reason_text),
        );
        assert_eq!(
            log.preflight(&blank_reason, "human").map(|r| r.reason),
            Some(RejectReason::InvalidPayload),
            "historical: true with a {label} reasonText must be rejected"
        );
        append_reject(
            &mut log,
            &blank_reason,
            RejectReason::InvalidPayload,
            &format!("historical cite with {label} reasonText"),
        );
    }

    for (label, historical_flag) in [("omitted", None), ("false", Some(false))] {
        let unmarked_reason = link_event(
            &claim,
            &old,
            old_body.len(),
            LinkRelation::Supports,
            historical_flag,
            Some("reason without historical: true"),
        );
        assert_eq!(
            log.preflight(&unmarked_reason, "human").map(|r| r.reason),
            Some(RejectReason::InvalidPayload),
            "reasonText with historical {label} must be rejected"
        );
        append_reject(
            &mut log,
            &unmarked_reason,
            RejectReason::InvalidPayload,
            &format!("non-historical cite with reasonText (historical {label})"),
        );
    }

    let historical = link_event(
        &claim,
        &old,
        old_body.len(),
        LinkRelation::Supports,
        Some(true),
        Some("citing the superseded version as history"),
    );
    assert_eq!(
        log.preflight(&historical, "human").map(|r| r.reason),
        None,
        "historical: true with a reason must accept a stale target"
    );
    let link_hash = append_accept(&mut log, &historical, "historical cite");
    let accepted = log
        .get_by_hash(&link_hash)
        .expect("accepted historical link is chained");
    assert_eq!(accepted.event_type, EventType::Link);
    let after = fold(&log, None);
    let recorded = after
        .links
        .iter()
        .find(|link| {
            link.claim == claim
                && link.target.hash == old
                && link.relation == LinkRelation::Supports
        })
        .expect("accepted historical link appears in fold.links");
    assert_eq!(recorded.target.offset, 0);
    assert_eq!(recorded.target.length, old_body.len());
    assert_eq!(recorded.seq, accepted.seq);
    assert_eq!(recorded.author, "human");
}

/// Checkpoint verification (`checkpoint.rs`) pins fold substance and chain
/// identity: any tampered fold field, wrong head hash/seq, malformed bytes, or
/// a corrupt `.head` anchor (so `log.verify()` fails) must be rejected.
#[test]
fn checkpoint_verification_rejects_tampering_and_corrupt_anchor() {
    let (guard, mut log, cas) = fresh_store("checkpoint-negatives");
    append_accept(
        &mut log,
        &json!({"type": "topic-create", "payload": {"id": "t0", "name": "Original Topic"}}),
        "checkpoint topic",
    );
    let artifact_body = "checkpoint artifact body";
    let (artifact, _) = arrive_with(&mut log, &cas, artifact_body, Some("vault/cp.md"), None);
    let belief = add_belief(&mut log, &cas, "checkpoint claim");
    append_accept(
        &mut log,
        &json!({
            "type": "fact-added",
            "payload": {
                "kind": "value",
                "claim": "checkpoint.value",
                "value": "original",
                "cites": [{
                    "hash": artifact,
                    "offset": 0,
                    "length": artifact_body.len()
                }]
            }
        }),
        "checkpoint fact",
    );
    append_accept(
        &mut log,
        &link_event(
            &belief,
            &artifact,
            artifact_body.len(),
            LinkRelation::Supports,
            None,
            None,
        ),
        "checkpoint link",
    );

    let folded = fold(&log, None);
    assert_eq!(folded.topics["t0"].name.as_deref(), Some("Original Topic"));
    assert_eq!(folded.artifacts.len(), 1, "template has one artifact");
    assert_eq!(folded.beliefs.len(), 1, "template has one belief");
    assert_eq!(folded.facts.len(), 1, "template has one fact");
    assert_eq!(folded.links.len(), 1, "template has one link");
    let head = log.head().expect("checkpoint log is non-empty");
    let checkpoint = save_checkpoint(&folded, &head.hash);
    assert!(
        verify_checkpoint(&checkpoint, &log),
        "valid checkpoint must verify"
    );
    assert_eq!(
        load_checkpoint(&checkpoint, &log)
            .expect("valid checkpoint loads")
            .seq,
        folded.seq
    );
    assert_eq!(
        load_checkpoint(&checkpoint, &log).expect("valid checkpoint loads"),
        folded,
        "load_checkpoint must reproduce the fresh fold exactly"
    );

    let document: Value = serde_json::from_slice(&checkpoint).expect("checkpoint is JSON");
    let serialize = |doc: &Value| serde_json::to_vec(doc).expect("serialize tampered checkpoint");

    let mut tampered_fold = document.clone();
    tampered_fold["fold"]["topics"]["t0"]["name"] = json!("Tampered Topic");
    assert!(
        !verify_checkpoint(&serialize(&tampered_fold), &log),
        "tampered fold topic content must not verify"
    );

    let mut tampered_artifact = document.clone();
    tampered_artifact["fold"]["artifacts"][&artifact]["source_uri"] = json!("vault/tampered.md");
    assert!(
        !verify_checkpoint(&serialize(&tampered_artifact), &log),
        "tampered fold artifact content must not verify"
    );

    let mut tampered_belief = document.clone();
    tampered_belief["fold"]["beliefs"][&belief]["author"] = json!("intruder");
    assert!(
        !verify_checkpoint(&serialize(&tampered_belief), &log),
        "tampered fold belief content must not verify"
    );

    let mut tampered_fact = document.clone();
    tampered_fact["fold"]["facts"][0]["value"] = json!("tampered");
    assert!(
        !verify_checkpoint(&serialize(&tampered_fact), &log),
        "tampered fold fact content must not verify"
    );

    let mut tampered_link = document.clone();
    tampered_link["fold"]["links"][0]["relation"] = json!("contradicts");
    assert!(
        !verify_checkpoint(&serialize(&tampered_link), &log),
        "tampered fold link content must not verify"
    );

    let mut wrong_head = document.clone();
    wrong_head["head_hash"] = json!(MISSING);
    assert!(
        !verify_checkpoint(&serialize(&wrong_head), &log),
        "wrong head_hash must not verify"
    );

    let mut wrong_seq = document.clone();
    wrong_seq["seq"] = json!(folded.seq + 1);
    assert!(
        !verify_checkpoint(&serialize(&wrong_seq), &log),
        "wrong top-level seq must not verify"
    );

    let mut wrong_fold_seq = document.clone();
    wrong_fold_seq["fold"]["seq"] = json!(folded.seq + 1);
    assert!(
        !verify_checkpoint(&serialize(&wrong_fold_seq), &log),
        "wrong fold seq must not verify"
    );

    assert!(
        !verify_checkpoint(b"not a checkpoint", &log),
        "malformed bytes must not verify"
    );
    assert!(
        !verify_checkpoint(&checkpoint[..checkpoint.len() / 2], &log),
        "truncated checkpoint must not verify"
    );
    assert!(
        !verify_checkpoint(b"[]", &log),
        "non-object checkpoint must not verify"
    );

    assert!(
        load_checkpoint(&serialize(&tampered_fold), &log).is_err(),
        "tampered fold topic must not load"
    );
    assert!(
        load_checkpoint(&serialize(&wrong_head), &log).is_err(),
        "wrong head_hash must not load"
    );
    assert!(
        load_checkpoint(&serialize(&wrong_seq), &log).is_err(),
        "wrong top-level seq must not load"
    );
    assert!(
        load_checkpoint(b"not a checkpoint", &log).is_err(),
        "malformed bytes must not load"
    );
    assert!(
        load_checkpoint(&checkpoint[..checkpoint.len() / 2], &log).is_err(),
        "truncated checkpoint must not load"
    );
    assert!(
        load_checkpoint(b"[]", &log).is_err(),
        "non-object checkpoint must not load"
    );
    assert!(
        load_checkpoint(&checkpoint, &log).is_ok(),
        "valid checkpoint still loads after negative cases"
    );

    let anchor_path = guard.path.join("log.db.head");
    let good_anchor = std::fs::read(&anchor_path).expect("anchor file exists");
    std::fs::write(&anchor_path, b"not an anchor").expect("corrupt anchor");
    assert!(!log.verify(), "corrupt .head anchor must fail log.verify()");
    assert!(
        !verify_checkpoint(&checkpoint, &log),
        "verify_checkpoint must reject when log.verify() fails"
    );
    assert!(
        load_checkpoint(&checkpoint, &log).is_err(),
        "load_checkpoint must reject when log.verify() fails"
    );
    std::fs::write(&anchor_path, &good_anchor).expect("restore anchor");
    assert!(log.verify(), "restored anchor must verify");
    assert!(
        verify_checkpoint(&checkpoint, &log),
        "valid checkpoint verifies again after restoring the anchor"
    );
}
