# bonsai review — OpenCode TUI plugin (optional)

An OpenCode-only convenience for reviewing bonsai from inside the terminal: the
approval queue (approve/decline proposals) and the agent-created topic list
(withdraw topics), with no separate shell.

This is an **optional integration**. bonsai itself is platform-agnostic — this
plugin is not part of the core (the `rust/` workspace) and adds no write path of
its own: it calls the same `bonsai` CLI a human types by hand, so approvals stay
human-authored.

## What it does

- Watches the queue (all Trunks) and toasts when the pending count changes.
- `/bonsai-review` (or `Ctrl+G`) opens the list of pending proposals — one
  narrow line each, `trunk · type · hash12`. Each row also carries the excerpt as
  its `description`, which a host may render on a second line; the title stays
  narrow either way.
- `Enter` **reads** a proposal (the full excerpt, no action); `Esc` closes.
- `Ctrl+A` **approve** / `Ctrl+D` **decline** open a confirmation that shows the
  proposal's excerpt in full — the whole excerpt, up to the queue's 160-character
  limit — with `Approve`/`Decline` and `Back` buttons. Only confirming runs the
  CLI; `Back` returns to the list. The list refreshes after each action.

- `/bonsai-topics` (or `Alt+T`) is the parallel surface for **direct agent topic
  creation**, which never enters the queue: it lists live agent-created topics —
  one narrow line each, `trunk · id · name`. `Enter` reads the topic (its `view`
  output); `Ctrl+D` **withdraws** it after a confirmation. Withdraw leaves the
  topic-create event in the immutable log but removes the topic from the live
  tree, and warns when it has members (they become unfiled); the list is
  live-only, so withdrawn topics drop out.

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
  `bonsai --trunk <t> --author <BONSAI_REVIEW_AUTHOR> approve/decline <hash>`.
  The plugin only surfaces and drives existing verbs — it is not a second write
  surface.
- The text shown is `queue --json`'s `excerpt`: one whitespace-collapsed line,
  control characters dropped, capped at 160 characters, ending in `…` when it
  was cut (a summary for facts and edges; a binary blob shows its size instead). A long note is therefore read as its opening, not in full, and the
  mark says so — the dialog never presents a prefix as the whole document.
- Approve/decline remain CLI/human only; the MCP server still exposes `queue`
  read-only.
- Topic review reads `bonsai review-topics --json` (live-only) and withdraws with
  `bonsai --trunk <t> --author <BONSAI_REVIEW_AUTHOR> withdraw <topic-create-hash>
  --reason replaced` — again just the verbs a human types.
- `Alt+T` was chosen over `Ctrl+T` so it does not shadow the core `variant.cycle`
  binding (`Ctrl+G` still shadows `session.first`); `/bonsai-topics` and the
  command palette are always available.

## Checking

`node check.ts` stubs the dialog host and drives the flow against a throwaway
Trunk: narrow titles that carry their own excerpt, the confirmation carrying it
in the message, `Back` writing nothing, an explicit confirm writing exactly
once, `Ctrl+D` declining, `Enter` staying read-only, and the generation guard
holding when a host resolves a closed picker with its highlighted value, and the
topic surface (the picker listing live agent topics, a confirmation withdrawing
one, and the live list shrinking). It
waits on conditions rather than sleeping and fails on a timeout. It needs the
`bonsai` binary and Node's built-in type stripping — no install step, no
OpenCode — and cannot check how a real host renders a dialog.

