"""Tests for bonsai.checkpoint — verifiable fold snapshots outside the log."""

import json
import sqlite3

import pytest

from bonsai.projection.checkpoint import (
    load_checkpoint,
    save_checkpoint,
    verify_checkpoint,
)
from bonsai.projection.fold import fold, membership_key
from bonsai.substrate.cas import CAS
from bonsai.substrate.events import ArtifactKind, FactKind
from bonsai.substrate.identity import canonical_json, claim_id, sha256_hex
from bonsai.substrate.log import Accept, Log


def _seed(log: Log, cas: CAS) -> None:
    """A small log whose fold exercises every pool, for round-trip coverage."""
    artifact = cas.put(b"source bytes")
    belief = cas.put(b"a belief")
    span = {"hash": artifact, "offset": 0, "length": 6}
    assert isinstance(
        log.append({"type": "topic-create", "payload": {"id": "t1", "name": "One"}}, "human"),
        Accept,
    )
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": {"sha256": artifact, "kind": "source"}}, "human"),
        Accept,
    )
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": belief}}, "human"), Accept
    )
    assert isinstance(
        log.append(
            {
                "type": "link",
                "payload": {"claim": belief, "target": span, "relation": "supports"},
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {"claim": "k", "kind": "value", "value": "aaa", "cites": [span]},
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {
                    "claim": membership_key("t1", belief),
                    "kind": "membership",
                    "value": belief,
                },
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(
        log.append(
            {"type": "fact-added", "payload": {"claim": "One Renamed", "kind": "name", "value": "t1"}},
            "human",
        ),
        Accept,
    )
    assert isinstance(
        log.append({"type": "sensitivity-mark", "payload": {"target": artifact}}, "human"),
        Accept,
    )


def test_checkpoint_verify_true(log, cas):
    _seed(log, cas)
    folded = fold(log)
    data = save_checkpoint(folded, log.head().hash)
    assert verify_checkpoint(data, log) is True
    assert load_checkpoint(data) == folded


def test_checkpoint_verify_fails_after_mutation(log, cas):
    _seed(log, cas)
    data = save_checkpoint(fold(log), log.head().hash)

    corrupted = data.replace(b'"aaa"', b'"bbb"')  # valid JSON, wrong content
    assert corrupted != data
    assert verify_checkpoint(corrupted, log) is False

    flipped = data[:-1] + bytes([data[-1] ^ 1])  # no longer valid JSON
    assert verify_checkpoint(flipped, log) is False


def test_checkpoint_binds_head_hash(log, cas):
    _seed(log, cas)
    data = save_checkpoint(fold(log), sha256_hex(b"not the head"))
    assert verify_checkpoint(data, log) is False


def test_checkpoint_at_seq_survives_later_appends(log, cas):
    _seed(log, cas)
    marker = log.append({"type": "topic-create", "payload": {"id": "t2"}}, "human")
    assert isinstance(marker, Accept)
    checkpoint = save_checkpoint(fold(log, marker.event.seq), marker.event.hash)

    log.append({"type": "topic-create", "payload": {"id": "t3"}}, "human")
    assert verify_checkpoint(checkpoint, log) is True


def test_empty_fold_checkpoint(log):
    data = save_checkpoint(fold(log), "")
    assert verify_checkpoint(data, log) is True


def test_load_checkpoint_rejects_garbage():
    with pytest.raises(ValueError):
        load_checkpoint(b"not a checkpoint")


def test_verify_checkpoint_rejects_garbage(log):
    assert verify_checkpoint(b"junk", log) is False


def test_verify_checkpoint_tolerates_malformed_fold_shapes(log, cas):
    """A wrong-shaped fold reads as 'not verified', never as an exception."""
    _seed(log, cas)
    good = json.loads(save_checkpoint(fold(log), log.head().hash))

    for bad_fold in ([], "not an object", 42, {"topics": []}, {"membership": []}, {"links": {}}):
        document = {**good, "fold": bad_fold}
        assert verify_checkpoint(json.dumps(document).encode(), log) is False


def test_load_checkpoint_rejects_malformed_fold_shape(log, cas):
    _seed(log, cas)
    document = json.loads(save_checkpoint(fold(log), log.head().hash))
    document["fold"] = {"topics": []}  # a list where an object is expected
    with pytest.raises(ValueError):
        load_checkpoint(json.dumps(document).encode())


def test_checkpoint_round_trips_lineage(log, cas):
    old = cas.put(b"old claim")
    new = cas.put(b"new claim")
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": old}}, "human"), Accept
    )
    assert isinstance(
        log.append(
            {"type": "belief-added", "payload": {"sha256": new, "supersedes": old}}, "human"
        ),
        Accept,
    )

    folded = fold(log)
    assert folded.beliefs[old].current is False
    assert folded.beliefs[new].current is True

    data = save_checkpoint(folded, log.head().hash)
    assert load_checkpoint(data) == folded  # supersedes + current round-trip
    assert verify_checkpoint(data, log) is True


def test_verify_checkpoint_fails_on_a_broken_log(log, cas):
    _seed(log, cas)
    data = save_checkpoint(fold(log), log.head().hash)
    assert verify_checkpoint(data, log) is True

    log.close()
    connection = sqlite3.connect(log.path)
    connection.execute("UPDATE events SET author = 'mallory' WHERE seq = 1")
    connection.commit()
    connection.close()

    assert verify_checkpoint(data, Log(log.path, cas)) is False


def test_checkpoint_round_trips_schema_kind(log, cas):
    digest = cas.put(b"# Store guide\n")
    assert isinstance(
        log.append(
            {"type": "artifact-arrived", "payload": {"sha256": digest, "kind": "schema"}},
            "human",
        ),
        Accept,
    )
    folded = fold(log)
    data = save_checkpoint(folded, log.head().hash)
    restored = load_checkpoint(data)
    assert restored == folded
    assert restored.artifacts[digest].kind is ArtifactKind.SCHEMA


def test_choice_reason_round_trips(log, cas):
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
    folded = fold(log)
    data = save_checkpoint(folded, log.head().hash)
    restored = load_checkpoint(data)
    assert restored.facts[(FactKind.CHOICE, claim_id("boot"))].reason_text == (
        "simpler for UEFI-only"
    )
    assert verify_checkpoint(data, log) is True


def test_a_checkpoint_written_before_reason_text_loads(log, cas):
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
    document = json.loads(save_checkpoint(fold(log), log.head().hash))
    for record in document["fold"]["facts"]:
        record.pop("reason_text", None)
    restored = load_checkpoint(canonical_json(document))
    assert restored.facts[(FactKind.CHOICE, claim_id("boot"))].reason_text is None


def test_a_non_string_reason_text_is_malformed(log, cas):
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
    document = json.loads(save_checkpoint(fold(log), log.head().hash))
    document["fold"]["facts"][0]["reason_text"] = ["not", "a", "string"]
    with pytest.raises(ValueError):
        load_checkpoint(canonical_json(document))
