"""Tests for bonsai.fold — the deterministic projection."""

import os
import subprocess
import sys
from pathlib import Path

from bonsai.projection.checkpoint import fold_to_json
from bonsai.projection.fold import (
    fold,
    membership_key,
    resolved_items,
    tracked_facts,
)
from bonsai.substrate.cas import CAS
from bonsai.substrate.events import ArtifactKind, EventType, FactKind, LinkRelation
from bonsai.substrate.identity import Span, canonical_json, claim_id
from bonsai.substrate.log import Accept, Log, Reject

# Runs in a fresh interpreter: builds a scripted log exercising every pool —
# with sets (multiple topics, memberships, links) and dict-derived output — and
# prints the digest of the canonical serialization of its fold.
_FOLD_DIGEST_SCRIPT = '''
import hashlib, sys, tempfile
from pathlib import Path

sys.path.insert(0, "__SRC__")
from bonsai.substrate.cas import CAS
from bonsai.projection.checkpoint import fold_to_json
from bonsai.projection.fold import fold, membership_key
from bonsai.substrate.identity import canonical_json
from bonsai.substrate.log import Log

root = Path(tempfile.mkdtemp())
cas = CAS.local(root / "cas")
log = Log(root / "log.db", cas)

e1 = cas.put(b"paper one")
e2 = cas.put(b"paper two")
b1 = cas.put(b"belief one")
b2 = cas.put(b"belief two")
pointer = lambda d: {"hash": d, "offset": 0, "length": 3}
add = lambda t, p: log.append({"type": t, "payload": p}, "human")

add("topic-create", {"id": "t1", "name": "Alpha"})
add("topic-create", {"id": "t2"})
add("artifact-arrived", {"sha256": e1, "kind": "source"})
add("artifact-arrived", {"sha256": e2})
add("belief-added", {"sha256": b1})
add("belief-added", {"sha256": b2})
add("link", {"claim": b1, "target": pointer(e1), "relation": "supports"})
add("link", {"claim": b2, "target": pointer(e2), "relation": "contradicts"})
add("fact-added", {"claim": "deploy.hash", "kind": "value", "value": "aaa",
                   "cites": [pointer(e1)]})
add("fact-added", {"claim": "chosen.x", "kind": "value", "value": "we chose X",
                   "cites": [pointer(e1)]})
add("fact-added", {"claim": membership_key("t1", b1), "kind": "membership", "value": b1})
add("fact-added", {"claim": membership_key("t2", b2), "kind": "membership", "value": b2})
add("fact-added", {"claim": "New Alpha", "kind": "name", "value": "t1"})
add("edge", {"from": "t1", "to": "t2", "relation": "subtopic"})
add("edge", {"from": "t1", "to": "t2", "relation": "see-also"})
add("sensitivity-mark", {"target": e1, "level": "high"})

print(hashlib.sha256(canonical_json(fold_to_json(fold(log)))).hexdigest())
'''


def arrive(log: Log, cas: CAS, data: bytes = b"artifact bytes"):
    digest = cas.put(data)
    result = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest}}, "human"
    )
    assert isinstance(result, Accept)
    return digest, result.event


def topic(log: Log, topic_id: str):
    result = log.append({"type": "topic-create", "payload": {"id": topic_id}}, "human")
    assert isinstance(result, Accept)
    return result.event


def edge(log: Log, frm: str, to: str, relation: str = "subtopic"):
    return log.append(
        {"type": "edge", "payload": {"from": frm, "to": to, "relation": relation}},
        "human",
    )


def fact(log: Log, claim: str, kind: str, value, cites=None, reason=None):
    payload: dict = {"claim": claim, "kind": kind, "value": value}
    if cites is not None:
        payload["cites"] = cites
    if reason is not None:
        payload["reasonText"] = reason
    return log.append({"type": "fact-added", "payload": payload}, "human")


def link(log: Log, claim: str, target: dict, relation: str = "supports"):
    result = log.append(
        {"type": "link", "payload": {"claim": claim, "target": target, "relation": relation}},
        "human",
    )
    assert isinstance(result, Accept)
    return result.event


def span(digest: str, offset: int = 0, length: int = 1) -> dict:
    return {"hash": digest, "offset": offset, "length": length}


def test_empty_log_folds_empty(log):
    result = fold(log)
    assert result.seq == 0
    assert result.topics == {}
    assert result.artifacts == {}
    assert result.beliefs == {}
    assert result.facts == {}
    assert result.misc == []


def test_belief_hypothesis(log, cas):
    digest = cas.put(b"bare claim")
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human"), Accept
    )
    assert fold(log).beliefs[digest].standing == "hypothesis"


def test_belief_substantiated(log, cas):
    artifact, _ = arrive(log, cas)
    belief = cas.put(b"grounded claim")
    log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    link(log, belief, span(artifact, 0, 5))
    assert fold(log).beliefs[belief].standing == "substantiated"


def test_belief_unsubstantiated_after_refutation(log, cas):
    artifact, arrival = arrive(log, cas)
    belief = cas.put(b"doomed claim")
    log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    link(log, belief, span(artifact, 0, 5))
    assert fold(log).beliefs[belief].standing == "substantiated"

    withdraw = log.append(
        {"type": "withdraw", "payload": {"target": arrival.hash, "reason": "false"}}, "human"
    )
    assert isinstance(withdraw, Accept)

    result = fold(log)
    assert result.beliefs[belief].standing == "unsubstantiated"
    # refutation propagated with no write to the belief itself
    belief_events = [e for e in log.events() if e.type == EventType.BELIEF_ADDED]
    assert len(belief_events) == 1


def test_choice_fact_is_content_with_reason(log, cas):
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
    result = fold(log)
    entry = result.facts[(FactKind.CHOICE, claim_id("boot"))]
    assert entry.value == "systemd-boot"
    assert entry.reason_text == "simpler for UEFI-only"
    # a choice is content: unfiled, it renders in `misc` (unlike membership/track)
    assert claim_id("boot") in result.misc


def test_a_historical_decision_fact_still_folds(log, cas):
    """D86 retired the kind from writes; a historical log must still fold.

    The gate now refuses a new decision fact, so the event is chained directly
    to stand in for a log written before the retirement.
    """
    event = log._chain(
        EventType.FACT_ADDED,
        {"claim": "legacy", "kind": "decision", "value": "kept"},
        "human",
    )
    log._apply(event)
    entry = fold(log).facts[(FactKind.DECISION, claim_id("legacy"))]
    assert entry.value == "kept"
    assert entry.reason_text is None


def test_sensitivity_inherits_through_a_choice_cite(log, cas):
    artifact, _ = arrive(log, cas, b"secret bytes")
    assert isinstance(
        log.append(
            {"type": "sensitivity-mark", "payload": {"target": artifact, "level": "high"}},
            "human",
        ),
        Accept,
    )
    assert isinstance(
        fact(
            log,
            "chosen",
            "choice",
            "x",
            cites=[span(artifact, 0, 3)],
            reason="the evidence says so",
        ),
        Accept,
    )
    result = fold(log)
    assert artifact in result.sensitivity
    assert claim_id("chosen") in result.sensitivity


def test_latest_wins_on_claim(log, cas):
    artifact, _ = arrive(log, cas)
    assert isinstance(
        fact(log, "k", "value", "first", cites=[span(artifact, 0, 3)]), Accept
    )
    assert isinstance(
        fact(log, "k", "value", "second", cites=[span(artifact, 0, 3)]), Accept
    )
    result = fold(log)
    assert len(result.facts) == 1
    assert result.facts[(FactKind.VALUE, claim_id("k"))].value == "second"


def test_fact_replaced_supersedes(log, cas):
    artifact, _ = arrive(log, cas)
    assert isinstance(fact(log, "deploy", "value", "aaa", cites=[span(artifact, 0, 3)]), Accept)
    replaced = log.append(
        {
            "type": "fact-replaced",
            "payload": {
                "claim": "deploy",
                "kind": "value",
                "value": "bbb",
                "cites": [span(artifact, 0, 3)],
            },
        },
        "human",
    )
    assert isinstance(replaced, Accept)
    entry = fold(log).facts[(FactKind.VALUE, claim_id("deploy"))]
    assert entry.value == "bbb"
    assert entry.cites == [Span.from_pointer(span(artifact, 0, 3))]


def test_withdraw_removes_from_live_view(log, cas):
    belief = cas.put(b"temporary")
    added = log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    assert isinstance(added, Accept)
    assert belief in fold(log).beliefs

    withdraw = log.append(
        {"type": "withdraw", "payload": {"target": added.event.hash, "reason": "replaced"}},
        "human",
    )
    assert isinstance(withdraw, Accept)

    assert belief not in fold(log).beliefs
    # point-in-time: the fold before the withdraw still shows it live
    assert belief in fold(log, seq=added.event.seq).beliefs


def test_misc_renders_unlinked(log, cas):
    topic(log, "t1")
    artifact, _ = arrive(log, cas)
    belief = cas.put(b"filed belief")
    log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    assert isinstance(fact(log, membership_key("t1", belief), "membership", belief), Accept)

    result = fold(log)
    assert result.membership == {"t1": {belief}}
    assert belief not in result.misc
    assert artifact in result.misc


def test_cycle_backstop(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    for topic_id in ("a", "b", "c"):
        log._chain(EventType.TOPIC_CREATE, {"id": topic_id}, "human")
    log._chain(EventType.EDGE, {"from": "a", "to": "b", "relation": "subtopic"}, "human")
    log._chain(EventType.EDGE, {"from": "b", "to": "c", "relation": "subtopic"}, "human")
    log._chain(EventType.EDGE, {"from": "c", "to": "a", "relation": "subtopic"}, "human")

    first = fold(log)
    second = fold(log)
    assert first == second  # deterministic on a cyclic (gated-invalid) log
    assert first.topics["a"].ancestors(first.topics) == {"b", "c"}


def test_rejected_claim_not_in_traversal(log, cas):
    ghost = cas.put(b"never landed")
    result = log.append({"type": "belief-added", "payload": {"sha256": ghost}}, "agent")
    assert isinstance(result, Reject)

    folded = fold(log)
    assert folded.beliefs == {}
    assert ghost not in folded.misc
    assert any(e.type == EventType.REJECTED_CLAIM for e in log.events())


def test_transitivity_computed(log):
    for topic_id in ("a", "b", "c"):
        topic(log, topic_id)
    edge(log, "a", "b")
    edge(log, "b", "c")
    result = fold(log)
    assert result.topics["c"].ancestors(result.topics) == {"a", "b"}
    assert result.topics["b"].ancestors(result.topics) == {"a"}
    # transitivity is computed, never stored as an edge
    assert result.topics["a"].subtopics == {"b"}
    assert "c" not in result.topics["a"].subtopics


def test_traversal_dedupes(log):
    for topic_id in ("a", "b", "c", "d"):
        topic(log, topic_id)
    edge(log, "a", "b")
    edge(log, "a", "c")
    edge(log, "b", "d")
    edge(log, "c", "d")
    result = fold(log)
    # d is reachable from a by two paths; the set surfaces it once
    assert result.topics["d"].ancestors(result.topics) == {"a", "b", "c"}


def test_sensitivity_inheritance(log, cas):
    artifact, _ = arrive(log, cas, b"private source")
    belief = cas.put(b"citing belief")
    log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    link(log, belief, span(artifact, 0, 7))
    assert isinstance(fact(log, "k", "value", 1, cites=[span(artifact, 0, 3)]), Accept)
    mark = log.append(
        {"type": "sensitivity-mark", "payload": {"target": artifact, "level": "confidential"}},
        "human",
    )
    assert isinstance(mark, Accept)

    result = fold(log)
    assert result.sensitivity[artifact] == "confidential"
    assert result.sensitivity[belief] is None
    assert result.sensitivity[claim_id("k")] is None


def test_names_registry(log):
    assert isinstance(
        log.append({"type": "topic-create", "payload": {"id": "t1", "name": "First"}}, "human"),
        Accept,
    )
    topic(log, "t2")
    assert isinstance(fact(log, "Alpha", "name", "t1"), Accept)
    assert isinstance(fact(log, "Beta", "name", "t1"), Accept)
    result = fold(log)
    assert result.topics["t1"].name == "Beta"
    assert result.topics["t2"].name is None
    assert result.names == {"Alpha": "t1", "Beta": "t1"}

    replaced = log.append(
        {"type": "fact-replaced", "payload": {"claim": "Beta", "kind": "name", "value": "t2"}},
        "human",
    )
    assert isinstance(replaced, Accept)
    result = fold(log)
    assert result.names["Beta"] == "t2"
    assert result.topics["t2"].name == "Beta"
    assert result.topics["t1"].name == "Alpha"


def test_fold_exposes_links_and_claim_strings(log, cas):
    source, _ = arrive(log, cas, b"a primary source")
    note = cas.put(b"my commentary")
    assert isinstance(
        log.append(
            {"type": "artifact-arrived", "payload": {"sha256": note, "kind": "note"}},
            "human",
        ),
        Accept,
    )
    belief = cas.put(b"a claim")
    log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    link(log, belief, span(source, 0, 4))  # an unkinded artifact
    link(log, belief, span(note, 0, 4))  # kind: note
    assert isinstance(
        fact(log, "deploy.hash", "value", "abc", cites=[span(source, 0, 4)]), Accept
    )

    result = fold(log)
    supports = [
        record for record in result.links if record.relation is LinkRelation.SUPPORTS
    ]
    assert len(supports) == 2
    assert {record.target_kind for record in supports} == {None, ArtifactKind.NOTE}
    assert {record.claim for record in supports} == {belief}
    entry = result.facts[(FactKind.VALUE, claim_id("deploy.hash"))]
    assert entry.claim == "deploy.hash"


def test_fold_is_pure(log, cas):
    artifact, arrival = arrive(log, cas)
    belief = cas.put(b"claim")
    log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    link(log, belief, span(artifact, 0, 3))
    assert fold(log) == fold(log)
    assert fold(log, seq=arrival.seq) == fold(log, seq=arrival.seq)
    # and byte-stable through the canonical serialization, not just dataclass eq
    assert canonical_json(fold_to_json(fold(log))) == canonical_json(
        fold_to_json(fold(log))
    )


def test_fold_is_deterministic_across_hash_seeds(tmp_path: Path):
    """C2: the fold must not depend on set/dict iteration order (PYTHONHASHSEED).

    Same-process comparison cannot catch this — a set-order leak is stable within
    one process. So the fold is built and serialized in separate interpreters
    under different hash seeds, and the digests must agree.
    """
    src = str(Path(__file__).resolve().parent.parent / "src")
    script = _FOLD_DIGEST_SCRIPT.replace("__SRC__", src)

    digests = set()
    for seed in ("0", "1", "987654"):
        completed = subprocess.run(
            [sys.executable, "-c", script],
            capture_output=True,
            text=True,
            check=True,
            env={**os.environ, "PYTHONHASHSEED": seed},
        )
        digests.add(completed.stdout.strip())

    assert len(digests) == 1, digests
    digest = next(iter(digests))
    assert len(digest) == 64 and all(c in "0123456789abcdef" for c in digest), digest


def test_golden_log_fold(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)

    e1 = cas.put(b"paper one")
    b1 = cas.put(b"belief one")
    b2 = cas.put(b"belief two")
    e2 = cas.put(b"paper two")

    assert isinstance(
        log.append({"type": "topic-create", "payload": {"id": "t1", "name": "Alpha"}}, "human"),
        Accept,
    )
    topic(log, "t2")
    assert isinstance(
        log.append(
            {
                "type": "artifact-arrived",
                "payload": {"sha256": e1, "mime": "text/plain", "kind": "source"},
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(log.append({"type": "belief-added", "payload": {"sha256": b1}}, "human"), Accept)
    link(log, b1, span(e1, 0, 5))
    assert isinstance(fact(log, "deploy.hash", "value", "aaa", cites=[span(e1, 0, 3)]), Accept)
    assert isinstance(
        log.append(
            {
                "type": "fact-replaced",
                "payload": {
                    "claim": "deploy.hash",
                    "kind": "value",
                    "value": "bbb",
                    "cites": [span(e1, 0, 3)],
                },
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(
        fact(log, "chosen.x", "value", "we chose X", cites=[span(e1, 0, 3)]), Accept
    )
    assert isinstance(fact(log, membership_key("t1", b1), "membership", b1), Accept)
    assert isinstance(fact(log, "New Alpha", "name", "t1"), Accept)
    assert isinstance(edge(log, "t1", "t2"), Accept)
    assert isinstance(
        log.append({"type": "sensitivity-mark", "payload": {"target": e1, "level": "high"}}, "human"),
        Accept,
    )

    e2_arrival = log.append({"type": "artifact-arrived", "payload": {"sha256": e2}}, "human")
    assert isinstance(e2_arrival, Accept)
    assert isinstance(log.append({"type": "belief-added", "payload": {"sha256": b2}}, "human"), Accept)
    link(log, b2, span(e2, 0, 5))
    assert isinstance(
        log.append(
            {"type": "withdraw", "payload": {"target": e2_arrival.event.hash, "reason": "false"}},
            "human",
        ),
        Accept,
    )

    ghost = cas.put(b"ghost belief")
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": ghost}}, "agent"), Reject
    )

    result = fold(log)
    assert result.seq == log.head().seq

    assert set(result.topics) == {"t1", "t2"}
    assert result.topics["t1"].name == "New Alpha"
    assert result.topics["t2"].name is None
    assert result.topics["t1"].subtopics == {"t2"}
    assert result.topics["t2"].ancestors(result.topics) == {"t1"}

    assert set(result.artifacts) == {e1}
    assert result.artifacts[e1].mime == "text/plain"
    assert result.artifacts[e1].kind is ArtifactKind.SOURCE
    assert result.beliefs[b1].standing == "substantiated"
    assert result.beliefs[b2].standing == "unsubstantiated"

    value_fact = result.facts[(FactKind.VALUE, claim_id("deploy.hash"))]
    assert value_fact.value == "bbb"
    assert value_fact.claim == "deploy.hash"
    assert result.facts[(FactKind.VALUE, claim_id("chosen.x"))].value == "we chose X"
    assert result.membership == {"t1": {b1}}
    assert result.names == {"New Alpha": "t1"}

    value_cid = claim_id("deploy.hash")
    assert result.sensitivity[e1] == "high"
    assert result.sensitivity[b1] is None
    assert result.sensitivity[value_cid] is None

    # misc is content with zero membership: e1 and b2 are unlinked, b1 is linked
    # into t1, and the value facts are content. Membership and name
    # facts are organizational and excluded.
    assert set(result.misc) == {e1, b2, value_cid, claim_id("chosen.x")}
    assert ghost not in result.beliefs


def test_kind_follows_the_latest_carrying_arrival(log, cas):
    """D60: a later arrival's kind wins; an arrival without one never clears it."""
    digest = cas.put(b"a living document")
    assert isinstance(
        log.append(
            {"type": "artifact-arrived", "payload": {"sha256": digest, "kind": "note"}},
            "human",
        ),
        Accept,
    )
    assert isinstance(
        log.append(
            {"type": "artifact-arrived", "payload": {"sha256": digest, "kind": "source"}},
            "human",
        ),
        Accept,
    )
    assert fold(log).artifacts[digest].kind is ArtifactKind.SOURCE

    # An arrival with no kind is not a re-classification.
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": {"sha256": digest}}, "human"),
        Accept,
    )
    assert fold(log).artifacts[digest].kind is ArtifactKind.SOURCE


def test_schema_kind_is_an_artifact_kind(log, cas):
    """D64: a schema is an ordinary artifact with a reader-facing kind."""
    digest = cas.put(b"# Store guide\n\nStart at _root.")
    assert isinstance(
        log.append(
            {"type": "artifact-arrived", "payload": {"sha256": digest, "kind": "schema"}},
            "human",
        ),
        Accept,
    )
    assert fold(log).artifacts[digest].kind is ArtifactKind.SCHEMA

    belief = cas.put(b"the guide explains the store")
    log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human")
    link(log, belief, span(digest, 0, 5))
    assert [record.target_kind for record in fold(log).links] == [ArtifactKind.SCHEMA]


def test_artifact_supersedes_marks_the_predecessor_non_current(log, cas):
    """D62: currency is derived from liveness; withdrawing the successor restores."""
    first, _ = arrive(log, cas, b"version one")
    second = cas.put(b"version two")
    appended = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": second, "supersedes": first},
        },
        "human",
    )
    assert isinstance(appended, Accept)

    result = fold(log)
    assert result.artifacts[first].current is False
    assert result.artifacts[second].current is True
    assert result.superseded_by == {first: [second]}

    assert isinstance(
        log.append(
            {
                "type": "withdraw",
                "payload": {"target": appended.event.hash, "reason": "replaced"},
            },
            "human",
        ),
        Accept,
    )
    result = fold(log)
    assert second not in result.artifacts
    assert result.artifacts[first].current is True
    assert result.superseded_by == {}


def test_membership_resolves_to_the_current_head(log, cas):
    """D63: filing a superseded version resolves to its live head."""
    first, _ = arrive(log, cas, b"doc version one")
    topic(log, "t1")
    assert isinstance(
        fact(log, membership_key("t1", first), "membership", first), Accept
    )
    second = cas.put(b"doc version two")
    assert isinstance(
        log.append(
            {
                "type": "artifact-arrived",
                "payload": {"sha256": second, "supersedes": first},
            },
            "human",
        ),
        Accept,
    )

    result = fold(log)
    assert resolved_items(result, "t1") == {second: {first}}
    # The raw membership is untouched: the fact still names the filed digest.
    assert result.membership == {"t1": {first}}
    # Filing any version covers the whole lineage, so nothing is unlinked.
    assert result.misc == []


def test_misc_excludes_organizational_facts(log, cas):
    unlinked, _ = arrive(log, cas, b"unlinked artifact")
    filed, _ = arrive(log, cas, b"filed artifact")
    topic(log, "t1")
    assert isinstance(fact(log, membership_key("t1", filed), "membership", filed), Accept)
    assert isinstance(
        fact(log, "chosen.x", "value", "we chose X", cites=[span(unlinked, 0, 3)]), Accept
    )
    assert isinstance(fact(log, "One", "name", "t1"), Accept)

    result = fold(log)
    # content items with zero membership
    assert unlinked in result.misc
    assert claim_id("chosen.x") in result.misc
    # the filed artifact is not, and neither are the organizational facts
    assert filed not in result.misc
    assert claim_id(membership_key("t1", filed)) not in result.misc
    assert claim_id("One") not in result.misc


def test_misc_excludes_track_facts(log):
    """D79: a track fact is organizational ("watched"), not content."""
    assert isinstance(fact(log, "notes_directory/x.md", "track", True), Accept)
    result = fold(log)
    tracked_id = claim_id("notes_directory/x.md")
    assert tracked_id in {cid for _kind, cid in result.facts}
    assert tracked_id not in result.misc


def test_tracked_facts_are_latest_live_per_uri(log):
    assert isinstance(fact(log, "a.md", "track", True), Accept)
    assert isinstance(fact(log, "b.md", "track", True), Accept)
    replaced = fact(log, "a.md", "track", False)
    assert isinstance(replaced, Accept)

    tracked = tracked_facts(fold(log))
    assert set(tracked) == {"a.md", "b.md"}
    assert tracked["a.md"].value is False  # latest wins under the same key
    assert tracked["a.md"].seq > tracked["b.md"].seq

    withdrawn = log.append(
        {"type": "withdraw", "payload": {"target": replaced.event.hash, "reason": "false"}},
        "human",
    )
    assert isinstance(withdrawn, Accept)
    tracked = tracked_facts(fold(log))
    assert set(tracked) == {"a.md", "b.md"}
    assert tracked["a.md"].value is True  # the earlier live fact is current again


def test_claim_keys_are_spelling_independent(log, cas):
    """NFC and NFD spellings of one key are one identity, not two facts."""
    nfc, nfd = "caf\u00e9", "cafe\u0301"
    assert nfc != nfd
    artifact, _ = arrive(log, cas)
    cite = [span(artifact, 0, 3)]
    assert isinstance(fact(log, nfd, "value", "first", cites=cite), Accept)
    assert isinstance(fact(log, nfc, "value", "second", cites=cite), Accept)

    values = [
        entry for (kind, _cid), entry in fold(log).facts.items()
        if kind == FactKind.VALUE
    ]
    assert len(values) == 1  # one identity, latest wins
    assert values[0].value == "second"


def test_topic_ids_are_spelling_independent(log):
    topic(log, "cafe\u0301")  # created with the NFD spelling
    topic(log, "tea")
    # accepted only because the gate holds the id normalized to NFC
    assert isinstance(edge(log, "cafe\u0301", "tea", "see-also"), Accept)

    result = fold(log)
    assert sorted(result.topics) == ["caf\u00e9", "tea"]


def test_belief_lineage_marks_current_heads(log, cas):
    old = cas.put(b"the old position")
    new = cas.put(b"the new position")
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": old}}, "human"), Accept
    )
    assert isinstance(
        log.append(
            {"type": "belief-added", "payload": {"sha256": new, "supersedes": old}},
            "human",
        ),
        Accept,
    )

    result = fold(log)
    assert result.beliefs[old].supersedes is None
    assert result.beliefs[old].current is False  # superseded by `new`
    assert result.beliefs[new].supersedes == old
    assert result.beliefs[new].current is True


def test_lineage_currency_follows_liveness(log, cas):
    old = cas.put(b"old")
    new = cas.put(b"new")
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": old}}, "human"), Accept
    )
    added = log.append(
        {"type": "belief-added", "payload": {"sha256": new, "supersedes": old}}, "human"
    )
    assert isinstance(added, Accept)
    assert fold(log).beliefs[old].current is False

    # withdraw the superseder: its predecessor is current again (derived, no write)
    assert isinstance(
        log.append(
            {"type": "withdraw", "payload": {"target": added.event.hash, "reason": "false"}},
            "human",
        ),
        Accept,
    )
    result = fold(log)
    assert new not in result.beliefs
    assert result.beliefs[old].current is True
