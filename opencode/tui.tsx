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

// The select dialog's `title` is a single line and is not widened by
// `dialog.set({ size })`, so the picker shows only a narrow identity line. The
// proposal's own text is read in the confirmation dialog, whose message wraps.
function label(it: Proposal): string {
  return `${it.trunk} · ${it.type} · ${it.hash.slice(0, 12)}`
}

// `queue --json` collapses the proposal to one line and caps it at 160
// characters, so a full-length excerpt is a prefix that may stop mid-word.
const EXCERPT_CAP = 160

function body(it: Proposal): string {
  if (!it.excerpt) return "(the queue entry carried no excerpt)"
  return it.excerpt.length >= EXCERPT_CAP
    ? `${it.excerpt}… (cut at the queue's ${EXCERPT_CAP}-character cap)`
    : it.excerpt
}

function meta(it: Proposal): string {
  return `type ${it.type} · trunk ${it.trunk} · ${it.hash}`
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
    // Bumped whenever a newer dialog takes the screen, so a picker that was
    // closed programmatically does not also act on its (resolved) value.
    let generation = 0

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

    // A dialog call or a toast can reject (a destroyed renderer, say). Without
    // this the picker would be closed and the failure invisible, so surface it.
    function failed(e: unknown) {
      try {
        context.ui.toast.show({
          title: "Bonsai",
          message: `review failed: ${String(e).slice(0, 120)}`,
          variant: "error",
          duration: 6000,
        })
      } catch {
        // Nothing left to report with: never let a handler rejection escape.
      }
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
      generation++
      context.ui.dialog.clear()
      const remaining = await refresh(true)
      if (remaining.length > 0) await review()
    }

    // Step two: show the proposal in full (a confirm message wraps) and only
    // touch the log after an explicit confirm. Back/Esc returns to the list.
    async function ask(verb: "approve" | "decline", item: Proposal) {
      generation++
      context.ui.dialog.clear()
      const ok = await context.ui.dialog.confirm({
        title: `${verb === "approve" ? "Approve" : "Decline"} ${item.trunk} ${item.hash.slice(0, 12)}?`,
        message: `${body(item)}\n\n${meta(item)}`,
        label: { confirm: verb === "approve" ? "Approve" : "Decline", cancel: "Back" },
      })
      if (ok === true) {
        await act(verb, item)
        return
      }
      await review()
    }

    // Enter: read-only, so a long proposal can be read without deciding.
    async function inspect(item: Proposal) {
      await context.ui.dialog.alert({ title: label(item), message: `${body(item)}\n\n${meta(item)}` })
      await review()
    }

    async function review() {
      const items = await refresh(true)
      if (items.length === 0) {
        context.ui.toast.show({ title: "Bonsai", message: "No pending proposals", variant: "success" })
        return
      }
      const gen = ++generation
      const picked = await context.ui.dialog.select<Proposal>({
        title: `Bonsai — review proposals (${items.length})`,
        placeholder: "Enter read · Ctrl+A approve · Ctrl+D decline · Esc close",
        options: items.map((it) => ({
          title: label(it),
          // Rendered by some hosts; harmless when not, and the label stays narrow either way.
          description: body(it),
          value: it,
        })),
        actions: [
          {
            bind: "ctrl+a",
            title: "Approve",
            onTrigger: (it: Proposal) => {
              void ask("approve", it).catch(failed)
            },
          },
          {
            bind: "ctrl+d",
            title: "Decline",
            onTrigger: (it: Proposal) => {
              void ask("decline", it).catch(failed)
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
      if (gen !== generation) return
      if (picked) await inspect(picked)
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
            await review().catch(failed)
          },
        },
      ],
    }))

    void refresh(false).catch(failed)
    const timer = setInterval(() => {
      void refresh(false).catch(failed)
    }, POLL_MS)
    return () => clearInterval(timer)
  },
})
