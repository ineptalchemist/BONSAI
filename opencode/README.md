# bonsai review — OpenCode TUI plugin (optional)

An OpenCode-only convenience for the bonsai approval queue: review and
approve/decline proposals from inside the terminal, with no separate shell.

This is an **optional integration**. bonsai itself is platform-agnostic — this
plugin is not part of the core (the `rust/` workspace) and adds no write path of
its own: it calls the same `bonsai` CLI a human types by hand, so approvals stay
human-authored.

## What it does

- Watches the queue (all Trunks) and toasts when new proposals are pending.
- `/bonsai-review` (or `Ctrl+G`) opens a list of pending proposals — one line
  per proposal, `Trunk · type · hash`.
- `Ctrl+A` **approve**, `Ctrl+D` **decline**, `Esc` close. The list refreshes
  after each action.

## Install (opt-in)

Add this directory to the `plugins` array in `~/.config/opencode/cli.json`:

```jsonc
{ "plugins": ["opencode-context-usage", "/home/oca/bonsai/opencode"] }
```

To remove it, delete that entry. OpenCode loads local TUI plugins from a
`tui.tsx` at the directory root; no build or `npm install` is needed.

## Configuration (env)

| Var | Default | Purpose |
|---|---|---|
| `BONSAI_BIN` | `~/.local/bin/bonsai` | Path to the `bonsai` binary. |
| `BONSAI_REVIEW_AUTHOR` | `human` | Author stamped on approve/decline. |

## Notes

- The queue is read via `bonsai queue --json`; approve/decline use
  `bonsai --trunk <t> --author human approve/decline <hash>`. The plugin only
  surfaces and drives existing verbs — it is not a second write surface.
- Approve/decline remain CLI/human only; the MCP server still exposes `queue`
  read-only.
