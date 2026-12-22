# Using bonsai — agent guide

For an agent driving the `bonsai` CLI. It assumes you know nothing about the
store you are about to write to. Read the Trunk's `_root` schema first — it says
what belongs there; this says how to act. (A human's first-run walkthrough is
[`user-guide.md`](user-guide.md).)

The store is an append-only log projected into a deterministic fold
(`view = fold(log)`). Nothing is edited or deleted: corrections are new events.
You cannot corrupt history, but you can make the record misleading, so the rules
below are about *honesty and order*, not safety of the bytes.

## The model in one screen

- **Artifact** — a document (bytes in the CAS), with a provenance `kind`:
  `source` (primary material), `note` (commentary), `decision` (records a
  choice and its reasoning), `schema` (guidance for conceiving of and
  interacting with a topic, Trunk, or group of topics).
- **Belief** — a falsifiable prose claim. Its standing (*substantiated* /
  *hypothesis* / *unsubstantiated*) is derived from live `supports` /
  `contradicts` links, not stored.
- **Fact** — the keyed registry, latest-wins by `(kind, claim)`:
  `value` (keyed *observed* state, cites required), `choice` (keyed *chosen*
  state, `--reason` required), `membership` (filing),
  `name` (display-name registry), `track` (tracked source).
- **Topics** are the index: a DAG of `subtopic` / `see-also` edges. `link`
  appends membership facts; `misc` is the fold's view of unfiled content.
- **Forks** are open design questions, derived: fork topics are the subtopics
  of the topic named `forks`; a `decision` artifact filed under one closes it.

Evidence is a *role*, never a tier: you cite a span of an artifact, or support a
belief with one.

## Before you write: four questions

1. **Which Trunk?** `climb` lists them; `--trunk NAME` targets one, or use
   `BONSAI_TRUNK`. One subject per Trunk; `search` never crosses them, so a
   misfiled note is invisible from where it belongs. When in doubt about a
   file's home, check each Trunk's `_root` schema.
2. **Who is the author?** `--author agent` for anything you write. Never
   `human` or `root` — even when the request came from a human. See rule 2.
3. **Which form?** Use the table below.
4. **Does it already exist?** `search` / `view` first; a dry-run re-`sync`
   (`0 new, 0 changed`) is the cheap proof.

Choosing a form is three questions, in order:

1. **Document or assertion?** A document is bytes someone wrote (a note, a spec,
   a decision record, guidance) — `arrive` it, or `sync` a tree. An assertion is
   a claim or a key-value about the world — go to 2.
2. **Key=value or sentence?** Key=value → `fact` (then 3). A sentence →
   `believe` if it is falsifiable; otherwise `arrive --kind note` (commentary).
3. **Observed or chosen?** (facts only) Observed — the evidence dictates it (a
   version, a path, a flag) → `value`, and cite it. Chosen — we decided it (a
   tool, a model, an approach) → `choice`, and give the reason.

The table maps the common cases:

| You have | Form |
|---|---|
| a document | artifact: `sync` (tree) or `arrive` (one file) |
| a falsifiable finding in prose | belief: `believe`, then `cite` spans |
| keyed observed state (version, host, license) | `fact <claim> value <v> --cite …` |
| a decision someone made, with its reasoning | `decision` artifact — or `fact <claim> choice <v> --reason …` when the key itself is the decision |
| membership/filing | `link` (never a hand-built membership fact) |
| grouping | `topic` + `subtopic` / `see-also` |
| an open design question | a topic under `forks`; close it with a filed `decision` |

## Fact keys

Name a fact key `domain.aspect` — dot-separated, lowercase, hyphens within a
token (`n8n.db.backend`, `vidpipe.cut-min-gap`). The `domain` is the component
or area the fact describes; the `aspect` is the property. Predictable keys group
under `search --in fact` and read as a registry.

**Reuse before you write**: `search --in fact` for the key first — a second key
for the same thing is a defect, not a synonym. Each Trunk's `_root` schema lists
its common domains (non-exhaustive); keys already in use include
`system.trunk-purpose`, `boot.loader`, `decision.db`.

## Cite cheaply by default

A `value` fact needs a cite, but not a span. Cite the whole document
(`cite <claim> <digest>` with no offset/length) when the claim rests on the
document broadly; reserve a precise span for a research claim or a contested
fact. Standing current-state documents (e.g. the project's `AGENTS.md`) are the
usual targets.

Two rules keep that cheapness honest:

- **Re-arrive a living document before you cite it.** A cite names a version,
  and current-state documents (like a vault's `AGENTS.md`) keep changing. `arrive` the file
  first, then cite the *new* head. `stale_evidence` only notices a cite once the
  head moves past it — it cannot tell that a snapshot was already old when the
  cite was made. Citing a two-month-old copy of a current-state file is how a
  whole store ends up grounded in text that contradicts it.
- **A source handle is stable, not a path.** Files use their path as
  `source_uri`; notes ingested from another tool keep that tool's handle (e.g.
  a permalink). Re-ingest with the same handle — a different spelling arrives a
  second artifact instead of superseding the first.

## Cross-Trunk evidence

A cite may name evidence in another registered Trunk. Through the MCP server:

- `cite` takes `target_trunk` — `target` (a digest or an exact source URI) is
  resolved to that Trunk's current head — and `allow_sensitive`.
- `fact` cites are each `[TRUNK:]HASH[:OFFSET[:LENGTH]]`; a Trunk prefix cites
  that Trunk, and a prefix naming the citing Trunk's own store canonicalizes
  to a local pointer.
- `preflight` runs the same preparation the write will, so its verdict is the
  write's verdict — use it before proposing.
- `verify` accepts `cross_trunk: true` and adds a `cross_trunk` report.

The gate rules, as hard as the author rule:

- **Never pass `allow_sensitive` (or the CLI's `--allow-sensitive`).** A
  foreign target marked sensitive is refused on write; only a human or root
  author may override, and only on their own command. An agent passing the
  flag is refused outright.
- A foreign target must resolve: current, span in bounds, target live. A
  drifted, dead, or dangling target is refused with the reason and nothing is
  appended. The human's `approve` re-checks queued cross-Trunk proposals, so a
  proposal that went stale while queued is refused there too.
- Reads are safe and need no override: `view`, `links`, and `stale_evidence`
  resolve foreign targets read-only in their cited Trunk. `links` rows for
  foreign links carry `status` and an `excerpt`; a `view` of a fact renders
  each foreign cite with its `status` and text (an excerpt, or a placeholder
  when it cannot resolve); `view` of an artifact or belief adds no
  foreign-excerpt field itself; `stale_evidence` lists drifted groundings with
  their status and dangling reason. A belief whose support lives in another
  Trunk reads standing `external` — the support exists, but not in the Trunk
  you are reading.
- A Trunk can be closed to new cites: `"citable": {"<trunk>": false}` in the
  Trunk registry makes `cite`, `fact`, and `preflight` refuse every new
  cross-Trunk cite into it, and `approve` refuses a queued proposal whose
  cited Trunk became non-citable. No author and no flag overrides this —
  `allow_sensitive`/`--allow-sensitive` cannot bypass it, and neither can a
  human. The only fix is the human setting the flag back to `true`.
- An old Trunk name may be a registry alias for a renamed store. `--trunk
  old` and `target_trunk: "old"` still work, and new cross-Trunk pointers
  store the canonical target name; the `citable` flag is read from the
  canonical target (an entry under the alias name is ignored).

```bash
# CLI: cite a span of another Trunk's artifact (proposal under suggestions)
bonsai --trunk system --author agent cite <belief-digest> \
  --target-trunk research --offset 0 --length 36

# MCP: the same cite, after preflight confirms it
preflight {tool: "cite", args: {claim: "<digest>", target: "<digest>",
  target_trunk: "research", offset: 0, length: 36}}
cite {claim: "<digest>", target: "<digest>", target_trunk: "research",
  offset: 0, length: 36}
```

## Authority: what your write will do

`bonsai --trunk X policy` names the preset; [`policy.md`](policy.md) is the
authoritative per-command table for every preset. Under `suggestions` (the
default)
the gate sorts an agent's writes into three outcomes:

| your command | outcome under `suggestions` |
|---|---|
| `topic` | lands directly (accepted); review via `review-topics` |
| `arrive`, `believe`, `cite`, `link` one item, `rekind`, `fact value`, `fact choice`, `see-also`, `track` | refused `approval-required`, recorded as a proposal |
| `subtopic`, `unlink` / `withdraw`, `fact name` | refused `forbidden`; recorded as a refusal, not a proposal |
| `sync` of a tree, `link --under` | refused as a bulk write; `sync --propose` queues one proposal per file, `link --under` stays human-run |
| `approve`, `policy --set`, `mark` | human/root only |

`first-party` lets all relaxable rows land directly — including `fact choice`
and `fact name`, plus `sync`, `link --under`, and `track` — while pinned rows
(`approve`, `decline`, `policy --set`, `mark`) stay human/root only. `forbidden`
refuses agent writes too. A `forbidden` refusal is final — never re-run it as
another author.

An approval commits the proposal's embedded event verbatim, or (with `--edit`)
the human's amended version. **Do not re-run the write after it is approved** —
that would create a duplicate. A batch approval is `--dry-run` then
`--plan <token>`; the token binds the set the human saw.

## Provenance: what a reader will see

Every content item carries a derived pair: **origin** (who produced it) and
**authority** (who is accountable). An agent's write that a human approves reads
`agent-authored, human-approved`; a direct agent write under `first-party` reads
`agent-authored (direct)`; a human's own write reads `human-authored`. If a
human edits your draft through `approve --edit`, the item reads
`co-authored, human-approved` and the approval keeps your draft.

Never pass `--author human` or `root` to make a write land, and never describe
an agent-written item as human-authored. The pair is derived from the proposal
and approval records, not from a field you can set — but the author field itself
is still unauthenticated until signing lands. For the same reason: `co-authored`
means a different version exists and a human attested to editing it, not that
the edit was substantial; a batch token means set membership, not deliberation;
and a human can copy agent text into their own write and launder it. Do not
over-trust the label.

## Order is part of correctness

**Content live → approve (if needed) → cite/file.** The gate does not validate
membership items, so filing a digest that is not live *succeeds* and resolves
later — or never. Cite targets must be live artifacts, and a link's claim
subject must be a live belief or value/choice fact.

## Recipes

Every write takes `--author`; every write below uses `agent` (rule 2). Under
`suggestions` each single write is refused and recorded as a proposal — that is
the expected result, not a failure.

```bash
# Read the Trunk before writing to it
bonsai --trunk projects view _root
bonsai --trunk projects check

# A file that lives outside a sync root: keep a stable handle with --uri
bonsai --trunk system --author agent arrive ~/notes/AGENTS.md \
  --uri ~/notes/AGENTS.md --kind source

# Circulate: file an existing item (proposal under suggestions)
bonsai --trunk projects --author agent link taproot notes/taproot/design.md

# A belief, then cite the spans that support it
bonsai --trunk system --author agent believe "The canonical description is AGENTS.md."
# `believe` prints the event hash, not the belief digest: resolve the content id
bonsai --trunk system search "canonical description" --json   # -> results[].digest
bonsai --trunk system --author agent cite <belief-digest> <artifact-digest> \
  --offset 5772 --length 38

# A keyed choice: lands directly under first-party (queues under suggestions)
bonsai --trunk system --author agent fact boot.loader choice systemd-boot \
  --reason "UEFI-only, no config regen"

# Resolve anything, get machine-readable ids
bonsai --trunk projects search "decision concept" --json
bonsai --trunk projects view bonsai_decisions/decision_concept_2026-10-25.md --json
bonsai --trunk projects fold --json

# Verify when you are done (read-only)
bonsai --trunk projects check --strict
bonsai --trunk projects verify
```

Bulk work lands directly under `first-party`; under `suggestions` it is the
human's, and you can prepare and prove it:

```bash
# Agent: queue one proposal per changed file (requires the suggestions preset)
bonsai --trunk projects --author agent sync ~/notes/bonsai_decisions \
  --uri-prefix notes/bonsai_decisions --kind decision --propose

# Agent in a first-party Trunk: the same sync lands directly
#   bonsai --trunk projects --author agent sync ~/notes/bonsai_decisions \
#     --uri-prefix notes/bonsai_decisions --kind decision

# Agent: dry-run only; report the summary to the human
bonsai --trunk projects --author agent sync ~/notes/bonsai_decisions \
  --uri-prefix notes/bonsai_decisions --kind decision --dry-run

# Human: the same command with --author human commits it
#   bonsai --trunk projects --author human sync ~/notes/bonsai_decisions \
#     --uri-prefix notes/bonsai_decisions --kind decision

# Human: bulk filing under suggestions (agents may run it under first-party)
#   bonsai --trunk projects --author human link bonsai \
#     --under notes/bonsai_decisions

# Human: unlink (under suggestions, or for a human-authored filing)
#   bonsai --trunk projects --author human unlink taproot <item> \
#     --reason replaced --text "misfiled"

# Human: approve one proposal, or the newest
#   bonsai --trunk projects --author human approve <hash>
#   bonsai --trunk projects --author human approve --last

# Human: approve a same-type batch (dry-run first; the token binds the set)
#   bonsai --trunk projects --author human approve --batch --type artifact-arrived --dry-run
#   bonsai --trunk projects --author human approve --batch --type artifact-arrived --plan <token>

# Human: decline a proposal, or review the queue interactively (approve/decline/skip)
#   bonsai --trunk projects --author human decline <hash> --text "out of scope"
#   bonsai --trunk projects --author human review
```

`link --under` matches the recorded `source_uri` prefix, not the filesystem path.
`sync` records URIs as `<directory-basename>/<relative-path>` unless you pass
`--uri-prefix`: syncing a subfolder needs `--uri-prefix <vault-relative-path>` or
its URIs will not match the vault-root convention. Keep one spelling forever —
auto-supersede and kind inheritance match it byte-exactly.

### The handle you need is not the hash that is printed

`arrive`, `believe`, and `fact` print `accepted: seq N <event-hash>`. That is the
**event** hash, not the content id, and `view` will not resolve it. Get the
content handle from a read command:

| after | get the content id |
|---|---|
| `arrive` | `view <source-uri> --json` → `.digest` (or `put <file>` first — it prints the digest) |
| `believe` | `search "<opening words>" --json` → `.results[].digest`, or `fold --json` |
| `fact` | `view <claim> --fact-kind <kind> --json` → `.claim_id` |
| `sync` | `view <source-uri> --json`, or `search --json` |

`view`, `link`, `rekind`, and `unlink` accept a source URI or a unique hex prefix;
`show` takes a digest, or `--uri` to resolve a recorded source. `cite` does not
resolve: its claim argument must be the full 64-hex belief digest or fact claim
id.

## Ten hard rules

1. **Never type or reuse a hash you did not resolve.** The `<hash>` in
   `accepted: seq N <hash>` is the event hash, not a content id. Take `digest` /
   `claim_id` from `view --json`, `search --json`, `queue --json`, or
   `fold --json`. If you computed a digest outside the CLI, prove it with
   `view <digest>` before using it. A plausible 64-hex string is the most
   dangerous input in this system.
2. **Never pass `--author human` or `root`.** Author is self-declared, so a
   wrong label is a lie in the permanent record, not a permission trick.
3. **Never run `approve`.** `queue` and report the proposal hash to the human;
   approval is theirs. (An agent that can approve its own proposal has no gate.)
4. **Live before you link or cite.** `view <ref>` first; a dead item is refused
   for cites, and silently accepted for memberships (D39).
5. **One Trunk, one root.** Register the Trunk's paths with `roots` and sync
   only those; `--exclude` anything that belongs to another Trunk. `sync` does
   not enforce this yet, so the boundary is yours to keep.
6. **Kind follows the document.** `sync`/`arrive` inherit the live document's
   kind when the URI matches; pass `--kind` for new or unclassified documents,
   `--kind-all` to force a tree. A new path has no prior kind, so a decision
   folder needs an explicit `--kind decision`.
7. **Keep the URI spelling identical, and supersede instead of withdrawing.**
   Auto-supersede and kind inheritance match the `source_uri` exactly; a
   relative/absolute switch silently breaks both. `arrive`/`sync` declare
   `supersedes` automatically and filings follow the head (D63); a
   withdraw-then-arrive has no live predecessor to chain to.
8. **Describe shape, not census.** No artifact counts in a schema: the next sync
   invalidates them. Say what the Trunk holds and how it is organized.
9. **`fact <claim> decision` is retired.** A decision is a `decision` artifact,
   or a keyed `choice` with `--reason` when the key itself is the decision.
10. **Verify, then stop.** `check` after structural work, `verify` after any
    repair, and a dry-run re-`sync` (`0 new, 0 changed`) as the final proof.

## Traps that have actually bitten

- **Event hash taken for a content id.** `accepted: seq N <hash>` is the event,
  not the artifact/belief digest; earlier agents had to re-resolve handles this
  way. Use `view --json` / `search --json`.
- **Fabricated digests.** A right-looking prefix with a wrong tail was cited
  three times and refused. Resolve, never recall.
- **Filing before liveness.** Four `_root` schemas were linked before they were
  approved; the gate accepted memberships for artifacts that did not exist yet.
- **A dead item filed silently.** `link` does not check the item's liveness;
  `view` it first if you did not just create it.
- **Withdraw-then-arrive.** `AGENTS.md` was replaced that way, so the new
  arrival had no `supersedes`, and 4 memberships had to be re-linked.
- **URI spelling drift.** Absolute vs relative paths, or a changed prefix, make
  auto-supersede and kind inheritance miss without any error.
- **Cross-Trunk sync.** 17 files belonging to two other Trunks were synced
  into `projects` and withdrawn the same day.
- **Count rot.** Three schemas were re-arrived only to fix census numbers.

## Reading the store

- `view <ref> --json` — one record with ids; the right first call for any ref.
- `search <q> --json` — field-labelled hits; `--in`, `--kind`, `--match phrase`.
- `recall <q>` — ranked candidates, never authoritative; for orientation only.
- `fold --json` — the whole state; note that belief prose is not in it, so a
  reader needs `show <digest>` for the prose.
- `graph`, `topics`, `links`, `names`, `scars`, `forks` — navigation.
- `log`, `history`, `diff`, `show` — the raw record and a blob's versions.

Read-only commands never take `--author` and never append.

## When the gate refuses

| Rejection | What it means | What to do |
|---|---|---|
| `approval-required` | your write is a proposal, recorded | report the proposal hash from `queue`; do not approve |
| `forbidden` | the Trunk's preset forbids this write | stop; do not retry as another author |
| `claim-unresolvable` | the link's subject is not a live belief/value/choice | resolve the claim id with `view` |
| `cites-unresolvable` | a cited digest is not a live artifact | arrive/approve the artifact first |
| `fact-kind-retired` | `decision` fact | use a decision artifact or `choice` |
| `fact-choice-requires-reason` | a choice without a non-empty `--reason` | supply the reasoning |
| `scar-conflict` | the claim was refuted as false | do not re-assert; cite the scar or ask |
| `approval-lineage-stale` | the proposal's target moved while it waited, or its document gained a version after it was recorded; the approval was refused and recorded | re-propose against the current head |
| `approval-batch-conflict` | two pending versions of one document or fact key; the batch refused the selected ones | approve one by hash; the rest stay queued (a proposal cannot be withdrawn) |
| `invalid-payload` | shape error | fix the named field |

A refusal is a normal, recorded outcome (exit 1), not a crash. `--author` is
required on every write and ignored on reads.

## The handoff when you are refused

Under the default `suggestions` preset, a proposable agent write (see the table
above) is refused `approval-required` and recorded as a `rejected-claim`. Nothing
has landed. Do this:

1. `bonsai --trunk X queue --json` (or `--ids`) and find the proposal whose
   embedded event is yours.
2. Report the hash and one line of intent to the human.
3. Stop. Do not approve it, and do not re-run with `--author human`.

The human runs `bonsai --trunk X --author human approve <hash>` (or `--last`),
and the event lands authored by them; the proposal record keeps you as the
submitter. Only then is the content live for citing and filing.

In a `first-party` Trunk, agent writes land directly, including `choice` and
`name` facts and the bulk helpers (`sync`, `link --under`, `track`). `bonsai
--trunk X policy` shows which preset is in force; the human sets it.

## Appendix: what a Trunk's `_root` schema carries

Each Trunk has one `schema` artifact filed at the topic `_root`. It is the
hand-off to a session that remembers nothing. Keep it short and keep it about
*shape*:

```markdown
# <Trunk> Trunk — schema

## Purpose
The question this Trunk answers, in one paragraph.

## Boundary
What belongs here and what does not, with the registered roots and any
`--exclude` patterns. Name the Trunk each excluded path belongs to.

## Shape
The topic map (a tree, not a census), the kinds in use, and where a new document
of each kind goes.

## Traps
Local conventions only: the URI prefix, a kind rule, a topic that stays isolated.

## How to act
The ten hard rules from `docs/agent-guide.md`, or a pointer to it.
```


## Session opening and closing

Open: `climb`, `view _root` (read the schema), `check`, `topics`. A Trunk with
no `_root` is uninitialised — `check` reports `store-schema-missing`; create the
root topic and its schema before writing content.

Close: `check --strict`, `verify`, and a dry-run re-`sync` that reports no
changes (the human runs the real one).
Exit codes: `0` clean, `1` a finding or a refused write, `2` bad input or an
unresolvable reference.

## Not for agents yet

- `track` / `refresh` — no roots are registered in a fresh Trunk; a track
  without a root is a dead pointer. Under `first-party`, an agent may `track`
  once a root exists.
- `mark` (sensitivity) and `policy --set` — human/root only by design.
- `withdraw` — only to correct your own write, and never to replace content.
