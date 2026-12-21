//! Cross-Trunk evidence slice 1 (projection): fold isolation, `external`
//! standing, local staleness/graph isolation, and checkpoint round-trips.

use bonsai_projection::activity::{recent_activity, ActivityOpts};
use bonsai_projection::checkpoint::{
    fold_to_json, load_checkpoint, save_checkpoint, verify_checkpoint,
};
use bonsai_projection::fold::fold;
use bonsai_projection::kgraph::knowledge_graph;
use bonsai_projection::stale::{link_staleness, stale_evidence};
use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::{ArtifactKind, FactKind};
use bonsai_substrate::identity::{canonical_json, claim_id};
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::{json, Value};

fn open(name: &str) -> (Log, Cas) {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "bonsai-rs-proj-cross-trunk-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    let cas = Cas::local(p.join("cas"));
    let log = Log::new(p.join("log.db"), cas.clone());
    (log, cas)
}

fn accept(result: AppendResult) -> String {
    match result {
        AppendResult::Accept(a) => a.event.hash,
        AppendResult::Reject(r) => panic!("expected accept, got {:?}: {:?}", r.reason, r.detail),
    }
}

fn local_ptr(hash: &str, length: usize) -> Value {
    json!({"hash": hash, "offset": 0, "length": length})
}

fn foreign_ptr(hash: &str, length: usize, trunk: &str) -> Value {
    json!({"hash": hash, "offset": 0, "length": length, "trunk": trunk})
}

fn arrive(
    log: &mut Log,
    cas: &Cas,
    text: &str,
    kind: Option<&str>,
    supersedes: Option<&str>,
) -> String {
    let digest = cas.put(text.as_bytes());
    let mut payload = json!({"sha256": digest, "size": text.len()});
    if let Some(k) = kind {
        payload["kind"] = json!(k);
    }
    if let Some(s) = supersedes {
        payload["supersedes"] = json!(s);
    }
    accept(log.append(
        &json!({"type": "artifact-arrived", "payload": payload}),
        "human",
    ));
    digest
}

fn add_belief(log: &mut Log, cas: &Cas, text: &str) -> String {
    let digest = cas.put(text.as_bytes());
    accept(log.append(
        &json!({"type": "belief-added", "payload": {"sha256": digest}}),
        "human",
    ));
    digest
}

fn add_link(log: &mut Log, claim: &str, target: Value, relation: &str) {
    accept(log.append(
        &json!({
            "type": "link",
            "payload": {"claim": claim, "target": target, "relation": relation},
        }),
        "human",
    ));
}

fn add_value_fact(log: &mut Log, claim: &str, cites: Vec<Value>) -> String {
    accept(log.append(
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": claim,
                "kind": "value",
                "value": 1,
                "cites": cites,
            },
        }),
        "human",
    ));
    claim_id(claim)
}

#[test]
fn fold_belief_standing_order() {
    let (mut log, cas) = open("standing");
    let art = arrive(&mut log, &cas, "evidence", Some("note"), None);
    let b_local = add_belief(&mut log, &cas, "belief local support");
    let b_external = add_belief(&mut log, &cas, "belief external support");
    let b_both = add_belief(&mut log, &cas, "belief local and external");
    let b_other = add_belief(&mut log, &cas, "belief contradicts");
    let b_none = add_belief(&mut log, &cas, "belief hypothesis");

    add_link(&mut log, &b_local, local_ptr(&art, 1), "supports");
    add_link(
        &mut log,
        &b_external,
        foreign_ptr(&"e".repeat(64), 4, "other"),
        "supports",
    );
    add_link(&mut log, &b_both, local_ptr(&art, 1), "supports");
    add_link(
        &mut log,
        &b_both,
        foreign_ptr(&"e".repeat(64), 4, "other"),
        "supports",
    );
    add_link(&mut log, &b_other, local_ptr(&art, 1), "contradicts");

    let folded = fold(&log, None);
    assert_eq!(folded.beliefs[&b_local].standing, "substantiated");
    assert_eq!(folded.beliefs[&b_external].standing, "external");
    assert_eq!(folded.beliefs[&b_both].standing, "substantiated");
    assert_eq!(folded.beliefs[&b_other].standing, "unsubstantiated");
    assert_eq!(folded.beliefs[&b_none].standing, "hypothesis");
}

#[test]
fn digest_collision_does_not_leak_across_trunks() {
    let (mut log, cas) = open("collision");
    // Local artifact D. Local cites are recorded while D is current; then D2
    // supersedes D so D becomes locally stale.
    let d_old = arrive(&mut log, &cas, "collision v1", Some("note"), None);
    accept(log.append(
        &json!({
            "type": "sensitivity-mark",
            "payload": {"target": d_old, "level": "private"},
        }),
        "human",
    ));

    let b_foreign = add_belief(&mut log, &cas, "collision foreign belief");
    let b_local = add_belief(&mut log, &cas, "collision local belief");
    add_link(
        &mut log,
        &b_foreign,
        foreign_ptr(&d_old, 4, "other"),
        "supports",
    );
    add_link(&mut log, &b_local, local_ptr(&d_old, 4), "supports");

    let cid_foreign = add_value_fact(
        &mut log,
        "collision.foreign",
        vec![foreign_ptr(&d_old, 4, "other")],
    );
    let cid_local = add_value_fact(&mut log, "collision.local", vec![local_ptr(&d_old, 4)]);

    let d_new = arrive(&mut log, &cas, "collision v2", Some("note"), Some(&d_old));

    let folded = fold(&log, None);

    // Support standing: the foreign pointer names the same digest D, but it is
    // not local support; the local pointer still substantiates.
    assert_eq!(folded.beliefs[&b_foreign].standing, "external");
    assert_eq!(folded.beliefs[&b_local].standing, "substantiated");

    // Sensitivity: propagation reaches only the local pointer's dependents.
    assert!(folded.sensitivity.contains_key(&b_local));
    assert!(!folded.sensitivity.contains_key(&b_foreign));
    assert!(folded.sensitivity.contains_key(&cid_local));
    assert!(!folded.sensitivity.contains_key(&cid_foreign));

    // Link target kind: foreign links do not pick up the local artifact kind.
    let link_for = |claim: &str| {
        folded
            .links
            .iter()
            .find(|l| l.claim == claim)
            .unwrap_or_else(|| panic!("missing link for {claim}"))
    };
    assert_eq!(link_for(&b_local).target_kind, Some(ArtifactKind::Note));
    assert_eq!(link_for(&b_foreign).target_kind, None);

    // Local staleness: the foreign pointer is never looked up locally.
    assert_eq!(
        link_staleness(&folded, link_for(&b_foreign)),
        (false, Vec::new())
    );
    assert_eq!(
        link_staleness(&folded, link_for(&b_local)),
        (true, vec![d_new.clone()])
    );

    // stale_evidence: neither foreign link nor foreign fact cite produces a row,
    // while the local equivalents (pointing at stale D) do.
    let report = stale_evidence(&log, &folded);
    let rows = report["rows"].as_array().unwrap();
    let has_row = |claim: &str, target: &str| {
        rows.iter()
            .any(|r| r["claim"] == claim && r["target"] == target)
    };
    assert!(has_row(&b_local, &d_old));
    assert!(!has_row(&b_foreign, &d_old));
    assert!(has_row(&cid_local, &d_old));
    assert!(!has_row(&cid_foreign, &d_old));

    // kgraph: the foreign edges point at an external node, never the local
    // artifact node (and no missing stub is invented for them).
    let g = knowledge_graph(&folded, true);
    let nodes = g["nodes"].as_array().unwrap();
    let ext_id = format!("xtrunk:other:{d_old}");
    let ext = nodes
        .iter()
        .find(|n| n["id"] == ext_id.as_str())
        .expect("external node for foreign target");
    assert_eq!(ext["kind"], "external");
    assert_eq!(ext["trunk"], "other");
    assert_eq!(ext["digest"], d_old);
    assert!(ext.get("sensitivity").is_none());
    assert!(ext.get("source_uri").is_none());
    assert!(ext.get("excerpt").is_none());

    let edges = g["edges"].as_array().unwrap();
    let edge_exists = |kind: &str, source: String, target: String| {
        edges
            .iter()
            .any(|e| e["kind"] == kind && e["source"] == source && e["target"] == target)
    };
    assert!(edge_exists(
        "supports",
        format!("belief:{b_foreign}"),
        ext_id.clone()
    ));
    assert!(edge_exists(
        "supports",
        format!("belief:{b_local}"),
        format!("artifact:{d_old}")
    ));
    assert!(edge_exists(
        "cites",
        format!("fact:value:{cid_foreign}"),
        ext_id.clone()
    ));
    assert!(edge_exists(
        "cites",
        format!("fact:value:{cid_local}"),
        format!("artifact:{d_old}")
    ));
    assert!(!nodes
        .iter()
        .any(|n| n["id"] == format!("missing:{d_old}").as_str()));
}

#[test]
fn checkpoints_round_trip_local_and_foreign_pointers() {
    // --- Local-only checkpoint: bytes unchanged, no trunk key anywhere. ---
    let (mut log, cas) = open("checkpoint-local");
    let art = arrive(&mut log, &cas, "checkpoint artifact", Some("note"), None);
    let belief = add_belief(&mut log, &cas, "checkpoint belief");
    add_link(&mut log, &belief, local_ptr(&art, 4), "supports");
    let cid_local = add_value_fact(&mut log, "checkpoint.local", vec![local_ptr(&art, 4)]);
    // A fact with no cites, used below to prove malformed cites hard-fail.
    accept(log.append(
        &json!({
            "type": "fact-added",
            "payload": {"claim": "checkpoint.note", "kind": "name", "value": "SomeTopic"},
        }),
        "human",
    ));

    let folded = fold(&log, None);
    let json_fold = fold_to_json(&folded);
    for link in json_fold["links"].as_array().unwrap() {
        let target = link["target"].as_object().unwrap();
        assert_eq!(target.len(), 3);
        assert!(!target.contains_key("trunk"));
    }
    let local_fact = json_fold["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim_id"] == cid_local.as_str())
        .unwrap();
    let cite = local_fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 3);
    assert!(!cite.contains_key("trunk"));

    let head = log.head().unwrap();
    let cp = save_checkpoint(&folded, &head.hash);
    assert!(
        !String::from_utf8_lossy(&cp).contains("\"trunk\""),
        "local checkpoint must not carry a trunk key"
    );
    assert!(verify_checkpoint(&cp, &log));
    let loaded = load_checkpoint(&cp, &log).unwrap();
    assert_eq!(
        canonical_json(&fold_to_json(&loaded)).unwrap(),
        canonical_json(&json_fold).unwrap()
    );

    // Malformed fact-cite pointers hard-fail fold_from_json (verify_checkpoint
    // returns false), just like malformed link targets. The mutated fact has
    // no cites in the real fold; the old lenient filter_map would have dropped
    // a malformed pointer and still verified.
    for bad_pointer in [
        json!({"hash": art, "offset": 0, "length": 1, "trunk": null}),
        json!({"hash": art, "offset": 0, "length": 1, "extra": true}),
    ] {
        let mut doc: Value = serde_json::from_slice(&cp).unwrap();
        let facts = doc["fold"]["facts"].as_array_mut().unwrap();
        let note_fact = facts.iter_mut().find(|f| f["kind"] == "name").unwrap();
        note_fact["cites"] = json!([bad_pointer]);
        let bytes = canonical_json(&doc).unwrap();
        assert!(
            !verify_checkpoint(&bytes, &log),
            "malformed fact cite must fail fold_from_json"
        );
    }

    let mut doc: Value = serde_json::from_slice(&cp).unwrap();
    doc["fold"]["links"][0]["target"]["trunk"] = json!(null);
    let bytes = canonical_json(&doc).unwrap();
    assert!(
        !verify_checkpoint(&bytes, &log),
        "malformed link target must fail fold_from_json"
    );

    // --- External pointers: round-trip with trunk and external standing. ---
    let (mut log, cas) = open("checkpoint-foreign");
    let belief_ext = add_belief(&mut log, &cas, "checkpoint external belief");
    add_link(
        &mut log,
        &belief_ext,
        foreign_ptr(&"c".repeat(64), 4, "other"),
        "supports",
    );
    let cid_ext = add_value_fact(
        &mut log,
        "checkpoint.external",
        vec![foreign_ptr(&"d".repeat(64), 4, "other")],
    );

    let folded = fold(&log, None);
    assert_eq!(folded.beliefs[&belief_ext].standing, "external");
    let json_fold = fold_to_json(&folded);
    assert_eq!(
        json_fold["beliefs"][&belief_ext]["standing"], "external",
        "external standing is a plain string in the checkpoint"
    );
    let link_target = json_fold["links"][0]["target"].as_object().unwrap();
    assert_eq!(link_target.len(), 4);
    assert_eq!(link_target["trunk"], "other");
    let ext_fact = json_fold["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim_id"] == cid_ext.as_str())
        .unwrap();
    let ext_cite = ext_fact["cites"][0].as_object().unwrap();
    assert_eq!(ext_cite.len(), 4);
    assert_eq!(ext_cite["trunk"], "other");

    let head = log.head().unwrap();
    let cp = save_checkpoint(&folded, &head.hash);
    assert!(verify_checkpoint(&cp, &log));
    let loaded = load_checkpoint(&cp, &log).unwrap();
    assert_eq!(
        loaded.links[0].target.trunk.as_deref(),
        Some("other"),
        "link target trunk survives the checkpoint"
    );
    let loaded_fact = loaded
        .facts
        .get(&(FactKind::Value, cid_ext.clone()))
        .expect("external fact survives checkpoint");
    let loaded_cites = loaded_fact
        .cites
        .as_ref()
        .expect("cites survive checkpoint");
    assert_eq!(loaded_cites[0].trunk.as_deref(), Some("other"));
    assert_eq!(
        canonical_json(&fold_to_json(&loaded)).unwrap(),
        canonical_json(&json_fold).unwrap()
    );
}

fn assert_endpoints_exist(g: &Value) {
    let ids: std::collections::HashSet<&str> = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    for edge in g["edges"].as_array().unwrap() {
        let source = edge["source"].as_str().unwrap();
        let target = edge["target"].as_str().unwrap();
        assert!(ids.contains(source), "edge source {source:?} is not a node");
        assert!(ids.contains(target), "edge target {target:?} is not a node");
    }
}

#[test]
fn activity_keeps_local_and_foreign_links_distinct() {
    let (mut log, cas) = open("activity-link-key");
    let art = arrive(&mut log, &cas, "activity target", Some("note"), None);
    let claim = add_belief(&mut log, &cas, "activity link claim");
    add_link(&mut log, &claim, local_ptr(&art, 1), "supports");
    add_link(&mut log, &claim, foreign_ptr(&art, 1, "other"), "supports");

    let folded = fold(&log, None);
    let opts = ActivityOpts {
        since: "2000-01-01".to_string(),
        types: vec!["link".to_string()],
        ..ActivityOpts::default()
    };
    let report = recent_activity(&log, &folded, &opts).unwrap();
    assert_eq!(report["counts"]["links"], 2);
    let items = report["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let local_key = format!("link:{claim}:{art}");
    let foreign_key = format!("link:{claim}:other:{art}");
    let mut groups: Vec<&str> = items.iter().map(|i| i["group"].as_str().unwrap()).collect();
    groups.sort();
    let mut expected = vec![local_key.as_str(), foreign_key.as_str()];
    expected.sort();
    assert_eq!(groups, expected);
    for item in items {
        assert_eq!(item["type"], "link");
        assert_eq!(
            item["events"], 1,
            "local and foreign links must not collapse"
        );
    }

    // A local-only log keeps the exact legacy key.
    let (mut local_log, cas) = open("activity-link-key-local");
    let local_art = arrive(&mut local_log, &cas, "local target", Some("note"), None);
    let local_claim = add_belief(&mut local_log, &cas, "local claim");
    add_link(
        &mut local_log,
        &local_claim,
        local_ptr(&local_art, 1),
        "supports",
    );
    let local_folded = fold(&local_log, None);
    let local_report = recent_activity(&local_log, &local_folded, &opts).unwrap();
    assert_eq!(local_report["counts"]["links"], 1);
    assert_eq!(
        local_report["items"][0]["group"],
        format!("link:{local_claim}:{local_art}")
    );
}

#[test]
fn kgraph_foreign_targets_are_external_nodes() {
    let (mut log, cas) = open("kgraph-external");
    let belief = add_belief(&mut log, &cas, "kgraph external belief");
    let link_digest = "1".repeat(64);
    let cite_digest = "2".repeat(64);
    add_link(
        &mut log,
        &belief,
        foreign_ptr(&link_digest, 4, "other"),
        "supports",
    );
    let cid = add_value_fact(
        &mut log,
        "kgraph.external",
        vec![foreign_ptr(&cite_digest, 4, "third")],
    );

    let folded = fold(&log, None);
    let g = knowledge_graph(&folded, true);
    assert_endpoints_exist(&g);
    let nodes = g["nodes"].as_array().unwrap();
    let node = |id: &str| {
        nodes
            .iter()
            .find(|n| n["id"] == id)
            .unwrap_or_else(|| panic!("missing node {id}"))
    };

    let link_node = node(&format!("xtrunk:other:{link_digest}"));
    assert_eq!(link_node["kind"], "external");
    assert_eq!(link_node["trunk"], "other");
    assert_eq!(link_node["digest"], link_digest);
    assert!(link_node.get("sensitivity").is_none());
    assert!(link_node.get("source_uri").is_none());
    assert!(link_node.get("excerpt").is_none());

    let cite_node = node(&format!("xtrunk:third:{cite_digest}"));
    assert_eq!(cite_node["kind"], "external");
    assert_eq!(cite_node["trunk"], "third");
    assert_eq!(cite_node["digest"], cite_digest);

    // Neither is rendered as a local artifact/belief or a missing stub.
    for id in [
        format!("missing:{link_digest}"),
        format!("artifact:{link_digest}"),
        format!("belief:{link_digest}"),
        format!("missing:{cite_digest}"),
        format!("artifact:{cite_digest}"),
    ] {
        assert!(
            !nodes.iter().any(|n| n["id"] == id.as_str()),
            "unexpected local/missing node {id}"
        );
    }

    let edges = g["edges"].as_array().unwrap();
    assert!(edges.iter().any(|e| {
        e["kind"] == "supports"
            && e["source"] == format!("belief:{belief}")
            && e["target"] == format!("xtrunk:other:{link_digest}")
    }));
    assert!(edges.iter().any(|e| {
        e["kind"] == "cites"
            && e["source"] == format!("fact:value:{cid}")
            && e["target"] == format!("xtrunk:third:{cite_digest}")
    }));
}
