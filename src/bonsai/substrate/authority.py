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
is the accountability record, and the fold derives each content item's
origin/authority from it.

Per-Trunk policy (D85): a ``policy-set`` event, authored root/human (an agent's
is ``require-approval``), names an agent **preset** for the Trunk. The gate
derives its effective policy from the log — the latest ``policy-set`` wins, the
absence of one is ``suggestions`` (today's behavior) — and re-reads it, so a
long-lived consumer never runs on a stale, more-permissive policy. A preset is a
closed, register-defined transform of :data:`DEFAULT_POLICY`: it moves only the
``RELAXABLE_KEYS`` agent rows (``forbidden`` clears them, ``first-party`` allows
them), never the pinned rows — ``approval``, ``sensitivity-mark``, the
root-only sensitivity withdraw, and ``policy-set`` itself — and never any
``human``/``root`` row or the ``system`` mirror. ``first-party`` is sovereignty
over the agent's *own* writes: the gate refuses an agent ``withdraw`` or
``supersedes`` whose target was authored by anyone else (``target-not-owned``).
"""

from __future__ import annotations

from enum import StrEnum

from .events import EdgeRelation, EventType, FactKind, Preset

__all__ = [
    "DEFAULT_POLICY",
    "RELAXABLE_KEYS",
    "Actor",
    "Policy",
    "effective_policy",
    "may_write",
    "policy_decision",
]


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
    (Actor.ROOT, EventType.POLICY_SET): "allow",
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
    (Actor.HUMAN, EventType.POLICY_SET): "allow",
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
    # A value is observed state: the required cite keeps a proposal
    # evidence-bound. It is relaxable — queued under ``suggestions``, direct
    # under ``first-party``, cleared under ``forbidden``.
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.VALUE.value): "require-approval",
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.VALUE.value): "require-approval",
    # A choice is a commitment: an agent may *propose* one (queued), never
    # write it, and no preset lifts it (it is deliberately outside
    # RELAXABLE_KEYS below) — D87.
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.CHOICE.value): "require-approval",
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.CHOICE.value): "require-approval",
    (Actor.AGENT, EventType.POLICY_SET): "require-approval",
}

# The agent rows a preset may move. Everything else in DEFAULT_POLICY is pinned:
# a preset never touches ``human``/``root`` rows, the ``policy-set`` row, or the
# ``system`` mirror (which has no row — its authority is payload-conditional).
#
# This is the D68 relaxable set: the ten suggestion-shaped rows (which default
# to ``require-approval``) plus ``subtopic`` edges and ``withdraw`` (which
# default to forbidden). ``first-party`` lifts them to ``allow``; it does *not*
# hand an agent topic creation, the ``name`` registry, or a ``choice``, and the
# gate's ownership checks confine ``withdraw``/``supersedes`` to the agent's
# own writes.
#
# ``choice`` is deliberately **not** here (D87): an agent may propose one via the
# queue, but a commitment stays human, even in a first-party Trunk.
RELAXABLE_KEYS: tuple[tuple, ...] = (
    (Actor.AGENT, EventType.ARTIFACT_ARRIVED),
    (Actor.AGENT, EventType.BELIEF_ADDED),
    (Actor.AGENT, EventType.LINK),
    (Actor.AGENT, EventType.EDGE, EdgeRelation.SEE_ALSO.value),
    (Actor.AGENT, EventType.EDGE, EdgeRelation.SUBTOPIC.value),
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.MEMBERSHIP.value),
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.MEMBERSHIP.value),
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.TRACK.value),
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.TRACK.value),
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.VALUE.value),
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.VALUE.value),
    (Actor.AGENT, EventType.WITHDRAW),
)

#: The rows that move in one direction only: no preset lifts a choice to
#: ``allow`` (D87), but ``forbidden`` clears it all the same. A forbidden Trunk
#: promises no approvable agent content proposals (D85); leaving these pinned
#: would make a choice the one content proposal it still queues.
PROPOSAL_ONLY_KEYS: tuple[tuple, ...] = (
    (Actor.AGENT, EventType.FACT_ADDED, FactKind.CHOICE.value),
    (Actor.AGENT, EventType.FACT_REPLACED, FactKind.CHOICE.value),
)


def effective_policy(preset: str) -> Policy:
    """The effective policy under a named agent preset.

    ``suggestions`` is :data:`DEFAULT_POLICY` verbatim (the eight agent content
    rows stay ``require-approval``); ``first-party`` lifts them to ``allow``;
    ``forbidden`` clears them. The pinned rows — ``policy-set`` by an agent,
    ``approval``, ``sensitivity-mark``, and every human/root row — are outside
    both sets, so no preset moves them. :data:`PROPOSAL_ONLY_KEYS` moves one way
    only: ``forbidden`` clears it, no preset lifts it.
    """
    if preset not in (member.value for member in Preset):
        raise ValueError(f"unknown preset: {preset!r}")
    policy = dict(DEFAULT_POLICY)
    if preset == Preset.FORBIDDEN:
        for key in (*RELAXABLE_KEYS, *PROPOSAL_ONLY_KEYS):
            policy.pop(key, None)
    elif preset == Preset.FIRST_PARTY:
        for key in RELAXABLE_KEYS:
            policy[key] = "allow"
    # suggestions: leave the relaxable rows exactly as DEFAULT_POLICY sets them
    return policy


def policy_decision(
    policy: Policy, actor: str, type_: str, relation: str | None = None
) -> str | None:
    """The verdict under ``policy``: ``"allow"``, ``"require-approval"``, or None.

    None means forbidden — a missing key, an unknown actor, or an unknown event
    type. The gate passes its derived effective policy; callers that want the
    default ask for :data:`effective_policy` of ``"suggestions"``.
    """
    try:
        actor_ = Actor(actor)
        event_type = EventType(type_)
    except (TypeError, ValueError):
        return None
    if relation is not None:
        specific = policy.get((actor_, event_type, str(relation)))
        if specific is not None:
            return specific
    return policy.get((actor_, event_type))


def may_write(
    policy: Policy, actor: str, type_: str, relation: str | None = None
) -> bool:
    """True if the actor may author this event under ``policy``.

    The consumer-facing predicate for a caller that wants a yes/no answer. The
    gate itself calls :func:`policy_decision` instead, because it must tell
    *forbidden* from *require-approval* — an agent suggestion and a write no one
    may make are refused for different reasons.
    """
    return policy_decision(policy, actor, type_, relation) == "allow"
