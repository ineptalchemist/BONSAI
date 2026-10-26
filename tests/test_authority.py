"""Tests for bonsai.authority — the ladder, the default policy, and presets."""

from bonsai.substrate.authority import (
    DEFAULT_POLICY,
    Actor,
    effective_policy,
    may_write,
    policy_decision,
)
from bonsai.substrate.events import EventType, Preset

FIRST_PARTY_TYPES = (
    "belief-added",
    "edge",
    "artifact-arrived",
    "fact-added",
    "fact-replaced",
    "link",
    "sensitivity-mark",
    "topic-create",
    "withdraw",
    "policy-set",
)


def test_human_may_write_first_party_events():
    for type_ in FIRST_PARTY_TYPES:
        assert may_write(DEFAULT_POLICY, "human", type_) is True


def test_root_covers_human():
    for type_ in FIRST_PARTY_TYPES:
        assert may_write(DEFAULT_POLICY, "root", type_) is True


def test_agent_gated_events():
    assert policy_decision(DEFAULT_POLICY, "agent", "artifact-arrived") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "belief-added") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "link") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "edge", "see-also") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-added", "membership") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-replaced", "membership") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-added", "value") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-replaced", "value") == "require-approval"


def test_agent_forbidden_events():
    assert policy_decision(DEFAULT_POLICY, "agent", "edge", "subtopic") is None
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-added", "decision") is None
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-added", "name") is None
    assert policy_decision(DEFAULT_POLICY, "agent", "topic-create") is None
    assert policy_decision(DEFAULT_POLICY, "agent", "withdraw") is None
    assert policy_decision(DEFAULT_POLICY, "agent", "sensitivity-mark") is None


def test_unknown_actor_or_type_forbidden():
    assert policy_decision(DEFAULT_POLICY, "mallory", "belief-added") is None
    assert policy_decision(DEFAULT_POLICY, "human", "promote") is None
    assert may_write(DEFAULT_POLICY, "mallory", "belief-added") is False


def test_relationless_lookup_falls_back_to_type_wide_rule():
    # human edges are type-wide allowed; agent edges are relation-specific.
    assert policy_decision(DEFAULT_POLICY, "human", "edge", "subtopic") == "allow"
    assert policy_decision(DEFAULT_POLICY, "human", "edge", "see-also") == "allow"
    assert policy_decision(DEFAULT_POLICY, "agent", "edge") is None


def test_agent_track_facts_are_gated():
    # Tracking is membership-shaped: an agent may propose, a human approves.
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-added", "track") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "agent", "fact-replaced", "track") == "require-approval"


def test_agent_policy_set_is_a_proposal():
    # An agent never sets policy directly — it is pinned to require-approval.
    assert policy_decision(DEFAULT_POLICY, "agent", "policy-set") == "require-approval"
    assert policy_decision(DEFAULT_POLICY, "human", "policy-set") == "allow"
    assert policy_decision(DEFAULT_POLICY, "root", "policy-set") == "allow"


def test_system_is_outside_the_policy_map():
    # The mirror's one capability is payload-conditional (a live track fact plus
    # the kind guard), so it lives in the gate's stateful layer, not this static
    # map. `may_write` stays the unconditional predicate.
    assert policy_decision(DEFAULT_POLICY, "system", "artifact-arrived") is None
    assert policy_decision(DEFAULT_POLICY, "system", "belief-added") is None
    assert policy_decision(DEFAULT_POLICY, "system", "fact-added", "track") is None
    assert may_write(DEFAULT_POLICY, "system", "artifact-arrived") is False


def test_default_agent_column_is_frozen():
    # A literal snapshot, independent of effective_policy(): changing a row in
    # DEFAULT_POLICY must fail here, not silently redefine "suggestions".
    expected = {
        (Actor.AGENT, EventType.ARTIFACT_ARRIVED): "require-approval",
        (Actor.AGENT, EventType.BELIEF_ADDED): "require-approval",
        (Actor.AGENT, EventType.LINK): "require-approval",
        (Actor.AGENT, EventType.EDGE, "see-also"): "require-approval",
        (Actor.AGENT, EventType.FACT_ADDED, "membership"): "require-approval",
        (Actor.AGENT, EventType.FACT_REPLACED, "membership"): "require-approval",
        (Actor.AGENT, EventType.FACT_ADDED, "track"): "require-approval",
        (Actor.AGENT, EventType.FACT_REPLACED, "track"): "require-approval",
        (Actor.AGENT, EventType.FACT_ADDED, "value"): "require-approval",
        (Actor.AGENT, EventType.FACT_REPLACED, "value"): "require-approval",
        (Actor.AGENT, EventType.FACT_ADDED, "choice"): "require-approval",
        (Actor.AGENT, EventType.FACT_REPLACED, "choice"): "require-approval",
        (Actor.AGENT, EventType.POLICY_SET): "require-approval",
    }
    actual = {key: value for key, value in DEFAULT_POLICY.items() if key[0] is Actor.AGENT}
    assert actual == expected


def test_effective_policy_does_not_mutate_the_default():
    before = dict(DEFAULT_POLICY)
    effective_policy(Preset.FIRST_PARTY)
    effective_policy(Preset.FORBIDDEN)
    assert DEFAULT_POLICY == before
