// Headless check for the review flow in `tui.tsx`: stubs the OpenCode dialog
// host, loads the plugin, and drives the picker -> confirm -> CLI path against
// a throwaway Trunk. No OpenCode, no TUI and no dependencies are involved; it
// needs the `bonsai` binary and Node's built-in type stripping.
//
//   node check.ts            (BONSAI_BIN overrides the binary path)
//
// What it covers: narrow picker titles, the confirm carrying the excerpt, a
// marked cut on a capped excerpt, Back writing nothing, an explicit confirm
// writing exactly once, decline, Enter being read-only, and the generation
// guard holding when the host resolves a closed picker with its highlighted
// value. What it cannot cover: how the real host renders a dialog.

import { execFileSync } from "node:child_process"
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { homedir, tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { fileURLToPath } from "node:url"

const here = dirname(fileURLToPath(import.meta.url))
const BIN = process.env.BONSAI_BIN ?? join(homedir(), ".local", "bin", "bonsai")

// Stage the plugin outside the repo: Node strips types from `.ts`, not `.tsx`,
// and the plugin's `@opencode/plugin/tui` import needs the stub beside it.
const stage = mkdtempSync(join(tmpdir(), "bonsai-review-check-"))
const stub = join(stage, "node_modules", "@opencode", "plugin")
mkdirSync(join(stub, "dist", "tui"), { recursive: true })
writeFileSync(
  join(stub, "package.json"),
  JSON.stringify({
    name: "@opencode/plugin",
    version: "0.0.0-check",
    type: "module",
    exports: { "./tui": { import: "./dist/tui/index.js" } },
  }),
)
writeFileSync(join(stub, "dist", "tui", "index.js"), "export const Plugin = { define: (def) => def }\n")
writeFileSync(join(stage, "plugin.ts"), readFileSync(join(here, "tui.tsx"), "utf8"))

// A temp Trunk with three pending proposals, reached through the plugin's env.
const work = join(stage, "work")
const store = join(work, "store")
const cfg = join(work, "cfg")
mkdirSync(store, { recursive: true })
mkdirSync(join(cfg, "bonsai"), { recursive: true })
writeFileSync(
  join(cfg, "bonsai", "trunks.json"),
  JSON.stringify({ current: "t1", trunks: { t1: store } }),
)
process.env.XDG_CONFIG_HOME = cfg
process.env.BONSAI_BIN = BIN
process.env.BONSAI_REVIEW_AUTHOR = "human"
delete process.env.BONSAI_TRUNK

function bonsai(args: string[]): string {
  try {
    return execFileSync(BIN, args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] })
  } catch (e) {
    // An agent write is refused and recorded as a proposal; that is the point.
    const err = e as { stdout?: string; stderr?: string }
    return (err.stdout ?? "") + (err.stderr ?? "")
  }
}

const FIRST = "the two-step dialog shows the proposed text before anything is written"
const SECOND = "a second pending belief"
bonsai(["--trunk", "t1", "--author", "agent", "believe", FIRST])
bonsai(["--trunk", "t1", "--author", "agent", "believe", SECOND])
// A note long enough that `queue --json`'s excerpt is cut and marked with `…`.
const longNote = join(work, "long.md")
writeFileSync(longNote, "# Review dialog\n\n" + "The picker shows an identity line. ".repeat(8))
bonsai(["--trunk", "t1", "--author", "agent", "arrive", "--kind", "note", "--uri", "demo/long.md", longNote])
// Two agent-created topics for the parallel topic-review surface (live-only).
bonsai(["--trunk", "t1", "--author", "agent", "topic", "live-a"])
bonsai(["--trunk", "t1", "--author", "agent", "topic", "live-b"])

// ---- stub host -------------------------------------------------------------

type Deferred<T> = { promise: Promise<T>; resolve: (v: T) => void }
const deferred = <T,>(): Deferred<T> => {
  let resolve!: (v: T) => void
  const promise = new Promise<T>((r) => (resolve = r))
  return { promise, resolve }
}

type Call = { kind: string; arg: any }
const events: Call[] = []
const pending: { select: Deferred<any> | null; confirm: Deferred<boolean | undefined> | null; alert: Deferred<void> | null } =
  { select: null, confirm: null, alert: null }
const toasts: string[] = []

// Hosts differ on what a closed `select` resolves with: nothing, or the value
// that was highlighted. Both are exercised; the second is what the plugin's
// generation guard exists for.
let closeResolves: "nothing" | "highlight" = "nothing"
let highlighted: any = undefined

const dialog = {
  clear: () => {
    events.push({ kind: "clear", arg: null })
    const sel = pending.select
    pending.select = null
    sel?.resolve(closeResolves === "highlight" ? highlighted : undefined)
    for (const kind of ["confirm", "alert"] as const) {
      const d = pending[kind]
      pending[kind] = null
      d?.resolve(undefined as never)
    }
  },
  alert: (o: any) => {
    events.push({ kind: "alert", arg: o })
    pending.alert = deferred<void>()
    return pending.alert.promise
  },
  confirm: (o: any) => {
    events.push({ kind: "confirm", arg: o })
    pending.confirm = deferred<boolean | undefined>()
    return pending.confirm.promise
  },
  select: <V,>(o: any) => {
    events.push({ kind: "select", arg: o })
    highlighted = o.current ?? o.options[0]?.value
    pending.select = deferred<V | undefined>()
    return pending.select.promise
  },
}

const context: any = {
  ui: { dialog, toast: { show: (o: any) => toasts.push(String(o.message)) } },
  keymap: { layers: [] as any[], layer: (f: () => any) => context.keymap.layers.push(f) },
}

const plugin: any = (await import(join(stage, "plugin.ts"))).default
const dispose = plugin.setup(context)

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))

// A dialog that never settles would otherwise hang the run with no output.
const watchdog = setTimeout(() => {
  console.log("FAIL watchdog: a dialog never settled")
  process.exit(2)
}, 90_000)
const last = (kind: string) => [...events].reverse().find((e) => e.kind === kind)?.arg
const count = (kind: string) => events.filter((e) => e.kind === kind).length
const queueAll = (): any[] => {
  try {
    return JSON.parse(bonsai(["--trunk", "t1", "queue", "--all", "--json"]).trim()).proposals ?? []
  } catch {
    return []
  }
}
const queuePending = (): any[] => {
  try {
    return JSON.parse(bonsai(["--trunk", "t1", "queue", "--json"]).trim()).proposals ?? []
  } catch {
    return []
  }
}
const liveTopicIds = (): string[] => {
  try {
    const d = JSON.parse(bonsai(["--trunk", "t1", "review-topics", "--json"]).trim())
    return (d?.topics ?? []).filter((t: any) => t.live !== false).map((t: any) => t.id)
  } catch {
    return []
  }
}
const topicStillLive = (id: string) => liveTopicIds().includes(id)
const queue = () => JSON.stringify(queuePending())
const statusOf = (hash: string) => queueAll().find((p: any) => p.proposal === hash)?.status
const action = (picker: any, bind: string) => picker.actions.find((a: any) => a.bind === bind)

let failed = 0
function check(name: string, cond: boolean, detail = "") {
  if (cond) console.log(`PASS ${name}`)
  else {
    failed++
    console.log(`FAIL ${name}${detail ? `: ${detail}` : ""}`)
  }
}

/** Wait for a condition instead of guessing at a sleep; report a timeout. */
async function until(what: string, cond: () => boolean, ms = 5000): Promise<void> {
  const start = Date.now()
  while (Date.now() - start < ms) {
    if (cond()) return
    await sleep(20)
  }
  failed++
  throw new Error(`timed out waiting for ${what}`)
}

/** Trigger a footer action, then answer the confirm it opened. */
async function decide(picker: any, bind: string, item: any, answer: boolean | undefined) {
  const confirms = count("confirm")
  action(picker, bind).onTrigger(item)
  await until("the confirmation", () => count("confirm") > confirms)
  const answerBox = pending.confirm!
  pending.confirm = null
  answerBox.resolve(answer)
  await sleep(20)
}

try {
  await sleep(50)
  const command = context.keymap.layers.at(-1)().commands[0]
  check("slash command registered", command?.slash?.name === "bonsai-review")
  check("keybind registered", command?.bind === "ctrl+g")

  // Step one: the picker.
  const opening = command.run()
  await until("the picker", () => Boolean(last("select")))
  const picker = last("select")
  check("title carries the count", /review proposals \(3\)/.test(picker.title), picker.title)
  check(
    "titles are narrow: trunk · type · hash12",
    picker.options.every((o: any) => /^t1 · (belief|artifact)-(added|arrived) · [0-9a-f]{12}$/.test(o.title)),
    picker.options.map((o: any) => o.title).join(" | "),
  )
  check(
    "no excerpt in a title (single-line, clips)",
    picker.options.every((o: any) => o.title.length <= 40),
  )
  const first = picker.options.find((o: any) => o.value.excerpt === FIRST)
  check("the option carries its own excerpt", first?.description === FIRST, String(first?.description))
  check(
    "approve/decline/close actions",
    ["ctrl+a", "ctrl+d", "esc"].every((bind) => Boolean(action(picker, bind))),
  )

  // Step two: Ctrl+A hands over to a confirm; nothing is written yet.
  action(picker, "ctrl+a").onTrigger(first.value)
  await until("the confirmation", () => Boolean(last("confirm")))
  const confirm = last("confirm")
  check("confirm shows the excerpt", confirm.message.includes(FIRST), confirm.message)
  check(
    "confirm shows provenance",
    confirm.message.includes(first.value.hash) && confirm.message.includes("t1"),
    confirm.message,
  )
  check("confirm buttons name the verb", confirm.label.confirm === "Approve" && confirm.label.cancel === "Back")
  check("the proposal is still pending while the confirm is open", statusOf(first.value.hash) === "pending")
  check("no alert stole the screen", count("alert") === 0)

  // Back returns to the list and leaves the log alone.
  const firstConfirm = pending.confirm!
  pending.confirm = null
  firstConfirm.resolve(false)
  await until("the picker to reopen", () => count("select") === 2)
  check("Back writes nothing", statusOf(first.value.hash) === "pending")

  // An explicit confirm writes exactly once.
  const picker2 = last("select")
  await decide(picker2, "ctrl+a", picker2.options[0].value, true)
  await until("the approval to land", () => statusOf(first.value.hash) === "approved")
  check("confirming approves it", statusOf(first.value.hash) === "approved", String(statusOf(first.value.hash)))
  await until("the approve toast", () => toasts.some((t) => t.startsWith("approved ")))
  check("approve toast", toasts.some((t) => t.startsWith("approved ")), toasts.join(" | "))
  check(
    "approved exactly once, with no failure toast",
    toasts.filter((t) => t.startsWith("approved ")).length === 1 && !toasts.some((t) => t.includes("failed")),
    toasts.join(" | "),
  )
  await until("the list to reopen", () => count("select") === 3)
  check(
    "the list reopens minus that item",
    /review proposals \(2\)/.test(last("select").title),
    last("select").title,
  )

  // Enter reads without acting.
  const picker3 = last("select")
  const read = pending.select!
  pending.select = null
  read.resolve(picker3.options[0].value)
  await until("the read-only alert", () => count("alert") === 1)
  const alert = last("alert")
  check("Enter opens a read-only alert", Boolean(alert))
  check("the alert carries the excerpt", alert.message.includes(SECOND), alert.message)
  check("Enter approves nothing", statusOf(picker3.options[0].value.hash) === "pending")
  const alertBox = pending.alert!
  pending.alert = null
  alertBox.resolve()
  await until("the list after the alert", () => count("select") === 4)

  // A capped excerpt arrives marked as cut, so it cannot read as the whole note.
  await until("the list after the alert", () => count("select") === 4)
  const picker4 = last("select")
  const note = picker4.options.find((o: any) => o.value.type === "artifact-arrived")
  check("a long note is listed", Boolean(note), picker4.options.map((o: any) => o.title).join(" | "))
  check("the note's excerpt is marked as cut", note.value.excerpt.endsWith("…"), note.value.excerpt)
  check(
    "and it is 160 characters including the mark",
    [...note.value.excerpt].length === 160,
    `${[...note.value.excerpt].length}`,
  )
  action(picker4, "ctrl+a").onTrigger(note.value)
  await until("the note confirmation", () => count("confirm") === 3)
  check("the confirm carries the mark too", last("confirm").message.includes("…"), last("confirm").message)
  const noteAnswer = pending.confirm!
  pending.confirm = null
  noteAnswer.resolve(false)
  await until("the picker after Back", () => count("select") === 5)
  check("the note is still pending", statusOf(note.value.hash) === "pending")

  // Decline, the other write path.
  const picker5 = last("select")
  const second = picker5.options.find((o: any) => o.value.excerpt === SECOND)
  await decide(picker5, "ctrl+d", second.value, true)
  await until("the decline to land", () => statusOf(second.value.hash) === "declined")
  check("Ctrl+D declines", statusOf(second.value.hash) === "declined", String(statusOf(second.value.hash)))
  check(
    "the declined proposal leaves the default queue",
    !queuePending().some((p: any) => p.proposal === second.value.hash),
    queue(),
  )
  await until("the decline toast", () => toasts.some((t) => t.startsWith("declined ")))
  check("decline toast", toasts.some((t) => t.startsWith("declined ")), toasts.join(" | "))

  // The guard: a host that resolves a closed picker with its highlighted value
  // must not inspect it on Esc.
  closeResolves = "highlight"
  const before = count("alert")
  const selects = count("select")
  const escRun = command.run()
  await until("the picker for the Esc test", () => count("select") > selects)
  const escPicker = last("select")
  action(escPicker, "esc").onTrigger()
  await sleep(120)
  check("Esc does not inspect the highlighted row", count("alert") === before, `${count("alert") - before} alert(s)`)
  await Promise.race([escRun.catch(() => {}), sleep(2000)])
  closeResolves = "nothing"

  const settled = await Promise.race([
    opening.then(() => true).catch(() => false),
    sleep(3000).then(() => false),
  ])
  check("the first review() settled", settled)

  // ---- agent-created topic review (parallel surface) -----------------------
  const topicsCmd = context.keymap.layers.at(-1)().commands.find((c: any) => c.slash?.name === "bonsai-topics")
  check("topics slash command registered", Boolean(topicsCmd))
  check("topics keybind registered", topicsCmd?.bind === "alt+t")

  const beforeTopicSelects = count("select")
  const topicsRun = topicsCmd.run()
  await until("the topics picker", () => count("select") > beforeTopicSelects)
  const tp = last("select")
  check("topics title carries the count", /review agent topics \(2\)/.test(tp.title), tp.title)
  check(
    "topic titles are narrow: trunk · id",
    tp.options.every((o: any) => /^t1 · (live-a|live-b)$/.test(o.title)),
    tp.options.map((o: any) => o.title).join(" | "),
  )
  check(
    "topics actions: withdraw/close",
    ["ctrl+d", "esc"].every((bind) => Boolean(action(tp, bind))),
  )
  const victim = tp.options[0].value
  check("the topic carries its withdraw hash", typeof victim.hash === "string" && victim.hash.length === 64)
  check("the topic carries a member count", victim.members === 0)

  // Ctrl+D withdraws one after a confirm; nothing is withdrawn before confirming.
  await decide(tp, "ctrl+d", victim, true)
  await until("the topic to be withdrawn", () => !topicStillLive(victim.id))
  check("confirming withdraws the topic", !topicStillLive(victim.id), victim.id)
  await until("the withdraw toast", () => toasts.some((t) => t.startsWith("withdrew topic ")))
  check("withdraw toast", toasts.some((t) => t.startsWith("withdrew topic ")), toasts.join(" | "))

  // The list reopens with only the survivor.
  await until("the topics list to reopen", () => count("select") > beforeTopicSelects + 1)
  const tp2 = last("select")
  check("the withdrawn topic leaves the live list", !tp2.options.some((o: any) => o.value.id === victim.id))
  const survivor = victim.id === "live-a" ? "live-b" : "live-a"
  check("the survivor remains", Boolean(tp2.options.find((o: any) => o.value.id === survivor)))

  action(tp2, "esc").onTrigger()
  await Promise.race([topicsRun.catch(() => {}), sleep(2000)])
} catch (e) {
  // An unexpected throw must fail the run, not slip past as "all checks passed".
  failed++
  console.log(`ERROR ${e instanceof Error ? e.message : String(e)}`)
} finally {
  clearTimeout(watchdog)
  dispose()
  await sleep(20)
  rmSync(stage, { recursive: true, force: true })
  console.log(failed === 0 ? "\nall checks passed" : `\n${failed} check(s) failed`)
  process.exit(failed === 0 ? 0 : 1)
}
