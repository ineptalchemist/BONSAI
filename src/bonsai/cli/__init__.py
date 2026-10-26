"""The command-line interface: drive a bonsai store from the shell.

Thin by design. The consumer surface is ``Contract``: ``fold``, ``fold --json``
(via ``fold_json``), ``resolve`` (``show``/``diff``), ``verify``,
``head_hash``/``checkpoint``, and the two write ops go through it, so a command
can never do anything the write-gate would not allow. ``log``, ``history``, and
``sync`` read the raw log instead — operator tooling *over the log itself*
(event listing, full version history, arrival dedupe), which the fold does not
carry; ``view`` and ``links`` do the same for a fact's replacement history and
an artifact's version list. Writes print ``accepted`` or the gate's rejection
reason; ``fold`` renders the picture for eyes (``--json`` for machines), and
``graph`` renders the topic DAG as Mermaid, Graphviz DOT, or a plain-text tree.

The command surface is split by concern: ``common`` (store/open/write
plumbing), ``resolve`` (reference resolution), ``format`` (text/JSON
rendering), ``read`` (read-only commands), and ``write`` (writes and
store admin). This module owns the parser and the dispatch — the one place that
knows every command.
"""

from __future__ import annotations

import argparse
import sys
import traceback

from ..retrieval.search import TYPES
from ..substrate.authority import Actor
from ..substrate.events import CONTENT_EVENT_TYPES, ArtifactKind, EventType, Preset
from ..substrate.trunk import TrunkError
from .common import EXIT_INTERNAL, EXIT_USAGE, CliError
from .read import (
    _cmd_check,
    _cmd_diff,
    _cmd_edges,
    _cmd_fold,
    _cmd_forks,
    _cmd_graph,
    _cmd_history,
    _cmd_links,
    _cmd_log,
    _cmd_names,
    _cmd_queue,
    _cmd_recall,
    _cmd_scars,
    _cmd_search,
    _cmd_show,
    _cmd_topics,
    _cmd_tracked,
    _cmd_verify,
    _cmd_view,
)
from .write import (
    _cmd_approve,
    _cmd_arrive,
    _cmd_believe,
    _cmd_chop,
    _cmd_cite,
    _cmd_climb,
    _cmd_fact,
    _cmd_init,
    _cmd_link,
    _cmd_mark,
    _cmd_plant,
    _cmd_policy,
    _cmd_put,
    _cmd_refresh,
    _cmd_rekind,
    _cmd_roots,
    _cmd_see_also,
    _cmd_subtopic,
    _cmd_sync,
    _cmd_topic,
    _cmd_track,
    _cmd_unlink,
    _cmd_untrack,
    _cmd_withdraw,
)


# The parser is the one place that names every command; the handlers live in
# read and write, with shared pieces in common, resolve, and format.
def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="bonsai",
        description="Append-only, content-addressed memory: record events, fold the picture.",
        epilog=(
            "exit codes: 0 ok; 1 a refused write or a failed check (a normal "
            "outcome); 2 bad input or an unresolvable reference; 70 an "
            "unexpected failure"
        ),
    )
    parser.add_argument(
        "--root",
        default=None,
        help=(
            "store directory holding cas/ and log.db "
            "(default: the current Trunk, else ~/.bonsai)"
        ),
    )
    parser.add_argument(
        "--trunk",
        default=None,
        metavar="NAME",
        help="use the registered Trunk NAME (see `climb`)",
    )
    parser.add_argument(
        "--author",
        choices=[member.value for member in Actor],
        default=None,
        help=(
            "who is writing: human, agent, root, or system (the mechanical "
            "mirror) — required for a write, ignored by reads"
        ),
    )
    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("init", help="create/open the store").set_defaults(handler=_cmd_init)

    put_parser = sub.add_parser("put", help="store a file's bytes in the CAS")
    put_parser.add_argument("file")
    put_parser.set_defaults(handler=_cmd_put)

    plant_parser = sub.add_parser(
        "plant", help="create and register a new Trunk (an independent store)"
    )
    plant_parser.add_argument("name")
    plant_parser.add_argument(
        "--path",
        default=None,
        help="store directory (default: ~/.local/share/bonsai/<name>)",
    )
    plant_parser.set_defaults(handler=_cmd_plant)

    climb_parser = sub.add_parser(
        "climb", help="list Trunks, or switch to one (the current Trunk)"
    )
    climb_parser.add_argument(
        "name", nargs="?", default=None, help="the Trunk to climb into"
    )
    climb_parser.add_argument("--json", action="store_true", dest="as_json")
    climb_parser.set_defaults(handler=_cmd_climb)

    chop_parser = sub.add_parser(
        "chop", help="unregister a Trunk (and with --delete --force, remove its store)"
    )
    chop_parser.add_argument("name")
    chop_parser.add_argument(
        "--delete",
        action="store_true",
        help="also delete the store directory (destructive; requires --force)",
    )
    chop_parser.add_argument(
        "--force",
        action="store_true",
        help="confirm a --delete without an interactive prompt",
    )
    chop_parser.set_defaults(handler=_cmd_chop)

    roots_parser = sub.add_parser(
        "roots",
        help="list a Trunk's source roots, or add one (roots add <label> <path>)",
    )
    roots_parser.add_argument(
        "action", nargs="?", choices=["add"], default=None, help="add a root"
    )
    roots_parser.add_argument("label", nargs="?", default=None)
    roots_parser.add_argument("path", nargs="?", default=None)
    roots_parser.add_argument("--json", action="store_true", dest="as_json")
    roots_parser.set_defaults(handler=_cmd_roots)

    arrive_parser = sub.add_parser("arrive", help="store a file and record it as an artifact")
    arrive_parser.add_argument("file")
    arrive_parser.add_argument(
        "--uri", default=None, help="source_uri to record (default: the given path)"
    )
    arrive_parser.add_argument("--mime", default=None, help="override the guessed mime type")
    arrive_parser.add_argument(
        "--kind",
        choices=[member.value for member in ArtifactKind],
        default=None,
        help=(
            "provenance kind for this arrival; overrides the document's "
            "inherited kind"
        ),
    )
    arrive_parser.add_argument(
        "--supersedes",
        default=None,
        metavar="DIGEST",
        help="the artifact version this arrival replaces (default: the latest live version of the same URI)",
    )
    arrive_parser.add_argument(
        "--no-supersede",
        action="store_true",
        help="do not auto-declare supersedes from the source URI",
    )
    arrive_parser.set_defaults(handler=_cmd_arrive)

    rekind_parser = sub.add_parser(
        "rekind", help="change an artifact's provenance kind (identity stays fixed)"
    )
    rekind_parser.add_argument(
        "ref", help="artifact digest, unique digest prefix, or source URI"
    )
    rekind_parser.add_argument(
        "kind",
        choices=[member.value for member in ArtifactKind],
        help="new provenance kind: source, note, decision, or schema",
    )
    rekind_parser.set_defaults(handler=_cmd_rekind)

    believe_parser = sub.add_parser("believe", help="record a belief (prose)")
    believe_parser.add_argument("text")
    believe_parser.add_argument(
        "--supersedes",
        default=None,
        metavar="DIGEST",
        help="digest of the belief this one replaces (a lineage back-pointer)",
    )
    believe_parser.add_argument(
        "--rescinds",
        default=None,
        metavar="EVENT",
        help=(
            "the scarred belief's full event hash this claim reverses "
            "(the latest verdict on that claim; see `scars --full`)"
        ),
    )
    believe_parser.set_defaults(handler=_cmd_believe)

    cite_parser = sub.add_parser(
        "cite", help="cite a span of an artifact as evidence for a claim"
    )
    cite_parser.add_argument("claim", help="belief digest or value/choice-fact claim id")
    cite_parser.add_argument("target", help="digest of the artifact blob")
    cite_parser.add_argument("--offset", type=int, default=0)
    cite_parser.add_argument(
        "--length", type=int, default=None, help="default: from offset to the end of the blob"
    )
    cite_parser.add_argument("--relation", choices=["supports", "contradicts"], default="supports")
    cite_parser.set_defaults(handler=_cmd_cite)

    topic_parser = sub.add_parser("topic", help="create a topic")
    topic_parser.add_argument("id")
    topic_parser.add_argument("--name", default=None)
    topic_parser.set_defaults(handler=_cmd_topic)

    subtopic_parser = sub.add_parser(
        "subtopic", help="make one topic a subtopic of another (a DAG edge)"
    )
    subtopic_parser.add_argument(
        "parent", help="the parent topic (an id, or a unique name)"
    )
    subtopic_parser.add_argument(
        "child", help="the child topic (an id, or a unique name)"
    )
    subtopic_parser.set_defaults(handler=_cmd_subtopic)

    see_also_parser = sub.add_parser(
        "see-also", help="relate two topics as peers (a symmetric edge)"
    )
    see_also_parser.add_argument("a", help="a topic (an id, or a unique name)")
    see_also_parser.add_argument("b", help="the other topic (an id, or a unique name)")
    see_also_parser.set_defaults(handler=_cmd_see_also)

    fact_parser = sub.add_parser("fact", help="record a value/choice/name fact")
    fact_parser.add_argument("claim", help="the opaque claim key")
    fact_parser.add_argument("kind", choices=["value", "choice", "name"])
    fact_parser.add_argument("value", help="parsed as a JSON scalar when possible, else kept as a string")
    fact_parser.add_argument(
        "--cite",
        action="append",
        metavar="HASH[:OFFSET[:LENGTH]]",
        help="evidence for a value fact (required) or a choice fact (optional); repeatable",
    )
    fact_parser.add_argument(
        "--reason",
        metavar="TEXT",
        help="the inline reasoning for a choice fact (required for choice)",
    )
    fact_parser.set_defaults(handler=_cmd_fact)

    link_parser = sub.add_parser(
        "link", help="link an item or a subtree into a topic (membership facts)"
    )
    link_parser.add_argument("topic", help="the topic (an id, or a unique name)")
    link_parser.add_argument(
        "item",
        nargs="?",
        default=None,
        help=(
            "artifact/belief digest, unique prefix, source URI, or "
            "value/choice fact claim id (or a legacy decision)"
        ),
    )
    link_parser.add_argument(
        "--under",
        action="append",
        default=None,
        metavar="URI",
        help="link every live document under this source URI (repeatable)",
    )
    link_parser.add_argument(
        "--except",
        action="append",
        default=None,
        dest="except_prefixes",
        metavar="URI",
        help="skip this subtree when using --under (repeatable)",
    )
    link_parser.add_argument(
        "--dry-run", action="store_true", help="show what --under would link"
    )
    link_parser.set_defaults(handler=_cmd_link)

    unlink_parser = sub.add_parser(
        "unlink", help="remove an item's link from a topic (the item is untouched)"
    )
    unlink_parser.add_argument("topic", help="the topic (an id, or a unique name)")
    unlink_parser.add_argument(
        "item",
        help=(
            "the item as linked: a digest, unique prefix, or source URI "
            "(a URI removes the document's filing across versions)"
        ),
    )
    unlink_parser.add_argument(
        "--reason",
        choices=["replaced", "false"],
        required=True,
        help="replaced (linked elsewhere) or false (linked wrongly); mandatory",
    )
    unlink_parser.add_argument(
        "--text", default=None, help="a stated reason (optional)"
    )
    unlink_parser.set_defaults(handler=_cmd_unlink)

    withdraw_parser = sub.add_parser("withdraw", help="revoke an earlier event")
    withdraw_parser.add_argument(
        "target",
        help="an event hash, or a live artifact/belief digest (resolved to its event)",
    )
    withdraw_parser.add_argument(
        "--reason",
        choices=["replaced", "false"],
        required=True,
        help="replaced (superseded by a later write) or false (refuted); mandatory",
    )
    withdraw_parser.add_argument(
        "--text", default=None, help="a stated reason (optional, but the reader surfaces its absence)"
    )
    withdraw_parser.set_defaults(handler=_cmd_withdraw)

    mark_parser = sub.add_parser(
        "mark", help="mark a content hash sensitive (human-authored, hash-bound)"
    )
    mark_parser.add_argument(
        "target", help="the content hash to mark: an artifact or belief digest"
    )
    mark_parser.add_argument(
        "--level", default=None, help="an optional level label (e.g. high, secret)"
    )
    mark_parser.set_defaults(handler=_cmd_mark)

    sync_parser = sub.add_parser(
        "sync", help="record every changed file under a directory as artifacts"
    )
    sync_parser.add_argument("directory")
    sync_parser.add_argument(
        "--include",
        action="append",
        default=None,
        metavar="GLOB",
        help="file globs to include (repeatable; default: *.md)",
    )
    sync_parser.add_argument(
        "--exclude",
        action="append",
        default=None,
        metavar="GLOB",
        help="file globs to skip (repeatable)",
    )
    sync_parser.add_argument(
        "--uri-prefix",
        default=None,
        help="source_uri prefix (default: the directory's name; empty string for none)",
    )
    sync_parser.add_argument(
        "--kind",
        choices=[member.value for member in ArtifactKind],
        default=None,
        help=(
            "kind for new or unclassified arrivals; an existing document "
            "keeps its kind"
        ),
    )
    sync_parser.add_argument(
        "--kind-all",
        choices=[member.value for member in ArtifactKind],
        default=None,
        help=(
            "record this kind on every document in the tree "
            "(kind-only arrivals for unchanged files)"
        ),
    )
    sync_parser.add_argument(
        "--dry-run", action="store_true", help="show what would be committed"
    )
    sync_parser.add_argument(
        "--propose",
        action="store_true",
        help=(
            "queue each changed file as an agent proposal (requires --author agent "
            "and the suggestions policy)"
        ),
    )
    sync_parser.add_argument(
        "--no-supersede",
        action="store_true",
        help=(
            "do not auto-declare supersedes when a file's bytes changed "
            "(an undeclared head; `check` reports document-fork)"
        ),
    )
    sync_parser.set_defaults(handler=_cmd_sync)

    track_parser = sub.add_parser(
        "track", help="mark a source as tracked and mirror it (per-Trunk roots)"
    )
    track_parser.add_argument(
        "ref", help="a path under a registered root, or a recorded source URI"
    )
    track_parser.add_argument(
        "--kind",
        choices=[member.value for member in ArtifactKind],
        default=None,
        help="kind for a new arrival (default: the document's kind, else note)",
    )
    track_parser.set_defaults(handler=_cmd_track)

    untrack_parser = sub.add_parser(
        "untrack", help="stop tracking a source (its versions stay live)"
    )
    untrack_parser.add_argument(
        "uri", help="a tracked source URI (or a unique suffix)"
    )
    untrack_parser.add_argument(
        "--reason",
        choices=["replaced", "false"],
        required=True,
        help="why tracking stops (the withdraw reason is mandatory)",
    )
    untrack_parser.add_argument("--text", default=None, help="a stated reason")
    untrack_parser.set_defaults(handler=_cmd_untrack)

    refresh_parser = sub.add_parser(
        "refresh", help="mirror changed tracked sources (the timer runs this)"
    )
    refresh_parser.add_argument("--dry-run", action="store_true")
    refresh_parser.set_defaults(handler=_cmd_refresh)

    tracked_parser = sub.add_parser(
        "tracked", help="report each tracked source's drift against the disk"
    )
    tracked_parser.add_argument(
        "--stale", action="store_true", help="only non-current sources"
    )
    tracked_parser.add_argument(
        "--deep", action="store_true", help="hash the root to detect renames"
    )
    tracked_parser.add_argument("--json", action="store_true", dest="as_json")
    tracked_parser.set_defaults(handler=_cmd_tracked)

    topics_parser = sub.add_parser("topics", help="list topics with names and item counts")
    topics_parser.add_argument("--json", action="store_true", dest="as_json")
    topics_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    topics_parser.set_defaults(handler=_cmd_topics)

    edges_parser = sub.add_parser(
        "edges", help="list live edges with their event hashes (for withdraw)"
    )
    edges_parser.add_argument(
        "topic",
        nargs="?",
        default=None,
        help="only edges touching this topic (an id, or a unique name)",
    )
    edges_parser.add_argument("--json", action="store_true", dest="as_json")
    edges_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    edges_parser.set_defaults(handler=_cmd_edges)

    forks_parser = sub.add_parser(
        "forks",
        help="list open and closed design forks, derived from the topic DAG",
    )
    forks_parser.add_argument("--json", action="store_true", dest="as_json")
    forks_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    forks_parser.set_defaults(handler=_cmd_forks)

    scars_parser = sub.add_parser(
        "scars",
        help="list refuted claims (withdraw reason: false) and declared reversals",
    )
    scars_parser.add_argument("--json", action="store_true", dest="as_json")
    scars_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    scars_parser.set_defaults(handler=_cmd_scars)

    queue_parser = sub.add_parser(
        "queue", help="list agent proposals awaiting approval"
    )
    queue_parser.add_argument(
        "--all",
        action="store_true",
        dest="show_all",
        help="include proposals that were already approved",
    )
    queue_parser.add_argument(
        "--type",
        dest="proposal_type",
        choices=[event_type.value for event_type in EventType],
        help="only proposals carrying this event type",
    )
    queue_parser.add_argument(
        "--uri",
        default=None,
        metavar="PREFIX",
        help="only proposals whose artifact source URI starts with PREFIX",
    )
    queue_parser.add_argument(
        "--limit",
        type=int,
        default=None,
        metavar="N",
        help="show at most N proposals",
    )
    queue_parser.add_argument(
        "--ids",
        action="store_true",
        help="print bare proposal hashes, one per line (for scripts)",
    )
    queue_parser.add_argument("--json", action="store_true", dest="as_json")
    queue_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    queue_parser.set_defaults(handler=_cmd_queue)

    approve_parser = sub.add_parser(
        "approve", help="approve a recorded agent proposal (human or root)"
    )
    approve_parser.add_argument(
        "proposal",
        nargs="?",
        default=None,
        help="the rejected-claim event hash (a unique prefix works)",
    )
    approve_parser.add_argument(
        "--uri",
        default=None,
        metavar="URI",
        help=(
            "single: the pending proposal for this source URI (exact, or a "
            "unique suffix); batch: only proposals whose source URI starts "
            "with this prefix"
        ),
    )
    approve_parser.add_argument(
        "--digest",
        default=None,
        metavar="HEX",
        help="approve the pending proposal for this artifact/belief digest (a unique prefix works)",
    )
    approve_parser.add_argument(
        "--last",
        action="store_true",
        help="approve the newest pending proposal (prints which one)",
    )
    approve_parser.add_argument(
        "--edit",
        default=None,
        metavar="FILE",
        help="approve with the human's edited content (records co-authorship)",
    )
    approve_parser.add_argument(
        "--mime", default=None, help="mime type for an edited artifact"
    )
    approve_parser.add_argument(
        "--kind",
        choices=[member.value for member in ArtifactKind],
        default=None,
        help="kind for an edited artifact (default: inherit the proposal's)",
    )
    approve_parser.add_argument(
        "--note",
        default=None,
        help="a short attestation recorded on the approval (max 200 chars)",
    )
    approve_parser.add_argument(
        "--batch",
        action="store_true",
        help="approve a same-type verbatim set (requires --type; see --dry-run/--plan)",
    )
    approve_parser.add_argument(
        "--type",
        dest="type",
        choices=[event_type.value for event_type in CONTENT_EVENT_TYPES],
        default=None,
        help="the one content event type a batch approves",
    )
    approve_parser.add_argument(
        "--limit",
        type=int,
        default=None,
        metavar="N",
        help="batch: approve at most N proposals",
    )
    approve_parser.add_argument(
        "--dry-run",
        action="store_true",
        help="batch: print the plan and its token without approving",
    )
    approve_parser.add_argument(
        "--plan",
        default=None,
        metavar="TOKEN",
        help="batch: the token printed by --dry-run; refuses a changed set",
    )
    approve_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    approve_parser.set_defaults(handler=_cmd_approve)

    view_parser = sub.add_parser(
        "view", help="show one topic, artifact, belief, or fact in detail"
    )
    view_parser.add_argument(
        "ref",
        help=(
            "a topic id or name, a digest (a unique prefix works), a fact claim, "
            "or a recorded source URI"
        ),
    )
    view_parser.add_argument(
        "--type",
        choices=["topic", "artifact", "belief", "fact"],
        default=None,
        help="pin the record type when a reference is ambiguous",
    )
    view_parser.add_argument(
        "--fact-kind",
        choices=["value", "choice", "decision", "membership", "name"],
        default=None,
        help="pin a fact's kind when one claim key is used by more than one kind",
    )
    view_parser.add_argument("--json", action="store_true", dest="as_json")
    view_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    view_parser.set_defaults(handler=_cmd_view)

    links_parser = sub.add_parser(
        "links", help="list the live links into and out of a belief, artifact, or fact"
    )
    links_parser.add_argument(
        "ref", help="a digest (a unique prefix works) or a value/choice-fact claim"
    )
    links_parser.add_argument(
        "--type",
        choices=["artifact", "belief", "fact"],
        default=None,
        help="pin the record type when a reference is ambiguous",
    )
    links_parser.add_argument("--json", action="store_true", dest="as_json")
    links_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    links_parser.set_defaults(handler=_cmd_links)

    names_parser = sub.add_parser(
        "names", help="list the name registry, or resolve one name to its id"
    )
    names_parser.add_argument(
        "name", nargs="?", default=None, help="a name to resolve (a topic's display name works too)"
    )
    names_parser.add_argument("--json", action="store_true", dest="as_json")
    names_parser.set_defaults(handler=_cmd_names)

    search_parser = sub.add_parser(
        "search",
        help="find records matching a query (deterministic; filter, not a ranker)",
    )
    search_parser.add_argument("query")
    search_parser.add_argument(
        "--in",
        dest="only",
        action="append",
        choices=list(TYPES),
        default=None,
        metavar="TYPE",
        help="restrict to a record type (repeatable; default: all)",
    )
    search_parser.add_argument(
        "--origin",
        dest="origins",
        action="append",
        choices=["human", "agent", "co-authored", "system"],
        default=None,
        metavar="ORIGIN",
        help="restrict to a derived origin (repeatable)",
    )
    approval_filter = search_parser.add_mutually_exclusive_group()
    approval_filter.add_argument(
        "--approved",
        dest="approved",
        action="store_true",
        default=None,
        help="only records an approval names",
    )
    approval_filter.add_argument(
        "--unapproved",
        dest="approved",
        action="store_false",
        default=None,
        help="only records with no approval",
    )
    search_parser.add_argument(
        "--kind",
        dest="kinds",
        action="append",
        choices=[member.value for member in ArtifactKind],
        default=None,
        metavar="KIND",
        help="restrict to an artifact provenance kind (repeatable; implies artifacts only)",
    )
    search_parser.add_argument(
        "--match",
        choices=["terms", "phrase"],
        default="terms",
        help="terms: every query token must appear; phrase: the literal query "
        "(default: %(default)s)",
    )
    search_parser.add_argument(
        "--any",
        dest="any_terms",
        action="store_true",
        help="terms mode only: match any token instead of all of them",
    )
    search_parser.add_argument(
        "--limit", type=int, default=50, help="maximum results (default: %(default)s)"
    )
    search_parser.add_argument(
        "--case-sensitive",
        action="store_true",
        help="phrase mode only: match case exactly",
    )
    search_parser.add_argument("--json", action="store_true", dest="as_json")
    search_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    search_parser.set_defaults(handler=_cmd_search)

    recall_parser = sub.add_parser(
        "recall",
        help="rank records by BM25F relevance (candidates, not an answer)",
    )
    recall_parser.add_argument("query")
    recall_parser.add_argument(
        "--all",
        dest="require_all",
        action="store_true",
        help="require every query token (default: any token ranks)",
    )
    recall_parser.add_argument(
        "--in",
        dest="only",
        action="append",
        choices=list(TYPES),
        default=None,
        metavar="TYPE",
        help="restrict to a record type (repeatable; default: all)",
    )
    recall_parser.add_argument(
        "--kind",
        dest="kinds",
        action="append",
        choices=[member.value for member in ArtifactKind],
        default=None,
        metavar="KIND",
        help="restrict to an artifact provenance kind (repeatable; implies artifacts only)",
    )
    recall_parser.add_argument(
        "--limit", type=int, default=50, help="maximum results (default: %(default)s)"
    )
    recall_parser.add_argument("--json", action="store_true", dest="as_json")
    recall_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    recall_parser.set_defaults(handler=_cmd_recall)

    fold_parser = sub.add_parser("fold", help="print the current picture")
    fold_parser.add_argument("--seq", type=int, default=None, help="fold as of this seq")
    fold_parser.add_argument("--json", action="store_true", dest="as_json")
    fold_parser.add_argument("--full", action="store_true", help="show full ids, not truncated ones")
    fold_parser.set_defaults(handler=_cmd_fold)

    graph_parser = sub.add_parser(
        "graph", help="render the topic DAG as Mermaid, DOT, or a text tree"
    )
    graph_parser.add_argument("--seq", type=int, default=None, help="fold as of this seq")
    graph_parser.add_argument(
        "--format",
        choices=["mermaid", "dot", "tree"],
        default="mermaid",
        help="output format (default: %(default)s)",
    )
    graph_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    graph_parser.set_defaults(handler=_cmd_graph)

    log_parser = sub.add_parser("log", help="list events in seq order")
    log_parser.add_argument("--tail", type=int, default=None)
    log_parser.add_argument("--full", action="store_true", help="show full ids, not truncated ones")
    log_parser.set_defaults(handler=_cmd_log)

    history_parser = sub.add_parser(
        "history", help="list the recorded versions of an artifact source"
    )
    history_parser.add_argument(
        "uri", help="source_uri as recorded (a bare filename matches when unique)"
    )
    history_parser.add_argument("--full", action="store_true", help="show full digests")
    history_parser.set_defaults(handler=_cmd_history)

    show_parser = sub.add_parser(
        "show", help="write a stored blob's bytes to stdout (or a span of one)"
    )
    show_parser.add_argument(
        "digest",
        nargs="?",
        default=None,
        help="blob digest, or HASH:OFFSET[:LENGTH] for a span (a unique prefix works)",
    )
    show_parser.add_argument(
        "--uri", default=None, help="resolve a recorded source URI to its latest live blob"
    )
    show_parser.add_argument("--out", default=None, help="write to a file instead of stdout")
    show_parser.set_defaults(handler=_cmd_show)

    diff_parser = sub.add_parser("diff", help="unified diff between two stored blobs")
    diff_parser.add_argument("a")
    diff_parser.add_argument("b")
    diff_parser.set_defaults(handler=_cmd_diff)

    sub.add_parser("verify", help="check chain integrity").set_defaults(handler=_cmd_verify)

    check_parser = sub.add_parser(
        "check", help="report schema-convention and lineage findings (read-only)"
    )
    check_parser.add_argument(
        "--topic",
        default=None,
        metavar="REF",
        help="scope the check to one topic (an id, or a unique name)",
    )
    check_parser.add_argument(
        "--strict", action="store_true", help="treat warnings as failures"
    )
    check_parser.add_argument("--json", action="store_true", dest="as_json")
    check_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    check_parser.set_defaults(handler=_cmd_check)

    policy_parser = sub.add_parser(
        "policy",
        help="show or set the Trunk's agent privilege preset (D85)",
    )
    policy_parser.add_argument(
        "--set",
        dest="preset",
        choices=[member.value for member in Preset],
        default=None,
        metavar="PRESET",
        help="adopt this preset for the agent column (forbidden, suggestions, first-party)",
    )
    policy_parser.add_argument("--json", action="store_true", dest="as_json")
    policy_parser.set_defaults(handler=_cmd_policy)

    return parser


def main(argv: list[str] | None = None) -> int:
    args = _parser().parse_args(argv)  # argparse reports a usage error itself (exit 2)
    try:
        return args.handler(args)
    except CliError as error:
        print(f"error: {error}", file=sys.stderr)
        return EXIT_USAGE
    except TrunkError as error:
        print(f"error: {error}", file=sys.stderr)
        return EXIT_USAGE
    except Exception:  # noqa: BLE001 — a crash must not be readable as a refusal
        traceback.print_exc()
        print("internal error: unexpected failure (traceback above)", file=sys.stderr)
        return EXIT_INTERNAL
