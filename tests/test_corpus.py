"""Tests for bonsai.corpus — one record walker and one statistics shape."""

import pytest

from bonsai.projection.fold import fold
from bonsai.retrieval.corpus import (
    FIELD_ORDER,
    TYPES,
    Record,
    ScanCorpus,
    records,
    resolve_scope,
)
from bonsai.substrate.cas import CAS
from bonsai.substrate.log import Accept, Log


def arrive(
    log: Log,
    cas: CAS,
    data: bytes,
    uri: str | None = None,
    kind: str | None = None,
) -> str:
    digest = cas.put(data)
    payload: dict = {"sha256": digest}
    if uri:
        payload["source_uri"] = uri
    if kind:
        payload["kind"] = kind
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": payload}, "human"),
        Accept,
    )
    return digest


def believe(log: Log, cas: CAS, text: str) -> str:
    digest = cas.put(text.encode("utf-8"))
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human"),
        Accept,
    )
    return digest


def topic(log: Log, topic_id: str, name: str | None = None) -> None:
    payload: dict = {"id": topic_id}
    if name:
        payload["name"] = name
    assert isinstance(
        log.append({"type": "topic-create", "payload": payload}, "human"), Accept
    )


def fact(log: Log, claim: str, kind: str, value, cites=None) -> None:
    payload: dict = {"claim": claim, "kind": kind, "value": value}
    if cites:
        payload["cites"] = cites
    assert isinstance(
        log.append({"type": "fact-added", "payload": payload}, "human"), Accept
    )


# ------------------------------------------------------------------ the walker


def test_records_cover_every_pool(log, cas, contract):
    believe(log, cas, "belief prose")
    arrive(log, cas, b"artifact prose", "papers/x.txt", "source")
    fact(log, "paper.count", "name", "three")
    topic(log, "retrieval", "Retrieval")
    folded = fold(log)

    found = {record.type for record in records(folded, contract.resolve)}
    assert found == set(TYPES)


def test_field_mapping(log, cas, contract):
    believe(log, cas, "belief prose")
    arrive(log, cas, b"artifact prose", "papers/x.txt", "source")
    fact(log, "paper.count", "name", "three")
    topic(log, "retrieval", "Retrieval")
    folded = fold(log)

    by_type = {
        record.type: record for record in records(folded, contract.resolve)
    }
    assert by_type["belief"].fields == {"prose": ["belief prose"]}
    assert by_type["artifact"].fields["prose"] == ["artifact prose"]
    assert by_type["artifact"].fields["source_uri"] == ["papers/x.txt"]
    assert by_type["fact"].fields == {
        "claim": ["paper.count"],
        "value": ["three"],
    }
    assert by_type["topic"].fields["id"] == ["retrieval"]
    assert by_type["topic"].fields["name"] == ["Retrieval"]


def test_topic_record_carries_the_name_edits(log, cas, contract):
    topic(log, "t1", "Alpha")
    fact(log, "Beta", "name", "t1")
    fact(log, "Gamma", "name", "t1")
    folded = fold(log)

    record = next(r for r in records(folded, contract.resolve) if r.type == "topic")
    # the latest live name fact is the display name; older facts become aliases
    assert record.fields["name"] == ["Gamma", "Beta"]


def test_choice_fact_exposes_its_reason_to_search(log, cas, contract):
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {
                    "claim": "boot",
                    "kind": "choice",
                    "value": "systemd-boot",
                    "reasonText": "simpler for UEFI-only",
                },
            },
            "human",
        ),
        Accept,
    )
    record = next(r for r in records(fold(log), contract.resolve) if r.type == "fact")
    assert record.key.startswith("choice:")
    assert record.fields["claim"] == ["boot"]
    assert record.fields["value"] == ["systemd-boot"]
    assert record.fields["reasonText"] == ["simpler for UEFI-only"]


def test_membership_facts_are_not_records(log, cas, contract):
    topic(log, "retrieval")
    fact(log, '["retrieval", "abc"]', "membership", "abc")
    folded = fold(log)

    facts = [r for r in records(folded, contract.resolve) if r.type == "fact"]
    assert facts == []


def test_facts_of_different_kinds_get_distinct_keys(log, cas, contract):
    digest = arrive(log, cas, b"evidence")
    fact(log, "same.claim", "value", "one", cites=[{"hash": digest, "offset": 0, "length": 1}])
    fact(log, "same.claim", "name", "two")
    folded = fold(log)

    facts = [r for r in records(folded, contract.resolve) if r.type == "fact"]
    assert len(facts) == 2
    assert len({record.key for record in facts}) == 2
    assert {record.key.split(":", 1)[0] for record in facts} == {
        "value",
        "name",
    }


def test_unreadable_blob_does_not_hide_a_uri(log, cas, contract):
    digest = arrive(log, cas, b"prose", "papers/x.txt", "source")
    folded = fold(log)

    def resolve(ptr):
        if ptr == digest:
            raise KeyError(ptr)
        return contract.resolve(ptr)

    found = list(records(folded, resolve))
    artifact = next(record for record in found if record.type == "artifact")
    assert "prose" not in artifact.fields
    assert artifact.fields["source_uri"] == ["papers/x.txt"]


def test_kind_filter_implies_artifacts_only(log, cas, contract):
    arrive(log, cas, b"guide", "guide.md", "schema")
    arrive(log, cas, b"note", "note.md", "note")
    arrive(log, cas, b"raw", "raw.md")
    believe(log, cas, "belief")
    folded = fold(log)

    found = list(records(folded, contract.resolve, kinds={"schema"}))
    assert [record.type for record in found] == ["artifact"]
    assert found[0].fields["source_uri"] == ["guide.md"]

    # an unkinded artifact never matches a kind filter
    notes = list(records(folded, contract.resolve, kinds={"note"}))
    assert [record.fields["source_uri"] for record in notes] == [["note.md"]]


def test_resolve_scope_rules():
    assert resolve_scope(None, None) == set(TYPES)
    assert resolve_scope({"belief"}, None) == {"belief"}
    assert resolve_scope(None, {"schema"}) == {"artifact"}
    assert resolve_scope({"artifact"}, {"schema"}) == {"artifact"}
    with pytest.raises(ValueError, match="artifact-only"):
        resolve_scope({"belief"}, {"schema"})
    assert resolve_scope({"nonsense"}, None) == set()


# ---------------------------------------------------------------- statistics


def test_scan_corpus_statistics():
    source = [
        Record("artifact", "a", 2, {"prose": ["alpha beta"]}, size=11),
        Record("artifact", "b", 1, {"prose": ["alpha"]}, size=5),
    ]
    stats, postings = ScanCorpus(source).snapshot({"alpha", "beta"})

    assert stats.documents == 2
    assert stats.average_length["prose"] == 1.5
    assert stats.document_frequency == {"alpha": 2, "beta": 1}
    assert stats.corpus_bytes == 16
    assert stats.max_document_bytes == 11

    by_key = {posting.record.key: posting for posting in postings}
    assert by_key["a"].terms == {"alpha": {"prose": 1}, "beta": {"prose": 1}}
    assert by_key["a"].lengths == {"prose": 2}
    assert by_key["b"].terms == {"alpha": {"prose": 1}}


def test_scan_corpus_without_terms_counts_but_does_not_tokenize():
    source = [
        Record("artifact", "a", 2, {"prose": ["alpha beta"]}, size=11),
        Record("artifact", "b", 1, {"prose": ["alpha"]}, size=5),
    ]
    stats, postings = ScanCorpus(source).snapshot(set())
    assert postings == []
    assert stats.documents == 2
    assert stats.corpus_bytes == 16
    assert stats.average_length == {}


def test_scan_corpus_keeps_only_query_terms():
    source = [Record("artifact", "a", 1, {"prose": ["alpha beta gamma"]})]
    stats, postings = ScanCorpus(source).snapshot({"gamma"})
    assert stats.document_frequency == {"gamma": 1}
    assert postings[0].terms == {"gamma": {"prose": 1}}
    assert postings[0].lengths == {"prose": 3}


def test_weights_cover_every_field():
    from bonsai.retrieval.recall import WEIGHTS

    assert set(WEIGHTS) >= set(FIELD_ORDER)


def test_field_order_covers_every_mapped_field():
    assert set(FIELD_ORDER) == {
        "prose",
        "source_uri",
        "claim",
        "value",
        "reasonText",
        "name",
        "id",
    }
