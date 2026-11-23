# bonsai conformance corpus

Language-neutral golden vectors defining behavioral parity between the Python
reference implementation (`src/bonsai`) and the Rust port (`rust/`).
Spec: `~/.opencode/plan/bonsai-rust-port-2026-11-02.md` SS5.

**Status:** Phase 1 complete (2026-11-21) — 14 scenarios, all verifying; the
corpus exercises every event type and every reject reason (enforced by
`tests/test_conformance.py`).

## Layout

- `scenarios/*.json` — scripted event sequences: blobs (symbolic names),
  gate steps with declared outcomes (`"expect": "accept"` or
  `{"reject": "<reason>"}`), optional `prefix_folds`, read-side `queries`
  (search/recall), and derived `views` (`forks`, `check`, `graph`).
  Payload placeholders: `$blob:name`, `$event:label`, `$claimid:text`,
  `$membership:topic:blob`.
- `goldens/*.golden.json` — everything observable, emitted by the Python
  implementation: chained events (no wall-clock fields), recorded refusals
  with their rejected-claim events, the fold, checkpoints (bytes + sha256),
  search/recall results (scores to 6 dp), and the derived views.
- `harness.py` — the one runner both sides use: replay a scenario against a
  fresh store and return the golden. Steps that drift from their declared
  outcome fail the run (`ScenarioError`).
- `run.py` — `uv run python conformance/run.py emit|verify [scenario]`.

## The gate

`tests/test_conformance.py` replays every scenario and diffs against the
committed golden; two coverage tests require the corpus to exercise every
`EventType` and every `RejectReason`, so a new event type or refusal code
fails the suite until a scenario pins it. The Rust port is correct when its
own `conformance verify` reproduces every golden byte-for-byte.
