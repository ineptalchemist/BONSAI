//! The substrate conformance gate: the Rust substrate must reproduce the chain
//! and refusal portion of every golden (steps, head, verify). The fold,
//! checkpoint, and derived views are covered by the projection gate; search and
//! recall by the retrieval gate.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::RejectReason;
use bonsai_substrate::identity::{canonical_json, claim_id};
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::Value;

fn conformance_dir() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let candidates = [
        manifest.join("../../../conformance"),
        manifest.join("../../conformance"),
        Path::new("conformance").to_path_buf(),
    ];
    for c in candidates {
        if c.join("scenarios").is_dir() {
            return c;
        }
    }
    panic!("conformance directory not found from {}", manifest.display());
}

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-conformance-{}-{name}", std::process::id()));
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
                let bytes = canonical_json(&arr).expect("membership key");
                Value::String(String::from_utf8(bytes).expect("utf8"))
            } else {
                v.clone()
            }
        }
        Value::Array(items) => Value::Array(items.iter().map(|i| substitute(i, ctx)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, val)| (k.clone(), substitute(val, ctx)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn run(path: &Path) -> Value {
    let scenario: Value = serde_json::from_str(
        &std::fs::read_to_string(path).expect("read scenario"),
    )
    .expect("scenario JSON");
    let work = temp_store(&path.file_stem().unwrap().to_string_lossy());
    let cas = Cas::local(work.join("cas"));
    let mut log = Log::new(work.join("log.db"), cas.clone());
    let mut ctx = Ctx::default();

    if let Some(blobs) = scenario.get("blobs").and_then(Value::as_object) {
        for (name, spec) in blobs {
            let data = spec.as_str().expect("scenario blob is a string").as_bytes().to_vec();
            let digest = cas.put(&data);
            ctx.blob.insert(name.clone(), digest);
        }
    }

    let mut steps = Vec::new();
    for step in scenario.get("steps").and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or(&[]) {
        let label = step.get("label").cloned().unwrap_or(Value::Null);
        let label_str = label.as_str().map(str::to_string);
        let author = substitute(&step["author"], &ctx);
        let author = author.as_str().unwrap_or("").to_string();
        let event = substitute(&step["event"], &ctx);
        let op = step.get("op").and_then(Value::as_str).unwrap_or("append");
        let result = if op == "record_refusal" {
            let reason = RejectReason::from_str(step["reason"].as_str().unwrap()).expect("reason");
            log.record_refusal(&event, &author, reason, None)
        } else {
            log.append(&event, &author)
        };
        match result {
            AppendResult::Accept(a) => {
                if let Some(l) = &label_str {
                    ctx.event.insert(l.clone(), a.event.hash.clone());
                }
                steps.push(serde_json::json!({
                    "label": label,
                    "outcome": "accept",
                    "event": a.event.to_golden(),
                }));
            }
            AppendResult::Reject(r) => {
                if let Some(l) = &label_str {
                    if let Some(p) = &r.proposal {
                        ctx.event.insert(l.clone(), p.clone());
                    }
                }
                let rc = r
                    .proposal
                    .as_ref()
                    .and_then(|p| log.get_by_hash(p))
                    .map(|e| e.to_golden());
                steps.push(serde_json::json!({
                    "label": label,
                    "outcome": "reject",
                    "reason": r.reason.as_str(),
                    "detail": r.detail,
                    "rejected_claim": rc,
                }));
            }
        }
    }

    let head = log
        .head()
        .map(|h| Value::String(h.hash))
        .unwrap_or(Value::Null);
    serde_json::json!({
        "steps": steps,
        "head": head,
        "verify": log.verify(),
    })
}

fn canon_eq(a: &Value, b: &Value) -> bool {
    canonical_json(a).ok() == canonical_json(b).ok()
}

#[test]
fn substrate_reproduces_step_goldens() {
    let dir = conformance_dir();
    let scenarios: Vec<PathBuf> = std::fs::read_dir(dir.join("scenarios"))
        .expect("scenarios dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();

    let mut checked = 0;
    let mut failures = Vec::new();
    for scenario_path in scenarios {
        let name = scenario_path.file_stem().unwrap().to_string_lossy().to_string();
        let golden_path = dir.join("goldens").join(format!("{name}.golden.json"));
        let golden: Value =
            serde_json::from_str(&std::fs::read_to_string(&golden_path).expect("read golden"))
                .expect("golden JSON");
        let current = run(&scenario_path);

        let mut mismatches = Vec::new();
        if !canon_eq(&current["steps"], &golden["steps"]) {
            let cur = current["steps"].as_array().unwrap();
            let gold = golden["steps"].as_array().unwrap();
            for (i, (c, g)) in cur.iter().zip(gold.iter()).enumerate() {
                if !canon_eq(c, g) {
                    mismatches.push(format!("steps[{i}]:\n  rust:   {c}\n  golden: {g}"));
                    break;
                }
            }
            if cur.len() != gold.len() {
                mismatches.push(format!("steps length: rust {} vs golden {}", cur.len(), gold.len()));
            }
        }
        if !canon_eq(&current["head"], &golden["head"]) {
            mismatches.push("head".to_string());
        }
        if !canon_eq(&current["verify"], &golden["verify"]) {
            mismatches.push("verify".to_string());
        }
        if !mismatches.is_empty() {
            failures.push(format!("{name}: {}", mismatches.join(", ")));
        }
        checked += 1;
    }

    assert!(
        failures.is_empty(),
        "substrate conformance drift ({} scenarios, {} failed):\n{}",
        checked,
        failures.len(),
        failures.join("\n")
    );
}
