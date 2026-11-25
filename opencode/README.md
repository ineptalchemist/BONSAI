# bonsai review — OpenCode TUI plugin (optional)

An OpenCode-only convenience for the bonsai approval queue: review and
approve/decline proposals from inside the terminal, with no separate shell.

This is an **optional integration**. bonsai itself is platform-agnostic — this
plugin is not part of the core (the `rust/` workspace) and adds no write path of
its own: it calls the same `bonsai` CLI a human types by hand, so approvals stay
human-authored.

## What it does

- Watches the queue (all Trunks) and toasts when new proposals are pending.
- `/bonsai-review` (or `Ctrl+G`) opens the list of pending proposals — one
  narrow line each, `trunk · type · hash12`.
- `Enter` **reads** a proposal (the full excerpt, no action); `Esc` closes.
- `Ctrl+A` **approve** / `Ctrl+D` **decline** open a confirmation that shows the
  proposal's excerpt in full — the whole excerpt, up to the queue's 160-character
  limit — with `Approve`/`Decline` and `Back` buttons. Only confirming runs the
  CLI; `Back` returns to the list. The list refreshes after each action.

The two steps are deliberate: the select dialog's `title` is a single line (and
`dialog.set({ size })` does not widen it), so prose cannot fit there. The
confirmation `message` wraps, which makes it the only place a full excerpt can
be read — and it also means a keypress can no longer approve blind.

## Install (opt-in)

Add this directory to the `plugins` array in `~/.config/opencode/cli.json`:

```jsonc
{ "plugins": ["opencode-context-usage", "/home/oca/bonsai/opencode"] }
```

To remove it, delete that entry. OpenCode loads local TUI plugins from a
`tui.tsx` at the directory root; no build or `npm install` is needed.

Requires an OpenCode v2 build whose `DialogSelectOptions` accepts `actions` —
`@opencode/plugin` **2.0.24 or later**. On an older host (2.0.22 declares
`dialog.confirm` but not `actions`) the footer actions are silently dropped: the
picker still opens, but `Ctrl+A`/`Ctrl+D` do nothing and only `Enter`/`Esc` work.

## Configuration (env)

| Var | Default | Purpose |
|---|---|---|
| `BONSAI_BIN` | `~/.local/bin/bonsai` | Path to the `bonsai` binary. |
| `BONSAI_REVIEW_AUTHOR` | `human` | Author stamped on approve/decline. |

## Notes

- The queue is read via `bonsai queue --json`; approve/decline use
  `bonsai --trunk <t> --author human approve/decline <hash>`. The plugin only
  surfaces and drives existing verbs — it is not a second write surface.
- The text shown is `queue --json`'s `excerpt`: one whitespace-collapsed line,
  capped at 160 characters, ending in `…` when it was cut (a summary for facts
  and edges). A long note is therefore read as its opening, not in full, and the
  mark says so — the dialog never presents a prefix as the whole document.
- Approve/decline remain CLI/human only; the MCP server still exposes `queue`
  read-only.

## Checking

`node check.ts` stubs the dialog host and drives the whole flow against a
throwaway Trunk: the narrow titles, the confirmation carrying the excerpt,
`Back` writing nothing, an explicit confirm writing exactly once, and `Enter`
staying read-only. It needs the `bonsai` binary and Node's built-in type
stripping — no install step, no OpenCode.

