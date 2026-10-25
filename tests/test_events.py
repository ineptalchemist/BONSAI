"""Tests for bonsai.events — the twelve-event model and structural validation."""

from bonsai.substrate.events import EventType, validate_event
from bonsai.substrate.identity import sha256_hex

H = sha256_hex(b"some blob")


def _pointer(offset: int = 0, length: int = 1) -> dict:
    return {"hash": H, "offset": offset, "length": length}


VALID: dict[str, dict] = {
    "artifact-arrived": {
        "sha256": H,
        "size": 10,
        "mime": "text/plain",
        "source_uri": "file:///somewhere",
        "kind": "decision",
    },
    "approval": {"proposal": H, "event": H},
    "belief-added": {"sha256": H},
    "fact-added": {"claim": "some.key", "kind": "name", "value": "chose X"},
    "fact-replaced": {"claim": "some.key", "kind": "value", "value": 1, "cites": [_pointer()]},
    "link": {"claim": H, "target": _pointer(), "relation": "supports"},
    "edge": {"from": "topic-a", "to": "topic-b", "relation": "subtopic"},
    "withdraw": {"target": H, "reason": "false", "reasonText": "was wrong"},
    "rejected-claim": {
        "event": {"type": "belief-added", "payload": {"sha256": H}},
        "author": "agent",
        "reason": "approval-required",
    },
    "sensitivity-mark": {"target": H, "level": "high"},
    "topic-create": {"id": "topic-a", "name": "Topic A"},
    "policy-set": {"agent": "first-party"},
}


def test_valid_event_validation():
    for type_, payload in VALID.items():
        assert validate_event(type_, payload) == []


def test_model_covers_all_types():
    assert set(VALID) == {member.value for member in EventType}


def test_unknown_type_rejected():
    assert validate_event("bogus", {}) != []


def test_non_dict_payload_rejected():
    assert validate_event("edge", "junk") != []


def test_missing_required_fields():
    assert validate_event("belief-added", {}) != []
    assert validate_event("fact-added", {"kind": "name", "value": 1}) != []
    assert validate_event("edge", {"from": "a", "relation": "subtopic"}) != []
    assert validate_event("topic-create", {}) != []
    assert validate_event("topic-create", {"id": ""}) != []


def test_bad_digest_shapes():
    assert validate_event("artifact-arrived", {"sha256": "xyz"}) != []
    assert validate_event("withdraw", {"target": "A" * 64, "reason": "false"}) != []
    assert validate_event("link", {"claim": "short", "target": _pointer(), "relation": "supports"}) != []


def test_fact_value_requires_nonempty_cites():
    base = {"claim": "k", "kind": "value", "value": 1}
    assert validate_event("fact-added", base) != []
    assert validate_event("fact-added", {**base, "cites": []}) != []
    assert validate_event("fact-added", {**base, "cites": [_pointer()]}) == []


def test_bad_cites_pointer():
    base = {"claim": "k", "kind": "value", "value": 1}
    assert validate_event("fact-added", {**base, "cites": "nope"}) != []
    assert validate_event("fact-added", {**base, "cites": [{"hash": H}]}) != []
    assert validate_event("fact-added", {**base, "cites": [_pointer(offset=-1)]}) != []
    assert validate_event("fact-added", {**base, "cites": [{"hash": H, "offset": 0, "length": 1, "extra": 1}]}) != []


def test_bad_enums():
    assert validate_event("link", {"claim": H, "target": _pointer(), "relation": "dunno"}) != []
    assert validate_event("edge", {"from": "a", "to": "b", "relation": "parent"}) != []
    assert validate_event("withdraw", {"target": H, "reason": "maybe"}) != []
    assert validate_event("fact-added", {"claim": "k", "kind": "slot", "value": 1}) != []


def test_withdraw_reason_required():
    assert validate_event("withdraw", {"target": H}) != []


def test_topic_id_differs_from_name():
    assert validate_event("topic-create", {"id": "t1", "name": "t1"}) != []
    assert validate_event("topic-create", {"id": "t1", "name": "Other"}) == []
    assert validate_event("topic-create", {"id": "t1"}) == []


def test_value_must_be_scalar():
    assert validate_event("fact-added", {"claim": "k", "kind": "name", "value": ["list"]}) != []
    assert validate_event("fact-added", {"claim": "k", "kind": "name", "value": None}) == []


def test_value_must_be_finite():
    for bad in (float("nan"), float("inf"), float("-inf")):
        errors = validate_event("fact-added", {"claim": "k", "kind": "name", "value": bad})
        assert errors, bad
        assert any("finite" in error.message for error in errors)
    # a finite float and an integer are still accepted
    assert validate_event("fact-added", {"claim": "k", "kind": "name", "value": 1.5}) == []
    assert validate_event("fact-added", {"claim": "k", "kind": "name", "value": 2}) == []


def test_decision_fact_kind_is_retired():
    """D86: `decision` stays readable but is refused as a new write."""
    errors = validate_event("fact-added", {"claim": "k", "kind": "decision", "value": "x"})
    assert errors
    assert any(error.reason.value == "fact-kind-retired" for error in errors)


def test_choice_fact_requires_a_reason():
    """D87: a choice is keyed chosen state; the reasoning is mandatory."""
    ok = {"claim": "k", "kind": "choice", "value": "x", "reasonText": "because y"}
    assert validate_event("fact-added", ok) == []
    assert validate_event("fact-added", {**ok, "cites": [_pointer()]}) == []
    assert validate_event("fact-replaced", ok) == []

    missing = {key: value for key, value in ok.items() if key != "reasonText"}
    errors = validate_event("fact-added", missing)
    assert errors
    assert any(e.reason.value == "fact-choice-requires-reason" for e in errors)

    assert validate_event("fact-added", {**ok, "reasonText": ""}) != []
    assert validate_event("fact-added", {**ok, "reasonText": None}) != []
    # inline reasoning belongs only to a choice
    assert validate_event(
        "fact-added", {"claim": "k", "kind": "name", "value": "x", "reasonText": "y"}
    ) != []


def test_specific_reject_reasons_surface():
    from bonsai.substrate.events import RejectReason, primary_reason

    reason = primary_reason(
        validate_event("withdraw", {"target": H})  # no reason
    )
    assert reason is RejectReason.WITHDRAW_REASON_REQUIRED

    reason = primary_reason(
        validate_event("fact-added", {"claim": "k", "kind": "value", "value": 1})
    )
    assert reason is RejectReason.FACT_VALUE_REQUIRES_CITES

    # a plain structural failure stays generic
    reason = primary_reason(validate_event("edge", {"from": "a", "relation": "subtopic"}))
    assert reason is RejectReason.INVALID_PAYLOAD


def test_artifact_kind_restricted():
    for kind in ("source", "note", "decision", "schema"):
        assert validate_event("artifact-arrived", {"sha256": H, "kind": kind}) == []
    assert validate_event("artifact-arrived", {"sha256": H, "kind": "guessing"}) != []


def test_belief_supersedes_is_an_optional_digest():
    assert validate_event("belief-added", {"sha256": H}) == []
    assert validate_event("belief-added", {"sha256": H, "supersedes": H}) == []
    assert validate_event("belief-added", {"sha256": H, "supersedes": "xyz"}) != []


def test_track_fact_is_an_ordinary_fact():
    # A track fact carries a value like any other fact ("a fact is a key's
    # current value"); the flag is `true`, not an absent field.
    assert validate_event(
        "fact-added", {"claim": "notes_directory/x.md", "kind": "track", "value": True}
    ) == []
    # The value stays required (no value-less special case).
    assert validate_event("fact-added", {"claim": "x", "kind": "track"}) != []
    # Only a `value` fact needs cites; a track fact carries its own provenance.
    assert validate_event(
        "fact-added", {"claim": "x", "kind": "track", "value": True}
    ) == []


def test_policy_set_validation():
    for preset in ("forbidden", "suggestions", "first-party"):
        assert validate_event("policy-set", {"agent": preset}) == []
    assert validate_event("policy-set", {}) != []
    assert validate_event("policy-set", {"agent": "bogus"}) != []
    assert validate_event("policy-set", {"agent": "first-party", "human": "x"}) != []
    assert validate_event("policy-set", {"human": "first-party"}) != []
