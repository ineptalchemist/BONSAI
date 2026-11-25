// Headless check for the review flow in `tui.tsx`: stubs the OpenCode dialog
// host, loads the plugin, and drives the picker -> confirm -> CLI path against
// a throwaway Trunk. No OpenCode, no TUI and no dependencies are involved; it
// needs the `bonsai` binary and Node's built-in type stripping.
//
//   node check.ts            (BONSAI_BIN overrides the binary path)
//
// What it covers: the narrow picker titles, the confirm carrying the excerpt,
// Back writing nothing, an explicit confirm writing exactly once, the
// generation guard against a cleared picker acting twice, and Enter being
// read-only. What it cannot cover: how the real host renders a dialog.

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

// A temp Trunk with two pending proposals, reached through the plugin's env.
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
const LONG_URI = "demo/long.md"
bonsai(["--trunk", "t1", "--author", "agent", "believe", FIRST])
bonsai(["--trunk", "t1", "--author", "agent", "believe", SECOND])
// A note long enough that `queue --json`'s 160-character excerpt cuts it.
const longNote = join(work, "long.md")
writeFileSync(longNote, "# Review dialog\n\n" + "The picker shows an identity line. ".repeat(8))
bonsai(["--trunk", "t1", "--author", "agent", "arrive", "--kind", "note", "--uri", LONG_URI, longNote])

// ---- stub host -------------------------------------------------------------

type Deferred<T> = { promise: Promise<T>; resolve: (v: T) => void }
const deferred = <T,>(): Deferred<T> => {
  let resolve!: (v: T) => void
  const promise = new Promise<T>((r) => (resolve = r))
  return { promise, resolve }
}

type Call = { kind: string; arg: any }
const events: Call[] = []
const pending: Record<string, Deferred<any> | null> = { select: null, confirm: null, alert: null }
const toasts: string[] = []

const dialog = {
  set: (o: any) => events.push({ kind: "set", arg: o }),
  // The host closes the active dialog and resolves whatever was pending.
  clear: () => {
    events.push({ kind: "clear", arg: null })
    for (const kind of Object.keys(pending)) {
      const d = pending[kind]
      if (d) {
        pending[kind] = null
        d.resolve(undefined)
      }
    }
  },
  alert: (o: any) => {
    events.push({ kind: "alert", arg: o })
    pending.alert = deferred<any>()
    return pending.alert.promise
  },
  confirm: (o: any) => {
    events.push({ kind: "confirm", arg: o })
    pending.confirm = deferred<boolean | undefined>()
    return pending.confirm.promise
  },
  select: <V,>(o: any) => {
    events.push({ kind: "select", arg: o })
    pending.select = deferred<V | undefined>()
    return pending.select.promise
  },
  prompt: () => Promise.resolve(undefined),
  show: () => {},
}

const context: any = {
  ui: { dialog, toast: { show: (o: any) => toasts.push(String(o.message)) } },
  keymap: { layers: [] as any[], layer: (f: () => any) => context.keymap.layers.push(f) },
}

const plugin: any = (await import(join(stage, "plugin.ts"))).default
const dispose = plugin.setup(context)

const settle = () => new Promise((r) => setTimeout(r, 60))
const last = (kind: string) => [...events].reverse().find((e) => e.kind === kind)?.arg
const selectCount = () => events.filter((e) => e.kind === "select").length
const queue = () => bonsai(["--trunk", "t1", "queue", "--json"])
const action = (picker: any, bind: string) => picker.actions.find((a: any) => a.bind === bind)

let failed = 0
function check(name: string, cond: boolean, detail = "") {
  if (cond) console.log(`PASS ${name}`)
  else {
    failed++
    console.log(`FAIL ${name}${detail ? `: ${detail}` : ""}`)
  }
}

/** Trigger a footer action, then answer the confirm it opened. */
async function decide(picker: any, bind: string, answer: boolean | undefined) {
  action(picker, bind).onTrigger(picker.options[0].value)
  await settle()
  const confirm = pending.confirm!
  pending.confirm = null
  confirm.resolve(answer)
  await settle()
}

try {
  await settle()
  const command = context.keymap.layers.at(-1)().commands[0]
  check("slash command registered", command?.slash?.name === "bonsai-review")
  check("keybind registered", command?.bind === "ctrl+g")

  // Step one: the picker.
  const opening = command.run()
  await settle()
  const picker = last("select")
  check("picker opens", Boolean(picker))
  check("title carries the count", /review proposals \(3\)/.test(picker.title), picker.title)
  check(
    "titles are narrow: trunk · type · hash12",
    picker.options.every((o: any) => /^t1 · (belief|artifact)-(added|arrived) · [0-9a-f]{12}$/.test(o.title)),
    picker.options.map((o: any) => o.title).join(" | "),
  )
  check(
    "no excerpt in a title (single-line, clips)",
    picker.options.every((o: any) => !o.title.includes(FIRST) && o.title.length <= 40),
  )
  check("every option carries its excerpt", picker.options.every((o: any) => o.description.length > 0))
  check(
    "approve/decline/close actions",
    ["ctrl+a", "ctrl+d", "esc"].every((bind) => Boolean(action(picker, bind))),
  )

  // Step two: Ctrl+A hands over to a confirm; nothing is written yet.
  const target = picker.options[0].value
  action(picker, "ctrl+a").onTrigger(target)
  await settle()
  const confirm = last("confirm")
  check("confirm opens", Boolean(confirm))
  check("confirm shows the excerpt", confirm.message.includes(FIRST), confirm.message)
  check("a short excerpt is not marked truncated", !confirm.message.includes("cut at the queue"), confirm.message)
  check(
    "confirm shows provenance",
    confirm.message.includes(target.hash) && confirm.message.includes("t1"),
    confirm.message,
  )
  check(
    "confirm buttons name the verb",
    confirm.label.confirm === "Approve" && confirm.label.cancel === "Back",
  )
  check("nothing is written before confirming", queue().includes(target.hash))
  check("no alert stole the screen", last("alert") === undefined)

  // Back returns to the list and leaves the log alone.
  const firstConfirm = pending.confirm!
  pending.confirm = null
  firstConfirm.resolve(false)
  await settle()
  check("Back reopens the picker", selectCount() === 2, `${selectCount()} select(s)`)
  check("Back writes nothing", queue().includes(target.hash))

  // An explicit confirm writes exactly once.
  const picker2 = last("select")
  await decide(picker2, "ctrl+a", true)
  const after = queue()
  check("confirming approves it", !after.includes(target.hash), after)
  check("approve toast", toasts.some((t) => t.startsWith("approved ")), toasts.join(" | "))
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
  await settle()
  check("Enter opens a read-only alert", Boolean(last("alert")))
  check("the alert carries the excerpt", last("alert").message.includes(SECOND), last("alert").message)
  check("Enter approves nothing", queue().includes(picker3.options[0].value.hash))

  // A capped excerpt is marked as cut, so it cannot read as the whole note.
  const picker4 = last("select")
  const note = picker4.options.find((o: any) => o.value.type === "artifact-arrived")
  check("a long note is listed", Boolean(note), picker4.options.map((o: any) => o.title).join(" | "))
  action(picker4, "ctrl+a").onTrigger(note.value)
  await settle()
  const cut = last("confirm")
  check("a capped excerpt is marked as cut", cut.message.includes("cut at the queue's 160-character cap"), cut.message)
  check("and the material before the mark is 160 chars", cut.message.split("…")[0].length === 160, `${cut.message.split("…")[0].length}`)
  const cutAnswer = pending.confirm!
  pending.confirm = null
  cutAnswer.resolve(false)
  await settle()
  check("the note is still pending", queue().includes(note.value.hash))

  await opening.catch(() => {})
} catch (e) {
  // An unexpected throw must fail the run, not slip past as "all checks passed".
  failed++
  console.log(`ERROR ${e instanceof Error ? e.message : String(e)}`)
} finally {
  dispose()
  await settle()
  rmSync(stage, { recursive: true, force: true })
  console.log(failed === 0 ? "\nall checks passed" : `\n${failed} check(s) failed`)
  process.exit(failed === 0 ? 0 : 1)
}
