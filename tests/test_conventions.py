"""Tests for bonsai.conventions — the schema-convention checks."""

from bonsai.projection.conventions import check, check_topic
from bonsai.projection.fold import fold, membership_key
from bonsai.substrate.log import Accept


def _arrive(log, cas, data, kind=None, supersedes=None):
    digest = cas.put(data)
    payload = {"sha256": digest}
    if kind is not None:
        payload["kind"] = kind
    if supersedes is not None:
        payload["supersedes"] = supersedes
    result = log.append({"type": "artifact-arrived", "payload": payload}, "human")
    assert isinstance(result, Accept)
    return digest, result.event


def _topic(log, topic_id):
    result = log.append({"type": "topic-create", "payload": {"id": topic_id}}, "human")
    assert isinstance(result, Accept)
    return result.event


def _file(log, topic_id, item):
    result = log.append(
        {
            "type": "fact-added",
            "payload": {
                "claim": membership_key(topic_id, item),
                "kind": "membership",
                "value": item,
            },
        },
        "human",
    )
    assert isinstance(result, Accept)
    return result.event


def _withdraw(log, target, reason="replaced"):
    result = log.append(
        {"type": "withdraw", "payload": {"target": target, "reason": reason}},
        "human",
    )
    assert isinstance(result, Accept)
    return result.event


def _codes(violations):
    return [violation.code for violation in violations]


def test_clean_store_has_no_findings(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    assert check(fold(log)) == []


def test_unfiled_schema_is_an_error(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    _arrive(log, cas, b"stray map", kind="schema")
    violations = check(fold(log))
    assert "schema-unfiled" in _codes(violations)
    assert next(v for v in violations if v.code == "schema-unfiled").severity == "error"


def test_two_schemas_in_one_topic_is_ambiguous(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    _topic(log, "retrieval")
    first, _ = _arrive(log, cas, b"map A", kind="schema")
    second, _ = _arrive(log, cas, b"map B", kind="schema")
    _file(log, "retrieval", first)
    _file(log, "retrieval", second)
    ambiguous = [
        violation for violation in check(fold(log)) if violation.code == "schema-ambiguous"
    ]
    assert len(ambiguous) == 1
    assert "unrelated" in ambiguous[0].message


def test_rekinded_schema_head_is_a_soft_warning(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    _topic(log, "t1")
    first, _ = _arrive(log, cas, b"map v1", kind="schema")
    _file(log, "t1", first)
    _arrive(log, cas, b"map v2", kind="note", supersedes=first)
    drift = [
        violation
        for violation in check(fold(log))
        if violation.code == "schema-kind-drift"
    ]
    assert len(drift) == 1
    assert drift[0].severity == "warning"


def test_filed_under_a_withdrawn_topic_is_unfiled(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    topic_event = _topic(log, "t1")
    roadmap, _ = _arrive(log, cas, b"map", kind="schema")
    _file(log, "t1", roadmap)
    _withdraw(log, topic_event.hash)
    assert "schema-unfiled" in _codes(check(fold(log)))


def test_missing_root_schema_is_a_warning(log):
    violations = check(fold(log))
    assert _codes(violations) == ["store-schema-missing"]
    assert violations[0].severity == "warning"


def test_dangling_artifact_supersedes_is_a_warning(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    _arrive(log, cas, b"version two", supersedes="0" * 64)
    found = [violation for violation in check(fold(log)) if violation.code == "lineage-dangling"]
    assert len(found) == 1
    assert found[0].severity == "warning"
    assert "artifact" in found[0].message


def test_dangling_belief_supersedes_is_a_warning(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    prose = cas.put(b"a bare claim")
    assert isinstance(
        log.append(
            {
                "type": "belief-added",
                "payload": {"sha256": prose, "supersedes": "0" * 64},
            },
            "human",
        ),
        Accept,
    )
    found = [violation for violation in check(fold(log)) if violation.code == "lineage-dangling"]
    assert len(found) == 1
    assert "belief" in found[0].message


def test_filing_under_a_withdrawn_topic_lands_in_misc(log, cas):
    _topic(log, "_root")
    guide, _ = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    topic_event = _topic(log, "t1")
    roadmap, _ = _arrive(log, cas, b"map", kind="schema")
    _file(log, "t1", roadmap)
    _withdraw(log, topic_event.hash)

    folded = fold(log)
    # The filing is no longer a live membership...
    assert "t1" not in folded.membership
    # ...so the item is visible again via misc...
    assert roadmap in folded.misc
    # ...while the raw fact remains in the registry, inspectable.
    assert any(
        fact.claim == membership_key("t1", roadmap) for fact in folded.facts.values()
    )


def test_check_topic_clean_when_one_schema(log, cas):
    _topic(log, "t1")
    guide, _ = _arrive(log, cas, b"map", kind="schema")
    _file(log, "t1", guide)
    assert check_topic(fold(log), "t1") == []


def test_check_topic_reports_missing(log, cas):
    _topic(log, "t1")
    found = check_topic(fold(log), "t1")
    assert len(found) == 1
    assert found[0].code == "topic-schema-missing"
    assert found[0].severity == "warning"


def test_check_topic_reports_ambiguity(log, cas):
    _topic(log, "t1")
    first, _ = _arrive(log, cas, b"map A", kind="schema")
    second, _ = _arrive(log, cas, b"map B", kind="schema")
    _file(log, "t1", first)
    _file(log, "t1", second)
    found = check_topic(fold(log), "t1")
    assert len(found) == 1
    assert found[0].code == "schema-ambiguous"
