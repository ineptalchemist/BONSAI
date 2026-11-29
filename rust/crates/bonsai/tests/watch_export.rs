//! Integration tests for the Obsidian integration ops (2026-11-29 spec):
//! the ingest selection (frontmatter opt-in + folder rules + exclusions),
//! the watch pass (track → refresh → export), and the read-only mirror.
//! Library-level against isolated temp trunks — no env mutation.

use std::fs;
use std::path::PathBuf;

use bonsai::ops::{export, glob_match, secret_shape, select, watch_pass, ExportReport};
use bonsai::{membership_key, AppendResult, Contract};

fn must_append(c: &mut Contract, event: serde_json::Value) -> String {
    match c.append(&event, "human") {
        AppendResult::Accept(a) => a.event.hash,
        other => panic!("append rejected: {other:?}"),
    }
}
use bonsai_substrate::events::FactKind;
use bonsai_substrate::log::AppendResult as _;
use bonsai_substrate::trunk::TrunkRegistry;

struct Rig {
    base: PathBuf,
    store: PathBuf,
    vault: PathBuf,
    mirror: PathBuf,
    registry: TrunkRegistry,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl Rig {
    /// A trunk `t1` with one watch rule over `vault/` (all .md, kind note) and
    /// the mirror at `mirror/`.
    fn new() -> Rig {
        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "bonsai-watch-test-{}-{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&base);
        let store = base.join("store");
        let vault = base.join("vault");
        let mirror = base.join("mirror");
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&vault).unwrap();
        let registry_path = base.join("trunks.json");
        let registry = serde_json::json!({
            "current": "t1",
            "trunks": { "t1": store.display().to_string() },
            "roots": { "t1": { "vault": vault.display().to_string() } },
            "watch": { "t1": [ { "path": vault.display().to_string(), "kind": "note" } ] },
            "mirror": { "t1": mirror.display().to_string() },
        });
        fs::write(&registry_path, registry.to_string()).unwrap();
        let registry = TrunkRegistry::load(Some(registry_path)).unwrap();
        Rig { base, store, vault, mirror, registry }
    }

    fn contract(&self) -> Contract {
        Contract::open(&self.store)
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.vault.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn track_facts(&self) -> Vec<String> {
        let c = self.contract();
        let folded = c.fold(None);
        let mut out: Vec<String> = folded
            .facts
            .iter()
            .filter(|((k, _), _)| *k == FactKind::Track)
            .map(|((_, _), f)| f.claim.clone())
            .collect();
        out.sort();
        out
    }

    fn pass(&self) -> Vec<String> {
        watch_pass(&self.store, "t1", &self.registry).unwrap()
    }
}

fn fm(body: &str) -> String {
    format!("---\nbonsai: true\n---\n\n{body}")
}

#[test]
fn glob_match_basics() {
    assert!(glob_match("**/*.md", "a/b/c.md"));
    assert!(glob_match("**/*.md", "c.md"));
    assert!(glob_match("*.md", "c.md"));
    assert!(!glob_match("*.md", "a/c.md"));
    assert!(glob_match("agent_research/**", "agent_research/x/y.md"));
    assert!(!glob_match("agent_research/**", "notes/x.md"));
    assert!(glob_match("a/*.md", "a/b.md"));
    assert!(glob_match("a?c.md", "abc.md"));
    assert!(!glob_match("a?c.md", "abbc.md"));
    assert!(glob_match("a/b.md", "a/b.md"));
}

#[test]
fn secret_shape_matches() {
    let long = "A".repeat(40);
    assert_eq!(
        secret_shape(format!("token github_pat_{long} here").as_bytes()),
        Some("github fine-grained PAT")
    );
    assert_eq!(
        secret_shape(format!("key ghp_{}x", "a".repeat(36)).as_bytes()),
        Some("github token")
    );
    assert_eq!(
        secret_shape(format!("sk-{}", "a".repeat(34)).as_bytes()),
        Some("openai-style key")
    );
    assert_eq!(
        secret_shape(format!("sk-ant-{}", "k".repeat(25)).as_bytes()),
        Some("anthropic key")
    );
    assert_eq!(
        secret_shape(b"key AKIAABCDEFGHIJKLMNOP and more"),
        Some("aws access key id")
    );
    assert_eq!(
        secret_shape(b"-----BEGIN RSA PRIVATE KEY-----"),
        Some("private key block")
    );
    // Prose stays clean: short runs and quoted examples with breaks.
    assert_eq!(secret_shape(b"use sk-1234 in the docs"), None);
    assert_eq!(secret_shape(b"the github_pat_ prefix marks a PAT"), None);
    assert_eq!(secret_shape(b"AKIA short is fine"), None);
}

#[test]
fn frontmatter_and_junk() {
    use bonsai::ops::{frontmatter_scalar, is_junk_rel};
    let text = "---\nbonsai: true\nbonsai-trunk: projects\ntitle: \"My note\"\n---\n\nbody\n";
    assert_eq!(frontmatter_scalar(text, "bonsai"), Some("true".to_string()));
    assert_eq!(frontmatter_scalar(text, "bonsai-trunk"), Some("projects".to_string()));
    assert_eq!(frontmatter_scalar(text, "title"), Some("My note".to_string()));
    assert_eq!(frontmatter_scalar(text, "absent"), None);
    assert_eq!(frontmatter_scalar("no frontmatter", "bonsai"), None);
    assert_eq!(frontmatter_scalar("---\nbonsai: false\n---\n", "bonsai"), Some("false".to_string()));

    assert!(is_junk_rel(".obsidian/plugins/x.json"));
    assert!(is_junk_rel("notes/.sync-conflict-20261129-a.md"));
    assert!(is_junk_rel("notes/draft.md.tmp"));
    assert!(!is_junk_rel("notes/real.md"));
}

#[test]
fn selection_tracks_arrives_and_deselects() {
    let rig = Rig::new();
    rig.write("keep.md", &fm("kept note body\n"));
    rig.write("optout.md", "---\nbonsai: false\n---\n\nnope\n");
    rig.write("plain.md", "no frontmatter at all\n");
    rig.write(".obsidian/x.md", "hidden\n");
    rig.write("sub/deep.md", &fm("nested note\n"));

    let lines = rig.pass();
    // A folder rule selects every matching .md except `bonsai: false` (D2/D3):
    // keep, plain, and sub/deep track and arrive; optout and junk do not.
    assert_eq!(
        rig.track_facts(),
        vec!["vault/keep.md", "vault/plain.md", "vault/sub/deep.md"]
    );
    let c = rig.contract();
    let folded = c.fold(None);
    let notes = folded
        .artifacts
        .values()
        .filter(|a| a.current && a.kind.as_ref().map(|k| k.as_str()) == Some("note"))
        .count();
    assert_eq!(notes, 3, "all selected notes arrived with kind note");
    assert!(lines.iter().any(|l| l.contains("tracked 3 new note(s)")));

    // Idempotent: a second pass writes nothing.
    let lines2 = rig.pass();
    assert!(
        !lines2.iter().any(|l| l.contains("tracked") || l.contains("arrived")),
        "second pass must be quiet: {lines2:?}"
    );

    // Deselect: flipping keep.md to false stops mirroring and reports.
    rig.write("keep.md", "---\nbonsai: false\n---\n\nkept note body v2\n");
    let lines3 = rig.pass();
    assert!(lines3.iter().any(|l| l.contains("deselected vault/keep.md")));
    let c = rig.contract();
    let folded = c.fold(None);
    let digest = folded
        .artifacts
        .values()
        .find(|a| a.current && a.source_uri.as_deref() == Some("vault/keep.md"))
        .unwrap()
        .digest
        .clone();
    // The deselected note's head still shows the OLD body — not refreshed.
    let blob = String::from_utf8_lossy(&c.resolve(&digest).unwrap()).into_owned();
    assert!(blob.contains("kept note body\n"));
    assert!(!blob.contains("v2"));
}

#[test]
fn opt_in_beats_folder_exclude_but_exclude_wins() {
    let mut rig = Rig::new();
    // Narrow the folder rule: only docs/**.
    let registry_path = rig.registry.path.clone();
    let mut reg = TrunkRegistry::load(Some(registry_path.clone())).unwrap();
    reg.watch.insert(
        "t1".into(),
        vec![bonsai_substrate::trunk::WatchRoot {
            path: rig.vault.clone(),
            include: vec!["docs/**".into()],
            exclude: vec!["docs/internal/**".into()],
            kind: Some("note".into()),
        }],
    );
    reg.save().unwrap();
    rig.registry = TrunkRegistry::load(Some(registry_path)).unwrap();

    rig.write("loose.md", &fm("opted in outside the glob\n"));
    rig.write("docs/in.md", "included by the folder rule\n");
    rig.write("docs/internal/secret-ish.md", "excluded dir\n");
    rig.write("docs/internal/opted.md", &fm("opt-in inside an excluded dir\n"));
    rig.pass();

    let tracked = rig.track_facts();
    assert_eq!(tracked, vec!["vault/docs/in.md", "vault/loose.md"]);
}

#[test]
fn secret_scan_skips_and_reports() {
    let rig = Rig::new();
    rig.write("clean.md", &fm("nothing here\n"));
    let long = "a".repeat(40);
    rig.write("dirty.md", &fm(&format!("oops ghp_{long}\n")));
    let lines = rig.pass();
    assert_eq!(rig.track_facts(), vec!["vault/clean.md", "vault/dirty.md"]);
    assert!(lines.iter().any(|l| l.contains("SKIPPED vault/dirty.md")));
    assert!(lines.iter().any(|l| l.contains("github token")));
    let c = rig.contract();
    let folded = c.fold(None);
    // The clean note arrived; the dirty one was never put in the store.
    let dirty = folded
        .artifacts
        .values()
        .any(|a| a.source_uri.as_deref() == Some("vault/dirty.md"));
    assert!(!dirty, "secret-bearing note must not arrive");
}

#[test]
fn mirror_tree_is_complete_and_idempotent() {
    let rig = Rig::new();
    let mut c = rig.contract();
    must_append(&mut c, serde_json::json!({"type": "topic-create", "payload": {"id": "_root", "name": "Root"}}));
    must_append(&mut c, serde_json::json!({"type": "topic-create", "payload": {"id": "jobs", "name": "Jobs"}}));
    must_append(&mut c, serde_json::json!({"type": "edge", "payload": {"from": "_root", "to": "jobs", "relation": "subtopic"}}));
    let schema_digest = c.put(b"# Trunk\n\n## Purpose\nTesting.\n");
    must_append(&mut c, serde_json::json!({"type": "artifact-arrived", "payload": {"sha256": schema_digest, "kind": "schema", "source_uri": "schema/root.md"}}));
    must_append(&mut c, serde_json::json!({"type": "fact-added", "payload": {"claim": membership_key("_root", &schema_digest), "kind": "membership", "value": schema_digest}}));

    rig.write("note-a.md", &fm("body of a\n"));
    rig.pass();

    // MOC: mermaid block, topics index, marker frontmatter.
    let moc = fs::read_to_string(rig.mirror.join("MOC.md")).unwrap();
    assert!(moc.contains("bonsai-mirror: true"));
    assert!(moc.contains("```mermaid"));
    assert!(moc.contains("graph TD") || moc.contains("flowchart"));
    assert!(moc.contains("[[topics/Jobs"));
    assert!(moc.contains("edit the source, not the mirror"));

    // Topic notes: _root and Jobs, with the subtopic edge as a wikilink.
    assert!(rig.mirror.join("topics/Root.md").exists());
    let jobs = fs::read_to_string(rig.mirror.join("topics/Jobs.md")).unwrap();
    assert!(jobs.contains("bonsai-topic: jobs"));
    let root = fs::read_to_string(rig.mirror.join("topics/Root.md")).unwrap();
    assert!(root.contains("[[topics/Jobs]]"));

    // Schema mirrored at the filing topic's slug.
    assert!(rig.mirror.join("schemas/Root.md").exists());

    // Note mirror: frontmatter lineage + verbatim body.
    let a = fs::read_to_string(rig.mirror.join("notes/note-a.md")).unwrap();
    assert!(a.contains("bonsai-mirror: true"));
    assert!(a.contains("source_uri: vault/note-a.md"));
    assert!(a.contains("kind: note"));
    assert!(a.contains("body of a"));

    // Idempotent: a second export writes nothing.
    let report = export(&rig.store, "t1", &rig.mirror).unwrap();
    assert_eq!(report.written, 0, "second export must write nothing");
    assert!(report.removed == 0);

    // Stale managed files are removed; foreign files are left alone.
    fs::write(rig.mirror.join("notes/stale.md"), "old").unwrap();
    fs::write(rig.mirror.join("keepme.txt"), "foreign").unwrap();
    let report = export(&rig.store, "t1", &rig.mirror).unwrap();
    assert_eq!(report.removed, 1);
    assert!(!rig.mirror.join("notes/stale.md").exists());
    assert!(rig.mirror.join("keepme.txt").exists());
}

#[test]
fn withdrawn_note_leaves_the_mirror_but_not_the_moc() {
    let rig = Rig::new();
    rig.write("gone.md", &fm("vanishing note\n"));
    rig.pass();

    // Withdraw the note's arrival.
    let mut c = rig.contract();
    let folded = c.fold(None);
    let artifact = folded
        .artifacts
        .values()
        .find(|a| a.current && a.source_uri.as_deref() == Some("vault/gone.md"))
        .unwrap()
        .clone();
    // Withdraw takes the arrival's event hash (the digest is the blob's).
    let event_hash = c.log().event_at(artifact.seq).unwrap().hash;
    must_append(&mut c, serde_json::json!({"type": "withdraw", "payload": {"target": event_hash, "reason": "false"}}));

    export(&rig.store, "t1", &rig.mirror).unwrap();
    assert!(!rig.mirror.join("notes/gone.md").exists());
    let moc = fs::read_to_string(rig.mirror.join("MOC.md")).unwrap();
    assert!(moc.contains("No current version"));
    assert!(moc.contains("vault/gone.md"));
}

#[test]
fn mirror_never_ingests_itself() {
    let mut rig = Rig::new();
    // A watch root that contains BOTH the vault and the mirror: the mirror
    // subtree must stay out of the selection even with an opt-in marker.
    let parent = rig.base.join("parent");
    let vault = parent.join("vault");
    let mirror = parent.join("mirror");
    fs::create_dir_all(&vault).unwrap();
    let registry_path = rig.base.join("trunks.json");
    let registry = serde_json::json!({
        "current": "t1",
        "trunks": { "t1": rig.store.display().to_string() },
        "roots": { "t1": { "parent": parent.display().to_string() } },
        "watch": { "t1": [ { "path": parent.display().to_string(), "kind": "note" } ] },
        "mirror": { "t1": mirror.display().to_string() },
    });
    fs::write(&registry_path, registry.to_string()).unwrap();
    rig.registry = TrunkRegistry::load(Some(registry_path)).unwrap();
    rig.vault = vault.clone();
    fs::create_dir_all(mirror.join("topics")).unwrap();
    fs::write(
        parent.join("real.md"),
        "---\nbonsai: true\n---\n\nreal note\n",
    )
    .unwrap();
    fs::write(
        mirror.join("MOC.md"),
        "---\nbonsai-mirror: true\n---\n\nmirror moc\n",
    )
    .unwrap();
    fs::write(
        mirror.join("topics/X.md"),
        "---\nbonsai-mirror: true\nbonsai: true\n---\n\na mirrored topic\n",
    )
    .unwrap();
    rig.pass();
    let tracked = rig.track_facts();
    assert_eq!(tracked, vec!["parent/real.md"]);
}

#[test]
fn marker_and_map_opt_in() {
    let rig = Rig::new();
    // A stray mirror-form file anywhere under the watch root is never a source.
    rig.write(
        "stray-mirror.md",
        "---\nbonsai-mirror: true\nbonsai: true\n---\n\ncopied mirror content\n",
    );
    // The single-line map form opts in.
    rig.write("mapped.md", "---\nbonsai: {trunk: t1}\n---\n\nmapped note\n");
    // A multi-line map is not recognized (documented v1 limitation).
    rig.write("multiline.md", "---\nbonsai:\n  trunk: t1\n---\n\nmultiline\n");
    rig.pass();
    let tracked = rig.track_facts();
    assert_eq!(tracked, vec!["vault/mapped.md", "vault/multiline.md", "vault/stray-mirror.md"].iter()
        .filter(|u| *u != &"vault/stray-mirror.md")
        .cloned()
        .collect::<Vec<_>>()
        .as_slice());
}

#[test]
fn export_report_shape() {
    let rig = Rig::new();
    rig.write("x.md", &fm("x\n"));
    rig.pass();
    let r: ExportReport = export(&rig.store, "t1", &rig.mirror).unwrap();
    assert_eq!(r.written, 0, "the watch pass already exported");
    assert!(r.unchanged > 0);
}
