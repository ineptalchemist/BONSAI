# bonsai-mcp

A stdio [Model Context Protocol](https://modelcontextprotocol.io) server over the
bonsai `Contract` facade — the agent-facing write/read surface that replaces
Basic Memory's MCP (decision D100, step 2 of the retirement order).

It imports the facade in-process (Rust, [`rmcp`](https://crates.io/crates/rmcp)
pinned `=3.11.0`); there is no subprocess or per-call store reload.

## Build & install

```sh
cargo build --release -p bonsai-mcp
install -m 0755 target/release/bonsai-mcp ~/.local/bin/bonsai-mcp
```

## Run

The host launches it over stdio; stdout is the protocol channel. Environment:

| Var | Default | Purpose |
|---|---|---|
| `BONSAI_AUTHOR` | `agent` | Author stamped on writes (never a tool arg). |
| `BONSAI_TRUNK` | registry `current` | Default Trunk when a tool omits `trunk`. |
| `XDG_CONFIG_HOME` | `~/.config` | Where `bonsai/trunks.json` lives. |

Register it in `~/.config/opencode/opencode.jsonc`:

```jsonc
"mcp": {
  "servers": {
    "bonsai": {
      "type": "local",
      "command": ["/home/oca/.local/bin/bonsai-mcp"],
      "codemode": false,
      "environment": { "BONSAI_AUTHOR": "agent", "BONSAI_TRUNK": "agents" }
    }
  }
}
```

## Tools

**Read**
- `search` — deterministic tokenized filter; `trunk:"all"` searches every Trunk (hits tagged).
  Each hit carries `current` (artifact/belief only); pass `current: true|false` to keep only
  live heads or only superseded versions.
- `recall` — BM25F candidates (never authoritative); cross-Trunk scores are per-corpus.
- `fold` — current projection; compact summary by default, `full` for the whole fold. The
  compact summary carries a `schema` pointer (head digest) per topic that has one.
- `show` — CAS bytes by digest, source URI, or unique digest prefix (64 KiB cap; `max_bytes`,
  `offset`/`length` for a span). The resolved digest is echoed back.
- `view` — resolve a reference (digest, URI, claim id, topic) to its fold entry. Topics
  include their filed `members` (artifacts, beliefs, facts, unresolved) resolved to current
  heads.
- `schema` — the schema that governs a scope (a topic, a Trunk, or a group of topics) and
  tells an agent how best to conceive of and interact with it. The store `_root` schema by
  default, or a topic (or a group's umbrella topic) when `topic` is given; falls back to the
  nearest ancestor's schema (flagged `own:false` with its `scope`) when the topic has none of
  its own. Returns the text, head, and `missing`/`ambiguous` states. With `trunk:"all"`, lists
  every Trunk's `_root` head and Purpose line.
- `check` — the schema-convention audit (read-only, model-free): store-wide by default, or
  `topic` to scope to one topic. Findings carry `code`/`severity`/`subject`/`message`.
- `orient` — one-call session opener: `{ trunk: {policy, topics}, schema, check }`. With
  `trunk:"all"`, a per-Trunk `{policy, purpose}` orientation list.
- `verify` — chain/content health for one Trunk; `cross_trunk: true` also checks each
  cited foreign Trunk read-only (chain, blobs, cited spans) and adds a `cross_trunk`
  report (`{trunks: {<name>: "resolved" | {dangling} | {cited_verify_failed}}, ok}`).
- `links`, `stale_evidence`, `view` — foreign citations resolve read-only in their cited
  Trunk (status/excerpt or placeholder), never through the citing Trunk's CAS.
- `queue` — pending agent proposals (read-only).

**Write** (server-stamped author, gate-mediated)
- `topic`, `arrive` (auto-supersedes a prior live artifact with the same
  `source_uri`), `believe`, `fact`, `file` (membership), `cite` (evidence link),
  `edge`, `withdraw`.
- `cite` accepts `target_trunk` (cite evidence in another registered Trunk; `target`
  may be a digest or exact source URI resolved to that Trunk's current head) and
  `allow_sensitive`; `fact` `cites` accept `[TRUNK:]HASH[:OFFSET[:LENGTH]]` and
  `allow_sensitive`. Foreign targets must resolve (current, readable span) and are
  refused when marked sensitive unless `allow_sensitive: true` — which an `agent`
  author may never pass. Same-store targets canonicalize to local pointers. `preflight`
  runs the same preparation, so it reports the identical verdict without appending.

A gate refusal is a successful tool result (`accepted:false`, reason, proposal
hash), not a protocol error.

## Tests

```sh
cargo test -p bonsai-mcp
```

`tests/stdio.rs` spawns the binary against an isolated temp Trunk (via
`XDG_CONFIG_HOME`) and drives the JSON-RPC surface end to end.
