"""Tests for bonsai.schema — the derived schema projection."""

import pytest

from bonsai.projection.fold import fold, membership_key
from bonsai.projection.schema import (
    AmbiguousSchema,
    schema_filings,
    schema_for,
    store_schema,
)
from bonsai.substrate.log import Accept


def _arrive(log, cas, data, kind=None, supersedes=None):
    digest = cas.put(data)
    payload = {"sha256": digest}
    if kind is not None:
        payload["kind"] = kind
    if supersedes is not None:
        payload["supersedes"] = supersedes
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": payload}, "human"), Accept
    )
    return digest


def _topic(log, topic_id):
    assert isinstance(
        log.append({"type": "topic-create", "payload": {"id": topic_id}}, "human"),
        Accept,
    )


def _file(log, topic_id, item):
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {
                    "claim": membership_key(topic_id, item),
                    "kind": "membership",
                    "value": item,
                },
            },
            "human",
        ),
        Accept,
    )


def test_schema_resolves_to_the_current_head(log, cas):
    _topic(log, "t1")
    first = _arrive(log, cas, b"map v1", kind="schema")
    _file(log, "t1", first)
    second = _arrive(log, cas, b"map v2", kind="schema", supersedes=first)

    folded = fold(log)
    filing = schema_for(folded, "t1")
    assert filing is not None
    assert filing.head == second
    assert filing.filed == frozenset({first})


def test_topic_without_a_schema_has_none(log, cas):
    _topic(log, "t1")
    note = _arrive(log, cas, b"just notes", kind="note")
    _file(log, "t1", note)
    folded = fold(log)
    assert schema_filings(folded) == {}
    assert schema_for(folded, "t1") is None
    assert schema_for(folded, "missing") is None


def test_two_unrelated_schemas_are_ambiguous(log, cas):
    _topic(log, "t1")
    first = _arrive(log, cas, b"map A", kind="schema")
    second = _arrive(log, cas, b"map B", kind="schema")
    _file(log, "t1", first)
    _file(log, "t1", second)

    folded = fold(log)
    assert len(schema_filings(folded)["t1"]) == 2
    with pytest.raises(AmbiguousSchema):
        schema_for(folded, "t1")


def test_store_schema_reads_the_root_topic(log, cas):
    assert store_schema(fold(log)) is None
    _topic(log, "_root")
    guide = _arrive(log, cas, b"store guide", kind="schema")
    _file(log, "_root", guide)
    filing = store_schema(fold(log))
    assert filing is not None
    assert filing.head == guide
