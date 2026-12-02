# bonsai

An append-only, content-addressed, hash-chained event log of **artifacts**,
**beliefs**, and **facts**, from which a deterministic, model-free fold
(`view = fold(log)`) is computed. *Evidence* is a role, not a kind: an artifact
becomes evidence for a claim when a `supports` link grounds the claim in a span
of it. Memory is organized by **topics** (a DAG), never folders. taproot is the
first consumer — its arbiter reads the fold.

**Status:** the implementation is **Rust** (`rust/`, a Cargo workspace) — the
v1 substrate (identity, CAS, hash-chained log with the write-gate, the fold,
the read/write contract, verifiable checkpoints) plus the CLI, search/recall,
Trunks, the approval queue, and the note watcher, at byte-for-byte parity with
the original Python reference. The Python reference is **archived**: tag
`python-final` is its last pure-Python tree (pre-port), with an off-git tarball
in `~/backups/bonsai/`; `main` carries only the Rust sources. The CLI
(`bonsai`) keeps the full surface: a read-only `topics`/`view`/`links`/`names`
navigation layer and the `subtopic`/`see-also` verbs that author the topic DAG —
browsing and shaping a store need no second reader or program. The agent-write
gate has its approval queue (`queue`/`approve`), deterministic `search` plus
BM25F `recall` make the store usable on its own, and several independent stores —
**Trunks** — can be named and switched (`plant`/`climb`/`chop`), each with a
`check` audit of its schema conventions, and a per-Trunk agent authority preset
(`policy --set forbidden|suggestions|first-party`) decides what an agent may
write there. A reasoned `choice` fact records keyed *chosen* state with a
mandatory `reasonText`, and `forks` derives the open/closed design questions
from the topic DAG. Deferred deliberately: packing/compression, tenant
namespacing, author attestation, and the taproot integration.
(`reconcile` is not deferred — it was retired with the 2026-10-05 content
model; there is no slot layer to reconcile.)

## The model

- **Identity is content.** `sha256(bytes)`, never a path; a pointer is a
  `{hash, offset, length}` span, and the span is the atomic unit. Topic ids are
  the one deliberate exception: opaque, permanent, and not name-derived.
- **The log is authoritative; the fold is a disposable projection.** Twelve event
  types: `artifact-arrived`, `approval`, `belief-added`, `fact-added`,
  `fact-replaced`, `link`, `edge`, `withdraw`, `rejected-claim`,
  `sensitivity-mark`, `topic-create`, `policy-set`. Nothing is edited or deleted; every
  correction is an append, and every refused write is recorded as a
  `rejected-claim`, never dropped.
- **Artifacts carry a provenance kind** — `source` (primary material), `note`
  (human commentary), `decision` (records a choice and its reasoning),
  `schema` (guidance on how best to conceive of and interact with a scope) — optional, per arrival. The kind
  is what keeps "the paper"
  and "your notes about it" distinguishable without splitting tiers. A kind can
  be changed without touching identity: `rekind` appends a kind-carrying arrival
  and the fold takes the latest one (D60), leaving the bytes, digest, links, and
  memberships in place.
- **A schema's scope is its membership.** A `schema` tells an agent how best to
  conceive of and interact with its scope — a topic, a Trunk, or a group of
  topics (a tree-level map filed under the group's umbrella topic); a per-job
  brief has the same shape: what the job is for and how to approach it. The
  document's location says which. The store-level schema is the one linked to
  the conventional root topic `_root` — a name convention, not a privileged id.
  A schema is an ordinary artifact otherwise: digest identity, versions
  (`supersedes`), and `rekind` all apply.
- **Artifact versions form a declared lineage.** An arrival may name the
  version it replaces (`supersedes`); the fold derives the **current** head and
  the successor map, so withdrawing a successor restores its predecessor with
  no write. `arrive` and `sync` declare it automatically when a source URI's
  bytes change (`--no-supersede` opts out). A self-reference is refused
  (`supersedes-self`).
- **Links and claim strings surface in the fold.** Every live link carries its
  relation, its span target, and the target artifact's kind, so a reader can
  prefer source-grounded chains without touching the log; facts carry their
  claim string alongside the claim id.
- **Trust is derived, never stored.** A belief's standing is a pure function of
  its live links: at least one live `supports` → *substantiated*; no links →
  *hypothesis*; links but no live support → *unsubstantiated*. Refuting or
  withdrawing an artifact moves a belief to *unsubstantiated* without writing
  anything to the belief itself.
- **Facts are the keyed registry** — `value` / `choice` / `membership` /
  `name` / `track`. Latest wins per `(kind, claim key)`, with replacement
  history in the log. A `value` fact records *observed* state and must cite a
  live artifact; an agent may propose one (queued by default, direct under
  `first-party`), and the required cite keeps the proposal evidence-bound. A
  `choice` fact records *chosen* state and must carry a non-empty `reasonText`
  (cites optional); `track` is an organizational flag (`value: true`) naming a
  watched source URI. `decision` is retired from the fact kinds (D86) and kept
  only as a read alias; a decision is an artifact.
- **Tracking is a fact; mirroring is mechanical.** A live `track` fact marks a
  source URI as watched; `refresh` copies changed bytes as ordinary
  `artifact-arrived` events authored by **`system`** — a side-channel actor
  outside the `root > human > agent` ladder with exactly that one capability.
  It may not restamp a kind or re-parent another document's version. An agent
  may *propose* a track through the approval queue, but never mirrors.
  `untrack` withdraws the tracking fact and leaves every version live; disk
  staleness is a read-side report (`tracked`), never a fold field.
- **Withdrawal is one event** — `{target, reason: replaced|false, reasonText?}`
  — reason mandatory, targeting any earlier event, and monotonic: the gate
  rejects a withdraw of a withdraw or of a `rejected-claim` (the audit scar is
  not revocable); recovery is a fresh add and the scar remains.
- **A refuted belief leaves a scar.** `withdraw --reason false` on a
  `belief-added` derives a permanent *refuted scar*: the gate refuses a later
  assertion of the same content or the same claim key (`scar-conflict`,
  recorded as a `rejected-claim`), so a refutation cannot be undone by a fresh
  assertion. The one declared reversal is `belief-added.rescinds: <scarred
  event>` (CLI: `believe ... --rescinds`); it is accepted and linked from the
  scar, but the scar stays and a later plain re-assertion is refused again.
  Scars are beliefs-only (facts follow `fact-replaced`), and matching is
  literal and deterministic — the analyzer's token bag, not a paraphrase
  judgement, which stays a reader-side call.
- **A belief may name what it supersedes.** `belief-added.supersedes` is an
  optional back-pointer to the belief it replaces; the fold marks the **current**
  head — the belief no live belief supersedes — so "what is my current claim
  here, and what did it replace?" is answerable from the fold alone. Retirement
  (`withdraw`) and succession stay separate acts, and identity stays content:
  nothing is versioned under a name.

## Invariants

1. Identity is `sha256(bytes)`, never a path (C1).
2. The log is authoritative; the fold is deterministic and rebuildable — same
   log in, same picture out (C2).
3. **No fold invokes a model** (C3): a model may run once, at write time; an
   event is a frozen answer. The fold only reads — it emits structure, bytes,
   and integrity, and never ranks.
4. Trust is derived, never stored (D14).
5. **A reading has no power to amend the record** (D24). taproot relays writes
   and holds no write authority: the model authors, taproot forwards, and
   bonsai's gate decides what lands. "The model has no other path to the
   record" is a deployment contract (B1), enforced by how the system is
   deployed — not by this library.
6. The chain is tamper-**evident**, not tamper-proof. `verify()` recomputes
   every link and compares the chain to an out-of-band head anchor
   (`<store>/log.db.head`), so a reordered or missing middle event *and* a
   truncated tail are caught; `verify(blobs=True)` — what the CLI runs — also
   re-hashes every artifact and belief blob. Defending against a full
   consistent rewrite of the log *and* its anchor is the deferred attestation
   work (T3).

## Layout

A Cargo workspace (`rust/`) whose crates form a one-way stack — a crate may
depend on the ones above it, never back out (`rust/crates/*/Cargo.toml`
enforces it):

```
substrate <- projection <- retrieval <- bonsai
```

| Path | What it is |
|---|---|
| **`rust/crates/bonsai-substrate/`** | what a memory is made of on disk |
| `src/identity.rs` | sha256, canonical JSON, `Span`, claim ids |
| `src/cas.rs` | content-addressed blob store (pluggable backend seam) |
| `src/events.rs` | the event model and structural validation |
| `src/authority.rs` | the authority ladder, default write policy, and presets |
| `src/log.rs` | the hash-chained log and the write-gate |
| `src/trunk.rs` | named, fully independent stores (the registry + switching) |
| `src/text.rs` | shared text/tokenizer primitives |
| **`rust/crates/bonsai-projection/`** | `view = fold(log)` and what is derived from it |
| `src/fold.rs` | the deterministic projection |
| `src/checkpoint.rs` | verifiable fold snapshots (a cache outside the log) |
| `src/schema.rs` | derives a topic's schema document from its filings (lineage-head aware) |
| `src/conventions.rs` | the read-only schema-convention and lineage audit behind `check` |
| `src/graph.rs` | the topic DAG rendered as Mermaid or Graphviz DOT |
| `src/kgraph.rs` | the full knowledge graph (topics, artifacts, beliefs, facts) as typed nodes + edges |
| `src/forks.rs` | the derived open/closed design-fork view (D89) |
| `src/batch.rs` | batch-approval plan-token logic |
| **`rust/crates/bonsai-retrieval/`** | terms in, candidates out |
| `src/text.rs` | the tokenizer and `ANALYZER_VERSION` — one definition of a term |
| `src/corpus.rs` | one record walker, the field vocabulary, corpus statistics |
| `src/search.rs` | deterministic, model-free text search over the fold (filter, not ranker) |
| `src/recall.rs` | BM25F ranking: candidate generation, never an answer |
| **`rust/crates/bonsai/`** | the facade + CLI |
| `src/lib.rs` | the read/write contract facade (a consumer's only import) |
| `src/ops.rs` | the operations layer |
| `src/cli/` | `mod`/`common`/`resolve`/`format`/`read`/`write` — parser/dispatch plus the layered command modules |
| `src/pyjson.rs` | Python-compatible JSON output formatting (byte-parity) |
| `src/main.rs` | the `bonsai` binary |
| **`rust/crates/bonsai-watch/`** | the event-driven note-mirror watcher (`bonsai-watch`) |
| **`rust/crates/bonsai-viewer/`** | the read-only interactive knowledge-graph viewer (`bonsai-viewer`): an embedded single-page app + tiny JSON API over the facade |
| **`opencode/`** | optional OpenCode TUI plugin: review and approve the queue in-terminal (outside the workspace, no build step) |

## CLI

For an agent driving the store, start with [`docs/agent-guide.md`](docs/agent-guide.md)
— the model in one screen, the write order, ten hard rules, recipes, and the
rejection table. The block below is the human quickstart.

```sh
bonsai --help                          # or, from rust/: cargo run --release --
bonsai plant work                      # create an independent store, switch to it
bonsai plant personal                  # a second Trunk, fully separate
bonsai climb                           # list Trunks; the current is marked
bonsai climb work                      # switch to a Trunk
bonsai --trunk work search ...         # target one Trunk without switching
bonsai --author human arrive paper.pdf --uri work/paper.pdf
bonsai --author human rekind <digest> source   # change the kind, keep the identity
bonsai --author human believe "mixing tasks hurts retrieval"
bonsai --author human cite <belief-digest> <artifact-digest> --offset 0 --length 120
bonsai --author human withdraw <digest> --reason false --text "misread the source"
bonsai --author human believe "friday deploys are safe" --rescinds <scarred-event>
bonsai scars                            # refuted claims and their declared reversals
bonsai --author human mark <digest> --level high
bonsai --author human topic retrieval --name "Retrieval"
bonsai fold                            # the picture for eyes; --json for machines
bonsai graph                           # the topic DAG as Mermaid (Obsidian renders it)
bonsai graph --format dot              # Graphviz DOT, for `dot -Tsvg`
bonsai graph --format tree             # plain-text tree, no renderer needed
bonsai-viewer --trunk projects --open  # interactive web view of the full knowledge graph
bonsai-viewer --root ./.bonsai         # or point at a store directly; loopback only
bonsai --author human fact boot.loader choice systemd-boot --reason "UEFI-only, no config regen"
bonsai forks                           # open/closed design questions, derived from `forks`
bonsai log --tail 20
bonsai verify
bonsai check                            # audit schema conventions
bonsai policy                           # show the Trunk's agent preset
bonsai --author human policy --set first-party   # agent scratch: no queue
bonsai --author human policy --set suggestions   # the default (agent proposals)
bonsai --author human policy --set forbidden     # refuse agent writes outright

bonsai topics                              # topic list: names, counts, parents
bonsai review-topics                       # live agent-created topics (--all adds withdrawn)
bonsai view Retrieval                      # one topic: parents, subtopics, linked items
bonsai view 1caf14331fd8                   # one belief/artifact by digest prefix
bonsai view paper.count --fact-kind value  # one fact: value, cites, replacement history
bonsai view papers/clm.txt                 # one artifact by recorded source URI
bonsai links <claim-or-artifact>           # live links in/out, with the cited text
bonsai show <digest>:0:120                 # the exact cited span
bonsai show --uri papers/clm.txt           # the latest live version of a source
bonsai names                               # the name registry
bonsai names Retrieval                     # resolve a name to its id

bonsai --author human subtopic memory agent-memory  # make one topic a subtopic of another
bonsai --author human see-also retrieval memory     # relate two topics as peers
bonsai edges                               # live edges + their event hashes
bonsai edges memory                        # edges touching one topic

bonsai --author human link retrieval <digest>       # link an item into a topic
bonsai --author human link bonsai --under notes_directory/bonsai_decisions  # file a subtree
bonsai --author human unlink retrieval <digest> --reason false  # remove that link

bonsai queue                                # agent proposals awaiting approval
bonsai queue --all --json                   # pending + approved history, for machines
bonsai queue --type artifact-arrived --ids  # bare hashes, for scripts
bonsai --author human approve <proposal>    # accept it (re-runs the gate) and link it
bonsai --author human approve --uri work/paper.pdf   # by the document it carries
bonsai --author human approve --last        # the newest pending proposal
bonsai --author human approve <proposal> --edit edited.md --note "tightened"  # co-authorship
bonsai --author human approve --batch --type artifact-arrived --dry-run   # plan + token
bonsai --author human approve --batch --type artifact-arrived --plan <token>  # approve the plan

bonsai --author human decline <proposal>              # reject it; leaves the queue
bonsai --author human decline <proposal> --text "out of scope"  # with a reason
bonsai --author human review                         # interactive approve/decline/skip

bonsai search retrieval                     # find records containing a token
bonsai search "retrieval quality"           # every token, in any order
bonsai search "retrieval quality" --match phrase   # the literal string (old behavior)
bonsai search "retrieval quality" --any     # either token
bonsai search retrieval --in belief --json  # narrow the type, full ids for machines
bonsai search retrieval --kind schema       # only schema artifacts
bonsai search retrieval --origin agent --approved  # only human-approved agent work

bonsai recall "retrieval quality"           # rank candidates by BM25F
bonsai recall "retrieval quality" --all     # only records with every token
bonsai recall compression --kind note --json  # scores, matched terms, corpus size

bonsai --author human sync ~/notes_directory --kind note --exclude "agent_research/*"  # commit note versions
bonsai roots add notes_directory ~/notes_directory          # a per-Trunk source root
bonsai --author human track ~/notes_directory/design/x.md   # mark + mirror one note
bonsai tracked --stale                                      # drift against the disk
bonsai --author system refresh                              # the timer's command
bonsai --author human untrack notes_directory/design/x.md --reason false
bonsai history notes_directory/design/x.md                   # a source's version history
bonsai show <digest> --out x.md                              # restore any version
bonsai diff <digest-a> <digest-b>
```

A write states who is writing — `--author human|agent|root`, given *before* the
subcommand. There is no default, so authority is never assumed silently. Reads
ignore it. (The author is unauthenticated until attestation lands, T3.) What an
agent may write is per Trunk: `policy` selects `forbidden`, `suggestions` (the
default — agent writes are proposals), or `first-party` (agent writes land
directly). Even under `first-party`, an agent may withdraw or supersede only its
own writes; `approval`, `sensitivity-mark`, and `policy-set` stay human/root.
Topic creation is the one exception to the proposal rule: an agent may create a
topic directly (the index is not a gate), and `review-topics` surfaces the
agent-created topics for a human to review and tidy (live topics by default;
`--all` also shows withdrawn history).

A write the gate refuses prints `rejected: <reason>` to stderr and exits `1` — a
normal, recorded outcome, not an error. Exit codes: `0` ok; `1` a refused write
or a failed check; `2` bad input or an unresolvable reference; `70` an
unexpected failure. Command output goes to stdout; refusals and errors to
stderr.

`topics`, `view`, `links`, and `names` are read-only views over the fold — the
CLI is the reader, so nothing else is needed to browse a store. `view` accepts
a topic id or name (case-insensitive), a digest or unique digest prefix, a fact
claim, or a recorded source URI. A 64-hex reference can be a digest and a fact
claim id at once, so `--type` pins the record type and `--fact-kind` separates
two facts sharing one claim key. Every navigation command has `--json` for a
machine reader (JSON always carries full ids; `--full` only widens the
human-readable text). `show` takes `HASH:OFFSET[:LENGTH]` — the same grammar as
`--cite` — or `--uri`, so the exact text behind a link is one command away.

`graph` renders the topic DAG — the `subtopic` hierarchy and `see-also` peers —
as Mermaid (default), Graphviz DOT, or a plain-text tree. It is a picture of the
fold, not a new store: read-only, deterministic, and regenerable. Node labels
are topic names (a truncated id when a topic has none; `--full` shows the whole
id); `see-also` is one undirected dotted edge per pair; a withdrawn child or
peer shows up as a `(missing)` stub rather than a silent gap — though an edge
whose subtopic parent was itself withdrawn is absent from the fold, so `edges`
is the event-level truth. Mermaid output is raw — no markdown fence — so paste
it into a fenced `mermaid` block in Obsidian, or pipe it:
`bonsai graph | mmdc -i - -o graph.svg`. For Graphviz's layout,
`bonsai graph --format dot | dot -Tsvg > graph.svg`. `--format tree` needs no
renderer at all: an indented tree with repeated nodes marked `(shared)`, a
historical cycle marked `(cycle)`, and the `see-also` pairs listed under
`peers:` — the quick terminal glance, while Mermaid/DOT remain the full
picture.

`subtopic <parent> <child>` and `see-also <a> <b>` author the topic DAG; both
arguments resolve id-first, then by unique name. `edges [<topic>]` lists live
edge events with their event hashes — removal is
`withdraw <hash> --reason replaced|false`, so every removal records a reason.
An edge whose topic was withdrawn is marked `(orphaned)`. Re-adding an edge is
allowed: the fold shows one relationship, `edges` shows every event.

`forks` derives the design register's open questions from the same DAG: the
**subtopics of the topic named `forks`** are the forks, and a fork is **closed**
when a decision artifact is filed under it (membership), **open** otherwise. Only
a `decision` *document* closes a fork — a `choice` fact does not, because a fork
is closed by a recorded choice with its reasoning in a document. Status is
computed from the fold and never stored, so the ledger's open-fork list can be a
generated view instead of a hand-edited table. Each closing decision reports its
author (a human commitment reads differently from an agent-authored one). An
ambiguous `forks` name is refused, not guessed; `--json` for a machine reader and
`--full` for whole digests.

`link <topic> <item>` records membership. The item resolves like a read
reference — an artifact or belief digest, a unique prefix, a source URI, or a
`value`/`choice` fact claim id (or a legacy `decision`). A full digest is checked against the live
fold, so a dead or unknown handle is refused rather than filed. `unlink <topic>
<item> --reason replaced|false` withdraws **every** live membership event for
the pair; withdrawing only the newest would let an older duplicate resurrect
the link, since facts are latest-wins. A URI names the document, so `unlink`
reaches a filing made before a version change; a digest stays version-scoped.
Both commands resolve the topic id-first, then by unique name. A membership
link is independent of the topic hierarchy: `link` does not create a subtopic,
and `subtopic` does not link an item.

`link <topic> --under P [--under Q] [--except X] [--dry-run]` files every live
document under a source-URI subtree in one command. It is driven by recorded
arrivals, never the disk: nothing is arrived, a document that was never synced
is invisible, and a re-run is a no-op. `--under` matches by path component
(`taproot` does not match `taproot_business`), `--except` carves out a subtree,
and `--dry-run` shows the would-link set. One membership is written per
document at its current head; duplicate URIs carrying the same bytes share one.
A run whose every selector matches nothing after `--except` exits 2; a mixed
run warns and files the rest. `--author agent` is refused for the bulk form,
because one command would queue N proposals.

The evidence relation is the separate `cite` verb: `cite <claim> <artifact>
--offset N --length M [--relation supports|contradicts]` appends a `link` event
grounding a belief, value-fact, or choice-fact claim in a span of an artifact. The vocabulary
is deliberate — an item is *linked into* a topic (a membership fact), while a
claim *cites* a span (a `link` event).

A filing follows the **document**, not the snapshot: the topic lists an
artifact at its current lineage head (annotated `(filed as <digest>)` when the
raw fact names an older version), and `misc` covers a whole lineage once any
version is filed. A citation stays bound to the version it cites — the fold
reports `stale supports` when that version is no longer current.

An agent write the policy gates — an artifact arrival (of any kind), a belief,
a link, a `see-also` edge, a membership fact, or a `choice` fact (proposal-only
at every preset, including `first-party`) — is refused (`approval-required`)
and **recorded** as a
`rejected-claim` proposal carrying the event and its submitter. The refusal
names the proposal and the command that resolves it, so no `queue` lookup is
needed.

`queue` lists outstanding proposals; `--type` narrows by the embedded event type,
`--uri PREFIX` by the artifact's recorded source URI, `--limit N` caps the list,
and `--ids` prints bare proposal hashes for scripts. `queue --all` adds approved
history.

`approve` resolves a proposal by exactly one of: the proposal hash (a unique
prefix works), `--uri <source_uri>` (exact, or a unique suffix), `--digest <hex>`
(the artifact or belief digest, a unique prefix works), or `--last` (the newest
pending proposal). `--uri` and `--digest` match pending proposals only.

`approve` re-submits the proposal as the human (or root) and, only if the gate
accepts it, appends an `approval` event linking the proposal to the accepted
event. The approval is the record of who is accountable: the fold derives each
content item's **origin** (who produced it: `human`, `agent`, `co-authored`,
`system`) and **authority** (who is accountable: `human`, `root`, `direct`,
`none`) from the proposal, the approval, and the event's author. `view` and the
`--json` reads show the pair; `search --origin` and `--approved`/`--unapproved`
filter on it.

`approve --edit <file>` records **co-authorship**: the accepted event keeps the
proposal's identity (source URI, fact claim/kind, belief lineage) but carries
the human's bytes, and the approval names the draft. The optional `--note` (max
200 characters) is a short attestation. A rekind proposal is never editable.

`decline` closes a pending proposal without applying it: it appends a
`proposal-declined` event (human/root only), records the reviewer, and removes
the proposal from the queue. `review` walks the queue interactively — each item
shows its type and a content excerpt, and `a`/`d`/`s`/`q` approves, declines,
skips, or quits. Declined proposals surface under `queue --all` with
`status: declined`.

For a **fact** proposal (`value`/`choice`), the file is not prose but UTF-8 JSON
holding the content triple — `{"value": ..., "reasonText": ..., "cites": [...]}` —
with `claim` and `kind` copied from the proposal (naming either in the file is
refused, not ignored). The file is the *complete* new content, matching the
prose path: a field you omit is absent, never inherited from the proposal, so
there is no ambiguity about how to remove a value or a cite. Organizational
facts (`membership`/`name`/`track`) carry no content beyond their claim and are
approved verbatim.

`approve --batch --type <content-type>` approves a set of same-type proposals
verbatim. `--dry-run` prints the plan and a `batch` token; `--plan <token>`
refuses if the pending set changed between the two, so a proposal added after
the human read the plan cannot be swept in. The token also covers which
selected proposals are in conflict, so resolving a sibling between the two
forces a fresh dry run rather than letting the plan silently land it. Each item gets its own approval
carrying the shared token and the planned size; `check` audits the grouping.
A batch refuses two pending versions of one document (or two fact proposals for
one key) rather than minting a fork or overwriting a value; the dry-run names
the conflict and the refusal is recorded (`approval-batch-conflict`). Approve
one by hash; the rest stay queued. A proposal cannot be withdrawn (a
`rejected-claim` is not revocable), so approving a sibling later is a
deliberate second version: an artifact fork (`check` reports `document-fork`)
or a fact overwrite.

An agent can queue a tree without committing it: `sync <dir> --propose`
(requires `--author agent` and the `suggestions` preset) records one proposal
per changed file, dedupes against the pending set, and reports how many blobs it
cached. The human then reviews `queue` and approves with `--batch`.

Approval is not a bypass: a proposal whose target was withdrawn in the meantime
fails when the gate re-runs and stays queued. An approval is also refused
(`approval-lineage-stale`) when its target moved while it waited: a declared
`supersedes` whose target has another live successor, or a no-`supersedes`
arrival whose document gained a version after the proposal. Re-propose against
the current head.

**The pair is structural, not authenticated.** Until signing lands (T3),
`--author` is self-declared: an agent that passes `--author human` can write a
confident, false label. Specifically:

- `co-authored` proves a different version exists and a human attested to
  editing it — not who typed which character, and not that the edit was
  substantial.
- A batch token proves set membership, not deliberation.
- A human can launder agent text by writing it as their own; exact-digest
  matching catches only the lazy case.
- A `root` write reads as `human` origin; the root level is in `authority`.
- The mirror's versions carry `authority: none`; a consumer filtering on
  authority drops exactly the versions `refresh` keeps current.

Do not treat provenance as a security control.

`search <query>` finds records whose text matches the query — belief prose,
artifact prose and source URIs, fact claims, values, and choice reasons, topic
ids and names —
and reports each hit with the field that matched and a snippet. It is still a
**filter, not a ranker**: results come back in a fixed order (type, then most
recent first), and nothing on the read path calls a model.

By default the query is tokenized and **every token must appear somewhere in the
record**, in any order: `search "retrieval quality"` finds "the quality of
retrieval". Tokens may be split across fields, so prose saying `quality` plus a
URI saying `retrieval` matches. Words split on punctuation and underscores, so
`paper.count` is two tokens and `snake_case` names are searchable by their parts.
`--match phrase` restores the original whole-query substring behavior (and is the
only mode in which `--case-sensitive` means anything); `--any` relaxes the
default all-tokens rule to any token. A query with no analyzable tokens (CJK, or
just `--`) falls back to phrase matching rather than silently finding nothing.
`--in TYPE` narrows the scope, `--kind KIND` narrows artifacts by provenance
kind (repeatable, and artifact-only by implication), `--origin ORIGIN` filters
by the derived origin (`human`, `agent`, `co-authored`, `system`),
`--approved`/`--unapproved` filters on whether an approval names the record,
`--limit` caps it, and `--json` gives full ids and the provenance pair.

`recall <query>` is the ranked arm, and it is a different contract: it reports
candidate records ordered by **BM25F** score, and it is deliberately not
authoritative. Each result carries its score and the terms that matched, so a
reader can see *why* it ranked. Ranking is arithmetic over the same text
`search` reads — no model, no network — and stats are computed over the filtered
corpus, so scores are comparable within one filter, not across filters. Default
is any-token (that is what makes ranking meaningful); `--all` requires every
term. `--json` also reports `analyzer_version`, the scoring parameters, and the
corpus size, so a ranking can be reproduced. Treat the output as candidate
generation: resolve each hit through `fold` for standing, sensitivity, and
citations, and let the reader judge relevance. Deleting any future index must
change `search` by nothing and `recall` by nothing; that equality is the
correctness test for indexing, not a performance claim.

There is no index today: a full BM25 pass costs about 70 ms on a 250-document
Trunk, so an index would be a cache with an invalidation story and no measured
benefit. If one is ever added it slots behind `recall`, never behind `search`.

`check` audits schema conventions and declared-lineage integrity over the fold —
read-only and model-free, like `search`. It reports a schema filed in no live
topic, a topic carrying two schema documents, a head whose kind drifted away
from `schema`, a store with no root-topic (`_root`) schema, a `supersedes`
that names a digest which is not live (never arrived or withdrawn), a source URI
with more than one current head (`document-fork`), a live `choice` fact whose
reasoning no link grounds (`choice-uncited`), and — when the log is
available — batch grouping claims that no longer recompute or mix event types.
Findings
are sorted (errors, then warnings, then code, then subject); an error (or any
finding under `--strict`) exits `1`. `check` never reads content, so whether a
schema is *accurate* stays a reader's judgment. `--topic REF` scopes
the report to one topic's schema state — a single schema, an ambiguity, or
`topic-schema-missing` — and excludes the store-wide findings.

`plant <name>` creates and registers a **Trunk** — a fully independent store
with its own CAS and log, the way an Obsidian vault is a separate container of
notes. `climb` lists Trunks or switches the current one; `chop` unregisters one.
`chop --delete --force` permanently removes the store: it first prints the
resolved path and the store's event count, and a bare `chop --delete` is refused
without `--force`. It is guarded against home, `/`, symlinks, and non-stores.
`--trunk <name>` targets a Trunk for one command, and
`BONSAI_TRUNK` does it ambiently; `--root` still points at a store directly.
`--trunk` overrides both `BONSAI_ROOT` and the current Trunk, but `BONSAI_ROOT`
(a store *path*) still outranks the registry's current Trunk — an explicit path
wins over the switch; use `--trunk` to reach a Trunk past an ambient
`BONSAI_ROOT`. Trunks share nothing: a search in one never sees another, and
deleting one cannot touch another. Resolution refuses a missing Trunk rather than silently
creating it. This is deliberately *not* multi-tenancy, and cross-Trunk search is
out of scope — that is a reader's job.

A Trunk's agent authority is independent too. `policy` shows the current preset;
`policy --set <forbidden|suggestions|first-party>` records a `policy-set` event
(root/human only; an agent's attempt is queued). A preset moves only the agent's
own write rows — never `approval`, `sensitivity-mark`, the `system` mirror, or
any human/root row — and an agent may withdraw or supersede only content it
authored. `suggestions` is the default, `forbidden` refuses agent writes, and
`first-party` is agent scratch.

`sync` walks a directory and records every changed file byte-for-byte as
artifacts (dotfiles skipped; default glob `*.md`; dedupe comes from the log, so
unchanged bytes record nothing — unless the last arrival was withdrawn, in
which case the bytes are re-arrived, a fresh add that leaves the withdraw and
its scar in the log). It is manual by design — run it at
checkpoints; the same command on a timer would make it automatic. `--kind`
classifies new or unclassified documents: `source` for primary material,
`note` for your own commentary, `decision` for choices and their reasoning, `schema` for
guidance on how to conceive of and interact with a scope. A changed version inherits its document's kind, so
`--kind` no longer re-stamps an already-classified document; `--kind-all`
forces a kind across every document in the tree, including a kind-only arrival
for an unchanged file. `arrive` takes `--kind` per file, where it is explicit
intent and wins over inheritance; `rekind` remains the per-document verb.
`--no-supersede` opts out of the automatic lineage declaration; a changed file
then lands as a second current head, which `check` reports as `document-fork`.

`track <path-or-uri>` marks a source as watched and mirrors its current bytes.
A per-Trunk `roots` map (`roots add <label> <path>`) turns an absolute path into
the recorded `<label>/<relpath>` URI and a recorded URI back into a path; a path
under no registered root is refused with a hint. A `track` fact is
organizational (`value: true`), so it never enters `misc` or the ranking corpus.
`refresh` mirrors changed tracked sources only, as `--author system` — a
mechanical copy, not an agent write. The gate admits it only for a live-tracked
URI, with a kind inherited from the document and a `supersedes` restricted to
that same document's versions. `tracked` is the read-only drift report:
`current` / `behind` / `source-gone` / `moved` (`--deep`) / `unresolvable` /
`no-version` / `ambiguous`; it never writes. `untrack <uri> --reason ...`
withdraws every live tracking fact for the URI; the versions stay live and
citable. The systemd units in `contrib/systemd/` run `refresh` on a timer; they
are not enabled by this repository.

`withdraw` revokes an earlier event: pass a live artifact or belief digest (it
resolves to that content's live event) or a raw event hash — `log --full` shows
those, and facts, links, edges, and sensitivity marks have no digest to pass
instead. `--reason` is mandatory (`false` to refute, `replaced` when a later
write supersedes); `--text` is the stated reason. A withdraw of a withdraw is
refused (the scar is not revocable).

A `withdraw --reason false` on a **belief** creates a refuted scar. The gate
then refuses any later `belief-added` whose content digest or claim key matches
the scarred claim (`scar-conflict`, recorded as a `rejected-claim`), so a
refutation cannot be quietly undone. `scars` lists them (`--json` for machines,
`--full` for full ids); the one declared way back in is
`believe ... --rescinds <scarred belief event hash>`, which is accepted, shown
as a reversal on the scar, and does not lift the scar — a later plain
re-assertion is refused again. `rescinds` must name the **latest** verdict on
that claim: if a reversal was itself refuted, the older scar no longer admits
the claim (`rescinds-not-latest`). Matching is literal (the analyzer's token
bag); a paraphrase is a new claim deterministically, and judging one is a
reader-side call, not the fold's.

`mark` records a hash-bound **sensitivity mark** on a content digest (`--level`
optional). It is human-authored, inherited by the claims resting on the marked
content, and removed only by withdrawing its event hash — root-only.

The store lives in `~/.bonsai/` by default (`--root` or `$BONSAI_ROOT` to
override) and is created owner-only (0700 directory, 0600 files): fact values
sit inline in the log and refused writes are recorded verbatim, so it is not
meant to be shared. `show --out` restores a blob owner-only (0600) as well, and
refuses a symlinked destination. Writes print `accepted` or the gate's rejection reason;
`--author agent` is a good way to watch a suggestion get refused and recorded.

## Dev

The Cargo workspace lives in `rust/`:

```sh
cd rust
cargo build --release            # binary at rust/target/release/bonsai
cargo test                       # workspace tests, incl. the conformance gates
cargo clippy --all-targets       # lints
```

`conformance/` holds language-neutral golden vectors emitted by the archived
Python reference; the Rust `conformance.rs` gates replay them byte-for-byte.
`docs/agent-guide.md` is the agent-facing CLI guide. The design rationale lives
in the local notes vault (`notes_directory/`); this README is the operational
statement.
