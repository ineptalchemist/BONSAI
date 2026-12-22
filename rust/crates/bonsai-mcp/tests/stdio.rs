//! End-to-end stdio tests: spawn the real binary and speak JSON-RPC over
//! stdin/stdout, awaiting each response before sending the next (a stateful
//! server must not be tested with a fire-and-forget batch). Each test gets an
//! isolated Trunk via a temp `XDG_CONFIG_HOME`, so nothing touches real stores.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use bonsai::{AppendResult, Contract};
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
    stdout: Option<BufReader<ChildStdout>>,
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
            stdout: Some(stdout),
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
        let stdout = self.stdout.as_mut().expect("stdout available");
        loop {
            let mut line = String::new();
            if stdout.read_line(&mut line).unwrap() == 0 {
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

    /// Send several tool calls back-to-back before reading, then wait (with a
    /// timeout) for all responses — used to exercise opposing concurrent writes.
    fn call_batch(&mut self, calls: Vec<(&str, Value)>, timeout: Duration) -> Vec<Value> {
        let mut ids = Vec::new();
        for (name, args) in &calls {
            self.next_id += 1;
            let id = self.next_id;
            ids.push(id);
            let msg = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": args },
            });
            writeln!(self.stdin, "{}", msg).unwrap();
        }
        self.stdin.flush().unwrap();

        let stdout = self.stdout.take().expect("stdout available");
        let want: Vec<i64> = ids.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut stdout = stdout;
            let mut remaining: Vec<i64> = want.clone();
            while !remaining.is_empty() {
                let mut line = String::new();
                if stdout.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    if let Some(id) = v.get("id").and_then(Value::as_i64) {
                        if let Some(pos) = remaining.iter().position(|want_id| *want_id == id) {
                            remaining.remove(pos);
                            let text = v["result"]["content"][0]["text"]
                                .as_str()
                                .unwrap_or_else(|| panic!("no content for id {id}: {v}"));
                            let parsed = serde_json::from_str(text).unwrap();
                            let _ = tx.send((id, parsed));
                        }
                    }
                }
            }
            stdout
        });

        let mut received: HashMap<i64, Value> = HashMap::new();
        let deadline = Instant::now() + timeout;
        while received.len() < ids.len() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok((id, v)) => {
                    received.insert(id, v);
                }
                Err(_) => break,
            }
        }
        if received.len() != ids.len() {
            let _ = self.child.kill();
            let _ = reader.join();
            panic!("timed out waiting for concurrent tool responses (possible deadlock)");
        }
        self.stdout = Some(reader.join().expect("stdout reader thread"));
        ids.into_iter()
            .map(|id| received.remove(&id).expect("received response"))
            .collect()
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

// ---------------------------------------------------- cross-Trunk slice 3

struct CrossEnv {
    base: PathBuf,
    cfg: PathBuf,
    a: PathBuf,
    b: PathBuf,
    missing: PathBuf,
}

impl Drop for CrossEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

impl CrossEnv {
    fn new() -> CrossEnv {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base =
            std::env::temp_dir().join(format!("bonsai-mcp-cross-{}-{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&base);
        let cfg = base.join("cfg");
        let a = base.join("a");
        let b = base.join("b");
        let missing = base.join("missing");
        fs::create_dir_all(cfg.join("bonsai")).unwrap();
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let env = CrossEnv {
            base,
            cfg,
            a,
            b,
            missing,
        };
        env.write_registry(&[]);
        env
    }

    fn write_registry(&self, extras: &[(&str, &Path)]) {
        let mut trunks = serde_json::Map::new();
        trunks.insert("a".to_string(), json!(self.a.display().to_string()));
        trunks.insert("b".to_string(), json!(self.b.display().to_string()));
        trunks.insert(
            "missing".to_string(),
            json!(self.missing.display().to_string()),
        );
        for (name, path) in extras {
            trunks.insert((*name).to_string(), json!(path.display().to_string()));
        }
        let registry = json!({ "current": "a", "trunks": trunks });
        fs::write(
            self.cfg.join("bonsai").join("trunks.json"),
            registry.to_string(),
        )
        .unwrap();
    }

    fn write_registry_citable(&self, extras: &[(&str, &Path)], citable: Value) {
        let mut trunks = serde_json::Map::new();
        trunks.insert("a".to_string(), json!(self.a.display().to_string()));
        trunks.insert("b".to_string(), json!(self.b.display().to_string()));
        trunks.insert(
            "missing".to_string(),
            json!(self.missing.display().to_string()),
        );
        for (name, path) in extras {
            trunks.insert((*name).to_string(), json!(path.display().to_string()));
        }
        let registry = json!({ "current": "a", "trunks": trunks, "citable": citable });
        fs::write(
            self.cfg.join("bonsai").join("trunks.json"),
            registry.to_string(),
        )
        .unwrap();
    }

    fn set_aliases(&self, aliases: Value) {
        self.set_registry_key("aliases", aliases);
    }

    fn set_citable(&self, citable: Value) {
        self.set_registry_key("citable", citable);
    }

    fn set_registry_key(&self, key: &str, value: Value) {
        let path = self.cfg.join("bonsai").join("trunks.json");
        let mut doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        doc[key] = value;
        fs::write(&path, doc.to_string()).unwrap();
    }

    fn mark(&self, store: &Path, digest: &str, level: Option<&str>) {
        let mut contract = Contract::open(store);
        let mut payload = json!({ "target": digest });
        if let Some(level) = level {
            payload["level"] = json!(level);
        }
        match contract.append(
            &json!({ "type": "sensitivity-mark", "payload": payload }),
            "root",
        ) {
            AppendResult::Accept(_) => {}
            AppendResult::Reject(r) => panic!("mark refused: {:?}: {:?}", r.reason, r.detail),
        }
    }

    fn append(&self, store: &Path, event: &Value) {
        let mut contract = Contract::open(store);
        match contract.append(event, "human") {
            AppendResult::Accept(_) => {}
            AppendResult::Reject(r) => panic!("append refused: {:?}: {:?}", r.reason, r.detail),
        }
    }

    fn events(&self, store: &Path) -> usize {
        Contract::open(store).log().events().len()
    }
}

fn arrive_ok(c: &mut Client, trunk: &str, content: &str, uri: &str) -> String {
    let r = c.call(
        "arrive",
        json!({ "trunk": trunk, "content": content, "kind": "note", "source_uri": uri }),
    );
    assert_eq!(r["ok"], true, "arrive failed: {r}");
    assert_eq!(r["result"]["accepted"], true, "arrive refused: {r}");
    r["result"]["digest"].as_str().unwrap().to_string()
}

fn believe_ok(c: &mut Client, trunk: &str, text: &str) -> String {
    let r = c.call("believe", json!({ "trunk": trunk, "text": text }));
    assert_eq!(r["ok"], true, "believe failed: {r}");
    assert_eq!(r["result"]["accepted"], true, "believe refused: {r}");
    r["result"]["digest"].as_str().unwrap().to_string()
}

fn fold_seq(c: &mut Client, trunk: &str) -> u64 {
    c.call("fold", json!({ "trunk": trunk }))["result"]["seq"]
        .as_u64()
        .unwrap()
}

#[test]
fn cross_trunk_cite_fact_and_self_canonicalization() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let b_doc = arrive_ok(&mut c, "b", "cited body text", "vault/cited.md");
    let claim = believe_ok(&mut c, "a", "work claim");
    let local_doc = arrive_ok(&mut c, "a", "local body", "vault/local.md");

    // Cite a foreign digest and a foreign exact URI resolved to its head.
    for target in [b_doc.clone(), "vault/cited.md".to_string()] {
        let r = c.call(
            "cite",
            json!({ "trunk": "a", "claim": claim, "target": target, "target_trunk": "b" }),
        );
        assert_eq!(r["result"]["accepted"], true, "{r}");
    }

    // Fact cites with and without an explicit length (length from the cited CAS).
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "cross.fact", "value": "1",
                "cites": [format!("b:{b_doc}:0:6")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "cross.fact2", "value": "2",
                "cites": [format!("b:{b_doc}")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");

    // Self-Trunk targets canonicalize to local 3-key pointers.
    for target in [local_doc.clone(), "vault/local.md".to_string()] {
        let r = c.call(
            "cite",
            json!({ "trunk": "a", "claim": claim, "target": target, "target_trunk": "a" }),
        );
        assert_eq!(r["result"]["accepted"], true, "{r}");
    }
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "self.fact", "value": "1",
                "cites": [format!("a:{local_doc}:0:5")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");

    // A rolled-back/forked foreign URI has no citable current head: an error
    // naming the Trunk, and nothing is appended.
    let _ = arrive_ok(&mut c, "b", "rollback one", "vault/rb.md");
    let _ = arrive_ok(&mut c, "b", "rollback two", "vault/rb.md");
    let rollback = c.call(
        "arrive",
        json!({ "trunk": "b", "content": "rollback one", "kind": "note",
                "source_uri": "vault/rb.md", "no_supersede": true }),
    );
    assert_eq!(rollback["result"]["accepted"], true, "{rollback}");
    let before = fold_seq(&mut c, "a");
    let forked = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": "vault/rb.md", "target_trunk": "b" }),
    );
    assert_eq!(forked["ok"], false, "{forked}");
    let fork_err = forked["error"].as_str().unwrap();
    assert!(
        fork_err.contains("no current version") && fork_err.contains("b"),
        "{forked}"
    );
    assert_eq!(fold_seq(&mut c, "a"), before);

    let folded = c.call("fold", json!({ "trunk": "a", "full": true }))["result"].clone();
    let links = folded["links"].as_array().unwrap();
    let foreign_links: Vec<&Value> = links
        .iter()
        .filter(|l| l["target"].get("trunk").is_some())
        .collect();
    assert_eq!(foreign_links.len(), 2, "{folded}");
    for link in &foreign_links {
        let target = link["target"].as_object().unwrap();
        assert_eq!(target.len(), 4);
        assert_eq!(target["trunk"], "b");
        assert_eq!(target["hash"], b_doc.as_str());
        assert_eq!(target["offset"], 0);
        assert_eq!(target["length"], "cited body text".len() as i64);
    }
    let self_links: Vec<&Value> = links
        .iter()
        .filter(|l| l["target"]["hash"] == local_doc.as_str())
        .collect();
    assert_eq!(self_links.len(), 2, "{folded}");
    for link in &self_links {
        let target = link["target"].as_object().unwrap();
        assert_eq!(target.len(), 3, "self target must be local: {target:?}");
        assert!(!target.contains_key("trunk"));
    }

    let facts = folded["facts"].as_array().unwrap();
    let fact = facts.iter().find(|f| f["claim"] == "cross.fact").unwrap();
    let cite = fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 4);
    assert_eq!(cite["trunk"], "b");
    assert_eq!(cite["hash"], b_doc.as_str());
    assert_eq!(cite["offset"], 0);
    assert_eq!(cite["length"], 6);
    let fact2 = facts.iter().find(|f| f["claim"] == "cross.fact2").unwrap();
    assert_eq!(fact2["cites"][0]["length"], "cited body text".len() as i64);
    let self_fact = facts.iter().find(|f| f["claim"] == "self.fact").unwrap();
    let self_cite = self_fact["cites"][0].as_object().unwrap();
    assert_eq!(self_cite.len(), 3, "self cite must be local: {self_cite:?}");
    assert!(!self_cite.contains_key("trunk"));
    assert_eq!(self_cite["length"], 5);
}

#[test]
fn cross_trunk_fact_cite_spec_parsing() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();
    let digest = "a".repeat(64);

    for spec in [format!(":{digest}"), format!("bad/name:{digest}")] {
        let r = c.call(
            "fact",
            json!({ "trunk": "a", "kind": "value", "claim": "bad.spec", "value": "1",
                    "cites": [spec] }),
        );
        assert_eq!(r["ok"], false, "{r}");
        let err = r["error"].as_str().unwrap();
        assert!(
            err.contains("bad cite") && err.contains("invalid Trunk name"),
            "spec={spec} err={err}"
        );
        assert!(!err.contains("trunk-unregistered"), "spec={spec} err={err}");
    }

    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "bad.spec", "value": "1",
                "cites": [format!("b:{}", digest.to_uppercase())] }),
    );
    assert_eq!(r["ok"], false, "{r}");
    let err = r["error"].as_str().unwrap();
    assert!(
        err.contains("bad cite") && err.contains("lowercase hex digest"),
        "err={err}"
    );
    assert!(!err.contains("offsets must be integers"), "err={err}");

    // Legacy local specs keep their exact diagnostics.
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "bad.spec", "value": "1",
                "cites": [format!("{digest}:nope")] }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains("offsets must be integers"),
        "{r}"
    );
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "bad.spec", "value": "1",
                "cites": [format!("{digest}:0:1:2")] }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains("expected HASH[:OFFSET[:LENGTH]]"),
        "{r}"
    );
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "bad.spec", "value": "1",
                "cites": [format!("b:{digest}:0:1:2")] }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains("expected TRUNK:HASH[:OFFSET[:LENGTH]]"),
        "{r}"
    );
    // Preflight reports the same spec error.
    let pf = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "fact",
                "args": { "kind": "value", "claim": "bad.spec", "value": "1",
                          "cites": [format!("b:{}", digest.to_uppercase())] } }),
    );
    assert_eq!(pf["ok"], false, "{pf}");
    assert!(
        pf["error"]
            .as_str()
            .unwrap()
            .contains("lowercase hex digest"),
        "{pf}"
    );
}

#[test]
fn cross_trunk_preflight_parity_and_no_append() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let old = arrive_ok(&mut c, "b", "version one body", "vault/s.md");
    let new = arrive_ok(&mut c, "b", "version two body", "vault/s.md");
    let claim = believe_ok(&mut c, "a", "parity claim");
    let zero = "0".repeat(64);

    // Valid cross-Trunk cite/fact: preflight accepts and appends nothing.
    let cite_args = json!({ "trunk": "a", "claim": claim, "target": new, "target_trunk": "b" });
    let before = fold_seq(&mut c, "a");
    let pf = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "cite", "args": {
            "claim": claim, "target": new, "target_trunk": "b"
        }}),
    );
    assert_eq!(pf["result"]["accepted"], true, "{pf}");
    assert_eq!(fold_seq(&mut c, "a"), before, "preflight must not append");
    let wr = c.call("cite", cite_args);
    assert_eq!(wr["result"]["accepted"], true, "{wr}");

    let fact_args = json!({ "trunk": "a", "kind": "value", "claim": "pf.fact",
        "value": "1", "cites": [format!("b:{new}:0:4")] });
    let before = fold_seq(&mut c, "a");
    let pf = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "fact", "args": {
            "kind": "value", "claim": "pf.fact", "value": "1",
            "cites": [format!("b:{new}:0:4")]
        }}),
    );
    assert_eq!(pf["result"]["accepted"], true, "{pf}");
    assert_eq!(fold_seq(&mut c, "a"), before);
    let wr = c.call("fact", fact_args);
    assert_eq!(wr["result"]["accepted"], true, "{wr}");

    // Structured refusal cases: same verdict + same error from preflight/write.
    let cite_cases = [
        (
            "target-dead",
            json!({ "claim": claim, "target": zero, "target_trunk": "b" }),
            "b",
        ),
        (
            "trunk-unregistered",
            json!({ "claim": claim, "target": new, "target_trunk": "nope" }),
            "nope",
        ),
        (
            "store-missing",
            json!({ "claim": claim, "target": new, "target_trunk": "missing" }),
            "missing",
        ),
        (
            "span out of bounds",
            json!({ "claim": claim, "target": new, "offset": 999, "length": 5, "target_trunk": "b" }),
            "b",
        ),
        (
            "drifted-stale",
            json!({ "claim": claim, "target": old, "target_trunk": "b" }),
            "b",
        ),
    ];
    for (want, args, trunk) in &cite_cases {
        let before = fold_seq(&mut c, "a");
        let pf = c.call(
            "preflight",
            json!({ "trunk": "a", "tool": "cite", "args": args }),
        );
        let wr = c.call(
            "cite",
            json!({ "trunk": "a", "claim": args["claim"],
            "target": args["target"], "offset": args.get("offset"), "length": args.get("length"),
            "target_trunk": args["target_trunk"] }),
        );
        assert_eq!(pf["ok"], false, "preflight {want}: {pf}");
        assert_eq!(wr["ok"], false, "write {want}: {wr}");
        assert_eq!(pf["error"], wr["error"], "{want}");
        let err = wr["error"].as_str().unwrap();
        assert!(err.contains(want), "want={want} err={err}");
        assert!(err.contains(trunk), "want={want} trunk={trunk} err={err}");
        assert_eq!(fold_seq(&mut c, "a"), before, "{want} appended something");
    }

    let fact_cases = [
        ("target-dead", format!("b:{zero}"), "b"),
        ("trunk-unregistered", format!("nope:{new}"), "nope"),
        ("store-missing", format!("missing:{new}"), "missing"),
        ("span out of bounds", format!("b:{new}:999:5"), "b"),
        ("drifted-stale", format!("b:{old}"), "b"),
    ];
    for (i, (want, spec, trunk)) in fact_cases.iter().enumerate() {
        let before = fold_seq(&mut c, "a");
        let claim_name = format!("pf.bad{i}");
        let pf = c.call(
            "preflight",
            json!({ "trunk": "a", "tool": "fact", "args": {
                "kind": "value", "claim": claim_name, "value": "1", "cites": [spec],
            }}),
        );
        let wr = c.call(
            "fact",
            json!({ "trunk": "a", "kind": "value", "claim": claim_name, "value": "1",
                    "cites": [spec] }),
        );
        assert_eq!(pf["ok"], false, "preflight {want}: {pf}");
        assert_eq!(wr["ok"], false, "write {want}: {wr}");
        assert_eq!(pf["error"], wr["error"], "{want}");
        let err = wr["error"].as_str().unwrap();
        assert!(err.contains(want), "want={want} err={err}");
        assert!(err.contains(trunk), "want={want} trunk={trunk} err={err}");
        assert_eq!(fold_seq(&mut c, "a"), before, "{want} appended something");
    }
    assert!(
        !env.missing.exists(),
        "refused prepare created missing store"
    );
}

#[test]
fn cross_trunk_sensitivity_guardrail_and_agent_guard() {
    let env = CrossEnv::new();
    let mut human = Client::new(&env.cfg, "human");
    human.init();

    let secret = arrive_ok(&mut human, "b", "secret data", "vault/secret.md");
    let public = arrive_ok(&mut human, "b", "public data", "vault/public.md");
    let claim = believe_ok(&mut human, "a", "sensitive claim");
    env.mark(&env.b, &secret, Some("private"));

    let before = env.events(&env.a);
    let refused = human.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": secret, "target_trunk": "b" }),
    );
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("sensitive")
            && refused["error"]
                .as_str()
                .unwrap()
                .contains("allow_sensitive"),
        "{refused}"
    );
    assert_eq!(env.events(&env.a), before);

    let pf = human.call(
        "preflight",
        json!({ "trunk": "a", "tool": "cite", "args": {
            "claim": claim, "target": secret, "target_trunk": "b"
        }}),
    );
    assert_eq!(pf["ok"], false, "{pf}");
    assert_eq!(pf["error"], refused["error"]);

    let fact_refused = human.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "sens.fact", "value": "1",
                "cites": [format!("b:{secret}")] }),
    );
    assert_eq!(fact_refused["ok"], false, "{fact_refused}");
    assert!(
        fact_refused["error"]
            .as_str()
            .unwrap()
            .contains("sensitive"),
        "{fact_refused}"
    );

    // A human author can override and land the marked cite/fact.
    let landed = human.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": secret, "target_trunk": "b",
                "allow_sensitive": true }),
    );
    assert_eq!(landed["result"]["accepted"], true, "{landed}");
    let landed_fact = human.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "sens.fact", "value": "1",
                "cites": [format!("b:{secret}:0:6")], "allow_sensitive": true }),
    );
    assert_eq!(landed_fact["result"]["accepted"], true, "{landed_fact}");

    // Unmarked target is allowed without the override.
    let ok_public = human.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": public, "target_trunk": "b" }),
    );
    assert_eq!(ok_public["result"]["accepted"], true, "{ok_public}");

    // An agent may never pass allow_sensitive, even on preflight.
    let mut agent = Client::new(&env.cfg, "agent");
    agent.init();
    let agent_err = "an agent may never pass allow_sensitive";
    let r = agent.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": secret, "target_trunk": "b",
                "allow_sensitive": true }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"], agent_err, "{r}");
    let r = agent.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "agent.sens", "value": "1",
                "cites": [format!("b:{secret}")], "allow_sensitive": true }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["error"], agent_err, "{r}");
    let pf = agent.call(
        "preflight",
        json!({ "trunk": "a", "tool": "fact", "args": {
            "kind": "value", "claim": "agent.sens", "value": "1",
            "cites": [format!("b:{secret}")], "allow_sensitive": true
        }}),
    );
    assert_eq!(pf["ok"], false, "{pf}");
    assert_eq!(pf["error"], agent_err, "{pf}");
}

#[test]
fn cross_trunk_reads_links_stale_evidence_and_view() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let b_art = arrive_ok(&mut c, "b", "other trunk evidence body", "vault/o.md");
    let b_old = arrive_ok(&mut c, "b", "old target body", "vault/old.md");
    let claim = believe_ok(&mut c, "a", "work belief");
    let local_art = arrive_ok(&mut c, "a", "local body here", "vault/local.md");

    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": local_art }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_art, "target_trunk": "b" }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "view.foreign.resolved", "value": "1",
                "cites": [format!("b:{b_art}:0:5")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "view.foreign.drift", "value": "1",
                "cites": [format!("b:{b_old}:0:3")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "local.fact", "value": "1",
                "cites": [format!("{local_art}:0:5")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");

    // A direct dangling foreign link (the MCP write path refuses these).
    let missing_hash = "e".repeat(64);
    env.append(
        &env.a,
        &json!({
            "type": "link",
            "payload": {
                "claim": claim,
                "target": { "hash": missing_hash, "offset": 0, "length": 1, "trunk": "missing" },
                "relation": "supports",
            }
        }),
    );

    // The old cited target is superseded: foreign commit becomes drifted-stale.
    let b_new = arrive_ok(&mut c, "b", "old target body v2", "vault/old.md");
    assert_ne!(b_new, b_old);

    // links: foreign rows carry trunk/status; local rows keep their shape.
    let links = c.call("links", json!({ "trunk": "a", "reference": claim }))["result"].clone();
    let outgoing = links["outgoing"].as_array().unwrap();
    let local_row = outgoing
        .iter()
        .find(|l| l["target"]["hash"] == local_art.as_str())
        .expect("local row");
    assert!(local_row["target"].get("trunk").is_none(), "{local_row}");
    assert!(local_row.get("trunk").is_none(), "{local_row}");
    assert!(local_row.get("status").is_none(), "{local_row}");
    assert!(local_row["excerpt"].as_str().unwrap().contains("local"));
    let foreign_row = outgoing
        .iter()
        .find(|l| l["target"]["hash"] == b_art.as_str())
        .expect("foreign resolved row");
    assert_eq!(foreign_row["trunk"], "b");
    assert_eq!(foreign_row["status"], "resolved");
    assert_eq!(foreign_row["target_uri"], "vault/o.md");
    assert!(foreign_row["excerpt"]
        .as_str()
        .unwrap()
        .contains("other trunk"));
    let dangling_row = outgoing
        .iter()
        .find(|l| l["target"]["hash"] == missing_hash.as_str())
        .expect("foreign dangling row");
    assert_eq!(dangling_row["trunk"], "missing");
    assert_eq!(dangling_row["status"], "dangling");
    assert_eq!(dangling_row["dangling"], "store-missing");

    // Incoming links remain local-only: the foreign collision does not appear.
    let incoming = c.call("links", json!({ "trunk": "a", "reference": local_art }))["result"]
        ["incoming"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(incoming.len(), 1, "{incoming:?}");
    assert!(
        incoming[0]["target"].get("trunk").is_none(),
        "{:?}",
        incoming[0]
    );

    // stale_evidence includes the foreign drifted-stale fact cite and the
    // dangling foreign link.
    let stale = c.call("stale_evidence", json!({ "trunk": "a" }))["result"].clone();
    let rows = stale["rows"].as_array().unwrap();
    let drifted = rows
        .iter()
        .find(|r| r["target"] == b_old.as_str())
        .expect("drifted foreign fact row");
    assert_eq!(drifted["trunk"], "b");
    assert_eq!(drifted["status"], "drifted-stale");
    assert_eq!(drifted["disposition"], "re-cite");
    assert_eq!(drifted["current_heads"], json!([b_new.clone()]));
    let dangling = rows
        .iter()
        .find(|r| r["target"] == missing_hash.as_str())
        .expect("dangling foreign link row");
    assert_eq!(dangling["trunk"], "missing");
    assert_eq!(dangling["status"], "dangling");
    assert_eq!(dangling["dangling"], "store-missing");

    // view: foreign cites resolve via the cited Trunk (excerpt + status).
    let view_res = c.call(
        "view",
        json!({ "trunk": "a", "reference": "view.foreign.resolved" }),
    );
    assert_eq!(view_res["ok"], true, "{view_res}");
    let cites = view_res["result"]["cites"].as_array().unwrap();
    assert_eq!(cites[0]["trunk"], "b");
    assert_eq!(cites[0]["status"], "resolved");
    assert_eq!(cites[0]["text"], "other");
    assert_eq!(
        view_res["result"]["entry"]["cites"][0]["status"],
        "resolved"
    );

    // Local-only fact view keeps its old shape (no top-level cites / text).
    let local_view = c.call("view", json!({ "trunk": "a", "reference": "local.fact" }));
    assert_eq!(local_view["ok"], true, "{local_view}");
    assert!(local_view["result"].get("cites").is_none(), "{local_view}");
    assert!(
        local_view["result"]["entry"]["cites"][0]
            .get("text")
            .is_none(),
        "{local_view}"
    );

    // A foreign dangling cite whose digest collides with a local blob uses a
    // placeholder and never reads the citing CAS.
    let secret_text = "LOCAL SECRET DO NOT READ";
    let colliding = {
        let contract = Contract::open(&env.a);
        contract.put(secret_text.as_bytes())
    };
    env.append(
        &env.a,
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "view.foreign.dangling",
                "kind": "value",
                "value": 2,
                "cites": [{ "hash": colliding, "offset": 0,
                            "length": secret_text.len(), "trunk": "nope" }],
            }
        }),
    );
    let dangling_view = c.call(
        "view",
        json!({ "trunk": "a", "reference": "view.foreign.dangling" }),
    );
    assert_eq!(dangling_view["ok"], true, "{dangling_view}");
    let cites = dangling_view["result"]["cites"].as_array().unwrap();
    assert_eq!(cites[0]["trunk"], "nope");
    assert_eq!(cites[0]["status"], "dangling");
    assert_eq!(cites[0]["dangling"], "trunk-unregistered");
    let text = cites[0]["text"].as_str().unwrap();
    assert!(
        text.contains("unavailable") && !text.contains("LOCAL SECRET"),
        "placeholder={text}"
    );
}

#[test]
fn cross_trunk_verify_report() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let b_art = arrive_ok(&mut c, "b", "verified body", "vault/v.md");
    let claim = believe_ok(&mut c, "a", "verify claim");
    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_art, "target_trunk": "b" }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "verify.fact", "value": "1",
                "cites": [format!("b:{b_art}:0:4")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");

    // Default verify stays local and has no cross_trunk field.
    let local = c.call("verify", json!({ "trunk": "a" }));
    assert_eq!(local["result"]["chain_ok"], true, "{local}");
    assert_eq!(local["result"]["content_ok"], true, "{local}");
    assert!(local["result"].get("cross_trunk").is_none(), "{local}");

    let crossed = c.call("verify", json!({ "trunk": "a", "cross_trunk": true }));
    assert_eq!(crossed["result"]["chain_ok"], true, "{crossed}");
    assert_eq!(crossed["result"]["content_ok"], true, "{crossed}");
    assert_eq!(crossed["result"]["cross_trunk"]["ok"], true, "{crossed}");
    assert_eq!(
        crossed["result"]["cross_trunk"]["trunks"]["b"], "resolved",
        "{crossed}"
    );

    // Tamper the cited Trunk's blob: cited-verify-failed; default stays local.
    let blob = env.b.join("cas").join(&b_art[..2]).join(&b_art[2..]);
    fs::write(&blob, b"tampered").unwrap();
    let local = c.call("verify", json!({ "trunk": "a" }));
    assert_eq!(local["result"]["chain_ok"], true, "{local}");
    assert_eq!(local["result"]["content_ok"], true, "{local}");
    assert!(local["result"].get("cross_trunk").is_none(), "{local}");
    let crossed = c.call("verify", json!({ "trunk": "a", "cross_trunk": true }));
    assert_eq!(crossed["result"]["cross_trunk"]["ok"], false, "{crossed}");
    let entry = &crossed["result"]["cross_trunk"]["trunks"]["b"];
    let why = entry["cited_verify_failed"].as_str().unwrap_or_else(|| {
        panic!("expected cited_verify_failed entry, got {entry}");
    });
    assert!(!why.is_empty(), "{entry}");

    // Dangling Trunk and unreadable cited span in a second rig; default verify
    // is unaffected by dangling foreign refs.
    let env2 = CrossEnv::new();
    let mut c2 = Client::new(&env2.cfg, "human");
    c2.init();
    let b_good = arrive_ok(&mut c2, "b", "good body", "vault/g.md");
    let claim2 = believe_ok(&mut c2, "a", "dangling claim");
    env2.append(
        &env2.a,
        &json!({
            "type": "link",
            "payload": {
                "claim": claim2,
                "target": { "hash": "f".repeat(64), "offset": 0, "length": 1, "trunk": "nope" },
                "relation": "supports",
            }
        }),
    );
    env2.append(
        &env2.a,
        &json!({
            "type": "link",
            "payload": {
                "claim": claim2,
                "target": { "hash": b_good, "offset": 999, "length": 5, "trunk": "b" },
                "relation": "supports",
            }
        }),
    );
    let local2 = c2.call("verify", json!({ "trunk": "a" }));
    assert_eq!(local2["result"]["chain_ok"], true, "{local2}");
    assert!(local2["result"].get("cross_trunk").is_none(), "{local2}");
    let crossed2 = c2.call("verify", json!({ "trunk": "a", "cross_trunk": true }));
    assert_eq!(crossed2["result"]["cross_trunk"]["ok"], false, "{crossed2}");
    assert_eq!(
        crossed2["result"]["cross_trunk"]["trunks"]["nope"]["dangling"], "trunk-unregistered",
        "{crossed2}"
    );
    let span_fail = &crossed2["result"]["cross_trunk"]["trunks"]["b"];
    let why = span_fail["cited_verify_failed"]
        .as_str()
        .unwrap_or_else(|| panic!("expected cited_verify_failed, got {span_fail}"));
    assert!(why.contains("span"), "{span_fail}");
}

#[test]
fn cross_trunk_ghost_store_stays_absent() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();
    let claim = believe_ok(&mut c, "a", "ghost claim");
    let zero = "e".repeat(64);
    let before = fold_seq(&mut c, "a");

    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": zero, "target_trunk": "missing" }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("missing")
            && r["error"].as_str().unwrap().contains("store-missing"),
        "{r}"
    );
    assert!(!env.missing.exists(), "refused cite created missing store");

    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "ghost.fact", "value": "1",
                "cites": [format!("missing:{zero}")] }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert!(
        r["error"].as_str().unwrap().contains("store-missing"),
        "{r}"
    );
    assert!(!env.missing.exists(), "refused fact created missing store");

    let pf = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "cite", "args": {
            "claim": claim, "target": zero, "target_trunk": "missing"
        }}),
    );
    assert_eq!(pf["ok"], false, "{pf}");
    assert!(
        pf["error"].as_str().unwrap().contains("store-missing"),
        "{pf}"
    );
    assert!(!env.missing.exists(), "preflight created missing store");
    assert_eq!(fold_seq(&mut c, "a"), before);

    env.append(
        &env.a,
        &json!({
            "type": "link",
            "payload": {
                "claim": claim,
                "target": { "hash": zero, "offset": 0, "length": 1, "trunk": "missing" },
                "relation": "supports",
            }
        }),
    );
    let local = c.call("verify", json!({ "trunk": "a" }));
    assert_eq!(local["result"]["chain_ok"], true, "{local}");
    assert!(local["result"].get("cross_trunk").is_none(), "{local}");
    let crossed = c.call("verify", json!({ "trunk": "a", "cross_trunk": true }));
    assert_eq!(crossed["result"]["cross_trunk"]["ok"], false, "{crossed}");
    assert_eq!(
        crossed["result"]["cross_trunk"]["trunks"]["missing"]["dangling"], "store-missing",
        "{crossed}"
    );
    assert!(!env.missing.exists(), "verify created missing store");
}

#[test]
fn opposing_cross_trunk_cites_do_not_deadlock() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let art_b = arrive_ok(&mut c, "b", "b body text", "vault/b.md");
    let claim_a = believe_ok(&mut c, "a", "a claim");
    let art_a = arrive_ok(&mut c, "a", "a body text", "vault/a.md");
    let claim_b = believe_ok(&mut c, "b", "b claim");

    // A larger interleaved batch: opposing cites on both Trunks plus cross-Trunk
    // verifies, all pipelined before reading any response.
    const PAIRS: usize = 20;
    let mut calls: Vec<(&str, Value)> = Vec::with_capacity(PAIRS * 4);
    for _ in 0..PAIRS {
        calls.push((
            "cite",
            json!({ "trunk": "a", "claim": claim_a, "target": art_b, "target_trunk": "b" }),
        ));
        calls.push((
            "cite",
            json!({ "trunk": "b", "claim": claim_b, "target": art_a, "target_trunk": "a" }),
        ));
    }
    for _ in 0..PAIRS {
        calls.push(("verify", json!({ "trunk": "a", "cross_trunk": true })));
        calls.push(("verify", json!({ "trunk": "b", "cross_trunk": true })));
    }
    let responses = c.call_batch(calls, Duration::from_secs(10));
    assert_eq!(responses.len(), PAIRS * 4, "{responses:?}");
    for (i, r) in responses.iter().take(PAIRS * 2).enumerate() {
        assert_eq!(
            r["result"]["accepted"], true,
            "cite #{i} was not accepted: {r:?}"
        );
    }
    for (i, r) in responses.iter().skip(PAIRS * 2).enumerate() {
        assert_eq!(r["result"]["chain_ok"], true, "verify #{i}: {r:?}");
        assert_eq!(r["result"]["content_ok"], true, "verify #{i}: {r:?}");
        assert_eq!(r["result"]["cross_trunk"]["ok"], true, "verify #{i}: {r:?}");
    }

    let fa = c.call("fold", json!({ "trunk": "a", "full": true }))["result"].clone();
    assert!(
        fa["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| { l["target"]["trunk"] == "b" && l["target"]["hash"] == art_b.as_str() }),
        "{fa}"
    );
    let fb = c.call("fold", json!({ "trunk": "b", "full": true }))["result"].clone();
    assert!(
        fb["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| { l["target"]["trunk"] == "a" && l["target"]["hash"] == art_a.as_str() }),
        "{fb}"
    );
}

#[test]
fn cross_trunk_citable_false_refuses_writes_and_keeps_reads() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let b_art = arrive_ok(&mut c, "b", "citable target body", "vault/citable.md");
    let claim = believe_ok(&mut c, "a", "citable claim");

    // Existing foreign cite/fact made while the cited Trunk is citable.
    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_art, "target_trunk": "b" }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "existing.fact", "value": "1",
                "cites": [format!("b:{b_art}:0:5")] }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");

    env.write_registry_citable(&[], json!({ "b": false }));
    let before = env.events(&env.a);
    let expected = "Trunk \"b\" is not citable: set \"citable\": {\"b\": true} in the Trunk registry to allow new cross-Trunk cites";

    let refused = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_art, "target_trunk": "b" }),
    );
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["error"], expected, "{refused}");
    assert_eq!(env.events(&env.a), before);

    let fact_refused = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "blocked.fact", "value": "1",
                "cites": [format!("b:{b_art}:0:5")] }),
    );
    assert_eq!(fact_refused["ok"], false, "{fact_refused}");
    assert_eq!(fact_refused["error"], expected, "{fact_refused}");
    assert_eq!(env.events(&env.a), before);

    // preflight returns the identical error and appends nothing.
    let pf = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "cite", "args": {
            "claim": claim, "target": b_art, "target_trunk": "b"
        }}),
    );
    assert_eq!(pf["ok"], false, "{pf}");
    assert_eq!(pf["error"], refused["error"], "{pf}");
    let pf_fact = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "fact", "args": {
            "kind": "value", "claim": "blocked.fact", "value": "1",
            "cites": [format!("b:{b_art}:0:5")]
        }}),
    );
    assert_eq!(pf_fact["ok"], false, "{pf_fact}");
    assert_eq!(pf_fact["error"], refused["error"], "{pf_fact}");
    assert_eq!(env.events(&env.a), before);

    // allow_sensitive: true never bypasses the citable guardrail.
    let bypass = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_art, "target_trunk": "b",
                "allow_sensitive": true }),
    );
    assert_eq!(bypass["ok"], false, "{bypass}");
    assert_eq!(bypass["error"], expected, "{bypass}");
    let fact_bypass = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "blocked.fact", "value": "1",
                "cites": [format!("b:{b_art}:0:5")], "allow_sensitive": true }),
    );
    assert_eq!(fact_bypass["ok"], false, "{fact_bypass}");
    assert_eq!(fact_bypass["error"], expected, "{fact_bypass}");
    assert_eq!(env.events(&env.a), before);

    // Reads still resolve the existing foreign cite/fact.
    let links = c.call("links", json!({ "trunk": "a", "reference": claim }));
    let outgoing = links["result"]["outgoing"].as_array().unwrap();
    let row = outgoing
        .iter()
        .find(|l| l["target"]["hash"] == b_art.as_str())
        .expect("foreign link row");
    assert_eq!(row["trunk"], "b", "{row}");
    assert_eq!(row["status"], "resolved", "{row}");
    let view = c.call(
        "view",
        json!({ "trunk": "a", "reference": "existing.fact" }),
    );
    assert_eq!(view["ok"], true, "{view}");
    let cites = view["result"]["cites"].as_array().unwrap();
    assert_eq!(cites[0]["trunk"], "b", "{view}");
    assert_eq!(cites[0]["status"], "resolved", "{view}");
    assert!(
        cites[0]["text"].as_str().unwrap().starts_with("cita"),
        "{view}"
    );
    let crossed = c.call("verify", json!({ "trunk": "a", "cross_trunk": true }));
    assert_eq!(crossed["result"]["cross_trunk"]["ok"], true, "{crossed}");
    assert_eq!(
        crossed["result"]["cross_trunk"]["trunks"]["b"], "resolved",
        "{crossed}"
    );
}

// ---------------------------------------------------- slice 4 aliases

#[test]
fn cross_trunk_aliases_canonicalize_writes_and_guard_citable() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let b_doc = arrive_ok(&mut c, "b", "alias cited body", "vault/alias.md");
    let claim = believe_ok(&mut c, "a", "alias claim");
    let local_doc = arrive_ok(&mut c, "a", "local body", "vault/local.md");

    env.set_aliases(json!({ "old": "b", "selfalias": "a" }));

    // New pointers store the canonical name "b", not the alias.
    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_doc, "target_trunk": "old", "length": 5 }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "alias.fact", "value": "1",
                "cites": [format!("old:{b_doc}:0:5")] }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");

    // A self-alias canonicalizes to the local 3-key pointer.
    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": local_doc, "target_trunk": "selfalias" }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "selfalias.fact", "value": "1",
                "cites": [format!("selfalias:{local_doc}:0:5")] }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");

    let folded = Contract::open(&env.a).fold_json(None);
    let links = folded["links"].as_array().unwrap();
    let foreign_links: Vec<&Value> = links
        .iter()
        .filter(|l| l["target"].get("trunk").is_some())
        .collect();
    assert_eq!(foreign_links.len(), 1, "{folded}");
    assert_eq!(foreign_links[0]["target"]["trunk"], "b");
    let self_link = links
        .iter()
        .find(|l| l["target"]["hash"] == local_doc.as_str())
        .unwrap();
    assert_eq!(self_link["target"].as_object().unwrap().len(), 3);
    assert!(!self_link["target"]
        .as_object()
        .unwrap()
        .contains_key("trunk"));
    let facts = folded["facts"].as_array().unwrap();
    let alias_fact = facts.iter().find(|f| f["claim"] == "alias.fact").unwrap();
    assert_eq!(alias_fact["cites"][0]["trunk"], "b");
    let self_fact = facts
        .iter()
        .find(|f| f["claim"] == "selfalias.fact")
        .unwrap();
    assert_eq!(self_fact["cites"][0].as_object().unwrap().len(), 3);
    assert!(!self_fact["cites"][0]
        .as_object()
        .unwrap()
        .contains_key("trunk"));

    // Preflight parity: accepts the alias targets and appends nothing.
    let seq_before = fold_seq(&mut c, "a");
    let pf = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "cite", "args": {
            "claim": claim, "target": b_doc, "target_trunk": "old", "length": 5 } }),
    );
    assert_eq!(pf["ok"], true, "{pf}");
    assert_eq!(pf["result"]["accepted"], true, "{pf}");
    assert_eq!(fold_seq(&mut c, "a"), seq_before);
    let pf = c.call(
        "preflight",
        json!({ "trunk": "a", "tool": "fact", "args": {
            "kind": "value", "claim": "pf.alias.fact", "value": "1",
            "cites": [format!("old:{b_doc}:0:5")] } }),
    );
    assert_eq!(pf["ok"], true, "{pf}");
    assert_eq!(pf["result"]["accepted"], true, "{pf}");
    assert_eq!(fold_seq(&mut c, "a"), seq_before);

    // citable:false on the canonical target blocks cites/facts via the alias.
    env.set_citable(json!({ "b": false }));
    let before = fold_seq(&mut c, "a");
    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_doc, "target_trunk": "old", "length": 5 }),
    );
    assert_eq!(r["ok"], false, "{r}");
    let err = r["error"].as_str().unwrap();
    assert!(err.contains("not citable") && err.contains("b"), "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "alias.citable.fact", "value": "1",
                "cites": [format!("old:{b_doc}:0:5")] }),
    );
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap().contains("not citable"), "{r}");
    assert_eq!(fold_seq(&mut c, "a"), before);

    // A citable flag under the alias key name is not consulted.
    env.set_citable(json!({ "old": false }));
    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": b_doc, "target_trunk": "old", "length": 5 }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");
}

#[test]
fn cross_trunk_citable_false_self_alias_canonicalizes_local() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let local_doc = arrive_ok(&mut c, "a", "local alias body", "vault/local.md");
    let claim = believe_ok(&mut c, "a", "self alias citable claim");

    // citable:false is set on the canonical name `a`; the alias resolves to
    // the citing Trunk's own store, so writes canonicalize to local pointers.
    env.write_registry_citable(&[], json!({ "a": false }));
    env.set_aliases(json!({ "selfalias": "a" }));

    let r = c.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": local_doc, "target_trunk": "selfalias" }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "fact",
        json!({ "trunk": "a", "kind": "value", "claim": "selfalias.fact", "value": "1",
                "cites": [format!("selfalias:{local_doc}:0:5")] }),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["accepted"], true, "{r}");

    let folded = Contract::open(&env.a).fold_json(None);
    let link = folded["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["target"]["hash"] == local_doc.as_str())
        .expect("self alias link");
    let target = link["target"].as_object().unwrap();
    assert_eq!(target.len(), 3, "target={target:?}");
    assert!(!target.contains_key("trunk"));
    let fact = folded["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["claim"] == "selfalias.fact")
        .expect("self alias fact");
    let cite = fact["cites"][0].as_object().unwrap();
    assert_eq!(cite.len(), 3, "cite={cite:?}");
    assert!(!cite.contains_key("trunk"));
}

#[test]
fn cross_trunk_aliases_resolve_existing_pointers_in_reads() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();

    let b_doc = arrive_ok(&mut c, "b", "old pointer body", "vault/doc.md");
    let claim = believe_ok(&mut c, "a", "old pointer claim");

    // Existing pointers in `a` name `old` (as stored before the rename).
    env.append(
        &env.a,
        &json!({
            "type": "link",
            "payload": {
                "claim": claim,
                "target": { "hash": b_doc, "offset": 0, "length": 3, "trunk": "old" },
                "relation": "supports",
            }
        }),
    );
    env.append(
        &env.a,
        &json!({
            "type": "fact-added",
            "payload": {
                "claim": "old.view.fact",
                "kind": "value",
                "value": 1,
                "cites": [{ "hash": b_doc, "offset": 0, "length": 3, "trunk": "old" }],
            }
        }),
    );
    env.set_aliases(json!({ "old": "b" }));

    // links resolves the stored pointer through the alias, keeping its name.
    let links = c.call("links", json!({ "trunk": "a", "reference": claim }));
    assert_eq!(links["ok"], true, "{links}");
    let outgoing = links["result"]["outgoing"].as_array().unwrap();
    let row = outgoing
        .iter()
        .find(|l| l["target"]["hash"] == b_doc.as_str())
        .expect("foreign link row");
    assert_eq!(row["trunk"], "old", "{row}");
    assert_eq!(row["status"], "resolved", "{row}");

    // view renders the fact's foreign cite resolved via the alias.
    let view = c.call(
        "view",
        json!({ "trunk": "a", "reference": "old.view.fact" }),
    );
    assert_eq!(view["ok"], true, "{view}");
    let cites = view["result"]["cites"].as_array().unwrap();
    assert_eq!(cites[0]["trunk"], "old", "{view}");
    assert_eq!(cites[0]["status"], "resolved", "{view}");
    assert_eq!(cites[0]["text"], "old", "{view}");

    // verify(cross_trunk=true) checks the stored Trunk name via the alias.
    let crossed = c.call("verify", json!({ "trunk": "a", "cross_trunk": true }));
    assert_eq!(crossed["ok"], true, "{crossed}");
    assert_eq!(crossed["result"]["cross_trunk"]["ok"], true, "{crossed}");
    assert_eq!(
        crossed["result"]["cross_trunk"]["trunks"]["old"], "resolved",
        "{crossed}"
    );

    // Selecting reads through the alias name works too.
    let via_alias = c.call("verify", json!({ "trunk": "old" }));
    assert_eq!(via_alias["ok"], true, "{via_alias}");
    assert_eq!(via_alias["result"]["chain_ok"], true, "{via_alias}");

    // A dangling alias reports the alias and the missing target.
    env.set_aliases(json!({ "old": "gone" }));
    let crossed = c.call("verify", json!({ "trunk": "a", "cross_trunk": true }));
    assert_eq!(crossed["result"]["cross_trunk"]["ok"], false, "{crossed}");
    let entry = &crossed["result"]["cross_trunk"]["trunks"]["old"];
    assert_eq!(entry["dangling"], "trunk-unregistered", "{crossed}");
    assert!(
        entry["detail"]
            .as_str()
            .unwrap()
            .contains("alias \"old\" -> \"gone\"")
            && entry["detail"]
                .as_str()
                .unwrap()
                .contains("no Trunk named \"gone\""),
        "{crossed}"
    );
}

fn install_root_schema(c: &mut Client, trunk: &str, content: &str) -> String {
    let r = c.call(
        "topic",
        json!({ "id": "_root", "name": "Root", "trunk": trunk }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let r = c.call(
        "arrive",
        json!({
            "trunk": trunk,
            "content": content,
            "kind": "schema",
            "source_uri": "schema/root.md"
        }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let digest = r["result"]["digest"].as_str().unwrap().to_string();
    let r = c.call(
        "file",
        json!({ "trunk": trunk, "topic": "_root", "item": digest }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    digest
}

#[test]
fn cross_trunk_aliases_share_schema_gate_acks_with_canonical_name() {
    let env = CrossEnv::new();
    let mut human = Client::new(&env.cfg, "human");
    human.init();
    let head = install_root_schema(&mut human, "a", "# Trunk\n\n## Purpose\nAlias gate.\n");
    let doc = arrive_ok(&mut human, "a", "cited alias body", "vault/gate.md");
    let claim = believe_ok(&mut human, "a", "alias gate claim");
    env.set_aliases(json!({ "old": "a" }));

    // Alias read (old) then canonical write (a) passes the schema gate.
    let mut agent = Client::new(&env.cfg, "agent");
    agent.init();
    let s = agent.call("schema", json!({ "trunk": "old" }));
    assert_eq!(s["ok"], true, "{s}");
    assert_eq!(s["result"]["status"], "ok", "{s}");
    assert_eq!(s["result"]["head"], head.as_str(), "{s}");
    let b = agent.call(
        "believe",
        json!({ "trunk": "a", "text": "after alias read" }),
    );
    assert_ne!(b["result"]["reason"], "schema-unread", "{b}");
    let c = agent.call(
        "cite",
        json!({ "trunk": "a", "claim": claim, "target": doc, "length": 5 }),
    );
    assert_ne!(c["result"]["reason"], "schema-unread", "{c}");

    // Reverse order: canonical read (a) then alias write (old) passes too.
    let mut agent2 = Client::new(&env.cfg, "agent");
    agent2.init();
    let s = agent2.call("schema", json!({ "trunk": "a" }));
    assert_eq!(s["result"]["status"], "ok", "{s}");
    let b = agent2.call(
        "believe",
        json!({ "trunk": "old", "text": "after canonical read" }),
    );
    assert_ne!(b["result"]["reason"], "schema-unread", "{b}");
}

#[test]
fn cross_trunk_aliases_mixed_requests_share_contract_consistently() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();
    install_root_schema(&mut c, "a", "# Trunk\n\n## Purpose\nMixed alias.\n");
    env.set_aliases(json!({ "old": "a" }));

    let via_alias = c.call("schema", json!({ "trunk": "old" }));
    let via_canonical = c.call("schema", json!({ "trunk": "a" }));
    assert_eq!(via_alias["ok"], true, "{via_alias}");
    assert_eq!(via_canonical["ok"], true, "{via_canonical}");
    assert_eq!(via_alias["result"]["head"], via_canonical["result"]["head"]);

    let r = c.call(
        "believe",
        json!({ "trunk": "old", "text": "mixed request belief" }),
    );
    assert_eq!(r["result"]["accepted"], true, "{r}");
    let fold_alias = c.call("fold", json!({ "trunk": "old" }));
    let fold_canonical = c.call("fold", json!({ "trunk": "a" }));
    assert_eq!(fold_alias["ok"], true, "{fold_alias}");
    assert_eq!(
        fold_alias["result"]["seq"], fold_canonical["result"]["seq"],
        "alias and canonical requests see the same store"
    );
    let folded = Contract::open(&env.a).fold_json(None);
    assert_eq!(folded["beliefs"].as_object().unwrap().len(), 1, "{folded}");
}

#[test]
fn cross_trunk_aliases_repoint_in_long_lived_server() {
    let env = CrossEnv::new();
    let mut c = Client::new(&env.cfg, "human");
    c.init();
    env.set_aliases(json!({ "old": "a" }));

    let r = c.call("believe", json!({ "trunk": "old", "text": "first in a" }));
    assert_eq!(r["result"]["accepted"], true, "{r}");
    assert_eq!(env.events(&env.a), 1, "write via old lands in a");
    assert_eq!(env.events(&env.b), 0, "b untouched before repoint");

    // Repoint the alias in the registry; the same server process must reopen
    // the new store instead of reusing its cached Contract for a.
    env.set_aliases(json!({ "old": "b" }));
    let r = c.call("believe", json!({ "trunk": "old", "text": "second in b" }));
    assert_eq!(r["result"]["accepted"], true, "{r}");
    assert_eq!(
        env.events(&env.a),
        1,
        "a must not receive the repointed write"
    );
    assert_eq!(env.events(&env.b), 1, "write via old lands in b");
    let fold_a = Contract::open(&env.a).fold_json(None);
    let fold_b = Contract::open(&env.b).fold_json(None);
    assert_eq!(fold_a["beliefs"].as_object().unwrap().len(), 1, "{fold_a}");
    assert_eq!(fold_b["beliefs"].as_object().unwrap().len(), 1, "{fold_b}");
}
