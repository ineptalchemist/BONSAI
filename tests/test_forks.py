"""Tests for bonsai.forks — the derived open/closed fork view (D89)."""

from bonsai.projection.fold import fold, membership_key
from bonsai.projection.forks import (
    FORK_ROOT_NAME,
    fork_root,
    fork_roots,
    forks,
)
from bonsai.substrate.identity import claim_id
from bonsai.substrate.log import Accept


def topic(log, topic_id, name=None):
    payload = {"id": topic_id}
    if name:
        payload["name"] = name
    assert isinstance(
        log.append({"type": "topic-create", "payload": payload}, "human"), Accept
    )


def subtopic(log, parent, child):
    assert isinstance(
        log.append(
            {
                "type": "edge",
                "payload": {"from": parent, "to": child, "relation": "subtopic"},
            },
            "human",
        ),
        Accept,
    )


def arrive(log, cas, data, kind, uri=None, supersedes=None):
    digest = cas.put(data)
    payload = {"sha256": digest, "kind": kind}
    if uri:
        payload["source_uri"] = uri
    if supersedes:
        payload["supersedes"] = supersedes
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": payload}, "human"), Accept
    )
    return digest


def choice(log, claim, value, reason):
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {
                    "claim": claim,
                    "kind": "choice",
                    "value": value,
                    "reasonText": reason,
                },
            },
            "human",
        ),
        Accept,
    )
    return claim_id(claim)


def file_under(log, topic_id, item):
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


def test_no_fork_root(log, cas):
    assert fork_root(fold(log)) is None
    assert fork_roots(fold(log)) == []
    assert forks(fold(log)) == []


def test_open_and_closed_forks(log, cas):
    topic(log, "t0", FORK_ROOT_NAME)  # id and name must differ (D9)
    topic(log, "T2", "slot layer")
    topic(log, "B1", "bypass seam")
    subtopic(log, "t0", "T2")
    subtopic(log, "t0", "B1")

    decision = arrive(log, cas, b"decision doc", "decision")
    file_under(log, "T2", decision)

    folded = fold(log)
    assert fork_root(folded) == "t0"
    items = {item.topic_id: item for item in forks(folded)}
    assert items["T2"].closed
    assert [entry.digest for entry in items["T2"].decisions] == [decision]
    assert items["T2"].decisions[0].author == "human"
    assert not items["B1"].closed
    assert items["B1"].name == "bypass seam"


def test_a_note_member_does_not_close_a_fork(log, cas):
    topic(log, "t0", FORK_ROOT_NAME)
    topic(log, "L1", "lossy stages")
    subtopic(log, "t0", "L1")

    note = arrive(log, cas, b"a note, not a decision", "note")
    file_under(log, "L1", note)

    items = {item.topic_id: item for item in forks(fold(log))}
    assert not items["L1"].closed


def test_a_filed_version_resolves_to_its_head(log, cas):
    topic(log, "t0", FORK_ROOT_NAME)
    topic(log, "T2", "slot layer")
    subtopic(log, "t0", "T2")

    v1 = arrive(log, cas, b"decision v1", "decision", uri="d.md")
    v2 = arrive(log, cas, b"decision v2", "decision", uri="d.md", supersedes=v1)
    file_under(log, "T2", v1)  # filed the old version

    item = {i.topic_id: i for i in forks(fold(log))}["T2"]
    assert item.closed
    assert [entry.digest for entry in item.decisions] == [v2]  # the live head
    assert item.decisions[0].filed == (v1,)  # the filing is kept as provenance


def test_a_withdrawn_filed_version_still_closes_through_its_head(log, cas):
    """D63: a filing follows the document, so a live successor still counts."""
    topic(log, "t0", FORK_ROOT_NAME)
    topic(log, "D1", "storage format")
    subtopic(log, "t0", "D1")

    v1 = arrive(log, cas, b"decision v1", "decision", uri="d.md")
    v2 = arrive(log, cas, b"decision v2", "decision", uri="d.md", supersedes=v1)
    file_under(log, "D1", v1)

    arrival = next(
        event
        for event in log.events()
        if event.type.value == "artifact-arrived" and event.payload["sha256"] == v1
    )
    assert isinstance(
        log.append(
            {"type": "withdraw", "payload": {"target": arrival.hash, "reason": "replaced"}},
            "human",
        ),
        Accept,
    )

    item = {i.topic_id: i for i in forks(fold(log))}["D1"]
    assert item.closed
    assert [entry.digest for entry in item.decisions] == [v2]
    assert item.decisions[0].filed == (v1,)


def test_a_choice_fact_does_not_close_a_fork(log, cas):
    """A fork is closed by a decision *document*; an inline choice is not one."""
    topic(log, "t0", FORK_ROOT_NAME)
    topic(log, "T2", "slot layer")
    subtopic(log, "t0", "T2")

    filed = choice(log, "t2.stance", "topics", "the slot layer is retired")
    file_under(log, "T2", filed)

    items = {item.topic_id: item for item in forks(fold(log))}
    assert not items["T2"].closed


def test_a_withdrawn_decision_closes_nothing(log, cas):
    topic(log, "t0", FORK_ROOT_NAME)
    topic(log, "M1", "map field contract")
    subtopic(log, "t0", "M1")

    decision = arrive(log, cas, b"a decision, later withdrawn", "decision")
    file_under(log, "M1", decision)

    arrival = next(
        event
        for event in log.events()
        if event.type.value == "artifact-arrived" and event.payload["sha256"] == decision
    )
    assert isinstance(
        log.append(
            {"type": "withdraw", "payload": {"target": arrival.hash, "reason": "false"}},
            "human",
        ),
        Accept,
    )

    items = {item.topic_id: item for item in forks(fold(log))}
    assert not items["M1"].closed


def test_an_ambiguous_fork_root_is_not_guessed(log, cas):
    topic(log, "t0", FORK_ROOT_NAME)
    topic(log, "t1", FORK_ROOT_NAME)
    topic(log, "T2", "slot layer")
    subtopic(log, "t0", "T2")

    folded = fold(log)
    assert fork_roots(folded) == ["t0", "t1"]
    assert fork_root(folded) is None
    assert forks(folded) == []


def test_non_fork_subtopics_are_ignored(log, cas):
    topic(log, "t0", FORK_ROOT_NAME)
    topic(log, "t9", "not a fork")
    topic(log, "T2", "slot layer")
    subtopic(log, "t0", "T2")
    subtopic(log, "t9", "T2")  # referenced from a non-fork topic, no effect

    assert [item.topic_id for item in forks(fold(log))] == ["T2"]
