"""The authority ladder and the default write policy.

Actors are ordered root > human > agent. The policy maps ``(actor, event
type)`` — plus a discriminator for edges (the relation) and facts (the kind) —
to ``"allow"`` or ``"require-approval"``. A missing key is forbidden.

``system`` is a side-channel identity *outside* that ladder: not a person and
not a model, with exactly one capability (mirror a tracked source). It has no
row here because its authority is payload-conditional; the gate's stateful
layer enforces it (``Log._mirror_check``).

An agent write that maps to ``require-approval`` is rejected and recorded as a
``rejected-claim`` proposal (T1). A human or root approves a proposal by
writing an ``approval`` event that links it to the accepted event; the approval
is audit-only and never enters the fold.
"""

from __future__ import annotations

from enum import StrEnum

from .events import EdgeRelation, EventType, FactKind

__all__ = ["DEFAULT_POLICY", "Actor", "Policy", "may_write", "policy_decision"]


class Actor(StrEnum):
    ROOT = "root"
    HUMAN = "human"
    AGENT = "agent"
    SYSTEM = "system"  # the mechanical mirror; outside the trust ladder


# Keys are (actor, event_type) for type-wide rules, or
# (actor, event_type, discriminator) — the discriminator being an
# EdgeRelation value or a FactKind value. Missing key = forbidden.
Policy = dict[tuple, str]


DEFAULT_POLICY: Policy = {
    # root — everything a human can. Withdrawing a sensitivity-mark is also
    # root-only, but that carve-out needs the *target*, so it is enforced in
    # log.append, not here.
    (Actor.ROOT, EventType.BELIEF_ADDED): "allow",
    (Actor.ROOT, EventType.APPROVAL): "allow",
    (Actor.ROOT, EventType.EDGE): "allow",
    (Actor.ROOT, EventType.ARTIFACT_ARRIVED): "allow",
    (Actor.ROOT, EventType.FACT_ADDED): "allow",
    (Actor.ROOT, EventType.FACT_REPLACED): "allow",
    (Actor.ROOT, EventType.LINK): "allow",
    (Actor.ROOT, EventType.SENSITIVITY_MARK): "allow",
    (Actor.ROOT, EventType.TOPIC_CREATE): "allow",
    (Actor.ROOT, EventType.WITHDRAW): "allow",
    # human — the full first-party set
    (Actor.HUMAN, EventType.BELIEF_ADDED): "allow",
    (Actor.HUMAN, EventType.APPROVAL): "allow",
    (Actor.HUMAN, EventType.EDGE): "allow",
    (Actor.HUMAN, EventType.ARTIFACT_ARRIVED): "allow",
    (Actor.HUMAN, EventType.FACT_ADDED): "allow",
    (Actor.HUMAN, EventType.FACT_REPLACED): "allow",
    (Actor.HUMAN, EventType.LINK): "allow",
    (Actor.HUMAN, EventType.SENSITIVITY_MARK): "allow",
    (Actor.HUMAN, EventType.TOPIC_CREATE): "allow",
    (Actor.HUMAN, EventType.WITHDRAW): "allow",
    # agent — suggestions only, and every one is gated in v1 (reject and
    # record). An agent may propose an artifact of any kind and have it
    # reviewed like any other suggestion. Subtopic edges and all other agent
    # writes fall through to forbidden. rejected-claim is written only by the
    # gate itself.
    (Actor.AGENT, EventType.ARTIFACT_ARRIVED): "require-approval",
    (Actor.AGENT, EventType.BELIEF_ADDED): "require-approval",
    (Actor.AGENT, EventType.LINK): "require-approval",
    (Actor.AGENT, EventType.EDGE, EdgeRelation.SEE_ALSO.value): "require-approval",
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.MEMBERSHIP.value): "require-approval",
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.MEMBERSHIP.value): "require-approval",
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.TRACK.value): "require-approval",
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.TRACK.value): "require-approval",
}


def policy_decision(actor: str, type_: str, relation: str | None = None) -> str | None:
    """The policy verdict: ``"allow"``, ``"require-approval"``, or None (forbidden)."""
    try:
        actor_ = Actor(actor)
        event_type = EventType(type_)
    except (TypeError, ValueError):
        return None
    if relation is not None:
        specific = DEFAULT_POLICY.get((actor_, event_type, str(relation)))
        if specific is not None:
            return specific
    return DEFAULT_POLICY.get((actor_, event_type))


def may_write(actor: str, type_: str, relation: str | None = None) -> bool:
    """True if the actor may author this event under the default policy.

    The consumer-facing predicate for a caller that wants a yes/no answer. The
    gate itself calls :func:`policy_decision` instead, because it must tell
    *forbidden* from *require-approval* — an agent suggestion and a write no one
    may make are refused for different reasons.
    """
    return policy_decision(actor, type_, relation) == "allow"
