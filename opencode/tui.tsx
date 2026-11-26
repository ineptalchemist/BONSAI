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

function body(it: Proposal): string {
  // `queue --json` collapses the proposal to one line, caps it, and marks a cut
  // one with a trailing ellipsis — so this text can be shown as it arrives.
  return it.excerpt || "(the queue entry carried no excerpt)"
}

function meta(it: Proposal): string {
  return `type ${it.type} · trunk ${it.trunk} · ${it.hash}`
}

// Every registered Trunk that is actually on disk. A failure is thrown, not
// guessed around: a broken binary must not read as "no pending proposals".
async function trunks(): Promise<string[]> {
  const r = await run(["climb", "--json"])
  if (!r.ok) {
    const why = (r.stderr || "").trim().split("\n").slice(-1)[0] || "climb failed"
    throw new Error(`cannot list Trunks: ${why}`)
  }
  const d = JSON.parse(r.stdout)
  const entries: Array<{ name?: string; exists?: boolean }> = d?.trunks ?? []
  return entries.filter((t) => t?.exists !== false && t?.name).map((t) => t.name as string)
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

type Topic = { trunk: string; hash: string; id: string; name: string | null; members: number }

// Live agent-created topics across Trunks. `review-topics --json` carries the
// topic-create event `hash`, which is the withdraw target.
async function liveTopics(): Promise<Topic[]> {
  const out: Topic[] = []
  for (const trunk of await trunks()) {
    const r = await run(["--trunk", trunk, "review-topics", "--json"])
    if (!r.ok) continue
    try {
      const d = JSON.parse(r.stdout)
      for (const t of d?.topics ?? []) {
        if (t?.id && t?.hash && t?.live !== false) {
          out.push({ trunk, hash: t.hash, id: t.id, name: typeof t.name === "string" ? t.name : null, members: typeof t.members === "number" ? t.members : 0 })
        }
      }
    } catch {
      // skip an unparsable list
    }
  }
  return out
}

function topicLabel(t: Topic): string {
  return `${t.trunk} · ${t.id}${t.name ? ` · ${t.name}` : ""}`
}

// `view <id>` describes the topic (parents, subtopics, items) — what a human
// reads to decide whether it should stay.
async function topicBody(t: Topic): Promise<string> {
  const r = await run(["--trunk", t.trunk, "view", t.id])
  if (r.ok) return r.stdout.trim() || `(empty topic ${t.id})`
  const why = (r.stderr || "").trim().split("\n").slice(-1)[0] || "view failed"
  return `(cannot read ${t.id}: ${why})`
}

export default Plugin.define({
  id: "bonsai-review",
  setup(context) {
    let lastCount = 0
    // Bumped whenever this plugin closes the picker, because a host may resolve
    // a closed select with its highlighted value and that must not also open the
    // read-only alert; review() captures the value it saw. Not covered: a host
    // that closes the picker itself on Esc and resolves with the highlight —
    // that is indistinguishable from Enter, and costs one extra (read-only,
    // never writing) alert.
    let generation = 0
    // True while this plugin owns the screen (a confirm or the read alert), so a
    // second Ctrl+A/Ctrl+G cannot silently discard the dialog already open.
    let busy = false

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
      lastError = ""
      return items
    }

    // A dialog call or a toast can reject (a destroyed renderer, say). Without
    // this the picker would be closed and the failure invisible, so surface it.
    let lastError = ""

    function failed(e: unknown) {
      const message = `review failed: ${String(e).slice(0, 120)}`
      if (message === lastError) return
      lastError = message
      try {
        context.ui.toast.show({ title: "Bonsai", message, variant: "error", duration: 6000 })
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
      // Re-open with the remaining items, so the list stays fresh. The confirm
      // has already closed itself, and review() replaces anything still up.
      const remaining = await refresh(true)
      if (remaining.length > 0) await review()
    }

    // Step two: show the proposal in full (a confirm message wraps) and only
    // touch the log after an explicit confirm. Back/Esc returns to the list.
    async function ask(verb: "approve" | "decline", item: Proposal) {
      if (busy) return
      busy = true
      try {
        generation++
        context.ui.dialog.clear()
        const ok = await context.ui.dialog.confirm({
          title: `${verb === "approve" ? "Approve" : "Decline"} ${item.trunk} ${item.hash.slice(0, 12)}?`,
          message: `${body(item)}\n\n${meta(item)}`,
          label: { confirm: verb === "approve" ? "Approve" : "Decline", cancel: "Back" },
        })
        busy = false
        if (ok === true) {
          await act(verb, item)
          return
        }
        await review()
      } finally {
        busy = false
      }
    }

    // Enter: read-only, so a long proposal can be read without deciding.
    async function inspect(item: Proposal) {
      if (busy) return
      busy = true
      try {
        await context.ui.dialog.alert({ title: label(item), message: `${body(item)}\n\n${meta(item)}` })
      } finally {
        busy = false
      }
      await review()
    }

    async function review() {
      if (busy) return
      // Bump before the await: a second invocation (Ctrl+G again, a palette
      // re-run) must invalidate this one even while the queue is being read.
      const gen = ++generation
      const items = await refresh(true)
      if (items.length === 0) {
        context.ui.toast.show({ title: "Bonsai", message: "No pending proposals", variant: "success" })
        return
      }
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
            onTrigger: () => {
              try {
                // Invalidate this picker first: a host that resolves a closed
                // select with its highlighted value would otherwise inspect it.
                generation++
                context.ui.dialog.clear()
              } catch (e) {
                failed(e)
              }
            },
          },
        ],
      })
      if (gen !== generation) return
      if (picked) await inspect(picked)
    }

    // ---- agent-created topic review (parallel to the approval queue) --------

    let lastTopicCount = 0

    async function refreshTopics(silent: boolean): Promise<Topic[]> {
      const items = await liveTopics()
      if (!silent && items.length > 0 && items.length !== lastTopicCount) {
        context.ui.toast.show({
          title: "Bonsai",
          message: `${items.length} agent-created topic(s) — /bonsai-topics`,
          variant: "info",
          duration: 4000,
        })
      }
      lastTopicCount = items.length
      return items
    }

    async function withdrawTopic(t: Topic) {
      const r = await run(["--trunk", t.trunk, "--author", AUTHOR, "withdraw", t.hash, "--reason", "replaced"])
      if (r.ok) {
        context.ui.toast.show({
          title: "Bonsai",
          message: `withdrew topic ${t.id} (${t.trunk})`,
          variant: "success",
          duration: 3000,
        })
      } else {
        const msg = (r.stderr || "").trim().split("\n").slice(-1)[0] || "failed"
        context.ui.toast.show({
          title: "Bonsai",
          message: `withdraw failed: ${msg}`,
          variant: "error",
          duration: 5000,
        })
      }
      const remaining = await refreshTopics(true)
      if (remaining.length > 0) await reviewTopics()
    }

    // Step two: only withdraw after an explicit confirm; Back returns to the list.
    async function askWithdraw(t: Topic) {
      if (busy) return
      busy = true
      try {
        generation++
        context.ui.dialog.clear()
        const ok = await context.ui.dialog.confirm({
          title: `Withdraw topic ${t.id}?`,
          message: `${topicLabel(t)}\n\nThe topic leaves the live tree; the topic-create event stays in the immutable log.${t.members > 0 ? `\n\nWarning: ${t.members} item(s) are filed under this topic and will become unfiled (misc).` : ""}`,
          label: { confirm: "Withdraw", cancel: "Back" },
        })
        busy = false
        if (ok === true) {
          await withdrawTopic(t)
          return
        }
        await reviewTopics()
      } finally {
        busy = false
      }
    }

    // Enter: read-only, so a topic can be inspected without withdrawing it.
    async function inspectTopic(t: Topic) {
      if (busy) return
      busy = true
      try {
        const bodyText = await topicBody(t)
        await context.ui.dialog.alert({ title: topicLabel(t), message: bodyText })
      } finally {
        busy = false
      }
      await reviewTopics()
    }

    async function reviewTopics() {
      if (busy) return
      const gen = ++generation
      const items = await refreshTopics(true)
      if (items.length === 0) {
        context.ui.toast.show({ title: "Bonsai", message: "No live agent-created topics", variant: "success" })
        return
      }
      const picked = await context.ui.dialog.select<Topic>({
        title: `Bonsai — review agent topics (${items.length})`,
        placeholder: "Enter read · Ctrl+D withdraw · Esc close",
        options: items.map((t) => ({
          title: topicLabel(t),
          description: t.name ?? "agent-created topic",
          value: t,
        })),
        actions: [
          {
            bind: "ctrl+d",
            title: "Withdraw",
            onTrigger: (t: Topic) => {
              void askWithdraw(t).catch(failed)
            },
          },
          {
            bind: "esc",
            title: "Close",
            side: "right",
            selection: "none",
            onTrigger: () => {
              try {
                generation++
                context.ui.dialog.clear()
              } catch (e) {
                failed(e)
              }
            },
          },
        ],
      })
      if (gen !== generation) return
      if (picked) await inspectTopic(picked)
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
        {
          id: "bonsai-review.topics",
          title: "Review agent-created topics",
          group: "Bonsai",
          bind: "alt+t",
          palette: true,
          slash: { name: "bonsai-topics" },
          run: async () => {
            await reviewTopics().catch(failed)
          },
        },
      ],
    }))

    void refresh(false).catch(failed)
    void refreshTopics(false).catch(failed)
    const timer = setInterval(() => {
      void refresh(false).catch(failed)
      void refreshTopics(false).catch(failed)
    }, POLL_MS)
    return () => clearInterval(timer)
  },
})
