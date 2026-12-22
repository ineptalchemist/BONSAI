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
//!       ?source_trunk=<name>   read the blob from the cited Trunk's CAS only
//!   GET /api/external?trunk=<viewing>&source=<cited>&digest=<hex>
//!       resolve a foreign Trunk target read-only (status, excerpt, metadata)

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bonsai::cross::{CrossResolver, ResolveContext};
use bonsai::{is_digest, local_graph, store_counts, valid_name, Contract, Span, TrunkRegistry};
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
    /// Optional registry override (tests): production loads the default
    /// registry on demand, and `--root` mode has no registry at all.
    registry: Option<TrunkRegistry>,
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
        registry: None,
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
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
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
    let loaded;
    let registry: &TrunkRegistry = match &state.registry {
        Some(registry) => registry,
        None => {
            loaded = TrunkRegistry::load(None).map_err(|e| e.to_string())?;
            &loaded
        }
    };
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
                    trunk_names(registry).join(", ")
                ));
            }
        }
    };
    // `get_resolved` follows aliases; the returned name stays the request's.
    match registry.get_resolved(&name) {
        Some(path) => Ok((name, path.clone())),
        None => {
            let canonical = registry.resolve_name(&name);
            if canonical != name {
                Err(format!(
                    "unknown trunk {name:?} (alias -> {canonical:?}; available: {})",
                    trunk_names(registry).join(", ")
                ))
            } else {
                Err(format!(
                    "unknown trunk {name:?} (available: {})",
                    trunk_names(registry).join(", ")
                ))
            }
        }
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
        return Err(format!(
            "no log.db in {} — not a bonsai store",
            path.display()
        ));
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
        respond(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"only GET is supported",
        );
        return;
    }

    let (path, query) = split_target(target);
    match path.as_str() {
        "/" | "/index.html" => respond(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            assets::INDEX_HTML.as_bytes(),
        ),
        "/app.js" => respond(
            &mut stream,
            "200 OK",
            "application/javascript; charset=utf-8",
            assets::APP_JS.as_bytes(),
        ),
        "/dagre.min.js" => respond(
            &mut stream,
            "200 OK",
            "application/javascript; charset=utf-8",
            assets::DAGRE_JS.as_bytes(),
        ),
        "/app.css" => respond(
            &mut stream,
            "200 OK",
            "text/css; charset=utf-8",
            assets::APP_CSS.as_bytes(),
        ),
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
        "/api/external" => respond_json(&mut stream, api_external(state, &query)),
        _ => respond(
            &mut stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            b"not found",
        ),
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
    let source_trunk = query.get("source_trunk").map(String::as_str);
    match api_content(state, trunk, &digest, source_trunk) {
        Ok((content_type, body)) => respond(stream, "200 OK", &content_type, &body),
        Err(err) => respond(
            stream,
            err.status(),
            "application/json",
            json!({ "error": err.message() }).to_string().as_bytes(),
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
            None => {
                return Err(format!(
                    "unknown focus {focus:?} — not a node of this graph"
                ))
            }
        },
        None => graph,
    };
    Ok(json!({
        "trunk": name,
        "policy": policy,
        "graph": graph,
    }))
}

/// Why a content request failed, with the HTTP status the router reports.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ContentError {
    BadRequest(String),
    NotFound(String),
}

impl ContentError {
    fn status(&self) -> &'static str {
        match self {
            ContentError::BadRequest(_) => "400 Bad Request",
            ContentError::NotFound(_) => "404 Not Found",
        }
    }

    fn message(&self) -> &str {
        match self {
            ContentError::BadRequest(message) | ContentError::NotFound(message) => message,
        }
    }
}

fn api_content(
    state: &State,
    trunk: Option<&str>,
    digest: &str,
    source_trunk: Option<&str>,
) -> Result<(String, Vec<u8>), ContentError> {
    if digest.is_empty() {
        return Err(ContentError::NotFound("missing digest".to_string()));
    }
    if let Some(source) = source_trunk {
        if state.root.is_some() {
            return Err(ContentError::BadRequest(
                "cross-Trunk content needs the Trunk registry (viewer started with --root)"
                    .to_string(),
            ));
        }
        let loaded;
        let registry: &TrunkRegistry = match &state.registry {
            Some(registry) => registry,
            None => {
                loaded =
                    TrunkRegistry::load(None).map_err(|e| ContentError::NotFound(e.to_string()))?;
                &loaded
            }
        };
        return content_from_registry(registry, digest, source);
    }
    let (_name, path) = resolve_store(state, trunk).map_err(ContentError::NotFound)?;
    let contract = open_store(&path).map_err(ContentError::NotFound)?;
    blob_from_contract(&contract, digest, None)
}

/// Read a blob from a cited Trunk's CAS only (registry name lookup, read-only
/// open, never a fallback to the viewing Trunk and never a store creation).
fn content_from_registry(
    registry: &TrunkRegistry,
    digest: &str,
    source: &str,
) -> Result<(String, Vec<u8>), ContentError> {
    if !valid_name(source) {
        return Err(ContentError::BadRequest(format!(
            "invalid source Trunk name {source:?}"
        )));
    }
    let path = match registry.get_resolved(source) {
        Some(path) => path,
        None => {
            let canonical = registry.resolve_name(source);
            let alias = if canonical != source {
                format!("alias -> {canonical:?}; ")
            } else {
                String::new()
            };
            return Err(ContentError::BadRequest(format!(
                "unknown trunk {source:?} ({alias}available: {})",
                trunk_names(registry).join(", ")
            )));
        }
    };
    let contract = open_store(path).map_err(ContentError::NotFound)?;
    blob_from_contract(&contract, digest, Some(source))
}

fn blob_from_contract(
    contract: &Contract,
    digest: &str,
    source: Option<&str>,
) -> Result<(String, Vec<u8>), ContentError> {
    match contract.resolve(digest) {
        Some(bytes) => {
            let content_type = if std::str::from_utf8(&bytes).is_ok() {
                "text/plain; charset=utf-8"
            } else {
                "application/octet-stream"
            };
            Ok((content_type.to_string(), bytes))
        }
        None => {
            let where_ = match source {
                Some(name) => format!(" in Trunk {name:?}"),
                None => String::new(),
            };
            Err(ContentError::NotFound(format!(
                "no blob {digest}{where_} in the CAS"
            )))
        }
    }
}

/// Validate the `/api/external` target parameters. A syntactically valid but
/// unregistered Trunk is a 200 `dangling` result, not a 400.
fn validate_external_target(source: &str, digest: &str) -> Result<(), String> {
    if source.is_empty() {
        return Err("missing source".to_string());
    }
    if !valid_name(source) {
        return Err(format!("invalid source Trunk name {source:?}"));
    }
    if digest.is_empty() {
        return Err("missing digest".to_string());
    }
    if !is_digest(digest) {
        return Err(format!(
            "invalid digest {digest:?} (expected 64-hex sha256)"
        ));
    }
    Ok(())
}

fn api_external(state: &State, query: &HashMap<String, String>) -> Result<Value, String> {
    let source = query.get("source").map(String::as_str).unwrap_or("");
    let digest = query.get("digest").map(String::as_str).unwrap_or("");
    validate_external_target(source, digest)?;
    if state.root.is_some() {
        return Ok(json!({
            "trunk": source,
            "digest": digest,
            "status": "dangling",
            "dangling": "trunk-unregistered",
            "detail": "external Trunks are unavailable in --root mode (no Trunk registry)",
        }));
    }
    let resolver = match &state.registry {
        Some(registry) => CrossResolver::from_registry(registry.clone()),
        None => CrossResolver::load_best_effort(),
    };
    external_json(&resolver, source, digest)
}

/// Resolve one foreign target read-only through the facade resolver. The span
/// covers the whole cited blob so a readable target gets an excerpt; a missing
/// blob simply yields `target-dead`/`dangling` from the resolver.
fn external_json(resolver: &CrossResolver, source: &str, digest: &str) -> Result<Value, String> {
    validate_external_target(source, digest)?;
    let length = resolver
        .blob_size(source, digest)
        .ok()
        .flatten()
        .unwrap_or(0);
    let span =
        Span::foreign(digest.to_string(), 0, length, source.to_string()).map_err(str::to_string)?;
    // `contradicts` accepts both artifacts and beliefs, which is what a
    // foreign target node may point at regardless of the originating link.
    let res = resolver.resolve(&span, ResolveContext::contradicts());
    let mut value = json!({
        "trunk": source,
        "digest": digest,
        "status": res.status.as_str(),
    });
    if res.is_withdrawn() {
        value["withdrawn"] = json!(true);
    }
    if res.status == bonsai::cross::CrossStatus::Dangling {
        value["dangling"] = json!(res
            .dangling
            .map(|reason| reason.as_str())
            .unwrap_or("access-denied"));
    }
    if let Some(detail) = &res.detail {
        value["detail"] = json!(detail);
    }
    if let Some(uri) = &res.target_uri {
        value["target_uri"] = json!(uri);
    }
    if !res.current_heads.is_empty() {
        value["current_heads"] = json!(res.current_heads);
    }
    if let Some(excerpt) = &res.excerpt {
        value["excerpt"] = json!(excerpt);
    }
    if let Some(level) = &res.sensitivity {
        value["sensitivity"] = json!({ "level": level });
    }
    Ok(value)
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
    fn index_loads_the_layout_library_before_the_app() {
        let html = assets::INDEX_HTML;
        let dagre = html
            .find("/dagre.min.js")
            .expect("index references the vendored dagre bundle");
        let app = html.find("/app.js").expect("index references app.js");
        assert!(dagre < app, "dagre must define window.dagre before app.js");
        assert!(assets::DAGRE_JS.contains("dagre"));
    }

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
    fn viewer_shell_opens_fitted_topic_dag_with_fit_control() {
        assert!(assets::INDEX_HTML.contains("id=\"fit\""));
        assert!(assets::APP_JS.contains("getElementById('fit')"));
        assert!(assets::APP_JS.contains("fitBtn.addEventListener('click', fitView)"));
        assert!(assets::APP_JS.contains("loadGraph('topics', null)"));
        assert!(assets::APP_JS.contains("function fitView()"));
    }

    #[test]
    fn shell_has_a_trunk_rail_with_number_key_switching() {
        assert!(assets::INDEX_HTML.contains("id=\"trunk-rail\""));
        assert!(assets::INDEX_HTML.contains("id=\"rail-list\""));
        assert!(assets::APP_JS.contains("function renderRail"));
        assert!(assets::APP_JS.contains("function switchTrunk"));
        assert!(assets::APP_JS.contains("window.addEventListener('keydown', onKeyDown)"));
        assert!(assets::APP_JS.contains("state.trunks[index].name"));
        assert!(assets::APP_CSS.contains("#trunk-rail"));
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
        assert!(
            graph_params(&hops_only, None).is_err(),
            "hops requires focus"
        );

        let mut bad_hops = HashMap::new();
        bad_hops.insert("focus".into(), "topic:x".into());
        bad_hops.insert("hops".into(), "lots".into());
        assert!(graph_params(&bad_hops, None).is_err());
    }

    #[test]
    fn graph_nodes_and_edges_share_one_visual_language() {
        let html = assets::INDEX_HTML;
        let js = assets::APP_JS;
        let css = assets::APP_CSS;

        // Obsidian-style dot-and-label nodes: topics are hollow rings and items
        // are small solid dots, so the two tiers differ by shape, not just color.
        assert!(js.contains("'node-shape ' + (isTopic ? 'ring' : 'dot')"));
        assert!(js.contains("if (!isTopic) shape.setAttribute('fill', nodeColor(node));"));
        assert!(css.contains(".node.topic .ring"));
        assert!(css.contains(".node .dot"));
        assert!(html.contains("id=\"nodes\""));

        // Subtopics are solid; see-also is a thinner, muted dashed line so it
        // reads as secondary; no edge carries an arrowhead.
        assert!(js.contains("subtopic:    { color: '#6d747f', width: 1.6, dash: null }"));
        assert!(js.contains("see_also:    { color: '#4f5661', width: 1.0, dash: '4 4' }"));
        assert!(!js.contains("arrow:"));
        assert!(
            !js.contains("marker"),
            "edges must be drawn without arrowheads"
        );
        assert!(!js.contains("buildDefs"));
        assert!(!html.contains("id=\"defs\""));
    }

    #[test]
    fn topic_detail_graph_carries_member_detail_and_content() {
        let dir = std::env::temp_dir().join(format!(
            "bonsai-viewer-detail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut contract = Contract::open(&dir);
        let text = "Field note body for the detail view.";
        let digest = contract.put(text.as_bytes());
        let membership = serde_json::to_string(&json!(["demo", digest])).unwrap();
        for event in [
            json!({
                "type": "artifact-arrived",
                "payload": {
                    "sha256": digest,
                    "source_uri": "vault/note.md",
                    "kind": "note",
                },
            }),
            json!({
                "type": "topic-create",
                "payload": {"id": "demo", "name": "Demo"},
            }),
            json!({
                "type": "fact-added",
                "payload": {
                    "claim": membership,
                    "kind": "membership",
                    "value": digest,
                },
            }),
        ] {
            assert!(matches!(
                contract.append(&event, "human"),
                bonsai::AppendResult::Accept(_)
            ));
        }

        let state = State {
            root: Some(dir.clone()),
            trunk: None,
            seq: None,
            allow_remote: false,
            registry: None,
        };
        let response = api_graph(
            &state,
            None,
            None,
            true,
            "all",
            Some("topic:demo".into()),
            1,
        )
        .unwrap();
        let graph = &response["graph"];
        let nodes = graph["nodes"].as_array().expect("nodes");
        let artifact = nodes
            .iter()
            .find(|node| node["kind"] == "artifact")
            .expect("focused topic includes its artifact member");
        assert_eq!(artifact["digest"], digest);
        assert_eq!(artifact["excerpt"], text);
        assert!(graph["edges"].as_array().unwrap().iter().any(|edge| {
            edge["kind"] == "filed"
                && edge["source"] == "topic:demo"
                && edge["target"] == format!("artifact:{digest}")
        }));

        let (content_type, body) = api_content(&state, None, &digest, None).unwrap();
        assert!(content_type.starts_with("text/plain"));
        assert_eq!(body, text.as_bytes());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------ cross-Trunk viewer

    use std::path::Path;

    fn temp_base(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bonsai-viewer-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn registry_with(entries: &[(&str, &Path)]) -> TrunkRegistry {
        let mut registry = TrunkRegistry::default();
        for (name, path) in entries {
            registry.add((*name).to_string(), path.to_path_buf());
        }
        registry
    }

    fn accept_event(contract: &mut Contract, event: &Value, author: &str) -> String {
        match contract.append(event, author) {
            bonsai::AppendResult::Accept(accepted) => accepted.event.hash,
            bonsai::AppendResult::Reject(rejected) => panic!(
                "expected accept, got {:?}: {:?}",
                rejected.reason, rejected.detail
            ),
        }
    }

    fn arrive(
        contract: &mut Contract,
        text: &str,
        uri: Option<&str>,
        supersedes: Option<&str>,
    ) -> String {
        let digest = contract.put(text.as_bytes());
        let mut payload = json!({"sha256": digest, "size": text.len()});
        if let Some(uri) = uri {
            payload["source_uri"] = json!(uri);
        }
        if let Some(supersedes) = supersedes {
            payload["supersedes"] = json!(supersedes);
        }
        accept_event(
            contract,
            &json!({"type": "artifact-arrived", "payload": payload}),
            "human",
        );
        digest
    }

    fn add_belief(contract: &mut Contract, text: &str) -> String {
        let digest = contract.put(text.as_bytes());
        accept_event(
            contract,
            &json!({"type": "belief-added", "payload": {"sha256": digest}}),
            "human",
        );
        digest
    }

    fn mark_sensitive(contract: &mut Contract, digest: &str, level: Option<&str>) {
        let mut payload = json!({"target": digest});
        if let Some(level) = level {
            payload["level"] = json!(level);
        }
        accept_event(
            contract,
            &json!({"type": "sensitivity-mark", "payload": payload}),
            "root",
        );
    }

    fn tree_snapshot(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
            let mut entries: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap())
                .collect();
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let path = entry.path();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                    out.push((rel, None));
                    walk(root, &path, out);
                } else {
                    out.push((rel, Some(std::fs::read(&path).unwrap())));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out
    }

    fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn root_state(root: PathBuf) -> State {
        State {
            root: Some(root),
            trunk: None,
            seq: None,
            allow_remote: false,
            registry: None,
        }
    }

    #[test]
    fn api_external_reports_status_excerpt_and_dangling_reasons() {
        let base = temp_base("external");
        let other = base.join("other");
        let mut other_c = Contract::open(&other);
        let live = arrive(
            &mut other_c,
            "alpha beta gamma delta",
            Some("vault/doc.md"),
            None,
        );
        let old = arrive(&mut other_c, "old version body", Some("vault/old.md"), None);
        let new = arrive(
            &mut other_c,
            "new version body",
            Some("vault/old.md"),
            Some(&old),
        );
        let marked = arrive(&mut other_c, "secret body text", None, None);
        mark_sensitive(&mut other_c, &marked, Some("secret"));
        let unlevelled = arrive(&mut other_c, "unlevelled secret", None, None);
        mark_sensitive(&mut other_c, &unlevelled, None);
        let belief = add_belief(&mut other_c, "cited belief body");
        let withdrawn = arrive(&mut other_c, "withdrawn body text", None, None);
        let withdrawn_event = other_c
            .log()
            .events()
            .into_iter()
            .find(|event| {
                event.payload.get("sha256").and_then(Value::as_str) == Some(withdrawn.as_str())
            })
            .unwrap()
            .hash;
        accept_event(
            &mut other_c,
            &json!({"type": "withdraw", "payload": {"target": withdrawn_event, "reason": "replaced"}}),
            "human",
        );
        drop(other_c);

        let missing = base.join("missing-store");
        let corrupt = base.join("corrupt");
        std::fs::create_dir_all(&corrupt).unwrap();
        let mut corrupt_db = b"SQLite format 3\0".to_vec();
        corrupt_db.extend_from_slice(b"garbage body that is not a sqlite database page");
        std::fs::write(corrupt.join("log.db"), corrupt_db).unwrap();

        let registry = registry_with(&[
            ("other", &other),
            ("missing", &missing),
            ("corrupt", &corrupt),
        ]);
        let state = State {
            root: None,
            trunk: Some("other".into()),
            seq: None,
            allow_remote: false,
            registry: Some(registry),
        };
        let call = |source: &str, digest: &str| {
            api_external(
                &state,
                &query(&[("trunk", "other"), ("source", source), ("digest", digest)]),
            )
        };

        let resolved = call("other", &live).unwrap();
        assert_eq!(resolved["status"], "resolved");
        assert_eq!(resolved["trunk"], "other");
        assert_eq!(resolved["digest"], live);
        assert_eq!(resolved["target_uri"], "vault/doc.md");
        assert!(resolved["excerpt"]
            .as_str()
            .unwrap()
            .contains("alpha beta gamma delta"));
        assert!(resolved.get("dangling").is_none());

        // A belief target resolves too (the viewer does not know the
        // originating relation, so artifacts and beliefs are both accepted).
        let resolved_belief = call("other", &belief).unwrap();
        assert_eq!(resolved_belief["status"], "resolved");

        let drifted = call("other", &old).unwrap();
        assert_eq!(drifted["status"], "drifted-stale");
        assert_eq!(drifted["current_heads"], json!([new]));
        assert!(drifted["detail"].as_str().unwrap().contains("superseded"));
        assert!(drifted.get("withdrawn").is_none(), "{drifted}");
        assert!(drifted["excerpt"]
            .as_str()
            .unwrap()
            .contains("old version body"));

        // Existing resolver semantics: a withdrawn target that was once
        // arrived is drifted-stale with a "withdrawn" detail, while a digest
        // never present in the cited fold is target-dead.
        let withdrawn_res = call("other", &withdrawn).unwrap();
        assert_eq!(withdrawn_res["status"], "drifted-stale");
        assert_eq!(withdrawn_res["withdrawn"], true);
        assert!(
            withdrawn_res.get("current_heads").is_none(),
            "{withdrawn_res}"
        );
        assert!(withdrawn_res["detail"]
            .as_str()
            .unwrap()
            .contains("withdrawn"));
        assert!(resolved.get("withdrawn").is_none(), "{resolved}");
        let dead = call("other", &"a".repeat(64)).unwrap();
        assert_eq!(dead["status"], "target-dead");
        assert!(dead["detail"].as_str().unwrap().contains("not a live"));

        let secret = call("other", &marked).unwrap();
        assert_eq!(secret["status"], "resolved");
        assert_eq!(secret["sensitivity"]["level"], "secret");
        let plain_mark = call("other", &unlevelled).unwrap();
        assert!(plain_mark["sensitivity"].is_object());
        assert!(plain_mark["sensitivity"]["level"].is_null());

        let unregistered = call("ghost", &live).unwrap();
        assert_eq!(unregistered["status"], "dangling");
        assert_eq!(unregistered["dangling"], "trunk-unregistered");

        let missing_res = call("missing", &live).unwrap();
        assert_eq!(missing_res["status"], "dangling");
        assert_eq!(missing_res["dangling"], "store-missing");
        assert!(!missing.exists(), "viewer must not create a missing store");

        let corrupt_res = call("corrupt", &live).unwrap();
        assert_eq!(corrupt_res["status"], "dangling");
        assert_eq!(corrupt_res["dangling"], "access-denied");

        assert!(call("other", "not-a-digest").is_err());
        assert!(call("../other", &live).is_err());
        assert!(api_external(&state, &query(&[("trunk", "other"), ("source", "other")])).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn api_content_reads_cited_trunk_without_fallback_or_mutation() {
        let base = temp_base("content");
        let work = base.join("work");
        let other = base.join("other");
        let work_c = Contract::open(&work);
        let local_text = "local work body";
        let local_digest = work_c.put(local_text.as_bytes());
        let other_c = Contract::open(&other);
        let foreign_text = "foreign cited body";
        let foreign_digest = other_c.put(foreign_text.as_bytes());
        drop(work_c);
        drop(other_c);

        let readonly = Contract::open_readonly(&work).unwrap();
        assert!(readonly.resolve(&foreign_digest).is_none());
        drop(readonly);

        let registry = registry_with(&[("work", &work), ("other", &other)]);
        let state = State {
            root: None,
            trunk: Some("work".into()),
            seq: None,
            allow_remote: false,
            registry: Some(registry),
        };
        let work_before = tree_snapshot(&work);
        let other_before = tree_snapshot(&other);

        let (content_type, body) =
            api_content(&state, Some("work"), &foreign_digest, Some("other")).unwrap();
        assert!(content_type.starts_with("text/plain"));
        assert_eq!(body, foreign_text.as_bytes());

        // Local content (no source_trunk) is unchanged.
        let (_, local_body) = api_content(&state, Some("work"), &local_digest, None).unwrap();
        assert_eq!(local_body, local_text.as_bytes());

        // A blob that exists only locally must not be served from the cited
        // Trunk's CAS, and a missing blob is a 404-style error.
        let err = api_content(&state, Some("work"), &local_digest, Some("other")).unwrap_err();
        assert_eq!(err.status(), "404 Not Found");
        assert!(err.message().contains("no blob"));

        let err = api_content(&state, Some("work"), &"b".repeat(64), Some("other")).unwrap_err();
        assert_eq!(err.status(), "404 Not Found");
        assert!(err.message().contains("no blob"));

        let err = api_content(&state, Some("work"), &foreign_digest, Some("ghost")).unwrap_err();
        assert_eq!(err.status(), "400 Bad Request");
        assert!(err.message().contains("unknown trunk"));

        let err = api_content(&state, Some("work"), &foreign_digest, Some("../other")).unwrap_err();
        assert_eq!(err.status(), "400 Bad Request");

        // --root mode has no registry, so cited content is refused.
        let root = root_state(work.clone());
        let err = api_content(&root, None, &foreign_digest, Some("other")).unwrap_err();
        assert_eq!(err.status(), "400 Bad Request");
        assert!(err.message().contains("--root"));

        assert_eq!(work_before, tree_snapshot(&work), "work store mutated");
        assert_eq!(other_before, tree_snapshot(&other), "cited store mutated");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn api_external_in_root_mode_is_dangling_without_registry_use() {
        let base = temp_base("root-external");
        let other = base.join("other");
        let mut other_c = Contract::open(&other);
        let live = arrive(&mut other_c, "alpha beta gamma", Some("vault/doc.md"), None);
        drop(other_c);
        let registry = registry_with(&[("other", &other)]);

        // Even when a registry override is present, --root mode ignores it.
        let state = State {
            root: Some(base.clone()),
            trunk: None,
            seq: None,
            allow_remote: false,
            registry: Some(registry),
        };
        let res = api_external(
            &state,
            &query(&[("trunk", "root"), ("source", "other"), ("digest", &live)]),
        )
        .unwrap();
        assert_eq!(res["status"], "dangling");
        assert_eq!(res["dangling"], "trunk-unregistered");
        assert!(res["detail"].as_str().unwrap().contains("--root"));

        // Param validation still applies in root mode.
        assert!(api_external(
            &state,
            &query(&[("trunk", "root"), ("source", "other"), ("digest", "nope")])
        )
        .is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn client_renders_external_nodes_from_the_cited_trunk() {
        let js = assets::APP_JS;
        assert!(js.contains("external: '#c084fc'"));
        assert!(js.contains("if (node.kind === 'external') return KIND_COLOR.external;"));
        assert!(
            js.contains("else if (node.kind === 'external') body = renderExternalDetail(node);")
        );
        assert!(js.contains("'/api/external?trunk='"));
        assert!(js.contains("'&source=' + encodeURIComponent(node.trunk)"));
        assert!(js.contains("function fetchContent(digest, sourceTrunk)"));
        assert!(js.contains(
            "if (sourceTrunk) url += '&source_trunk=' + encodeURIComponent(sourceTrunk);"
        ));
        assert!(js.contains("await fetchContent(node.digest, node.trunk);"));
        assert!(js.contains("data.status !== 'resolved' && data.status !== 'drifted-stale'"));
        assert!(js.contains("'marked (' + level + ')'"));
        assert!(js.contains("escapeHtml(data.detail)"));
        assert!(js.contains("meta.outerHTML = renderNodeMeta(node, data);"));
        assert!(js.contains(
            "const EXTERNAL_STATUSES = ['resolved', 'drifted-stale', 'target-dead', 'dangling'];"
        ));
        assert!(js.contains("function externalStatusClass(status)"));
        assert!(js.contains("externalStatusClass(data.status)"));
        assert!(!js.contains("'ext-status-' + data.status"));
        assert!(js.contains("Array.isArray(data.current_heads) && data.current_heads.length > 0"));
        // The external branch never falls back to a local-only fetch, and it
        // has a withdrawn placeholder that short-circuits content rendering.
        let ext_start = js
            .find("async function applyExternalDetail")
            .expect("applyExternalDetail in app.js");
        let ext_end = js[ext_start..]
            .find("\nfunction ")
            .map(|i| ext_start + i)
            .unwrap_or(js.len());
        let ext = &js[ext_start..ext_end];
        assert!(ext.contains("await fetchContent(node.digest, node.trunk);"));
        assert!(!ext.contains("fetchContent(node.digest)"));
        assert!(ext.contains("data.withdrawn"));
        assert!(ext.contains("(cross-Trunk target was withdrawn in "));
    }

    fn http_get(state: &Arc<State>, target: &str) -> (String, String) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::clone(state);
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle(stream, &state);
        });
        let mut client = std::net::TcpStream::connect(addr).unwrap();
        let request =
            format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        client.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        worker.join().unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (head.lines().next().unwrap().to_string(), body.to_string())
    }

    #[test]
    fn api_external_content_and_selection_follow_trunk_aliases() {
        let base = temp_base("alias");
        let other = base.join("other");
        let mut other_c = Contract::open(&other);
        let live = arrive(&mut other_c, "alias viewer body", Some("vault/a.md"), None);
        drop(other_c);

        let mut registry = registry_with(&[("other", &other)]);
        registry
            .aliases
            .insert("old".to_string(), "other".to_string());
        let state = State {
            root: None,
            trunk: Some("old".into()),
            seq: None,
            allow_remote: false,
            registry: Some(registry.clone()),
        };

        // /api/external?source=old resolves through the alias; `trunk` keeps
        // the requested name.
        let res = api_external(
            &state,
            &query(&[("trunk", "old"), ("source", "old"), ("digest", &live)]),
        )
        .unwrap();
        assert_eq!(res["status"], "resolved", "{res}");
        assert_eq!(res["trunk"], "old", "{res}");
        assert!(
            res["excerpt"]
                .as_str()
                .unwrap()
                .contains("alias viewer body"),
            "{res}"
        );

        // /api/content?source_trunk=old returns the target's bytes.
        let (content_type, body) = api_content(&state, Some("old"), &live, Some("old")).unwrap();
        assert!(content_type.starts_with("text/plain"));
        assert_eq!(body, b"alias viewer body");

        // Viewer `--trunk old` selection resolves to the target store.
        let (name, path) = resolve_store(&state, Some("old")).unwrap();
        assert_eq!(name, "old");
        assert_eq!(path, other);
        let (name, path) = resolve_store(&state, None).unwrap();
        assert_eq!(name, "old");
        assert_eq!(path, other);
        let (_, selected_body) = api_content(&state, None, &live, None).unwrap();
        assert_eq!(selected_body, b"alias viewer body");

        // Only real Trunks are listed; aliases are not Trunks.
        assert_eq!(trunk_names(&registry), vec!["other".to_string()]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn router_dispatches_external_and_cited_content() {
        let base = temp_base("router");
        let other = base.join("other");
        let mut other_c = Contract::open(&other);
        let live = arrive(&mut other_c, "router cited body", Some("vault/r.md"), None);
        drop(other_c);
        let registry = registry_with(&[("other", &other)]);
        let state = Arc::new(State {
            root: None,
            trunk: Some("other".into()),
            seq: None,
            allow_remote: false,
            registry: Some(registry),
        });

        let (status, body) = http_get(
            &state,
            &format!("/api/external?trunk=other&source=other&digest={live}"),
        );
        assert_eq!(status, "HTTP/1.1 200 OK");
        let json: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["status"], "resolved");
        assert!(json["excerpt"]
            .as_str()
            .unwrap()
            .contains("router cited body"));

        let (status, body) = http_get(
            &state,
            &format!("/api/content?trunk=other&digest={live}&source_trunk=other"),
        );
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(body, "router cited body");

        let (status, body) = http_get(
            &state,
            &format!("/api/content?trunk=other&digest={live}&source_trunk=ghost"),
        );
        assert_eq!(status, "HTTP/1.1 400 Bad Request");
        assert!(body.contains("unknown trunk"));

        let root = Arc::new(root_state(base.clone()));
        let (status, body) = http_get(
            &root,
            &format!("/api/external?trunk=root&source=other&digest={live}"),
        );
        assert_eq!(status, "HTTP/1.1 200 OK");
        let json: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["status"], "dangling");
        assert_eq!(json["dangling"], "trunk-unregistered");

        let (status, _) = http_get(
            &root,
            &format!("/api/content?trunk=root&digest={live}&source_trunk=other"),
        );
        assert_eq!(status, "HTTP/1.1 400 Bad Request");

        let _ = std::fs::remove_dir_all(&base);
    }
}
