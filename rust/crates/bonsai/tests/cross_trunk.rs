//! Cross-Trunk evidence slice 2: facade resolver, CLI writes/reads, and
//! `verify --cross-trunk`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use bonsai::cross::{CrossResolver, CrossStatus, DanglingReason, ResolveContext};
use bonsai::ops::gone_rows;
use bonsai::{AppendResult, Contract};
use bonsai_substrate::events::LinkRelation;
use bonsai_substrate::identity::{claim_id, Span};
use serde_json::{json, Value};

static COUNTER: AtomicU32 = AtomicU32::new(0);
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct Rig {
    base: PathBuf,
    cfg: PathBuf,
    work: PathBuf,
    other: PathBuf,
    missing: PathBuf,
    vault: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Rig {
    fn new() -> Rig {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "bonsai-cross-trunk-s2-{}-{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&base);
        let cfg = base.join("cfg");
        let work = base.join("work");
        let other = base.join("other");
        let missing = base.join("missing-store");
        let vault = base.join("vault");
        fs::create_dir_all(cfg.join("bonsai")).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&other).unwrap();
        let rig = Rig {
            base,
            cfg,
            work,
            other,
            missing,
            vault,
        };
        rig.write_registry(&[]);
        rig
    }

    fn registry_path(&self) -> PathBuf {
        self.cfg.join("bonsai").join("trunks.json")
    }

    fn registry_doc(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.registry_path()).unwrap()).unwrap()
    }

    fn write_registry_doc(&self, doc: &Value) {
        fs::write(self.registry_path(), doc.to_string()).unwrap();
    }

    fn set_aliases(&self, aliases: Value) {
        let mut doc = self.registry_doc();
        doc["aliases"] = aliases;
        self.write_registry_doc(&doc);
    }

    fn write_registry(&self, extras: &[(&str, &Path)]) {
        let mut trunks = serde_json::Map::new();
        trunks.insert("work".into(), json!(self.work.display().to_string()));
        trunks.insert("other".into(), json!(self.other.display().to_string()));
        trunks.insert("missing".into(), json!(self.missing.display().to_string()));
        for (name, path) in extras {
            trunks.insert((*name).into(), json!(path.display().to_string()));
        }
        let registry = json!({
            "current": "work",
            "trunks": trunks,
            "roots": { "work": { "vault": self.vault.display().to_string() } },
        });
        fs::write(self.registry_path(), registry.to_string()).unwrap();
    }

    fn write_registry_citable(&self, extras: &[(&str, &Path)], citable: Value) {
        let mut trunks = serde_json::Map::new();
        trunks.insert("work".into(), json!(self.work.display().to_string()));
        trunks.insert("other".into(), json!(self.other.display().to_string()));
        trunks.insert("missing".into(), json!(self.missing.display().to_string()));
        for (name, path) in extras {
            trunks.insert((*name).into(), json!(path.display().to_string()));
        }
        let registry = json!({
            "current": "work",
            "trunks": trunks,
            "roots": { "work": { "vault": self.vault.display().to_string() } },
            "citable": citable,
        });
        fs::write(self.registry_path(), registry.to_string()).unwrap();
    }

    fn open_work(&self) -> Contract {
        Contract::open(&self.work)
    }

    fn open_other(&self) -> Contract {
        Contract::open(&self.other)
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        self.run_env(args, &[])
    }

    fn run_env(&self, args: &[&str], envs: &[(&str, &str)]) -> (i32, String, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bonsai"));
        cmd.env("XDG_CONFIG_HOME", &self.cfg)
            .env_remove("BONSAI_ROOT")
            .env_remove("BONSAI_TRUNK")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let out = cmd.output().expect("spawn bonsai");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn set_xdg(&self) {
        std::env::set_var("XDG_CONFIG_HOME", &self.cfg);
    }
}

fn accept(c: &mut Contract, event: &Value, author: &str) -> String {
    match c.append(event, author) {
        AppendResult::Accept(a) => a.event.hash,
        AppendResult::Reject(r) => panic!("expected accept, got {:?}: {:?}", r.reason, r.detail),
    }
}

fn arrive(c: &mut Contract, text: &str, uri: Option<&str>, supersedes: Option<&str>) -> String {
    let digest = c.put(text.as_bytes());
    let mut payload = json!({"sha256": digest, "size": text.len()});
    if let Some(uri) = uri {
        payload["source_uri"] = json!(uri);
    }
    if let Some(sup) = supersedes {
        payload["supersedes"] = json!(sup);
    }
    accept(
        c,
        &json!({"type": "artifact-arrived", "payload": payload}),
        "human",
    );
    digest
}

fn add_belief(c: &mut Contract, text: &str) -> String {
    let digest = c.put(text.as_bytes());
    accept(
        c,
        &json!({"type": "belief-added", "payload": {"sha256": digest}}),
        "human",
    );
    digest
}

fn add_link(c: &mut Contract, claim: &str, target: Span, relation: &str) -> String {
    accept(
        c,
        &json!({
            "type": "link",
            "payload": {
                "claim": claim,
                "target": target.to_pointer(),
                "relation": relation,
            }
        }),
        "human",
    )
}

fn foreign(hash: &str, offset: usize, length: usize, trunk: &str) -> Span {
    Span::foreign(hash.to_string(), offset, length, trunk.to_string()).unwrap()
}

fn local(hash: &str, offset: usize, length: usize) -> Span {
    Span::new(hash.to_string(), offset, length).unwrap()
}

fn mark(c: &mut Contract, digest: &str, level: Option<&str>) {
    let mut payload = json!({"target": digest});
    if let Some(level) = level {
        payload["level"] = json!(level);
    }
    accept(
        c,
        &json!({"type": "sensitivity-mark", "payload": payload}),
        "root",
    );
}

fn events_len(c: &Contract) -> usize {
    c.log().events().len()
}

fn pending_proposals(rig: &Rig) -> Vec<String> {
    let (code, out, err) = rig.run(&["--trunk", "work", "queue", "--json"]);
    assert_eq!(code, 0, "queue failed: err={err}");
    let queue: Value = serde_json::from_str(out.trim()).unwrap();
    queue["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["proposal"].as_str().unwrap().to_string())
        .collect()
}

fn batch_token(out: &str) -> String {
    out.lines()
        .find_map(|line| line.strip_prefix("batch token: "))
        .expect("batch token line")
        .trim()
        .to_string()
}

fn tree_snapshot(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                out.push((rel, None));
                walk(root, &path, out);
            } else {
                out.push((rel, Some(fs::read(&path).unwrap())));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

// ---------------------------------------------------------------- resolver

#[test]
fn resolver_statuses_against_two_trunks() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let live = arrive(&mut other, "alpha beta gamma", Some("vault/doc.md"), None);
    let old = arrive(&mut other, "old version", Some("vault/old.md"), None);
    let new = arrive(&mut other, "new version", Some("vault/old.md"), Some(&old));
    let belief = add_belief(&mut other, "other trunk belief");
    let withdrawn = arrive(&mut other, "withdrawn body", None, None);
    let withdrawn_event = other
        .log()
        .events()
        .into_iter()
        .find(|e| {
            e.event_type == bonsai_substrate::events::EventType::ArtifactArrived
                && e.payload.get("sha256").and_then(Value::as_str) == Some(withdrawn.as_str())
        })
        .unwrap()
        .hash;
    accept(
        &mut other,
        &json!({"type": "withdraw", "payload": {"target": withdrawn_event, "reason": "replaced"}}),
        "human",
    );

    let registry_path = rig.registry_path();
    let resolver = CrossResolver::from_registry_path(Some(registry_path.clone())).unwrap();

    // Resolved: live artifact, in-bounds span; excerpt comes from the cited CAS.
    let res = resolver.resolve(&foreign(&live, 0, 5, "other"), ResolveContext::fact_cite());
    assert_eq!(res.status, CrossStatus::Resolved);
    assert_eq!(res.target_kind, Some("artifact"));
    assert_eq!(res.target_uri.as_deref(), Some("vault/doc.md"));
    assert_eq!(res.excerpt.as_deref(), Some("alpha"));
    assert!(res.span_readable);

    // Contradicts may target a live belief; supports only a live artifact.
    let res = resolver.resolve(
        &foreign(&belief, 0, 5, "other"),
        ResolveContext::contradicts(),
    );
    assert_eq!(res.status, CrossStatus::Resolved);
    assert_eq!(res.target_kind, Some("belief"));
    let res = resolver.resolve(&foreign(&belief, 0, 5, "other"), ResolveContext::supports());
    assert_eq!(res.status, CrossStatus::TargetDead);

    // Drifted-stale: superseded target names its citable current head.
    let res = resolver.resolve(&foreign(&old, 0, 3, "other"), ResolveContext::supports());
    assert_eq!(res.status, CrossStatus::DriftedStale);
    assert_eq!(res.current_heads, vec![new.clone()]);
    // A historical link waives currency for a live superseded target.
    let res = resolver.resolve(
        &foreign(&old, 0, 3, "other"),
        ResolveContext::Link {
            relation: LinkRelation::Supports,
            historical: true,
        },
    );
    assert_eq!(res.status, CrossStatus::Resolved);

    // Withdrawn target exists in the Trunk but is not current -> drifted-stale.
    let res = resolver.resolve(
        &foreign(&withdrawn, 0, 3, "other"),
        ResolveContext::supports(),
    );
    assert_eq!(res.status, CrossStatus::DriftedStale);
    assert!(res.detail.as_deref().unwrap_or("").contains("withdrawn"));

    // Target-dead: missing digest, and out-of-bounds span on a live target.
    let res = resolver.resolve(
        &foreign(&"a".repeat(64), 0, 1, "other"),
        ResolveContext::fact_cite(),
    );
    assert_eq!(res.status, CrossStatus::TargetDead);
    let res = resolver.resolve(
        &foreign(&live, 999, 5, "other"),
        ResolveContext::fact_cite(),
    );
    assert_eq!(res.status, CrossStatus::TargetDead);
    assert!(res.detail.as_deref().unwrap_or("").contains("span"));

    // Dangling: unregistered Trunk and missing store path (never created).
    let res = resolver.resolve(&foreign(&live, 0, 5, "nope"), ResolveContext::fact_cite());
    assert_eq!(res.status, CrossStatus::Dangling);
    assert_eq!(res.dangling, Some(DanglingReason::TrunkUnregistered));
    let res = resolver.resolve(
        &foreign(&live, 0, 5, "missing"),
        ResolveContext::fact_cite(),
    );
    assert_eq!(res.status, CrossStatus::Dangling);
    assert_eq!(res.dangling, Some(DanglingReason::StoreMissing));
    assert!(
        !rig.missing.exists(),
        "resolver must not create a missing store"
    );

    // access-denied (best effort): an unreadable log.db.
    let denied = rig.base.join("denied");
    fs::create_dir_all(&denied).unwrap();
    let mut denied_c = Contract::open(&denied);
    arrive(&mut denied_c, "denied body", None, None);
    drop(denied_c);
    let db = denied.join("log.db");
    fs::set_permissions(&db, fs::Permissions::from_mode(0o000)).unwrap();
    rig.write_registry(&[("denied", &denied)]);
    let resolver = CrossResolver::from_registry_path(Some(registry_path)).unwrap();
    let res = resolver.resolve(&foreign(&live, 0, 5, "denied"), ResolveContext::fact_cite());
    let _ = fs::set_permissions(&db, fs::Permissions::from_mode(0o644));
    if res.status == CrossStatus::Dangling {
        assert_eq!(res.dangling, Some(DanglingReason::AccessDenied));
    } else {
        // Running as a privileged user can bypass mode bits; do not fail then.
        assert_eq!(res.status, CrossStatus::TargetDead);
    }
}

// ------------------------------------------------------------ CLI writes

#[test]
fn cli_cross_trunk_cite_and_fact_and_self_canonicalization() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let other_digest = arrive(&mut other, "cited body text", Some("vault/cited.md"), None);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "work claim");
    let local_digest = arrive(&mut work, "local body", Some("vault/local.md"), None);
    drop(work);
    drop(other);

    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &other_digest,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    // URI target resolved to the current head in the cited fold.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        "vault/cited.md",
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let fact_claim = "cross.claim";
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        fact_claim,
        "value",
        "1",
        "--cite",
        &format!("other:{other_digest}:0:6"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    // Self-Trunk canonicalizes to the local 3-key pointer.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &local_digest,
        "--target-trunk",
        "work",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let self_fact = "self.claim";
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        self_fact,
        "value",
        "1",
        "--cite",
        &format!("work:{local_digest}"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let work = rig.open_work();
    let folded = work.fold_json(None);
    let links = folded["links"].as_array().unwrap();
    let foreign_links: Vec<&Value> = links
        .iter()
        .filter(|l| l["target"].get("trunk").is_some())
        .collect();
    assert_eq!(foreign_links.len(), 2, "fold={folded}");
    for link in &foreign_links {
        let target = link["target"].as_object().unwrap();
        assert_eq!(target.len(), 4);
        assert_eq!(target["trunk"], "other");
        assert_eq!(target["hash"], other_digest.as_str());
    }
    let self_link = links
        .iter()
        .find(|l| l["target"]["hash"] == local_digest.as_str())
        .expect("self link");
    let self_target = self_link["target"].as_object().unwrap();
    assert_eq!(self_target.len(), 3);
    assert!(!self_target.contains_key("trunk"));

    let facts = folded["facts"].as_array().unwrap();
    let foreign_claim_id = claim_id(fact_claim);
    let fact = facts
        .iter()
        .find(|f| f["claim_id"] == foreign_claim_id.as_str())
        .unwrap();
    let cite = fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 4);
    assert_eq!(cite["trunk"], "other");
    assert_eq!(cite["offset"], 0);
    assert_eq!(cite["length"], 6);

    let self_claim_id = claim_id(self_fact);
    let self_fact_json = facts
        .iter()
        .find(|f| f["claim_id"] == self_claim_id.as_str())
        .unwrap();
    let self_cite = self_fact_json["cites"][0].as_object().unwrap();
    assert_eq!(self_cite.len(), 3);
    assert!(!self_cite.contains_key("trunk"));
}

// -------------------------------------------------------- write validation

#[test]
fn cli_validation_failures_append_nothing() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let old = arrive(&mut other, "version one", None, None);
    let new = arrive(&mut other, "version two", None, Some(&old));
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "validation claim");
    drop(work);

    let before = events_len(&rig.open_work());
    let zero = "0".repeat(64);

    // Missing target / stale target / out-of-bounds / unregistered / missing store.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &zero,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("other") && err.contains("target-dead"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &old,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("other") && err.contains("drifted-stale"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &new,
        "--target-trunk",
        "other",
        "--offset",
        "999",
        "--length",
        "5",
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("other") && err.contains("span out of bounds"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &new,
        "--target-trunk",
        "nope",
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("nope") && err.contains("trunk-unregistered"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &new,
        "--target-trunk",
        "missing",
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("missing") && err.contains("store-missing"),
        "err={err}"
    );
    assert!(
        !rig.missing.exists(),
        "failed prepare must not create the store"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    // Fact cites: missing / stale / out-of-bounds / unregistered all append nothing.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "bad.missing",
        "value",
        "1",
        "--cite",
        &format!("other:{zero}"),
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("other") && err.contains("target-dead"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "bad.stale",
        "value",
        "1",
        "--cite",
        &format!("other:{old}"),
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("other") && err.contains("drifted-stale"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "bad.span",
        "value",
        "1",
        "--cite",
        &format!("other:{new}:999:5"),
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("other") && err.contains("span out of bounds"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "bad.trunk",
        "value",
        "1",
        "--cite",
        &format!("nope:{new}"),
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("nope") && err.contains("trunk-unregistered"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    // A deliberate historical link to the superseded version succeeds.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &old,
        "--target-trunk",
        "other",
        "--historical",
        "--text",
        "old version",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let folded = rig.open_work().fold_json(None);
    let link = folded["links"].as_array().unwrap().last().unwrap();
    assert_eq!(link["target"]["trunk"], "other");
    assert_eq!(link["target"]["hash"], old.as_str());
}

// ------------------------------------------------------------ sensitivity

#[test]
fn sensitivity_guardrail_and_allow_override() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let secret = arrive(&mut other, "secret data", None, None);
    mark(&mut other, &secret, Some("private"));
    let unlevelled = arrive(&mut other, "unlevelled secret", None, None);
    mark(&mut other, &unlevelled, None);
    let public = arrive(&mut other, "public data", None, None);
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "sensitive claim");
    drop(work);

    let before = events_len(&rig.open_work());

    // Marked target refused by default; wording names the Trunk + override.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &secret,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("other") && err.contains("sensitive") && err.contains("--allow-sensitive"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    // Human/root may override.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &secret,
        "--target-trunk",
        "other",
        "--allow-sensitive",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    // An agent may never pass --allow-sensitive (usage error, appends nothing).
    let before_agent = events_len(&rig.open_work());
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "cite",
        &claim,
        &secret,
        "--target-trunk",
        "other",
        "--allow-sensitive",
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("agent") && err.contains("--allow-sensitive"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before_agent);

    // Unmarked target allowed without the override.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &public,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    // An unlevelled mark still counts as marked.
    let before_unlevelled = events_len(&rig.open_work());
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &unlevelled,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("sensitive"), "err={err}");
    assert_eq!(events_len(&rig.open_work()), before_unlevelled);

    // Fact cite follows the same guardrail.
    let before_fact = events_len(&rig.open_work());
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "secret.fact",
        "value",
        "1",
        "--cite",
        &format!("other:{secret}"),
    ]);
    assert_eq!(code, 2);
    assert!(
        err.contains("sensitive") && err.contains("--allow-sensitive"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before_fact);
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "secret.fact",
        "value",
        "1",
        "--cite",
        &format!("other:{secret}"),
        "--allow-sensitive",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
}

// ------------------------------------------------------- approve drift gap

#[test]
fn suggestions_foreign_proposal_drift_refused_at_approve() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let old_link = arrive(&mut other, "link target old", None, None);
    let old_fact = arrive(&mut other, "fact target old", None, None);
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "queued link claim");
    drop(work);

    // Agent proposals queue under suggestions with a valid foreign cite.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "cite",
        &claim,
        &old_link,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 1, "err={err}");
    assert!(err.contains("approval-required"), "err={err}");
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "fact",
        "queued.fact",
        "value",
        "1",
        "--cite",
        &format!("other:{old_fact}"),
    ]);
    assert_eq!(code, 1, "err={err}");
    let _ = out;
    assert!(err.contains("approval-required"), "err={err}");

    let (code, qout, qerr) = rig.run(&["--trunk", "work", "queue", "--json"]);
    assert_eq!(code, 0, "qerr={qerr}");
    let queue: Value = serde_json::from_str(qout.trim()).unwrap();
    let mut proposals: Vec<String> = queue["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["proposal"].as_str().unwrap().to_string())
        .collect();
    proposals.sort();
    assert_eq!(proposals.len(), 2, "queue={queue}");

    // Both cited targets drift while the proposals are queued.
    let mut other = rig.open_other();
    arrive(&mut other, "link target new", None, Some(&old_link));
    arrive(&mut other, "fact target new", None, Some(&old_fact));
    drop(other);

    for proposal in &proposals {
        let (code, out, err) =
            rig.run(&["--trunk", "work", "--author", "human", "approve", proposal]);
        assert_eq!(code, 1, "proposal {proposal}: out={out} err={err}");
        assert!(
            err.contains("drifted-stale") || err.contains("stale"),
            "err={err}"
        );
        assert!(err.contains("other"), "err={err}");
    }

    // No content event landed; no accepted link or fact exists.
    let work = rig.open_work();
    let folded = work.fold_json(None);
    assert!(
        folded["links"].as_array().unwrap().is_empty(),
        "fold={folded}"
    );
    assert!(
        folded["facts"].as_array().unwrap().is_empty(),
        "fold={folded}"
    );
    let all_events = work.log().events();
    let accepted_content: Vec<&bonsai_substrate::log::Event> = all_events
        .iter()
        .filter(|e| {
            matches!(
                e.event_type,
                bonsai_substrate::events::EventType::Link
                    | bonsai_substrate::events::EventType::FactAdded
                    | bonsai_substrate::events::EventType::FactReplaced
            )
        })
        .collect();
    assert!(
        accepted_content.is_empty(),
        "no content event should land: {accepted_content:?}"
    );
}

// ----------------------------------------------------- approve edit / cites

#[test]
fn approve_edit_preserves_foreign_cites_unchanged() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let cited = arrive(&mut other, "foreign evidence body", None, None);
    drop(other);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "fact",
        "edited.fact",
        "value",
        "1",
        "--cite",
        &format!("other:{cited}:0:6"),
    ]);
    assert_eq!(code, 1, "err={err}");
    let (code, qout, qerr) = rig.run(&["--trunk", "work", "queue", "--json"]);
    assert_eq!(code, 0, "qerr={qerr}");
    let queue: Value = serde_json::from_str(qout.trim()).unwrap();
    let proposal = queue["proposals"][0]["proposal"]
        .as_str()
        .unwrap()
        .to_string();

    // Edit only the value (omit cites): the proposal's foreign cite passes
    // through unchanged.
    let edit_path = rig.base.join("fact-edit.json");
    fs::write(&edit_path, r#"{"value":2}"#).unwrap();
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        &proposal,
        "--edit",
        edit_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let folded = rig.open_work().fold_json(None);
    let fact = folded["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim"] == "edited.fact")
        .expect("fact landed");
    assert_eq!(fact["value"], 2);
    let cite = fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 4);
    assert_eq!(cite["trunk"], "other");
    assert_eq!(cite["hash"], cited.as_str());
    assert_eq!(cite["length"], 6);
}

// ------------------------------------------------------------ reads

#[test]
fn reads_resolve_foreign_rows_and_ignore_local_digest_collisions() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rig = Rig::new();
    rig.set_xdg();

    let mut other = rig.open_other();
    let other_art = arrive(&mut other, "from other trunk", Some("vault/o.md"), None);
    let secret_art = arrive(&mut other, "other secret", None, None);
    mark(&mut other, &secret_art, Some("private"));
    let old = arrive(&mut other, "other old", None, None);
    let new = arrive(&mut other, "other new", None, Some(&old));
    let other_belief = add_belief(&mut other, "other belief");
    drop(other);

    let mut work = rig.open_work();
    let local_art = arrive(&mut work, "local body here", Some("vault/local.md"), None);
    let claim = add_belief(&mut work, "work belief");
    let local_link = add_link(&mut work, &claim, local(&local_art, 0, 5), "supports");
    // Foreign resolved row.
    add_link(
        &mut work,
        &claim,
        foreign(&other_art, 0, 10, "other"),
        "supports",
    );
    // Digest collision: the foreign pointer names the same digest as the local
    // current artifact, but it must never be treated as local content.
    add_link(
        &mut work,
        &claim,
        foreign(&local_art, 0, 5, "other"),
        "supports",
    );
    // Sensitive foreign target.
    add_link(
        &mut work,
        &claim,
        foreign(&secret_art, 0, 5, "other"),
        "supports",
    );
    // Dangling foreign target (missing store).
    add_link(
        &mut work,
        &claim,
        foreign(&"b".repeat(64), 0, 4, "missing"),
        "supports",
    );
    // Drifted-stale and target-dead foreign links for stale_evidence.
    add_link(&mut work, &claim, foreign(&old, 0, 3, "other"), "supports");
    add_link(
        &mut work,
        &claim,
        foreign(&"c".repeat(64), 0, 4, "other"),
        "supports",
    );
    // Contract links may target a belief only with contradicts.
    add_link(
        &mut work,
        &claim,
        foreign(&other_belief, 0, 5, "other"),
        "contradicts",
    );
    // A contradictory local link to the same digest also exercises the
    // local-bare-hash guards in incoming filtering.
    let _ = local_link;
    drop(work);

    // Library links JSON (in-process resolver honors XDG_CONFIG_HOME).
    let work_contract = rig.open_work();
    let links = work_contract.links(&claim, None).unwrap();
    let outgoing = links["outgoing"].as_array().unwrap();
    assert_eq!(outgoing.len(), 8, "links={links}");
    let by_trunk_hash = |trunk: &str, hash: &str| -> Vec<&Value> {
        outgoing
            .iter()
            .filter(|l| {
                l["target"]["trunk"].as_str() == Some(trunk)
                    && l["target"]["hash"].as_str() == Some(hash)
            })
            .collect()
    };
    let resolved_row = by_trunk_hash("other", &other_art)[0];
    assert_eq!(resolved_row["status"], "resolved");
    assert_eq!(resolved_row["trunk"], "other");
    assert_eq!(resolved_row["target_uri"], "vault/o.md");
    assert_eq!(resolved_row["excerpt"], "from other");
    let collision_row = by_trunk_hash("other", &local_art)[0];
    assert_eq!(collision_row["status"], "target-dead");
    assert!(collision_row["target_type"].is_null());
    assert!(collision_row.get("excerpt").is_none());
    let sensitive_row = by_trunk_hash("other", &secret_art)[0];
    assert_eq!(sensitive_row["status"], "resolved");
    assert_eq!(sensitive_row["target_sensitivity"]["level"], "private");
    let dangling_row = by_trunk_hash("missing", &"b".repeat(64))[0];
    assert_eq!(dangling_row["status"], "dangling");
    assert_eq!(dangling_row["dangling"], "store-missing");
    let stale_row = by_trunk_hash("other", &old)[0];
    assert_eq!(stale_row["status"], "drifted-stale");
    assert_eq!(stale_row["current_heads"], json!([new.clone()]));
    let dead_row = by_trunk_hash("other", &"c".repeat(64))[0];
    assert_eq!(dead_row["status"], "target-dead");

    // Incoming only includes local pointers (the collision must not surface).
    let incoming = work_contract.links(&local_art, None).unwrap();
    let incoming_rows = incoming["incoming"].as_array().unwrap();
    assert_eq!(incoming_rows.len(), 1, "incoming={incoming}");
    assert!(incoming_rows[0]["target"].get("trunk").is_none());
    assert_eq!(incoming_rows[0]["target"]["hash"], local_art.as_str());

    // CLI links JSON and text both resolve foreign rows and guard collisions.
    let (code, out, err) = rig.run(&["--trunk", "work", "links", &claim, "--json"]);
    assert_eq!(code, 0, "err={err}");
    let cli_links: Value = serde_json::from_str(out.trim()).unwrap();
    let cli_out = cli_links["outgoing"].as_array().unwrap();
    assert_eq!(cli_out.len(), 8);
    assert!(cli_out.iter().any(|l| l["trunk"] == "other"
        && l["status"] == "resolved"
        && l["target_uri"] == "vault/o.md"));
    let (code, out, err) = rig.run(&["--trunk", "work", "links", &local_art, "--json"]);
    assert_eq!(code, 0, "err={err}");
    let cli_in: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(cli_in["incoming"].as_array().unwrap().len(), 1);

    // View / fact JSON: resolved excerpt from the cited CAS; a dangling cite
    // whose digest collides with a local blob uses a placeholder and never
    // reads the citing CAS at that digest.
    let secret_local_text = "LOCAL SECRET DO NOT READ";
    let colliding_local = work_contract.put(secret_local_text.as_bytes());
    let mut work = rig.open_work();
    let fact_claim = "view.foreign.fact";
    accept(
        &mut work,
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": fact_claim,
                "kind": "value",
                "value": 1,
                "cites": [
                    foreign(&other_art, 0, 10, "other").to_pointer(),
                    foreign(&colliding_local, 0, secret_local_text.len(), "nope").to_pointer(),
                ],
            }
        }),
        "human",
    );
    drop(work);
    let fact_id = claim_id(fact_claim);
    let (code, out, err) = rig.run(&["--trunk", "work", "view", &fact_id, "--json"]);
    assert_eq!(code, 0, "err={err}");
    let fact_json: Value = serde_json::from_str(out.trim()).unwrap();
    let cites = fact_json["cites"].as_array().unwrap();
    assert_eq!(cites[0]["trunk"], "other");
    assert_eq!(cites[0]["status"], "resolved");
    assert_eq!(cites[0]["text"], "from other");
    assert_eq!(cites[1]["trunk"], "nope");
    assert_eq!(cites[1]["status"], "dangling");
    assert_eq!(cites[1]["dangling"], "trunk-unregistered");
    let text = cites[1]["text"].as_str().unwrap();
    assert!(
        text.contains("unavailable") && !text.contains("LOCAL SECRET"),
        "placeholder={text}"
    );

    // stale_evidence: foreign rows for drifted-stale / target-dead / dangling,
    // for links and fact cites, plus foreign link rows for the same dangling
    // and collision targets.
    let mut work = rig.open_work();
    accept(
        &mut work,
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "view.foreign.drift",
                "kind": "value",
                "value": 2,
                "cites": [foreign(&old, 0, 3, "other").to_pointer()],
            }
        }),
        "human",
    );
    accept(
        &mut work,
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "view.foreign.dead",
                "kind": "value",
                "value": 2,
                "cites": [foreign(&"d".repeat(64), 0, 4, "other").to_pointer()],
            }
        }),
        "human",
    );
    drop(work);
    let stale = work_contract.stale_evidence();
    let rows = stale["rows"].as_array().unwrap();
    let find_row = |claim_id: &str, target: &str, trunk: &str| -> &Value {
        rows.iter()
            .find(|r| {
                r["claim"] == claim_id
                    && r["target"] == target
                    && r.get("trunk").and_then(Value::as_str) == Some(trunk)
            })
            .unwrap_or_else(|| panic!("missing stale row {claim_id}/{target}/{trunk}: {stale}"))
    };
    let drifted = find_row(&claim, &old, "other");
    assert_eq!(drifted["status"], "drifted-stale");
    assert_eq!(drifted["disposition"], "re-cite");
    assert_eq!(drifted["current_heads"], json!([new.clone()]));
    let dead = find_row(&claim, &"c".repeat(64), "other");
    assert_eq!(dead["status"], "target-dead");
    assert_eq!(dead["disposition"], "target-dead");
    let dangling = find_row(&claim, &"b".repeat(64), "missing");
    assert_eq!(dangling["status"], "dangling");
    assert_eq!(dangling["disposition"], "dangling");
    assert_eq!(dangling["dangling"], "store-missing");
    let fact_dangling = find_row(&fact_id, &colliding_local, "nope");
    assert_eq!(fact_dangling["claim_kind"], "fact");
    assert_eq!(fact_dangling["fact_kind"], "value");
    assert_eq!(fact_dangling["status"], "dangling");
    assert_eq!(fact_dangling["disposition"], "dangling");
    let fact_dead = find_row(&claim_id("view.foreign.dead"), &"d".repeat(64), "other");
    assert_eq!(fact_dead["status"], "target-dead");
    assert_eq!(fact_dead["disposition"], "target-dead");
    let fact_drifted = find_row(&claim_id("view.foreign.drift"), &old, "other");
    assert_eq!(fact_drifted["status"], "drifted-stale");
    assert_eq!(fact_drifted["disposition"], "re-cite");
    assert_eq!(fact_drifted["current_heads"], json!([new.clone()]));

    // gone_rows skips foreign pointers even when the digest collides with a
    // local current artifact whose vault file is gone.
    let gone_fold = work_contract.fold(None);
    let rows = gone_rows(work_contract.log(), &gone_fold, "work");
    assert_eq!(
        rows.iter()
            .filter(|r| r["target"] == local_art.as_str())
            .count(),
        1,
        "gone rows={rows:?}"
    );
}

// ---------------------------------------------------- missing store untouched

#[test]
fn missing_cited_store_stays_absent_after_reads_prepare_and_verify() {
    let rig = Rig::new();
    let empty = rig.base.join("empty-store");
    fs::create_dir_all(&empty).unwrap();
    rig.write_registry(&[("empty", &empty)]);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "missing store claim");
    let zero = "e".repeat(64);
    add_link(
        &mut work,
        &claim,
        foreign(&zero, 0, 1, "missing"),
        "supports",
    );
    add_link(&mut work, &claim, foreign(&zero, 0, 1, "empty"), "supports");
    drop(work);

    let (code, out, err) = rig.run(&["--trunk", "work", "links", &claim, "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&["--trunk", "work", "view", &claim, "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(!rig.missing.exists(), "reads created the missing store dir");
    let empty_entries: Vec<_> = fs::read_dir(&empty).unwrap().collect();
    assert!(
        empty_entries.is_empty(),
        "reads created files in a dir without log.db: {empty_entries:?}"
    );

    let before = events_len(&rig.open_work());
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &zero,
        "--target-trunk",
        "missing",
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("store-missing"), "err={err}");
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "missing.fact",
        "value",
        "1",
        "--cite",
        &format!("missing:{zero}"),
    ]);
    assert_eq!(code, 2);
    assert!(err.contains("store-missing"), "err={err}");
    assert_eq!(events_len(&rig.open_work()), before);
    assert!(
        !rig.missing.exists(),
        "failed prepare created the missing store"
    );
    assert!(fs::read_dir(&empty).unwrap().next().is_none());

    let (code, out, err) = rig.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_ne!(code, 0, "out={out} err={err}");
    assert!(out.contains("dangling: store-missing"), "out={out}");
    assert!(!rig.missing.exists(), "verify created the missing store");
    assert!(fs::read_dir(&empty).unwrap().next().is_none());
}

// ------------------------------------------------------------- verify

#[test]
fn verify_cross_trunk_checks_cited_chains_and_spans() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let other_art = arrive(&mut other, "verified body", Some("vault/v.md"), None);
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "verify claim");
    drop(work);

    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &other_art,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let (code, out, err) = rig.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("chain ok"), "out={out}");
    assert!(out.contains("cross-trunk other: resolved"), "out={out}");

    // Corrupt the cited Trunk's blob: cited-verify-failed and nonzero exit.
    let blob = rig
        .other
        .join("cas")
        .join(&other_art[..2])
        .join(&other_art[2..]);
    fs::write(&blob, b"tampered").unwrap();
    let (code, out, err) = rig.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_ne!(code, 0, "out={out} err={err}");
    assert!(
        out.contains("cross-trunk other: cited-verify-failed"),
        "out={out}"
    );
    // Default verify stays strictly local and exits 0 even with a broken
    // cited Trunk.
    let (code, out, err) = rig.run(&["--trunk", "work", "verify"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(!out.contains("cross-trunk"), "out={out}");

    // Unreadable cited span -> cited-verify-failed.
    let rig2 = Rig::new();
    let mut other2 = rig2.open_other();
    let good = arrive(&mut other2, "good body", None, None);
    drop(other2);
    let mut work2 = rig2.open_work();
    let claim2 = add_belief(&mut work2, "verify span claim");
    add_link(
        &mut work2,
        &claim2,
        foreign(&good, 999, 5, "other"),
        "supports",
    );
    drop(work2);
    let (code, out, err) = rig2.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_ne!(code, 0, "out={out} err={err}");
    assert!(
        out.contains("cross-trunk other: cited-verify-failed"),
        "out={out}"
    );
    assert!(out.contains("span"), "out={out}");

    // Dangling reference: default verify exits 0; --cross-trunk fails.
    let rig3 = Rig::new();
    let mut work3 = rig3.open_work();
    let claim3 = add_belief(&mut work3, "dangling claim");
    add_link(
        &mut work3,
        &claim3,
        foreign(&"f".repeat(64), 0, 1, "nope"),
        "supports",
    );
    drop(work3);
    let (code, out, err) = rig3.run(&["--trunk", "work", "verify"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig3.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_ne!(code, 0, "out={out} err={err}");
    assert!(out.contains("dangling: trunk-unregistered"), "out={out}");
}

// ---------------------------------------------------- slice 2 follow-ups

#[test]
fn approve_allow_sensitive_accepts_marked_foreign_proposal() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let target = arrive(&mut other, "secret queued body", None, None);
    drop(other);
    let mut work = rig.open_work();
    add_belief(&mut work, "approve sensitive claim");
    drop(work);

    // Agent queues a fact proposal while the target is still unmarked.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "fact",
        "queued.secret",
        "value",
        "1",
        "--cite",
        &format!("other:{target}:0:6"),
    ]);
    assert_eq!(code, 1, "err={err}");
    let proposals = pending_proposals(&rig);
    assert_eq!(proposals.len(), 1);
    let proposal = &proposals[0];

    // The cited target is marked sensitive while the proposal is queued.
    let mut other = rig.open_other();
    mark(&mut other, &target, Some("private"));
    drop(other);

    let accepted_content_events = |c: &Contract| -> usize {
        c.log()
            .events()
            .iter()
            .filter(|e| {
                matches!(
                    e.event_type,
                    bonsai_substrate::events::EventType::FactAdded
                        | bonsai_substrate::events::EventType::FactReplaced
                )
            })
            .count()
    };

    // Without --allow-sensitive: refused, recorded, nothing accepted.
    let (code, out, err) = rig.run(&["--trunk", "work", "--author", "human", "approve", proposal]);
    assert_eq!(code, 1, "out={out} err={err}");
    assert!(
        err.contains("refused (approval-lineage-stale)"),
        "err={err}"
    );
    assert!(
        err.contains("sensitive") && err.contains("--allow-sensitive"),
        "err={err}"
    );
    assert!(err.contains("cite, fact, or approve"), "err={err}");
    assert!(
        !err.contains("re-propose against the current head"),
        "err={err}"
    );
    let work = rig.open_work();
    assert_eq!(accepted_content_events(&work), 0);
    let refusals = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            e.event_type == bonsai_substrate::events::EventType::RejectedClaim
                && e.payload.get("reason").and_then(Value::as_str)
                    == Some(bonsai_substrate::events::RejectReason::ApprovalLineageStale.as_str())
        })
        .count();
    assert_eq!(refusals, 1);
    drop(work);

    // An agent may never pass --allow-sensitive.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "approve",
        proposal,
        "--allow-sensitive",
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(
        err.contains("agent") && err.contains("--allow-sensitive"),
        "err={err}"
    );

    // Human override accepts the queued foreign proposal.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        proposal,
        "--allow-sensitive",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let work = rig.open_work();
    let folded = work.fold_json(None);
    let fact = folded["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim"] == "queued.secret")
        .expect("fact landed");
    assert_eq!(fact["cites"][0]["trunk"], "other");
    assert_eq!(accepted_content_events(&work), 1);
}

#[test]
fn approve_batch_refuses_drifting_foreign_cite_and_lands_fresh() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let old_target = arrive(&mut other, "old batch body", None, None);
    let fresh_target = arrive(&mut other, "fresh batch body", None, None);
    drop(other);
    let mut work = rig.open_work();
    add_belief(&mut work, "batch claim");
    drop(work);

    for (claim, target) in [("batch.drift", &old_target), ("batch.fresh", &fresh_target)] {
        let (code, _, err) = rig.run(&[
            "--trunk",
            "work",
            "--author",
            "agent",
            "fact",
            claim,
            "value",
            "1",
            "--cite",
            &format!("other:{target}:0:5"),
        ]);
        assert_eq!(code, 1, "err={err}");
    }
    assert_eq!(pending_proposals(&rig).len(), 2);

    // Only the first cited target drifts while both proposals are queued.
    let mut other = rig.open_other();
    arrive(&mut other, "old batch body v2", None, Some(&old_target));
    drop(other);

    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        "--batch",
        "--type",
        "fact-added",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let token = batch_token(&out);
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        "--batch",
        "--type",
        "fact-added",
        "--plan",
        &token,
    ]);
    assert_eq!(code, 1, "out={out} err={err}");
    assert!(out.contains("approved 1 of 2"), "out={out}");
    assert!(err.contains("drifted-stale"), "err={err}");
    assert!(err.contains("other"), "err={err}");
    assert!(
        !err.contains("re-propose against the current head"),
        "err={err}"
    );

    let work = rig.open_work();
    let folded = work.fold_json(None);
    let facts = folded["facts"].as_array().unwrap();
    assert!(
        facts.iter().any(|f| f["claim"] == "batch.fresh"),
        "fold={folded}"
    );
    assert!(
        !facts.iter().any(|f| f["claim"] == "batch.drift"),
        "fold={folded}"
    );
    let refusals = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            e.event_type == bonsai_substrate::events::EventType::RejectedClaim
                && e.payload.get("reason").and_then(Value::as_str)
                    == Some(bonsai_substrate::events::RejectReason::ApprovalLineageStale.as_str())
        })
        .count();
    assert_eq!(refusals, 1);
}

fn corrupt_cited_store_case(corrupt_bytes: &[u8]) {
    let rig = Rig::new();
    let corrupt = rig.base.join("corrupt");
    fs::create_dir_all(&corrupt).unwrap();
    let cited_digest = {
        let mut c = Contract::open(&corrupt);
        arrive(&mut c, "corrupt cited body", Some("vault/corrupt.md"), None)
    };
    rig.write_registry(&[("corrupt", &corrupt)]);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "corrupt cited claim");
    drop(work);

    // Queue a foreign fact proposal while the cited store is still readable.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "fact",
        "corrupt.fact",
        "value",
        "1",
        "--cite",
        &format!("corrupt:{cited_digest}:0:4"),
    ]);
    assert_eq!(code, 1, "err={err}");
    let proposals = pending_proposals(&rig);
    assert_eq!(proposals.len(), 1);
    let proposal = &proposals[0];
    let mut work = rig.open_work();
    add_link(
        &mut work,
        &claim,
        foreign(&cited_digest, 0, 4, "corrupt"),
        "supports",
    );
    drop(work);

    // Replace log.db with the corrupt bytes under test.
    let db = corrupt.join("log.db");
    fs::write(&db, corrupt_bytes).unwrap();
    let before = tree_snapshot(&corrupt);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &cited_digest,
        "--target-trunk",
        "corrupt",
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(
        err.contains("corrupt") && err.contains("dangling: access-denied"),
        "err={err}"
    );
    assert!(!err.contains("panicked"), "err={err}");

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "corrupt.fact2",
        "value",
        "1",
        "--cite",
        &format!("corrupt:{cited_digest}:0:4"),
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(
        err.contains("corrupt") && err.contains("dangling: access-denied"),
        "err={err}"
    );
    assert!(!err.contains("panicked"), "err={err}");

    let (code, out, err) = rig.run(&["--trunk", "work", "--author", "human", "approve", proposal]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("refused (approval-lineage-stale)"),
        "err={err}"
    );
    assert!(
        err.contains("corrupt") && err.contains("dangling: access-denied"),
        "err={err}"
    );
    assert!(err.contains("recorded"), "err={err}");
    assert!(
        !err.contains("re-propose against the current head"),
        "err={err}"
    );
    assert!(!err.contains("panicked"), "err={err}");
    let folded = rig.open_work().fold_json(None);
    assert!(
        folded["facts"].as_array().unwrap().is_empty(),
        "fold={folded}"
    );

    let (code, out, err) = rig.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_ne!(code, 0, "out={out} err={err}");
    assert!(
        out.contains("cross-trunk corrupt: dangling: access-denied"),
        "out={out}"
    );
    assert!(!err.contains("panicked"), "err={err}");
    assert_eq!(tree_snapshot(&corrupt), before, "corrupt store changed");
}

#[test]
fn corrupt_cited_store_is_dangling_access_denied_and_untouched() {
    corrupt_cited_store_case(b"not a sqlite database, just corrupt bytes");
}

#[test]
fn corrupt_header_valid_garbage_body_cited_store_does_not_panic() {
    let mut bytes = b"SQLite format 3\0".to_vec();
    bytes.extend(std::iter::repeat_n(0xFFu8, 4096));
    corrupt_cited_store_case(&bytes);
}

#[test]
fn symlinked_self_trunk_alias_canonicalizes_to_local_pointer() {
    let rig = Rig::new();
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "symlink claim");
    let digest = arrive(&mut work, "symlink body", Some("vault/sym.md"), None);
    drop(work);

    let alias_path = rig.base.join("work-alias");
    std::os::unix::fs::symlink(&rig.work, &alias_path).unwrap();
    rig.write_registry(&[("alias", &alias_path)]);

    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &digest,
        "--target-trunk",
        "alias",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "symlink.fact",
        "value",
        "1",
        "--cite",
        &format!("alias:{digest}:0:5"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let folded = rig.open_work().fold_json(None);
    let link = folded["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["target"]["hash"] == digest.as_str())
        .expect("link");
    let target = link["target"].as_object().unwrap();
    assert_eq!(target.len(), 3, "target={target:?}");
    assert!(!target.contains_key("trunk"));

    let fact = folded["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim"] == "symlink.fact")
        .expect("fact");
    let cite = fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 3, "cite={cite:?}");
    assert!(!cite.contains_key("trunk"));
}

#[test]
fn all_as_registered_trunk_name_works_for_foreign_cite() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let digest = arrive(&mut other, "all trunk body", None, None);
    drop(other);
    rig.write_registry(&[("all", &rig.other)]);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "all trunk claim");
    drop(work);

    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &digest,
        "--target-trunk",
        "all",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "all.fact",
        "value",
        "1",
        "--cite",
        &format!("all:{digest}:0:3"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let folded = rig.open_work().fold_json(None);
    let link = folded["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["target"]["hash"] == digest.as_str())
        .expect("link");
    let target = link["target"].as_object().unwrap();
    assert_eq!(target.len(), 4, "target={target:?}");
    assert_eq!(target["trunk"], "all");
    let fact = folded["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim"] == "all.fact")
        .expect("fact");
    let cite = fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 4, "cite={cite:?}");
    assert_eq!(cite["trunk"], "all");
}

#[test]
fn trunk_prefixed_cite_spec_errors_are_clear_and_legacy_messages_preserved() {
    let rig = Rig::new();
    let mut work = rig.open_work();
    add_belief(&mut work, "spec claim");
    drop(work);
    let digest = "a".repeat(64);

    for spec in [format!(":{digest}"), format!("bad/name:{digest}")] {
        let (code, _, err) = rig.run(&[
            "--trunk", "work", "--author", "human", "fact", "bad.spec", "value", "1", "--cite",
            &spec,
        ]);
        assert_eq!(code, 2, "spec={spec} err={err}");
        assert!(
            err.contains("bad --cite") && err.contains("invalid Trunk name"),
            "spec={spec} err={err}"
        );
        assert!(!err.contains("trunk-unregistered"), "spec={spec} err={err}");
    }

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "bad.spec",
        "value",
        "1",
        "--cite",
        &format!("other:{}", digest.to_uppercase()),
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(
        err.contains("bad --cite") && err.contains("lowercase hex digest"),
        "err={err}"
    );
    assert!(!err.contains("offsets must be integers"), "err={err}");

    // Legacy specs without a Trunk prefix keep their exact diagnostics.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "bad.spec",
        "value",
        "1",
        "--cite",
        &format!("{digest}:nope"),
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(err.contains("offsets must be integers"), "err={err}");
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "bad.spec",
        "value",
        "1",
        "--cite",
        &format!("{digest}:0:1:2"),
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(err.contains("expected HASH[:OFFSET[:LENGTH]]"), "err={err}");
}

// --------------------------------------------------- slice 4 quick wins

#[test]
fn cli_stale_evidence_json_text_full_and_empty() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rig = Rig::new();
    rig.set_xdg();

    let mut other = rig.open_other();
    let other_old = arrive(&mut other, "other old", Some("vault/o.md"), None);

    let mut work = rig.open_work();
    let local_old = arrive(&mut work, "local old", Some("vault/local.md"), None);
    let gone_art = arrive(&mut work, "gone body", Some("vault/gone.md"), None);
    let claim = add_belief(&mut work, "stale belief");
    // Links/cites made while their targets were current; later supersession
    // makes them stale (local and foreign alike).
    add_link(&mut work, &claim, local(&local_old, 0, 5), "supports");
    add_link(
        &mut work,
        &claim,
        foreign(&other_old, 0, 5, "other"),
        "supports",
    );
    let missing_hash = "b".repeat(64);
    add_link(
        &mut work,
        &claim,
        foreign(&missing_hash, 0, 4, "missing"),
        "supports",
    );
    add_link(&mut work, &claim, local(&gone_art, 0, 4), "supports");
    let fact_id = claim_id("stale.local.fact");
    accept(
        &mut work,
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "stale.local.fact",
                "kind": "value",
                "value": 1,
                "cites": [
                    local(&local_old, 0, 5).to_pointer(),
                    foreign(&other_old, 0, 5, "other").to_pointer(),
                ],
            }
        }),
        "human",
    );

    // Drift both cited heads after the links/cites landed.
    let local_new = arrive(&mut work, "local new", None, Some(&local_old));
    let other_new = arrive(
        &mut other,
        "other new",
        Some("vault/o.md"),
        Some(&other_old),
    );
    drop(work);
    drop(other);

    // JSON matches the shared facade/MCP document exactly.
    let (code, out, err) = rig.run(&["--trunk", "work", "stale-evidence", "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let cli_json: Value = serde_json::from_str(out.trim()).unwrap();
    let facade = rig.open_work().stale_evidence_for("work");
    assert_eq!(cli_json, facade, "CLI JSON drifted from facade: {cli_json}");

    let rows = cli_json["rows"].as_array().unwrap();
    let find_row = |row_claim: &str, target: &str, trunk: Option<&str>| -> &Value {
        rows.iter()
            .find(|r| {
                r["claim"] == row_claim
                    && r["target"] == target
                    && r.get("trunk").and_then(Value::as_str) == trunk
            })
            .unwrap_or_else(|| panic!("missing row {row_claim}/{target}/{trunk:?}: {cli_json}"))
    };
    let foreign_stale = find_row(&claim, &other_old, Some("other"));
    assert_eq!(foreign_stale["status"], "drifted-stale");
    assert_eq!(foreign_stale["disposition"], "re-cite");
    assert_eq!(foreign_stale["current_heads"], json!([other_new.clone()]));
    let dangling = find_row(&claim, &missing_hash, Some("missing"));
    assert_eq!(dangling["status"], "dangling");
    assert_eq!(dangling["dangling"], "store-missing");
    let local_stale = find_row(&claim, &local_old, None);
    assert_eq!(local_stale["disposition"], "re-cite");
    assert_eq!(local_stale["current_heads"], json!([local_new.clone()]));
    let gone = find_row(&claim, &gone_art, None);
    assert_eq!(gone["disposition"], "file-gone");
    let fact_foreign = find_row(&fact_id, &other_old, Some("other"));
    assert_eq!(fact_foreign["claim_kind"], "fact");
    assert_eq!(fact_foreign["status"], "drifted-stale");
    let fact_local = find_row(&fact_id, &local_old, None);
    assert_eq!(fact_local["disposition"], "fact-replaced");

    // Text mode: foreign targets carry `trunk:short`; default truncates.
    let (code, text, err) = rig.run(&["--trunk", "work", "stale-evidence"]);
    assert_eq!(code, 0, "text={text} err={err}");
    assert!(
        text.starts_with(&format!("stale evidence ({})", rows.len())),
        "text={text}"
    );
    let short_other = format!("other:{}", &other_old[..12]);
    let short_missing = format!("missing:{}", &missing_hash[..12]);
    assert!(text.contains(&short_other), "text={text}");
    assert!(text.contains(&short_missing), "text={text}");
    assert!(text.contains("drifted-stale"), "text={text}");
    assert!(text.contains("dangling: store-missing"), "text={text}");
    assert!(text.contains("file-gone"), "text={text}");
    assert!(text.contains("fact-replaced"), "text={text}");
    assert!(
        !text.contains(&other_old),
        "default text was not truncated: {text}"
    );

    // --full expands hashes.
    let (code, full_text, err) = rig.run(&["--trunk", "work", "stale-evidence", "--full"]);
    assert_eq!(code, 0, "text={full_text} err={err}");
    assert!(
        full_text.contains(&format!("other:{other_old}")),
        "text={full_text}"
    );
    assert!(
        full_text.contains(&format!("missing:{missing_hash}")),
        "text={full_text}"
    );

    // Empty worklist: not an error.
    let empty = Rig::new();
    let (code, out, err) = empty.run(&["--trunk", "work", "stale-evidence"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("no stale evidence"), "out={out}");
    let (code, out, err) = empty.run(&["--trunk", "work", "stale-evidence", "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let empty_json: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(empty_json["rows"], json!([]));

    // Unknown Trunk uses the usual CLI error path (usage exit).
    let (code, _, err) = rig.run(&["--trunk", "nope", "stale-evidence"]);
    assert_eq!(code, 2, "err={err}");
    assert!(err.contains("no Trunk named"), "err={err}");
}

#[test]
fn cli_stale_evidence_root_matches_registered_trunk_by_store_path() {
    let rig = Rig::new();
    fs::create_dir_all(&rig.vault).unwrap();
    let tracked_file = rig.vault.join("tracked.md");
    fs::write(&tracked_file, "tracked body").unwrap();

    let mut work = rig.open_work();
    let work_art = arrive(&mut work, "tracked body", Some("vault/tracked.md"), None);
    let work_claim = add_belief(&mut work, "root tracked claim");
    add_link(&mut work, &work_claim, local(&work_art, 0, 7), "supports");
    drop(work);

    // A separate, unregistered store with the same vault URI: if --root fell
    // back to registry.current (`work`), it would report this target as
    // file-gone using work's vault roots.
    let unregistered = rig.base.join("unregistered");
    let mut unreg = Contract::open(&unregistered);
    let unreg_art = arrive(&mut unreg, "tracked body", Some("vault/tracked.md"), None);
    let unreg_claim = add_belief(&mut unreg, "unregistered claim");
    add_link(
        &mut unreg,
        &unreg_claim,
        local(&unreg_art, 0, 7),
        "supports",
    );
    drop(unreg);

    fs::remove_file(&tracked_file).unwrap();

    let gone_row = |report: &Value, claim: &str, target: &str| -> bool {
        report["rows"].as_array().unwrap().iter().any(|r| {
            r["claim"] == claim && r["target"] == target && r["disposition"] == "file-gone"
        })
    };

    // --root <work store>: canonical path matches the registered `work` Trunk.
    let (code, out, err) = rig.run(&[
        "--root",
        rig.work.to_str().unwrap(),
        "stale-evidence",
        "--json",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let report: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(gone_row(&report, &work_claim, &work_art), "report={report}");

    // --root <unregistered store>: zero registered matches -> no vault rows.
    let (code, out, err) = rig.run(&[
        "--root",
        unregistered.to_str().unwrap(),
        "stale-evidence",
        "--json",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let report: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(
        !report["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["disposition"] == "file-gone"),
        "unregistered root leaked registry-current vault rows: {report}"
    );
    assert!(!gone_row(&report, &unreg_claim, &unreg_art), "{report}");

    // --trunk work stays unchanged.
    let (code, out, err) = rig.run(&["--trunk", "work", "stale-evidence", "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let report: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(gone_row(&report, &work_claim, &work_art), "report={report}");
}

#[test]
fn cli_text_views_name_foreign_target_trunk() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let rig = Rig::new();
    rig.set_xdg();

    let mut other = rig.open_other();
    let other_art = arrive(&mut other, "other evidence", Some("vault/o.md"), None);
    drop(other);
    let mut work = rig.open_work();
    let local_art = arrive(&mut work, "local evidence", None, None);
    let belief = add_belief(&mut work, "which trunk grounds this");
    add_link(
        &mut work,
        &belief,
        foreign(&other_art, 0, 5, "other"),
        "supports",
    );
    add_link(&mut work, &belief, local(&local_art, 0, 5), "supports");
    accept(
        &mut work,
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "view.links.fact",
                "kind": "value",
                "value": 1,
                "cites": [
                    foreign(&other_art, 0, 5, "other").to_pointer(),
                    local(&local_art, 0, 5).to_pointer(),
                ],
            }
        }),
        "human",
    );
    drop(work);

    let short_other = format!("other:{}", &other_art[..12]);
    let short_local = &local_art[..12];

    // belief view: foreign link target names its Trunk; local stays bare.
    let (code, text, err) = rig.run(&["--trunk", "work", "view", &belief]);
    assert_eq!(code, 0, "text={text} err={err}");
    assert!(text.contains(&short_other), "text={text}");
    assert!(text.contains("[external]"), "text={text}");
    assert!(
        text.contains(&format!("-> {short_local}  [artifact]")),
        "local link line changed: {text}"
    );
    assert!(!text.contains("work:"), "text={text}");
    let (code, full_text, err) = rig.run(&["--trunk", "work", "view", &belief, "--full"]);
    assert_eq!(code, 0, "text={full_text} err={err}");
    assert!(
        full_text.contains(&format!("other:{other_art}")),
        "text={full_text}"
    );

    // fold view links list.
    let (code, fold_text, err) = rig.run(&["--trunk", "work", "fold"]);
    assert_eq!(code, 0, "text={fold_text} err={err}");
    assert!(fold_text.contains(&short_other), "text={fold_text}");
    assert!(
        fold_text.contains(&format!("-> {short_local}  [artifact]")),
        "local fold line changed: {fold_text}"
    );
    let (code, fold_full, err) = rig.run(&["--trunk", "work", "fold", "--full"]);
    assert_eq!(code, 0, "text={fold_full} err={err}");
    assert!(
        fold_full.contains(&format!("other:{other_art}")),
        "text={fold_full}"
    );

    // fact view: cites line names the cited Trunk on the foreign span.
    let fact_id = claim_id("view.links.fact");
    let (code, fact_text, err) = rig.run(&["--trunk", "work", "view", &fact_id]);
    assert_eq!(code, 0, "text={fact_text} err={err}");
    assert!(fact_text.contains(&short_other), "text={fact_text}");
    assert!(
        fact_text.contains(&format!("{short_local} [0..5)")),
        "local cite line changed: {fact_text}"
    );
    let (code, fact_full, err) = rig.run(&["--trunk", "work", "view", &fact_id, "--full"]);
    assert_eq!(code, 0, "text={fact_full} err={err}");
    assert!(
        fact_full.contains(&format!("other:{other_art}")),
        "text={fact_full}"
    );
}

// ---------------------------------------------------- slice 4 citable flag

#[test]
fn cli_citable_false_refuses_new_cross_trunk_writes() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let target = arrive(&mut other, "cited body", None, None);
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "citable claim");
    drop(work);

    rig.write_registry_citable(&[], json!({ "other": false }));
    let before = events_len(&rig.open_work());
    let expected = "Trunk \"other\" is not citable: set \"citable\": {\"other\": true} in the Trunk registry to allow new cross-Trunk cites";

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &target,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(err.contains(expected), "err={err}");
    assert_eq!(events_len(&rig.open_work()), before);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "citable.fact",
        "value",
        "1",
        "--cite",
        &format!("other:{target}:0:5"),
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(err.contains(expected), "err={err}");
    assert_eq!(events_len(&rig.open_work()), before);

    // Agents are refused too, and --allow-sensitive never bypasses.
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "cite",
        &claim,
        &target,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(err.contains(expected), "err={err}");
    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &target,
        "--target-trunk",
        "other",
        "--allow-sensitive",
    ]);
    assert_eq!(code, 2, "err={err}");
    assert!(err.contains(expected), "err={err}");
    assert_eq!(events_len(&rig.open_work()), before);

    // Explicit true allows both writes.
    rig.write_registry_citable(&[], json!({ "other": true }));
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &target,
        "--target-trunk",
        "other",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "citable.allowed",
        "value",
        "1",
        "--cite",
        &format!("other:{target}:0:5"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(events_len(&rig.open_work()), before + 2);

    // Absent entry defaults to citable.
    rig.write_registry(&[]);
    let before_absent = events_len(&rig.open_work());
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "citable.default",
        "value",
        "1",
        "--cite",
        &format!("other:{target}:0:5"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(events_len(&rig.open_work()), before_absent + 1);
}

#[test]
fn cli_citable_false_self_alias_canonicalizes_local() {
    let rig = Rig::new();
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "self alias claim");
    let digest = arrive(&mut work, "local alias body", Some("vault/local.md"), None);
    drop(work);

    let alias_path = rig.base.join("work-alias");
    std::os::unix::fs::symlink(&rig.work, &alias_path).unwrap();
    rig.write_registry_citable(&[("alias", &alias_path)], json!({ "alias": false }));

    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &digest,
        "--target-trunk",
        "alias",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "alias.fact",
        "value",
        "1",
        "--cite",
        &format!("alias:{digest}:0:5"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let folded = rig.open_work().fold_json(None);
    let link = folded["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["target"]["hash"] == digest.as_str())
        .expect("self alias link");
    let target = link["target"].as_object().unwrap();
    assert_eq!(target.len(), 3, "target={target:?}");
    assert!(!target.contains_key("trunk"));
    let fact = folded["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim"] == "alias.fact")
        .expect("self alias fact");
    let cite = fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 3, "cite={cite:?}");
    assert!(!cite.contains_key("trunk"));
}

#[test]
fn cli_citable_false_keeps_existing_foreign_cites_readable() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let current = arrive(&mut other, "current body", Some("vault/cur.md"), None);
    let old = arrive(&mut other, "old body", None, None);
    let _new = arrive(&mut other, "new body", None, Some(&old));
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "readable claim");
    add_link(
        &mut work,
        &claim,
        foreign(&current, 0, 5, "other"),
        "supports",
    );
    add_link(&mut work, &claim, foreign(&old, 0, 3, "other"), "supports");
    drop(work);

    rig.write_registry_citable(&[], json!({ "other": false }));

    // links still resolves the foreign rows.
    let (code, out, err) = rig.run(&["--trunk", "work", "links", &claim, "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let links: Value = serde_json::from_str(out.trim()).unwrap();
    let outgoing = links["outgoing"].as_array().unwrap();
    let current_row = outgoing
        .iter()
        .find(|l| l["target"]["hash"] == current.as_str())
        .expect("current foreign link");
    assert_eq!(current_row["status"], "resolved", "{current_row}");
    assert_eq!(current_row["trunk"], "other");
    let old_row = outgoing
        .iter()
        .find(|l| l["target"]["hash"] == old.as_str())
        .expect("old foreign link");
    assert_eq!(old_row["status"], "drifted-stale", "{old_row}");

    // stale-evidence still resolves foreign statuses rather than dangling.
    let (code, out, err) = rig.run(&["--trunk", "work", "stale-evidence", "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let report: Value = serde_json::from_str(out.trim()).unwrap();
    let rows = report["rows"].as_array().unwrap();
    assert!(
        !rows.iter().any(|r| r["target"] == current.as_str()),
        "resolved foreign cite appeared in stale-evidence: {report}"
    );
    let stale_row = rows
        .iter()
        .find(|r| r["target"] == old.as_str() && r["trunk"] == "other")
        .expect("foreign drifted row");
    assert_eq!(stale_row["status"], "drifted-stale", "{stale_row}");
    assert!(stale_row.get("dangling").is_none(), "{stale_row}");

    // verify --cross-trunk still checks the cited Trunk read-only.
    let (code, out, err) = rig.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("cross-trunk other: resolved"), "out={out}");
}

#[test]
fn approve_refuses_queued_proposal_when_cited_trunk_not_citable() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let target = arrive(&mut other, "queued body", None, None);
    drop(other);
    let mut work = rig.open_work();
    add_belief(&mut work, "approve citable claim");
    drop(work);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "fact",
        "queued.citable",
        "value",
        "1",
        "--cite",
        &format!("other:{target}:0:6"),
    ]);
    assert_eq!(code, 1, "err={err}");
    let proposals = pending_proposals(&rig);
    assert_eq!(proposals.len(), 1);
    let proposal = &proposals[0];

    rig.write_registry_citable(&[], json!({ "other": false }));

    let (code, out, err) = rig.run(&["--trunk", "work", "--author", "human", "approve", proposal]);
    assert_eq!(code, 1, "out={out} err={err}");
    assert!(
        err.contains("refused (approval-lineage-stale)"),
        "err={err}"
    );
    assert!(
        err.contains("not citable") && err.contains("other"),
        "err={err}"
    );

    let work = rig.open_work();
    let accepted_content = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            matches!(
                e.event_type,
                bonsai_substrate::events::EventType::Link
                    | bonsai_substrate::events::EventType::FactAdded
                    | bonsai_substrate::events::EventType::FactReplaced
            )
        })
        .count();
    assert_eq!(accepted_content, 0);
    let refusals = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            e.event_type == bonsai_substrate::events::EventType::RejectedClaim
                && e.payload.get("reason").and_then(Value::as_str)
                    == Some(bonsai_substrate::events::RejectReason::ApprovalLineageStale.as_str())
        })
        .count();
    assert_eq!(refusals, 1);
    assert!(work.fold_json(None)["facts"].as_array().unwrap().is_empty());
}

#[test]
fn approve_edit_refuses_queued_proposal_when_cited_trunk_not_citable() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let target = arrive(&mut other, "edit queued body", None, None);
    drop(other);
    let mut work = rig.open_work();
    add_belief(&mut work, "approve edit citable claim");
    drop(work);

    let (code, _, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "agent",
        "fact",
        "edited.citable",
        "value",
        "1",
        "--cite",
        &format!("other:{target}:0:6"),
    ]);
    assert_eq!(code, 1, "err={err}");
    let proposals = pending_proposals(&rig);
    assert_eq!(proposals.len(), 1);
    let proposal = &proposals[0];

    rig.write_registry_citable(&[], json!({ "other": false }));

    let edit_path = rig.base.join("fact-edit.json");
    fs::write(&edit_path, r#"{"value":2}"#).unwrap();
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        proposal,
        "--edit",
        edit_path.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "out={out} err={err}");
    assert!(
        err.contains("refused (approval-lineage-stale)"),
        "err={err}"
    );
    assert!(
        err.contains("not citable") && err.contains("other"),
        "err={err}"
    );

    let work = rig.open_work();
    let accepted_content = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            matches!(
                e.event_type,
                bonsai_substrate::events::EventType::Link
                    | bonsai_substrate::events::EventType::FactAdded
                    | bonsai_substrate::events::EventType::FactReplaced
            )
        })
        .count();
    assert_eq!(accepted_content, 0);
    let refusals = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            e.event_type == bonsai_substrate::events::EventType::RejectedClaim
                && e.payload.get("reason").and_then(Value::as_str)
                    == Some(bonsai_substrate::events::RejectReason::ApprovalLineageStale.as_str())
        })
        .count();
    assert_eq!(refusals, 1);
    assert!(work.fold_json(None)["facts"].as_array().unwrap().is_empty());
}

#[test]
fn approve_batch_refuses_queued_proposals_when_cited_trunk_not_citable() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let target = arrive(&mut other, "batch queued body", None, None);
    drop(other);
    let mut work = rig.open_work();
    add_belief(&mut work, "batch citable claim");
    drop(work);

    for claim in ["batch.citable.one", "batch.citable.two"] {
        let (code, _, err) = rig.run(&[
            "--trunk",
            "work",
            "--author",
            "agent",
            "fact",
            claim,
            "value",
            "1",
            "--cite",
            &format!("other:{target}:0:5"),
        ]);
        assert_eq!(code, 1, "err={err}");
    }
    assert_eq!(pending_proposals(&rig).len(), 2);

    rig.write_registry_citable(&[], json!({ "other": false }));

    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        "--batch",
        "--type",
        "fact-added",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let token = batch_token(&out);
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        "--batch",
        "--type",
        "fact-added",
        "--plan",
        &token,
    ]);
    assert_eq!(code, 1, "out={out} err={err}");
    assert!(out.contains("approved 0 of 2"), "out={out}");
    assert!(
        err.contains("not citable") && err.contains("other"),
        "err={err}"
    );

    let work = rig.open_work();
    let accepted_content = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            matches!(
                e.event_type,
                bonsai_substrate::events::EventType::Link
                    | bonsai_substrate::events::EventType::FactAdded
                    | bonsai_substrate::events::EventType::FactReplaced
            )
        })
        .count();
    assert_eq!(accepted_content, 0);
    let refusals = work
        .log()
        .events()
        .iter()
        .filter(|e| {
            e.event_type == bonsai_substrate::events::EventType::RejectedClaim
                && e.payload.get("reason").and_then(Value::as_str)
                    == Some(bonsai_substrate::events::RejectReason::ApprovalLineageStale.as_str())
        })
        .count();
    assert_eq!(refusals, 2);
    assert!(work.fold_json(None)["facts"].as_array().unwrap().is_empty());
}

// ---------------------------------------------------- slice 4 aliases

#[test]
fn cli_alias_commands_list_add_update_remove_and_errors() {
    let rig = Rig::new();

    let (code, out, err) = rig.run(&["alias"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(out.trim(), "no aliases");

    let (code, out, err) = rig.run(&["alias", "old", "other"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("alias old -> other"), "out={out}");
    assert_eq!(rig.registry_doc()["aliases"], json!({ "old": "other" }));

    // Updating an existing alias replaces its target in place.
    let (code, out, err) = rig.run(&["alias", "old", "work"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(rig.registry_doc()["aliases"], json!({ "old": "work" }));
    assert_eq!(rig.registry_doc()["aliases"].as_object().unwrap().len(), 1);

    // Listing is sorted, one alias per line.
    let (code, out, err) = rig.run(&["alias", "zeta", "old"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&["alias"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(out, "old -> work\nzeta -> old\n");

    // Collision with a registered Trunk, self-alias, and a chain cycle.
    let (code, out, err) = rig.run(&["alias", "work", "other"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("registered Trunk name") && err.contains("work"),
        "err={err}"
    );
    let (code, out, err) = rig.run(&["alias", "loop", "loop"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(err.contains("alias cycle"), "err={err}");
    let (code, out, err) = rig.run(&["alias", "x", "y"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&["alias", "y", "x"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("alias cycle") && err.contains("y -> x -> y"),
        "err={err}"
    );

    // Invalid name, missing target, bad selector combinations, --trunk.
    let (code, out, err) = rig.run(&["alias", "bad name", "work"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(err.contains("invalid alias name"), "err={err}");
    let (code, out, err) = rig.run(&["alias", "old"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(err.contains("needs a target"), "err={err}");
    let (code, out, err) = rig.run(&["alias", "old", "work", "--remove"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(err.contains("not both"), "err={err}");
    let (code, out, err) = rig.run(&["alias", "ghost", "--remove"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("no alias named") && err.contains("ghost"),
        "err={err}"
    );
    let (code, out, err) = rig.run(&["--trunk", "work", "alias"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(err.contains("--trunk"), "err={err}");

    // Remove.
    let (code, out, err) = rig.run(&["alias", "old", "--remove"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("removed alias old -> work"), "out={out}");
    let aliases = rig.registry_doc()["aliases"].clone();
    assert!(aliases.get("old").is_none(), "aliases={aliases}");
    assert_eq!(aliases["zeta"], "old");
    assert_eq!(aliases["x"], "y");
}

#[test]
fn cli_alias_selection_and_canonical_writes() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let other_digest = arrive(&mut other, "cited alias body", Some("vault/alias.md"), None);
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "alias claim");
    let local_digest = arrive(&mut work, "local alias body", Some("vault/local.md"), None);
    drop(work);
    rig.set_aliases(json!({ "old": "other", "selfold": "work" }));

    // --trunk old selects the alias target for reads.
    let (code, out, err) = rig.run(&["--trunk", "old", "show", &other_digest]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(out.trim(), "cited alias body");
    // BONSAI_TRUNK=old resolves through the alias too.
    let (code, out, err) = rig.run_env(&["show", &other_digest], &[("BONSAI_TRUNK", "old")]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(out.trim(), "cited alias body");
    // Writes through --trunk old land in the target store.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "old",
        "--author",
        "human",
        "believe",
        "believed via alias",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let other_fold = rig.open_other().fold_json(None);
    assert_eq!(
        other_fold["beliefs"].as_object().unwrap().len(),
        1,
        "other_fold={other_fold}"
    );

    // New foreign pointers store the canonical target name, not the alias.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &other_digest,
        "--target-trunk",
        "old",
        "--length",
        "5",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "alias.fact",
        "value",
        "1",
        "--cite",
        &format!("old:{other_digest}:0:5"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    // A self-alias canonicalizes to the local 3-key pointer.
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &local_digest,
        "--target-trunk",
        "selfold",
        "--length",
        "5",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "fact",
        "selfold.fact",
        "value",
        "1",
        "--cite",
        &format!("selfold:{local_digest}:0:5"),
    ]);
    assert_eq!(code, 0, "out={out} err={err}");

    let folded = rig.open_work().fold_json(None);
    let links = folded["links"].as_array().unwrap();
    let foreign_links: Vec<&Value> = links
        .iter()
        .filter(|l| l["target"].get("trunk").is_some())
        .collect();
    assert_eq!(foreign_links.len(), 1, "folded={folded}");
    assert_eq!(foreign_links[0]["target"]["trunk"], "other");
    let self_link = links
        .iter()
        .find(|l| l["target"]["hash"] == local_digest.as_str())
        .unwrap();
    assert_eq!(self_link["target"].as_object().unwrap().len(), 3);
    assert!(!self_link["target"]
        .as_object()
        .unwrap()
        .contains_key("trunk"));

    let facts = folded["facts"].as_array().unwrap();
    let foreign_fact = facts
        .iter()
        .find(|f| f["claim_id"] == claim_id("alias.fact").as_str())
        .unwrap();
    assert_eq!(foreign_fact["cites"][0]["trunk"], "other");
    assert_eq!(foreign_fact["cites"][0]["length"], 5);
    let self_fact = facts
        .iter()
        .find(|f| f["claim_id"] == claim_id("selfold.fact").as_str())
        .unwrap();
    assert_eq!(self_fact["cites"][0].as_object().unwrap().len(), 3);
    assert!(!self_fact["cites"][0]
        .as_object()
        .unwrap()
        .contains_key("trunk"));

    // citable:false on the canonical target blocks writes via the alias,
    // naming the canonical Trunk.
    let mut doc = rig.registry_doc();
    doc["citable"] = json!({ "other": false });
    rig.write_registry_doc(&doc);
    let before = events_len(&rig.open_work());
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &other_digest,
        "--target-trunk",
        "old",
        "--length",
        "5",
    ]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("not citable") && err.contains("other"),
        "err={err}"
    );
    assert_eq!(events_len(&rig.open_work()), before);

    // A citable flag under the alias key name is not consulted: the canonical
    // target's default (citable) allows the write.
    let mut doc = rig.registry_doc();
    doc["citable"] = json!({ "old": false });
    rig.write_registry_doc(&doc);
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &other_digest,
        "--target-trunk",
        "old",
        "--length",
        "5",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(events_len(&rig.open_work()), before + 1);

    // A missing alias target names both the alias and the missing target.
    rig.set_aliases(json!({ "old": "gone" }));
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "cite",
        &claim,
        &other_digest,
        "--target-trunk",
        "old",
        "--length",
        "5",
    ]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("dangling: trunk-unregistered") && err.contains("alias \"old\" -> \"gone\""),
        "err={err}"
    );
    let (code, out, err) = rig.run(&["--trunk", "old", "verify"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("no Trunk named 'old'") && err.contains("alias -> 'gone'"),
        "err={err}"
    );
}

#[test]
fn cli_old_name_pointers_resolve_after_rename_and_approve_unchanged() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let target = arrive(&mut other, "old pointer body", Some("vault/doc.md"), None);
    drop(other);
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "rename claim");
    add_link(
        &mut work,
        &claim,
        foreign(&target, 0, 11, "old"),
        "supports",
    );
    drop(work);

    // Register `old` as a real Trunk pointing at the same store.
    let mut doc = rig.registry_doc();
    doc["trunks"]["old"] = json!(rig.other.display().to_string());
    rig.write_registry_doc(&doc);

    // Queue agent proposals whose pointer names `old`.
    for batch_claim in ["queued.old", "queued.old.batch"] {
        let (code, out, err) = rig.run(&[
            "--trunk",
            "work",
            "--author",
            "agent",
            "fact",
            batch_claim,
            "value",
            "1",
            "--cite",
            &format!("old:{target}:0:4"),
        ]);
        assert_eq!(code, 1, "out={out} err={err}");
    }
    let proposals = pending_proposals(&rig);
    assert_eq!(proposals.len(), 2, "proposals={proposals:?}");
    let is_queued_old = |p: &String| -> bool {
        rig.open_work()
            .log()
            .get_by_hash(p)
            .map(|e| {
                e.payload
                    .get("event")
                    .and_then(|embedded| embedded.get("payload"))
                    .and_then(|payload| payload.get("claim"))
                    .and_then(Value::as_str)
                    == Some("queued.old")
            })
            .unwrap_or(false)
    };
    let proposal = proposals
        .iter()
        .find(|p| is_queued_old(p))
        .cloned()
        .expect("queued.old proposal");

    // Rename the registry entry old -> new, keeping the path + alias.
    let mut doc = rig.registry_doc();
    let old_path = doc["trunks"]["old"].clone();
    doc["trunks"].as_object_mut().unwrap().remove("old");
    doc["trunks"]["new"] = old_path;
    doc["aliases"] = json!({ "old": "new" });
    rig.write_registry_doc(&doc);

    // Stored pointer keeps `old`; reads resolve through the alias.
    let (code, out, err) = rig.run(&["--trunk", "work", "links", &claim, "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let links: Value = serde_json::from_str(out.trim()).unwrap();
    let row = links["outgoing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["target"]["hash"] == target.as_str())
        .expect("foreign link row");
    assert_eq!(row["status"], "resolved", "{row}");
    assert_eq!(row["trunk"], "old", "displayed name stays stored: {row}");

    let (code, out, err) = rig.run(&["--trunk", "work", "stale-evidence", "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let report: Value = serde_json::from_str(out.trim()).unwrap();
    assert!(
        !report["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["target"] == target.as_str()),
        "resolved old-name pointer appeared stale: {report}"
    );

    let (code, out, err) = rig.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("cross-trunk old: resolved"), "out={out}");

    // Approve the queued proposal: re-checked through the alias and appended
    // with the queued payload unchanged (pointer still names `old`).
    let (code, out, err) = rig.run(&["--trunk", "work", "--author", "human", "approve", &proposal]);
    assert_eq!(code, 0, "out={out} err={err}");
    let remaining = pending_proposals(&rig);
    assert_eq!(remaining.len(), 1, "{remaining:?}");

    let work_c = rig.open_work();
    let proposal_event = work_c.log().get_by_hash(&proposal).expect("proposal event");
    let embedded = proposal_event.payload["event"].clone();
    let approved = work_c
        .log()
        .events()
        .into_iter()
        .find(|e| {
            e.event_type == bonsai_substrate::events::EventType::FactAdded
                && e.payload.get("claim") == Some(&json!("queued.old"))
        })
        .expect("approved fact event");
    assert_eq!(
        approved.payload, embedded["payload"],
        "queued payload appended unchanged"
    );
    let folded = work_c.fold_json(None);
    let fact = folded["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim"] == "queued.old")
        .expect("approved fact");
    assert_eq!(
        fact["cites"][0]["trunk"], "old",
        "stored pointer unchanged: {fact}"
    );
    assert_eq!(fact["cites"][0]["hash"], target.as_str());
    assert_eq!(fact["cites"][0]["offset"], 0);
    assert_eq!(fact["cites"][0]["length"], 4);

    // view resolves the stored `old` pointer through the alias.
    let (code, out, err) = rig.run(&["--trunk", "work", "view", &claim_id("queued.old"), "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let view: Value = serde_json::from_str(out.trim()).unwrap();
    let cite = &view["cites"][0];
    assert_eq!(cite["trunk"], "old", "{view}");
    assert_eq!(cite["status"], "resolved", "{view}");
    assert_eq!(cite["text"], "old", "excerpt={view}");

    // approve --batch also re-checks the old-name pointer through the alias
    // and appends the queued payload unchanged.
    let batch_proposal = remaining[0].clone();
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        "--batch",
        "--type",
        "fact-added",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    let token = batch_token(&out);
    let (code, out, err) = rig.run(&[
        "--trunk",
        "work",
        "--author",
        "human",
        "approve",
        "--batch",
        "--type",
        "fact-added",
        "--plan",
        &token,
    ]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("approved 1 of 1"), "out={out}");
    let work_c = rig.open_work();
    let batch_event = work_c
        .log()
        .get_by_hash(&batch_proposal)
        .expect("batch proposal event");
    let batch_embedded = batch_event.payload["event"].clone();
    let batch_fact = work_c
        .log()
        .events()
        .into_iter()
        .find(|e| {
            e.event_type == bonsai_substrate::events::EventType::FactAdded
                && e.payload.get("claim") == Some(&json!("queued.old.batch"))
        })
        .expect("batch-approved fact event");
    assert_eq!(
        batch_fact.payload, batch_embedded["payload"],
        "queued batch payload appended unchanged"
    );
    assert_eq!(
        batch_fact.payload["cites"][0]["trunk"], "old",
        "stored batch pointer unchanged"
    );
}

#[test]
fn cli_dangling_alias_reports_alias_and_missing_target() {
    let rig = Rig::new();
    let mut work = rig.open_work();
    let claim = add_belief(&mut work, "dangling alias claim");
    add_link(
        &mut work,
        &claim,
        foreign(&"c".repeat(64), 0, 1, "old"),
        "supports",
    );
    add_link(
        &mut work,
        &claim,
        foreign(&"d".repeat(64), 0, 1, "chain"),
        "supports",
    );
    drop(work);
    rig.set_aliases(json!({ "old": "gone", "chain": "mid", "mid": "end" }));

    let (code, out, err) = rig.run(&["--trunk", "work", "links", &claim]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("dangling: trunk-unregistered"), "out={out}");
    assert!(out.contains("alias \"old\" -> \"gone\""), "out={out}");
    assert!(out.contains("no Trunk named \"gone\""), "out={out}");
    assert!(out.contains("alias \"chain\" -> \"end\""), "out={out}");
    assert!(out.contains("no Trunk named \"end\""), "out={out}");

    let (code, out, err) = rig.run(&["--trunk", "work", "links", &claim, "--json"]);
    assert_eq!(code, 0, "out={out} err={err}");
    let links: Value = serde_json::from_str(out.trim()).unwrap();
    let row = links["outgoing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["trunk"] == "old")
        .unwrap();
    assert_eq!(row["status"], "dangling", "{row}");
    assert_eq!(row["dangling"], "trunk-unregistered", "{row}");
    assert_eq!(row["target"]["trunk"], "old", "{row}");

    let (code, out, err) = rig.run(&["--trunk", "work", "verify", "--cross-trunk"]);
    assert_ne!(code, 0, "out={out} err={err}");
    assert!(
        out.contains("cross-trunk old: dangling: trunk-unregistered"),
        "out={out}"
    );
    assert!(
        out.contains("alias \"old\" -> \"gone\"") && out.contains("no Trunk named \"gone\""),
        "out={out}"
    );
    assert!(
        out.contains("cross-trunk chain: dangling: trunk-unregistered"),
        "out={out}"
    );
    assert!(out.contains("alias \"chain\" -> \"end\""), "out={out}");
}

#[test]
fn cli_plant_and_chop_refuse_alias_names_and_chop_target_leaves_alias() {
    let rig = Rig::new();
    let mut other = rig.open_other();
    let target = arrive(&mut other, "chop alias body", None, None);
    drop(other);
    rig.set_aliases(json!({ "old": "other" }));

    let before = rig.registry_doc();
    let (code, out, err) = rig.run(&["plant", "old"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("cannot plant") && err.contains("alias for Trunk") && err.contains("other"),
        "err={err}"
    );
    let after = rig.registry_doc();
    assert_eq!(after["trunks"], before["trunks"], "registry trunks changed");
    assert_eq!(after["aliases"], before["aliases"]);

    // chop <alias> refuses and never touches the target, even with --delete.
    let (code, out, err) = rig.run(&["chop", "old", "--delete", "--force"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("cannot chop") && err.contains("alias for Trunk") && err.contains("other"),
        "err={err}"
    );
    assert!(rig.other.is_dir(), "target store must not be deleted");
    assert_eq!(
        rig.registry_doc()["trunks"]["other"],
        json!(rig.other.display().to_string())
    );

    // Chopping the real target leaves the inbound alias (dangling).
    let (code, out, err) = rig.run(&["chop", "other"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("chopped 'other'"), "out={out}");
    let doc = rig.registry_doc();
    assert!(doc["trunks"].get("other").is_none(), "doc={doc}");
    assert_eq!(
        doc["aliases"]["old"], "other",
        "inbound alias left dangling: {doc}"
    );
    let (code, out, err) = rig.run(&["--trunk", "old", "show", &target]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("no Trunk named 'old'") && err.contains("alias -> 'other'"),
        "err={err}"
    );

    // Replanting the target makes the alias resolve again.
    let other_path = rig.other.display().to_string();
    let (code, out, err) = rig.run(&["plant", "other", "--path", &other_path]);
    assert_eq!(code, 0, "out={out} err={err}");
    let (code, out, err) = rig.run(&["--trunk", "old", "show", &target]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert_eq!(out.trim(), "chop alias body");
}

#[test]
fn cli_alias_roots_write_canonical_key_and_climb_hints() {
    let rig = Rig::new();
    let root_dir = rig.base.join("alias-root");
    fs::create_dir_all(&root_dir).unwrap();
    rig.set_aliases(json!({ "old": "work" }));

    // A pre-existing roots entry keyed by the old name is left untouched (and
    // ignored once the alias resolves).
    let mut doc = rig.registry_doc();
    doc["roots"]["old"] = json!({ "legacy": rig.vault.display().to_string() });
    rig.write_registry_doc(&doc);

    // Adding a root via the alias stores it under the canonical name.
    let root_str = root_dir.display().to_string();
    let (code, out, err) = rig.run(&["--trunk", "old", "roots", "add", "v", &root_str]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(
        out.contains("root 'v'") && out.contains("'work'"),
        "out={out}"
    );
    let doc = rig.registry_doc();
    assert!(doc["roots"]["work"]["v"].is_string(), "doc={doc}");
    assert!(
        doc["roots"]["old"].get("legacy").is_some(),
        "legacy old-name entry left untouched: {doc}"
    );
    assert!(
        doc["roots"]["old"].get("v").is_none(),
        "root not written under alias key: {doc}"
    );

    // Listing through the alias and the canonical name agree.
    for trunk in ["old", "work"] {
        let (code, out, err) = rig.run(&["--trunk", trunk, "roots"]);
        assert_eq!(code, 0, "trunk={trunk} out={out} err={err}");
        assert!(
            out.contains("roots for 'work'") && out.contains("  v"),
            "trunk={trunk} out={out}"
        );
        let (code, out, err) = rig.run(&["--trunk", trunk, "roots", "--json"]);
        assert_eq!(code, 0, "trunk={trunk} out={out} err={err}");
        let map: Value = serde_json::from_str(out.trim()).unwrap();
        assert!(map.get("v").is_some(), "trunk={trunk} map={map}");
    }

    // climb names the alias and its missing target; plain unknown stays plain.
    rig.set_aliases(json!({ "old": "gone" }));
    let (code, out, err) = rig.run(&["climb", "old"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("no Trunk named 'old'") && err.contains("alias -> 'gone'"),
        "err={err}"
    );
    let (code, out, err) = rig.run(&["climb", "nope"]);
    assert_eq!(code, 2, "out={out} err={err}");
    assert!(
        err.contains("no Trunk named 'nope'") && !err.contains("alias ->"),
        "err={err}"
    );

    // climb through a live alias lands on the canonical Trunk.
    rig.set_aliases(json!({ "old": "work" }));
    let (code, out, err) = rig.run(&["climb", "old"]);
    assert_eq!(code, 0, "out={out} err={err}");
    assert!(out.contains("climbed into 'work'"), "out={out}");
    assert_eq!(rig.registry_doc()["current"], "work");
}
