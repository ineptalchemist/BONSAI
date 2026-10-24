"""Tests for bonsai.authority — the ladder and the default policy."""

from bonsai.substrate.authority import may_write, policy_decision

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
)


def test_human_may_write_first_party_events():
    for type_ in FIRST_PARTY_TYPES:
        assert may_write("human", type_) is True


def test_root_covers_human():
    for type_ in FIRST_PARTY_TYPES:
        assert may_write("root", type_) is True


def test_agent_gated_events():
    assert policy_decision("agent", "artifact-arrived") == "require-approval"
    assert policy_decision("agent", "belief-added") == "require-approval"
    assert policy_decision("agent", "link") == "require-approval"
    assert policy_decision("agent", "edge", "see-also") == "require-approval"
    assert policy_decision("agent", "fact-added", "membership") == "require-approval"
    assert policy_decision("agent", "fact-replaced", "membership") == "require-approval"


def test_agent_forbidden_events():
    assert policy_decision("agent", "edge", "subtopic") is None
    assert policy_decision("agent", "fact-added", "value") is None
    assert policy_decision("agent", "fact-added", "decision") is None
    assert policy_decision("agent", "topic-create") is None
    assert policy_decision("agent", "withdraw") is None
    assert policy_decision("agent", "sensitivity-mark") is None


def test_unknown_actor_or_type_forbidden():
    assert policy_decision("mallory", "belief-added") is None
    assert policy_decision("human", "promote") is None
    assert may_write("mallory", "belief-added") is False


def test_relationless_lookup_falls_back_to_type_wide_rule():
    # human edges are type-wide allowed; agent edges are relation-specific.
    assert policy_decision("human", "edge", "subtopic") == "allow"
    assert policy_decision("human", "edge", "see-also") == "allow"
    assert policy_decision("agent", "edge") is None


def test_agent_track_facts_are_gated():
    # Tracking is membership-shaped: an agent may propose, a human approves.
    assert policy_decision("agent", "fact-added", "track") == "require-approval"
    assert policy_decision("agent", "fact-replaced", "track") == "require-approval"


def test_system_is_outside_the_policy_map():
    # The mirror's one capability is payload-conditional (a live track fact plus
    # the kind guard), so it lives in the gate's stateful layer, not this static
    # map. `may_write` stays the unconditional predicate.
    assert policy_decision("system", "artifact-arrived") is None
    assert policy_decision("system", "belief-added") is None
    assert policy_decision("system", "fact-added", "track") is None
    assert may_write("system", "artifact-arrived") is False
