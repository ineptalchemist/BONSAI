//! End-to-end stdio tests: spawn the real binary and speak JSON-RPC over
//! stdin/stdout, awaiting each response before sending the next (a stateful
//! server must not be tested with a fire-and-forget batch). Each test gets an
//! isolated Trunk via a temp `XDG_CONFIG_HOME`, so nothing touches real stores.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::{json, Value};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A temp store + a registry pointing at it; returns the config home.
fn temp_trunk() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!("bonsai-mcp-test-{}-{}", std::process::id(), n));
    let _ = fs::remove_dir_all(&base);
    let store = base.join("store");
    let cfg = base.join("cfg");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(cfg.join("bonsai")).unwrap();
    let registry = json!({
        "current": "t1",
        "trunks": { "t1": store.display().to_string() },
    });
    fs::write(cfg.join("bonsai").join("trunks.json"), registry.to_string()).unwrap();
    cfg
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Client {
    fn new(cfg: &Path, author: &str) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bonsai-mcp"))
            .env("XDG_CONFIG_HOME", cfg)
            .env("BONSAI_TRUNK", "t1")
            .env("BONSAI_AUTHOR", author)
            .env_remove("BONSAI_ROOT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn bonsai-mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            stdin,
            stdout,
            next_id: 0,
        }
    }

    /// Send a request and block until the matching response id arrives.
    fn rpc(&mut self, method: &str, params: Option<Value>) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(p) = params {
            msg["params"] = p;
        }
        writeln!(self.stdin, "{}", msg).unwrap();
        self.stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            if self.stdout.read_line(&mut line).unwrap() == 0 {
                panic!("server closed stdout before responding to id {id}");
            }
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                if v.get("id").and_then(Value::as_i64) == Some(id) {
                    return v;
                }
            }
        }
    }

    fn notify(&mut self, method: &str) {
        let msg = json!({ "jsonrpc": "2.0", "method": method });
        writeln!(self.stdin, "{}", msg).unwrap();
        self.stdin.flush().unwrap();
    }

    fn init(&mut self) {
        self.rpc(
            "initialize",
            Some(json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" }
            })),
        );
        self.notify("notifications/initialized");
    }

    /// Call a tool and return its parsed `{"ok":..,"result":..}` payload.
    fn call(&mut self, name: &str, args: Value) -> Value {
        let r = self.rpc(
            "tools/call",
            Some(json!({ "name": name, "arguments": args })),
        );
        let text = r["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no content for {name}: {r}"));
        serde_json::from_str(text).unwrap()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn initialize_advertises_instructions_and_identity() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    let r = c.rpc(
        "initialize",
        Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "0" }
        })),
    );
    let result = &r["result"];
    let instructions = result["instructions"]
        .as_str()
        .expect("initialize carries instructions");
    assert!(
        instructions.contains("orient"),
        "instructions should point at orient: {instructions}"
    );
    assert!(
        instructions.contains("trunk"),
        "instructions should mention trunk: {instructions}"
    );
    assert_eq!(
        result["serverInfo"]["name"]
            .as_str()
            .expect("serverInfo.name"),
        "bonsai-mcp"
    );
    c.notify("notifications/initialized");
}

#[test]
fn tools_list_and_write_read_roundtrip() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let tools = c.rpc("tools/list", Some(json!({})))["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(tools.len(), 23, "tools: {names:?}");
    for want in [
        "arrive",
        "believe",
        "fact",
        "file",
        "cite",
        "edge",
        "withdraw",
        "search",
        "recall",
        "fold",
        "show",
        "view",
        "queue",
        "topic",
        "schema",
        "check",
        "orient",
        "recent_activity",
        "links",
        "history",
        "verify",
        "preflight",
        "stale_evidence",
    ] {
        assert!(names.contains(&want), "missing tool {want}");
    }

    let arrived = c.call(
        "arrive",
        json!({ "content": "hello integration test", "kind": "note", "source_uri": "test/hello.md" }),
    );
    assert_eq!(arrived["result"]["accepted"], true);
    assert_eq!(arrived["result"]["digest"].as_str().unwrap().len(), 64);

    let folded = c.call("fold", json!({}));
    assert_eq!(folded["result"]["counts"]["artifacts"], 1);
    assert_eq!(folded["result"]["counts"]["topics"], 0);

    let searched = c.call("search", json!({ "query": "hello" }));
    assert!(!searched["result"]["hits"].as_array().unwrap().is_empty());
}

#[test]
fn agent_write_becomes_a_proposal() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "agent");
    c.init();

    let arrived = c.call(
        "arrive",
        json!({ "content": "agent scratch", "kind": "note", "source_uri": "test/a.md" }),
    );
    assert_eq!(arrived["result"]["accepted"], false);
    assert_eq!(arrived["result"]["reason"], "approval-required");
    assert_eq!(arrived["result"]["proposal"].as_str().unwrap().len(), 64);

    let queued = c.call("queue", json!({}));
    let props = queued["result"]["proposals"].as_array().unwrap();
    assert_eq!(props.len(), 1, "queue={queued}");
    assert_eq!(props[0]["proposed"], "artifact-arrived");
}

#[test]
fn agent_topic_lands_directly() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "agent");
    c.init();

    // topic-create is a direct agent write under the default preset — not
    // gated; it is surfaced for review via the review surface instead.
    let t = c.call("topic", json!({ "id": "new-topic", "name": "New" }));
    assert_eq!(t["result"]["accepted"], true);

    let folded = c.call("fold", json!({}));
    let topics = folded["result"]["topics"].as_array().unwrap();
    assert!(topics.iter().any(|tp| tp["id"] == "new-topic"));
}

#[test]
fn arrive_autosupersedes_same_uri() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let a1 = c.call(
        "arrive",
        json!({ "content": "v1", "kind": "note", "source_uri": "doc/x.md" }),
    );
    let d1 = a1["result"]["digest"].as_str().unwrap().to_string();

    let a2 = c.call(
        "arrive",
        json!({ "content": "v2", "kind": "note", "source_uri": "doc/x.md" }),
    );
    assert_eq!(a2["result"]["accepted"], true);
    let d2 = a2["result"]["digest"].as_str().unwrap().to_string();
    assert_ne!(d1, d2);

    // The second arrival links the first; only the second is current.
    let full = c.call("fold", json!({ "full": true }));
    let arts = full["result"]["artifacts"].as_object().unwrap();
    let e1 = arts.get(&d1).expect("first artifact");
    let e2 = arts.get(&d2).expect("second artifact");
    assert_eq!(e2["supersedes"], d1);
    assert_eq!(e2["current"], true);
    assert_eq!(e1["current"], false);
}

#[test]
fn show_caps_large_blob() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let big = "a".repeat(70_000);
    let a = c.call("arrive", json!({ "content": big, "kind": "note" }));
    let digest = a["result"]["digest"].as_str().unwrap().to_string();

    let capped = c.call("show", json!({ "digest": digest }));
    assert_eq!(capped["result"]["size"], 70_000);
    assert_eq!(capped["result"]["truncated"], true);
    assert!(capped["result"]["returned"].as_u64().unwrap() <= 65_536);

    let full = c.call("show", json!({ "digest": digest, "max_bytes": -1 }));
    assert_eq!(full["result"]["truncated"], false);
    assert_eq!(full["result"]["returned"], 70_000);
}

fn temp_two_trunks() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!("bonsai-mcp-2t-{}-{}", std::process::id(), n));
    let _ = fs::remove_dir_all(&base);
    let (s1, s2, cfg) = (base.join("s1"), base.join("s2"), base.join("cfg"));
    fs::create_dir_all(&s1).unwrap();
    fs::create_dir_all(&s2).unwrap();
    fs::create_dir_all(cfg.join("bonsai")).unwrap();
    let registry = json!({
        "current": "a",
        "trunks": { "a": s1.display().to_string(), "b": s2.display().to_string() },
    });
    fs::write(cfg.join("bonsai").join("trunks.json"), registry.to_string()).unwrap();
    cfg
}

#[test]
fn write_tools_roundtrip() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    assert_eq!(
        c.call("topic", json!({ "id": "t1", "name": "T1" }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call("topic", json!({ "id": "t2", "name": "T2" }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call(
            "edge",
            json!({ "from": "t1", "to": "t2", "relation": "subtopic" })
        )["result"]["accepted"],
        true
    );

    let a = c.call(
        "arrive",
        json!({ "content": "doc body", "kind": "note", "source_uri": "doc/a.md" }),
    );
    assert_eq!(a["result"]["accepted"], true);
    let digest = a["result"]["digest"].as_str().unwrap().to_string();

    assert_eq!(
        c.call("file", json!({ "topic": "t1", "item": digest }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call("believe", json!({ "text": "a claim" }))["result"]["accepted"],
        true
    );

    // view resolves the artifact by digest.
    let v = c.call("view", json!({ "reference": digest }));
    assert_eq!(v["result"]["type"], "artifact");
    assert_eq!(v["result"]["entry"]["source_uri"], "doc/a.md");

    assert_eq!(
        c.call(
            "withdraw",
            json!({ "target": digest, "reason": "replaced" })
        )["result"]["accepted"],
        true
    );

    // The subtopic edge shows in the fold.
    let full = c.call("fold", json!({ "full": true }));
    let topics = full["result"]["topics"].as_object().unwrap();
    let subs = topics.get("t1").unwrap()["subtopics"].as_array().unwrap();
    assert!(subs.iter().any(|s| s.as_str() == Some("t2")));
}

#[test]
fn cross_trunk_search() {
    let cfg = temp_two_trunks();
    let mut c = Client::new(&cfg, "human");
    c.init();

    assert_eq!(
        c.call(
            "arrive",
            json!({ "content": "shared needle here", "kind": "note", "trunk": "a" })
        )["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call(
            "arrive",
            json!({ "content": "shared needle there", "kind": "note", "trunk": "b" })
        )["result"]["accepted"],
        true
    );

    let r = c.call("search", json!({ "query": "needle", "trunk": "all" }));
    let hits = r["result"]["hits"].as_array().unwrap();
    let mut trunks: Vec<&str> = hits.iter().filter_map(|h| h["trunk"].as_str()).collect();
    trunks.sort();
    trunks.dedup();
    assert!(
        trunks.contains(&"a") && trunks.contains(&"b"),
        "trunks: {trunks:?}"
    );
}

#[test]
fn error_paths() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let bad = c.call("search", json!({ "query": "x", "trunk": "nope" }));
    assert_eq!(bad["ok"], false);
    assert!(bad["error"].as_str().unwrap().contains("no Trunk named"));

    let missing = c.call("show", json!({ "digest": "deadbeef" }));
    assert_eq!(missing["ok"], false);
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("no record matches"),
        "{missing}"
    );
}

#[test]
fn fact_kinds_are_bounded_to_value_choice_name() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // membership/track have dedicated writers; decision is retired; anything
    // else is not a fact kind. All are application-level errors, before any
    // append.
    for kind in ["membership", "track", "decision", "bogus"] {
        let r = c.call("fact", json!({ "kind": kind, "claim": "k", "value": "v" }));
        assert_eq!(r["ok"], false, "kind {kind} must be rejected: {r}");
        assert!(
            r["error"].as_str().unwrap().contains("kind must be one of"),
            "{r}"
        );
    }

    // The three CLI-surfaced kinds still land.
    assert_eq!(
        c.call(
            "fact",
            json!({ "kind": "name", "claim": "k.name", "value": "x" })
        )["result"]["accepted"],
        true
    );
}

#[test]
fn fact_overflow_literal_falls_back_to_string() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let r = c.call(
        "fact",
        json!({ "kind": "name", "claim": "test.overflow", "value": "1e999" }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");

    let folded = c.call("fold", json!({ "full": true }));
    let facts = folded["result"]["facts"].as_array().unwrap();
    let fact = facts
        .iter()
        .find(|f| f["claim"] == "test.overflow")
        .unwrap_or_else(|| panic!("fact missing: {folded}"));
    assert_eq!(fact["value"], json!("1e999"));
}

#[test]
fn links_history_and_verify() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // Two versions of one document: the second auto-supersedes the first.
    let v1 = c.call(
        "arrive",
        json!({ "content": "first version text", "kind": "note", "source_uri": "docs/doc.md" }),
    );
    assert_eq!(v1["result"]["accepted"], true);
    let v2 = c.call(
        "arrive",
        json!({ "content": "second version text", "kind": "note", "source_uri": "docs/doc.md" }),
    );
    assert_eq!(v2["result"]["accepted"], true);
    let head = v2["result"]["digest"].as_str().unwrap().to_string();

    // A belief citing the head makes an incoming link at the artifact.
    let b = c.call("believe", json!({ "text": "the second version says so" }));
    assert_eq!(b["result"]["accepted"], true);
    let belief = b["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("cite", json!({ "claim": belief, "target": head }))["result"]["accepted"],
        true
    );

    // Incoming links at the artifact, resolved from its source URI.
    let l = c.call("links", json!({ "reference": "docs/doc.md" }));
    assert_eq!(l["ok"], true, "links: {l}");
    assert_eq!(l["result"]["ref"], head);
    assert_eq!(l["result"]["type"], "artifact");
    assert_eq!(l["result"]["incoming"].as_array().unwrap().len(), 1);
    assert_eq!(l["result"]["incoming"][0]["claim"], belief);
    assert!(l["result"]["incoming"][0]["excerpt"]
        .as_str()
        .unwrap()
        .contains("second version"));

    // The belief's outgoing side names the artifact.
    let lb = c.call("links", json!({ "reference": belief }));
    assert_eq!(lb["result"]["outgoing"].as_array().unwrap().len(), 1);
    assert_eq!(lb["result"]["outgoing"][0]["target"]["hash"], head);

    // A topic is not a link anchor.
    assert_eq!(
        c.call("topic", json!({ "id": "area" }))["result"]["accepted"],
        true
    );
    let lt = c.call("links", json!({ "reference": "area" }));
    assert_eq!(lt["ok"], false);
    assert!(lt["error"].as_str().unwrap().contains("use `view`"));

    // History: two versions, newest first, only the head current; a bare
    // filename resolves by unique suffix.
    let h = c.call("history", json!({ "uri": "doc.md" }));
    assert_eq!(h["ok"], true, "history: {h}");
    assert_eq!(h["result"]["uri"], "docs/doc.md");
    let versions = h["result"]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["digest"], head);
    assert_eq!(versions[0]["current"], true);
    assert_eq!(versions[1]["current"], false);

    // Verify: chain and content are intact.
    let v = c.call("verify", json!({}));
    assert_eq!(v["ok"], true);
    assert_eq!(v["result"]["chain_ok"], true);
    assert_eq!(v["result"]["content_ok"], true);
    assert!(v["result"]["events"].as_u64().unwrap() >= 4);
}

#[test]
fn preflight_matches_the_write_verdict() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // An accepted write reports accepted:true and appends nothing.
    let ok = c.call(
        "preflight",
        json!({ "tool": "topic", "args": { "id": "pt" } }),
    );
    assert_eq!(ok["ok"], true, "preflight: {ok}");
    assert_eq!(ok["result"]["accepted"], true);
    assert_eq!(ok["result"]["would_append"], "topic-create");
    let topics = c.call("fold", json!({}))["result"]["counts"]["topics"]
        .as_u64()
        .unwrap();
    assert_eq!(topics, 0, "preflight must not append");

    // Input guards fire before the gate, exactly as the tools do.
    let empty = c.call(
        "preflight",
        json!({ "tool": "believe", "args": { "text": "" } }),
    );
    assert_eq!(empty["ok"], false);
    assert!(empty["error"].as_str().unwrap().contains("non-empty"));

    let bad = c.call(
        "preflight",
        json!({ "tool": "fact", "args": { "kind": "track", "claim": "k", "value": "v" } }),
    );
    assert_eq!(bad["ok"], false);
    assert!(bad["error"]
        .as_str()
        .unwrap()
        .contains("kind must be one of"));

    // Unknown tools are rejected with the list of write verbs.
    let unknown = c.call("preflight", json!({ "tool": "approve", "args": {} }));
    assert_eq!(unknown["ok"], false);
    assert!(unknown["error"]
        .as_str()
        .unwrap()
        .contains("unknown write tool"));

    // A gate refusal is reported with the exact reason a real write returns.
    let args = json!({ "kind": "value", "claim": "k.v", "value": "v" });
    let dry = c.call("preflight", json!({ "tool": "fact", "args": args.clone() }));
    assert_eq!(dry["result"]["accepted"], false);
    assert_eq!(dry["result"]["reason"], "fact-value-requires-cites");
    let real = c.call("fact", args);
    assert_eq!(real["result"]["reason"], "fact-value-requires-cites");
    // Neither the dry run nor the validation refusal queues a proposal.
    let queued = c.call("queue", json!({}));
    assert!(queued["result"]["proposals"].as_array().unwrap().is_empty());
}

#[test]
fn preflight_lints_representation() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // Key=value prose written as a belief: accepted, but linted to `fact`.
    let b = c.call(
        "preflight",
        json!({ "tool": "believe", "args": { "text": "opencode.version = 2.4.3" } }),
    );
    assert_eq!(b["result"]["accepted"], true, "{b}");
    let hints = b["result"]["hints"].as_array().unwrap();
    assert!(
        hints
            .iter()
            .any(|h| h.as_str().unwrap().contains("key=value")),
        "hints: {hints:?}"
    );

    // A clean prose belief carries no hint.
    let clean = c.call(
        "preflight",
        json!({ "tool": "believe", "args": { "text": "context management splits across two layers" } }),
    );
    assert_eq!(clean["result"]["hints"].as_array().unwrap().len(), 0);

    // A fact claim that is not `domain.aspect` is linted.
    let f = c.call(
        "preflight",
        json!({
            "tool": "fact",
            "args": { "kind": "value", "claim": "OpenCodeVersion", "value": "2.4.3", "cites": [] },
        }),
    );
    let fhints = f["result"]["hints"].as_array().unwrap();
    assert!(
        fhints
            .iter()
            .any(|h| h.as_str().unwrap().contains("domain.aspect")),
        "hints: {fhints:?}"
    );

    // A value fact without cites is linted (alongside the gate refusal).
    let v = c.call(
        "preflight",
        json!({ "tool": "fact", "args": { "kind": "value", "claim": "opencode.version", "value": "2.4.3" } }),
    );
    assert_eq!(v["result"]["accepted"], false);
    let vhints = v["result"]["hints"].as_array().unwrap();
    assert!(
        vhints.iter().any(|h| h.as_str().unwrap().contains("cite")),
        "hints: {vhints:?}"
    );

    // A dotless snake_case assignment is still key=value (`num_ctx = 8192`),
    // the exact shape that used to slip through.
    let dotted = c.call(
        "preflight",
        json!({ "tool": "believe", "args": { "text": "num_ctx = 8192" } }),
    );
    assert!(
        dotted["result"]["hints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h.as_str().unwrap().contains("key=value")),
        "{dotted}"
    );

    // False positives: ordinary prose with `=` or a capitalised subject is clean.
    for text in [
        "the ratio is 2 = 2 in this configuration",
        "Note: opencode.version = 2.4.3 was measured",
        "presence_penalty hurts tool calling",
    ] {
        let p = c.call(
            "preflight",
            json!({ "tool": "believe", "args": { "text": text } }),
        );
        assert_eq!(
            p["result"]["hints"].as_array().unwrap().len(),
            0,
            "unexpected hint for {text:?}: {p}"
        );
    }

    // A well-formed claim with a cite is clean: no false-positive lint.
    let good = c.call("preflight", json!({
        "tool": "fact",
        "args": { "kind": "value", "claim": "opencode.version", "value": "2.4.3", "cites": ["d:0:1"] },
    }));
    assert_eq!(
        good["result"]["hints"].as_array().unwrap().len(),
        0,
        "unexpected hint: {good}"
    );

    // Hints survive an unpreparable request (missing required argument), which
    // keeps the tools' error shape.
    let broken = c.call(
        "preflight",
        json!({ "tool": "fact", "args": { "kind": "value" } }),
    );
    assert_eq!(broken["ok"], false, "{broken}");
    assert!(!broken["hints"].as_array().unwrap().is_empty(), "{broken}");
}

#[test]
fn recent_activity_bonsai_type_vocabulary() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let art = c.call(
        "arrive",
        json!({ "content": "a doc", "kind": "note", "source_uri": "d/a.md" }),
    );
    let adig = art["result"]["digest"].as_str().unwrap().to_string();
    c.call("topic", json!({ "id": "t" }));
    let bel = c.call("believe", json!({ "text": "a claim" }));
    let bdig = bel["result"]["digest"].as_str().unwrap().to_string();
    c.call(
        "fact",
        json!({ "kind": "choice", "claim": "t.choice", "value": "x", "reason": "r" }),
    );

    // A bonsai-native type filter returns only that type.
    let ra = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "types": ["artifact"] }),
    );
    let items = ra["result"]["items"].as_array().unwrap();
    assert!(!items.is_empty());
    assert!(
        items.iter().all(|i| i["type"] == "artifact"),
        "items: {items:?}"
    );

    let rf = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "types": ["fact"] }),
    );
    let fitems = rf["result"]["items"].as_array().unwrap();
    assert!(!fitems.is_empty());
    assert!(
        fitems.iter().all(|i| i["type"] == "fact"),
        "items: {fitems:?}"
    );

    // Counts use bonsai's vocabulary, not Basic Memory's.
    let counts = ra["result"]["counts"].clone();
    assert!(counts.get("artifacts").is_some(), "counts: {counts}");
    assert!(counts.get("entities").is_none(), "counts: {counts}");
    assert!(counts.get("observations").is_none(), "counts: {counts}");

    // The old Basic Memory names are rejected.
    let old = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "types": ["entity"] }),
    );
    assert_eq!(old["ok"], false);
    assert!(old["error"].as_str().unwrap().contains("unknown type"));

    // Add structural volume: a membership (filed artifact) and a link (cite).
    c.call("file", json!({ "topic": "t", "item": adig }));
    c.call("cite", json!({ "claim": bdig, "target": adig }));

    // Counts partition the window: `relations` is the structural bucket total,
    // and `facts` counts value/choice facts only (so `relations` overlaps
    // neither edges/links nor facts when summed).
    let all = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "types": ["artifact", "topic", "belief", "fact", "relation"] }),
    );
    let counts = &all["result"]["counts"];
    let n = |k: &str| {
        counts[k]
            .as_u64()
            .unwrap_or_else(|| panic!("no count {k}: {counts}"))
    };
    assert_eq!(
        n("relations"),
        n("edges") + n("links") + n("fact_relations"),
        "counts: {counts}"
    );
    assert_eq!(
        n("artifacts")
            + n("topics")
            + n("beliefs")
            + n("facts")
            + n("relations")
            + n("withdrawals")
            + n("authority"),
        n("items"),
        "counts should partition the window: {counts}"
    );
    assert_eq!(n("fact_relations"), 1, "one membership fact: {counts}");
    assert_eq!(n("links"), 1, "one cite: {counts}");

    // The default view is content only: no edges, links, or membership facts.
    let dflt = c.call("recent_activity", json!({ "since": "2000-01-01" }));
    let ditems = dflt["result"]["items"].as_array().unwrap();
    assert!(
        ditems
            .iter()
            .all(|i| i["type"] != "edge" && i["type"] != "link" && i["fact_kind"] != "membership"),
        "default leaked structural rows: {ditems:?}"
    );
    assert_eq!(
        dflt["result"]["counts"]["facts"].as_u64().unwrap(),
        1,
        "only the choice fact counts as a fact"
    );
}

#[test]
fn cite_currency_historical_and_uri_targets() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let v1 = c.call(
        "arrive",
        json!({ "content": "version one content", "kind": "note", "source_uri": "docs/n.md" }),
    );
    let d1 = v1["result"]["digest"].as_str().unwrap().to_string();
    let b = c.call("believe", json!({ "text": "a claim about the doc" }));
    let belief = b["result"]["digest"].as_str().unwrap().to_string();

    // The head is citable.
    assert_eq!(
        c.call("cite", json!({ "claim": belief, "target": d1 }))["result"]["accepted"],
        true
    );

    // Advance the note; the old version is refused, the new head is citable.
    let v2 = c.call(
        "arrive",
        json!({ "content": "version two content", "kind": "note", "source_uri": "docs/n.md" }),
    );
    let d2 = v2["result"]["digest"].as_str().unwrap().to_string();
    let stale = c.call("cite", json!({ "claim": belief, "target": d1 }));
    assert_eq!(stale["result"]["accepted"], false, "{stale}");
    assert_eq!(stale["result"]["reason"], "cite-target-stale");
    assert_eq!(
        c.call("cite", json!({ "claim": belief, "target": d2 }))["result"]["accepted"],
        true
    );

    // A historical cite is the sanctioned path and must say why.
    let hist = c.call(
        "cite",
        json!({ "claim": belief, "target": d1, "historical": true, "reason_text": "the claim is about the retired wording" }),
    );
    assert_eq!(hist["result"]["accepted"], true, "{hist}");
    let noreason = c.call(
        "cite",
        json!({ "claim": belief, "target": d1, "historical": true }),
    );
    assert_eq!(noreason["ok"], false);
    assert!(noreason["error"].as_str().unwrap().contains("reason_text"));

    // A source URI resolves to the current head; suffixes are not accepted.
    let by_uri = c.call("cite", json!({ "claim": belief, "target": "docs/n.md" }));
    assert_eq!(by_uri["result"]["accepted"], true, "{by_uri}");
    let suffix = c.call("cite", json!({ "claim": belief, "target": "n.md" }));
    assert_eq!(suffix["ok"], false);
    assert!(suffix["error"]
        .as_str()
        .unwrap()
        .contains("exact source URI"));

    // Digests are lowercase; an uppercase hex string is treated as a URI and
    // fails resolution rather than dying later as an unresolvable target.
    let upper = c.call(
        "cite",
        json!({ "claim": belief, "target": d1.to_uppercase() }),
    );
    assert_eq!(upper["ok"], false);
    assert!(upper["error"].as_str().unwrap().contains("lowercase"));

    // preflight reports the same verdict without appending.
    let pf = c.call(
        "preflight",
        json!({ "tool": "cite", "args": { "claim": belief, "target": d1 } }),
    );
    assert_eq!(pf["result"]["accepted"], false);
    assert_eq!(pf["result"]["reason"], "cite-target-stale");
}

#[test]
fn stale_evidence_lists_drifted_cites() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let v1 = c.call(
        "arrive",
        json!({ "content": "old body", "kind": "note", "source_uri": "docs/e.md" }),
    );
    let d1 = v1["result"]["digest"].as_str().unwrap().to_string();
    let b = c.call("believe", json!({ "text": "claim" }));
    let belief = b["result"]["digest"].as_str().unwrap().to_string();
    let link = c.call("cite", json!({ "claim": belief, "target": d1 }));
    assert_eq!(link["result"]["accepted"], true);
    let link_event = link["result"]["hash"].as_str().unwrap().to_string();
    // A value fact grounded in the same version (embedded cite).
    let f = c.call(
        "fact",
        json!({ "kind": "value", "claim": "k.v", "value": "observed", "cites": [d1] }),
    );
    assert_eq!(f["result"]["accepted"], true, "{f}");

    // No drift yet.
    assert!(c.call("stale_evidence", json!({}))["result"]["rows"]
        .as_array()
        .unwrap()
        .is_empty());

    // The note advances: both groundings drift.
    let v2 = c.call(
        "arrive",
        json!({ "content": "new body", "kind": "note", "source_uri": "docs/e.md" }),
    );
    let d2 = v2["result"]["digest"].as_str().unwrap().to_string();
    // A deliberate historical cite adds a third row that is shown, not actioned.
    let hist = c.call(
        "cite",
        json!({ "claim": belief, "target": d1, "historical": true, "reason_text": "old wording" }),
    );
    assert_eq!(hist["result"]["accepted"], true, "{hist}");

    let rows = c.call("stale_evidence", json!({}))["result"]["rows"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 3, "{rows:?}");
    let link_row = rows
        .iter()
        .find(|r| r["claim_kind"] == "belief" && r["disposition"] == "re-cite")
        .expect("belief link row");
    assert_eq!(link_row["claim"], belief);
    assert_eq!(link_row["target"], d1);
    assert_eq!(link_row["current_heads"], json!([d2]));
    assert_eq!(link_row["event"], link_event);
    let hist_row = rows
        .iter()
        .find(|r| r["disposition"] == "historical")
        .expect("historical row");
    assert_eq!(hist_row["target"], d1);
    let fact_row = rows
        .iter()
        .find(|r| r["claim_kind"] == "fact")
        .expect("fact row");
    assert_eq!(fact_row["disposition"], "fact-replaced");
    assert_eq!(fact_row["current_heads"], json!([d2]));

    // The `links` view annotates both the stale and the historical link.
    let l = c.call("links", json!({ "reference": belief }));
    let outgoing = l["result"]["outgoing"].as_array().unwrap();
    assert_eq!(outgoing.len(), 2, "{l}");
    let plain = outgoing
        .iter()
        .find(|o| o["historical"] == false)
        .expect("plain");
    assert_eq!(plain["stale"], true);
    assert_eq!(plain["current_heads"], json!([d2]));
    let marked = outgoing
        .iter()
        .find(|o| o["historical"] == true)
        .expect("historical");
    assert_eq!(marked["stale"], true);

    // Withdrawing the accidental cite resolves its row; the fact and the
    // historical cite remain.
    assert_eq!(
        c.call(
            "withdraw",
            json!({ "target": link_event, "reason": "replaced" })
        )["result"]["accepted"],
        true
    );
    let rows = c.call("stale_evidence", json!({}))["result"]["rows"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|r| r["disposition"] != "re-cite"));
}

#[test]
fn freshness_probe_maps_the_ingest_root() {
    let cfg = temp_trunk();
    // Register the ingest root that `refresh`/`path_for_uri` use, and a vault file.
    let vault = cfg.parent().unwrap().join("vault");
    fs::create_dir_all(vault.join("notes")).unwrap();
    fs::write(vault.join("notes/f.md"), b"file body one").unwrap();
    let registry_path = cfg.join("bonsai").join("trunks.json");
    let mut registry: Value =
        serde_json::from_str(&fs::read_to_string(&registry_path).unwrap()).unwrap();
    registry["roots"] = json!({ "t1": { "vault": vault.display().to_string() } });
    fs::write(&registry_path, registry.to_string()).unwrap();

    let mut c = Client::new(&cfg, "human");
    c.init();

    // Ingest exactly what the file holds: the read reports `current`.
    let a = c.call(
        "arrive",
        json!({ "content": "file body one", "kind": "note", "source_uri": "vault/notes/f.md" }),
    );
    assert_eq!(a["result"]["accepted"], true);
    let v = c.call("view", json!({ "reference": "vault/notes/f.md" }));
    assert_eq!(v["result"]["freshness"]["state"], "current", "{v}");

    // The file drifts ahead of the ingest: warn, never block.
    fs::write(vault.join("notes/f.md"), b"file body two").unwrap();
    let v = c.call("view", json!({ "reference": "vault/notes/f.md" }));
    assert_eq!(v["result"]["freshness"]["state"], "vault-newer", "{v}");

    // A deleted file is visible too.
    fs::remove_file(vault.join("notes/f.md")).unwrap();
    let v = c.call("view", json!({ "reference": "vault/notes/f.md" }));
    assert_eq!(v["result"]["freshness"]["state"], "vault-missing", "{v}");

    // A symlink escaping the vault root is never read: untracked, not a leak.
    std::os::unix::fs::symlink("/etc/passwd", vault.join("notes/link.md")).unwrap();
    let a = c.call(
        "arrive",
        json!({ "content": "link placeholder", "kind": "note", "source_uri": "vault/notes/link.md" }),
    );
    assert_eq!(a["result"]["accepted"], true);
    let v = c.call("view", json!({ "reference": "vault/notes/link.md" }));
    assert_eq!(v["result"]["freshness"]["state"], "untracked", "{v}");
}

#[test]
fn gone_notes_reach_the_worklist() {
    let cfg = temp_trunk();
    let vault = cfg.parent().unwrap().join("vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(vault.join("gone.md"), b"note body").unwrap();
    let registry_path = cfg.join("bonsai").join("trunks.json");
    let mut registry: Value =
        serde_json::from_str(&fs::read_to_string(&registry_path).unwrap()).unwrap();
    registry["roots"] = json!({ "t1": { "vault": vault.display().to_string() } });
    fs::write(&registry_path, registry.to_string()).unwrap();

    let mut c = Client::new(&cfg, "human");
    c.init();
    let a = c.call(
        "arrive",
        json!({ "content": "note body", "kind": "note", "source_uri": "vault/gone.md" }),
    );
    let d = a["result"]["digest"].as_str().unwrap().to_string();
    let b = c.call("believe", json!({ "text": "grounded in the note" }));
    let belief = b["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("cite", json!({ "claim": belief, "target": d }))["result"]["accepted"],
        true
    );
    // File present: not a gone row.
    assert!(c.call("stale_evidence", json!({}))["result"]["rows"]
        .as_array()
        .unwrap()
        .is_empty());

    // Deleted: surfaced as file-gone, not silently substantiated.
    fs::remove_file(vault.join("gone.md")).unwrap();
    let rows = c.call("stale_evidence", json!({}))["result"]["rows"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["disposition"], "file-gone");
    assert_eq!(rows[0]["claim"], belief);
    assert_eq!(rows[0]["target"], d);
    assert_eq!(rows[0]["target_uri"], "vault/gone.md");
}

#[test]
fn registry_reloads_when_a_trunk_is_planted() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // Plant a second Trunk while the server is running: rewrite the registry
    // to add t2, pointing at a fresh store. Before the fix the server cached
    // the registry at startup and answered "no Trunk named t2".
    let base = cfg.parent().unwrap();
    let store2 = base.join("store2");
    fs::create_dir_all(&store2).unwrap();
    let registry = json!({
        "current": "t1",
        "trunks": {
            "t1": base.join("store").display().to_string(),
            "t2": store2.display().to_string(),
        },
    });
    fs::write(cfg.join("bonsai").join("trunks.json"), registry.to_string()).unwrap();

    let folded = c.call("fold", json!({ "trunk": "t2" }));
    assert_eq!(folded["ok"], true, "fold t2 should resolve: {folded}");
    assert_eq!(folded["result"]["counts"]["topics"], 0);

    // Cross-Trunk search now spans the planted Trunk.
    let r = c.call("search", json!({ "query": "x", "trunk": "all" }));
    assert_eq!(r["ok"], true);
}

#[test]
fn empty_content_is_an_error_before_put() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let a = c.call("arrive", json!({ "content": "", "kind": "note" }));
    assert_eq!(a["ok"], false);
    assert!(a["error"].as_str().unwrap().contains("non-empty"));

    let b = c.call("believe", json!({ "text": "" }));
    assert_eq!(b["ok"], false);
    assert!(b["error"].as_str().unwrap().contains("non-empty"));
}

#[test]
fn schema_check_and_orient() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // A bare Trunk: no _root topic, no schema.
    let s0 = c.call("schema", json!({}));
    assert_eq!(s0["result"]["status"], "missing");
    assert_eq!(s0["result"]["topic_exists"], false);

    let k0 = c.call("check", json!({}));
    assert!(k0["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| { v["code"] == "store-schema-missing" }));

    // Create the root topic and file a schema under it.
    assert_eq!(
        c.call("topic", json!({ "id": "_root", "name": "Root" }))["result"]["accepted"],
        true
    );
    let a = c.call(
        "arrive",
        json!({ "content": "# Trunk\n\n## Purpose\nTesting.\n", "kind": "schema", "source_uri": "schema/root.md" }),
    );
    let digest = a["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("file", json!({ "topic": "_root", "item": digest }))["result"]["accepted"],
        true
    );

    // The schema is now readable and the store-schema finding clears.
    let s1 = c.call("schema", json!({}));
    assert_eq!(s1["result"]["status"], "ok");
    assert_eq!(s1["result"]["head"], digest.as_str());
    assert!(s1["result"]["text"].as_str().unwrap().contains("Purpose"));

    let k1 = c.call("check", json!({}));
    assert!(!k1["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| { v["code"] == "store-schema-missing" }));

    // Topic-scoped check: a topic with no schema reports topic-schema-missing.
    assert_eq!(
        c.call("topic", json!({ "id": "jobs", "name": "Jobs" }))["result"]["accepted"],
        true
    );
    let k2 = c.call("check", json!({ "topic": "jobs" }));
    assert!(k2["result"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| { v["code"] == "topic-schema-missing" }));

    // orient composes policy + schema + check + topics.
    let o = c.call("orient", json!({}));
    assert_eq!(o["result"]["schema"]["status"], "ok");
    assert!(o["result"]["check"]["findings"].as_array().is_some());
    assert!(o["result"]["trunk"]["topics"].as_array().is_some());
    assert!(o["result"]["trunk"]["policy"].as_str().is_some());

    // The compact fold carries the schema pointer.
    let f = c.call("fold", json!({}));
    let topics = f["result"]["topics"].as_array().unwrap();
    let root = topics.iter().find(|t| t["id"] == "_root").unwrap();
    assert_eq!(root["schema"], digest.as_str());
}

#[test]
fn schema_ancestor_fallback() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // A `_root` schema governs everything by default.
    assert_eq!(
        c.call("topic", json!({ "id": "_root", "name": "Root" }))["result"]["accepted"],
        true
    );
    let a = c.call(
        "arrive",
        json!({ "content": "# Root\n\n## Purpose\nRoot guidance.\n", "kind": "schema", "source_uri": "schema/root.md" }),
    );
    let root_digest = a["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("file", json!({ "topic": "_root", "item": root_digest }))["result"]["accepted"],
        true
    );

    // A group umbrella `grp` and a subtopic `leaf`.
    assert_eq!(
        c.call("topic", json!({ "id": "grp", "name": "Group" }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call("topic", json!({ "id": "leaf", "name": "Leaf" }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call(
            "edge",
            json!({ "from": "_root", "to": "grp", "relation": "subtopic" })
        )["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call(
            "edge",
            json!({ "from": "grp", "to": "leaf", "relation": "subtopic" })
        )["result"]["accepted"],
        true
    );

    // leaf has no schema of its own; it inherits the nearest ancestor's (`_root`).
    let s = c.call("schema", json!({ "topic": "leaf" }));
    assert_eq!(s["result"]["status"], "ok");
    assert_eq!(s["result"]["own"], false);
    assert_eq!(s["result"]["scope"], "_root");
    assert_eq!(s["result"]["head"], root_digest.as_str());
    assert!(s["result"]["text"]
        .as_str()
        .unwrap()
        .contains("Root guidance"));

    // A group schema shadows the root one for its members.
    let g = c.call(
        "arrive",
        json!({ "content": "# Group\n\n## Purpose\nGroup guidance.\n", "kind": "schema", "source_uri": "schema/grp.md" }),
    );
    let grp_digest = g["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("file", json!({ "topic": "grp", "item": grp_digest }))["result"]["accepted"],
        true
    );

    let s2 = c.call("schema", json!({ "topic": "leaf" }));
    assert_eq!(s2["result"]["status"], "ok");
    assert_eq!(s2["result"]["own"], false);
    assert_eq!(s2["result"]["scope"], "grp");
    assert_eq!(s2["result"]["head"], grp_digest.as_str());
    assert!(s2["result"]["text"]
        .as_str()
        .unwrap()
        .contains("Group guidance"));
}

#[test]
fn schema_all_lists_trunks() {
    let cfg = temp_two_trunks();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // Both trunks bare: two "missing" rows.
    let s = c.call("schema", json!({ "trunk": "all" }));
    let trunks = s["result"]["trunks"].as_array().unwrap();
    assert_eq!(trunks.len(), 2);

    // Give trunk "a" a _root schema with a Purpose; "b" stays bare.
    assert_eq!(
        c.call(
            "topic",
            json!({ "id": "_root", "name": "Root", "trunk": "a" })
        )["result"]["accepted"],
        true
    );
    let a = c.call(
        "arrive",
        json!({ "content": "# A\n\n## Purpose\nTrunk A purpose line.\n", "kind": "schema", "source_uri": "schema/a.md", "trunk": "a" }),
    );
    let d = a["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("file", json!({ "topic": "_root", "item": d, "trunk": "a" }))["result"]["accepted"],
        true
    );

    let s2 = c.call("schema", json!({ "trunk": "all" }));
    let trunks2 = s2["result"]["trunks"].as_array().unwrap();
    let a_entry = trunks2.iter().find(|t| t["trunk"] == "a").unwrap();
    assert_eq!(a_entry["status"], "ok");
    assert_eq!(a_entry["head"], d.as_str());
    assert_eq!(a_entry["purpose"], "Trunk A purpose line.");
    let b_entry = trunks2.iter().find(|t| t["trunk"] == "b").unwrap();
    assert_eq!(b_entry["status"], "missing");
}

#[test]
fn show_resolves_uri_and_prefix() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let a = c.call(
        "arrive",
        json!({ "content": "resolvable body", "kind": "note", "source_uri": "doc/by-uri.md" }),
    );
    let digest = a["result"]["digest"].as_str().unwrap().to_string();

    // A source URI resolves to the same bytes, and reports the resolved digest.
    let by_uri = c.call("show", json!({ "digest": "doc/by-uri.md" }));
    assert_eq!(by_uri["ok"], true, "show by uri: {by_uri}");
    assert_eq!(by_uri["result"]["digest"], digest.as_str());
    assert_eq!(by_uri["result"]["text"], "resolvable body");

    // A unique digest prefix resolves too.
    let by_prefix = c.call("show", json!({ "digest": &digest[..12] }));
    assert_eq!(by_prefix["result"]["digest"], digest.as_str());
    assert_eq!(by_prefix["result"]["text"], "resolvable body");

    // A topic name is not content.
    assert_eq!(
        c.call("topic", json!({ "id": "t", "name": "T" }))["result"]["accepted"],
        true
    );
    let topic = c.call("show", json!({ "digest": "t" }));
    assert_eq!(topic["ok"], false);
    assert!(topic["error"].as_str().unwrap().contains("use view"));
}

#[test]
fn view_topic_lists_members_and_resolves_heads() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    assert_eq!(
        c.call("topic", json!({ "id": "area", "name": "Area" }))["result"]["accepted"],
        true
    );

    let a1 = c.call(
        "arrive",
        json!({ "content": "v1", "kind": "note", "source_uri": "doc/v.md" }),
    );
    let d1 = a1["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("file", json!({ "topic": "area", "item": d1 }))["result"]["accepted"],
        true
    );

    // A second version supersedes the first; the filing follows the head.
    let a2 = c.call(
        "arrive",
        json!({ "content": "v2", "kind": "note", "source_uri": "doc/v.md" }),
    );
    let d2 = a2["result"]["digest"].as_str().unwrap().to_string();
    assert_ne!(d1, d2);

    let v = c.call("view", json!({ "reference": "area" }));
    assert_eq!(v["result"]["type"], "topic");
    let members = &v["result"]["members"];
    assert_eq!(members["counts"]["artifacts"], 1, "members={members}");
    let arts = members["artifacts"].as_array().unwrap();
    assert_eq!(arts[0]["digest"], d2.as_str());
    assert_eq!(arts[0]["current"], true);
    assert_eq!(arts[0]["source_uri"], "doc/v.md");

    // Filing both versions must not double-count the resolved head.
    assert_eq!(
        c.call("file", json!({ "topic": "area", "item": d2 }))["result"]["accepted"],
        true
    );
    let v2 = c.call("view", json!({ "reference": "area" }));
    assert_eq!(
        v2["result"]["members"]["counts"]["artifacts"], 1,
        "dedupe: {}",
        v2["result"]["members"]
    );
}

#[test]
fn show_reads_unapproved_proposal_blob() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "agent");
    c.init();

    // Under the default preset an agent arrival is refused, but the blob is
    // put before the gate — so the digest exists in the CAS, not in the fold.
    let a = c.call(
        "arrive",
        json!({ "content": "queued body", "kind": "note", "source_uri": "doc/q.md" }),
    );
    assert_eq!(a["result"]["accepted"], false);
    let digest = a["result"]["digest"].as_str().unwrap().to_string();

    let shown = c.call("show", json!({ "digest": digest }));
    assert_eq!(shown["ok"], true, "show proposal blob: {shown}");
    assert_eq!(shown["result"]["text"], "queued body");
}

#[test]
fn recent_activity_collapses_and_defaults() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // Two versions of one document collapse to the head.
    assert_eq!(
        c.call(
            "arrive",
            json!({ "content": "v1", "kind": "note", "source_uri": "doc/a.md" })
        )["result"]["accepted"],
        true
    );
    let a2 = c.call(
        "arrive",
        json!({ "content": "v2", "kind": "note", "source_uri": "doc/a.md" }),
    );
    let d2 = a2["result"]["digest"].as_str().unwrap().to_string();

    // A fresh document is `new`.
    let b = c.call(
        "arrive",
        json!({ "content": "fresh", "kind": "note", "source_uri": "doc/b.md" }),
    );
    let db = b["result"]["digest"].as_str().unwrap().to_string();

    assert_eq!(
        c.call("topic", json!({ "id": "area", "name": "Area" }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call("believe", json!({ "text": "a claim" }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call(
            "fact",
            json!({ "kind": "choice", "claim": "test.choice", "value": "x", "reason": "because" })
        )["result"]["accepted"],
        true
    );
    // A membership is a relation: hidden by default.
    assert_eq!(
        c.call("file", json!({ "topic": "area", "item": d2 }))["result"]["accepted"],
        true
    );

    let r = c.call("recent_activity", json!({ "since": "2000-01-01" }));
    let items = r["result"]["items"].as_array().unwrap();

    // Collapsed to the head: 2 events, an edit (not new), current, topic listed.
    let art_a = items
        .iter()
        .find(|i| i["type"] == "artifact" && i["source_uri"] == "doc/a.md")
        .expect("artifact a");
    assert_eq!(art_a["group"], d2.as_str());
    assert_eq!(art_a["events"], 2);
    assert_eq!(art_a["new"], false);
    assert_eq!(art_a["current"], true);
    assert_eq!(art_a["topics"], json!(["area"]));

    let art_b = items
        .iter()
        .find(|i| i["type"] == "artifact" && i["source_uri"] == "doc/b.md")
        .expect("artifact b");
    assert_eq!(art_b["group"], db.as_str());
    assert_eq!(art_b["new"], true);

    assert!(items
        .iter()
        .any(|i| i["type"] == "topic" && i["topic_id"] == "area"));
    assert!(items
        .iter()
        .any(|i| i["type"] == "belief" && i["new"] == true));
    assert!(items
        .iter()
        .any(|i| i["type"] == "fact" && i["fact_kind"] == "choice"));

    // Relation facts (membership) are opt-in.
    assert!(items
        .iter()
        .all(|i| !(i["type"] == "fact" && i["fact_kind"] == "membership")));
    let rel = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "types": ["relation"] }),
    );
    assert!(rel["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["type"] == "fact" && i["fact_kind"] == "membership"));
    assert!(rel["result"]["counts"]["relations"].as_u64().unwrap() >= 1);

    // A future window is empty but keeps the shape; bounds are ISO-8601 UTC.
    let empty = c.call("recent_activity", json!({ "since": "2999-01-01" }));
    assert_eq!(empty["result"]["items"].as_array().unwrap().len(), 0);
    assert!(empty["result"]["window"]["since"]
        .as_str()
        .unwrap()
        .ends_with('Z'));

    // Withdrawals always surface.
    assert_eq!(
        c.call(
            "withdraw",
            json!({ "target": db, "reason": "false", "reason_text": "wrong" })
        )["result"]["accepted"],
        true
    );
    let after = c.call("recent_activity", json!({ "since": "2000-01-01" }));
    let w = after["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "withdraw")
        .expect("withdraw item");
    // The event target is the arrival's event hash; `target_id` resolves it.
    assert_eq!(w["target_kind"], "artifact");
    assert_eq!(w["target_id"], db.as_str());
    assert_eq!(w["reason"], "false");
    assert_eq!(w["reason_text"], "wrong");

    // The fold drops the withdrawn artifact; the row keeps its identity from
    // the arrival payload and reports it as not current.
    let gone = after["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "artifact" && i["group"] == db.as_str())
        .expect("withdrawn artifact row");
    assert_eq!(gone["source_uri"], "doc/b.md");
    assert_eq!(gone["current"], false);
}

#[test]
fn recent_activity_collapses_filed_versions() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    // File v1, then arrive and file v2. Both arrivals collapse to the single
    // head row; the two membership filings must not double-count the document.
    let v1 = c.call(
        "arrive",
        json!({ "content": "v1", "kind": "note", "source_uri": "doc/x.md" }),
    );
    let d1 = v1["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("topic", json!({ "id": "area", "name": "Area" }))["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call("file", json!({ "topic": "area", "item": d1 }))["result"]["accepted"],
        true
    );

    let v2 = c.call(
        "arrive",
        json!({ "content": "v2", "kind": "note", "source_uri": "doc/x.md" }),
    );
    let d2 = v2["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        c.call("file", json!({ "topic": "area", "item": d2 }))["result"]["accepted"],
        true
    );

    let r = c.call("recent_activity", json!({ "since": "2000-01-01" }));
    let items = r["result"]["items"].as_array().unwrap();
    let rows: Vec<&Value> = items
        .iter()
        .filter(|i| i["type"] == "artifact" && i["source_uri"] == "doc/x.md")
        .collect();
    assert_eq!(rows.len(), 1, "one artifact row per document: {items:?}");
    assert_eq!(rows[0]["group"], d2.as_str());
    assert_eq!(rows[0]["events"], 2);
    assert_eq!(rows[0]["new"], false);
    assert_eq!(rows[0]["current"], true);
    assert_eq!(rows[0]["topics"], json!(["area"]));
}

#[test]
fn recent_activity_spans_trunks_by_default() {
    let cfg = temp_two_trunks();
    let mut c = Client::new(&cfg, "human");
    c.init();

    assert_eq!(
        c.call(
            "arrive",
            json!({ "content": "in a", "kind": "note", "trunk": "a" })
        )["result"]["accepted"],
        true
    );
    assert_eq!(
        c.call(
            "arrive",
            json!({ "content": "in b", "kind": "note", "trunk": "b" })
        )["result"]["accepted"],
        true
    );

    let r = c.call("recent_activity", json!({ "since": "2000-01-01" }));
    let mut trunks: Vec<&str> = r["result"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["trunk"].as_str())
        .collect();
    trunks.sort();
    trunks.dedup();
    assert!(
        trunks.contains(&"a") && trunks.contains(&"b"),
        "trunks: {trunks:?}"
    );
    assert_eq!(r["result"]["window"]["trunks"].as_array().unwrap().len(), 2);

    // An explicit single Trunk scopes it.
    let only = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "trunk": "a" }),
    );
    assert_eq!(only["result"]["window"]["trunks"], json!(["a"]));
}

#[test]
fn recent_activity_author_filter() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    assert_eq!(
        c.call(
            "arrive",
            json!({ "content": "human doc", "kind": "note", "source_uri": "doc/h.md" })
        )["result"]["accepted"],
        true
    );

    let human = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "author": "human" }),
    );
    assert!(!human["result"]["items"].as_array().unwrap().is_empty());

    let agent = c.call(
        "recent_activity",
        json!({ "since": "2000-01-01", "author": "agent" }),
    );
    assert_eq!(agent["result"]["items"].as_array().unwrap().len(), 0);
    assert_eq!(agent["result"]["counts"]["events"], 0);
}

#[test]
fn search_marks_currency_and_filters() {
    let cfg = temp_trunk();
    let mut c = Client::new(&cfg, "human");
    c.init();

    let a1 = c.call(
        "arrive",
        json!({ "content": "needle one", "kind": "note", "source_uri": "doc/s.md" }),
    );
    let d1 = a1["result"]["digest"].as_str().unwrap().to_string();
    let a2 = c.call(
        "arrive",
        json!({ "content": "needle two", "kind": "note", "source_uri": "doc/s.md" }),
    );
    let d2 = a2["result"]["digest"].as_str().unwrap().to_string();

    // Default: current only.
    let live = c.call("search", json!({ "query": "needle" }));
    let live_hits = live["result"]["hits"].as_array().unwrap();
    assert!(
        !live_hits.iter().any(|h| h["digest"] == d1.as_str()),
        "superseded should be filtered by default"
    );
    assert!(live_hits.iter().any(|h| h["digest"] == d2.as_str()));

    // `all: true` returns both current and superseded.
    let all = c.call("search", json!({ "query": "needle", "all": true }));
    let hits = all["result"]["hits"].as_array().unwrap();
    let h1 = hits.iter().find(|h| h["digest"] == d1.as_str()).unwrap();
    let h2 = hits.iter().find(|h| h["digest"] == d2.as_str()).unwrap();
    assert_eq!(h1["current"], false);
    assert_eq!(h2["current"], true);

    // `superseded: true` returns only superseded versions.
    let sup = c.call("search", json!({ "query": "needle", "superseded": true }));
    let sup_hits = sup["result"]["hits"].as_array().unwrap();
    assert!(sup_hits.iter().any(|h| h["digest"] == d1.as_str()));
    assert!(!sup_hits.iter().any(|h| h["digest"] == d2.as_str()));

    // `recall` also defaults to current only, with `all` / `superseded` opt-ins.
    let r_live = c.call("recall", json!({ "query": "needle" }));
    let r_live_hits = r_live["result"]["hits"].as_array().unwrap();
    assert!(!r_live_hits
        .iter()
        .any(|h| h["hit"]["digest"] == d1.as_str()));
    assert!(r_live_hits
        .iter()
        .any(|h| h["hit"]["digest"] == d2.as_str()));

    let r_all = c.call("recall", json!({ "query": "needle", "all": true }));
    let r_all_hits = r_all["result"]["hits"].as_array().unwrap();
    assert!(r_all_hits.iter().any(|h| h["hit"]["digest"] == d1.as_str()));
    assert!(r_all_hits.iter().any(|h| h["hit"]["digest"] == d2.as_str()));

    let r_sup = c.call("recall", json!({ "query": "needle", "superseded": true }));
    let r_sup_hits = r_sup["result"]["hits"].as_array().unwrap();
    assert!(r_sup_hits.iter().any(|h| h["hit"]["digest"] == d1.as_str()));
    assert!(!r_sup_hits.iter().any(|h| h["hit"]["digest"] == d2.as_str()));
}

#[test]
fn schema_gate_requires_read_before_agent_writes() {
    let cfg = temp_trunk();
    let mut agent = Client::new(&cfg, "agent");
    agent.init();
    // A human co-client builds the store schema; humans are never gated.
    let mut human = Client::new(&cfg, "human");
    human.init();

    // Bare Trunk: no `_root` schema exists, so the gate passes and an
    // un-acked agent topic-create lands.
    assert_eq!(
        agent.call("topic", json!({ "id": "_root", "name": "Root" }))["result"]["accepted"],
        true
    );
    let a = human.call(
        "arrive",
        json!({ "content": "# Trunk\n\n## Purpose\nTesting.\n", "kind": "schema", "source_uri": "schema/root.md" }),
    );
    let d1 = a["result"]["digest"].as_str().unwrap().to_string();
    assert_eq!(
        human.call("file", json!({ "topic": "_root", "item": d1 }))["result"]["accepted"],
        true
    );

    // Agent content write before any schema read: refused schema-unread,
    // nothing committed and nothing queued (no proposal hash).
    let b1 = agent.call("believe", json!({ "text": "before any read" }));
    assert_eq!(b1["result"]["accepted"], false);
    assert_eq!(b1["result"]["reason"], "schema-unread");
    assert!(
        b1["result"]["proposal"].is_null(),
        "gate refusal must not queue"
    );
    let q0 = agent.call("queue", json!({}));
    assert!(q0["result"]["proposals"].as_array().unwrap().is_empty());

    // Preflight reports the same schema-gate refusal and appends/queues nothing.
    let pf = agent.call(
        "preflight",
        json!({ "tool": "believe", "args": { "text": "dry run" } }),
    );
    assert_eq!(pf["result"]["accepted"], false);
    assert_eq!(pf["result"]["reason"], "schema-unread");
    let q1 = agent.call("queue", json!({}));
    assert!(q1["result"]["proposals"].as_array().unwrap().is_empty());

    // Human writes were never gated: they landed without any schema read.
    assert_eq!(a["result"]["accepted"], true);

    // A `schema` read acks the head; the next agent write passes the gate
    // and reaches the authority gate (approval-required under the default
    // preset), so the refusal reason changes shape.
    let s = agent.call("schema", json!({}));
    assert_eq!(s["result"]["status"], "ok");
    assert_eq!(s["result"]["head"], d1.as_str());
    let b2 = agent.call("believe", json!({ "text": "after the read" }));
    assert_eq!(b2["result"]["reason"], "approval-required");
    assert!(b2["result"]["proposal"].as_str().is_some());

    // A preflight after the read reports the authority verdict, queues nothing.
    let pf2 = agent.call(
        "preflight",
        json!({ "tool": "believe", "args": { "text": "after the read" } }),
    );
    assert_eq!(pf2["result"]["accepted"], false);
    assert_eq!(pf2["result"]["reason"], "approval-required");
    assert!(pf2["result"]["proposal"].is_null());

    // An acked agent can also create topics directly.
    assert_eq!(
        agent.call("topic", json!({ "id": "jobs", "name": "Jobs" }))["result"]["accepted"],
        true
    );
    // Hang jobs under the root so topic-scoped reads inherit the store schema
    // (edges are authority-gated for agents under the default preset).
    assert_eq!(
        human.call(
            "edge",
            json!({ "from": "_root", "to": "jobs", "relation": "subtopic" })
        )["result"]["accepted"],
        true
    );

    // Supersede the store schema; the ack now names the old head.
    let a2 = human.call(
        "arrive",
        json!({ "content": "# Trunk v2\n\n## Purpose\nTesting.\n", "kind": "schema", "source_uri": "schema/root.md" }),
    );
    assert_eq!(a2["result"]["accepted"], true);
    assert_eq!(
        human.call(
            "file",
            json!({ "topic": "_root", "item": a2["result"]["digest"].as_str().unwrap() })
        )["result"]["accepted"],
        true
    );
    let b3 = agent.call("believe", json!({ "text": "stale ack" }));
    assert_eq!(b3["result"]["accepted"], false);
    assert_eq!(b3["result"]["reason"], "schema-stale");

    // `withdraw` is corrective: exempt even with a stale ack.
    let scratch = human.call(
        "arrive",
        json!({ "content": "scratch note", "kind": "note", "source_uri": "notes/scratch.md" }),
    );
    let dn = scratch["result"]["digest"].as_str().unwrap().to_string();
    let w = agent.call("withdraw", json!({ "target": dn, "reason": "replaced" }));
    // Withdraw is exempt from the schema gate: the refusal that comes back
    // (if any) is the authority preset's, not schema-stale.
    assert_ne!(w["result"]["reason"], "schema-stale");

    // A cross-Trunk orient is a map, not the schema: it shows only head +
    // Purpose per Trunk, so it does NOT ack — the stale gate stays shut.
    let o = agent.call("orient", json!({ "trunk": "all" }));
    assert!(o["result"]["trunks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["status"] == "ok"));
    let g = agent.call("topic", json!({ "id": "gigs", "name": "Gigs" }));
    assert_eq!(g["result"]["reason"], "schema-stale");

    // A single-Trunk orient shows the full schema text and re-acks.
    let o2 = agent.call("orient", json!({}));
    assert_eq!(o2["result"]["schema"]["status"], "ok");
    assert_eq!(
        agent.call("topic", json!({ "id": "gigs", "name": "Gigs" }))["result"]["accepted"],
        true
    );

    // A topic-scoped read whose schema is inherited from `_root` (same head)
    // also acks; a re-read via `schema` clears a fresh stale state.
    let a3 = human.call(
        "arrive",
        json!({ "content": "# Trunk v3\n\n## Purpose\nTesting.\n", "kind": "schema", "source_uri": "schema/root.md" }),
    );
    assert_eq!(
        human.call(
            "file",
            json!({ "topic": "_root", "item": a3["result"]["digest"].as_str().unwrap() })
        )["result"]["accepted"],
        true
    );
    let b4 = agent.call("believe", json!({ "text": "stale again" }));
    assert_eq!(b4["result"]["reason"], "schema-stale");
    let s2 = agent.call("schema", json!({ "topic": "jobs" }));
    assert_eq!(s2["result"]["status"], "ok");
    assert_eq!(s2["result"]["scope"], "_root");
    assert_eq!(
        agent.call("topic", json!({ "id": "hugs", "name": "Hugs" }))["result"]["accepted"],
        true
    );
}
