# Using bonsai — user guide

For a person using bonsai day to day. It walks through installing (see
[`install.md`](install.md) for detail), creating a Trunk, filing and finding
knowledge, exploring it in the viewer, and reviewing what an agent proposes.
For what bonsai is and why, see the [README](../README.md#vision); for agent
rules, see [`agent-guide.md`](agent-guide.md).

Everything below is local: there is no server, no account, and no sync. A
**Trunk** is one independent store (its own content store + event log); `search`
never crosses Trunks, so keep one subject per Trunk.

## First Trunk

```sh
bonsai plant work        # create and switch to a Trunk
bonsai climb             # list Trunks; `*` marks the current one
bonsai climb other       # switch Trunks (or pass --trunk other everywhere)
```

A planted Trunk lives under `$XDG_DATA_HOME/bonsai/<name>` (typically
`~/.local/share/bonsai/<name>`), registered in `~/.config/bonsai/trunks.json`.
A command resolves its store as: `--root <path>` (that exact path) →
`--trunk <name>` → `$BONSAI_ROOT` (that exact path) → `$BONSAI_TRUNK` → the
registry's current Trunk → `~/.bonsai/` as a last-resort default.

## A first working session

Every *data write* names its author before the subcommand — `--author human`,
`agent`, or `root`, with no default. `plant` and `climb` are registry commands
and take no author. This session was verified command by command on a fresh
Trunk:

```sh
# Topics: a DAG, so create the parent before the child
bonsai --author human topic retrieval --name "Retrieval"
bonsai --author human topic memory --name "Memory"
bonsai --author human subtopic memory retrieval

# Arrive a document, assert a belief, file the belief under the topic
mkdir -p notes && printf "Interleaving beats massed practice.\n" > notes/interleaving.md
bonsai --author human arrive notes/interleaving.md --kind note
bonsai --author human believe "mixing tasks hurts retrieval"
bonsai --author human link retrieval <belief-digest>     # from fold/view, below

# Facts are a keyed registry, latest write wins per (kind, claim)
bonsai --author human fact boot.loader choice systemd-boot --reason "UEFI-only"
```

Writes print `accepted: seq N <hash>` — that is the **event** hash, not the
content id, and later commands want the content id (a 64-hex `digest` for
artifacts and beliefs, a `claim id` for facts). Get it from a read command; add
`--full` (or `--json`) when you need the whole 64-hex digest — without it, ids
print as 12-character prefixes:

```sh
bonsai fold --full                # whole current state with full digests
bonsai view Retrieval --full      # one topic, digest, source URI, or fact
bonsai view <digest>              # or resolve an id directly
bonsai search "retrieval"         # deterministic token filter (--match phrase for literal)
bonsai recall "retrieval quality" # BM25F-ranked candidates
bonsai graph                      # topic DAG as Mermaid (also --format dot|tree)
```

Cite the evidence behind a claim — `cite` needs the **full** 64-hex digest of
both the claim and the artifact:

```sh
bonsai --author human cite <belief-digest> <artifact-digest> --offset 0 --length 36
bonsai --author human cite <claim-id> <artifact-digest>      # whole-document cite: no offset/length
```

Corrections are new events, never edits: `withdraw` a false belief (it leaves a
permanent scar), `arrive` a new version of a document to supersede the old one
(keep the exact same `--uri`), or replace a fact by writing it again. Health
checks are read-only:

```sh
bonsai verify    # hash chain + every stored blob
bonsai check     # schema conventions and lineage audit
```

## Cross-Trunk evidence

Trunks are independent stores, but a claim in one Trunk may rest on evidence
that lives in another. A cite or link pointer may then carry an optional
`trunk` key (`{trunk, hash, offset, length}`) naming a registered Trunk; a
pointer without it — or one that names your own Trunk — stays the ordinary
local pointer. Your Trunk's write gate is unchanged: nothing is ever written
to the cited store.

```sh
# Cite a span of another Trunk's artifact (target: a digest or an exact source URI)
bonsai --author human cite <belief-digest> <artifact-digest> \
  --target-trunk research --offset 0 --length 36

# Cite another Trunk in a fact: [TRUNK:]HASH[:OFFSET[:LENGTH]]
bonsai --author human fact boot.loader choice systemd-boot --reason "UEFI-only" \
  --cite research:<digest>
```

A foreign target must resolve — the cited Trunk's current head, span in
bounds, target live — and is checked twice: when the write is prepared, and
again when a queued proposal is approved. What a read reports per foreign
target (`links`, `stale-evidence`, and the viewer):

- `resolved` — the span still reads from the cited Trunk.
- `drifted-stale` — the cited version is no longer that Trunk's current head.
- `target-dead` — the target is not live there.
- `dangling` — the cited store is unreachable: `trunk-unregistered`,
  `store-missing`, or `access-denied`. Dangling, missing, and corrupt cited
  stores never create or mutate a store and never abort a plain read.

A belief whose support all lives in other Trunks folds to standing `external`
(between `substantiated` and `unsubstantiated`). Text views print foreign
targets as `trunk:short` (`trunk:hash` with `--full`).

A foreign target marked sensitive is refused on write unless a human or root
author passes `--allow-sensitive` on `cite`, `fact`, or `approve` (including
`approve --batch`); an `agent` author may never pass it. Marks stay advisory
labels: a read of a marked foreign target still shows `target_sensitivity`
and the excerpt.

A Trunk can be closed to new cites without touching its content: an optional
top-level `"citable": {"<trunk>": false}` in `trunks.json` (the flag defaults
to citable, and an empty map is omitted from the file). With it set, `cite
--target-trunk`, `fact --cite`, and `approve` refuse every new cross-Trunk
cite into that Trunk — for human and agent authors alike, with no override
(`--allow-sensitive` does not lift it). Existing cites and all reads are
unaffected, and a queued proposal whose cited Trunk was closed after it was
written is refused at approve. The refusal names the fix:

```text
Trunk "other" is not citable: set "citable": {"other": true} in the Trunk registry to allow new cross-Trunk cites
```

Health checks reach across too:

```sh
bonsai verify --cross-trunk   # also verify each cited Trunk read-only
bonsai stale-evidence         # drifted groundings, foreign rows included
bonsai stale-evidence --json --full
```

## Renamed Trunks

Renaming a Trunk does not break anything that still names it: an optional
top-level `"aliases": {"<old>": "<target>"}` in `trunks.json` maps old names to
the target Trunk. Manage it with `bonsai alias`:

```sh
bonsai alias                  # list aliases (`old -> target`)
bonsai alias old work         # add or update one
bonsai alias old --remove     # remove one
```

An alias works anywhere a Trunk name does — `--trunk old`, `$BONSAI_TRUNK`,
`climb old`, `bonsai-watch old`, and the viewer's `--trunk` and API
`source`/`source_trunk` parameters all resolve through it (`climb`'s list
still shows only real Trunks). Chains are followed and cycles are refused at
load; an alias may target an unregistered name, where it dangles until that
Trunk is replanted. `plant` and `chop` refuse an alias name — they name the
target.

New cross-Trunk pointers store the **canonical** target name, so evidence
cited before the rename keeps resolving, and the `citable` flag is read from
the canonical target. One caveat: the per-Trunk registry maps (`roots`,
`watch`, `mirror`, `citable`) are keyed by canonical Trunk names, so entries
left under an old name after a rename are ignored once the alias resolves —
move them to the canonical name.

## The viewer

```sh
bonsai-viewer --trunk work --open
```

It prints `bonsai-viewer listening on http://127.0.0.1:4321/` and stays in the
foreground; without `--open`, visit the URL yourself. What you get:

- **Landing page:** one card per Trunk with its topic/artifact/belief/fact
  counts, policy, purpose, and current mark.
- **Rail:** the Trunks on the left, each with its purpose line; switch by
  clicking or by number key.
- **Graph:** a layered topic graph; click a node to focus a radial local
  neighborhood around it. Topics render as rings, items as dots, `see-also`
  edges dashed.
- **Detail panel:** a topic's subtopics and members, a fact's claim and value,
  an artifact's or belief's body with kind/standing badges and its digest,
  source URI, author, and event number.
- **Filter:** narrows nodes by label (it is not full-text search — use
  `bonsai search`/`recall` for that).
- **Foreign targets:** a cite into another Trunk is its own external node,
  badged with the Trunk name. Its detail shows the resolution status and any
  sensitivity mark plus the excerpt, and loads the content from the cited
  Trunk; dangling and target-dead targets show a placeholder. `--root` mode
  has no Trunk registry, so external content is unavailable there.

The viewer is strictly read-only: loopback-only by default (`--allow-remote`
lifts the loopback check; it serves your store without authentication), `GET`
only, and no write, proposal, or approval UI.

## Working with an agent

Agents write through the CLI or the MCP server; the per-Trunk **policy** decides
what happens ([`policy.md`](policy.md) has the full table):

```sh
bonsai policy                                     # show the preset (default: suggestions)
bonsai --author human policy --set first-party    # let agent writes land directly
bonsai queue                                      # pending agent proposals
bonsai --author human approve <proposal>          # accept (also --edit, --batch, --last)
bonsai --author human decline <proposal> --text "out of scope"
bonsai --author human review                      # interactive queue review
```

Under the default `suggestions` preset, most agent writes are refused and
recorded as proposals for you to approve or decline. The agent never approves
its own work — `approve`/`decline` refuse `--author agent`. Approval commits the
proposal as-is, or with `--edit` your amended version (recorded as
co-authored). The viewer has no approval UI, so review happens in the CLI (or
with the optional OpenCode plugin; see [`../opencode/README.md`](../opencode/README.md)).

## Where to go next

- [`policy.md`](policy.md) — write gate and agent presets in full.
- [`data-safety.md`](data-safety.md) — backups, what `verify` detects and misses, recovery.
- [`agent-guide.md`](agent-guide.md) — if an agent will drive the CLI, this is its rulebook.
- [`SECURITY.md`](../SECURITY.md) — security model and private vulnerability reporting.
