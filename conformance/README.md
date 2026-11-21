# bonsai conformance corpus

Language-neutral golden vectors defining behavioral parity between the Python
reference implementation (`src/bonsai`) and the Rust port (`rust/`).
Spec: `~/.opencode/plan/bonsai-rust-port-2026-11-02.md` SS5.

**Status:** Phase 1 — the harness is being built; this directory currently
holds only this README.

## Layout (planned)

- `events/` — scripted event sequences (JSON), one file per scenario.
- `goldens/` — expected outputs emitted by the Python implementation:
  canonical event bytes, chain heads, `fold --json`, checkpoint digests,
  `search`/`recall` results (6-dp scores).
- A `conformance verify` path in each implementation replays the scenarios
  and diffs against the goldens.

## Coverage requirements

Every event type; every gate refusal code; withdrawals; refuted scars;
belief/artifact lineage; approvals; co-authorship (artifact, belief, fact);
batch approval; policy changes; checkpoints; forks; `misc`; schema
conventions.

## The rule

The Rust port is correct when it reproduces every golden.
