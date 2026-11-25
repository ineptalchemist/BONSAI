// OpenCode TUI plugin: review bonsai's approval queue from inside the terminal,
// with no separate terminal needed. This is an OPTIONAL, OpenCode-only
// integration — bonsai itself stays platform-agnostic and has no dependency on
// this file or on OpenCode.
//
// It shells out to the `bonsai` CLI (the same verbs a human types by hand), so
// approvals stay human-authored and the plugin adds no write path of its own.

import { Plugin } from "@opencode/plugin/tui"
import { execFile } from "node:child_process"
import { promisify } from "node:util"
import { homedir } from "node:os"
import { join } from "node:path"

const exec = promisify(execFile)

// Configurable via env, with sane defaults.
const BIN = process.env.BONSAI_BIN ?? join(homedir(), ".local", "bin", "bonsai")
const AUTHOR = process.env.BONSAI_REVIEW_AUTHOR ?? "human"
const DEFAULT_TRUNKS = ["projects", "agents", "system", "research", "personal"]
const POLL_MS = 60_000
// Max characters of the proposal excerpt shown in the dialog title; tune down
// for a narrow terminal (BONSAI_REVIEW_EXCERPT, default 44).
const EXCERPT_MAX = Math.max(16, Number(process.env.BONSAI_REVIEW_EXCERPT ?? 44))

type Proposal = { trunk: string; hash: string; type: string; excerpt: string }

async function run(args: string[]): Promise<{ ok: boolean; stdout: string; stderr: string }> {
  try {
    const { stdout, stderr } = await exec(BIN, args, { maxBuffer: 16 * 1024 * 1024 })
    return { ok: true, stdout, stderr }
  } catch (e) {
    const err = e as { stdout?: string; stderr?: string }
    return { ok: false, stdout: err.stdout ?? "", stderr: err.stderr ?? String(e) }
  }
}

/** Truncate at a word boundary with an ellipsis. */
function clip(s: string, n: number): string {
  if (s.length <= n) return s
  const cut = s.slice(0, n)
  const at = cut.lastIndexOf(" ")
  return (at > n * 0.6 ? cut.slice(0, at) : cut).trimEnd() + "…"
}

async function trunks(): Promise<string[]> {
  const r = await run(["climb", "--json"])
  if (!r.ok) return DEFAULT_TRUNKS
  try {
    const d = JSON.parse(r.stdout)
    const names = (d?.trunks ?? [])
      .map((t: unknown) => (typeof t === "string" ? t : (t as { name?: string })?.name))
      .filter(Boolean) as string[]
    return names.length ? names : DEFAULT_TRUNKS
  } catch {
    return DEFAULT_TRUNKS
  }
}

async function pending(): Promise<Proposal[]> {
  const out: Proposal[] = []
  for (const trunk of await trunks()) {
    const r = await run(["--trunk", trunk, "queue", "--json"])
    if (!r.ok) continue
    try {
      const d = JSON.parse(r.stdout)
      for (const p of d?.proposals ?? []) {
        if (p?.proposal) out.push({ trunk, hash: p.proposal, type: p.proposed ?? "?", excerpt: p.excerpt ?? "" })
      }
    } catch {
      // skip an unparsable queue
    }
  }
  return out
}

export default Plugin.define({
  id: "bonsai-review",
  setup(context) {
    let lastCount = 0

    async function refresh(silent: boolean): Promise<Proposal[]> {
      const items = await pending()
      if (!silent && items.length > 0 && items.length !== lastCount) {
        context.ui.toast.show({
          title: "Bonsai",
          message: `${items.length} proposal(s) awaiting approval — /bonsai-review`,
          variant: "info",
          duration: 4000,
        })
      }
      lastCount = items.length
      return items
    }

    async function act(verb: "approve" | "decline", item: Proposal) {
      const r = await run(["--trunk", item.trunk, "--author", AUTHOR, verb, item.hash])
      if (r.ok) {
        context.ui.toast.show({
          title: "Bonsai",
          message: `${verb}d ${item.hash.slice(0, 12)} (${item.trunk})`,
          variant: "success",
          duration: 3000,
        })
      } else {
        const msg = (r.stderr || "").trim().split("\n").slice(-1)[0] || "failed"
        context.ui.toast.show({
          title: "Bonsai",
          message: `${verb} failed: ${msg}`,
          variant: "error",
          duration: 5000,
        })
      }
      // Close and re-open with the remaining items, so the list stays fresh.
      context.ui.dialog.clear()
      const remaining = await refresh(true)
      if (remaining.length > 0) await review()
    }

    async function review() {
      const items = await refresh(true)
      if (items.length === 0) {
        context.ui.toast.show({ title: "Bonsai", message: "No pending proposals", variant: "success" })
        return
      }
      try {
        context.ui.dialog.set({ size: "xlarge" })
      } catch {
        // older builds may not expose set(); ignore and use the default size
      }
      await context.ui.dialog.select({
        title: "Bonsai — review proposals",
        placeholder: "↑/↓ select · Ctrl+A approve · Ctrl+D decline · Esc close",
        options: items.map((it) => {
          const text = it.excerpt ? clip(it.excerpt, EXCERPT_MAX) : `(${it.type})`
          return {
            title: `${text}  [${it.trunk} ${it.hash.slice(0, 4)}]`,
            value: it,
          }
        }),
        actions: [
          {
            bind: "ctrl+a",
            title: "Approve",
            onTrigger: async (it: Proposal) => {
              await act("approve", it)
            },
          },
          {
            bind: "ctrl+d",
            title: "Decline",
            onTrigger: async (it: Proposal) => {
              await act("decline", it)
            },
          },
          {
            bind: "esc",
            title: "Close",
            side: "right",
            selection: "none",
            onTrigger: () => context.ui.dialog.clear(),
          },
        ],
      })
    }

    context.keymap.layer(() => ({
      mode: "global",
      commands: [
        {
          id: "bonsai-review.review",
          title: "Review bonsai proposals",
          group: "Bonsai",
          bind: "ctrl+g",
          palette: true,
          slash: { name: "bonsai-review" },
          run: async () => {
            await review()
          },
        },
      ],
    }))

    void refresh(false)
    const timer = setInterval(() => {
      void refresh(false)
    }, POLL_MS)
    return () => clearInterval(timer)
  },
})
