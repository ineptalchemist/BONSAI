# bonsai — working on the codebase

Append-only knowledge store. Rust workspace under `rust/`; no models on the read
path (`view = fold(log)`). Corrections are new events, never edits in place.

## Layering (compile-enforced, one-way)

```
bonsai-substrate <- bonsai-projection <- bonsai-retrieval <- bonsai
                                                             <- bonsai-mcp
                                                             <- bonsai-watch
                                                             <- bonsai-viewer
```

| crate | owns |
| --- | --- |
| `bonsai-substrate` | CAS, hash-chained log, write gate, authority, Trunks |
| `bonsai-projection` | `fold(log)`, schema, `check`, graph, forks |
| `bonsai-retrieval` | tokenizer, `search`, `recall` (BM25F) |
| `bonsai` | facade (the only public import) + CLI |
| `bonsai-mcp` | MCP server over the facade — depends only on `bonsai`, never the layers below it directly |
| `bonsai-watch` | event-driven note-mirror watcher |
| `bonsai-viewer` | read-only web UI; assets embedded via `include_str!` |

A crate may depend only on crates *below* it. Never the reverse.

## The loop

```sh
cd rust
cargo build --release
cargo test              # incl. the conformance vectors replayed from conformance/
cargo clippy --all-targets
```

`cargo fmt` before commit. The flake wraps the same loop: `nix flake check`
runs the test suite and clippy (clippy reports but does not fail — `-D warnings`
is not this codebase's convention yet).

## Rules

- `rust/conformance/goldens/` are replay fixtures. Never "fix" a failing test by
  editing a golden — change the code, or change the *scenario* with intent.
- `opencode/` (the TUI plugin) and `docs/agent-guide.md` are outside the
  `rust/` workspace; the plugin has its own `node check.ts`.
- The store is append-only: refuse a request before mutating, and record
  refusals as `rejected-claim` events rather than silently dropping them.
- Version is `0.0.0` (`[workspace.package]`); bump it and `Cargo.lock` together.
- The `flake.nix` is read from the *tracked* tree: `git add -A` new files before
  `nix build`/`nix flake check`, or they are silently absent.
