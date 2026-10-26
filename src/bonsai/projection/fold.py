"""The fold: a deterministic, model-free projection of the log.

``view = fold(log)``. The fold reads frozen events and computes structure —
topics, membership, live pools, derived belief standing, the fact registry,
names, sensitivity inheritance, derived provenance (origin/authority), and
``misc`` — with no model, no network, and no mutation. Same log in, same picture
out; the chain stays the only truth.

Provenance is an inference, not a stored conclusion: the fold reads the
approval that names each item's event and derives who produced the content and
who is accountable. The attestation fields on the approval (role, batch,
batch_size, note) are human claims; the axes themselves are recomputed on every
fold, so a rule change re-reads history consistently.

Two v1 conventions this module pins (the event model leaves them to the caller):

- **Membership** facts carry the ``(topic, item)`` pair in the claim key —
  ``membership_key()`` — so latest-wins grouping never collapses a second
  filing; the value is carried for provenance only.
- **Name** facts put the name string in the claim key and the id it names in
  the value. A topic's displayed name is the latest live name fact about it,
  falling back to the name given at ``topic-create``.

Live links surface in the fold with their target artifact's kind (D32), and
facts carry their claim string alongside the claim id — so a reader can prefer
source-grounded chains without reading the log.

The fold holds the mandatory cycle backstop (D4): a ``subtopic`` back-edge is
treated as already-visited, so even a cyclic (gated-invalid, historical) log
folds deterministically.
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any

from ..substrate.events import (
    ApprovalRole,
    ArtifactKind,
    EdgeRelation,
    EventType,
    FactKind,
    LinkRelation,
    WithdrawReason,
    content_id,
)
from ..substrate.identity import Span, canonical_json, claim_id
from ..substrate.log import Event, Log
from ..substrate.text import claim_key

__all__ = [
    "Artifact",
    "Belief",
    "Fact",
    "Fold",
    "Link",
    "Provenance",
    "Scar",
    "Topic",
    "artifact_provenance_key",
    "belief_provenance_key",
    "event_provenance",
    "fact_provenance_key",
    "fold",
    "lineage_component",
    "membership_key",
    "parse_membership_key",
    "tracked_facts",
]


@dataclass
class Topic:
    id: str
    name: str | None
    subtopics: set[str] = field(default_factory=set)  # direct child topic ids
    see_also: set[str] = field(default_factory=set)  # peer topic ids

    def ancestors(self, topics: dict[str, Topic]) -> set[str]:
        """Every topic above this one, transitively (computed on read, D7).

        Walking up de-dupes by topic id, so a shared parent (diamond) is
        reported once, and the backstop keeps a cyclic log folding
        deterministically: a back-edge is treated as already-visited.
        """
        parents: dict[str, list[str]] = {}
        for topic_id, topic in topics.items():
            for child in topic.subtopics:
                parents.setdefault(child, []).append(topic_id)
        found: set[str] = set()
        seen = {self.id}
        stack = [self.id]
        while stack:
            node = stack.pop()
            for parent in parents.get(node, ()):
                if parent not in seen:
                    seen.add(parent)
                    found.add(parent)
                    stack.append(parent)
        return found


@dataclass
class Artifact:
    digest: str
    size: int | None
    mime: str | None
    source_uri: str | None
    kind: ArtifactKind | None  # source | note | decision | schema
    author: str
    seq: int  # the seq of its artifact-arrived (provenance)
    supersedes: str | None = None  # the artifact digest this arrival replaces (D62)
    current: bool = True  # derived: no live artifact supersedes it (D62)


@dataclass
class Belief:
    digest: str  # sha256(prose); prose is in the CAS
    author: str
    seq: int
    standing: str  # "substantiated" | "hypothesis" | "unsubstantiated" (derived)
    supersedes: str | None = None  # the belief this one replaces (D34; author-declared)
    current: bool = True  # derived: no live belief supersedes it (D34)
    scarred_by: str | None = None  # derived: the withdrawn-as-false belief it re-asserts


@dataclass
class Scar:
    """A refuted claim: a belief withdrawn with ``reason: false`` (D-SCAR).

    Derived from the log on every fold, never stored. ``claim_key`` is the
    deterministic token bag used for literal re-assertion matching; it is
    ``None`` when the prose has no analyzable tokens (digest-only scar).
    """

    event: str  # the withdraw event hash
    target: str  # the scarred belief event hash
    claim_key: tuple[str, ...] | None
    reason_text: str | None
    author: str
    seq: int
    reversals: list[str] = field(default_factory=list)  # live rescinding belief events


@dataclass
class Link:
    claim: str  # belief digest or value/choice-fact claim id
    target: Span
    relation: LinkRelation
    author: str
    seq: int
    target_kind: ArtifactKind | None  # the target's artifact kind, when it is one


@dataclass
class Fact:
    claim_id: str
    claim: str  # the raw claim key (the address stays claim_id)
    kind: FactKind
    value: Any  # JSON scalar (inline in the log, not CAS)
    cites: list[Span] | None
    author: str
    seq: int  # latest seq (latest-wins)
    reason_text: str | None = None  # inline reasoning, only on a `choice` (D87)


@dataclass(frozen=True)
class Provenance:
    """The derived origin/authority pair, plus the recorded attestation.

    ``origin`` and ``authority`` are inferences from who proposed and who
    approved; ``role``, ``batch``, ``batch_size``, and the proposal the
    approval names are the human's recorded claims. A provenance record never
    exists on the content event itself, so a re-fold can never disagree with a
    stale recorded conclusion.
    """

    origin: str  # human | agent | co-authored | system
    authority: str  # human | root | direct | none
    approved_by: str | None = None
    proposal: str | None = None
    batch: str | None = None
    batch_size: int | None = None
    role: str | None = None
    note: str | None = None


def artifact_provenance_key(digest: str) -> str:
    return f"artifact:{digest}"


def belief_provenance_key(digest: str) -> str:
    return f"belief:{digest}"


def fact_provenance_key(kind: FactKind, claim_id_: str) -> str:
    return f"fact:{kind.value}:{claim_id_}"


@dataclass
class Fold:
    seq: int  # the log seq this fold covers (inclusive)
    topics: dict[str, Topic]
    membership: dict[str, set[str]]  # topic id -> set of item ids
    artifacts: dict[str, Artifact]  # digest -> Artifact (live)
    beliefs: dict[str, Belief]  # digest -> Belief (live)
    links: list[Link]  # live links, in seq order; kind-visible targets (D32)
    facts: dict[tuple[FactKind, str], Fact]  # (kind, claim id) -> Fact (latest live)
    names: dict[str, str]  # name-string -> id (latest live name-fact)
    sensitivity: dict[str, str | None]  # hash -> level (inherited closure)
    misc: list[str]  # item ids with zero live membership (rendering)
    superseded_by: dict[str, list[str]] = field(default_factory=dict)  # digest -> live successors (D62)
    scars: list[Scar] = field(default_factory=list)  # refuted claims, in log order
    provenance: dict[str, Provenance] = field(default_factory=dict)  # item key -> Provenance
    batch_counts: dict[str, int] = field(default_factory=dict)  # batch token -> landed approvals


def membership_key(topic_id: str, item_id: str) -> str:
    """The v1 membership fact claim key: canonical JSON of ``[topic_id, item_id]``.

    One fact per pair, so two filings in the same topic (or a second topic for
    the same item) never collide. The fact's ``value`` is not interpreted.
    """
    return canonical_json([topic_id, item_id]).decode("utf-8")


def parse_membership_key(claim: str) -> tuple[str, str] | None:
    """Decode a membership claim key; None if it is not the v1 convention.

    A key outside the convention files nothing — the fact itself stays live
    in the registry and shows up in ``misc``. One unreadable filing never
    fails the whole fold.
    """
    try:
        pair = json.loads(claim)
    except (TypeError, ValueError):
        return None
    if (
        isinstance(pair, list)
        and len(pair) == 2
        and all(isinstance(item, str) for item in pair)
    ):
        return pair[0], pair[1]
    return None


def tracked_facts(folded: Fold) -> dict[str, Fact]:
    """The current tracking state: source URI -> its latest live ``track`` fact.

    ``folded.facts`` already holds the latest live fact per ``(kind, claim id)``,
    so presence means "tracked" and a withdrawn track fact is already absent.
    ``track`` is organizational, like ``membership`` and ``name``: it never
    enters ``misc`` or the content pools.
    """
    return {
        fact.claim: fact
        for (kind, _cid), fact in folded.facts.items()
        if kind is FactKind.TRACK
    }


def lineage_component(digest: str, superseded_by: dict[str, list[str]]) -> set[str]:
    """A digest's whole lineage, followed in both directions (D63).

    A version belongs to its document, so coverage for ``misc`` is the connected
    component: filing the head covers its predecessors, and filing an old
    version covers the head. Malformed or forked chains are still components;
    nothing here assumes a single path.
    """
    predecessors: dict[str, list[str]] = {}
    for source, targets in superseded_by.items():
        for target in targets:
            predecessors.setdefault(target, []).append(source)
    reachable = {digest}
    frontier = [digest]
    while frontier:
        node = frontier.pop()
        for neighbour in list(superseded_by.get(node, ())) + list(
            predecessors.get(node, ())
        ):
            if neighbour not in reachable:
                reachable.add(neighbour)
                frontier.append(neighbour)
    return reachable


def artifact_heads(folded: Fold, digest: str) -> list[str]:
    """The live current head(s) reachable from ``digest`` along supersedes edges.

    Lineage is author-declared and not resolvability-gated (D34-style), so a
    malformed or forked chain can exist. Reachability is walked once; nodes
    with no live successor are the heads, and a closed cycle falls back to the
    reachable set rather than looping.
    """
    reachable = {digest}
    frontier = [digest]
    while frontier:
        node = frontier.pop()
        for successor in folded.superseded_by.get(node, ()):
            if successor not in reachable:
                reachable.add(successor)
                frontier.append(successor)
    heads = sorted(node for node in reachable if not folded.superseded_by.get(node))
    return heads or sorted(reachable)


def resolved_items(folded: Fold, topic_id: str) -> dict[str, set[str]]:
    """A topic's filings resolved to their current heads (D63).

    Artifacts follow live ``supersedes`` edges; beliefs, facts, and unresolvable
    strings resolve to themselves. The value is the set of digests that were
    *filed*, so a head reached through a superseded version keeps that
    provenance for display. Raw ``membership`` is never rewritten.
    """
    resolved: dict[str, set[str]] = {}
    for item in folded.membership.get(topic_id, ()):
        if item in folded.artifacts:
            for head in artifact_heads(folded, item):
                resolved.setdefault(head, set()).add(item)
        else:
            resolved.setdefault(item, set()).add(item)
    return resolved


def _claim_key_of(log: Log, digest: str) -> tuple[str, ...]:
    """The claim key of a belief's prose; empty when unresolvable or tokenless."""
    try:
        prose = log.cas.get(digest).decode("utf-8", errors="replace")
    except (KeyError, ValueError):
        return ()
    return claim_key(prose)


def _derive_provenance(
    event: Event, approval: Event | None, proposal: Event | None
) -> Provenance:
    """Derive one content event's origin/authority from its approval.

    ``origin`` is who produced the accepted content — the submitter for a
    verbatim approval, ``co-authored`` for a real edit, the author for a direct
    write. ``authority`` is who is accountable — the approver, the direct
    author's level, ``direct`` for an unapproved agent write, ``none`` for the
    mechanical mirror. A ``root`` write is human origin; the root level lives in
    ``authority``.
    """
    if approval is None:
        if event.author == "system":
            return Provenance(origin="system", authority="none")
        if event.author in ("human", "root"):
            return Provenance(origin="human", authority=event.author)
        return Provenance(origin="agent", authority="direct")
    role = approval.payload.get("role", ApprovalRole.APPROVER.value)
    embedded = proposal.payload.get("event") if proposal is not None else None
    coauthored = False
    if role == ApprovalRole.COAUTHOR.value and isinstance(embedded, dict):
        coauthored = content_id(event.type, event.payload) != content_id(
            embedded.get("type"), embedded.get("payload") or {}
        )
    if coauthored:
        origin = "co-authored"
    else:
        submitter = proposal.payload.get("author") if proposal is not None else None
        if submitter == "system":
            origin = "system"
        elif submitter in ("human", "root"):
            origin = "human"
        else:
            origin = "agent"
    return Provenance(
        origin=origin,
        authority=approval.author,
        approved_by=approval.author,
        proposal=proposal.hash if proposal is not None else approval.payload.get("proposal"),
        batch=approval.payload.get("batch"),
        batch_size=approval.payload.get("batch_size"),
        role=role,
        note=approval.payload.get("note"),
    )


def event_provenance(log: Log, event: Event) -> Provenance:
    """Provenance for one specific event (e.g. a superseded fact-history row).

    The fold's ``provenance`` map covers fold items only; this covers any
    approved or direct content event. It scans the log — use it for display,
    not in a hot loop.
    """
    approval = None
    for candidate in log.events():
        if candidate.type == EventType.APPROVAL and candidate.payload.get(
            "event"
        ) == event.hash:
            approval = candidate
            break
    proposal = (
        log.get_by_hash(approval.payload.get("proposal"))
        if approval is not None
        else None
    )
    return _derive_provenance(event, approval, proposal)


def fold(log: Log, seq: int | None = None) -> Fold:
    """Fold the log prefix ``[0..seq]`` (inclusive); ``seq=None`` folds all of it."""
    events: list[Event] = []
    for event in log.events():
        if seq is not None and event.seq > seq:
            break
        events.append(event)
    covered = events[-1].seq if events else 0

    dead: set[str] = set()
    for event in events:
        if event.type == EventType.WITHDRAW:
            dead.add(event.payload["target"])

    # Mechanism events are excluded from content: a rejected-claim and an
    # approval are audit records, and a policy-set is gate configuration —
    # consumed by the gate ledger, never part of the picture.
    live = [
        event
        for event in events
        if event.type not in (EventType.REJECTED_CLAIM, EventType.APPROVAL, EventType.POLICY_SET)
        and event.hash not in dead
    ]

    artifacts: dict[str, Artifact] = {}
    beliefs: dict[str, Belief] = {}
    topics: dict[str, Topic] = {}
    create_names: dict[str, str] = {}
    fact_events: dict[tuple[FactKind, str], tuple[dict, str, int]] = {}
    links: list[tuple[str, Span, LinkRelation, str, int]] = []
    subtopic_edges: set[tuple[str, str]] = set()
    see_also_edges: set[tuple[str, str]] = set()
    marks: dict[str, str | None] = {}

    for event in live:
        payload = event.payload
        if event.type == EventType.ARTIFACT_ARRIVED:
            digest = payload["sha256"]
            if digest not in artifacts:
                artifacts[digest] = Artifact(
                    digest=digest,
                    size=payload.get("size"),
                    mime=payload.get("mime"),
                    source_uri=payload.get("source_uri"),
                    kind=ArtifactKind(payload["kind"]) if "kind" in payload else None,
                    author=event.author,
                    seq=event.seq,
                    supersedes=payload.get("supersedes"),
                )
            else:
                # D60: the latest arrival that carries a kind sets it. D62:
                # lineage follows the same rule — a later arrival may declare
                # what this digest replaces, and an arrival without the field
                # never clears it. Identity and provenance never move.
                if "kind" in payload:
                    artifacts[digest].kind = ArtifactKind(payload["kind"])
                if "supersedes" in payload:
                    artifacts[digest].supersedes = payload["supersedes"]
        elif event.type == EventType.BELIEF_ADDED:
            digest = payload["sha256"]
            if digest not in beliefs:
                beliefs[digest] = Belief(
                    digest=digest,
                    author=event.author,
                    seq=event.seq,
                    standing="hypothesis",
                    supersedes=payload.get("supersedes"),
                )
        elif event.type in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
            key = (FactKind(payload["kind"]), claim_id(payload["claim"]))
            fact_events[key] = (payload, event.author, event.seq)
        elif event.type == EventType.LINK:
            links.append(
                (
                    payload["claim"],
                    Span.from_pointer(payload["target"]),
                    LinkRelation(payload["relation"]),
                    event.author,
                    event.seq,
                )
            )
        elif event.type == EventType.EDGE:
            pair = (payload["from"], payload["to"])
            if payload["relation"] == EdgeRelation.SUBTOPIC:
                subtopic_edges.add(pair)
            else:
                see_also_edges.add(pair)
        elif event.type == EventType.TOPIC_CREATE:
            topic_id = payload["id"]
            if topic_id not in topics:
                topics[topic_id] = Topic(id=topic_id, name=None)
            if payload.get("name") is not None:
                create_names[topic_id] = payload["name"]
        elif event.type == EventType.SENSITIVITY_MARK:
            marks[payload["target"]] = payload.get("level")

    facts: dict[tuple[FactKind, str], Fact] = {}
    for (kind, cid), (payload, author, event_seq) in fact_events.items():
        raw_cites = payload.get("cites") or []
        facts[(kind, cid)] = Fact(
            claim_id=cid,
            claim=payload["claim"],
            kind=kind,
            value=payload["value"],
            cites=[Span.from_pointer(p) for p in raw_cites] or None,
            author=author,
            seq=event_seq,
            reason_text=payload.get("reasonText"),
        )

    # Provenance (origin/authority) is derived for the event the fold uses for
    # each item — never by searching for a matching digest. An artifact keeps
    # its first arrival's seq/author, so a withdrawn-then-re-arrived digest
    # cannot inherit a later approval's label.
    event_by_seq = {event.seq: event for event in events}
    events_by_hash = {event.hash: event for event in events}
    approval_by_accepted: dict[str, Event] = {}
    for event in events:
        if event.type == EventType.APPROVAL:
            approved = event.payload.get("event")
            if isinstance(approved, str):
                approval_by_accepted[approved] = event

    def _provenance_for_seq(event_seq: int) -> Provenance:
        event = event_by_seq[event_seq]
        approval = approval_by_accepted.get(event.hash)
        proposal = (
            events_by_hash.get(approval.payload.get("proposal"))
            if approval is not None
            else None
        )
        return _derive_provenance(event, approval, proposal)

    provenance: dict[str, Provenance] = {}
    for digest, artifact in artifacts.items():
        provenance[artifact_provenance_key(digest)] = _provenance_for_seq(
            artifact.seq
        )
    for digest, belief in beliefs.items():
        provenance[belief_provenance_key(digest)] = _provenance_for_seq(belief.seq)
    for (kind, cid), fact in facts.items():
        # Organizational facts (membership, name, track) are not content and
        # keep their author only; the pair covers the three content tiers.
        if kind not in (FactKind.VALUE, FactKind.CHOICE, FactKind.DECISION):
            continue
        provenance[fact_provenance_key(kind, cid)] = _provenance_for_seq(fact.seq)

    batch_counts: dict[str, int] = {}
    for event in events:
        if event.type != EventType.APPROVAL:
            continue
        token = event.payload.get("batch")
        if isinstance(token, str):
            batch_counts[token] = batch_counts.get(token, 0) + 1

    # Names: the registry maps name-string -> id; a topic's display name is
    # the latest live name fact about it, else the name given at creation.
    names: dict[str, str] = {}
    latest_name: dict[str, tuple[int, str]] = {}
    for (kind, _cid), (payload, _author, event_seq) in fact_events.items():
        if kind != FactKind.NAME or not isinstance(payload["value"], str):
            continue
        name_string = payload["claim"]
        target = payload["value"]
        names[name_string] = target
        current = latest_name.get(target)
        if current is None or event_seq > current[0]:
            latest_name[target] = (event_seq, name_string)
    for topic_id, topic in topics.items():
        latest = latest_name.get(topic_id)
        topic.name = latest[1] if latest is not None else create_names.get(topic_id)

    # Membership: live membership facts file item ids under *live* topic ids.
    # A filing under a withdrawn (or never-created) topic is not a live
    # membership: it would otherwise keep an item out of `misc` while no topic
    # displays it. The raw fact stays in `facts`, so the record is inspectable.
    membership: dict[str, set[str]] = {}
    for (kind, _cid), (payload, _author, _seq) in fact_events.items():
        if kind != FactKind.MEMBERSHIP:
            continue
        pair = parse_membership_key(payload["claim"])
        if pair is not None and pair[0] in topics:
            membership.setdefault(pair[0], set()).add(pair[1])

    # Artifact lineage (D62): a live arrival may name the artifact it replaces.
    # Currency and the successor map are derived from liveness, so withdrawing
    # a superseder restores its predecessor with no write to either artifact.
    superseded_by: dict[str, list[str]] = {}
    for digest, artifact in artifacts.items():
        if artifact.supersedes is not None:
            superseded_by.setdefault(artifact.supersedes, []).append(digest)
    for successors in superseded_by.values():
        successors.sort()
    for digest, artifact in artifacts.items():
        artifact.current = digest not in superseded_by

    # Topic edges render onto existing endpoints; see-also is symmetric.
    for parent, child in subtopic_edges:
        if parent in topics:
            topics[parent].subtopics.add(child)
    for frm, to in see_also_edges:
        if frm in topics:
            topics[frm].see_also.add(to)
        if to in topics:
            topics[to].see_also.add(frm)

    # Derived standing: a belief's worth is a pure function of its live links.
    # A support whose artifact was withdrawn no longer counts as support, but
    # the link itself remains — so the belief falls to `unsubstantiated`,
    # not back to `hypothesis`, with no write to the belief.
    live_supports: dict[str, int] = dict.fromkeys(beliefs, 0)
    has_link: dict[str, bool] = dict.fromkeys(beliefs, False)
    for claim, target, relation, _author, _seq in links:
        if claim not in beliefs:
            continue
        has_link[claim] = True
        if relation == LinkRelation.SUPPORTS and target.hash in artifacts:
            live_supports[claim] += 1
    for digest, belief in beliefs.items():
        if live_supports[digest]:
            belief.standing = "substantiated"
        elif has_link[digest]:
            belief.standing = "unsubstantiated"
        else:
            belief.standing = "hypothesis"

    # Claim lineage (D34): a belief is current when no *live* belief supersedes
    # it. Derived from liveness like standing — withdraw the superseder and its
    # predecessor is current again, with no write to either belief.
    superseded = {b.supersedes for b in beliefs.values() if b.supersedes is not None}
    for digest, belief in beliefs.items():
        belief.current = digest not in superseded

    # Sensitivity: hash-bound, inherited along supports links and value/choice
    # fact cites edges, recomputed from live events each fold.
    sensitivity: dict[str, str | None] = dict(marks)
    queue = list(marks)
    while queue:
        digest = queue.pop()
        for claim, target, relation, _author, _seq in links:
            if (
                relation == LinkRelation.SUPPORTS
                and target.hash == digest
                and claim not in sensitivity
            ):
                sensitivity[claim] = None
                queue.append(claim)
        for (kind, cid), (payload, _author, _seq) in fact_events.items():
            if kind not in (FactKind.VALUE, FactKind.CHOICE) or cid in sensitivity:
                continue
            if any(p["hash"] == digest for p in payload.get("cites") or []):
                sensitivity[cid] = None
                queue.append(cid)

    # misc: the fold's rendering of live content items with zero membership — a
    # default, not a topic (D9). Organizational facts (membership, name, track)
    # are not content: nothing links them, so listing them would put every link's
    # own claim-id in a reader-facing pool. With artifact lineage (D63) the
    # unit is the *document*: filing any version covers its whole lineage, so
    # a living document's head is not reported as unlinked just because the
    # fact names an older digest.
    linked: set[str] = set()
    for members in membership.values():
        for item in members:
            if item in artifacts:
                linked |= lineage_component(item, superseded_by)
            else:
                linked.add(item)
    content = {
        cid
        for kind, cid in facts
        if kind not in (FactKind.MEMBERSHIP, FactKind.NAME, FactKind.TRACK)
    }
    items = set(artifacts) | set(beliefs) | content
    misc = sorted(items - linked)

    # Live links, each resolved to its target artifact's kind when there is
    # one (D32) — "prefer source-grounded" is reader policy, and this is the
    # data it needs.
    link_records = [
        Link(
            claim=claim,
            target=target,
            relation=relation,
            author=author,
            seq=seq,
            target_kind=(
                artifacts[target.hash].kind if target.hash in artifacts else None
            ),
        )
        for claim, target, relation, author, seq in links
    ]

    # Refuted scars (D-SCAR): a belief withdrawn as false leaves a permanent,
    # derived mark — no decay and no promotion apply. The mark binds two keys:
    # the target event digest (exact resubmission) and the target's claim key
    # (a literal re-assertion in another spelling). A live `rescinds` add is the
    # one declared reversal; it links to the scar but never lifts it.
    scars: list[Scar] = []
    scar_keys: dict[tuple[str, ...], str] = {}
    scarred_targets: set[str] = set()
    for event in events:
        if event.type != EventType.WITHDRAW:
            continue
        if event.payload.get("reason") != WithdrawReason.FALSE:
            continue
        target = events_by_hash.get(event.payload["target"])
        if target is None or target.type != EventType.BELIEF_ADDED:
            continue
        key = _claim_key_of(log, target.payload["sha256"])
        scars.append(
            Scar(
                event=event.hash,
                target=target.hash,
                claim_key=key or None,
                reason_text=event.payload.get("reasonText"),
                author=event.author,
                seq=event.seq,
            )
        )
        scarred_targets.add(target.hash)
        if key:
            scar_keys.setdefault(key, target.hash)
    reversals: dict[str, list[str]] = {}
    for event in live:
        if (
            event.type == EventType.BELIEF_ADDED
            and event.payload.get("rescinds") in scarred_targets
        ):
            reversals.setdefault(event.payload["rescinds"], []).append(event.hash)
    for scar in scars:
        scar.reversals = reversals.get(scar.target, [])
    if scar_keys:
        for digest, belief in beliefs.items():
            key = _claim_key_of(log, digest)
            if key:
                belief.scarred_by = scar_keys.get(key)

    return Fold(
        seq=covered,
        topics=topics,
        membership=membership,
        artifacts=artifacts,
        beliefs=beliefs,
        links=link_records,
        facts=facts,
        names=names,
        sensitivity=sensitivity,
        misc=misc,
        superseded_by=superseded_by,
        scars=scars,
        provenance=provenance,
        batch_counts=batch_counts,
    )
