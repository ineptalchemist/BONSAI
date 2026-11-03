"""Read-only commands: navigation, search, projections, and the log.

These commands never require ``--author`` and never append an event. They read
the fold (``topics``/``view``/``links``/``names``/``search``/``fold``/``graph``)
or the raw log where the fold does not carry the answer (``log``, ``history``,
``show``, ``diff``, ``verify``).
"""

from __future__ import annotations

import difflib
import json
import os
import shlex
import sys

from ..projection.conventions import check, check_topic
from ..projection.fold import resolved_items, tracked_facts
from ..projection.forks import FORK_ROOT_NAME, fork_roots, forks
from ..projection.graph import to_dot, to_mermaid, to_tree, topic_graph
from ..projection.schema import schema_filings
from ..retrieval.recall import K1, WEIGHTS, B, recall_result
from ..retrieval.search import search
from ..retrieval.text import tokens
from ..substrate.events import EventType
from ..substrate.identity import sha256_hex
from ..substrate.log import Event
from ..substrate.text import SCAR_KEY_VERSION
from ..substrate.trunk import path_for_uri
from .common import (
    EXIT_OK,
    EXIT_REFUSED,
    EXIT_USAGE,
    CliError,
    _open,
    _registry,
    _resolve_blob,
    _short,
    _store_root,
    _write_restored,
)
from .format import (
    _artifact_json,
    _artifact_text,
    _belief_json,
    _belief_text,
    _fact_json,
    _fact_text,
    _format_fold,
    _link_json,
    _link_target_label,
    _recall_hit_json,
    _recall_line,
    _scar_json,
    _scar_line,
    _search_hit_json,
    _search_line,
    _span_text,
    _summarize,
    _summarize_event,
    _topic_json,
    _topic_parents,
    _topic_text,
)
from .resolve import (
    _approved_proposals,
    _embedded_event,
    _embedded_payload,
    _head_digest,
    _is_hex_prefix,
    _live_arrivals_by_uri,
    _proposals,
    _resolve_blob_digest,
    _resolve_ref,
    _resolve_span,
    _resolve_topic,
    _span_from_spec,
    _topic_matches,
    _uri_key,
)


def _cmd_topics(args) -> int:
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    schemas = schema_filings(folded)
    if args.as_json:
        payload = {
            "seq": folded.seq,
            "topics": [
                {
                    "id": topic_id,
                    "name": folded.topics[topic_id].name,
                    "items": len(resolved_items(folded, topic_id)),
                    "schemas": [
                        filing.head for filing in schemas.get(topic_id, [])
                    ],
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
        bits = [f"{len(resolved_items(folded, topic_id))} items"]
        if schemas.get(topic_id):
            count = len(schemas[topic_id])
            bits.append("schema" if count == 1 else f"schemas x{count}")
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
        print(f"\nmisc: {len(folded.misc)} unlinked items (see `bonsai fold`)")
    return EXIT_OK


def _cmd_edges(args) -> int:
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    topic = _resolve_topic(folded, args.topic) if args.topic is not None else None

    events = list(log.events())
    withdrawn = log.withdrawn()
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


def _cmd_forks(args) -> int:
    """List open and closed design forks, derived from the topic DAG (D89)."""
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    roots = fork_roots(folded)
    if not roots:
        print(f"no `{FORK_ROOT_NAME}` topic; nothing to derive")
        return EXIT_OK
    if len(roots) > 1:
        listed = ", ".join(_short(root, args.full) for root in roots)
        # An ambiguous root is an unresolvable reference: report it on stderr
        # with the usage exit code, so `--json` never emits prose on stdout.
        raise CliError(
            f"{len(roots)} topics are named `{FORK_ROOT_NAME}` ({listed}); "
            "rename or withdraw all but one"
        )
    items = forks(folded)
    if args.as_json:
        print(
            json.dumps(
                {
                    "seq": folded.seq,
                    "forks": [
                        {
                            "id": item.topic_id,
                            "name": item.name,
                            "closed": item.closed,
                            "decisions": [
                                {
                                    "digest": decision.digest,
                                    "author": decision.author,
                                    "filed": list(decision.filed),
                                }
                                for decision in item.decisions
                            ],
                        }
                        for item in items
                    ],
                },
                indent=2,
                sort_keys=True,
            )
        )
        return EXIT_OK

    if not items:
        print("no forks")
        return EXIT_OK
    open_forks = [item for item in items if not item.closed]
    closed = [item for item in items if item.closed]
    print(f"forks ({len(items)}): {len(open_forks)} open, {len(closed)} closed")
    for item in open_forks:
        print(f"  open    {item.topic_id:<8} {item.name or ''}".rstrip())
    for item in closed:
        decisions = ", ".join(
            f"{_short(decision.digest, args.full)} ({decision.author})"
            for decision in item.decisions
        )
        print(f"  closed  {item.topic_id:<8} {item.name or ''}  <- {decisions}".rstrip())
    return EXIT_OK


def _cmd_scars(args) -> int:
    """List refuted claims (withdraw reason: false) and their declared reversals."""
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    if args.as_json:
        payload = {
            "seq": folded.seq,
            "scar_key_version": SCAR_KEY_VERSION,
            "scars": [_scar_json(scar) for scar in folded.scars],
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK
    if not folded.scars:
        print("no scars: nothing has been withdrawn as false")
        return EXIT_OK
    print(f"scars ({len(folded.scars)})")
    for scar in folded.scars:
        print(_scar_line(scar, full=args.full))
    return EXIT_OK


def _cmd_queue(args) -> int:
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    approved = _approved_proposals(log)
    proposals = _proposals(log, include_approved=args.show_all)
    if args.proposal_type is not None:
        proposals = [
            event
            for event in proposals
            if _embedded_event(event).get("type") == args.proposal_type
        ]
    if args.uri is not None:
        proposals = [
            event
            for event in proposals
            if str(_embedded_payload(event).get("source_uri") or "").startswith(args.uri)
        ]
    if args.limit is not None:
        if args.limit < 0:
            raise CliError("--limit must not be negative")
        proposals = proposals[: args.limit]

    if args.ids:
        for event in proposals:
            print(event.hash)
        return EXIT_OK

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
            f"{submitter:<6} {proposed:<16} {summary}"
        )
    return EXIT_OK


def _cmd_view(args) -> int:
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    kind, obj = _resolve_ref(folded, args.ref, args.type, args.fact_kind)
    # A state hint, computed CLI-side: it must never enter the fold or a
    # checkpoint (C2), so the format helpers stay fold-only.
    is_tracked = (
        kind == "artifact"
        and obj.source_uri is not None
        and obj.source_uri in tracked_facts(folded)
    )
    if args.as_json:
        if kind == "topic":
            payload = _topic_json(obj, folded, contract)
        elif kind == "belief":
            payload = _belief_json(obj, folded, contract)
        elif kind == "artifact":
            payload = _artifact_json(obj, folded, log, contract)
            payload["tracked"] = is_tracked
        else:
            payload = _fact_json(obj, folded, log, contract)
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK
    if kind == "topic":
        print(_topic_text(obj, folded, contract, full=args.full))
    elif kind == "belief":
        print(_belief_text(obj, folded, log, contract, full=args.full))
    elif kind == "artifact":
        print(_artifact_text(obj, folded, log, contract, full=args.full))
        if is_tracked:
            print("  tracked: yes")
    else:
        print(_fact_text(obj, folded, log, contract, full=args.full))
    return EXIT_OK


def _find_digest(root, digest: str, *, exclude) -> object | None:
    """Find a file under ``root`` whose bytes hash to ``digest`` (the `moved` state)."""
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames[:] = [name for name in dirnames if not name.startswith(".")]
        for name in filenames:
            if name.startswith("."):
                continue
            candidate = os.path.join(dirpath, name)
            try:
                if os.path.realpath(candidate) == os.path.realpath(exclude):
                    continue
                with open(candidate, "rb") as handle:
                    if sha256_hex(handle.read()) == digest:
                        return candidate
            except OSError:
                continue
    return None


def _cmd_tracked(args) -> int:
    """The drift report: each tracked source against the disk (read-only).

    Reads the fold and the disk but writes nothing. States: ``current``,
    ``behind``, ``source-gone``, ``moved`` (``--deep`` only), ``unresolvable``
    (root label not registered), ``no-version`` (tracked, no live version), and
    ``ambiguous`` (a forked lineage has no single head).
    """
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    tracked = tracked_facts(folded)
    live = _live_arrivals_by_uri(log)
    registry = _registry()
    roots = registry.roots_for(
        args.trunk or os.environ.get("BONSAI_TRUNK") or registry.current or ""
    )

    rows: list[dict] = []
    for uri in sorted(tracked):
        row: dict = {
            "uri": uri,
            "state": None,
            "head": None,
            "path": None,
            "date": None,
        }
        arrivals = live.get(uri)
        if not arrivals:
            row["state"] = "no-version"
            rows.append(row)
            continue
        event = log.event_at(arrivals[-1][0])
        if event is not None:
            row["date"] = event.created_at[:10]
        try:
            head = _head_digest(folded, live, uri)
        except CliError:
            row["state"] = "ambiguous"
            rows.append(row)
            continue
        row["head"] = head

        path = path_for_uri(uri, roots)
        if path is None:
            row["state"] = "unresolvable"
            rows.append(row)
            continue
        row["path"] = str(path)
        if path.is_file():
            row["state"] = (
                "current" if sha256_hex(path.read_bytes()) == head else "behind"
            )
            rows.append(row)
            continue

        row["state"] = "source-gone"
        if args.deep:
            root = roots.get(uri.partition("/")[0])
            moved = _find_digest(root, head, exclude=path) if root is not None else None
            if moved is not None:
                row["state"] = "moved"
                row["path"] = moved
        rows.append(row)

    selected = [row for row in rows if not args.stale or row["state"] != "current"]
    if args.as_json:
        print(json.dumps({"tracked": selected}, indent=2, sort_keys=True))
        return EXIT_OK
    if not tracked:
        print("no tracked sources; mark one with `track <path>`")
        return EXIT_OK
    if not selected:
        print("all tracked sources are current")
        return EXIT_OK
    print(f"tracked ({len(selected)})")
    for row in selected:
        head = row["head"][:12] if row["head"] else "-"
        date = row["date"] or "-"
        print(f"  {row['state']:<12} {row['uri']:<40} {date}  {head}")
        if row["state"] == "moved":
            print(f"      moved to {row['path']}")
            print(f"      re-bind: track {shlex.quote(row['path'])}")
            print(f"      then:    untrack {row['uri']} --reason replaced")
        elif row["state"] in ("source-gone", "no-version"):
            print(f"      stop:    untrack {row['uri']} --reason false")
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
    kinds = set(args.kinds) if args.kinds else None
    try:
        hits = search(
            folded,
            contract.resolve,
            args.query,
            only=only,
            kinds=kinds,
            origins=set(args.origins) if args.origins else None,
            approved=args.approved,
            match=args.match,
            any_terms=args.any_terms,
            case_sensitive=args.case_sensitive,
        )
    except ValueError as error:
        raise CliError(str(error)) from None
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


def _cmd_recall(args) -> int:
    contract, _ = _open(_store_root(args))
    folded = contract.fold()
    only = set(args.only) if args.only else None
    kinds = set(args.kinds) if args.kinds else None
    try:
        result = recall_result(
            folded,
            contract.resolve,
            args.query,
            only=only,
            kinds=kinds,
            require_all=args.require_all,
            limit=args.limit,
        )
    except ValueError as error:
        raise CliError(str(error)) from None
    hits = result.results
    hint = not tokens(args.query)

    if args.as_json:
        payload = {
            "seq": folded.seq,
            "query": args.query,
            "method": "scan",
            "analyzer_version": result.analyzer_version,
            "params": {"k1": K1, "b": B, "weights": dict(WEIGHTS)},
            "corpus": {
                "documents": result.stats.documents,
                "bytes": result.stats.corpus_bytes,
                "max_document_bytes": result.stats.max_document_bytes,
            },
            "results": [_recall_hit_json(hit) for hit in hits],
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_OK

    if hint:
        print(
            "query has no analyzable tokens; "
            "use `search --phrase` for a literal match",
            file=sys.stderr,
        )

    if not hits:
        print(f'no matches for "{args.query}"')
        return EXIT_OK

    print(f'recall "{args.query}" ({len(hits)})')
    for hit in hits:
        print("  " + _recall_line(hit, args.full))
    return EXIT_OK


# --- projections and the log --------------------------------------------------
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


def _cmd_show(args) -> int:
    if (args.digest is None) == (args.uri is None):
        raise CliError("give exactly one of a digest/span or --uri")
    contract, log = _open(_store_root(args))
    if args.uri is not None:
        folded = contract.fold()
        live = _live_arrivals_by_uri(log)
        uri = _uri_key(live, args.uri, missing_ok=True)
        if uri is None:
            raise CliError(f"no live artifact source matches {args.uri!r}")
        data = _resolve_blob(contract, _head_digest(folded, live, uri))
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


def _cmd_check(args) -> int:
    """Report convention findings; a hard finding fails the check."""
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    if args.topic is not None:
        topic_id = _resolve_topic(folded, args.topic)
        violations = check_topic(folded, topic_id)
        scope = f"topic {topic_id}"
    else:
        topic_id = None
        violations = check(folded, log)
        scope = f"{len(folded.topics)} topics"
    failing = any(
        violation.severity == "error" for violation in violations
    ) or (args.strict and bool(violations))

    if args.as_json:
        payload = {
            "seq": folded.seq,
            "topic": topic_id,
            "violations": [
                {
                    "code": violation.code,
                    "subject": violation.subject,
                    "message": violation.message,
                    "severity": violation.severity,
                }
                for violation in violations
            ],
        }
        print(json.dumps(payload, indent=2, sort_keys=True))
        return EXIT_REFUSED if failing else EXIT_OK

    if not violations:
        print(f"conventions check ok ({scope})")
        return EXIT_OK
    count = len(violations)
    print(
        f"conventions check ({scope}, "
        f"{count} finding{'s' if count != 1 else ''})"
    )
    for violation in violations:
        subject = _short(violation.subject, args.full)
        print(
            f"  {violation.severity:<7} {violation.code:<20} "
            f"{subject:<14} {violation.message}"
        )
    return EXIT_REFUSED if failing else EXIT_OK
