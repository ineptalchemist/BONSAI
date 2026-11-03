"""The hash-chained append-only log and its write-gate.

``view = fold(log)``: the log is the durable truth. Every accepted event is
chained — sha256 over canonical bytes including seq, type, payload, prev_hash
and author — so history is tamper-evident and writes are serialized into one
total order. The gate validates *before* chaining; a refused write is recorded
as a ``rejected-claim`` event, never silently dropped.

The gate keeps a small derived ledger — live artifacts, beliefs, content
facts (value/choice), topics, subtopic edges, and live lineage successors —
rebuilt from the log on open. It is disposable, used only to answer
resolvability, cycle, ownership, and lineage-currency questions at append
time; the fold recomputes everything authoritative.
"""

from __future__ import annotations

import contextlib
import json
import math
import os
import sqlite3
import tempfile
from collections.abc import Iterator
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path

from .authority import Actor, effective_policy, policy_decision
from .cas import CAS
from .events import (
    CONTENT_EVENT_TYPES,
    ApprovalRole,
    EdgeRelation,
    EventType,
    FactKind,
    LinkRelation,
    Preset,
    RejectReason,
    WithdrawReason,
    content_id,
    identity_projection,
    primary_reason,
    validate_event,
)
from .identity import canonical_json, claim_id, normalize_json, sha256_hex
from .text import claim_key

__all__ = ["Accept", "Event", "Log", "Reject", "event_count"]

_DDL = """
CREATE TABLE IF NOT EXISTS events (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    type       TEXT    NOT NULL,
    payload    TEXT    NOT NULL,
    author     TEXT    NOT NULL,
    prev_hash  TEXT    NOT NULL,
    hash       TEXT    NOT NULL,
    created_at TEXT    NOT NULL DEFAULT (datetime('now'))
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_events_hash ON events(hash);
"""

_SELECT = "SELECT seq, type, payload, author, prev_hash, hash, created_at FROM events"


def event_count(path: str | Path) -> int:
    """The store's high-water event seq, read without opening a full ``Log``.

    ``chop --delete`` previews the count before deleting a store, where opening
    a full ``Log`` would create the directory, run the DDL, and rebuild the
    derived gate state. Reads the ``events`` table read-only against this
    module's own schema; an unreadable or changed-schema database raises rather
    than silently reporting zero.
    """
    conn = sqlite3.connect(f"{Path(path).resolve().as_uri()}?mode=ro", uri=True)
    try:
        row = conn.execute("SELECT COALESCE(MAX(seq), 0) FROM events").fetchone()
        return int(row[0]) if row else 0
    finally:
        conn.close()


@dataclass(frozen=True)
class Event:
    seq: int
    type: EventType
    payload: dict
    author: str
    prev_hash: str
    hash: str
    created_at: str  # wall-clock insert time (metadata; deliberately not chained)


@dataclass(frozen=True)
class Accept:
    event: Event


@dataclass(frozen=True)
class Reject:
    reason: RejectReason
    detail: str | None = None
    # The hash of the ``rejected-claim`` this refusal recorded, when one was
    # recorded. A ``require-approval`` refusal's proposal is the thing the human
    # has to resolve, so the CLI can print the next step instead of making the
    # caller run ``queue`` to find it.
    proposal: str | None = None


def _chaining_bytes(
    seq: int, type_: str, payload: dict, prev_hash: str, author: str
) -> bytes:
    return canonical_json(
        {
            "seq": seq,
            "type": type_,
            "payload": payload,
            "prev_hash": prev_hash,
            "author": author,
        }
    )


def _json_safe(value: object, seen: set[int] | None = None) -> object:
    """A copy of a refused write with every non-JSON leaf made recordable.

    Non-finite floats (``NaN``/``Infinity``) become their repr — they have no
    JSON form, and a refusal must still be recorded. A circular reference is
    likewise replaced by its repr instead of recursing. Everything else is
    returned as-is (``default=repr`` in :func:`_jsonable` handles bytes).
    """
    if isinstance(value, float) and not math.isfinite(value):
        return repr(value)
    if isinstance(value, (dict, list, tuple)):
        if seen is None:
            seen = set()
        if id(value) in seen:
            return repr(value)
        seen.add(id(value))
        try:
            if isinstance(value, dict):
                return {_json_safe(k, seen): _json_safe(v, seen) for k, v in value.items()}
            return [_json_safe(item, seen) for item in value]
        finally:
            seen.discard(id(value))
    return value


def _jsonable(obj: object) -> object:
    """A best-effort JSON-safe copy of a rejected write (non-JSON values as repr).

    Runs through :func:`_json_safe` first so a payload the gate just refused
    (a NaN value, a cycle, raw bytes) can always be recorded as its own
    ``rejected-claim`` — the refusal is never lost to the refusal.
    """
    try:
        return json.loads(json.dumps(_json_safe(obj), default=repr))
    except (TypeError, ValueError):
        return repr(obj)


class Log:
    """SQLite-backed, hash-chained, append-only event log with a write-gate."""

    def __init__(self, path: str | Path, cas: CAS) -> None:
        self.path = Path(path)
        self.cas = cas
        # An out-of-band high-water mark, written after every append. It sits
        # beside the log, outside the DB, so a truncated tail cannot hide.
        self._anchor_path = Path(str(self.path) + ".head")
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with contextlib.suppress(OSError):
            os.chmod(self.path.parent, 0o700)  # the store directory, owner-only
        self._conn = sqlite3.connect(self.path)
        with contextlib.suppress(OSError):
            os.chmod(self.path, 0o600)  # fact values and refusals live inline
        self._conn.executescript(_DDL)
        self._conn.commit()
        # Derived gate state — disposable, rebuilt from the log.
        self._artifacts: dict[str, set[str]] = {}
        self._beliefs: dict[str, set[str]] = {}
        self._content_facts: dict[str, set[str]] = {}
        self._tracked: dict[str, set[str]] = {}  # track-fact claim (URI) -> live events
        self._topics: set[str] = set()
        self._edges: set[tuple[str, str]] = set()
        self._approved_proposals: set[str] = set()
        self._approved_events: set[str] = set()
        # Live lineage successor maps (D62): predecessor digest -> the event
        # hashes of the arrivals that declare it. Mirrors the fold's
        # ``superseded_by`` so the approval path can refuse a stale proposal
        # without inventing a second rule. Rebuilt on open, updated on
        # append/withdraw.
        self._artifact_superseded_by: dict[str, set[str]] = {}
        self._belief_superseded_by: dict[str, set[str]] = {}
        # Refuted scars (D-SCAR): beliefs withdrawn as false. Three derived
        # indexes: the scarred belief events (rescinds targets), their content
        # digests (exact resubmission), and their claim keys (literal
        # re-assertion in another spelling). Rebuilt on open.
        self._scarred_events: set[str] = set()
        self._scarred_content: dict[str, set[str]] = {}
        self._scarred_keys: dict[tuple[str, ...], set[str]] = {}
        self._scarred_seq: dict[str, int] = {}  # scarred event -> latest verdict seq
        # Per-Trunk authority (D85): the agent preset and the effective policy
        # derived from it. ``_rebuild_state`` re-derives both from the log's
        # policy-set events, so the latest such event is the standing policy.
        self._preset = "suggestions"
        self._policy = effective_policy("suggestions")
        self._policy_seq = 0  # seq of the latest policy-set this instance saw
        self._rebuild_state()

    def close(self) -> None:
        self._conn.close()

    # ------------------------------------------------------------------ append

    def append(self, event: dict, author: str) -> Accept | Reject:
        """Validate, chain, and record — or refuse and record the refusal."""
        checked = self._gate(event, author)
        if isinstance(checked, Reject):
            return self._reject(event, author, checked.reason, checked.detail)
        event_type, payload = checked
        chained = self._chain(event_type, payload, author)
        self._apply(chained)
        return Accept(chained)

    def preflight(self, event: object, author: object) -> Reject | None:
        """Whether a write would be accepted, without appending or recording.

        Runs the same structural, authority, and stateful tiers as ``append``.
        A batch checks every event first, then appends only if all pass: the
        checks read the log's state at the batch's start, and appending one
        arrival cannot change another's verdict (resolvability inputs are
        chain-position independent). Two cases are order-dependent and make a
        mixed batch unsafe: a scar (a ``withdraw reason: false`` changes the
        verdict for a later belief with the same claim), and a ``policy-set``
        (it changes the authority verdict for every later event). The batches
        that use this are arrivals only. The returned ``Reject`` is not
        recorded; a pre-flight refusal is never a claim in the log.
        """
        checked = self._gate(event, author)
        return checked if isinstance(checked, Reject) else None

    def record_refusal(
        self,
        event: object,
        author: object,
        reason: RejectReason,
        detail: str | None = None,
    ) -> Reject:
        """Record an approval-preflight refusal the caller determined.

        The gate records its own refusals. This path exists for an approval the
        CLI must not attempt (so no accepted event is orphaned): it chains a
        ``rejected-claim`` authored root, with the stated reason. It is limited
        to the two approval-preflight reasons — it must never mint an
        ``approval-required`` proposal (which would be approvable) or stand in
        for any ordinary gate verdict.
        """
        if not (
            isinstance(event, dict)
            and event.get("type") == EventType.APPROVAL.value
            and isinstance((event.get("payload") or {}).get("proposal"), str)
        ):
            raise ValueError(
                "record_refusal records an approval attempt with a proposal only"
            )
        if reason not in (
            RejectReason.APPROVAL_LINEAGE_STALE,
            RejectReason.APPROVAL_BATCH_CONFLICT,
        ):
            raise ValueError(
                "record_refusal is limited to approval preflights; "
                f"{reason!r} must come from the gate"
            )
        return self._reject(event, author, reason, detail)

    def _gate(self, event: object, author: object) -> tuple[EventType, dict] | Reject:
        """The gate's checks, without chaining or recording a refusal."""
        # Tier 1 — structural, payload-only.
        if not isinstance(event, dict):
            return Reject(RejectReason.INVALID_PAYLOAD, "event must be a dict")
        try:
            event_type = EventType(event.get("type"))
        except (TypeError, ValueError):
            return Reject(
                RejectReason.UNKNOWN_TYPE,
                f"unknown event type: {event.get('type')!r}",
            )
        if not isinstance(author, str) or not author:
            return Reject(
                RejectReason.MISSING_AUTHOR, "author must be a non-empty string"
            )
        payload = event.get("payload")
        if not isinstance(payload, dict):
            return Reject(RejectReason.INVALID_PAYLOAD, "payload must be a dict")
        # Normalize once, before any gate check: identity is spelling-independent
        # (NFC), and the stateful tier compares payload strings against the
        # derived ledger, so both sides must be normalized or a topic id spelled
        # in NFD would miss the NFC entry.
        try:
            payload = normalize_json(payload)
        except (TypeError, ValueError) as error:
            return Reject(
                RejectReason.INVALID_PAYLOAD,
                f"payload cannot be canonicalized: {error}",
            )
        errors = validate_event(event_type, payload)
        if errors:
            detail = "; ".join(error.message for error in errors)
            return Reject(primary_reason(errors), detail)
        try:
            canonical_json(payload)
        except (TypeError, ValueError) as error:
            return Reject(
                RejectReason.INVALID_PAYLOAD,
                f"payload is not JSON-serializable: {error}",
            )

        # Tier 2 — authority, then resolvability against the gate ledger.
        self._refresh_policy()
        relation = None
        if event_type == EventType.EDGE:
            relation = payload.get("relation")
        elif event_type in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
            relation = payload.get("kind")
        if author == Actor.SYSTEM:
            # The mechanical mirror (D81): a side-channel actor with exactly one
            # capability. It is not on the trust ladder, so it never consults the
            # policy map; the stateful check below is its entire authority
            # (tracked source + kind guard, plus the regular CAS checks).
            if event_type != EventType.ARTIFACT_ARRIVED:
                return Reject(
                    RejectReason.FORBIDDEN,
                    f"actor {author!r} may only write {EventType.ARTIFACT_ARRIVED}",
                )
        else:
            verdict = policy_decision(self._policy, author, event_type, relation)
            if verdict is None:
                return Reject(
                    RejectReason.FORBIDDEN,
                    f"actor {author!r} may not write {event_type}",
                )
            if verdict == "require-approval":
                return Reject(
                    RejectReason.APPROVAL_REQUIRED,
                    f"{event_type} by {author!r} requires approval; resubmit as human",
                )
        rejection = self._stateful_check(event_type, payload, author)
        if rejection is not None:
            return Reject(*rejection)
        return event_type, payload

    # ------------------------------------------------------------- gate details

    def _stateful_check(
        self, event_type: EventType, payload: dict, author: str
    ) -> tuple[RejectReason, str] | None:
        if author == Actor.SYSTEM:
            rejection = self._mirror_check(payload)
            if rejection is not None:
                return rejection
        if event_type in (EventType.ARTIFACT_ARRIVED, EventType.BELIEF_ADDED):
            digest = payload["sha256"]
            if not self.cas.has(digest):
                return (
                    RejectReason.CONTENT_MISSING,
                    f"{event_type} digest is not in the CAS: {digest}",
                )
            # Lineage is not resolvability-gated (D34/D62), but a self-reference
            # is not a dangle: it is a contradiction that would make the item
            # permanently non-current. Refuse it at the gate; the fold's cycle
            # backstop still covers malformed historical logs.
            if payload.get("supersedes") == digest:
                return (
                    RejectReason.SUPERSEDES_SELF,
                    f"a {event_type} cannot supersede itself: {digest}",
                )
            supersedes = payload.get("supersedes")
            if (
                author == Actor.AGENT
                and supersedes is not None
                and self._supersedes_not_owned(
                    supersedes, belief=event_type == EventType.BELIEF_ADDED
                )
            ):
                return (
                    RejectReason.TARGET_NOT_OWNED,
                    (
                        "an agent may supersede only its own content: "
                        f"{supersedes[:12]} is not agent-authored"
                    ),
                )
            if event_type == EventType.BELIEF_ADDED:
                rejection = self._scar_check(payload)
                if rejection is not None:
                    return rejection
        elif event_type in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
            if FactKind(payload["kind"]) in (FactKind.VALUE, FactKind.CHOICE):
                for pointer in payload.get("cites") or []:
                    if pointer["hash"] not in self._artifacts:
                        return (
                            RejectReason.CITES_UNRESOLVABLE,
                            f"cite target is not a live artifact: {pointer['hash']}",
                        )
                    if not self._span_in_bounds(pointer):
                        return (
                            RejectReason.CITES_UNRESOLVABLE,
                            f"cite span out of range: {pointer}",
                        )
        elif event_type == EventType.LINK:
            claim = payload["claim"]
            if claim not in self._beliefs and claim not in self._content_facts:
                return (
                    RejectReason.CLAIM_UNRESOLVABLE,
                    f"link subject does not resolve to a live belief, value, or choice fact: {claim}",
                )
            target = payload["target"]
            if payload["relation"] == LinkRelation.SUPPORTS:
                live = target["hash"] in self._artifacts
            else:
                live = target["hash"] in self._artifacts or target["hash"] in self._beliefs
            if not live:
                return (
                    RejectReason.TARGET_UNRESOLVABLE,
                    f"link target is not a live artifact or belief: {target['hash']}",
                )
            if not self._span_in_bounds(target):
                return (
                    RejectReason.TARGET_UNRESOLVABLE,
                    f"link target span out of range: {target}",
                )
        elif event_type == EventType.EDGE:
            frm, to = payload["from"], payload["to"]
            if frm not in self._topics or to not in self._topics:
                return (
                    RejectReason.TOPIC_MISSING,
                    f"edge endpoints must be existing topics: {frm!r}, {to!r}",
                )
            if payload["relation"] == EdgeRelation.SUBTOPIC and (frm == to or self._reaches(to, frm)):
                return (
                    RejectReason.SUBTOPIC_CYCLE,
                    f"subtopic edge would close a cycle: {frm!r} -> {to!r}",
                )
        elif event_type == EventType.WITHDRAW:
            target = self.get_by_hash(payload["target"])
            if target is None:
                return (
                    RejectReason.WITHDRAW_TARGET_MISSING,
                    f"no such event: {payload['target']}",
                )
            if target.type in (
                EventType.WITHDRAW,
                EventType.REJECTED_CLAIM,
                EventType.APPROVAL,
                EventType.POLICY_SET,
            ):
                return (
                    RejectReason.WITHDRAW_TARGET_INVALID,
                    (
                        f"a {target.type} is not revocable: withdrawal is "
                        "monotonic, and the audit scar stays"
                    ),
                )
            if author == Actor.AGENT and target.author != Actor.AGENT:
                return (
                    RejectReason.TARGET_NOT_OWNED,
                    (
                        "an agent may withdraw only its own writes: "
                        f"{target.hash[:12]} is {target.author!r}"
                    ),
                )
            if target.type == EventType.SENSITIVITY_MARK and author != Actor.ROOT:
                return (
                    RejectReason.FORBIDDEN,
                    "withdrawing a sensitivity-mark is root-only",
                )
        elif event_type == EventType.APPROVAL:
            proposal = self.get_by_hash(payload["proposal"])
            if proposal is None:
                return (
                    RejectReason.APPROVAL_PROPOSAL_MISSING,
                    f"no such approval proposal: {payload['proposal']}",
                )
            if proposal.type != EventType.REJECTED_CLAIM or proposal.payload.get(
                "reason"
            ) != RejectReason.APPROVAL_REQUIRED.value:
                return (
                    RejectReason.APPROVAL_PROPOSAL_INVALID,
                    f"not a proposal awaiting approval: {payload['proposal']}",
                )
            if payload["proposal"] in self._approved_proposals:
                return (
                    RejectReason.APPROVAL_PROPOSAL_INVALID,
                    f"proposal is already approved: {payload['proposal']}",
                )
            accepted = self.get_by_hash(payload["event"])
            if accepted is None:
                return (
                    RejectReason.APPROVAL_EVENT_INVALID,
                    f"no such accepted event: {payload['event']}",
                )
            embedded = proposal.payload.get("event")
            if not isinstance(embedded, dict) or accepted.seq <= proposal.seq:
                return (
                    RejectReason.APPROVAL_EVENT_INVALID,
                    "the accepted event does not match the proposal's embedded event",
                )
            embedded_payload = embedded.get("payload")
            if not isinstance(embedded_payload, dict):
                return (
                    RejectReason.APPROVAL_EVENT_INVALID,
                    "the proposal carries no embedded event payload",
                )
            role = payload.get("role", ApprovalRole.APPROVER.value)
            if role == ApprovalRole.COAUTHOR.value:
                rejection = self._coauthor_check(embedded, accepted)
                if rejection is not None:
                    return rejection
            elif canonical_json(
                {"type": str(accepted.type), "payload": accepted.payload}
            ) != canonical_json(normalize_json(embedded)):
                return (
                    RejectReason.APPROVAL_EVENT_INVALID,
                    "the accepted event does not match the proposal's embedded event",
                )
            # One accepted event, one approval: a second approval naming the
            # same event would make the count and the derivation ambiguous.
            if payload["event"] in self._approved_events:
                return (
                    RejectReason.APPROVAL_EVENT_CLAIMED,
                    f"the accepted event is already approved: {payload['event']}",
                )
            # Lineage currency (D1): a proposal whose supersedes target moved
            # while it waited would create a second head of the same document.
            # A proposal with no supersedes was recorded when the document had
            # no head; if one landed afterwards, approving it forks the
            # document too. The accepted event itself is a legitimate arrival;
            # a duplicate of its bytes is the same version, not a new head.
            try:
                embedded_type = EventType(embedded.get("type"))
            except (TypeError, ValueError):
                return (
                    RejectReason.APPROVAL_EVENT_INVALID,
                    "the proposal carries an invalid event type",
                )
            supersedes = embedded_payload.get("supersedes")
            if supersedes is not None:
                if embedded_type in (
                    EventType.ARTIFACT_ARRIVED,
                    EventType.BELIEF_ADDED,
                ):
                    pool = (
                        self._artifact_superseded_by
                        if embedded_type == EventType.ARTIFACT_ARRIVED
                        else self._belief_superseded_by
                    )
                    if self._successor_digests(
                        pool.get(supersedes, set()), accepted
                    ):
                        return (
                            RejectReason.APPROVAL_LINEAGE_STALE,
                            (
                                f"the supersedes target {supersedes[:12]} already "
                                "has a live successor"
                            ),
                        )
            elif embedded_type == EventType.ARTIFACT_ARRIVED and embedded_payload.get(
                "source_uri"
            ):
                uri = embedded_payload["source_uri"]
                if self.newer_uri_version(
                    uri,
                    after_seq=proposal.seq,
                    own_digest=embedded_payload.get("sha256"),
                    exclude=accepted.hash,
                ):
                    return (
                        RejectReason.APPROVAL_LINEAGE_STALE,
                        f"the document {uri!r} gained a version after this proposal",
                    )
        return None

    def newer_uri_version(
        self,
        uri: str,
        *,
        after_seq: int,
        own_digest: str | None,
        exclude: str = "",
    ) -> bool:
        """Whether a live arrival for ``uri`` after ``after_seq`` is a new version.

        The approval path uses this for a proposal with no ``supersedes``: it
        was recorded when the document had no head, so a version that landed
        afterwards makes it stale. A duplicate arrival of the proposal's own
        bytes is the same version, not a new one; withdrawn events don't count.
        """
        dead = self.withdrawn()
        for event in self.events():
            if event.hash in dead or event.hash == exclude:
                continue
            if event.type != EventType.ARTIFACT_ARRIVED:
                continue
            payload = event.payload
            if payload.get("source_uri") != uri or event.seq <= after_seq:
                continue
            if payload.get("sha256") != own_digest:
                return True
        return False

    def _successor_digests(
        self, event_hashes: set[str], accepted: Event
    ) -> set[str]:
        """Live successor *version* digests, excluding the accepted version.

        Successors are versions (digests), not events: a duplicate arrival of
        the accepted bytes is the same version, not a fork. The map stores event
        hashes so a withdrawal drops exactly one event; this projects the live
        events onto their digests.
        """
        accepted_digest = accepted.payload.get("sha256")
        digests: set[str] = set()
        for event_hash in event_hashes:
            if event_hash == accepted.hash:
                continue
            event = self.get_by_hash(event_hash)
            if event is None:
                continue
            digest = event.payload.get("sha256")
            if isinstance(digest, str) and digest != accepted_digest:
                digests.add(digest)
        return digests

    def _coauthor_check(
        self, embedded: dict, accepted: Event
    ) -> tuple[RejectReason, str] | None:
        """The structural rules for a co-authored approval.

        Same record (identity preserved), different content, a content type,
        and a real edit. A rekind proposal is refused: it has no document
        identity beyond its bytes, so an edit could retarget it.
        """
        try:
            embedded_type = EventType(embedded.get("type"))
        except (TypeError, ValueError):
            return (
                RejectReason.APPROVAL_EVENT_INVALID,
                "the proposal carries an invalid event type",
            )
        embedded_payload = embedded.get("payload")
        if not isinstance(embedded_payload, dict):
            return (
                RejectReason.APPROVAL_EVENT_INVALID,
                "the proposal carries no embedded event payload",
            )
        if embedded_type != accepted.type:
            return (
                RejectReason.APPROVAL_EVENT_INVALID,
                "a co-authored approval must keep the proposed event type",
            )
        if embedded_type not in CONTENT_EVENT_TYPES:
            return (
                RejectReason.APPROVAL_EVENT_INVALID,
                f"a {embedded_type} cannot be co-authored",
            )
        if (
            embedded_type == EventType.ARTIFACT_ARRIVED
            and not embedded_payload.get("source_uri")
        ):
            return (
                RejectReason.APPROVAL_EVENT_INVALID,
                "a rekind proposal cannot be edited; approve it verbatim",
            )
        if identity_projection(embedded_type, embedded_payload) != identity_projection(
            accepted.type, accepted.payload
        ):
            return (
                RejectReason.APPROVAL_EVENT_INVALID,
                "the edited event changed its identity (uri, claim, kind, or lineage)",
            )
        if content_id(embedded_type, embedded_payload) == content_id(
            accepted.type, accepted.payload
        ):
            return (
                RejectReason.APPROVAL_EVENT_INVALID,
                "a co-authored approval must change the content",
            )
        return None

    def _scar_check(self, payload: dict) -> tuple[RejectReason, str] | None:
        """Refuse a re-assertion of a claim withdrawn as false, unless declared.

        A scar binds two keys: the scarred belief's event digest (an exact
        resubmission) and its claim key (a literal re-assertion in another
        spelling). A ``rescinds`` field names the scarred event and must match
        its claim key — that is the one declared reversal path. An empty claim
        key is treated as absent, never as a key.
        """
        digest = payload["sha256"]
        key = self._claim_key_for(digest)
        rescinds = payload.get("rescinds")
        if rescinds is not None:
            target = self.get_by_hash(rescinds)
            if target is None:
                return (
                    RejectReason.RESCINDS_TARGET_MISSING,
                    f"no such event: {rescinds}",
                )
            if rescinds not in self._scarred_events:
                return (
                    RejectReason.RESCINDS_TARGET_NOT_SCARRED,
                    f"{rescinds} was not withdrawn as false",
                )
            if key != self._claim_key_for(target.payload["sha256"]):
                return (
                    RejectReason.RESCINDS_CONTENT_MISMATCH,
                    "the rescinding claim does not match the scarred claim",
                )
            if not key and digest != target.payload["sha256"]:
                # A tokenless claim has no bag to compare: only the exact
                # content can be the same claim.
                return (
                    RejectReason.RESCINDS_CONTENT_MISMATCH,
                    "a tokenless claim can only be rescinded by exact content",
                )
            latest = self._latest_scar(digest, key)
            if latest != rescinds:
                return (
                    RejectReason.RESCINDS_NOT_LATEST,
                    f"a later verdict on this claim stands ({latest}); "
                    + "rescind that one instead",
                )
            return None
        if not self._scarred_events:
            return None
        if digest in self._scarred_content:
            scarred = min(self._scarred_content[digest])
            return (
                RejectReason.SCAR_CONFLICT,
                f"this content was withdrawn as false ({scarred}); "
                + "add `rescinds` to reverse it",
            )
        if key and key in self._scarred_keys:
            scarred = min(self._scarred_keys[key])
            return (
                RejectReason.SCAR_CONFLICT,
                f"matches the scarred claim {scarred}; add `rescinds` to reverse it",
            )
        return None

    def _claim_key_for(self, digest: str) -> tuple[str, ...]:
        """The claim key of a belief's prose; empty when unresolvable or tokenless."""
        try:
            prose = self.cas.get(digest).decode("utf-8", errors="replace")
        except (KeyError, ValueError):
            return ()
        return claim_key(prose)

    def _latest_scar(self, digest: str, key: tuple[str, ...]) -> str | None:
        """The scarred belief event carrying the newest verdict on this claim."""
        candidates = set(self._scarred_content.get(digest, ()))
        if key:
            candidates |= self._scarred_keys.get(key, set())
        if not candidates:
            return None
        return max(candidates, key=lambda event: self._scarred_seq.get(event, 0))

    def _record_scar(self, target_hash: str, seq: int) -> None:
        """Derive a scar from a ``withdraw {reason: false}`` targeting a belief."""
        target = self.get_by_hash(target_hash)
        if target is None or target.type != EventType.BELIEF_ADDED:
            return
        self._scarred_events.add(target_hash)
        self._scarred_content.setdefault(target.payload["sha256"], set()).add(target_hash)
        self._scarred_seq[target_hash] = max(seq, self._scarred_seq.get(target_hash, 0))
        key = self._claim_key_for(target.payload["sha256"])
        if key:
            self._scarred_keys.setdefault(key, set()).add(target_hash)

    def _refresh_policy(self) -> None:
        """Adopt the latest policy-set when the log moved under this instance.

        The other derived ledgers fail closed when stale (a missing artifact
        refuses a cite); a stale *policy* fails open, so a long-lived Log
        (taproot holding the store) must not keep granting a preset a human has
        since changed in another process. One small lookup per gate check.
        """
        row = self._conn.execute(
            "SELECT seq, author, payload FROM events WHERE type = ?"
            " ORDER BY seq DESC LIMIT 1",
            (str(EventType.POLICY_SET),),
        ).fetchone()
        seq = row[0] if row is not None else 0
        if seq == self._policy_seq:
            return
        self._policy_seq = seq
        if row is None:
            self._preset = Preset.SUGGESTIONS.value
            self._policy = effective_policy(Preset.SUGGESTIONS)
        else:
            _seq, author, payload_text = row
            self._adopt_policy(author, json.loads(payload_text))

    def _adopt_policy(self, author: str, payload: dict) -> None:
        """Adopt one policy-set payload, with replay-side defences (D85).

        The live gate already refuses an agent-authored policy-set and an
        unknown preset; replay must not honour either, so an unauthorised or
        unrecognised event fails closed to the most restrictive preset.
        """
        name = payload.get("agent")
        if (
            author not in (Actor.ROOT.value, Actor.HUMAN.value)
            or not isinstance(name, str)
            or name not in {member.value for member in Preset}
        ):
            self._preset = Preset.FORBIDDEN.value
            self._policy = effective_policy(Preset.FORBIDDEN)
            return
        self._preset = name
        self._policy = effective_policy(name)

    def _supersedes_not_owned(self, digest: str, *, belief: bool) -> bool:
        """Whether a live ``digest`` has an arrival/belief not authored by an agent.

        Lineage is deliberately not resolvability-gated (D34/D62), so a target
        with no live event is not ownership-checked — a dangling declaration
        stays a reported anomaly, not a refusal. A target wholly authored by
        agents passes.
        """
        pool = self._beliefs if belief else self._artifacts
        hashes = pool.get(digest)
        if not hashes:
            return False
        for event_hash in hashes:
            event = self.get_by_hash(event_hash)
            if event is not None and event.author != Actor.AGENT:
                return True
        return False

    def _mirror_check(self, payload: dict) -> tuple[RejectReason, str] | None:
        """The mechanical mirror's entire authority (D81).

        A ``system`` arrival is admitted only for a live-tracked source URI, it
        may only supersede a version of *that same* document, and a kind it
        carries must match the document's current kind — the mirror copies
        bytes, it never restamps or re-parents. Every other ``system`` write is
        refused before this runs.
        """
        uri = payload.get("source_uri")
        if not uri:
            return (
                RejectReason.FORBIDDEN,
                "a system mirror arrival requires a source_uri",
            )
        if uri not in self._tracked:
            return (RejectReason.FORBIDDEN, f"source is not tracked: {uri!r}")
        supersedes = payload.get("supersedes")
        if supersedes is not None and not self._is_version_of(supersedes, uri):
            return (
                RejectReason.FORBIDDEN,
                f"the mirror may only supersede a version of {uri!r}",
            )
        if "kind" in payload:
            current = self._document_kind(uri)
            if payload["kind"] != current:
                return (
                    RejectReason.FORBIDDEN,
                    (
                        f"the mirror may not restamp a kind: {uri!r} is "
                        f"{current!r}, not {payload['kind']!r}"
                    ),
                )
        return None

    def _latest_arrival_digest(self, uri: str) -> str | None:
        """The digest of the newest live arrival recorded under ``uri``."""
        dead = self.withdrawn()
        latest_seq = -1
        latest_digest = None
        for event in self.events():
            if event.hash in dead or event.type != EventType.ARTIFACT_ARRIVED:
                continue
            payload = event.payload
            if payload.get("source_uri") != uri:
                continue
            if event.seq > latest_seq:
                latest_seq = event.seq
                latest_digest = payload["sha256"]
        return latest_digest

    def _document_kind(self, uri: str) -> str | None:
        """The kind of the document's latest live version, per D60.

        The fold's kind is per digest (the latest kind-carrying arrival for that
        digest). The document's kind is that rule applied to the latest live
        arrival for the URI — the same inheritance ``sync``/``arrive`` use.
        """
        digest = self._latest_arrival_digest(uri)
        if digest is None:
            return None
        dead = self.withdrawn()
        best_seq = -1
        best_kind = None
        for event in self.events():
            if event.hash in dead or event.type != EventType.ARTIFACT_ARRIVED:
                continue
            payload = event.payload
            if payload.get("sha256") != digest or "kind" not in payload:
                continue
            if event.seq > best_seq:
                best_seq = event.seq
                best_kind = payload["kind"]
        return best_kind

    def _is_version_of(self, digest: str, uri: str) -> bool:
        """Whether ``digest`` has a live arrival recorded under ``uri``."""
        dead = self.withdrawn()
        for event in self.events():
            if event.hash in dead or event.type != EventType.ARTIFACT_ARRIVED:
                continue
            payload = event.payload
            if payload.get("sha256") == digest and payload.get("source_uri") == uri:
                return True
        return False

    def _span_in_bounds(self, pointer: dict) -> bool:
        try:
            self.cas.read_span(pointer["hash"], pointer["offset"], pointer["length"])
            return True
        except (KeyError, ValueError):
            return False

    def _reaches(self, source: str, target: str) -> bool:
        """Whether ``target`` is reachable from ``source`` along live subtopic edges."""
        children: dict[str, list[str]] = {}
        for parent, child in self._edges:
            children.setdefault(parent, []).append(child)
        seen = {source}
        stack = [source]
        while stack:
            node = stack.pop()
            for child in children.get(node, ()):
                if child == target:
                    return True
                if child not in seen:
                    seen.add(child)
                    stack.append(child)
        return False

    # ------------------------------------------------------------ chain writing

    def _reject(
        self, event: object, author: object, reason: RejectReason, detail: str | None = None
    ) -> Reject:
        """Record the refusal as a rejected-claim event (authored by the gate)."""
        recorded = self._chain(
            EventType.REJECTED_CLAIM,
            {"event": _jsonable(event), "author": _jsonable(author), "reason": reason.value},
            Actor.ROOT.value,
        )
        return Reject(reason, detail, recorded.hash)

    def _chain(self, event_type: EventType, payload: dict, author: str) -> Event:
        head = self.head()
        seq = head.seq + 1 if head else 1
        prev_hash = head.hash if head else ""
        chain_hash = sha256_hex(_chaining_bytes(seq, str(event_type), payload, prev_hash, author))
        created_at = datetime.now(UTC).strftime("%Y-%m-%d %H:%M:%S")
        self._conn.execute(
            "INSERT INTO events (seq, type, payload, author, prev_hash, hash, created_at)"
            " VALUES (?, ?, ?, ?, ?, ?, ?)",
            (
                seq,
                str(event_type),
                canonical_json(payload).decode("utf-8"),
                author,
                prev_hash,
                chain_hash,
                created_at,
            ),
        )
        self._conn.commit()
        self._write_anchor(seq, chain_hash)
        return Event(
            seq=seq,
            type=event_type,
            payload=payload,
            author=author,
            prev_hash=prev_hash,
            hash=chain_hash,
            created_at=created_at,
        )

    # ------------------------------------------------------------- derived state

    def _rebuild_state(self) -> None:
        self._artifacts.clear()
        self._beliefs.clear()
        self._content_facts.clear()
        self._tracked.clear()
        self._topics.clear()
        self._edges.clear()
        self._approved_proposals.clear()
        self._approved_events.clear()
        self._artifact_superseded_by.clear()
        self._belief_superseded_by.clear()
        self._scarred_events.clear()
        self._scarred_content.clear()
        self._scarred_keys.clear()
        self._scarred_seq.clear()
        self._preset = "suggestions"
        self._policy = effective_policy("suggestions")
        self._policy_seq = 0
        for event in self.events():
            self._apply(event)

    def _apply(self, event: Event) -> None:
        payload = event.payload
        if event.type == EventType.ARTIFACT_ARRIVED:
            self._artifacts.setdefault(payload["sha256"], set()).add(event.hash)
            if payload.get("supersedes") is not None:
                self._artifact_superseded_by.setdefault(
                    payload["supersedes"], set()
                ).add(event.hash)
        elif event.type == EventType.BELIEF_ADDED:
            self._beliefs.setdefault(payload["sha256"], set()).add(event.hash)
            if payload.get("supersedes") is not None:
                self._belief_superseded_by.setdefault(
                    payload["supersedes"], set()
                ).add(event.hash)
        elif event.type in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
            if payload["kind"] in (FactKind.VALUE, FactKind.CHOICE):
                self._content_facts.setdefault(claim_id(payload["claim"]), set()).add(event.hash)
            elif payload["kind"] == FactKind.TRACK:
                self._tracked.setdefault(payload["claim"], set()).add(event.hash)
        elif event.type == EventType.TOPIC_CREATE:
            self._topics.add(payload["id"])
        elif (
            event.type == EventType.EDGE
            and payload["relation"] == EdgeRelation.SUBTOPIC
        ):
            self._edges.add((payload["from"], payload["to"]))
        elif event.type == EventType.WITHDRAW:
            self._unapply(payload["target"])
            if payload.get("reason") == WithdrawReason.FALSE:
                self._record_scar(payload["target"], event.seq)
        elif event.type == EventType.APPROVAL:
            self._approved_proposals.add(payload["proposal"])
            self._approved_events.add(payload["event"])
        elif event.type == EventType.POLICY_SET:
            self._policy_seq = event.seq
            self._adopt_policy(event.author, payload)

    def _unapply(self, target_hash: str) -> None:
        target = self.get_by_hash(target_hash)
        if target is None:
            return
        payload = target.payload
        if target.type == EventType.ARTIFACT_ARRIVED:
            self._drop(self._artifacts, payload["sha256"], target.hash)
            if payload.get("supersedes") is not None:
                self._drop(
                    self._artifact_superseded_by, payload["supersedes"], target.hash
                )
        elif target.type == EventType.BELIEF_ADDED:
            self._drop(self._beliefs, payload["sha256"], target.hash)
            if payload.get("supersedes") is not None:
                self._drop(
                    self._belief_superseded_by, payload["supersedes"], target.hash
                )
        elif target.type in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
            if payload["kind"] in (FactKind.VALUE, FactKind.CHOICE):
                self._drop(self._content_facts, claim_id(payload["claim"]), target.hash)
            elif payload["kind"] == FactKind.TRACK:
                self._drop(self._tracked, payload["claim"], target.hash)
        elif target.type == EventType.TOPIC_CREATE:
            self._topics.discard(payload["id"])
        elif (
            target.type == EventType.EDGE
            and payload["relation"] == EdgeRelation.SUBTOPIC
        ):
            self._edges.discard((payload["from"], payload["to"]))

    @staticmethod
    def _drop(ledger: dict[str, set[str]], key: str, event_hash: str) -> None:
        entries = ledger.get(key)
        if entries is None:
            return
        entries.discard(event_hash)
        if not entries:
            del ledger[key]

    # -------------------------------------------------------------------- reads

    def _write_anchor(self, seq: int, chain_hash: str) -> None:
        """Record the chain's high-water mark beside the log (atomic write)."""
        data = canonical_json({"seq": seq, "hash": chain_hash})
        fd, tmp = tempfile.mkstemp(dir=self._anchor_path.parent, prefix=".head-")
        try:
            with os.fdopen(fd, "wb") as handle:
                handle.write(data)
            os.replace(tmp, self._anchor_path)
        except BaseException:
            with contextlib.suppress(OSError):
                os.unlink(tmp)
            raise

    def _anchor_ok(self, seq: int, chain_hash: str) -> bool:
        """Whether the chain still reaches the anchor's high-water mark.

        The anchor may legitimately sit *behind* the chain (a crash between the
        insert and the anchor write), so it is a floor, not an equality check;
        it must never sit ahead of the chain, and the event it names must still
        carry the anchored hash. A missing anchor (a store predating this
        feature) is not a failure — only a corrupt one is.
        """
        try:
            data = self._anchor_path.read_bytes()
        except OSError:
            return True
        try:
            anchor = json.loads(data)
            anchor_seq, anchor_hash = anchor["seq"], anchor["hash"]
        except (ValueError, KeyError, TypeError):
            return False
        if anchor_seq == 0:
            return True
        if seq < anchor_seq:
            return False
        anchored = self.get_by_hash(anchor_hash)
        return anchored is not None and anchored.seq == anchor_seq

    def verify(self) -> bool:
        """Recompute every link and digest in seq order; False on any mismatch.

        Chain integrity only — it reads the log and the out-of-band head
        anchor, never the CAS (``Contract.verify(blobs=True)`` covers blob
        content). A missing middle row is caught by the seq check, a reordered
        one by the prev_hash chain, and a deleted tail by the anchor; a
        coordinated rewrite of both the log and its anchor is the deferred
        attestation boundary (T3).
        """
        prev_hash = ""
        expected_seq = 1
        last_seq = 0
        last_hash = ""
        for row in self._conn.execute(f"{_SELECT} ORDER BY seq"):
            seq, type_, payload_text, author, stored_prev, stored_hash, _ = row
            if seq != expected_seq or stored_prev != prev_hash:
                return False
            try:
                payload = json.loads(payload_text)
            except json.JSONDecodeError:
                return False
            if sha256_hex(_chaining_bytes(seq, type_, payload, stored_prev, author)) != stored_hash:
                return False
            prev_hash = stored_hash
            last_seq, last_hash = seq, stored_hash
            expected_seq += 1
        return self._anchor_ok(last_seq, last_hash)

    def events(self) -> Iterator[Event]:
        """All events in seq order."""
        for row in self._conn.execute(f"{_SELECT} ORDER BY seq"):
            yield self._to_event(row)

    def withdrawn(self) -> set[str]:
        """Every event hash a ``withdraw`` targets.

        Withdrawal is monotonic — a withdraw cannot itself be withdrawn — so
        every ``withdraw`` event's target is dead. This is the same set the
        fold calls ``dead``; the CLI asks the log once instead of rebuilding it
        at each call site.
        """
        return {
            event.payload["target"]
            for event in self.events()
            if event.type == EventType.WITHDRAW
        }

    def policy_preset(self) -> str:
        """The Trunk's current agent privilege preset (derived from the log)."""
        self._refresh_policy()
        return self._preset

    def may_write(self, author: str, type_: str, relation: str | None = None) -> bool:
        """Whether ``author`` may write this event under the current policy."""
        self._refresh_policy()
        return policy_decision(self._policy, author, type_, relation) == "allow"

    def head(self) -> Event | None:
        """The latest chained event, or None on an empty log."""
        row = self._conn.execute(f"{_SELECT} ORDER BY seq DESC LIMIT 1").fetchone()
        return self._to_event(row) if row else None

    def get_by_hash(self, event_hash: str) -> Event | None:
        row = self._conn.execute(f"{_SELECT} WHERE hash = ?", (event_hash,)).fetchone()
        return self._to_event(row) if row else None

    def event_at(self, seq: int) -> Event | None:
        """The event chained at ``seq``, or None if the log is shorter than that."""
        row = self._conn.execute(f"{_SELECT} WHERE seq = ?", (seq,)).fetchone()
        return self._to_event(row) if row else None

    @staticmethod
    def _to_event(row: tuple) -> Event:
        seq, type_, payload_text, author, prev_hash, chain_hash, created_at = row
        return Event(
            seq=seq,
            type=EventType(type_),
            payload=json.loads(payload_text),
            author=author,
            prev_hash=prev_hash,
            hash=chain_hash,
            created_at=created_at,
        )
