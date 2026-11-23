//! The Phase 4 conformance gate: the Rust retrieval must reproduce the
//! search/recall (`queries`) portion of every golden, including BM25F scores to
//! six decimals and hit snippets.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use bonsai_projection::fold::fold;
use bonsai_retrieval::recall::recall_result;
use bonsai_retrieval::search::{search, Hit};
use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::RejectReason;
use bonsai_substrate::identity::{canonical_json, claim_id};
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
    p.push(format!("bonsai-retr-conformance-{}-{name}", std::process::id()));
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
            let digest = cas.put(spec.as_str().unwrap().as_bytes());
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

fn str_set<'a>(args: &'a Value, key: &str) -> Option<HashSet<&'a str>> {
    args.get(key).and_then(Value::as_array).map(|a| {
        a.iter().map(|v| v.as_str().unwrap()).collect()
    })
}

fn hit_json(h: &Hit) -> Value {
    json!({
        "type": h.r#type,
        "seq": h.seq,
        "matched_field": h.matched_field,
        "snippet": h.snippet,
        "digest": h.digest,
        "claim": h.claim,
        "claim_id": h.claim_id,
        "topic_id": h.topic_id,
        "standing": h.standing,
        "value": h.value,
        "name": h.name,
        "source_uri": h.source_uri,
        "kind": h.kind,
        "sensitivity": h.sensitivity,
        "origin": h.origin,
        "authority": h.authority,
        "approved_by": h.approved_by,
    })
}

fn canon_eq(a: &Value, b: &Value) -> bool {
    canonical_json(a).ok() == canonical_json(b).ok()
}

fn run_queries(log: &Log, folded: &bonsai_projection::fold::Fold, queries: &Value) -> Value {
    let resolve = |digest: &str| log.cas().get(digest).ok();
    let mut out = Vec::new();
    for entry in queries.as_array().unwrap_or(&vec![]) {
        if let Some(args) = entry.get("search") {
            let query = args["query"].as_str().unwrap();
            let only = str_set(args, "only");
            let kinds = str_set(args, "kinds");
            let origins = str_set(args, "origins");
            let approved = args.get("approved").and_then(Value::as_bool);
            let match_ = args.get("match").and_then(Value::as_str).unwrap_or("terms");
            let any_terms = args.get("any_terms").and_then(Value::as_bool).unwrap_or(false);
            let case_sensitive = args.get("case_sensitive").and_then(Value::as_bool).unwrap_or(false);
            let hits = search(
                folded,
                &resolve,
                query,
                only.as_ref(),
                kinds.as_ref(),
                origins.as_ref(),
                approved,
                match_,
                any_terms,
                case_sensitive,
            );
            out.push(json!({
                "arm": "search",
                "args": args,
                "hits": hits.iter().map(hit_json).collect::<Vec<_>>(),
            }));
        } else if let Some(args) = entry.get("recall") {
            let query = args["query"].as_str().unwrap();
            let only = str_set(args, "only");
            let kinds = str_set(args, "kinds");
            let require_all = args.get("require_all").and_then(Value::as_bool).unwrap_or(false);
            let result = recall_result(folded, &resolve, query, only.as_ref(), kinds.as_ref(), require_all);
            out.push(json!({
                "arm": "recall",
                "args": args,
                "stats": {
                    "documents": result.stats.documents,
                    "average_length": result.stats.average_length,
                    "document_frequency": result.stats.document_frequency,
                    "corpus_bytes": result.stats.corpus_bytes,
                    "max_document_bytes": result.stats.max_document_bytes,
                },
                "results": result.results.iter().map(|r| json!({
                    "score": r.score,
                    "matched_terms": r.matched_terms,
                    "hit": hit_json(&r.hit),
                })).collect::<Vec<_>>(),
            }));
        }
    }
    Value::Array(out)
}

#[test]
fn retrieval_reproduces_query_goldens() {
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
        let (log, scenario) = replay(&scenario_path);
        let folded = fold(&log, None);
        if let Some(queries) = scenario.get("queries") {
            let current = run_queries(&log, &folded, queries);
            let golden_queries = golden["queries"].as_array().unwrap();
            if current.as_array().unwrap().len() != golden_queries.len() {
                failures.push(format!("{name}: query count"));
                continue;
            }
            for (i, (c, g)) in current.as_array().unwrap().iter().zip(golden_queries).enumerate() {
                if !canon_eq(c, g) {
                    failures.push(format!("{name}: queries[{i}]"));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "retrieval conformance drift:\n{}",
        failures.join("\n")
    );
}
