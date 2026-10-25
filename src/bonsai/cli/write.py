"""Write and store-admin commands.

Every write states its author and goes through the contract, so the write-gate
is the only authority on what lands. Store admin (``init``/``put`` and the
Trunk verbs) lives here too because it creates or removes the thing the other
commands open.
"""

from __future__ import annotations

import fnmatch
import json
import math
import mimetypes
import os
import shutil
import sqlite3
import sys
from pathlib import Path

from ..contract import Contract
from ..projection.fold import (
    lineage_component,
    membership_key,
    resolved_items,
    tracked_facts,
)
from ..substrate.authority import Actor
from ..substrate.events import EventType, FactKind, RejectReason
from ..substrate.identity import claim_id, sha256_hex
from ..substrate.log import Log, Reject
from ..substrate.trunk import (
    default_store_path,
    path_for_uri,
    uri_for_path,
    valid_name,
    valid_root_label,
)
from .common import (
    EXIT_INTERNAL,
    EXIT_OK,
    EXIT_REFUSED,
    CliError,
    _author,
    _blob_size,
    _open,
    _print_reject,
    _read_bytes,
    _registry,
    _reject_trunk_flag,
    _store_root,
    _write,
)
from .format import _summarize_event
from .resolve import (
    _approved_proposals,
    _latest_arrivals,
    _live_arrivals_by_uri,
    _match_digest_prefix,
    _proposal_label,
    _resolve_item,
    _resolve_proposal,
    _resolve_topic,
    _resolve_withdraw_target,
    _uri_key,
)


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


def _cmd_roots(args) -> int:
    """List a Trunk's source roots, or add one (``roots add <label> <path>``)."""
    if args.root is not None:
        raise CliError("roots are registered per Trunk; use --trunk, not --root")
    registry = _registry()
    trunk = args.trunk or os.environ.get("BONSAI_TRUNK") or registry.current
    if trunk is None:
        raise CliError("no current Trunk; climb into one or pass --trunk")
    if registry.get(trunk) is None:
        raise CliError(f"no Trunk named {trunk!r}; run `climb` to list them")

    mapping = registry.roots_for(trunk)
    if args.action is None:
        if args.as_json:
            print(
                json.dumps(
                    {label: str(path) for label, path in sorted(mapping.items())},
                    indent=2,
                    sort_keys=True,
                )
            )
            return EXIT_OK
        if not mapping:
            print(
                f"no roots registered for {trunk!r}; "
                "add one: bonsai roots add <label> <path>"
            )
            return EXIT_OK
        print(f"roots for {trunk!r} ({len(mapping)})")
        for label, path in sorted(mapping.items()):
            print(f"  {label:<20} {path}")
        return EXIT_OK

    if args.label is None or args.path is None:
        raise CliError("`roots add` needs a label and an absolute path")
    if not valid_root_label(args.label):
        raise CliError(
            f"invalid root label {args.label!r} "
            "(one path component: letters, digits, '.', '_', '-')"
        )
    path = Path(args.path).expanduser()
    if not path.is_absolute():
        raise CliError(f"root path must be absolute: {args.path}")
    if not path.is_dir():
        raise CliError(f"root path is not a directory: {path}")
    resolved = path.resolve()
    if args.label in mapping and mapping[args.label].resolve() != resolved:
        raise CliError(
            f"Trunk {trunk!r} already has root {args.label!r} at "
            f"{mapping[args.label]}; choose another label"
        )
    registry.add_root(trunk, args.label, resolved)
    registry.save()
    print(f"root {args.label!r} -> {resolved} ({trunk!r})")
    return EXIT_OK


# --- note tracking (D79–D83) --------------------------------------------------
def _current_trunk(args, registry) -> str | None:
    return args.trunk or os.environ.get("BONSAI_TRUNK") or registry.current


def _track_target(args, contract, registry) -> tuple[str, Path | None]:
    """Resolve ``track``'s argument to ``(source_uri, optional disk path)``."""
    ref = args.ref
    roots = registry.roots_for(_current_trunk(args, registry) or "")
    candidate = Path(ref).expanduser()
    if candidate.is_absolute() or candidate.exists():
        match = uri_for_path(candidate, roots)
        if match is None:
            raise CliError(
                f"{ref!r} is under no registered root; "
                "run `roots add <label> <path>` first"
            )
        _label, uri = match
        return uri, candidate.resolve()

    live_uris = {
        artifact.source_uri
        for artifact in contract.fold().artifacts.values()
        if artifact.source_uri
    }
    match = _uri_key(live_uris, ref, missing_ok=True)
    if match is not None:
        return match, path_for_uri(match, roots)
    raise CliError(
        f"{ref!r} is neither an existing path under a registered root "
        "nor a recorded source URI"
    )


def _arrival_payload(
    contract: Contract,
    path: Path,
    uri: str,
    data: bytes,
    *,
    kind: str | None,
    supersedes: str | None,
) -> dict:
    payload: dict = {
        "sha256": contract.put(data),
        "size": len(data),
        "source_uri": uri,
    }
    mime = mimetypes.guess_type(path.name)[0]
    if mime:
        payload["mime"] = mime
    if supersedes is not None:
        payload["supersedes"] = supersedes
    if kind is not None:
        payload["kind"] = kind
    return payload


def _cmd_track(args) -> int:
    """Mark a source as tracked, mirroring its current bytes when needed."""
    author = _author(args)
    contract, log = _open(_store_root(args))
    registry = _registry()
    uri, path = _track_target(args, contract, registry)

    folded = contract.fold()
    if uri in tracked_facts(folded):
        print(f"already tracked: {uri}")
        return EXIT_OK

    head = _latest_arrivals(log).get(uri)
    is_agent = author == Actor.AGENT.value
    if is_agent and head is None:
        raise CliError(
            f"{uri!r} has no live arrival; an agent may only track an existing "
            "document (a human must arrive the first version)"
        )

    arrived = False
    if not is_agent:
        data = None
        if head is None:
            if path is None or not path.is_file():
                raise CliError(
                    f"{uri!r} has no live arrival and no readable file; "
                    "register a root or arrive the bytes first"
                )
            data = path.read_bytes()
        elif path is not None and path.is_file():
            candidate = path.read_bytes()
            if sha256_hex(candidate) != head:
                data = candidate
        if data is not None:
            kind = args.kind
            if kind is None:
                inherited = (
                    folded.artifacts[head].kind
                    if head is not None and head in folded.artifacts
                    else None
                )
                kind = inherited.value if inherited is not None else "note"
            payload = _arrival_payload(
                contract,
                path,
                uri,
                data,
                kind=kind,
                supersedes=head,
            )
            result = contract.append(
                {"type": "artifact-arrived", "payload": payload}, author
            )
            if isinstance(result, Reject):
                _print_reject(result, log=log)
                return EXIT_REFUSED
            arrived = True

    result = contract.append(
        {
            "type": "fact-added",
            "payload": {"claim": uri, "kind": FactKind.TRACK.value, "value": True},
        },
        author,
    )
    if isinstance(result, Reject):
        _print_reject(result, log=log)
        return EXIT_REFUSED
    suffix = " (mirrored)" if arrived else ""
    print(f"tracked: {uri}{suffix}")
    return EXIT_OK


def _cmd_untrack(args) -> int:
    """Stop tracking a source. Its versions stay live and citable."""
    author = _author(args)
    contract, log = _open(_store_root(args))
    tracked = tracked_facts(contract.fold())
    match = _uri_key(tracked, args.uri, missing_ok=True)
    if match is None:
        raise CliError(f"not tracked: {args.uri!r}")

    dead = log.withdrawn()
    targets = [
        event.hash
        for event in log.events()
        if event.type in (EventType.FACT_ADDED, EventType.FACT_REPLACED)
        and event.payload.get("kind") == FactKind.TRACK
        and event.payload.get("claim") == match
        and event.hash not in dead
    ]
    if not targets:
        raise CliError(f"not tracked: {match!r}")

    for target in targets:
        payload: dict = {"target": target, "reason": args.reason}
        if args.text is not None:
            payload["reasonText"] = args.text
        result = contract.append({"type": "withdraw", "payload": payload}, author)
        if isinstance(result, Reject):
            _print_reject(result, log=log)
            return EXIT_REFUSED
    print(f"untracked: {match}")
    return EXIT_OK


def _cmd_refresh(args) -> int:
    """Mirror changed tracked sources; nothing else is touched."""
    author = _author(args)
    contract, log = _open(_store_root(args))
    registry = _registry()
    roots = registry.roots_for(_current_trunk(args, registry) or "")
    folded = contract.fold()
    tracked = tracked_facts(folded)
    latest = _latest_arrivals(log)

    would: list[tuple[str, dict]] = []
    current = 0
    unrefreshable: list[tuple[str, str]] = []
    for uri in sorted(tracked):
        path = path_for_uri(uri, roots)
        if path is None:
            unrefreshable.append((uri, "unresolvable"))
            continue
        if not path.is_file():
            unrefreshable.append((uri, "source-gone"))
            continue
        data = path.read_bytes()
        digest = sha256_hex(data)
        head = latest.get(uri)
        if head == digest:
            current += 1
            continue
        inherited = (
            folded.artifacts[head].kind
            if head is not None and head in folded.artifacts
            else None
        )
        payload: dict = {
            "sha256": contract.put(data) if not args.dry_run else digest,
            "size": len(data),
            "source_uri": uri,
        }
        mime = mimetypes.guess_type(path.name)[0]
        if mime:
            payload["mime"] = mime
        if head is not None:
            payload["supersedes"] = head
        if inherited is not None:
            payload["kind"] = inherited.value
        would.append((uri, payload))

    for uri, status in unrefreshable:
        print(f"  {status:<12} {uri}")
    for uri, _payload in would:
        print(f"  {'behind':<12} {uri}")

    if args.dry_run:
        print(f"{len(would)} would refresh; dry run, nothing committed")
        return EXIT_OK

    events = [
        ({"type": "artifact-arrived", "payload": payload}, uri)
        for uri, payload in would
    ]
    for event, uri in events:
        refusal = log.preflight(event, author)
        if refusal is not None:
            _print_reject(refusal, log=log, context=f" for {uri}")
            print(
                "nothing committed; pre-flight refused the batch",
                file=sys.stderr,
            )
            return EXIT_REFUSED

    for event, uri in events:
        result = contract.append(event, author)
        if isinstance(result, Reject):
            _print_reject(result, log=log, context=f" for {uri}")
            print(
                "internal: a pre-flighted arrival was refused; "
                "earlier arrivals are committed",
                file=sys.stderr,
            )
            return EXIT_INTERNAL

    print(
        f"{len(would)} refreshed, {current} current, "
        f"{len(unrefreshable)} unrefreshable"
    )
    return EXIT_OK


# --- content writes -----------------------------------------------------------
def _resolve_artifact_ref(folded, spec: str) -> str:
    """A full digest passes through; a prefix must resolve to one live artifact."""
    if len(spec) == 64 and all(
        character in "0123456789abcdefABCDEF" for character in spec
    ):
        return spec
    return _match_digest_prefix(folded.artifacts, spec, "artifact")


def _auto_supersedes(folded, uri: str | None, digest: str) -> str | None:
    """The latest live artifact for ``uri``, when its digest differs (D62)."""
    if not uri:
        return None
    candidates = [
        artifact
        for artifact in folded.artifacts.values()
        if artifact.source_uri == uri and artifact.digest != digest
    ]
    if not candidates:
        return None
    return max(candidates, key=lambda artifact: artifact.seq).digest


def _cmd_arrive(args) -> int:
    author = _author(args)
    contract, log = _open(_store_root(args))
    data = _read_bytes(args.file)
    payload: dict = {"sha256": contract.put(data), "size": len(data)}
    mime = args.mime or mimetypes.guess_type(args.file)[0]
    if mime:
        payload["mime"] = mime
    uri = args.uri or args.file
    payload["source_uri"] = uri
    folded = contract.fold()

    prior: str | None = None
    if args.supersedes is not None:
        target = _resolve_artifact_ref(folded, args.supersedes)
        payload["supersedes"] = target
        if target in folded.artifacts:
            prior = target
    elif not args.no_supersede:
        previous = _auto_supersedes(folded, uri, payload["sha256"])
        if previous is not None:
            payload["supersedes"] = previous
    if prior is None:
        prior = _latest_arrivals(log).get(uri)

    effective = args.kind
    if effective is None and prior in folded.artifacts:
        inherited = folded.artifacts[prior].kind
        effective = inherited.value if inherited is not None else None
    if effective is not None:
        payload["kind"] = effective
    return _write(contract, {"type": "artifact-arrived", "payload": payload}, author, log=log)


def _cmd_rekind(args) -> int:
    """Change an artifact's provenance kind without touching its identity.

    Appends an arrival carrying only the digest and the new kind; the fold's
    D60 rule lets the latest kind-carrying arrival set it. Size, mime, source
    URI, seq, and author stay with the first arrival, and no link or membership
    moves — the bytes (and therefore the digest) are unchanged.
    """
    author = _author(args)
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    digest = _resolve_item(
        folded,
        args.ref,
        artifacts_only=True,
        live_by_uri=_live_arrivals_by_uri(log),
    )
    if digest not in folded.artifacts:
        raise CliError(f"{args.ref!r} is not a live artifact")
    payload = {"sha256": digest, "kind": args.kind}
    code = _write(contract, {"type": "artifact-arrived", "payload": payload}, author, log=log)
    if code == EXIT_OK:
        print(f"re-kinded {digest[:12]} -> {args.kind}")
    return code


def _cmd_believe(args) -> int:
    author = _author(args)
    contract, log = _open(_store_root(args))
    digest = contract.put(args.text.encode("utf-8"))
    payload: dict = {"sha256": digest}
    if args.supersedes is not None:
        payload["supersedes"] = args.supersedes
    if args.rescinds is not None:
        payload["rescinds"] = args.rescinds
    return _write(contract, {"type": "belief-added", "payload": payload}, author, log=log)


def _cmd_cite(args) -> int:
    author = _author(args)
    contract, log = _open(_store_root(args))
    length = args.length
    if length is None:
        length = _blob_size(contract, args.target) - args.offset
    payload = {
        "claim": args.claim,
        "target": {"hash": args.target, "offset": args.offset, "length": length},
        "relation": args.relation,
    }
    return _write(contract, {"type": "link", "payload": payload}, author, log=log)


def _cmd_topic(args) -> int:
    author = _author(args)
    contract, log = _open(_store_root(args))
    payload: dict = {"id": args.id}
    if args.name is not None:
        payload["name"] = args.name
    return _write(contract, {"type": "topic-create", "payload": payload}, author, log=log)


def _cmd_fact(args) -> int:
    author = _author(args)
    contract, log = _open(_store_root(args))
    payload: dict = {
        "claim": args.claim,
        "kind": args.kind,
        "value": _parse_scalar(args.value),
    }
    if getattr(args, "reason", None) is not None:
        payload["reasonText"] = args.reason
    cites = [_parse_cite(contract, spec) for spec in args.cite or []]
    if cites:
        payload["cites"] = cites
    return _write(contract, {"type": "fact-added", "payload": payload}, author, log=log)


def _cmd_link(args) -> int:
    if args.item is None and not args.under:
        raise CliError("link needs an item or --under")
    if args.item is not None and args.under:
        raise CliError("pass an item or --under, not both")
    if args.except_prefixes and not args.under:
        raise CliError("--except requires --under")
    if args.dry_run and not args.under:
        raise CliError("--dry-run is only valid with --under")

    author = _author(args)
    if args.under:
        return _link_many(args, author)

    contract, log = _open(_store_root(args))
    folded = contract.fold()
    topic_id = _resolve_topic(folded, args.topic)
    item = _resolve_item(
        folded, args.item, live_by_uri=_live_arrivals_by_uri(log)
    )
    payload = {
        "claim": membership_key(topic_id, item),
        "kind": "membership",
        "value": item,
    }
    return _write(contract, {"type": "fact-added", "payload": payload}, author, log=log)


def _under(uri: str, selector: str) -> bool:
    """Whether a source URI is the selector itself or inside its subtree."""
    return uri == selector or uri.startswith(selector + "/")


def _selectors(values: list[str] | None, flag: str) -> list[str]:
    selectors: list[str] = []
    for value in values or []:
        selector = value.rstrip("/")
        if not selector:
            raise CliError(f"{flag} needs a non-empty URI")
        selectors.append(selector)
    return selectors


def _link_many(args, author: str) -> int:
    """File every live document under one or more URI subtrees (D73).

    Candidates come from the live arrival map, not the fold's ``source_uri``:
    the fold keeps one Artifact per digest and only the first URI. The fold
    supplies currency and kind. A URI resolves by the D71 head rule (unique
    current, latest on a closed cycle, refusal on multiple heads). Nothing is
    arrived; only membership facts are appended, one per document.
    """
    if author == Actor.AGENT.value:
        raise CliError(
            "bulk link is human/root only: one command would queue N agent "
            "proposals; link items individually or have a human run it"
        )

    contract, log = _open(_store_root(args))
    folded = contract.fold()
    topic_id = _resolve_topic(folded, args.topic)
    include = _selectors(args.under, "--under")
    exclude = _selectors(args.except_prefixes, "--except")
    if not include:
        raise CliError("link --under needs at least one URI")
    live = _live_arrivals_by_uri(log)

    matched = dict.fromkeys(include, False)
    selected: list[str] = []
    excluded = 0
    for uri in sorted(live):
        hits = [selector for selector in include if _under(uri, selector)]
        if not hits:
            continue
        if any(_under(uri, selector) for selector in exclude):
            excluded += 1
            continue
        for selector in hits:
            matched[selector] = True
        selected.append(uri)

    for selector in include:
        if not matched[selector]:
            print(
                f"warning: no live artifacts under {selector} (after excludes)",
                file=sys.stderr,
            )
    if not any(matched.values()):
        raise CliError("no live artifacts under any --under selector")

    heads: list[tuple[str, str]] = []
    ambiguous = 0
    cyclic = 0
    for uri in selected:
        arrivals = live[uri]
        digests = list(dict.fromkeys(digest for _seq, digest in arrivals))
        current = [
            digest
            for digest in digests
            if digest in folded.artifacts and folded.artifacts[digest].current
        ]
        if len(current) == 1:
            heads.append((uri, current[0]))
            continue
        if len(current) > 1:
            ambiguous += 1
            print(
                f"warning: {uri!r} has {len(current)} current heads; "
                "skipped (pass a digest or declare lineage)",
                file=sys.stderr,
            )
            continue
        latest = arrivals[-1][1]
        if latest in folded.artifacts:
            heads.append((uri, latest))
            cyclic += 1
        else:
            print(
                f"warning: no live artifact for {uri!r}; skipped",
                file=sys.stderr,
            )

    resolved = set(resolved_items(folded, topic_id))
    raw = folded.membership.get(topic_id, set())
    candidates: list[tuple[str, str]] = []
    already = 0
    for uri, head in heads:
        if uri in raw or resolved & lineage_component(head, folded.superseded_by):
            already += 1
            continue
        candidates.append((uri, head))

    candidates.sort()
    by_digest: dict[str, list[str]] = {}
    for uri, head in candidates:
        by_digest.setdefault(head, []).append(uri)
    primaries = sorted(by_digest.items(), key=lambda item: item[1][0])
    duplicate = sum(len(uris) - 1 for _digest, uris in primaries)

    summary = (
        f"linked {len(primaries)}, already filed {already}, "
        f"excluded {excluded}, ambiguous {ambiguous}, cyclic {cyclic}, "
        f"duplicate digest {duplicate}"
    )
    if args.dry_run:
        for digest, uris in primaries[:40]:
            kind = folded.artifacts[digest].kind
            label = kind.value if kind is not None else "-"
            extra = f"  (+{len(uris) - 1} more)" if len(uris) > 1 else ""
            print(
                f"  would link  {uris[0]}  -> {digest[:12]}  [{label}]{extra}"
            )
        if len(primaries) > 40:
            print(f"  ... (+{len(primaries) - 40} more)")
        print(
            f"would link {len(primaries)}, already filed {already}, "
            f"excluded {excluded}, ambiguous {ambiguous}, cyclic {cyclic}, "
            f"duplicate digest {duplicate}; dry run, nothing committed"
        )
        return EXIT_OK

    if not primaries:
        print(summary)
        return EXIT_OK

    for digest, uris in primaries:
        payload = {
            "claim": membership_key(topic_id, digest),
            "kind": "membership",
            "value": digest,
        }
        result = contract.append(
            {"type": "fact-added", "payload": payload}, author
        )
        if isinstance(result, Reject):
            _print_reject(result, log=log, context=f" for {uris[0]}")
            return EXIT_REFUSED
    print(summary)
    return EXIT_OK


def _unlink_candidates(folded, log: Log, ref: str) -> set[str]:
    """The item strings a filing may carry for ``ref`` (D71).

    A source URI names the document: every live version and its lineage
    component. A digest or prefix names one version. The literal ref is always
    included, so a pre-D71 literal-URI filing and a withdrawn digest remain
    reachable. Resolution failures fall back to the literal.
    """
    live = _live_arrivals_by_uri(log)
    candidates = {ref}
    try:
        uri = _uri_key(live, ref, missing_ok=True)
    except CliError:
        uri = None
    if uri is not None:
        digests = {digest for _seq, digest in live[uri]}
        candidates.update(digests)
        for digest in digests:
            candidates.update(lineage_component(digest, folded.superseded_by))
        return candidates
    try:
        candidates.add(_resolve_item(folded, ref, live_by_uri=live))
    except CliError:
        pass
    return candidates


def _cmd_unlink(args) -> int:
    """Withdraw every live membership event for a (topic, item) pair.

    Facts are latest-wins in the fold: withdrawing only the newest event would
    let an older duplicate become current and resurrect the link, so every
    live match is revoked. Each withdrawal records the user's stated reason,
    like any other withdrawal.
    """
    author = _author(args)
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    topic_id = _resolve_topic(folded, args.topic)
    candidates = _unlink_candidates(folded, log, args.item)
    claim_ids = {
        claim_id(membership_key(topic_id, item)) for item in candidates
    }

    events = list(log.events())
    withdrawn = log.withdrawn()
    targets = [
        event
        for event in events
        if event.type in (EventType.FACT_ADDED, EventType.FACT_REPLACED)
        and event.payload.get("kind") == FactKind.MEMBERSHIP.value
        and claim_id(event.payload["claim"]) in claim_ids
        and event.hash not in withdrawn
    ]
    if not targets:
        raise CliError(f"no link of {args.item!r} in topic {topic_id!r}")

    for event in targets:
        payload = {"target": event.hash, "reason": args.reason}
        if args.text is not None:
            payload["reasonText"] = args.text
        code = _write(contract, {"type": "withdraw", "payload": payload}, author, log=log)
        if code != EXIT_OK:
            return code
    print(
        f"unlinked {args.item!r} from {topic_id!r} "
        f"({len(targets)} event(s) withdrawn)"
    )
    return EXIT_OK


def _append_edge(args, first: str, second: str, relation: str) -> int:
    """Resolve two topic references, then append the edge the gate validates."""
    author = _author(args)
    contract, log = _open(_store_root(args))
    folded = contract.fold()
    source = _resolve_topic(folded, first)
    target = _resolve_topic(folded, second)
    payload = {"from": source, "to": target, "relation": relation}
    return _write(contract, {"type": "edge", "payload": payload}, author, log=log)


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
    return _write(contract, {"type": "withdraw", "payload": payload}, author, log=log)


def _cmd_mark(args) -> int:
    author = _author(args)
    contract, log = _open(_store_root(args))
    payload: dict = {"target": args.target}
    if args.level is not None:
        payload["level"] = args.level
    return _write(contract, {"type": "sensitivity-mark", "payload": payload}, author, log=log)


def _cmd_policy(args) -> int:
    """Show the current agent preset, or adopt one (a ``policy-set`` event).

    Show is read-only and ignores ``--author``. ``--set`` is a write, so it
    requires ``--author``: a human or root sets the preset directly, and an
    agent's attempt is refused and queued for approval like any proposal.
    """
    contract, log = _open(_store_root(args))
    if args.preset is None:
        if args.as_json:
            print(json.dumps({"agent": contract.policy()}))
        else:
            print(f"agent: {contract.policy()}")
        return EXIT_OK
    author = _author(args)
    code = _write(
        contract,
        {"type": "policy-set", "payload": {"agent": args.preset}},
        author,
        log=log,
    )
    if code == EXIT_OK:
        print(f"policy: agent -> {args.preset}")
    return code


# --- a directory as artifacts -------------------------------------------------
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


def _cmd_sync(args) -> int:
    if args.kind is not None and args.kind_all is not None:
        raise CliError("pass --kind or --kind-all, not both")
    contract, log = _open(_store_root(args))
    root = Path(args.directory).expanduser().resolve()
    if not root.is_dir():
        raise CliError(f"not a directory: {root}")
    prefix = args.uri_prefix if args.uri_prefix is not None else root.name
    include = args.include or ["*.md"]
    exclude = args.exclude or []
    latest = _latest_arrivals(log)
    folded = contract.fold()
    files = _scan(root, include, exclude)

    arrivals: list[
        tuple[str, str, str, int, str | None, str | None, str | None]
    ] = []
    rekinds: dict[str, tuple[str | None, list[str]]] = {}
    for path in files:
        try:
            data = path.read_bytes()
        except OSError as error:
            raise CliError(str(error)) from None
        rel = path.relative_to(root).as_posix()
        uri = f"{prefix}/{rel}" if prefix else rel
        digest = sha256_hex(data) if args.dry_run else contract.put(data)
        previous = latest.get(uri)
        prior_kind = (
            folded.artifacts[previous].kind
            if previous in folded.artifacts
            else None
        )
        prior = prior_kind.value if prior_kind is not None else None

        if previous == digest:
            if args.kind_all is not None and prior != args.kind_all:
                if digest not in rekinds:
                    rekinds[digest] = (prior, [])
                rekinds[digest][1].append(uri)
            continue

        mime = mimetypes.guess_type(path.name)[0]
        supersedes = previous if previous and not args.no_supersede else None
        if args.kind_all is not None:
            effective = args.kind_all
        elif prior is not None:
            effective = prior
        else:
            effective = args.kind
        arrivals.append(
            (
                "changed" if previous else "new",
                uri,
                digest,
                len(data),
                mime,
                supersedes,
                effective,
            )
        )

    if args.kind_all is not None:
        # A changed or new arrival for the same bytes already carries the
        # forced kind; the kind-only event would be redundant.
        covered = {arrival[2] for arrival in arrivals}
        rekinds = {
            digest: record
            for digest, record in rekinds.items()
            if digest not in covered
        }

    print(f"scanning {root}  ({len(files)} files match)")
    lines = [
        f"  {status:<8} {uri}  [{kind or '-'}]"
        for status, uri, _digest, _size, _mime, _supersedes, kind in arrivals
    ]
    for digest in sorted(rekinds):
        prior, uris = rekinds[digest]
        lines.append(
            f"  rekind   {digest[:12]}  [{prior or '-'} -> {args.kind_all}]  "
            + ", ".join(sorted(uris))
        )
    for line in lines[:40]:
        print(line)
    if len(lines) > 40:
        print(f"  ... (+{len(lines) - 40} more)")

    seqs: list[int] = []
    if not args.dry_run:
        author = _author(args)
        events: list[tuple[dict, str]] = []
        for _status, uri, digest, size, mime, supersedes, kind in arrivals:
            payload: dict = {"sha256": digest, "size": size}
            if mime:
                payload["mime"] = mime
            if kind is not None:
                payload["kind"] = kind
            if supersedes is not None:
                payload["supersedes"] = supersedes
            payload["source_uri"] = uri
            events.append(({"type": "artifact-arrived", "payload": payload}, uri))
        for digest in sorted(rekinds):
            _prior, uris = rekinds[digest]
            label = ", ".join(sorted(uris))
            events.append(
                (
                    {
                        "type": "artifact-arrived",
                        "payload": {"sha256": digest, "kind": args.kind_all},
                    },
                    label,
                )
            )

        # Pre-flight the whole batch before the first append. The gate reads
        # the log's state at the batch start, and one arrival cannot change
        # another's verdict, so a refusal means nothing should be committed.
        for event, label in events:
            refusal = log.preflight(event, author)
            if refusal is not None:
                _print_reject(refusal, log=log, context=f" for {label}")
                print(
                    "nothing committed; pre-flight refused the batch",
                    file=sys.stderr,
                )
                return EXIT_REFUSED

        for event, label in events:
            result = contract.append(event, author)
            if isinstance(result, Reject):
                # Pre-flight passed, so this is an unexpected mid-flight
                # failure; say plainly that earlier arrivals are committed.
                _print_reject(result, log=log, context=f" for {label}")
                print(
                    "internal: a pre-flighted arrival was refused; "
                    "earlier arrivals are committed",
                    file=sys.stderr,
                )
                return EXIT_INTERNAL
            seqs.append(result.event.seq)

    new_count = sum(1 for status, *_ in arrivals if status == "new")
    changed_count = len(arrivals) - new_count
    unchanged = len(files) - len(arrivals)
    summary = (
        f"{unchanged} unchanged, {new_count} new, {changed_count} changed, "
        f"{len(rekinds)} kind-only"
    )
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


# --- approval ----------------------------------------------------------------
def _cmd_approve(args) -> int:
    author = _author(args)
    if author == Actor.AGENT.value:
        raise CliError("approve requires --author human or root")
    selectors = sum(
        (
            args.proposal is not None,
            args.uri is not None,
            args.digest is not None,
            bool(args.last),
        )
    )
    if selectors != 1:
        raise CliError("name the proposal once: a hash, --uri, --digest, or --last")
    contract, log = _open(_store_root(args))
    proposal_hash = _resolve_proposal(
        log,
        proposal=args.proposal,
        uri=args.uri,
        digest=args.digest,
        last=args.last,
    )
    proposal = log.get_by_hash(proposal_hash)
    if proposal is None:
        raise CliError(f"no event matches {proposal_hash[:12]}")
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

    # Show the proposal in full before committing it: the approver must see the
    # payload's defining fields (for a choice, the mandatory reason).
    print(
        f"proposal {proposal_hash[:12]}: "
        f"{_summarize_event(embedded.get('type'), embedded.get('payload') or {}, True)}"
    )

    result = contract.append(embedded, author)
    if isinstance(result, Reject):
        _print_reject(result)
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
        _print_reject(link)
        return EXIT_REFUSED
    print(
        f"approved: seq {accepted.seq}  {accepted.hash[:12]}  — "
        f"{_proposal_label(proposal)}  (approval seq {link.event.seq})"
    )
    return EXIT_OK
