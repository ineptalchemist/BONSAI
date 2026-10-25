"""Tests for bonsai.log — the hash chain and the write-gate."""

import sqlite3
import stat

import pytest

from bonsai.projection.fold import fold
from bonsai.substrate.cas import CAS
from bonsai.substrate.events import EventType, RejectReason
from bonsai.substrate.identity import claim_id, sha256_hex
from bonsai.substrate.log import Accept, Log, Reject


def arrive(log: Log, cas: CAS, data: bytes = b"artifact bytes"):
    digest = cas.put(data)
    result = log.append({"type": "artifact-arrived", "payload": {"sha256": digest}}, "human")
    assert isinstance(result, Accept)
    return digest, result.event


def topic(log: Log, topic_id: str) -> None:
    result = log.append({"type": "topic-create", "payload": {"id": topic_id}}, "human")
    assert isinstance(result, Accept)


def edge(log: Log, frm: str, to: str, relation: str = "subtopic"):
    return log.append(
        {"type": "edge", "payload": {"from": frm, "to": to, "relation": relation}}, "human"
    )


def fact(log: Log, claim: str, kind: str, value, cites=None, author: str = "human"):
    payload: dict = {"claim": claim, "kind": kind, "value": value}
    if cites is not None:
        payload["cites"] = cites
    return log.append({"type": "fact-added", "payload": payload}, author)


def span(digest: str, offset: int = 0, length: int = 1) -> dict:
    return {"hash": digest, "offset": offset, "length": length}


# ------------------------------------------------------------------- the chain


def test_append_accept_and_chain(log):
    result = log.append(
        {"type": "topic-create", "payload": {"id": "t1", "name": "T One"}}, "human"
    )
    assert isinstance(result, Accept)
    event = result.event
    assert event.seq == 1
    assert event.type == EventType.TOPIC_CREATE
    assert event.prev_hash == ""
    assert len(event.hash) == 64
    assert len(event.created_at) == 19
    assert log.head() == event


def test_chain_verifies(log, cas):
    arrive(log, cas, b"e1")
    topic(log, "t1")
    assert log.verify()


def test_chain_survives_reopen(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    topic(log, "t1")
    digest, _ = arrive(log, cas, b"source")
    assert isinstance(fact(log, "k", "value", 1, cites=[span(digest, 0, 3)]), Accept)
    assert log.verify()
    log.close()

    reopened = Log(tmp_path / "log.db", cas)
    assert reopened.verify()
    assert [event.seq for event in reopened.events()] == [1, 2, 3]


@pytest.mark.parametrize(
    "mutation",
    [
        "UPDATE events SET author = 'mallory' WHERE seq = 2",
        "UPDATE events SET prev_hash = '0' * 64 WHERE seq = 2",
        "UPDATE events SET hash = '0' * 64 WHERE seq = 2",
        "UPDATE events SET payload = '{\"id\": \"tampered\"}' WHERE seq = 2",
        "DELETE FROM events WHERE seq = 2",  # a gap in the middle
        "DELETE FROM events WHERE seq > 1",  # a truncated tail (the anchor's job)
    ],
)
def test_verify_catches_chain_tampering(tmp_path, cas, mutation):
    log = Log(tmp_path / "log.db", cas)
    topic(log, "t1")
    topic(log, "t2")
    topic(log, "t3")
    log.close()

    connection = sqlite3.connect(tmp_path / "log.db")
    connection.execute(mutation)
    connection.commit()
    connection.close()

    assert not Log(tmp_path / "log.db", cas).verify()


# ------------------------------------------------------------ rejection basics


def test_reject_unknown_type(log):
    result = log.append({"type": "promote", "payload": {}}, "human")
    assert isinstance(result, Reject) and result.reason == RejectReason.UNKNOWN_TYPE
    head = log.head()
    assert head.type == EventType.REJECTED_CLAIM
    assert head.payload["event"] == {"type": "promote", "payload": {}}
    assert head.payload["reason"] == "unknown-type"
    assert log.verify()


def test_reject_missing_author(log):
    result = log.append({"type": "topic-create", "payload": {"id": "t1"}}, "")
    assert isinstance(result, Reject) and result.reason == RejectReason.MISSING_AUTHOR
    assert log.head().payload["author"] == ""
    assert log.verify()


def test_reject_artifact_superseding_itself(log, cas):
    """A self-reference is a contradiction, not a dangle (D62 hardening)."""
    digest = cas.put(b"a version")
    result = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": digest, "supersedes": digest},
        },
        "human",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.SUPERSEDES_SELF
    # A refused write is recorded, never dropped.
    assert log.head().type == EventType.REJECTED_CLAIM
    assert log.verify()


def test_reject_belief_superseding_itself(log, cas):
    digest = cas.put(b"a claim")
    result = log.append(
        {"type": "belief-added", "payload": {"sha256": digest, "supersedes": digest}},
        "human",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.SUPERSEDES_SELF


def test_reject_value_fact_without_cites(log):
    result = fact(log, "k", "value", 1)
    assert isinstance(result, Reject) and result.reason == RejectReason.FACT_VALUE_REQUIRES_CITES


def test_reject_unresolvable_cites(log, cas):
    stored = cas.put(b"never arrived")  # in the CAS, but not live artifact
    result = fact(log, "k", "value", 1, cites=[span(stored)])
    assert isinstance(result, Reject) and result.reason == RejectReason.CITES_UNRESOLVABLE


def test_value_fact_with_live_cite_accepts(log, cas):
    digest, _ = arrive(log, cas, b"measured")
    assert isinstance(fact(log, "k", "value", 42, cites=[span(digest, 0, 8)]), Accept)


def test_reject_withdraw_no_reason(log):
    result = log.append({"type": "withdraw", "payload": {"target": "a" * 64}}, "human")
    assert isinstance(result, Reject) and result.reason == RejectReason.WITHDRAW_REASON_REQUIRED


def test_reject_withdraw_unknown_target(log):
    result = log.append(
        {"type": "withdraw", "payload": {"target": "a" * 64, "reason": "false"}}, "human"
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.WITHDRAW_TARGET_MISSING


def test_withdrawn_lists_every_withdraw_target(log, cas):
    _, first = arrive(log, cas, b"first")
    assert log.withdrawn() == set()

    assert isinstance(
        log.append(
            {"type": "withdraw", "payload": {"target": first.hash, "reason": "replaced"}},
            "human",
        ),
        Accept,
    )
    assert log.withdrawn() == {first.hash}

    _, second = arrive(log, cas, b"second")
    assert isinstance(
        log.append(
            {"type": "withdraw", "payload": {"target": second.hash, "reason": "false"}},
            "human",
        ),
        Accept,
    )
    assert log.withdrawn() == {first.hash, second.hash}


def test_choice_requires_a_reason_and_agent_may_only_propose(log, cas):
    choice = {
        "type": "fact-added",
        "payload": {"claim": "k", "kind": "choice", "value": "x", "reasonText": "y"},
    }
    # an agent may *propose* a choice (queued), never write one
    result = log.append(choice, "agent")
    assert isinstance(result, Reject) and result.reason == RejectReason.APPROVAL_REQUIRED
    # a human may write it directly
    assert isinstance(log.append(choice, "human"), Accept)


def test_choice_cites_must_resolve(log, cas):
    digest = cas.put(b"evidence")
    result = log.append(
        {
            "type": "fact-added",
            "payload": {
                "claim": "k",
                "kind": "choice",
                "value": "x",
                "reasonText": "y",
                "cites": [span(digest)],
            },
        },
        "human",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.CITES_UNRESOLVABLE


def test_a_choice_fact_can_be_a_link_subject(log, cas):
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {
                    "claim": "k",
                    "kind": "choice",
                    "value": "v",
                    "reasonText": "r",
                },
            },
            "human",
        ),
        Accept,
    )
    digest, _ = arrive(log, cas, b"evidence")
    result = log.append(
        {
            "type": "link",
            "payload": {
                "claim": claim_id("k"),
                "target": span(digest),
                "relation": "supports",
            },
        },
        "human",
    )
    assert isinstance(result, Accept)


def test_reject_non_finite_fact_value(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    result = fact(log, "k", "name", float("nan"))
    assert isinstance(result, Reject) and result.reason == RejectReason.INVALID_PAYLOAD
    assert log.verify()
    # the refusal is recorded, its non-JSON value repr'd rather than dropped
    record = [e for e in log.events() if e.type == EventType.REJECTED_CLAIM][-1]
    assert record.payload["event"]["payload"]["value"] == "nan"
    # a finite float and an integer are still accepted
    assert isinstance(fact(log, "k2", "name", 1.5), Accept)
    assert isinstance(fact(log, "k3", "name", 2), Accept)


def test_reject_non_json_payload_is_recorded(log):
    result = log.append(
        {"type": "topic-create", "payload": {"id": "t1", "note": b"raw bytes"}}, "human"
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.INVALID_PAYLOAD
    record = log.head()
    assert record.type == EventType.REJECTED_CLAIM
    assert record.payload["reason"] == "invalid-payload"
    # the audit copy survives: the refused event is preserved, bytes as repr
    assert record.payload["event"]["payload"]["id"] == "t1"
    assert record.payload["event"]["payload"]["note"] == repr(b"raw bytes")

    # circular references are the other serialization failure
    circular: dict = {}
    circular["self"] = circular
    result = log.append(
        {"type": "topic-create", "payload": {"id": "t2", "extra": circular}}, "human"
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.INVALID_PAYLOAD
    assert log.verify()


# -------------------------------------------------------------------- links


def test_link_supports_accepts(log, cas):
    digest, _ = arrive(log, cas, b"supporting artifact")
    belief = cas.put(b"the claim")
    assert isinstance(log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human"), Accept)
    result = log.append(
        {"type": "link", "payload": {"claim": belief, "target": span(digest, 0, 10), "relation": "supports"}},
        "human",
    )
    assert isinstance(result, Accept)


def test_reject_link_claim_unresolvable(log, cas):
    digest, _ = arrive(log, cas, b"backing")
    result = log.append(
        {
            "type": "link",
            "payload": {
                "claim": sha256_hex(b"ghost belief"),
                "target": span(digest, 0, 3),
                "relation": "supports",
            },
        },
        "human",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.CLAIM_UNRESOLVABLE


def test_reject_link_target_unresolvable(log, cas):
    belief = cas.put(b"a belief")
    assert isinstance(log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human"), Accept)
    ghost = span(sha256_hex(b"never stored"))
    result = log.append(
        {"type": "link", "payload": {"claim": belief, "target": ghost, "relation": "supports"}},
        "human",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.TARGET_UNRESOLVABLE

    digest, _ = arrive(log, cas, b"tiny")
    result = log.append(
        {"type": "link", "payload": {"claim": belief, "target": span(digest, 0, 99), "relation": "supports"}},
        "human",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.TARGET_UNRESOLVABLE


# -------------------------------------------------------------------- topics


def test_reject_subtopic_cycle(log):
    for topic_id in ("a", "b", "c"):
        topic(log, topic_id)
    assert isinstance(edge(log, "a", "b"), Accept)
    assert isinstance(edge(log, "b", "c"), Accept)
    assert edge(log, "c", "a").reason == RejectReason.SUBTOPIC_CYCLE
    assert edge(log, "b", "a").reason == RejectReason.SUBTOPIC_CYCLE
    assert edge(log, "a", "a").reason == RejectReason.SUBTOPIC_CYCLE
    assert isinstance(edge(log, "a", "c"), Accept)  # a diamond, not a cycle


def test_edge_see_also_cycle_allowed(log):
    topic(log, "a")
    topic(log, "b")
    assert isinstance(edge(log, "a", "b", "see-also"), Accept)
    assert isinstance(edge(log, "b", "a", "see-also"), Accept)


def test_withdrawn_topic_is_missing(log):
    created = log.append({"type": "topic-create", "payload": {"id": "t1"}}, "human")
    assert isinstance(created, Accept)
    topic(log, "t2")
    withdrawn = log.append(
        {"type": "withdraw", "payload": {"target": created.event.hash, "reason": "false"}}, "human"
    )
    assert isinstance(withdrawn, Accept)
    assert edge(log, "t1", "t2").reason == RejectReason.TOPIC_MISSING


# ----------------------------------------------------------------- authority


def test_authority_agent_gated(log, cas):
    belief = cas.put(b"suggested belief")
    event = {"type": "belief-added", "payload": {"sha256": belief}}
    result = log.append(event, "agent")
    assert isinstance(result, Reject) and result.reason == RejectReason.APPROVAL_REQUIRED
    assert log.head().type == EventType.REJECTED_CLAIM
    assert isinstance(log.append(event, "human"), Accept)


def test_rejected_claim_preserves_author(log, cas):
    belief = cas.put(b"x")
    result = log.append({"type": "belief-added", "payload": {"sha256": belief}}, "agent")
    assert isinstance(result, Reject)
    record = log.head()
    assert record.author == "root"
    assert record.payload["author"] == "agent"
    assert record.payload["event"]["type"] == "belief-added"
    assert record.payload["reason"] == "approval-required"


def test_authority_agent_edge_subtopic_forbidden(log):
    topic(log, "a")
    topic(log, "b")
    forbidden = log.append(
        {"type": "edge", "payload": {"from": "a", "to": "b", "relation": "subtopic"}}, "agent"
    )
    assert isinstance(forbidden, Reject) and forbidden.reason == RejectReason.FORBIDDEN
    gated = log.append(
        {"type": "edge", "payload": {"from": "a", "to": "b", "relation": "see-also"}}, "agent"
    )
    assert isinstance(gated, Reject) and gated.reason == RejectReason.APPROVAL_REQUIRED


def test_authority_agent_membership_link(log):
    topic(log, "t1")
    event = {
        "type": "fact-added",
        "payload": {"claim": "t1/member/x", "kind": "membership", "value": "x"},
    }
    gated = log.append(event, "agent")
    assert isinstance(gated, Reject) and gated.reason == RejectReason.APPROVAL_REQUIRED
    assert isinstance(log.append(event, "human"), Accept)

    forbidden = log.append(
        {"type": "fact-added", "payload": {"claim": "chose", "kind": "name", "value": "yes"}},
        "agent",
    )
    assert isinstance(forbidden, Reject) and forbidden.reason == RejectReason.FORBIDDEN


# --------------------------------------------------------------- sensitivity


def test_withdraw_sensitivity_mark_root_only(log, cas):
    digest, _ = arrive(log, cas, b"private")
    mark = log.append({"type": "sensitivity-mark", "payload": {"target": digest}}, "human")
    assert isinstance(mark, Accept)
    withdraw = {"type": "withdraw", "payload": {"target": mark.event.hash, "reason": "false"}}
    refused = log.append(withdraw, "human")
    assert isinstance(refused, Reject) and refused.reason == RejectReason.FORBIDDEN
    assert isinstance(log.append(withdraw, "root"), Accept)


# ------------------------------------------------------------- derived ledger


def test_withdraw_ends_artifact_liveness(log, cas):
    digest, arrived = arrive(log, cas, b"temporary source")
    assert isinstance(fact(log, "k1", "value", 1, cites=[span(digest, 0, 7)]), Accept)
    withdrawn = log.append(
        {"type": "withdraw", "payload": {"target": arrived.hash, "reason": "false"}}, "human"
    )
    assert isinstance(withdrawn, Accept)
    result = fact(log, "k2", "value", 2, cites=[span(digest, 0, 7)])
    assert isinstance(result, Reject) and result.reason == RejectReason.CITES_UNRESOLVABLE


def test_reopen_rebuilds_gate_ledger(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    digest, arrived = arrive(log, cas, b"gone")
    assert isinstance(
        log.append({"type": "withdraw", "payload": {"target": arrived.hash, "reason": "false"}}, "human"),
        Accept,
    )
    topic(log, "t1")
    topic(log, "t2")
    log.close()

    reopened = Log(tmp_path / "log.db", cas)
    withdrawn_cite = fact(reopened, "k", "value", 1, cites=[span(digest)])
    assert isinstance(withdrawn_cite, Reject)
    assert withdrawn_cite.reason == RejectReason.CITES_UNRESOLVABLE
    assert isinstance(edge(reopened, "t1", "t2"), Accept)


# ------------------------------------------------------------------- the anchor


def test_verify_catches_tail_truncation(tmp_path, cas):
    """A self-consistent prefix must not pass: the anchor is the only signal."""
    log = Log(tmp_path / "log.db", cas)
    topic(log, "t1")
    topic(log, "t2")
    topic(log, "t3")
    log.close()

    connection = sqlite3.connect(tmp_path / "log.db")
    connection.execute("DELETE FROM events WHERE seq = 3")
    connection.commit()
    connection.close()

    assert not Log(tmp_path / "log.db", cas).verify()


def test_verify_catches_emptied_log(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    topic(log, "t1")
    log.close()

    connection = sqlite3.connect(tmp_path / "log.db")
    connection.execute("DELETE FROM events")
    connection.commit()
    connection.close()

    assert not Log(tmp_path / "log.db", cas).verify()


def test_verify_tolerates_a_missing_anchor(tmp_path, cas):
    """A store predating the anchor still verifies on the chain alone."""
    log = Log(tmp_path / "log.db", cas)
    topic(log, "t1")
    topic(log, "t2")
    log.close()
    (tmp_path / "log.db.head").unlink()

    reopened = Log(tmp_path / "log.db", cas)
    assert reopened.verify()
    # ... and the chain half still does its job without the anchor
    connection = sqlite3.connect(tmp_path / "log.db")
    connection.execute("UPDATE events SET author = 'mallory' WHERE seq = 2")
    connection.commit()
    connection.close()
    assert not Log(tmp_path / "log.db", cas).verify()


def test_verify_rejects_a_corrupt_anchor(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    topic(log, "t1")
    log.close()
    (tmp_path / "log.db.head").write_bytes(b"not json")

    assert not Log(tmp_path / "log.db", cas).verify()


# ------------------------------------------------------------------ revocation


def test_withdraw_of_a_withdraw_is_refused_and_recorded(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    _digest, arrived = arrive(log, cas, b"revocable")
    first = log.append(
        {"type": "withdraw", "payload": {"target": arrived.hash, "reason": "false"}},
        "human",
    )
    assert isinstance(first, Accept)

    second = log.append(
        {
            "type": "withdraw",
            "payload": {
                "target": first.event.hash,
                "reason": "false",
                "reasonText": "un-withdraw",
            },
        },
        "human",
    )
    assert isinstance(second, Reject)
    assert second.reason == RejectReason.WITHDRAW_TARGET_INVALID

    # the refusal is itself recorded, never dropped
    refusals = [e for e in log.events() if e.type == EventType.REJECTED_CLAIM]
    assert refusals[-1].payload["reason"] == "withdraw-target-invalid"
    assert refusals[-1].payload["event"]["type"] == "withdraw"
    assert log.verify()


def test_withdraw_of_a_rejected_claim_is_refused(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    bad = log.append({"type": "no-such-type", "payload": {}}, "human")
    assert isinstance(bad, Reject)
    refusal = [e for e in log.events() if e.type == EventType.REJECTED_CLAIM][-1]

    attempt = log.append(
        {"type": "withdraw", "payload": {"target": refusal.hash, "reason": "false"}},
        "human",
    )
    assert isinstance(attempt, Reject)
    assert attempt.reason == RejectReason.WITHDRAW_TARGET_INVALID


def test_fold_stays_monotonic_even_if_an_un_withdraw_is_chained(tmp_path, cas):
    """The gate refuses it; the fold's backstop must hold regardless (D4 ethos)."""
    log = Log(tmp_path / "log.db", cas)
    digest, arrived = arrive(log, cas, b"gone")
    first = log.append(
        {"type": "withdraw", "payload": {"target": arrived.hash, "reason": "false"}},
        "human",
    )
    assert isinstance(first, Accept)
    # Fabricate the refused event directly, as a gate-bypassing writer would.
    log._chain(EventType.WITHDRAW, {"target": first.event.hash, "reason": "false"}, "human")

    assert digest not in fold(log).artifacts


# ------------------------------------------------------------- the mirror

def track(log: Log, uri: str, value=True, author: str = "human"):
    return log.append(
        {"type": "fact-added", "payload": {"claim": uri, "kind": "track", "value": value}},
        author,
    )


def test_agent_track_fact_is_gated(log):
    result = track(log, "notes_directory/x.md", author="agent")
    assert isinstance(result, Reject) and result.reason == RejectReason.APPROVAL_REQUIRED
    assert log.head().type == EventType.REJECTED_CLAIM


def test_system_arrival_requires_a_live_track(log, cas):
    digest = cas.put(b"tracked bytes")
    assert isinstance(track(log, "notes_directory/x.md"), Accept)
    result = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": digest, "source_uri": "notes_directory/x.md"},
        },
        "system",
    )
    assert isinstance(result, Accept)


def test_system_arrival_of_untracked_uri_is_forbidden(log, cas):
    digest = cas.put(b"unwatched")
    result = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": digest, "source_uri": "notes_directory/y.md"},
        },
        "system",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.FORBIDDEN
    assert log.head().type == EventType.REJECTED_CLAIM


def test_system_may_write_nothing_but_arrivals(log, cas):
    digest = cas.put(b"x")
    for event_type, payload in (
        ("belief-added", {"sha256": digest}),
        ("fact-added", {"claim": "k", "kind": "name", "value": "v"}),
        ("topic-create", {"id": "t1"}),
        ("link", {"claim": digest, "target": span(digest), "relation": "supports"}),
    ):
        result = log.append({"type": event_type, "payload": payload}, "system")
        assert isinstance(result, Reject) and result.reason == RejectReason.FORBIDDEN


def test_system_arrival_requires_source_uri(log, cas):
    digest = cas.put(b"x")
    assert isinstance(track(log, "notes_directory/x.md"), Accept)
    result = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest}}, "system"
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.FORBIDDEN


def test_system_may_not_restamp_a_kind(log, cas):
    first = cas.put(b"first")
    assert isinstance(
        log.append(
            {
                "type": "artifact-arrived",
                "payload": {
                    "sha256": first,
                    "source_uri": "notes_directory/x.md",
                    "kind": "note",
                },
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(track(log, "notes_directory/x.md"), Accept)

    restamp = log.append(
        {
            "type": "artifact-arrived",
            "payload": {
                "sha256": cas.put(b"second"),
                "source_uri": "notes_directory/x.md",
                "kind": "decision",
            },
        },
        "system",
    )
    assert isinstance(restamp, Reject) and restamp.reason == RejectReason.FORBIDDEN

    inherit = log.append(
        {
            "type": "artifact-arrived",
            "payload": {
                "sha256": cas.put(b"third"),
                "source_uri": "notes_directory/x.md",
                "kind": "note",
            },
        },
        "system",
    )
    assert isinstance(inherit, Accept)


def test_system_kind_guard_follows_the_document_head(log, cas):
    """D1(note) -> D2(no kind): the head is unkinded, so a kind is a restamp."""
    first = cas.put(b"first")
    assert isinstance(
        log.append(
            {
                "type": "artifact-arrived",
                "payload": {
                    "sha256": first,
                    "source_uri": "notes_directory/x.md",
                    "kind": "note",
                },
            },
            "human",
        ),
        Accept,
    )
    second = cas.put(b"second")
    assert isinstance(
        log.append(
            {
                "type": "artifact-arrived",
                "payload": {"sha256": second, "source_uri": "notes_directory/x.md"},
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(track(log, "notes_directory/x.md"), Accept)

    restamp = log.append(
        {
            "type": "artifact-arrived",
            "payload": {
                "sha256": cas.put(b"third"),
                "source_uri": "notes_directory/x.md",
                "kind": "note",
            },
        },
        "system",
    )
    assert isinstance(restamp, Reject) and restamp.reason == RejectReason.FORBIDDEN

    plain = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": cas.put(b"fourth"), "source_uri": "notes_directory/x.md"},
        },
        "system",
    )
    assert isinstance(plain, Accept)


def test_system_may_not_supersede_another_documents_version(log, cas):
    assert isinstance(track(log, "notes_directory/x.md"), Accept)
    ours = cas.put(b"ours")
    assert isinstance(
        log.append(
            {
                "type": "artifact-arrived",
                "payload": {"sha256": ours, "source_uri": "notes_directory/x.md"},
            },
            "human",
        ),
        Accept,
    )
    theirs = cas.put(b"theirs")
    assert isinstance(
        log.append(
            {
                "type": "artifact-arrived",
                "payload": {"sha256": theirs, "source_uri": "notes_directory/y.md"},
            },
            "human",
        ),
        Accept,
    )

    cross = log.append(
        {
            "type": "artifact-arrived",
            "payload": {
                "sha256": cas.put(b"new"),
                "source_uri": "notes_directory/x.md",
                "supersedes": theirs,
            },
        },
        "system",
    )
    assert isinstance(cross, Reject) and cross.reason == RejectReason.FORBIDDEN

    same = log.append(
        {
            "type": "artifact-arrived",
            "payload": {
                "sha256": cas.put(b"next"),
                "source_uri": "notes_directory/x.md",
                "supersedes": ours,
            },
        },
        "system",
    )
    assert isinstance(same, Accept)


def test_withdraw_track_untracks_the_source(log, cas):
    tracked = track(log, "notes_directory/x.md")
    assert isinstance(tracked, Accept)
    assert isinstance(
        log.append(
            {"type": "withdraw", "payload": {"target": tracked.event.hash, "reason": "false"}},
            "human",
        ),
        Accept,
    )
    result = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": cas.put(b"x"), "source_uri": "notes_directory/x.md"},
        },
        "system",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.FORBIDDEN


def test_reopen_rebuilds_the_track_ledger(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    assert isinstance(track(log, "notes_directory/x.md"), Accept)
    log.close()

    reopened = Log(tmp_path / "log.db", cas)
    result = reopened.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": cas.put(b"x"), "source_uri": "notes_directory/x.md"},
        },
        "system",
    )
    assert isinstance(result, Accept)


def test_agent_cannot_mirror(log, cas):
    """The agent still goes through the queue; it has no mirror capability."""
    assert isinstance(track(log, "notes_directory/x.md"), Accept)
    result = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": cas.put(b"x"), "source_uri": "notes_directory/x.md"},
        },
        "agent",
    )
    assert isinstance(result, Reject) and result.reason == RejectReason.APPROVAL_REQUIRED


# --------------------------------------------------------------- pre-flight

def test_preflight_does_not_append(log, cas):
    digest = cas.put(b"x")
    event = {"type": "artifact-arrived", "payload": {"sha256": digest}}
    assert log.preflight(event, "human") is None
    assert log.head() is None  # nothing chained


def test_preflight_refusal_is_not_recorded(log):
    event = {"type": "belief-added", "payload": {"sha256": "a" * 64}}
    refusal = log.preflight(event, "agent")
    assert isinstance(refusal, Reject)
    assert refusal.reason == RejectReason.APPROVAL_REQUIRED
    assert log.head() is None  # no rejected-claim either


def test_preflight_refuses_a_bad_event_without_recording(log):
    refusal = log.preflight({"type": "bogus", "payload": {}}, "human")
    assert refusal is not None and refusal.reason == RejectReason.UNKNOWN_TYPE
    assert log.head() is None


def test_preflight_matches_append_for_the_mirror(log, cas):
    assert isinstance(track(log, "notes_directory/x.md"), Accept)
    digest = cas.put(b"x")
    event = {
        "type": "artifact-arrived",
        "payload": {"sha256": digest, "source_uri": "notes_directory/x.md"},
    }
    assert log.preflight(event, "system") is None
    assert isinstance(log.append(event, "system"), Accept)


# ----------------------------------------------------------------- permissions


def test_store_is_created_owner_only(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    topic(log, "t1")

    assert stat.S_IMODE((tmp_path / "log.db").stat().st_mode) == 0o600
    assert stat.S_IMODE((tmp_path / "log.db.head").stat().st_mode) == 0o600
    assert stat.S_IMODE(tmp_path.stat().st_mode) == 0o700
