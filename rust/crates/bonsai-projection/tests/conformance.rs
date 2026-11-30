//! The projection conformance gate: the Rust projection must reproduce the
//! fold, checkpoint, prefix-fold, and derived-view (forks/check/graph) portion
//! of every golden. Search and recall (the `queries` field) are covered by the
//! retrieval gate.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use bonsai_projection::checkpoint::{fold_to_json, save_checkpoint, verify_checkpoint};
use bonsai_projection::conventions::check;
use bonsai_projection::fold::fold;
use bonsai_projection::forks::forks;
use bonsai_projection::graph::{to_dot, to_mermaid, to_tree, topic_graph};
use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::RejectReason;
use bonsai_substrate::identity::{canonical_json, claim_id, sha256_hex};
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::{json, Value};

fn conformance_dir() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    for c in [
        manifest.join("../../../conformance"),
        manifest.join("../../conformance"),
        Path::new("conformance").to_path_buf(),
    ] {
        if c.join("scenarios").is_dir() {
            return c;
        }
    }
    panic!("conformance directory not found");
}

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-proj-conformance-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

#[derive(Default)]
struct Ctx {
    blob: HashMap<String, String>,
    event: HashMap<String, String>,
}

fn substitute(v: &Value, ctx: &Ctx) -> Value {
    match v {
        Value::String(s) => {
            if let Some(name) = s.strip_prefix("$blob:") {
                Value::String(ctx.blob[name].clone())
            } else if let Some(label) = s.strip_prefix("$event:") {
                Value::String(ctx.event[label].clone())
            } else if let Some(text) = s.strip_prefix("$claimid:") {
                Value::String(claim_id(text))
            } else if let Some(rest) = s.strip_prefix("$membership:") {
                let (topic, blob) = rest.split_once(':').expect("membership:topic:blob");
                let arr = Value::Array(vec![
                    Value::String(topic.to_string()),
                    Value::String(ctx.blob[blob].clone()),
                ]);
                Value::String(String::from_utf8(canonical_json(&arr).unwrap()).unwrap())
            } else {
                v.clone()
            }
        }
        Value::Array(items) => Value::Array(items.iter().map(|i| substitute(i, ctx)).collect()),
        Value::Object(map) => Value::Object(
            map.iter().map(|(k, val)| (k.clone(), substitute(val, ctx))).collect(),
        ),
        other => other.clone(),
    }
}

fn replay(path: &Path) -> (Log, Value) {
    let scenario: Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let work = temp_store(&path.file_stem().unwrap().to_string_lossy());
    let cas = Cas::local(work.join("cas"));
    let mut log = Log::new(work.join("log.db"), cas.clone());
    let mut ctx = Ctx::default();

    if let Some(blobs) = scenario.get("blobs").and_then(Value::as_object) {
        for (name, spec) in blobs {
            let data = spec.as_str().unwrap().as_bytes().to_vec();
            let digest = cas.put(&data);
            ctx.blob.insert(name.clone(), digest);
        }
    }

    for step in scenario.get("steps").and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or(&[]) {
        let label = step.get("label").and_then(Value::as_str).map(str::to_string);
        let author = substitute(&step["author"], &ctx);
        let author = author.as_str().unwrap_or("").to_string();
        let event = substitute(&step["event"], &ctx);
        let op = step.get("op").and_then(Value::as_str).unwrap_or("append");
        let result = if op == "record_refusal" {
            let reason = RejectReason::from_str(step["reason"].as_str().unwrap()).unwrap();
            log.record_refusal(&event, &author, reason, None)
        } else {
            log.append(&event, &author)
        };
        match result {
            AppendResult::Accept(a) => {
                if let Some(l) = &label {
                    ctx.event.insert(l.clone(), a.event.hash);
                }
            }
            AppendResult::Reject(r) => {
                if let (Some(l), Some(p)) = (&label, &r.proposal) {
                    ctx.event.insert(l.clone(), p.clone());
                }
            }
        }
    }
    (log, scenario)
}

fn anchor_for(log: &Log, seq: u64) -> String {
    if seq == 0 {
        String::new()
    } else {
        log.event_at(seq).map(|e| e.hash).unwrap_or_default()
    }
}

fn forks_json(folded: &bonsai_projection::fold::Fold) -> Value {
    Value::Array(
        forks(folded)
            .iter()
            .map(|f| {
                json!({
                    "topic_id": f.topic_id,
                    "name": f.name,
                    "closed": f.closed(),
                    "decisions": f.decisions.iter().map(|d| json!({
                        "digest": d.digest,
                        "author": d.author,
                        "filed": d.filed,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// The frozen goldens were emitted before `choice-uncited` existed (the Python
/// reference is archived), so a post-reference code cannot appear in them.
/// This keeps the parity diff honest; `choice-uncited` has its own unit tests in
/// `conventions.rs`.
const POST_REFERENCE_CODES: &[&str] = &["choice-uncited"];

fn check_json(folded: &bonsai_projection::fold::Fold, log: &Log) -> Value {
    Value::Array(
        check(folded, Some(log))
            .iter()
            .filter(|v| !POST_REFERENCE_CODES.contains(&v.code.as_str()))
            .map(|v| {
                json!({
                    "code": v.code,
                    "subject": v.subject,
                    "message": v.message,
                    "severity": v.severity,
                })
            })
            .collect(),
    )
}

fn graph_json(folded: &bonsai_projection::fold::Fold) -> Value {
    let g = topic_graph(folded, false);
    json!({
        "tree": to_tree(&g, Some(folded.seq)),
        "mermaid": to_mermaid(&g, Some(folded.seq)),
        "dot": to_dot(&g, Some(folded.seq)),
    })
}

fn canon_eq(a: &Value, b: &Value) -> bool {
    canonical_json(a).ok() == canonical_json(b).ok()
}

#[test]
fn projection_reproduces_fold_goldens() {
    let dir = conformance_dir();
    let scenarios: Vec<PathBuf> = std::fs::read_dir(dir.join("scenarios"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();

    let mut failures = Vec::new();
    for scenario_path in scenarios {
        let name = scenario_path.file_stem().unwrap().to_string_lossy().to_string();
        let golden: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("goldens").join(format!("{name}.golden.json"))).unwrap(),
        )
        .unwrap();
        let (log, _scenario) = replay(&scenario_path);
        let folded = fold(&log, None);

        // fold
        if !canon_eq(&fold_to_json(&folded), &golden["fold"]) {
            failures.push(format!("{name}: fold"));
        }
        // checkpoint
        let anchor = anchor_for(&log, folded.seq);
        let cp = save_checkpoint(&folded, &anchor);
        if Value::String(sha256_hex(&cp)) != golden["checkpoint"]["sha256"] {
            failures.push(format!("{name}: checkpoint sha256"));
        }
        if Value::String(String::from_utf8(cp.clone()).unwrap()) != golden["checkpoint"]["json"] {
            failures.push(format!("{name}: checkpoint json"));
        }
        if !canon_eq(&json!(verify_checkpoint(&cp, &log)), &golden["checkpoint_verifies"]) {
            failures.push(format!("{name}: checkpoint_verifies"));
        }
        // prefix folds
        for (i, pf) in golden["prefix_folds"].as_array().unwrap_or(&vec![]).iter().enumerate() {
            let seq = pf["seq"].as_u64().unwrap();
            let folded_s = fold(&log, Some(seq));
            let anchor_s = anchor_for(&log, seq);
            let cp_s = save_checkpoint(&folded_s, &anchor_s);
            if !canon_eq(&fold_to_json(&folded_s), &pf["fold"]) {
                failures.push(format!("{name}: prefix_folds[{i}].fold"));
            }
            if Value::String(sha256_hex(&cp_s)) != pf["checkpoint_sha256"] {
                failures.push(format!("{name}: prefix_folds[{i}].checkpoint_sha256"));
            }
            if !canon_eq(&json!(verify_checkpoint(&cp_s, &log)), &pf["checkpoint_verifies"]) {
                failures.push(format!("{name}: prefix_folds[{i}].checkpoint_verifies"));
            }
        }
        // views
        if let Some(views) = golden.get("views") {
            if let Some(golden_forks) = views.get("forks") {
                if !canon_eq(&forks_json(&folded), golden_forks) {
                    failures.push(format!("{name}: views.forks"));
                }
            }
            if let Some(golden_check) = views.get("check") {
                if !canon_eq(&check_json(&folded, &log), golden_check) {
                    failures.push(format!("{name}: views.check"));
                }
            }
            if let Some(golden_graph) = views.get("graph") {
                if !canon_eq(&graph_json(&folded), golden_graph) {
                    failures.push(format!("{name}: views.graph"));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "projection conformance drift:\n{}",
        failures.join("\n")
    );
}
