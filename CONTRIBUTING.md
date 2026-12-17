# Contributing to bonsai

Thanks for contributing. bonsai is a local-first, append-only knowledge store:
the log, the hash chain, and `view = fold(log)` are load-bearing contracts, and
the test suite exists to pin them. This guide covers the development loop, the
commit and issue conventions, and where deeper documentation lives.

bonsai is licensed `MIT OR Apache-2.0`; by contributing you agree that your
changes are available under both licenses.

## Development loop

The Rust workspace lives under `rust/`. From `rust/`:

```sh
cargo build --release       # binary at rust/target/release/bonsai
cargo test                  # unit + integration + conformance + property tests
cargo clippy --all-targets  # new warnings fail CI (clippy runs with -D warnings)
cargo fmt --check           # rustfmt is required before a change lands
cargo deny check            # advisories, licenses, duplicate bans, crate sources
```

With Nix the same loop is `nix develop -c cargo test`, or `nix flake check -L`,
which runs the workspace test suite and clippy with `-D warnings`. The flake
reads the *tracked* tree, so newly added files must be tracked before
`nix build` / `nix flake check` sees them.

The minimum supported Rust version (MSRV) is 1.91.0 (`rust-version` in
`rust/Cargo.toml`); development is pinned to 1.95.0 in `rust-toolchain.toml` so
formatting does not drift. The layering is compile-enforced and one-way
(`substrate <- projection <- retrieval <- bonsai`); a crate may depend only on
crates below it. The conformance goldens in `rust/conformance/goldens/` are
frozen fixtures replayed by the tests — never edit a golden to make a red test
green; fix the code, or change the scenario with intent.

CI runs `nix flake check -L` plus `cargo fmt --check` and `cargo deny check` on
every push and pull request, so what passes locally is what CI checks.

## Changelog

`CHANGELOG.md` follows Keep a Changelog. Add user-visible changes to the
`[Unreleased]` section in the same commit as the change, using only the
standard groups that apply (`Added`, `Changed`, `Deprecated`, `Removed`,
`Fixed`, `Security`). Write entries for users, in the imperative, and say what
changed rather than which files were touched. See
[docs/releasing.md](docs/releasing.md) for the full process.

## Commits

Messages follow [Conventional Commits](https://www.conventionalcommits.org/):
`<type>(<scope>): imperative summary`, for example:

- `feat(viewer): show topic member detail with digests and excerpts`
- `fix(store): repair shared store permissions under setgid parents`
- `chore(deps): bump notify from 6.1.1 to 9.0.0 in /rust`
- `docs(testing): document the currency suite`

The repository uses [jj](https://jj-vcs.dev/): the working copy is itself a
change, so name it with `jj describe -m "..."` instead of creating
intermediate commits. A change lands through a pull request into `main`; only
a human pushes, moves bookmarks, or creates tags — agents never push.

## Issues

Issues follow a two-part format, which the issue templates reproduce:

- `## Why` — the problem or motivation, before any solution.
- `## What` — the proposed change or behavior.

Labels describe the work: `type/*` says what kind of change it is (`type/bug`,
`type/enhancement`, `type/design`, `type/chore`), `area/*` says which part of the
tree it touches, and `worker-ready` marks an issue that is fully specified and
safe for an agent to pick up. Security vulnerabilities are never filed as
public issues — see [SECURITY.md](SECURITY.md) for private reporting.

Design issues (`type/design`) close when a decision artifact is recorded in the
`proj-bonsai` Trunk, not when code lands. Design decisions live there and are
cited from code and docs, so check the Trunk before re-litigating a decision.

## Pull requests

Use the PR template: a summary, the verification commands you ran and their
results, and a `Closes #N` link to the issue (or issues) the PR resolves.
Titles follow the same Conventional Commits format as commit messages. Note in
the PR anything a reviewer should read beyond the diff — a doc that should be
updated, a golden or policy file that changed, a decision artifact in the
Trunk. CI must pass (tests, clippy, fmt, cargo deny) before a change lands.

If your change edits a doc, check that cross-links still resolve; the docs map
below is the quick index.

## Documentation map

| Doc | Covers |
| --- | --- |
| [docs/testing.md](docs/testing.md) | Test layers: unit, integration, conformance, currency, property, fuzzing |
| [docs/supply-chain.md](docs/supply-chain.md) | Dependency policy, `cargo deny`, flake-input updates |
| [docs/releasing.md](docs/releasing.md) | Versioning, changelog, and the release checklist |
| [docs/agent-guide.md](docs/agent-guide.md) | Rules and recipes for agents using the CLI |
| [docs/policy.md](docs/policy.md) | Per-Trunk write policy and agent presets |
| [docs/data-safety.md](docs/data-safety.md) | Backups, verification, failure modes, recovery |
| [docs/performance.md](docs/performance.md) | Benchmarks and the committed baseline |
| [docs/user-guide.md](docs/user-guide.md) | End-user guide: first Trunk, viewer, approvals |

## Getting help

For private vulnerability reports, use
[GitHub's private vulnerability reporting](https://github.com/ineptalchemist/BONSAI/security/advisories/new)
as described in [SECURITY.md](SECURITY.md). Everything else starts as an issue
using the templates above.
