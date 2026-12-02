//! bonsai-viewer: a read-only, local HTTP viewer over the full bonsai
//! knowledge graph.
//!
//! One binary, no clients: it serves an embedded single-page app plus a tiny
//! JSON API over the same `bonsai` facade the CLI uses. The surface is pure
//! read — fold, resolve, and the derived knowledge graph — so the write-gate is
//! never involved. It binds loopback by default.
//!
//! JSON API:
//!   GET /api/trunks            -> { trunks: [{name, seq, policy, counts, purpose, current}] }
//!   GET /api/graph             -> { trunk, policy, graph: { seq, nodes, edges } }
//!       ?trunk=<name>          Trunk to fold (or the server default)
//!       ?scope=all|topics      full graph (default) or the topic DAG alone
//!       ?focus=<node-id>       restrict to a neighborhood of this node
//!       ?hops=<n>              neighborhood radius (default 1; needs focus)
//!       ?seq=<n>               fold only through this sequence number
//!   GET /api/content?digest=…  raw bytes for an artifact/belief digest

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bonsai::{local_graph, store_counts, Contract, TrunkRegistry};
use serde_json::{json, Value};

mod assets;

const DEFAULT_PORT: u16 = 4321;
/// Cap on concurrent connection threads; beyond it a new connection gets a 503.
const MAX_CONNECTIONS: usize = 64;
const IO_TIMEOUT: Duration = Duration::from_secs(10);

struct Config {
    root: Option<PathBuf>,
    trunk: Option<String>,
    host: String,
    port: u16,
    open: bool,
    seq: Option<u64>,
    allow_remote: bool,
}

/// Shared, read-only state. A `Contract` is opened per request (the store is
/// small and local), so this only carries paths and selection.
struct State {
    root: Option<PathBuf>,
    trunk: Option<String>,
    seq: Option<u64>,
    /// When true the operator opted into a non-loopback bind, so the
    /// DNS-rebinding Host check (which only guards the loopback case) is
    /// skipped: a remote client legitimately sends the bound address as Host.
    allow_remote: bool,
}

fn main() {
    let cfg = match parse_args() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("bonsai-viewer: {err}");
            eprintln!("try `bonsai-viewer --help`");
            std::process::exit(2);
        }
    };

    let state = Arc::new(State {
        root: cfg.root.clone(),
        trunk: cfg.trunk.clone(),
        seq: cfg.seq,
        allow_remote: cfg.allow_remote,
    });

    describe_stores(&state);

    let is_loopback = matches!(cfg.host.as_str(), "127.0.0.1" | "::1" | "localhost");
    if !is_loopback {
        if !cfg.allow_remote {
            eprintln!(
                "bonsai-viewer: refusing to bind {} — a non-loopback bind serves your store \
                 without authentication. Pass --allow-remote to override.",
                cfg.host
            );
            std::process::exit(2);
        }
        eprintln!(
            "bonsai-viewer: WARNING binding {} — this serves your memory store without \
             authentication; anyone who can reach this port can read it",
            cfg.host
        );
    }

    let addr = format!("{}:{}", cfg.host, cfg.port);
    let listener = match TcpListener::bind(&addr) {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("bonsai-viewer: cannot bind {addr}: {err}");
            std::process::exit(1);
        }
    };
    let local = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| addr.clone());
    let url = format!("http://{local}/");
    println!("bonsai-viewer listening on {url} (Ctrl+C to stop)");

    if cfg.open {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let _ = std::process::Command::new(opener).arg(&url).spawn();
    }

    let active = Arc::new(AtomicUsize::new(0));

    // Releases a connection slot on drop, so a panic inside `handle` (e.g. a
    // corrupt event tripping an `expect`) cannot permanently consume one of
    // the MAX_CONNECTIONS slots.
    struct Slot(Arc<AtomicUsize>);
    impl Drop for Slot {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }

    for stream in listener.incoming() {
        match stream {
            Ok(mut stream) => {
                if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                    let _ = stream.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                let state = Arc::clone(&state);
                active.fetch_add(1, Ordering::Relaxed);
                let slot = Slot(Arc::clone(&active));
                let spawned = std::thread::Builder::new().spawn(move || {
                    let _slot = slot;
                    handle(stream, &state);
                });
                if let Err(err) = spawned {
                    eprintln!("bonsai-viewer: cannot spawn a handler thread: {err}");
                }
            }
            Err(err) => eprintln!("bonsai-viewer: connection error: {err}"),
        }
    }
}

// ------------------------------------------------------------------ arguments

fn parse_args() -> Result<Config, String> {
    let mut cfg = Config {
        root: None,
        trunk: None,
        host: "127.0.0.1".to_string(),
        port: DEFAULT_PORT,
        open: false,
        seq: None,
        allow_remote: false,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--trunk" => {
                cfg.trunk = Some(next_value(&args, &mut i, "--trunk")?);
                i += 1;
            }
            "--root" => {
                cfg.root = Some(PathBuf::from(next_value(&args, &mut i, "--root")?));
                i += 1;
            }
            "--host" => {
                cfg.host = next_value(&args, &mut i, "--host")?;
                i += 1;
            }
            "--port" => {
                let raw = next_value(&args, &mut i, "--port")?;
                cfg.port = raw
                    .parse()
                    .map_err(|_| format!("--port expects a number, got {raw:?}"))?;
                i += 1;
            }
            "--seq" => {
                let raw = next_value(&args, &mut i, "--seq")?;
                cfg.seq = Some(
                    raw.parse()
                        .map_err(|_| format!("--seq expects a number, got {raw:?}"))?,
                );
                i += 1;
            }
            "--open" => {
                cfg.open = true;
                i += 1;
            }
            "--allow-remote" => {
                cfg.allow_remote = true;
                i += 1;
            }
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(cfg)
}

fn next_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("{flag} needs a value"))
}

fn print_help() {
    println!(
        "bonsai-viewer — read-only interactive knowledge-graph viewer

USAGE:
    bonsai-viewer [--trunk <name> | --root <path>] [--host <ip>] [--port <n>] [--seq <n>] [--open]

OPTIONS:
    --trunk <name>   Trunk to open by default (from ~/.config/bonsai/trunks.json)
    --root <path>    Open a store directory directly, ignoring the Trunk registry
    --host <ip>      Bind address (default 127.0.0.1 — loopback only)
    --port <n>       Port (default {DEFAULT_PORT})
    --seq <n>        Fold the log only through this sequence number
    --open           Open the URL in the default browser
    --allow-remote   Permit a non-loopback --host (exposes the store; off by default)
    -h, --help       Print this help"
    );
}

// --------------------------------------------------------------------- stores

/// Resolve a trunk (or explicit `--root`) to a store path. `Err` carries a
/// user-facing message the UI shows when the selection cannot be resolved.
fn resolve_store(state: &State, requested: Option<&str>) -> Result<(String, PathBuf), String> {
    if let Some(root) = &state.root {
        return Ok(("root".to_string(), root.clone()));
    }
    let registry = TrunkRegistry::load(None).map_err(|e| e.to_string())?;
    let name = requested
        .map(str::to_string)
        .or_else(|| state.trunk.clone())
        .or_else(|| registry.current.clone());
    let name = match name {
        Some(name) => name,
        None => {
            if registry.trunks.len() == 1 {
                registry.trunks.keys().next().unwrap().clone()
            } else {
                return Err(format!(
                    "no trunk selected; choose one (available: {})",
                    trunk_names(&registry).join(", ")
                ));
            }
        }
    };
    match registry.get(&name) {
        Some(path) => Ok((name, path.clone())),
        None => Err(format!(
            "unknown trunk {name:?} (available: {})",
            trunk_names(&registry).join(", ")
        )),
    }
}

fn trunk_names(registry: &TrunkRegistry) -> Vec<String> {
    registry.trunks.keys().cloned().collect()
}

/// Open an existing store without creating one. `Contract::open` creates the
/// directory and an empty `log.db` (plus DDL) when the path is missing, which a
/// read-only viewer must not do — so validate first and refuse cleanly.
fn open_store(path: &std::path::Path) -> Result<Contract, String> {
    if !path.is_dir() {
        return Err(format!("no store at {} (not a directory)", path.display()));
    }
    if !path.join("log.db").exists() {
        return Err(format!("no log.db in {} — not a bonsai store", path.display()));
    }
    Contract::open_readonly(path)
}

fn describe_stores(state: &State) {
    if let Some(root) = &state.root {
        println!("store: {} (explicit --root)", root.display());
        return;
    }
    match TrunkRegistry::load(None) {
        Ok(registry) => {
            let names = trunk_names(&registry);
            println!(
                "trunks: {}",
                if names.is_empty() {
                    "(none registered)".to_string()
                } else {
                    names.join(", ")
                }
            );
            if let Some(current) = &registry.current {
                println!("current: {current}");
            }
        }
        Err(err) => println!("trunks: unavailable ({err})"),
    }
}

// ------------------------------------------------------------------ HTTP glue

fn handle(mut stream: TcpStream, state: &State) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let mut buf = [0u8; 8192];
    let read = match stream.read(&mut buf) {
        Ok(read) => read,
        Err(_) => return,
    };
    let request = String::from_utf8_lossy(&buf[..read]);
    let request_line = request.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    // DNS-rebinding defense: a rebinding page makes its own hostname the
    // browser's `Host`, so only accept our loopback names. A same-origin
    // request from the viewer's own page sends one of these. A missing `Host`
    // is rejected too: this is the only rebinding defense, so it must not
    // fail open. Under `--allow-remote` the operator accepted remote access,
    // so the check is skipped (a remote client sends the bound address).
    if !state.allow_remote {
        match header_value(&request, "host") {
            Some(host) if host_allowed(&host) => {}
            _ => {
                respond(
                    &mut stream,
                    "421 Misdirected Request",
                    "text/plain; charset=utf-8",
                    b"host not allowed",
                );
                return;
            }
        }
    }

    if method != "GET" {
        respond(&mut stream, "405 Method Not Allowed", "text/plain; charset=utf-8", b"only GET is supported");
        return;
    }

    let (path, query) = split_target(target);
    match path.as_str() {
        "/" | "/index.html" => respond(&mut stream, "200 OK", "text/html; charset=utf-8", assets::INDEX_HTML.as_bytes()),
        "/app.js" => respond(&mut stream, "200 OK", "application/javascript; charset=utf-8", assets::APP_JS.as_bytes()),
        "/app.css" => respond(&mut stream, "200 OK", "text/css; charset=utf-8", assets::APP_CSS.as_bytes()),
        "/api/trunks" => respond_json(&mut stream, api_trunks(state)),
        "/api/graph" => {
            let trunk = query.get("trunk").map(String::as_str);
            match graph_params(&query, state.seq) {
                Ok(params) => respond_json(
                    &mut stream,
                    api_graph(
                        state,
                        trunk,
                        params.seq,
                        params.full,
                        &params.scope,
                        params.focus,
                        params.hops,
                    ),
                ),
                Err(err) => respond(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    json!({ "error": err }).to_string().as_bytes(),
                ),
            }
        }
        "/api/content" => respond_content(&mut stream, state, &query),
        _ => respond(&mut stream, "404 Not Found", "text/plain; charset=utf-8", b"not found"),
    }
}

/// The first request header named `name` (case-insensitive), trimmed.
fn header_value(request: &str, name: &str) -> Option<String> {
    for line in request.lines().skip(1) {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.trim().eq_ignore_ascii_case(name) {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// Whether a `Host` header names the local viewer: `127.0.0.1`, `localhost`, or
/// `::1`, each optionally with a port (IPv6 bracketed).
fn host_allowed(host: &str) -> bool {
    let host = host.trim();
    let hostname = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.split(':').next().unwrap_or("")
    };
    matches!(hostname, "127.0.0.1" | "localhost" | "::1")
}

fn split_target(target: &str) -> (String, HashMap<String, String>) {
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };
    let mut params = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = match pair.split_once('=') {
            Some((key, value)) => (key, value),
            None => (pair, ""),
        };
        params.insert(percent_decode(key), percent_decode(value));
    }
    (path.to_string(), params)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                match (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                    (Some(hi), Some(lo)) => {
                        out.push(hi * 16 + lo);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn respond_json(stream: &mut TcpStream, result: Result<Value, String>) {
    match result {
        Ok(value) => match serde_json::to_vec(&value) {
            Ok(body) => respond(stream, "200 OK", "application/json", &body),
            Err(err) => respond(
                stream,
                "500 Internal Server Error",
                "application/json",
                json!({ "error": err.to_string() }).to_string().as_bytes(),
            ),
        },
        Err(err) => respond(
            stream,
            "400 Bad Request",
            "application/json",
            json!({ "error": err }).to_string().as_bytes(),
        ),
    }
}

fn respond_content(stream: &mut TcpStream, state: &State, query: &HashMap<String, String>) {
    let trunk = query.get("trunk").map(String::as_str);
    let digest = query.get("digest").cloned().unwrap_or_default();
    match api_content(state, trunk, &digest) {
        Ok((content_type, body)) => respond(stream, "200 OK", &content_type, &body),
        Err(err) => respond(
            stream,
            "404 Not Found",
            "application/json",
            json!({ "error": err }).to_string().as_bytes(),
        ),
    }
}

// --------------------------------------------------------------------- API

/// The parsed `/api/graph` query parameters, with validation. `seq` falls back
/// to the server's `--seq` when the query omits it.
struct GraphParams {
    seq: Option<u64>,
    full: bool,
    scope: String,
    focus: Option<String>,
    hops: u64,
}

fn graph_params(
    query: &HashMap<String, String>,
    default_seq: Option<u64>,
) -> Result<GraphParams, String> {
    let full = query.get("full").map(|v| v != "0").unwrap_or(true);
    let scope = query
        .get("scope")
        .map(String::as_str)
        .unwrap_or("all")
        .to_string();
    if !matches!(scope.as_str(), "all" | "topics") {
        return Err(format!("unknown scope {scope:?} (all or topics)"));
    }
    let focus = query.get("focus").cloned();
    let hops = match query.get("hops") {
        Some(_) if focus.is_none() => return Err("hops requires focus".to_string()),
        Some(raw) => raw
            .parse::<u64>()
            .map_err(|_| format!("invalid hops {raw:?}"))?,
        None => 1,
    };
    let seq = match query.get("seq") {
        Some(raw) => Some(
            raw.parse::<u64>()
                .map_err(|_| format!("invalid seq {raw:?}"))?,
        ),
        None => default_seq,
    };
    Ok(GraphParams {
        seq,
        full,
        scope,
        focus,
        hops,
    })
}

fn api_trunks(state: &State) -> Result<Value, String> {
    let mut trunks = Vec::new();
    if let Some(root) = &state.root {
        let mut contract = open_store(root)?;
        let folded = contract.fold(None);
        let seq = folded.seq;
        let policy = contract.policy().to_string();
        trunks.push(json!({
            "name": "root",
            "seq": seq,
            "policy": policy,
            "counts": store_counts(&folded),
            "purpose": purpose_of(&contract),
            "current": true,
        }));
        return Ok(json!({ "trunks": trunks }));
    }

    let registry = TrunkRegistry::load(None).map_err(|e| e.to_string())?;
    for (name, path) in &registry.trunks {
        let current = registry.current.as_deref() == Some(name.as_str());
        let row = match open_store(path) {
            Ok(mut contract) => {
                let folded = contract.fold(None);
                let seq = folded.seq;
                let policy = contract.policy().to_string();
                json!({
                    "name": name,
                    "seq": seq,
                    "policy": policy,
                    "counts": store_counts(&folded),
                    "purpose": purpose_of(&contract),
                    "current": current,
                })
            }
            Err(err) => json!({
                "name": name,
                "error": err,
                "current": current,
            }),
        };
        trunks.push(row);
    }
    Ok(json!({ "trunks": trunks }))
}

fn api_graph(
    state: &State,
    trunk: Option<&str>,
    seq: Option<u64>,
    full: bool,
    scope: &str,
    focus: Option<String>,
    hops: u64,
) -> Result<Value, String> {
    let (name, path) = resolve_store(state, trunk)?;
    let mut contract = open_store(&path)?;
    let policy = contract.policy().to_string();
    let graph = match scope {
        "all" => contract.knowledge_graph(seq, full),
        "topics" => contract.topic_graph(seq, full),
        other => return Err(format!("unknown scope {other:?} (all or topics)")),
    };
    let graph = match focus {
        Some(focus) => match local_graph(&graph, &focus, hops) {
            Some(local) => local,
            None => return Err(format!("unknown focus {focus:?} — not a node of this graph")),
        },
        None => graph,
    };
    Ok(json!({
        "trunk": name,
        "policy": policy,
        "graph": graph,
    }))
}

fn api_content(
    state: &State,
    trunk: Option<&str>,
    digest: &str,
) -> Result<(String, Vec<u8>), String> {
    if digest.is_empty() {
        return Err("missing digest".to_string());
    }
    let (_name, path) = resolve_store(state, trunk)?;
    let contract = open_store(&path)?;
    match contract.resolve(digest) {
        Some(bytes) => {
            let content_type = if std::str::from_utf8(&bytes).is_ok() {
                "text/plain; charset=utf-8"
            } else {
                "application/octet-stream"
            };
            Ok((content_type.to_string(), bytes))
        }
        None => Err(format!("no blob {digest} in the CAS")),
    }
}

/// The first paragraph under the `## Purpose` heading of a Trunk's `_root`
/// schema, on one line (best-effort; empty when absent).
fn purpose_of(contract: &Contract) -> String {
    let Ok(Some(filing)) = contract.store_schema() else {
        return String::new();
    };
    let Some(bytes) = contract.resolve(&filing.head) else {
        return String::new();
    };
    extract_purpose(&String::from_utf8_lossy(&bytes))
}

fn extract_purpose(text: &str) -> String {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim_start().to_lowercase().starts_with("## purpose") {
            let mut paragraph: Vec<&str> = Vec::new();
            let mut started = false;
            for line in lines {
                let trimmed = line.trim();
                if trimmed.starts_with('#') {
                    break;
                }
                if trimmed.is_empty() {
                    if started {
                        break;
                    }
                    continue;
                }
                started = true;
                paragraph.push(trimmed);
            }
            return paragraph
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_splits_and_decodes() {
        let (path, query) = split_target("/api/graph?trunk=test-demo&full=0&q=hello+world%21");
        assert_eq!(path, "/api/graph");
        assert_eq!(query.get("trunk").map(String::as_str), Some("test-demo"));
        assert_eq!(query.get("full").map(String::as_str), Some("0"));
        assert_eq!(query.get("q").map(String::as_str), Some("hello world!"));
    }

    #[test]
    fn target_without_query() {
        let (path, query) = split_target("/app.js");
        assert_eq!(path, "/app.js");
        assert!(query.is_empty());
    }

    #[test]
    fn percent_decode_handles_malformed() {
        assert_eq!(percent_decode("a%2Fb"), "a/b");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%ZZ"), "%ZZ");
    }

    #[test]
    fn purpose_is_the_first_paragraph() {
        let text = "# root\n\n## Purpose\n\nA place to   keep\nnotes.\n\n## Shape\nmore\n";
        assert_eq!(extract_purpose(text), "A place to keep notes.");
        assert_eq!(extract_purpose("no heading here"), "");
    }

    #[test]
    fn graph_params_defaults_and_validation() {
        let empty = HashMap::new();
        let p = graph_params(&empty, None).unwrap();
        assert_eq!(p.seq, None);
        assert!(p.full);
        assert_eq!(p.scope, "all");
        assert_eq!(p.focus, None);
        assert_eq!(p.hops, 1);

        let p = graph_params(&empty, Some(7)).unwrap();
        assert_eq!(p.seq, Some(7), "seq falls back to the server default");

        let mut q = HashMap::new();
        q.insert("full".into(), "0".into());
        q.insert("scope".into(), "topics".into());
        q.insert("focus".into(), "topic:x".into());
        q.insert("hops".into(), "2".into());
        q.insert("seq".into(), "9".into());
        let p = graph_params(&q, None).unwrap();
        assert!(!p.full);
        assert_eq!(p.scope, "topics");
        assert_eq!(p.focus, Some("topic:x".into()));
        assert_eq!(p.hops, 2);
        assert_eq!(p.seq, Some(9));

        let mut bad_scope = HashMap::new();
        bad_scope.insert("scope".into(), "everything".into());
        assert!(graph_params(&bad_scope, None).is_err());

        let mut hops_only = HashMap::new();
        hops_only.insert("hops".into(), "2".into());
        assert!(graph_params(&hops_only, None).is_err(), "hops requires focus");

        let mut bad_hops = HashMap::new();
        bad_hops.insert("focus".into(), "topic:x".into());
        bad_hops.insert("hops".into(), "lots".into());
        assert!(graph_params(&bad_hops, None).is_err());
    }
}
