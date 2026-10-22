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

The navigation reads — ``topics``, ``view``, ``links``, ``names`` — are pure
views over the same fold (plus a fact's replacement history from the log, the
``history`` precedent), so browsing the store needs no second program. Each has
``--json`` for a model driving the shell, and ``view`` accepts a topic id or
name, a unique digest prefix, a fact claim, or a source URI. The topic DAG is
authored with ``subtopic`` and ``see-also``; ``edges`` lists live edge events
with the hashes ``withdraw`` needs. ``file`` and ``unfile`` add and remove a
topic's membership; both resolve the topic by id or unique name.
"""

from __future__ import annotations

import argparse
import difflib
import errno
import fnmatch
import json
import math
import mimetypes
import os
import shutil
import sqlite3
import sys
import traceback
from pathlib import Path

from .authority import Actor
from .cas import CAS
from .contract import Contract
from .events import ArtifactKind, EventType, FactKind, RejectReason
from .fold import Fold, membership_key, parse_membership_key
from .graph import to_dot, to_mermaid, to_tree, topic_graph
from .identity import Span, claim_id, sha256_hex
from .log import Event, Log, Reject
from .search import search
from .trunk import TrunkError, TrunkRegistry, default_store_path, valid_name

_DEFAULT_ROOT = "~/.bonsai"

# Exit codes. A gate refusal is a normal outcome, not a failure — it is recorded
# in the log — so it must not be indistinguishable from a mistyped argument or a
# bug. argparse uses 2 for a usage error, so this stays in that convention.
EXIT_OK = 0
EXIT_REFUSED = 1  # a refused write, or a check that answered no
EXIT_USAGE = 2  # bad input or an unresolvable reference
EXIT_INTERNAL = 70  # an unexpected failure — a bug, not a refusal


class CliError(Exception):
    """A user-facing failure (reported, no traceback)."""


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
        help="who is writing: human, agent, or root — required for a write, ignored by reads",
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
        help="provenance kind to record: source, note, or decision",
    )
    arrive_parser.set_defaults(handler=_cmd_arrive)

    believe_parser = sub.add_parser("believe", help="record a belief (prose)")
    believe_parser.add_argument("text")
    believe_parser.add_argument(
        "--supersedes",
        default=None,
        metavar="DIGEST",
        help="digest of the belief this one replaces (a lineage back-pointer)",
    )
    believe_parser.set_defaults(handler=_cmd_believe)

    link_parser = sub.add_parser("link", help="link a claim to a span of an artifact")
    link_parser.add_argument("claim", help="belief digest or value-fact claim id")
    link_parser.add_argument("target", help="digest of the artifact blob")
    link_parser.add_argument("--offset", type=int, default=0)
    link_parser.add_argument(
        "--length", type=int, default=None, help="default: from offset to the end of the blob"
    )
    link_parser.add_argument("--relation", choices=["supports", "contradicts"], default="supports")
    link_parser.set_defaults(handler=_cmd_link)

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

    fact_parser = sub.add_parser("fact", help="record a value/decision/name fact")
    fact_parser.add_argument("claim", help="the opaque claim key")
    fact_parser.add_argument("kind", choices=["value", "decision", "name"])
    fact_parser.add_argument("value", help="parsed as a JSON scalar when possible, else kept as a string")
    fact_parser.add_argument(
        "--cite",
        action="append",
        metavar="HASH[:OFFSET[:LENGTH]]",
        help="value facts require at least one (repeatable)",
    )
    fact_parser.set_defaults(handler=_cmd_fact)

    file_parser = sub.add_parser("file", help="file an item into a topic (a membership fact)")
    file_parser.add_argument("topic", help="the topic (an id, or a unique name)")
    file_parser.add_argument("item", help="artifact or belief digest, or a fact claim id")
    file_parser.set_defaults(handler=_cmd_file)

    unfile_parser = sub.add_parser(
        "unfile", help="remove an item's filing from a topic (the item is untouched)"
    )
    unfile_parser.add_argument("topic", help="the topic (an id, or a unique name)")
    unfile_parser.add_argument("item", help="the item exactly as it was filed")
    unfile_parser.add_argument(
        "--reason",
        choices=["replaced", "false"],
        required=True,
        help="replaced (filed elsewhere) or false (filed wrongly); mandatory",
    )
    unfile_parser.add_argument(
        "--text", default=None, help="a stated reason (optional)"
    )
    unfile_parser.set_defaults(handler=_cmd_unfile)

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
        help="provenance kind to record on every arrival: source, note, or decision",
    )
    sync_parser.add_argument(
        "--dry-run", action="store_true", help="show what would be committed"
    )
    sync_parser.set_defaults(handler=_cmd_sync)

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

    queue_parser = sub.add_parser(
        "queue", help="list agent proposals awaiting approval"
    )
    queue_parser.add_argument(
        "--all",
        action="store_true",
        dest="show_all",
        help="include proposals that were already approved",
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
        "proposal", help="the rejected-claim event hash (a unique prefix works)"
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
        choices=["value", "decision", "membership", "name"],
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
        "ref", help="a digest (a unique prefix works) or a value-fact claim"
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
        "search", help="find records whose text contains a query (deterministic; not ranked)"
    )
    search_parser.add_argument("query")
    search_parser.add_argument(
        "--in",
        dest="only",
        action="append",
        choices=["belief", "artifact", "fact", "topic"],
        default=None,
        metavar="TYPE",
        help="restrict to a record type (repeatable; default: all)",
    )
    search_parser.add_argument(
        "--limit", type=int, default=50, help="maximum results (default: %(default)s)"
    )
    search_parser.add_argument(
        "--case-sensitive", action="store_true", help="match case exactly"
    )
    search_parser.add_argument("--json", action="store_true", dest="as_json")
    search_parser.add_argument(
        "--full", action="store_true", help="show full ids, not truncated ones"
    )
    search_parser.set_defaults(handler=_cmd_search)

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


def _author(args) -> str:
    """The declared author for a write.

    There is deliberately no default: a silent one would grant the highest
    practical authority to whatever invoked the CLI. The author is
    unauthenticated until attestation lands (T3), so the caller states it.
    """
    if args.author is None:
        raise CliError("a write requires an explicit --author (human, agent, or root)")
    return args.author


def _registry() -> TrunkRegistry:
    try:
        return TrunkRegistry.load()
    except TrunkError as error:
        raise CliError(str(error)) from None


def _trunk_path(name: str) -> Path:
    registry = _registry()
    path = registry.get(name)
    if path is None:
        raise CliError(f"no Trunk named {name!r}; run `climb` to list them")
    if not path.is_dir():
        raise CliError(f"Trunk {name!r} points at a missing directory: {path}")
    return path


def _store_root(args) -> Path:
    """The store a command targets.

    Precedence: ``--root`` > ``--trunk`` > ``BONSAI_ROOT`` > ``BONSAI_TRUNK`` >
    the registry's current Trunk > ``~/.bonsai``. A Trunk name is resolved
    through the registry, and a missing target is refused rather than created,
    so a typo cannot silently start a fresh store.
    """
    if args.root is not None and args.trunk is not None:
        raise CliError("give --root or --trunk, not both")
    if args.root is not None:
        return Path(args.root).expanduser()
    if args.trunk is not None:
        return _trunk_path(args.trunk)
    env_root = os.environ.get("BONSAI_ROOT")
    if env_root:
        return Path(env_root).expanduser()
    env_trunk = os.environ.get("BONSAI_TRUNK")
    if env_trunk:
        return _trunk_path(env_trunk)
    current = _registry().current
    if current is not None:
        return _trunk_path(current)
    return Path(_DEFAULT_ROOT).expanduser()


def _reject_trunk_flag(args) -> None:
    """`--trunk` targets a store for a data command; the Trunk commands take the
    name positionally, so a `--trunk` there is a mistake, not a preference."""
    if args.trunk is not None:
        raise CliError(
            "--trunk selects a store for a data command; "
            "plant/climb/chop take the Trunk name positionally"
        )


def _open(root: Path) -> tuple[Contract, Log]:
    cas = CAS.local(root / "cas")
    log = Log(root / "log.db", cas)
    return Contract(cas, log), log


def _read_bytes(path: str) -> bytes:
    try:
        return Path(path).read_bytes()
    except OSError as error:
        raise CliError(str(error)) from None


def _resolve_blob(contract: Contract, digest: str) -> bytes:
    try:
        return contract.resolve(digest)
    except KeyError:
        raise CliError(f"no blob {digest[:12]} in the CAS") from None
    except ValueError as error:
        raise CliError(str(error)) from None


def _blob_size(contract: Contract, digest: str) -> int:
    return len(_resolve_blob(contract, digest))


def _write(contract: Contract, event: dict, author: str) -> int:
    result = contract.append(event, author)
    if isinstance(result, Reject):
        detail = f" ({result.detail})" if result.detail else ""
        print(f"rejected: {result.reason}{detail}", file=sys.stderr)
        return EXIT_REFUSED
    print(f"accepted: seq {result.event.seq}  {result.event.hash[:12]}")
    return EXIT_OK


def _cmd_init(args) -> int:
    root = _store_root(args)
    _, log = _open(root)
    head = log.head()
    print(f"store ready: {root} (events: {head.seq if head else 0})")
    return EXIT_OK


def _cmd_put(args) -> int:
    contract, _ = _open(_store_root(args))
    print(contract.put(_read_bytes(args.file)))
    return EXIT_OK


def _cmd_plant(args) -> int:
    """Create a store and register it as a Trunk."""
    _reject_trunk_flag(args)
    if not valid_name(args.name):
        raise CliError(
            f"invalid Trunk name {args.name!r} (letters, digits, '.', '_', '-')"
        )
    registry = _registry()
    if registry.get(args.name) is not None:
        raise CliError(
            f"a Trunk named {args.name!r} is already registered "
            f"at {registry.get(args.name)}"
        )
    path = (
        Path(args.path).expanduser().resolve()
        if args.path is not None
        else default_store_path(args.name).resolve()
    )
    try:
        _, log = _open(path)  # creates the directory, CAS, and log
    except OSError as error:
        raise CliError(f"cannot create a store at {path}: {error}") from None
    registry.add(args.name, path)
    registry.current = args.name  # planting puts you in the new Trunk
    registry.save()
    head = log.head()
    print(f"planted {args.name!r} at {path} ({head.seq if head else 0} events)")
    print(f"climbed into {args.name!r}")
    return EXIT_OK


def _cmd_climb(args) -> int:
    """List Trunks, or switch the current one."""
    _reject_trunk_flag(args)
    registry = _registry()
    if args.name is not None:
        path = registry.get(args.name)
        if path is None:
            raise CliError(f"no Trunk named {args.name!r}; run `climb` to list them")
        if not path.is_dir():
            raise CliError(f"Trunk {args.name!r} points at a missing directory: {path}")
        registry.set_current(args.name)
        registry.save()
        print(f"climbed into {args.name!r} ({path})")
        return EXIT_OK

    rows = [
        {
            "name": name,
            "path": str(path),
            "current": name == registry.current,
            "exists": path.is_dir(),
        }
        for name, path in sorted(registry.trunks.items())
    ]
    if args.as_json:
        print(json.dumps({"current": registry.current, "trunks": rows}, indent=2, sort_keys=True))
        return EXIT_OK
    if not rows:
        print("no Trunks yet; plant one")
        return EXIT_OK
    print(f"Trunks ({len(rows)})")
    for row in rows:
        mark = "*" if row["current"] else " "
        missing = "" if row["exists"] else "  (missing)"
        print(f" {mark} {row['name']:<16} {row['path']}{missing}")
    if any(not row["exists"] for row in rows):
        print("hint: a (missing) Trunk's store is gone — `chop <name>` to unregister it")
    return EXIT_OK


def _event_count(root: Path) -> int:
    """The store's high-water seq, read read-only (no Log open, no side effects)."""
    db = (root / "log.db").resolve()
    try:
        conn = sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True)
    except sqlite3.Error:
        return 0
    try:
        row = conn.execute("SELECT COALESCE(MAX(seq), 0) FROM events").fetchone()
        return int(row[0]) if row else 0
    except sqlite3.Error:
        return 0
    finally:
        conn.close()


def _cmd_chop(args) -> int:
    """Unregister a Trunk; ``--delete`` removes its store and needs ``--force``."""
    _reject_trunk_flag(args)
    registry = _registry()
    path = registry.get(args.name)
    if path is None:
        raise CliError(f"no Trunk named {args.name!r}")
    if args.force and not args.delete:
        raise CliError("--force requires --delete")
    if args.delete:
        if path.is_symlink():
            raise CliError(f"refusing to delete {path}: it is a symlink")
        resolved = path.resolve()
        if resolved in (Path.home().resolve(), Path("/")):
            raise CliError(f"refusing to delete {resolved}")
        if not (path / "log.db").exists():
            raise CliError(
                f"{path} does not look like a bonsai store (no log.db); not deleting"
            )
        events = _event_count(path)
        print(
            f"chopping {args.name!r} — will permanently delete {path} ({events} events)",
            flush=True,
        )
        if not args.force:
            raise CliError(f"pass --force to confirm deleting {path}")
    was_current = registry.current == args.name
    registry.remove(args.name)
    if registry.current is None and registry.trunks:
        # Chopping the current Trunk hands off to a surviving one rather than
        # silently falling back to ~/.bonsai on the next command.
        registry.current = min(registry.trunks)
    registry.save()
    if args.delete:
        try:
            shutil.rmtree(path)
        except OSError as error:
            raise CliError(f"could not delete {path}: {error}") from None
        print(f"chopped {args.name!r} and deleted {path}")
    else:
        print(f"chopped {args.name!r} (store left at {path})")
    if was_current:
        if registry.current is not None:
            print(f"now in {registry.current!r}")
        else:
            print("no Trunks left; bare commands now use the default store (~/.bonsai)")
    return EXIT_OK


def _cmd_arrive(args) -> int:
    author = _author(args)
    contract, _ = _open(_store_root(args))
    data = _read_bytes(args.file)
    payload: dict = {"sha256": contract.put(data), "size": len(data)}
    mime = args.mime or mimetypes.guess_type(args.file)[0]
    if mime:
        payload["mime"] = mime
    if args.kind:
        payload["kind"] = args.kind
    payload["source_uri"] = args.uri or args.file
    return _write(contract, {"type": "artifact-arrived", "payload": payload}, author)


def _cmd_believe(args) -> int:
    author = _author(args)
    contract, _ = _open(_store_root(args))
    digest = contract.put(args.text.encode("utf-8"))
    payload: dict = {"sha256": digest}
    if args.supersedes is not None:
        payload["supersedes"] = args.supersedes
    return _write(contract, {"type": "belief-added", "payload": payload}, author)


def _cmd_link(args) -> int:
    author = _author(args)
    contract, _ = _open(_store_root(args))
    length = args.length
    if length is None:
        length = _blob_size(contract, args.target) - args.offset
    payload = {
        "claim": args.claim,
        "target": {"hash": args.target, "offset": args.offset, "length": length},
        "relation": args.relation,
    }
    return _write(contract, {"type": "link", "payload": payload}, author)


def _cmd_topic(args) -> int:
    author = _author(args)
    contract, _ = _open(_store_root(args))
    payload: dict = {"id": args.id}
    if args.name is not None:
        payload["name"] = args.name
    return _write(contract, {"type": "topic-create", "payload": payload}, author)


def _cmd_fact(args) -> int:
    author = _author(args)
    contract, _ = _open(_store_root(args))
    payload: dict = {
        "claim": args.claim,
        "kind": args.kind,
        "value": _parse_scalar(args.value),
    }
    cites = [_parse_cite(contract, spec) for spec in args.cite or []]
    if cites:
        payload["cites"] = cites
    return _write(contract, {"type": "fact-added", "payload": payload}, author)


def _cmd_file(args) -> int:
    author = _author(args)
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    topic_id = _resolve_topic(folded, args.topic)
    payload = {
        "claim": membership_key(topic_id, args.item),
        "kind": "membership",
        "value": args.item,
    }
    return _write(contract, {"type": "fact-added", "payload": payload}, author)


def _cmd_unfile(args) -> int:
    """Withdraw every live membership event for a (topic, item) pair.

    Facts are latest-wins in the fold: withdrawing only the newest event would
    let an older duplicate become current and resurrect the filing, so every
    live match is revoked. Each withdrawal records the user's stated reason,
    like any other withdrawal.
    """
    author = _author(args)
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    topic_id = _resolve_topic(folded, args.topic)
    cid = claim_id(membership_key(topic_id, args.item))

    events = list(log.events())
    withdrawn = {
        event.payload["target"]
        for event in events
        if event.type == EventType.WITHDRAW
    }
    targets = [
        event
        for event in events
        if event.type in (EventType.FACT_ADDED, EventType.FACT_REPLACED)
        and event.payload.get("kind") == FactKind.MEMBERSHIP.value
        and claim_id(event.payload["claim"]) == cid
        and event.hash not in withdrawn
    ]
    if not targets:
        raise CliError(f"no filing of {args.item!r} in topic {topic_id!r}")

    for event in targets:
        payload = {"target": event.hash, "reason": args.reason}
        if args.text is not None:
            payload["reasonText"] = args.text
        code = _write(contract, {"type": "withdraw", "payload": payload}, author)
        if code != EXIT_OK:
            return code
    print(
        f"unfiled {args.item!r} from {topic_id!r} "
        f"({len(targets)} event(s) withdrawn)"
    )
    return EXIT_OK


def _append_edge(args, first: str, second: str, relation: str) -> int:
    """Resolve two topic references, then append the edge the gate validates."""
    author = _author(args)
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    source = _resolve_topic(folded, first)
    target = _resolve_topic(folded, second)
    payload = {"from": source, "to": target, "relation": relation}
    return _write(contract, {"type": "edge", "payload": payload}, author)


def _cmd_subtopic(args) -> int:
    return _append_edge(args, args.parent, args.child, "subtopic")


def _cmd_see_also(args) -> int:
    return _append_edge(args, args.a, args.b, "see-also")


def _cmd_withdraw(args) -> int:
    author = _author(args)
    contract, log = _open(_store_root(args))
    target = _resolve_withdraw_target(contract, log, args.target)
    payload: dict = {"target": target, "reason": args.reason}
    if args.text is not None:
        payload["reasonText"] = args.text
    return _write(contract, {"type": "withdraw", "payload": payload}, author)


def _resolve_withdraw_target(contract: Contract, log: Log, spec: str) -> str:
    """The event hash to withdraw: the given hash, or the live event behind a digest.

    A `withdraw` targets an *event*, not a piece of content, so a digest is
    resolved to the event the fold currently holds for it (an artifact or belief
    is withdrawn by revoking its arrival). Facts, links, edges, and marks have no
    content digest — pass their event hash, which `bonsai log --full` shows.
    """
    if log.get_by_hash(spec) is not None:
        return spec
    folded = contract.fold()
    if spec in folded.artifacts:
        seq = folded.artifacts[spec].seq
    elif spec in folded.beliefs:
        seq = folded.beliefs[spec].seq
    else:
        raise CliError(
            f"no event or live artifact/belief matches {spec!r} "
            "(pass an event hash from `bonsai log --full`)"
        )
    event = log.event_at(seq)
    if event is None:
        raise CliError(f"the live event for {spec!r} is missing from the log")
    return event.hash


def _cmd_mark(args) -> int:
    author = _author(args)
    contract, _ = _open(_store_root(args))
    payload: dict = {"target": args.target}
    if args.level is not None:
        payload["level"] = args.level
    return _write(contract, {"type": "sensitivity-mark", "payload": payload}, author)


def _scan(root: Path, include: list[str], exclude: list[str]) -> list[Path]:
    """Files under ``root`` matching the include/exclude globs, in path order.

    Walks with ``os.walk(followlinks=False)`` rather than ``rglob``: on Python
    3.12 ``rglob`` descends into symlinked directories (the ``recurse_symlinks``
    guard only arrived in 3.13), so a link inside the synced tree could pull in
    files from outside it — or loop. Directory symlinks are pruned, hidden
    directories are skipped whole, and symlinked files are ignored.
    """
    found: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        current = Path(dirpath)
        dirnames[:] = sorted(
            name
            for name in dirnames
            if not name.startswith(".") and not (current / name).is_symlink()
        )
        for name in filenames:
            path = current / name
            if path.is_symlink() or not path.is_file():
                continue
            relative = path.relative_to(root)
            if any(part.startswith(".") for part in relative.parts):
                continue
            rel = relative.as_posix()
            if not any(fnmatch.fnmatch(rel, pattern) for pattern in include):
                continue
            if any(fnmatch.fnmatch(rel, pattern) for pattern in exclude):
                continue
            found.append(path)
    return sorted(found)


def _latest_arrivals(log: Log) -> dict[str, str]:
    """The most recent *live* arrival digest per source_uri (sync's dedupe source).

    Withdrawn arrivals are ignored: a revoked artifact is gone from the fold, so
    the next `sync` re-arrives its bytes — a fresh add, with the withdraw and
    its scar left in the log (D19). Deduping against the raw log instead would
    leave a revoked file permanently unsynced until its bytes changed.
    """
    dead = {
        event.payload["target"]
        for event in log.events()
        if event.type == EventType.WITHDRAW
    }
    latest: dict[str, str] = {}
    for event in log.events():
        if event.type == EventType.ARTIFACT_ARRIVED and event.hash not in dead:
            uri = event.payload.get("source_uri")
            if uri:
                latest[uri] = event.payload["sha256"]
    return latest


def _cmd_sync(args) -> int:
    contract, log = _open(_store_root(args))
    root = Path(args.directory).expanduser().resolve()
    if not root.is_dir():
        raise CliError(f"not a directory: {root}")
    prefix = args.uri_prefix if args.uri_prefix is not None else root.name
    include = args.include or ["*.md"]
    exclude = args.exclude or []
    latest = _latest_arrivals(log)
    files = _scan(root, include, exclude)

    entries: list[tuple[str, str, str, int, str | None]] = []
    for path in files:
        try:
            data = path.read_bytes()
        except OSError as error:
            raise CliError(str(error)) from None
        rel = path.relative_to(root).as_posix()
        uri = f"{prefix}/{rel}" if prefix else rel
        digest = sha256_hex(data) if args.dry_run else contract.put(data)
        previous = latest.get(uri)
        if previous == digest:
            continue
        mime = mimetypes.guess_type(path.name)[0]
        entries.append(("changed" if previous else "new", uri, digest, len(data), mime))

    print(f"scanning {root}  ({len(files)} files match)")
    for status, uri, *_ in entries[:40]:
        print(f"  {status:<8} {uri}")
    if len(entries) > 40:
        print(f"  ... (+{len(entries) - 40} more)")

    seqs: list[int] = []
    if not args.dry_run:
        author = _author(args)
        for _status, uri, digest, size, mime in entries:
            payload: dict = {"sha256": digest, "size": size}
            if mime:
                payload["mime"] = mime
            if args.kind:
                payload["kind"] = args.kind
            payload["source_uri"] = uri
            result = contract.append(
                {"type": "artifact-arrived", "payload": payload}, author
            )
            if isinstance(result, Reject):
                print(f"rejected: {result.reason} ({result.detail}) for {uri}", file=sys.stderr)
                return EXIT_REFUSED
            seqs.append(result.event.seq)

    new_count = sum(1 for status, *_ in entries if status == "new")
    changed_count = len(entries) - new_count
    unchanged = len(files) - len(entries)
    summary = f"{unchanged} unchanged, {new_count} new, {changed_count} changed"
    if args.dry_run:
        print(f"{summary}; dry run, nothing committed")
    elif seqs:
        print(f"{summary}; committed {len(seqs)} arrivals (seq {seqs[0]}..{seqs[-1]})")
    else:
        print(f"{summary}; nothing to commit")
    return EXIT_OK


def _parse_scalar(text: str):
    """The text as a JSON scalar when it parses to one, else the raw string.

    ``NaN``/``Infinity`` parse to floats but are not valid JSON, so they are
    refused here — before a write is attempted — rather than stored and caught
    later at the gate.
    """
    try:
        parsed = json.loads(text)
    except ValueError:
        return text
    if isinstance(parsed, float) and not math.isfinite(parsed):
        raise CliError(
            f"{text!r} is not a finite JSON number "
            "(quote it to store the literal text)"
        )
    if parsed is None or isinstance(parsed, (str, int, float, bool)):
        return parsed
    return text


def _parse_cite(contract: Contract, spec: str) -> dict:
    parts = spec.split(":")
    if len(parts) > 3:
        raise CliError(f"bad --cite {spec!r} (expected HASH[:OFFSET[:LENGTH]])")
    try:
        offset = int(parts[1]) if len(parts) > 1 and parts[1] else 0
        length = int(parts[2]) if len(parts) > 2 and parts[2] else None
    except ValueError:
        raise CliError(f"bad --cite {spec!r} (offsets must be integers)") from None
    if length is None:
        length = _blob_size(contract, parts[0]) - offset
    return {"hash": parts[0], "offset": offset, "length": length}


_PREFIX_MIN = 4  # shortest digest prefix `view`/`show` will resolve
_HEX_DIGITS = frozenset("0123456789abcdefABCDEF")


def _is_hex_prefix(value: str) -> bool:
    return len(value) >= _PREFIX_MIN and all(character in _HEX_DIGITS for character in value)


def _matches_id(ref: str, ident: str) -> bool:
    """Whether ``ref`` is ``ident``, or a unique-enough hex prefix of it.

    A prefix is only considered from four hex characters on, so a stray one-or
    two-letter reference can never fan out across the whole store.
    """
    return ref == ident or (_is_hex_prefix(ref) and ident.startswith(ref.lower()))


def _topic_parents(folded: Fold, topic_id: str) -> list[str]:
    """The topics whose ``subtopics`` contain ``topic_id`` (direct parents only)."""
    return sorted(
        parent for parent, topic in folded.topics.items() if topic_id in topic.subtopics
    )


def _topic_matches(folded: Fold, ref: str) -> list[str]:
    """Topic ids matching a reference exactly, then case-insensitively.

    A topic has three human handles: its id, the name it was created with (the
    fold's display name), and any live ``name`` fact. All three are consulted;
    the case-insensitive pass only runs when nothing matched exactly.
    """
    exact = {
        topic_id
        for topic_id, topic in folded.topics.items()
        if ref in (topic_id, topic.name)
    }
    exact.update(
        topic_id
        for name, topic_id in folded.names.items()
        if name == ref and topic_id in folded.topics
    )
    if exact:
        return sorted(exact)
    lowered = ref.casefold()
    loose = {
        topic_id
        for topic_id, topic in folded.topics.items()
        if topic.name is not None and topic.name.casefold() == lowered
    }
    loose.update(
        topic_id
        for name, topic_id in folded.names.items()
        if name.casefold() == lowered and topic_id in folded.topics
    )
    return sorted(loose)


def _resolve_topic(folded: Fold, ref: str) -> str:
    """A topic id from an id or a unique name. An exact id always wins.

    The id-first guard keeps ids perfectly stable even if another topic adopts
    that id as a display name; names are the best-effort convenience, and an
    ambiguous or unknown name is refused rather than guessed.
    """
    if ref in folded.topics:
        return ref
    matches = _topic_matches(folded, ref)
    if not matches:
        raise CliError(f"no topic matches {ref!r}")
    if len(matches) > 1:
        raise CliError(f"ambiguous topic {ref!r}; candidates: " + ", ".join(matches))
    return matches[0]


def _artifact_by_uri(folded: Fold, ref: str):
    """The latest live artifact for a source URI: exact, else a unique suffix.

    Several live arrivals can share one URI (a changed file's versions); the
    latest is the current one. A bare filename resolves when it is a unique
    ``/``-boundary suffix, mirroring ``history``.
    """
    by_uri: dict[str, list] = {}
    for artifact in folded.artifacts.values():
        if artifact.source_uri:
            by_uri.setdefault(artifact.source_uri, []).append(artifact)
    uri = ref
    if uri not in by_uri:
        suffix = sorted(candidate for candidate in by_uri if candidate.endswith("/" + ref))
        if len(suffix) > 1:
            lines = [f"{len(suffix)} source uris match {ref!r}:"]
            lines.extend(f"  {candidate}" for candidate in suffix)
            lines.append("pass the full uri")
            raise CliError("\n".join(lines))
        if not suffix:
            return None
        uri = suffix[0]
    return max(by_uri[uri], key=lambda artifact: artifact.seq)


def _match_label(kind: str, obj) -> str:
    """One line naming an ambiguous match, for the ``view`` error."""
    if kind == "topic":
        label = f"topic {obj.id}"
        return label + (f' "{obj.name}"' if obj.name else "")
    if kind == "artifact":
        label = f"artifact {_short(obj.digest, False)}"
        return label + (f"  {obj.source_uri}" if obj.source_uri else "")
    if kind == "belief":
        return f"belief {_short(obj.digest, False)}"
    return f"fact {obj.kind} {obj.claim!r} = {obj.value!r}"


def _resolve_ref(
    folded: Fold,
    ref: str,
    kind_hint: str | None = None,
    fact_kind: str | None = None,
    *,
    collapse_facts: bool = False,
):
    """Resolve a navigation reference to ``(kind, object)`` from the fold.

    Resolution order is independent per type, then ambiguity is reported:
    a 64-hex string can be a belief digest, an artifact digest *and* a fact
    claim id (all three are sha256), so the caller may pin ``--type``. Digest
    prefixes are accepted from four hex characters; source URIs are the last
    resort, so a claim string that looks like a path still resolves as a fact.

    ``collapse_facts`` is for callers whose subject is the *claim id* alone
    (``links``): two facts that share a claim id with different kinds still
    name one link subject, so they are not an ambiguity there.
    """
    matches: list[tuple[str, object]] = []

    if fact_kind is not None:
        if kind_hint not in (None, "fact"):
            raise CliError("--fact-kind applies to facts; use --type fact or drop --type")
        kind_hint = "fact"

    def add(kind: str, obj) -> None:
        if not any(kind == seen_kind and obj is seen for seen_kind, seen in matches):
            matches.append((kind, obj))

    if kind_hint in (None, "topic"):
        for topic_id in _topic_matches(folded, ref):
            add("topic", folded.topics[topic_id])
    if kind_hint in (None, "belief"):
        for digest, belief in folded.beliefs.items():
            if _matches_id(ref, digest):
                add("belief", belief)
    if kind_hint in (None, "artifact"):
        for digest, artifact in folded.artifacts.items():
            if _matches_id(ref, digest):
                add("artifact", artifact)
    if kind_hint in (None, "fact"):
        for (fkind, _cid), fact in folded.facts.items():
            # Name facts are organizational records; a name resolves to its
            # topic (or through `names`), never to the registry fact itself.
            # `--type fact` can still reach one deliberately.
            if kind_hint is None and fkind == FactKind.NAME:
                continue
            if fact_kind is not None and fkind != FactKind(fact_kind):
                continue
            if fact.claim == ref or _matches_id(ref, fact.claim_id):
                add("fact", fact)
    if collapse_facts and matches and all(kind == "fact" for kind, _ in matches):
        matches[:] = matches[:1]
    if not matches and kind_hint in (None, "artifact"):
        artifact = _artifact_by_uri(folded, ref)
        if artifact is not None:
            add("artifact", artifact)

    if len(matches) > 1:
        lines = [f"ambiguous reference {ref!r}; it matches:"]
        lines.extend(f"  {_match_label(kind, obj)}" for kind, obj in matches)
        hint = "--type topic|artifact|belief|fact"
        if any(kind == "fact" for kind, _ in matches):
            hint += " --fact-kind value|decision|membership|name"
        lines.append(f"narrow it with {hint}")
        raise CliError("\n".join(lines))
    if not matches:
        wanted = f"no {kind_hint} matches" if kind_hint else "no record matches"
        raise CliError(f"{wanted} {ref!r}")
    return matches[0]


def _topic_ref(folded: Fold, topic_id: str) -> str:
    """A topic id, marked when the topic no longer exists (an orphaned edge)."""
    return topic_id if topic_id in folded.topics else f"{topic_id} (orphaned)"


def _filed_in(folded: Fold, item_id: str) -> list[str]:
    """The topics an item is filed in (reverse membership)."""
    return sorted(
        topic_id for topic_id, items in folded.membership.items() if item_id in items
    )


def _sensitivity_json(folded: Fold, digest: str) -> dict | None:
    if digest not in folded.sensitivity:
        return None
    return {"level": folded.sensitivity[digest]}


def _sensitivity_label(folded: Fold, digest: str) -> str | None:
    if digest not in folded.sensitivity:
        return None
    level = folded.sensitivity[digest]
    return f"marked ({level})" if level else "marked"


def _clip(text: str, limit: int) -> str:
    return text[:limit] + "..." if len(text) > limit else text


def _span_text(contract: Contract, span: Span, limit: int = 120) -> str:
    """The cited bytes as one clipped line; a bad pointer never breaks a view."""
    try:
        data = contract.resolve(span)
    except KeyError:
        return "(blob missing from the CAS)"
    except ValueError as error:
        return f"(span unreadable: {error})"
    return _clip(" ".join(data.decode("utf-8", errors="replace").split()), limit)


def _link_target_label(folded: Fold, link) -> str:
    """A link target's kind when it is an artifact, else its live type."""
    if link.target_kind:
        return str(link.target_kind)
    if link.target.hash in folded.beliefs:
        return "belief"
    if link.target.hash in folded.artifacts:
        return "artifact"
    return "unresolved"


def _belief_links(folded: Fold, digest: str) -> list:
    return [link for link in folded.links if link.claim == digest]


def _superseding(folded: Fold, digest: str) -> list[str]:
    return sorted(
        belief.digest
        for belief in folded.beliefs.values()
        if belief.supersedes == digest
    )


def _belief_prose(contract: Contract, digest: str) -> str:
    try:
        return contract.resolve(digest).decode("utf-8", errors="replace")
    except KeyError:
        return "(prose missing from the CAS)"


def _artifact_versions(log: Log, folded: Fold, uri: str) -> list[dict]:
    """Every recorded arrival for one source URI, newest first."""
    versions = []
    for event in log.events():
        if event.type != EventType.ARTIFACT_ARRIVED:
            continue
        if event.payload.get("source_uri") != uri:
            continue
        digest = event.payload["sha256"]
        versions.append(
            {
                "seq": event.seq,
                "digest": digest,
                "size": event.payload.get("size"),
                "created_at": event.created_at,
                "live": digest in folded.artifacts,
            }
        )
    versions.sort(key=lambda row: row["seq"], reverse=True)
    return versions


def _fact_history(log: Log, fact) -> list[dict]:
    """Every add/replace event behind one fact (the fold keeps only the latest)."""
    events = list(log.events())
    withdrawn = {
        event.payload["target"]
        for event in events
        if event.type == EventType.WITHDRAW
    }
    history = []
    for event in events:
        if event.type not in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
            continue
        payload = event.payload
        if FactKind(payload["kind"]) != fact.kind:
            continue
        if claim_id(payload["claim"]) != fact.claim_id:
            continue
        history.append(
            {
                "seq": event.seq,
                "type": str(event.type),
                "value": payload["value"],
                "author": event.author,
                "created_at": event.created_at,
                "live": event.hash not in withdrawn,
            }
        )
    return history


def _topic_items(folded: Fold, topic_id: str) -> tuple[list, list, list, list]:
    """Split a topic's filed items into (artifacts, beliefs, facts, unresolved).

    Membership facts are not validated for item resolvability at the gate, so
    a stale filing is possible; it is reported rather than dropped.
    """
    artifacts, beliefs, facts, unresolved = [], [], [], []
    for item in sorted(folded.membership.get(topic_id, ())):
        if item in folded.artifacts:
            artifacts.append(folded.artifacts[item])
        elif item in folded.beliefs:
            beliefs.append(folded.beliefs[item])
        else:
            matched = [fact for fact in folded.facts.values() if fact.claim_id == item]
            if matched:
                facts.extend(matched)
            else:
                unresolved.append(item)
    return artifacts, beliefs, facts, unresolved


def _link_json(link, folded: Fold, contract: Contract) -> dict:
    return {
        "claim": link.claim,
        "relation": str(link.relation),
        "target": link.target.to_pointer(),
        "target_kind": str(link.target_kind) if link.target_kind else None,
        "target_type": (
            "artifact"
            if link.target.hash in folded.artifacts
            else "belief"
            if link.target.hash in folded.beliefs
            else None
        ),
        "excerpt": _span_text(contract, link.target),
        "author": link.author,
        "event_seq": link.seq,
    }


def _topic_json(topic, folded: Fold, contract: Contract) -> dict:
    artifacts, beliefs, facts, unresolved = _topic_items(folded, topic.id)
    return {
        "seq": folded.seq,
        "type": "topic",
        "id": topic.id,
        "name": topic.name,
        "parents": _topic_parents(folded, topic.id),
        "ancestors": sorted(topic.ancestors(folded.topics)),
        "subtopics": sorted(topic.subtopics),
        "see_also": sorted(topic.see_also),
        "orphaned": sorted(
            topic_id
            for topic_id in topic.subtopics | topic.see_also
            if topic_id not in folded.topics
        ),
        "artifacts": [
            {
                "digest": artifact.digest,
                "kind": str(artifact.kind) if artifact.kind else None,
                "mime": artifact.mime,
                "size": artifact.size,
                "source_uri": artifact.source_uri,
            }
            for artifact in artifacts
        ],
        "beliefs": [
            {
                "digest": belief.digest,
                "standing": belief.standing,
                "current": belief.current,
                "excerpt": _excerpt(contract, belief.digest),
            }
            for belief in beliefs
        ],
        "facts": [
            {
                "claim_id": fact.claim_id,
                "claim": fact.claim,
                "kind": str(fact.kind),
                "value": fact.value,
            }
            for fact in facts
        ],
        "unresolved": unresolved,
    }


def _belief_json(belief, folded: Fold, contract: Contract) -> dict:
    return {
        "seq": folded.seq,
        "type": "belief",
        "digest": belief.digest,
        "author": belief.author,
        "event_seq": belief.seq,
        "standing": belief.standing,
        "current": belief.current,
        "supersedes": belief.supersedes,
        "superseded_by": _superseding(folded, belief.digest),
        "sensitivity": _sensitivity_json(folded, belief.digest),
        "prose": _belief_prose(contract, belief.digest),
        "filed_in": _filed_in(folded, belief.digest),
        "links": [
            _link_json(link, folded, contract)
            for link in _belief_links(folded, belief.digest)
        ],
        "links_in": [
            _link_json(link, folded, contract)
            for link in folded.links
            if link.target.hash == belief.digest
        ],
    }


def _artifact_json(artifact, folded: Fold, log: Log, contract: Contract) -> dict:
    incoming = [link for link in folded.links if link.target.hash == artifact.digest]
    return {
        "seq": folded.seq,
        "type": "artifact",
        "digest": artifact.digest,
        "author": artifact.author,
        "event_seq": artifact.seq,
        "kind": str(artifact.kind) if artifact.kind else None,
        "mime": artifact.mime,
        "size": artifact.size,
        "source_uri": artifact.source_uri,
        "sensitivity": _sensitivity_json(folded, artifact.digest),
        "filed_in": _filed_in(folded, artifact.digest),
        "links_in": [
            _link_json(link, folded, contract) for link in incoming
        ],
        "versions": (
            _artifact_versions(log, folded, artifact.source_uri)
            if artifact.source_uri
            else []
        ),
    }


def _fact_json(fact, folded: Fold, log: Log, contract: Contract) -> dict:
    pair = (
        parse_membership_key(fact.claim)
        if fact.kind == FactKind.MEMBERSHIP
        else None
    )
    return {
        "seq": folded.seq,
        "type": "fact",
        "claim_id": fact.claim_id,
        "claim": fact.claim,
        "kind": str(fact.kind),
        "value": fact.value,
        "membership": {"topic": pair[0], "item": pair[1]} if pair else None,
        "author": fact.author,
        "event_seq": fact.seq,
        "sensitivity": _sensitivity_json(folded, fact.claim_id),
        "filed_in": _filed_in(folded, fact.claim_id),
        "cites": [
            {**span.to_pointer(), "text": _span_text(contract, span)}
            for span in fact.cites or []
        ],
        "links": [
            _link_json(link, folded, contract)
            for link in folded.links
            if link.claim == fact.claim_id
        ],
        "history": _fact_history(log, fact),
    }


def _topic_text(topic, folded: Fold, contract: Contract, *, full: bool) -> str:
    lines = [f"topic {topic.id}" + (f'  "{topic.name}"' if topic.name else "")]
    parents = _topic_parents(folded, topic.id)
    if parents:
        lines.append("  parents: " + ", ".join(parents))
    if topic.subtopics:
        lines.append(
            "  subtopics: "
            + ", ".join(_topic_ref(folded, child) for child in sorted(topic.subtopics))
        )
    if topic.see_also:
        lines.append(
            "  see-also: "
            + ", ".join(_topic_ref(folded, peer) for peer in sorted(topic.see_also))
        )
    artifacts, beliefs, facts, unresolved = _topic_items(folded, topic.id)
    if not (artifacts or beliefs or facts or unresolved):
        lines.append("  (no filed items)")
    if artifacts:
        lines.append(f"  artifacts ({len(artifacts)})")
        for artifact in artifacts:
            bits = [f"[{artifact.kind}]" if artifact.kind else "[artifact]"]
            if artifact.size is not None:
                bits.append(f"{artifact.size} B")
            if artifact.mime:
                bits.append(artifact.mime)
            if artifact.source_uri:
                bits.append(artifact.source_uri)
            lines.append(f"    {_short(artifact.digest, full)}  " + "  ".join(bits))
    if beliefs:
        lines.append(f"  beliefs ({len(beliefs)})")
        for belief in beliefs:
            mark = "[current]" if belief.current else "[superseded]"
            lines.append(
                f'    {belief.standing:<15} {_short(belief.digest, full)}  {mark}  '
                f'"{_excerpt(contract, belief.digest)}"'
            )
    if facts:
        lines.append(f"  facts ({len(facts)})")
        for fact in facts:
            pair = (
                parse_membership_key(fact.claim)
                if fact.kind == FactKind.MEMBERSHIP
                else None
            )
            if pair is not None:
                lines.append(f"    membership  {pair[0]} <- {_short(pair[1], full)}")
            else:
                lines.append(f"    {fact.kind!s:<10} {fact.claim} = {fact.value!r}")
    if unresolved:
        lines.append(f"  unresolved ({len(unresolved)})")
        for item in unresolved:
            lines.append(f"    {_short(item, full)}")
    return "\n".join(lines)


def _belief_text(belief, folded: Fold, contract: Contract, *, full: bool) -> str:
    lines = [f"belief {_short(belief.digest, full)}  (event seq {belief.seq})"]
    lines.append(f"  author: {belief.author}")
    lines.append(f"  standing: {belief.standing}")
    if belief.current:
        lines.append("  current: yes")
    else:
        successors = _superseding(folded, belief.digest)
        lines.append(
            "  current: no — superseded by "
            + ", ".join(_short(digest, full) for digest in successors)
        )
    if belief.supersedes is not None:
        lines.append(f"  supersedes: {_short(belief.supersedes, full)}")
    mark = _sensitivity_label(folded, belief.digest)
    if mark:
        lines.append(f"  sensitivity: {mark}")
    filed = _filed_in(folded, belief.digest)
    if filed:
        lines.append("  filed in: " + ", ".join(filed))
    lines.append("  prose:")
    lines.extend("    " + line for line in _belief_prose(contract, belief.digest).splitlines())
    links = _belief_links(folded, belief.digest)
    lines.append(f"  links out ({len(links)})")
    for link in links:
        span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
        lines.append(
            f"    {link.relation!s:<12} -> {_short(link.target.hash, full)}"
            f"  [{_link_target_label(folded, link)}]  {span}"
            f'  "{_span_text(contract, link.target)}"'
        )
    incoming = [link for link in folded.links if link.target.hash == belief.digest]
    lines.append(f"  links in ({len(incoming)})")
    for link in incoming:
        span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
        lines.append(
            f"    {link.relation!s:<12} <- {_short(link.claim, full)}"
            f"  {span}  \"{_span_text(contract, link.target)}\""
        )
    return "\n".join(lines)


def _artifact_text(artifact, folded: Fold, log: Log, contract: Contract, *, full: bool) -> str:
    lines = [f"artifact {_short(artifact.digest, full)}  (event seq {artifact.seq})"]
    head = []
    if artifact.kind:
        head.append(f"kind: {artifact.kind}")
    if artifact.mime:
        head.append(f"mime: {artifact.mime}")
    if artifact.size is not None:
        head.append(f"size: {artifact.size} B")
    if head:
        lines.append("  " + "  ".join(head))
    if artifact.source_uri:
        lines.append(f"  uri: {artifact.source_uri}")
    lines.append(f"  author: {artifact.author}")
    mark = _sensitivity_label(folded, artifact.digest)
    if mark:
        lines.append(f"  sensitivity: {mark}")
    filed = _filed_in(folded, artifact.digest)
    if filed:
        lines.append("  filed in: " + ", ".join(filed))
    incoming = [link for link in folded.links if link.target.hash == artifact.digest]
    lines.append(f"  links in ({len(incoming)})")
    for link in incoming:
        span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
        lines.append(
            f"    {link.relation!s:<12} {_short(link.claim, full)} -> {span}"
            f'  "{_span_text(contract, link.target)}"'
        )
    versions = (
        _artifact_versions(log, folded, artifact.source_uri)
        if artifact.source_uri
        else []
    )
    if len(versions) > 1:
        lines.append(f"  versions ({len(versions)})")
        for row in versions:
            size = f'{row["size"]} B' if row["size"] is not None else "-"
            status = "live" if row["live"] else "withdrawn"
            lines.append(
                f'    seq {row["seq"]:<5} {_short(row["digest"], full)}  '
                f'{size:>9}  {status}'
            )
    return "\n".join(lines)


def _fact_text(fact, folded: Fold, log: Log, contract: Contract, *, full: bool) -> str:
    pair = (
        parse_membership_key(fact.claim)
        if fact.kind == FactKind.MEMBERSHIP
        else None
    )
    if pair is not None:
        title = f"fact membership  {pair[0]} <- {_short(pair[1], full)}"
    elif fact.kind == FactKind.NAME:
        title = f"fact name  {fact.claim!r} -> {fact.value}"
    else:
        title = f"fact {fact.kind}  {fact.claim}"
    lines = [f"{title}  (event seq {fact.seq})"]
    lines.append(f"  value: {fact.value!r}")
    lines.append(f"  author: {fact.author}")
    mark = _sensitivity_label(folded, fact.claim_id)
    if mark:
        lines.append(f"  sensitivity: {mark}")
    filed = _filed_in(folded, fact.claim_id)
    if filed:
        lines.append("  filed in: " + ", ".join(filed))
    cites = fact.cites or []
    if cites:
        lines.append(f"  cites ({len(cites)})")
        for span in cites:
            lines.append(
                f"    {_short(span.hash, full)}"
                f" [{span.offset}..{span.offset + span.length})"
                f'  "{_span_text(contract, span)}"'
            )
    links = [link for link in folded.links if link.claim == fact.claim_id]
    if links:
        lines.append(f"  links out ({len(links)})")
        for link in links:
            span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
            lines.append(
                f"    {link.relation!s:<12} -> {_short(link.target.hash, full)}"
                f"  [{_link_target_label(folded, link)}]  {span}"
                f'  "{_span_text(contract, link.target)}"'
            )
    history = _fact_history(log, fact)
    if len(history) > 1:
        lines.append(f"  history ({len(history)})")
        for row in history:
            status = "" if row["live"] else "  (withdrawn)"
            lines.append(
                f'    seq {row["seq"]:<5} {row["type"]:<14} '
                f'{row["value"]!r}  {row["author"]}{status}'
            )
    return "\n".join(lines)


def _cmd_topics(args) -> int:
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    if args.as_json:
        payload = {
            "seq": folded.seq,
            "topics": [
                {
                    "id": topic_id,
                    "name": folded.topics[topic_id].name,
                    "items": len(folded.membership.get(topic_id, ())),
                    "subtopics": sorted(folded.topics[topic_id].subtopics),
                    "see_also": sorted(folded.topics[topic_id].see_also),
                    "parents": _topic_parents(folded, topic_id),
                }
                for topic_id in sorted(folded.topics)
            ],
            "misc": folded.misc,
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK

    if not folded.topics:
        print("no topics")
        return EXIT_OK
    print(f"topics ({len(folded.topics)})")
    ordered = sorted(
        folded.topics,
        key=lambda topic_id: (folded.topics[topic_id].name or topic_id, topic_id),
    )
    for topic_id in ordered:
        topic = folded.topics[topic_id]
        bits = [f"{len(folded.membership.get(topic_id, ()))} items"]
        if topic.subtopics:
            bits.append(f"{len(topic.subtopics)} subtopics")
        if topic.see_also:
            bits.append(f"{len(topic.see_also)} see-also")
        parents = _topic_parents(folded, topic_id)
        if parents:
            bits.append("parents: " + ", ".join(parents))
        label = f' "{topic.name}"' if topic.name else ""
        print(f"  {topic_id}{label}  ({', '.join(bits)})")
    if folded.misc:
        print(f"\nmisc: {len(folded.misc)} unfiled items (see `bonsai fold`)")
    return EXIT_OK


def _cmd_edges(args) -> int:
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    topic = _resolve_topic(folded, args.topic) if args.topic is not None else None

    events = list(log.events())
    withdrawn = {
        event.payload["target"]
        for event in events
        if event.type == EventType.WITHDRAW
    }
    rows = []
    for event in events:
        if event.type != EventType.EDGE or event.hash in withdrawn:
            continue
        payload = event.payload
        source, target = payload["from"], payload["to"]
        if topic is not None and topic not in (source, target):
            continue
        rows.append(
            {
                "hash": event.hash,
                "seq": event.seq,
                "relation": str(payload["relation"]),
                "from": source,
                "to": target,
                "author": event.author,
                "orphaned": (
                    source not in folded.topics or target not in folded.topics
                ),
            }
        )

    if args.as_json:
        payload = {"seq": folded.seq, "topic": topic, "edges": rows}
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK

    header = (
        f"edges ({len(rows)})" if topic is None else f"edges for {topic} ({len(rows)})"
    )
    print(header)
    for row in rows:
        orphan = "  (orphaned)" if row["orphaned"] else ""
        print(
            f"  seq {row['seq']:<5} {_short(row['hash'], args.full):<12} "
            f"{row['relation']:<9} {row['from']} -> {row['to']}  "
            f"{row['author']}{orphan}"
        )
    return EXIT_OK


def _resolve_event_hash(log: Log, spec: str) -> str:
    """An exact event hash, or a unique hex prefix of one (four characters on)."""
    if log.get_by_hash(spec) is not None:
        return spec
    if not _is_hex_prefix(spec):
        raise CliError(f"not an event hash or unique prefix: {spec!r}")
    lowered = spec.lower()
    matches = sorted(
        {event.hash for event in log.events() if event.hash.startswith(lowered)}
    )
    if len(matches) == 1:
        return matches[0]
    if not matches:
        raise CliError(f"no event hash starts with {spec!r}")
    lines = [f"{len(matches)} event hashes start with {spec!r}; pass more characters:"]
    lines.extend(f"  {hash}" for hash in matches)
    raise CliError("\n".join(lines))


def _approved_proposals(log: Log) -> set[str]:
    """The proposal hashes an approval event has already resolved."""
    return {
        event.payload["proposal"]
        for event in log.events()
        if event.type == EventType.APPROVAL
    }


def _cmd_queue(args) -> int:
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    approved = _approved_proposals(log)
    proposals = [
        event
        for event in log.events()
        if event.type == EventType.REJECTED_CLAIM
        and event.payload.get("reason") == RejectReason.APPROVAL_REQUIRED.value
    ]
    if not args.show_all:
        proposals = [event for event in proposals if event.hash not in approved]

    if args.as_json:
        rows = [
            {
                "seq": event.seq,
                "proposal": event.hash,
                "proposed": event.payload.get("event", {}).get("type"),
                "submitter": event.payload.get("author"),
                "created_at": event.created_at,
                "status": "approved" if event.hash in approved else "pending",
            }
            for event in proposals
        ]
        print(json.dumps({"seq": folded.seq, "proposals": rows}, indent=2, sort_keys=True))
        return EXIT_OK

    if not proposals:
        print("queue empty: no proposals awaiting approval")
        return EXIT_OK

    print(f"proposals ({len(proposals)})")
    for event in proposals:
        embedded = event.payload.get("event", {})
        proposed = embedded.get("type", "?")
        submitter = event.payload.get("author", "?")
        status = "approved" if event.hash in approved else "pending"
        summary = _summarize_event(proposed, embedded.get("payload", {}), args.full)
        print(
            f"  seq {event.seq:<5} {_short(event.hash, args.full):<12} {status:<8} "
            f"{submitter:<6} {summary}"
        )
    return EXIT_OK


def _cmd_approve(args) -> int:
    author = _author(args)
    if author == Actor.AGENT.value:
        raise CliError("approve requires --author human or root")
    contract, log = _open(_store_root(args))
    proposal_hash = _resolve_event_hash(log, args.proposal)
    proposal = log.get_by_hash(proposal_hash)
    if proposal is None:
        raise CliError(f"no event matches {args.proposal!r}")
    if (
        proposal.type != EventType.REJECTED_CLAIM
        or proposal.payload.get("reason") != RejectReason.APPROVAL_REQUIRED.value
    ):
        raise CliError(f"{proposal_hash[:12]} is not a proposal awaiting approval")
    if proposal_hash in _approved_proposals(log):
        raise CliError(f"proposal {proposal_hash[:12]} is already approved")
    embedded = proposal.payload.get("event")
    if not isinstance(embedded, dict):
        raise CliError(f"proposal {proposal_hash[:12]} carries no embedded event")

    result = contract.append(embedded, author)
    if isinstance(result, Reject):
        detail = f" ({result.detail})" if result.detail else ""
        print(f"rejected: {result.reason}{detail}", file=sys.stderr)
        return EXIT_REFUSED
    accepted = result.event
    link = contract.append(
        {
            "type": "approval",
            "payload": {"proposal": proposal_hash, "event": accepted.hash},
        },
        author,
    )
    if isinstance(link, Reject):
        detail = f" ({link.detail})" if link.detail else ""
        print(f"rejected: {link.reason}{detail}", file=sys.stderr)
        return EXIT_REFUSED
    print(
        f"approved: seq {accepted.seq}  {accepted.hash[:12]}  "
        f"(approval seq {link.event.seq})"
    )
    return EXIT_OK


def _cmd_view(args) -> int:
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    kind, obj = _resolve_ref(folded, args.ref, args.type, args.fact_kind)
    if args.as_json:
        if kind == "topic":
            payload = _topic_json(obj, folded, contract)
        elif kind == "belief":
            payload = _belief_json(obj, folded, contract)
        elif kind == "artifact":
            payload = _artifact_json(obj, folded, log, contract)
        else:
            payload = _fact_json(obj, folded, log, contract)
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK
    if kind == "topic":
        print(_topic_text(obj, folded, contract, full=args.full))
    elif kind == "belief":
        print(_belief_text(obj, folded, contract, full=args.full))
    elif kind == "artifact":
        print(_artifact_text(obj, folded, log, contract, full=args.full))
    else:
        print(_fact_text(obj, folded, log, contract, full=args.full))
    return EXIT_OK


def _cmd_links(args) -> int:
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    kind, obj = _resolve_ref(folded, args.ref, args.type, collapse_facts=True)
    if kind == "topic":
        raise CliError(
            "links works for a belief, artifact, or fact; use `view` for a topic"
        )
    if kind in ("artifact", "belief"):
        anchor = obj.digest
    else:
        anchor = obj.claim_id
    outgoing = [link for link in folded.links if link.claim == anchor]
    incoming = [link for link in folded.links if link.target.hash == anchor]

    if args.as_json:
        payload = {
            "seq": folded.seq,
            "ref": anchor,
            "type": kind,
            "outgoing": [_link_json(link, folded, contract) for link in outgoing],
            "incoming": [_link_json(link, folded, contract) for link in incoming],
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK

    label = str(obj.kind) if kind == "fact" else kind
    lines = [f"links for {_short(anchor, args.full)}  ({label})"]
    lines.append(f"  outgoing ({len(outgoing)})")
    for link in outgoing:
        lines.append(
            f"    {link.relation!s:<12} -> {_short(link.target.hash, args.full)}"
            f"  [{_link_target_label(folded, link)}]  seq {link.seq}"
            f'  "{_span_text(contract, link.target)}"'
        )
    lines.append(f"  incoming ({len(incoming)})")
    for link in incoming:
        lines.append(
            f"    {link.relation!s:<12} <- {_short(link.claim, args.full)}"
            f"  seq {link.seq}  \"{_span_text(contract, link.target)}\""
        )
    print("\n".join(lines))
    return EXIT_OK


def _cmd_names(args) -> int:
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    if args.name is None:
        if args.as_json:
            payload = {
                "seq": folded.seq,
                "names": dict(sorted(folded.names.items())),
            }
            print(json.dumps(payload, indent=2, sort_keys=True))
            return EXIT_OK
        if not folded.names:
            print("name registry is empty")
            return EXIT_OK
        print(f"names ({len(folded.names)})")
        for name in sorted(folded.names):
            print(f"  {name!r} -> {folded.names[name]}")
        return EXIT_OK

    target = folded.names.get(args.name)
    if target is None:
        topic_matches = _topic_matches(folded, args.name)
        if len(topic_matches) > 1:
            raise CliError(
                f"ambiguous name {args.name!r}; matches topics: "
                + ", ".join(topic_matches)
            )
        if topic_matches:
            target = topic_matches[0]
    if target is None:
        raise CliError(f"no name or topic matches {args.name!r}")
    if args.as_json:
        print(json.dumps({"name": args.name, "id": target}, indent=2, sort_keys=True))
    else:
        print(target)
    return EXIT_OK


def _cmd_search(args) -> int:
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    only = set(args.only) if args.only else None
    hits = search(
        folded,
        contract.resolve,
        args.query,
        only=only,
        case_sensitive=args.case_sensitive,
    )
    hits = hits[: max(0, args.limit)]

    if args.as_json:
        payload = {
            "seq": folded.seq,
            "query": args.query,
            "results": [_search_hit_json(hit) for hit in hits],
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK

    if not hits:
        print(f'no matches for "{args.query}"')
        return EXIT_OK

    print(f'search "{args.query}" ({len(hits)})')
    for hit in hits:
        print("  " + _search_line(hit, args.full))
    return EXIT_OK


def _search_hit_json(hit) -> dict:
    return {
        "type": hit.type,
        "seq": hit.seq,
        "matched_field": hit.matched_field,
        "snippet": hit.snippet,
        "digest": hit.digest,
        "claim": hit.claim,
        "claim_id": hit.claim_id,
        "topic_id": hit.topic_id,
        "standing": hit.standing,
        "value": hit.value,
        "name": hit.name,
        "source_uri": hit.source_uri,
        "kind": hit.kind,
        "sensitivity": hit.sensitivity,
    }


def _sensitivity_suffix(sensitivity: str | None) -> str:
    if sensitivity is None:
        return ""
    return f"  (marked ({sensitivity}))" if sensitivity else "  (marked)"


def _search_line(hit, full: bool) -> str:
    if hit.type == "belief":
        return (
            f"belief    {_short(hit.digest, full):<12} {hit.standing:<15} "
            f'"{hit.snippet}"{_sensitivity_suffix(hit.sensitivity)}'
        )
    if hit.type == "artifact":
        kind = f"[{hit.kind}]" if hit.kind else "[artifact]"
        uri = hit.source_uri or ""
        return (
            f"artifact  {_short(hit.digest, full):<12} {kind:<12} {uri}"
            f'  "{hit.snippet}"{_sensitivity_suffix(hit.sensitivity)}'
        )
    if hit.type == "fact":
        return (
            f"fact      {hit.claim} = {hit.value!r}"
            f"{_sensitivity_suffix(hit.sensitivity)}"
        )
    name = f'"{hit.name}"' if hit.name else ""
    return f"topic     {_short(hit.topic_id, full):<12} {name}".rstrip()


def _cmd_fold(args) -> int:
    contract, _ = _open(_store_root(args))
    if args.as_json:
        print(json.dumps(contract.fold_json(args.seq), indent=2, sort_keys=True))
        return EXIT_OK
    folded = contract.fold(args.seq)
    print(_format_fold(folded, contract, full=args.full))
    return EXIT_OK


def _cmd_graph(args) -> int:
    contract, _ = _open(_store_root(args))
    folded = contract.fold(args.seq)
    graph = topic_graph(folded, full=args.full)
    render = {"mermaid": to_mermaid, "dot": to_dot, "tree": to_tree}[args.format]
    print(render(graph, seq=folded.seq))
    return EXIT_OK


def _cmd_log(args) -> int:
    _, log = _open(_store_root(args))
    events = list(log.events())
    if args.tail is not None:
        events = events[-args.tail :]
    for event in events:
        print(
            f"{event.seq:>4}  {event.type!s:<16} {event.author:<6}"
            f" {_short(event.hash, args.full)}  {_summarize(event, args.full)}"
        )
    return EXIT_OK


def _cmd_history(args) -> int:
    _, log = _open(_store_root(args))
    arrivals: list[tuple[str, Event]] = []
    for event in log.events():
        if event.type == EventType.ARTIFACT_ARRIVED:
            uri = event.payload.get("source_uri")
            if uri:
                arrivals.append((uri, event))

    candidates = sorted({uri for uri, _event in arrivals})
    target = args.uri
    if target not in candidates:
        suffix_matches = [uri for uri in candidates if uri.endswith("/" + target)]
        if len(suffix_matches) == 1:
            target = suffix_matches[0]
        elif len(suffix_matches) > 1:
            print(f"{len(suffix_matches)} sources match {args.uri!r}:", file=sys.stderr)
            for uri in suffix_matches:
                print(f"  {uri}", file=sys.stderr)
            return EXIT_USAGE
        else:
            raise CliError(f"no recorded source matches {args.uri!r}")

    versions = [
        (event.seq, event.created_at, event.payload["sha256"], event.payload.get("size"))
        for uri, event in arrivals
        if uri == target
    ]
    versions.sort(reverse=True)
    print(f"{target}  ({len(versions)} versions)")
    for seq, created_at, digest, size in versions:
        size_text = f"{size} B" if size is not None else "-"
        print(f"  seq {seq:<5} {created_at}  {size_text:>9}  {_short(digest, args.full)}")
    return EXIT_OK


def _resolve_blob_digest(folded: Fold, spec: str) -> str:
    """A full digest, or a unique prefix of a live artifact/belief digest.

    A full digest passes through untouched so ``show`` keeps serving any blob
    in the CAS (including unreferenced ``put`` bytes); a prefix resolves only
    against the fold's live content.
    """
    if len(spec) == 64 and _is_hex_prefix(spec):
        return spec
    if not _is_hex_prefix(spec):
        raise CliError(f"not a digest or unique digest prefix: {spec!r}")
    candidates = sorted(set(folded.artifacts) | set(folded.beliefs))
    matches = [digest for digest in candidates if digest.startswith(spec.lower())]
    if len(matches) == 1:
        return matches[0]
    if not matches:
        raise CliError(f"no live artifact or belief digest starts with {spec!r}")
    lines = [f"{len(matches)} live digests start with {spec!r}; pass more characters:"]
    lines.extend(f"  {digest}" for digest in matches)
    raise CliError("\n".join(lines))


def _span_from_spec(contract: Contract, folded: Fold, spec: str) -> Span:
    """Parse ``HASH[:OFFSET[:LENGTH]]`` into a Span; length defaults to the end."""
    parts = spec.split(":")
    if len(parts) > 3:
        raise CliError(f"bad span {spec!r} (expected HASH[:OFFSET[:LENGTH]])")
    digest = _resolve_blob_digest(folded, parts[0])
    try:
        offset = int(parts[1]) if len(parts) > 1 and parts[1] else 0
        length = int(parts[2]) if len(parts) > 2 and parts[2] else None
    except ValueError:
        raise CliError(f"bad span {spec!r} (offsets must be integers)") from None
    if offset < 0 or (length is not None and length < 0):
        raise CliError("span offset and length must be non-negative")
    if length is None:
        length = _blob_size(contract, digest) - offset
        if length < 0:
            raise CliError(f"offset {offset} is past the end of the blob")
    return Span(digest, offset, length)


def _resolve_span(contract: Contract, span: Span) -> bytes:
    try:
        return contract.resolve(span)
    except KeyError:
        raise CliError(f"no blob {span.hash[:12]} in the CAS") from None
    except ValueError as error:
        raise CliError(str(error)) from None


def _cmd_show(args) -> int:
    if (args.digest is None) == (args.uri is None):
        raise CliError("give exactly one of a digest/span or --uri")
    contract, _ = _open(_store_root(args))
    if args.uri is not None:
        artifact = _artifact_by_uri(contract.fold(), args.uri)
        if artifact is None:
            raise CliError(f"no live artifact source matches {args.uri!r}")
        data = _resolve_blob(contract, artifact.digest)
    elif ":" in args.digest:
        folded = contract.fold()
        data = _resolve_span(contract, _span_from_spec(contract, folded, args.digest))
    elif len(args.digest) == 64 and _is_hex_prefix(args.digest):
        # A full digest names a blob directly; no fold needed to restore it.
        data = _resolve_blob(contract, args.digest)
    else:
        data = _resolve_blob(contract, _resolve_blob_digest(contract.fold(), args.digest))
    if args.out:
        _write_restored(args.out, data)
        print(f"wrote {len(data)} bytes to {args.out}")
    else:
        sys.stdout.buffer.write(data)
    return EXIT_OK


def _write_restored(destination: str, data: bytes) -> None:
    """Write restored bytes owner-only (0600), refusing a symlinked destination.

    A restored blob is store content and may be sensitive; the default
    ``write_bytes`` would make it world-readable. ``O_NOFOLLOW`` refuses to
    write *through* a symlink, so ``--out`` cannot be aimed at something else.
    The chmod also tightens a pre-existing destination whose mode was wider.
    """
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(destination, flags, 0o600)
    except OSError as error:
        if error.errno == errno.ELOOP:
            raise CliError(f"refusing to write through a symlink: {destination}") from None
        raise CliError(str(error)) from None
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
        os.chmod(destination, 0o600)
    except OSError as error:
        raise CliError(str(error)) from None


def _cmd_diff(args) -> int:
    contract, _ = _open(_store_root(args))
    left = _resolve_blob(contract, args.a)
    right = _resolve_blob(contract, args.b)
    try:
        left_text = left.decode("utf-8")
        right_text = right.decode("utf-8")
    except UnicodeDecodeError:
        raise CliError("one or both blobs are not UTF-8 text; diff not available") from None
    lines = difflib.unified_diff(
        left_text.splitlines(),
        right_text.splitlines(),
        fromfile=_short(args.a, False),
        tofile=_short(args.b, False),
        lineterm="",
    )
    printed = False
    for line in lines:
        print(line)
        printed = True
    if not printed:
        print("no differences")
    return EXIT_OK


def _cmd_verify(args) -> int:
    contract, _ = _open(_store_root(args))
    if not contract.verify():
        print("CHAIN BROKEN: verify() failed")
        return EXIT_REFUSED
    folded = contract.fold()
    head = contract.head_hash()
    suffix = f", head {head[:12]}" if head else ""
    if not contract.verify(blobs=True):
        print(f"chain ok: {folded.seq} events{suffix}")
        print("CONTENT BROKEN: a stored blob does not hash to its digest")
        return EXIT_REFUSED
    print(f"chain ok: {folded.seq} events{suffix}")
    print("content ok: every artifact and belief blob hashes to its digest")
    return EXIT_OK


def _short(value: str, full: bool) -> str:
    return value if full else value[:12]


def _excerpt(contract: Contract, digest: str) -> str:
    try:
        text = " ".join(contract.resolve(digest).decode("utf-8", errors="replace").split())
    except KeyError:
        return "(prose missing from the CAS)"
    return text[:64] + "..." if len(text) > 64 else text


def _format_fold(folded: Fold, contract: Contract, *, full: bool) -> str:
    lines = [f"fold at seq {folded.seq}"]

    if folded.topics:
        lines.append(f"\ntopics ({len(folded.topics)})")
        for topic_id in sorted(folded.topics):
            topic = folded.topics[topic_id]
            label = f' "{topic.name}"' if topic.name else ""
            bits = []
            if topic.subtopics:
                bits.append("subtopics: " + ", ".join(sorted(topic.subtopics)))
            if topic.see_also:
                bits.append("see-also: " + ", ".join(sorted(topic.see_also)))
            extra = f"  ({'; '.join(bits)})" if bits else ""
            lines.append(f"  {topic_id}{label}{extra}")

    if folded.beliefs:
        lines.append(f"\nbeliefs ({len(folded.beliefs)})")
        superseded_by = {
            belief.supersedes: digest
            for digest, belief in folded.beliefs.items()
            if belief.supersedes is not None
        }
        for digest in sorted(folded.beliefs, key=lambda d: folded.beliefs[d].seq):
            belief = folded.beliefs[digest]
            if belief.current:
                mark = "[current]"
            else:
                mark = f"[superseded by {_short(superseded_by.get(digest, ''), full)}]"
            lines.append(
                f'  {belief.standing:<15} {_short(digest, full)}  {mark}  '
                f'"{_excerpt(contract, digest)}"'
            )

    if folded.links:
        lines.append(f"\nlinks ({len(folded.links)})")
        for link_record in folded.links:
            if link_record.target_kind:
                label = str(link_record.target_kind)
            elif link_record.target.hash in folded.artifacts:
                label = "artifact"
            elif link_record.target.hash in folded.beliefs:
                label = "belief"
            else:
                label = "?"
            lines.append(
                f"  {link_record.relation!s:<12} {_short(link_record.claim, full)}"
                f" -> {_short(link_record.target.hash, full)}  [{label}]"
            )

    if folded.artifacts:
        lines.append(f"\nartifacts ({len(folded.artifacts)})")
        for digest in sorted(folded.artifacts):
            artifact = folded.artifacts[digest]
            parts = []
            if artifact.kind:
                parts.append(f"[{artifact.kind}]")
            parts.extend(
                part
                for part in (
                    artifact.mime,
                    f"{artifact.size} B" if artifact.size is not None else None,
                    artifact.source_uri,
                )
                if part
            )
            lines.append(f"  {_short(digest, full)}  {'  '.join(parts)}".rstrip())

    if folded.facts:
        lines.append(f"\nregistry ({len(folded.facts)})")
        for kind, fact_id in sorted(folded.facts, key=lambda key: (key[0].value, key[1])):
            fact = folded.facts[(kind, fact_id)]
            label = fact.claim
            if kind == FactKind.MEMBERSHIP:
                pair = parse_membership_key(label)
                if pair is not None:
                    lines.append(f"  membership {pair[0]} <- {_short(pair[1], full)}")
                    continue
            lines.append(f"  {kind!s:<10} {label} = {fact.value!r}")

    if folded.membership:
        lines.append("\nmembership")
        for topic_id in sorted(folded.membership):
            items = ", ".join(
                _short(item, full) for item in sorted(folded.membership[topic_id])
            )
            lines.append(f"  {topic_id}: {items}")

    if folded.names:
        lines.append("\nnames")
        for name in sorted(folded.names):
            lines.append(f"  {name!r} -> {folded.names[name]}")

    if folded.sensitivity:
        lines.append("\nsensitivity")
        for digest in sorted(folded.sensitivity):
            level = folded.sensitivity[digest]
            lines.append(f"  {_short(digest, full)}" + (f"  ({level})" if level else ""))

    if folded.misc:
        count = len(folded.misc)
        shown = ", ".join(_short(item, full) for item in folded.misc[:10])
        more = f" (+{count - 10} more)" if count > 10 else ""
        lines.append(f"\nmisc ({count}): {shown}{more}")

    return "\n".join(lines)


def _summarize(event: Event, full: bool) -> str:
    return _summarize_event(event.type, event.payload, full)


def _summarize_event(type_, payload: dict, full: bool) -> str:
    summary = json.dumps(payload, ensure_ascii=False)
    if type_ == EventType.REJECTED_CLAIM:
        refused = payload.get("event", {}).get("type")
        summary = f"{payload['reason']}  (refused {refused})"
    elif type_ == EventType.APPROVAL:
        summary = (
            f"approves {_short(payload['proposal'], full)}"
            f" -> {_short(payload['event'], full)}"
        )
    elif type_ == EventType.FACT_ADDED or type_ == EventType.FACT_REPLACED:
        summary = f"{payload['kind']}  {payload['claim']} = {payload['value']!r}"
        if payload["kind"] == "membership":
            pair = parse_membership_key(payload["claim"])
            if pair is not None:
                summary = f"membership  {pair[0]} <- {_short(pair[1], full)}"
    elif type_ == EventType.ARTIFACT_ARRIVED:
        uri = f"  {payload['source_uri']}" if payload.get("source_uri") else ""
        summary = _short(payload["sha256"], full) + uri
    elif type_ == EventType.BELIEF_ADDED:
        summary = _short(payload["sha256"], full)
    elif type_ == EventType.WITHDRAW:
        summary = f"{_short(payload['target'], full)}  ({payload['reason']})"
    elif type_ == EventType.EDGE:
        summary = f"{payload['from']} -> {payload['to']}  ({payload['relation']})"
    elif type_ == EventType.LINK:
        target = payload["target"]["hash"]
        summary = (
            f"{_short(payload['claim'], full)} -> {_short(target, full)}  ({payload['relation']})"
        )
    elif type_ == EventType.TOPIC_CREATE:
        summary = payload["id"] + (f'  "{payload["name"]}"' if payload.get("name") else "")
    elif type_ == EventType.SENSITIVITY_MARK:
        level = f"  ({payload['level']})" if payload.get("level") else ""
        summary = _short(payload["target"], full) + level
    return summary if full else summary[:80]
