"""Resolve human references to fold and log objects.

Ids, unique names, digest prefixes, spans, source URIs, and event hashes all
arrive here before a command acts. Resolution is deterministic and refuses
ambiguity rather than guessing; the rules are shared so every command agrees.
"""

from __future__ import annotations

from collections.abc import Iterable

from ..contract import Contract
from ..projection.fold import Fold
from ..substrate.events import EventType, FactKind, RejectReason
from ..substrate.identity import Span
from ..substrate.log import Event, Log
from .common import CliError, _blob_size, _short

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


def _uri_key(
    candidates: Iterable[str], ref: str, *, missing_ok: bool = False
) -> str | None:
    """The recorded source URI for a reference: exact, else a unique suffix.

    A bare filename resolves when it is a unique ``/``-boundary suffix,
    mirroring ``history``. Ambiguity is refused with the candidate list; a
    missing URI returns ``None`` only when the caller asks for it.
    """
    uris = list(candidates)
    if ref in uris:
        return ref
    suffix = sorted(uri for uri in uris if uri.endswith("/" + ref))
    if len(suffix) > 1:
        lines = [f"{len(suffix)} source uris match {ref!r}:"]
        lines.extend(f"  {uri}" for uri in suffix)
        lines.append("pass the full uri")
        raise CliError("\n".join(lines))
    if not suffix:
        if missing_ok:
            return None
        raise CliError(f"no live artifact source matches {ref!r}")
    return suffix[0]


def _artifact_by_uri(folded: Fold, ref: str):
    """The latest live artifact for a source URI: exact, else a unique suffix.

    Several live arrivals can share one URI (a changed file's versions); the
    latest is the current one. This is the read-side rule (``show --uri``); a
    write resolves the *document head* separately (``_head_digest``).
    """
    by_uri: dict[str, list] = {}
    for artifact in folded.artifacts.values():
        if artifact.source_uri:
            by_uri.setdefault(artifact.source_uri, []).append(artifact)
    uri = _uri_key(by_uri, ref, missing_ok=True)
    if uri is None:
        return None
    return max(by_uri[uri], key=lambda artifact: artifact.seq)


def _live_item_ids(folded: Fold, *, artifacts_only: bool) -> set[str]:
    """The content ids a membership item or artifact ref may name.

    ``link`` accepts artifacts, beliefs, and content facts (value/choice, plus a
    legacy decision); ``rekind`` accepts artifacts only. Membership, name, and
    track claim ids are organizational records, never items.
    """
    ids = set(folded.artifacts)
    if not artifacts_only:
        ids.update(folded.beliefs)
        ids.update(
            claim
            for kind, claim in folded.facts
            if kind in (FactKind.VALUE, FactKind.CHOICE, FactKind.DECISION)
        )
    return ids


def _match_digest_prefix(candidates: Iterable[str], ref: str, noun: str) -> str:
    """A unique hex prefix of a live id, or a refusal listing the matches."""
    matches = sorted(
        digest for digest in candidates if digest.startswith(ref.lower())
    )
    if len(matches) == 1:
        return matches[0]
    if not matches:
        raise CliError(f"no live {noun} digest matches {ref!r}")
    lines = [
        f"{len(matches)} live {noun} digests match {ref!r}; pass more characters:"
    ]
    lines.extend(f"  {digest}" for digest in matches)
    raise CliError("\n".join(lines))


def _head_digest(
    folded: Fold, live: dict[str, list[tuple[int, str]]], uri: str
) -> str:
    """The document head for a source URI.

    One current artifact wins. Zero current heads means a closed lineage cycle
    (``sync`` can declare A→B and B→A after a revert); the latest live arrival
    is the version the next sync would supersede, so it is the deterministic
    fallback. Multiple current heads are a fork (or undeclared
    ``--no-supersede`` lineage): refuse rather than guess.
    """
    arrivals = live.get(uri)
    if not arrivals:
        raise CliError(f"no live artifact for source uri {uri!r}")
    digests = list(dict.fromkeys(digest for _seq, digest in arrivals))
    current = [
        digest
        for digest in digests
        if digest in folded.artifacts and folded.artifacts[digest].current
    ]
    if len(current) == 1:
        return current[0]
    if len(current) > 1:
        lines = [f"{len(current)} current heads for {uri!r}; pass a digest:"]
        lines.extend(f"  {digest}" for digest in current)
        lines.append("view/history show the versions")
        raise CliError("\n".join(lines))
    latest = arrivals[-1][1]
    if latest not in folded.artifacts:
        raise CliError(f"no live artifact for source uri {uri!r}")
    return latest


def _live_arrivals_by_uri(log: Log) -> dict[str, list[tuple[int, str]]]:
    """Every live full arrival, grouped by source URI, oldest first.

    Deduped by digest (the latest arrival of the same bytes wins), so an
    unchanged re-arrival appears once. Kind-only arrivals carry no
    ``source_uri`` and are ignored; the fold supplies metadata and currency.
    Withdrawn arrivals are excluded: a revoked artifact is gone from the fold,
    so the next `sync` re-arrives its bytes (D19). Grouping the log is the only
    way to see a second URI carrying an existing digest — the fold keeps one
    ``Artifact`` per digest and records the first arrival's ``source_uri``.
    """
    dead = log.withdrawn()
    by_uri: dict[str, dict[str, int]] = {}
    for event in log.events():
        if event.type == EventType.ARTIFACT_ARRIVED and event.hash not in dead:
            uri = event.payload.get("source_uri")
            if uri:
                by_uri.setdefault(uri, {})[event.payload["sha256"]] = event.seq
    return {
        uri: sorted((seq, digest) for digest, seq in digests.items())
        for uri, digests in by_uri.items()
    }


def _latest_arrivals(log: Log) -> dict[str, str]:
    """The most recent *live* arrival digest per source_uri (sync's dedupe source)."""
    return {
        uri: arrivals[-1][1]
        for uri, arrivals in _live_arrivals_by_uri(log).items()
    }


def _resolve_item(
    folded: Fold,
    ref: str,
    *,
    artifacts_only: bool = False,
    live_by_uri: dict[str, list[tuple[int, str]]] | None = None,
) -> str:
    """Resolve a membership item or artifact ref to a live content id.

    Order: an exact live id, a unique hex prefix, then a source URI. Identity
    wins over a path label. A full digest is validated for liveness; it is
    never prefix-guessed. Facts are content facts only (value/choice, plus a
    legacy decision).
    ``live_by_uri`` is the live-arrival map (``_live_arrivals_by_uri``); it is
    the only URI index that sees a second URI carrying an existing digest.
    """
    ids = _live_item_ids(folded, artifacts_only=artifacts_only)
    hex_ref = _is_hex_prefix(ref)
    lowered = ref.lower() if hex_ref else ref

    if len(ref) == 64 and hex_ref and lowered in ids:
        return lowered
    if hex_ref and len(ref) < 64:
        return _match_digest_prefix(ids, ref, "item")

    if live_by_uri is not None:
        uri = _uri_key(live_by_uri, ref, missing_ok=True)
        if uri is not None:
            return _head_digest(folded, live_by_uri, uri)

    kinds = "artifact" if artifacts_only else "artifact, belief, or fact"
    raise CliError(f"unresolved item: no live {kinds} matches {ref!r}")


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
            # Name and track facts are organizational records: a name resolves
            # to its topic, and a source URI resolves to its artifact, never to
            # the metadata fact itself. `--type fact` can still reach one
            # deliberately.
            if kind_hint is None and fkind in (FactKind.NAME, FactKind.TRACK):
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
            hint += " --fact-kind value|choice|decision|membership|name"
        lines.append(f"narrow it with {hint}")
        raise CliError("\n".join(lines))
    if not matches:
        wanted = f"no {kind_hint} matches" if kind_hint else "no record matches"
        raise CliError(f"{wanted} {ref!r}")
    return matches[0]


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


def _approved_proposals(log: Log) -> set[str]:
    """The proposal hashes an approval event has already resolved."""
    return {
        event.payload["proposal"]
        for event in log.events()
        if event.type == EventType.APPROVAL
    }


def _proposals(log: Log, *, include_approved: bool = False) -> list[Event]:
    """Approval-required refusals, oldest first; pending only unless asked.

    One definition of "outstanding", shared by ``queue`` and ``approve``: a
    proposal is pending iff no ``approval`` event names it. Keeping it in one
    place stops the two commands from disagreeing about what the queue holds.
    """
    approved = _approved_proposals(log)
    return [
        event
        for event in log.events()
        if event.type == EventType.REJECTED_CLAIM
        and event.payload.get("reason") == RejectReason.APPROVAL_REQUIRED.value
        and (include_approved or event.hash not in approved)
    ]


def _embedded_event(proposal: Event) -> dict:
    """The event a ``rejected-claim`` carried, as recorded ({} if malformed)."""
    embedded = proposal.payload.get("event")
    return embedded if isinstance(embedded, dict) else {}


def _embedded_payload(proposal: Event) -> dict:
    payload = _embedded_event(proposal).get("payload")
    return payload if isinstance(payload, dict) else {}


def _proposal_label(proposal: Event) -> str:
    """A one-line description of what a proposal carries: type, kind, target."""
    embedded = _embedded_event(proposal)
    payload = _embedded_payload(proposal)
    bits = [str(embedded.get("type", "?"))]
    kind = payload.get("kind")
    if kind:
        bits.append(str(kind))
    preset = payload.get("agent")
    if preset:
        bits.append(str(preset))
    uri = payload.get("source_uri")
    if uri:
        bits.append(str(uri))
    elif isinstance(payload.get("sha256"), str):
        bits.append(str(payload["sha256"])[:12])
    return ", ".join(bits)


def _resolve_proposal(
    log: Log,
    *,
    proposal: str | None = None,
    uri: str | None = None,
    digest: str | None = None,
    last: bool = False,
) -> str:
    """The pending proposal event hash named by exactly one selector.

    ``--uri`` and ``--digest`` match *pending* proposals only: an approved
    proposal is history, and resolving it would let a stale submission stand in
    for a live one. Ambiguity is refused, never guessed.
    """
    if proposal is not None:
        return _resolve_event_hash(log, proposal)
    pending = _proposals(log)
    if not pending:
        raise CliError("queue empty: no proposals awaiting approval")
    if last:
        return pending[-1].hash
    if uri is not None:
        by_uri: dict[str, list[Event]] = {}
        for event in pending:
            source = _embedded_payload(event).get("source_uri")
            if isinstance(source, str):
                by_uri.setdefault(source, []).append(event)
        key = _uri_key(by_uri, uri, missing_ok=True)
        if key is None:
            raise CliError(f"no pending proposal carries a source uri matching {uri!r}")
        matches = by_uri[key]
        if len(matches) > 1:
            lines = [f"{len(matches)} pending proposals carry {key!r}; approve by hash:"]
            lines.extend(f"  {event.hash[:12]}  seq {event.seq}" for event in matches)
            raise CliError("\n".join(lines))
        return matches[0].hash
    if digest is not None:
        if not _is_hex_prefix(digest):
            raise CliError(f"not a digest or unique digest prefix: {digest!r}")
        wanted = digest.lower()
        matches = [
            event
            for event in pending
            if isinstance(sha := _embedded_payload(event).get("sha256"), str)
            and sha.startswith(wanted)
        ]
        if not matches:
            raise CliError(f"no pending proposal carries a digest matching {digest!r}")
        if len(matches) > 1:
            lines = [f"{len(matches)} pending proposals match {digest!r}; pass more characters:"]
            lines.extend(f"  {event.hash[:12]}  seq {event.seq}" for event in matches)
            raise CliError("\n".join(lines))
        return matches[0].hash
    raise CliError("name the proposal once: a hash, --uri, --digest, or --last")
