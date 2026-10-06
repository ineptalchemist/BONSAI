# bonsai

An append-only, content-addressed, hash-chained event log of **evidence**,
**beliefs**, and **facts**, from which a deterministic, model-free fold
(`view = fold(log)`) is computed. Memory is organized by **topics** (a DAG), never
folders. taproot is the first consumer — its arbiter reads the fold.

**Status:** freshly reset 2026-10-05. This is an empty scaffold; nothing is
implemented yet. The build is planned locally at
`~/.opencode/plan/bonsai-rebuild-2026-10-05.md`.

The design is authoritative in the notes vault — start at
`~/notes_directory/bonsai/README.md`; the human-facing brief is
`~/notes_directory/bonsai_handoff/`.

## Layout

| Path | What it is |
|---|---|
| `src/bonsai/` | the package (identity, cas, log, fold, contract, checkpoint) |
| `tests/` | tests |

## Dev

```sh
uv sync        # create the venv (pytest + ruff dev deps)
uv run pytest
```
