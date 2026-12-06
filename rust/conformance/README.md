# bonsai conformance corpus

Language-neutral golden vectors that pin behavioral parity. They were emitted by
the original **Python reference** (`src/bonsai`, now archived at tag
`python-final`) and are replayed by the **Rust implementation** (`rust/`).
Spec: `~/.opencode/plan/bonsai-rust-port-2026-11-02.md` SS5.

**Status:** 14 scenarios, all verifying. Coverage is not total:
`proposal-declined` never appears as an event type, and `content-empty` plus the
decline/verdict reject reasons (`decline-proposal-missing`,
`decline-proposal-invalid`, `proposal-already-approved`,
`proposal-already-declined`) sit outside the corpus, covered by the Rust tests
`rust/crates/bonsai/tests/review.rs` and
`rust/crates/bonsai-substrate/tests/decline_reasons.rs`. `prefix_folds` appears
in one scenario; `views.graph` and `views.forks` each in one.

Since the Python source was archived, the goldens are **frozen fixtures** —
nothing in-tree regenerates them, and the `python-final` tag carries no committed
emitter. Extending the corpus means hand-authoring the expected bytes
independently, or reconstructing a harness from the archived reference.

## Layout

- `scenarios/*.json` — scripted event sequences: blobs (symbolic names),
  gate steps with declared outcomes (`"expect": "accept"` or
  `{"reject": "<reason>"}`), optional `prefix_folds`, read-side `queries`
  (search/recall), and derived `views` (`forks`, `check`, `graph`).
  Payload placeholders: `$blob:name`, `$event:label`, `$claimid:text`,
  `$membership:topic:blob`.
- `goldens/*.golden.json` — everything observable, emitted by the (archived)
  Python implementation: chained events (no wall-clock fields), recorded
  refusals with their rejected-claim events, the fold, checkpoints (bytes +
  sha256), search/recall results (scores to 6 dp), and the derived views.

## The gate

The Rust `conformance.rs` gates replay every scenario against a fresh store and
diff against the committed golden — one in `bonsai-substrate`, one in
`bonsai-projection`, one in `bonsai-retrieval` — run by `cargo test`. The
implementation is correct when no golden drifts.
