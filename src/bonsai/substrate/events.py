"""The twelve-event vocabulary and its structural validation.

Every event is a dict ``{"type": ..., "payload": {...}}``; ``author`` travels
separately (an argument to ``log.append``, and a log column — not payload
data). Payloads are JSON-native: spans are plain pointer objects
``{"hash", "offset", "length"}`` so a payload can be canonically serialized
and chained as-is.

``validate_event`` is payload-only and stateless: the structural tier of the
write-gate. Each failure carries both a message and the reject reason it maps
to, so the gate records a specific code (``fact-value-requires-cites``,
``withdraw-reason-required``) instead of collapsing every structural failure to
``invalid-payload`` — one source of truth for the rule *and* its code.
Everything that needs the CAS or accumulated log state — authority,
resolvability, cycles — is decided in ``log.append``.
"""

from __future__ import annotations

import math
from collections.abc import Callable
from dataclasses import dataclass
from enum import StrEnum

from .identity import canonical_json, is_digest, sha256_hex

__all__ = [
    "CONTENT_EVENT_TYPES",
    "NOTE_MAX",
    "ApprovalRole",
    "ArtifactKind",
    "EdgeRelation",
    "EventType",
    "FactKind",
    "LinkRelation",
    "Preset",
    "RejectReason",
    "ValidationError",
    "WithdrawReason",
    "content_id",
    "identity_projection",
    "primary_reason",
    "validate_event",
]


class EventType(StrEnum):
    ARTIFACT_ARRIVED = "artifact-arrived"
    APPROVAL = "approval"
    BELIEF_ADDED = "belief-added"
    FACT_ADDED = "fact-added"
    FACT_REPLACED = "fact-replaced"
    LINK = "link"
    EDGE = "edge"
    WITHDRAW = "withdraw"
    REJECTED_CLAIM = "rejected-claim"
    SENSITIVITY_MARK = "sensitivity-mark"
    TOPIC_CREATE = "topic-create"
    POLICY_SET = "policy-set"


class ArtifactKind(StrEnum):
    SOURCE = "source"
    NOTE = "note"
    DECISION = "decision"
    SCHEMA = "schema"


class FactKind(StrEnum):
    VALUE = "value"
    #: Keyed *chosen* state (D87): a commitment we made, with its reasoning
    #: inline. Unlike ``value`` (observed state, cite-required), a choice
    #: requires ``reasonText`` and takes optional cites.
    CHOICE = "choice"
    #: Retired from the write vocabulary (D86). Kept as a **read alias** so a
    #: historical log still folds; the validator refuses a new write naming it.
    #: Decisions are artifacts (documents); an inline keyed choice is ``choice``.
    DECISION = "decision"
    MEMBERSHIP = "membership"
    NAME = "name"
    TRACK = "track"


class LinkRelation(StrEnum):
    SUPPORTS = "supports"
    CONTRADICTS = "contradicts"


class EdgeRelation(StrEnum):
    SUBTOPIC = "subtopic"
    SEE_ALSO = "see-also"


class WithdrawReason(StrEnum):
    REPLACED = "replaced"
    FALSE = "false"


class Preset(StrEnum):
    """A named agent privilege level a Trunk may adopt (D85).

    The vocabulary is a closed, register-defined set: a policy event can only
    *name* a preset; the gate's code and the decision register own what each one
    means. ``forbidden`` < ``suggestions`` < ``first-party``.
    """

    FORBIDDEN = "forbidden"
    SUGGESTIONS = "suggestions"
    FIRST_PARTY = "first-party"


class ApprovalRole(StrEnum):
    """The approver's attestation about the accepted content.

    ``approver`` (the default) approves the proposal verbatim. ``coauthor``
    attests that the human edited the content, so the accepted bytes differ
    from the proposed ones and the item's origin becomes ``co-authored``.
    """

    APPROVER = "approver"
    COAUTHOR = "coauthor"


#: The content tiers co-authorship and batch approval cover. Links, edges,
#: memberships, tracks, and authority/mechanism events are never content.
CONTENT_EVENT_TYPES: tuple[EventType, ...] = (
    EventType.ARTIFACT_ARRIVED,
    EventType.BELIEF_ADDED,
    EventType.FACT_ADDED,
    EventType.FACT_REPLACED,
)

#: The cap on an approval's free-text attestation.
NOTE_MAX = 200


class RejectReason(StrEnum):
    """Why the gate refused a write (the stable, recorded code)."""

    UNKNOWN_TYPE = "unknown-type"
    MISSING_AUTHOR = "missing-author"
    INVALID_PAYLOAD = "invalid-payload"
    CONTENT_MISSING = "content-missing"
    SUPERSEDES_SELF = "supersedes-self"
    FACT_VALUE_REQUIRES_CITES = "fact-value-requires-cites"
    FACT_KIND_RETIRED = "fact-kind-retired"
    FACT_CHOICE_REQUIRES_REASON = "fact-choice-requires-reason"
    CITES_UNRESOLVABLE = "cites-unresolvable"
    CLAIM_UNRESOLVABLE = "claim-unresolvable"
    TARGET_UNRESOLVABLE = "target-unresolvable"
    TOPIC_MISSING = "topic-missing"
    SUBTOPIC_CYCLE = "subtopic-cycle"
    WITHDRAW_TARGET_MISSING = "withdraw-target-missing"
    WITHDRAW_TARGET_INVALID = "withdraw-target-invalid"
    WITHDRAW_REASON_REQUIRED = "withdraw-reason-required"
    TARGET_NOT_OWNED = "target-not-owned"
    SCAR_CONFLICT = "scar-conflict"
    RESCINDS_TARGET_MISSING = "rescinds-target-missing"
    RESCINDS_TARGET_NOT_SCARRED = "rescinds-target-not-scarred"
    RESCINDS_CONTENT_MISMATCH = "rescinds-content-mismatch"
    RESCINDS_NOT_LATEST = "rescinds-not-latest"
    APPROVAL_REQUIRED = "approval-required"
    APPROVAL_PROPOSAL_MISSING = "approval-proposal-missing"
    APPROVAL_PROPOSAL_INVALID = "approval-proposal-invalid"
    APPROVAL_EVENT_INVALID = "approval-event-invalid"
    APPROVAL_EVENT_CLAIMED = "approval-event-claimed"
    APPROVAL_LINEAGE_STALE = "approval-lineage-stale"
    APPROVAL_BATCH_CONFLICT = "approval-batch-conflict"
    FORBIDDEN = "forbidden"


@dataclass(frozen=True)
class ValidationError:
    """A structural failure: a human message and the reject code it maps to."""

    message: str
    reason: RejectReason = RejectReason.INVALID_PAYLOAD


def _add(
    errors: list[ValidationError],
    message: str,
    reason: RejectReason = RejectReason.INVALID_PAYLOAD,
) -> None:
    errors.append(ValidationError(message, reason))


def primary_reason(errors: list[ValidationError]) -> RejectReason:
    """The most specific reject code among ``errors`` (generic is the fallback)."""
    for error in errors:
        if error.reason is not RejectReason.INVALID_PAYLOAD:
            return error.reason
    return RejectReason.INVALID_PAYLOAD


def _is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _is_scalar(value: object) -> bool:
    """A JSON scalar: null, string, boolean, integer, or a *finite* float.

    Non-finite floats (NaN, ±Infinity) are excluded: RFC 8259 has no such
    literals, so accepting one would chain a bare ``NaN`` token that no strict
    reader can parse.
    """
    if value is None or isinstance(value, (str, bool)):
        return True
    if isinstance(value, int):
        return True
    return isinstance(value, float) and math.isfinite(value)


def _digest_field(
    payload: dict, key: str, errors: list[ValidationError], required: bool = True
) -> None:
    if key not in payload:
        if required:
            _add(errors, f"{key} is required")
        return
    if not is_digest(payload[key]):
        _add(errors, f"{key} must be a 64-hex sha256 digest")


def _str_field(
    payload: dict,
    key: str,
    errors: list[ValidationError],
    required: bool = True,
    nonempty: bool = True,
) -> None:
    if key not in payload:
        if required:
            _add(errors, f"{key} is required")
        return
    value = payload[key]
    if not isinstance(value, str):
        _add(errors, f"{key} must be a string")
    elif nonempty and not value:
        _add(errors, f"{key} must be a non-empty string")


def _int_field(
    payload: dict, key: str, errors: list[ValidationError], required: bool = True
) -> None:
    if key not in payload:
        if required:
            _add(errors, f"{key} is required")
        return
    if not _is_int(payload[key]):
        _add(errors, f"{key} must be an integer")


def _enum_field(
    payload: dict,
    key: str,
    enum_cls: type[StrEnum],
    errors: list[ValidationError],
    required: bool = True,
) -> None:
    if key not in payload:
        if required:
            _add(errors, f"{key} is required")
        return
    try:
        enum_cls(payload[key])
    except (TypeError, ValueError):
        choices = ", ".join(member.value for member in enum_cls)
        _add(errors, f"{key} must be one of: {choices}")


def _pointer_errors(obj: object) -> list[str]:
    if not isinstance(obj, dict):
        return ["must be a pointer object {hash, offset, length}"]
    if set(obj) != {"hash", "offset", "length"}:
        return ["must have exactly the keys: hash, offset, length"]
    errors: list[str] = []
    if not is_digest(obj["hash"]):
        errors.append("hash must be a 64-hex sha256 digest")
    if not _is_int(obj["offset"]) or obj["offset"] < 0:
        errors.append("offset must be a non-negative integer")
    if not _is_int(obj["length"]) or obj["length"] < 0:
        errors.append("length must be a non-negative integer")
    return errors


def identity_projection(type_: str | EventType, payload: dict) -> dict:
    """The fields that make two events *the same record* (never editable).

    A co-authored edit may change the content but not the identity: an artifact
    keeps its source URI and its lineage declaration, a belief keeps its
    supersedes/rescinds pointers, a fact keeps its claim key and kind. A
    ``rekind`` arrival (an artifact with no ``source_uri``) has no document
    identity beyond its bytes, so its digest is the identity — and therefore it
    can never be co-authored.
    """
    try:
        event_type = EventType(type_)
    except (TypeError, ValueError):
        return {}
    if event_type == EventType.ARTIFACT_ARRIVED:
        if not payload.get("source_uri"):
            return {"sha256": payload.get("sha256")}
        return {
            "source_uri": payload.get("source_uri"),
            "supersedes": payload.get("supersedes"),
        }
    if event_type == EventType.BELIEF_ADDED:
        return {
            "supersedes": payload.get("supersedes"),
            "rescinds": payload.get("rescinds"),
        }
    if event_type in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
        return {"claim": payload.get("claim"), "kind": payload.get("kind")}
    return {}


def content_id(type_: str | EventType, payload: dict) -> str:
    """The type's content digest: exactly what an edit must change.

    Artifacts and beliefs hash their CAS bytes; a fact hashes its editable
    triple (value, reasonText, cites), mirroring the fold's keying; anything
    else falls back to the whole canonical payload.
    """
    try:
        event_type = EventType(type_)
    except (TypeError, ValueError):
        return sha256_hex(canonical_json(payload))
    if event_type in (EventType.ARTIFACT_ARRIVED, EventType.BELIEF_ADDED):
        return str(payload.get("sha256", ""))
    if event_type in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
        return sha256_hex(
            canonical_json(
                {
                    "value": payload.get("value"),
                    "reasonText": payload.get("reasonText"),
                    "cites": payload.get("cites"),
                }
            )
        )
    return sha256_hex(canonical_json(payload))


def _validate_artifact_arrived(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _digest_field(payload, "sha256", errors)
    _int_field(payload, "size", errors, required=False)
    _str_field(payload, "mime", errors, required=False, nonempty=False)
    _str_field(payload, "source_uri", errors, required=False, nonempty=False)
    _enum_field(payload, "kind", ArtifactKind, errors, required=False)
    _digest_field(payload, "supersedes", errors, required=False)
    return errors


def _validate_belief_added(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _digest_field(payload, "sha256", errors)
    _digest_field(payload, "supersedes", errors, required=False)
    # A declared reversal of a refuted scar. Structural shape only; whether the
    # target is scarred and whether the prose matches are stateful gate checks.
    _digest_field(payload, "rescinds", errors, required=False)
    return errors


def _validate_fact(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _str_field(payload, "claim", errors)
    kind: FactKind | None = None
    if "kind" not in payload:
        _add(errors, "kind is required")
    else:
        try:
            kind = FactKind(payload["kind"])
        except (TypeError, ValueError):
            _add(errors, "kind must be one of: value, choice, membership, name, track")
        if kind is FactKind.DECISION:
            _add(
                errors,
                "decision is retired (D86): use a decision artifact, or a "
                "choice fact with a reason",
                RejectReason.FACT_KIND_RETIRED,
            )
    if "value" not in payload:
        _add(errors, "value is required")
    elif isinstance(payload["value"], float) and not math.isfinite(payload["value"]):
        _add(errors, "value must be finite: NaN and Infinity are not valid JSON")
    elif not _is_scalar(payload["value"]):
        _add(errors, "value must be a JSON scalar")
    if kind is FactKind.VALUE and not payload.get("cites"):
        _add(
            errors,
            "cites is required (non-empty) for a value fact",
            RejectReason.FACT_VALUE_REQUIRES_CITES,
        )
    if kind is FactKind.CHOICE:
        reason = payload.get("reasonText")
        if not isinstance(reason, str) or not reason.strip():
            _add(
                errors,
                "reasonText is required (non-empty) for a choice fact",
                RejectReason.FACT_CHOICE_REQUIRES_REASON,
            )
    elif "reasonText" in payload:
        # Inline reasoning belongs to a choice; a value's "why" is its cites.
        _add(errors, "reasonText is only valid on a choice fact")
    if "cites" in payload:
        cites = payload["cites"]
        if not isinstance(cites, list):
            _add(errors, "cites must be a list of pointers")
        else:
            for index, obj in enumerate(cites):
                _add_pointer_errors(errors, obj, f"cites[{index}]")
    return errors


def _validate_link(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _digest_field(payload, "claim", errors)
    if "target" not in payload:
        _add(errors, "target is required")
    else:
        _add_pointer_errors(errors, payload["target"], "target")
    _enum_field(payload, "relation", LinkRelation, errors)
    return errors


def _validate_edge(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _str_field(payload, "from", errors)
    _str_field(payload, "to", errors)
    _enum_field(payload, "relation", EdgeRelation, errors)
    return errors


def _validate_withdraw(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _digest_field(payload, "target", errors)
    if "reason" not in payload:
        _add(errors, "reason is required", RejectReason.WITHDRAW_REASON_REQUIRED)
    else:
        _enum_field(payload, "reason", WithdrawReason, errors)
    _str_field(payload, "reasonText", errors, required=False, nonempty=False)
    return errors


def _validate_approval(payload: dict) -> list[ValidationError]:
    # An approval is the one payload where a smuggled field *is* a provenance
    # claim, so it refuses unknown keys (like a policy-set).
    errors: list[ValidationError] = []
    extra = set(payload) - {"proposal", "event", "role", "batch", "batch_size", "note"}
    if extra:
        _add(errors, f"payload has unexpected key(s): {', '.join(sorted(extra))}")
    _digest_field(payload, "proposal", errors)
    _digest_field(payload, "event", errors)
    _enum_field(payload, "role", ApprovalRole, errors, required=False)
    if ("batch" in payload) != ("batch_size" in payload):
        _add(errors, "batch and batch_size must be given together")
    _digest_field(payload, "batch", errors, required=False)
    if "batch_size" in payload:
        _int_field(payload, "batch_size", errors)
        if _is_int(payload["batch_size"]) and payload["batch_size"] <= 0:
            _add(errors, "batch_size must be a positive integer")
    if "note" in payload:
        _str_field(payload, "note", errors, nonempty=False)
        if isinstance(payload["note"], str) and len(payload["note"]) > NOTE_MAX:
            _add(errors, f"note must be at most {NOTE_MAX} characters")
    return errors


def _validate_rejected_claim(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    if "event" not in payload:
        _add(errors, "event is required")
    elif not isinstance(payload["event"], dict):
        _add(errors, "event must be a dict (the refused event as submitted)")
    _str_field(payload, "author", errors, nonempty=False)
    _str_field(payload, "reason", errors)
    return errors


def _validate_sensitivity_mark(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _digest_field(payload, "target", errors)
    _str_field(payload, "level", errors, required=False, nonempty=False)
    return errors


def _validate_topic_create(payload: dict) -> list[ValidationError]:
    errors: list[ValidationError] = []
    _str_field(payload, "id", errors)
    _str_field(payload, "name", errors, required=False, nonempty=False)
    if "name" in payload and payload.get("name") == payload.get("id"):
        _add(errors, "id and name must differ")
    return errors


def _validate_policy_set(payload: dict) -> list[ValidationError]:
    # Unlike the other payloads, an authority event refuses extra keys: there is
    # no smuggling a note or reason into the record of who may write what.
    errors: list[ValidationError] = []
    extra = set(payload) - {"agent"}
    if extra:
        _add(errors, f"payload has unexpected key(s): {', '.join(sorted(extra))}")
    if "agent" not in payload:
        _add(errors, "agent is required")
    else:
        _enum_field(payload, "agent", Preset, errors)
    return errors


def _add_pointer_errors(
    errors: list[ValidationError], obj: object, prefix: str
) -> None:
    for message in _pointer_errors(obj):
        _add(errors, f"{prefix} {message}")


_VALIDATORS: dict[EventType, Callable[[dict], list[ValidationError]]] = {
    EventType.ARTIFACT_ARRIVED: _validate_artifact_arrived,
    EventType.APPROVAL: _validate_approval,
    EventType.BELIEF_ADDED: _validate_belief_added,
    EventType.FACT_ADDED: _validate_fact,
    EventType.FACT_REPLACED: _validate_fact,
    EventType.LINK: _validate_link,
    EventType.EDGE: _validate_edge,
    EventType.WITHDRAW: _validate_withdraw,
    EventType.REJECTED_CLAIM: _validate_rejected_claim,
    EventType.SENSITIVITY_MARK: _validate_sensitivity_mark,
    EventType.TOPIC_CREATE: _validate_topic_create,
    EventType.POLICY_SET: _validate_policy_set,
}


def validate_event(type_: str, payload: dict) -> list[ValidationError]:
    """Structural (payload-only) validation; an empty list means valid.

    Never touches the CAS or log state — resolvability, cycles, and authority
    are the stateful tier of the gate in ``log.Log.append``. Each error carries
    the reject code the gate should record (see :func:`primary_reason`).
    """
    if not isinstance(payload, dict):
        return [ValidationError("payload must be a dict")]
    try:
        event_type = EventType(type_)
    except (TypeError, ValueError):
        return [ValidationError(f"unknown event type: {type_!r}")]
    return _VALIDATORS[event_type](payload)
