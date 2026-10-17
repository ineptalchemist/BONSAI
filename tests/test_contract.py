"""Tests for bonsai.contract — the read/write split facade."""

from pathlib import Path

import pytest

from bonsai.cas import CAS
from bonsai.checkpoint import save_checkpoint
from bonsai.contract import Contract
from bonsai.identity import Span, sha256_hex
from bonsai.log import Accept, Log


@pytest.fixture()
def cas(tmp_path: Path) -> CAS:
    return CAS.local(tmp_path / "cas")


@pytest.fixture()
def log(tmp_path: Path, cas: CAS) -> Log:
    return Log(tmp_path / "log.db", cas)


@pytest.fixture()
def contract(cas: CAS, log: Log) -> Contract:
    return Contract(cas, log)


def test_resolve_span_bytes(contract):
    digest = contract.put(b"the exact bytes under the pointer")
    assert contract.resolve(Span(digest, 4, 5)) == b"exact"


def test_resolve_digest_bytes(contract):
    digest = contract.put(b"whole blob")
    assert contract.resolve(digest) == b"whole blob"


def test_resolve_missing_raises(contract):
    with pytest.raises(KeyError):
        contract.resolve(sha256_hex(b"absent"))
    with pytest.raises(KeyError):
        contract.resolve(Span(sha256_hex(b"absent"), 0, 1))


def test_resolve_span_out_of_range_raises(contract):
    digest = contract.put(b"short")
    with pytest.raises(ValueError):
        contract.resolve(Span(digest, 0, 99))


def test_resolve_rejects_non_digest(contract):
    """A consumer relaying a model-supplied string must not reach the filesystem (C1)."""
    with pytest.raises(ValueError):
        contract.resolve("aa/etc/hostname")


def test_fold_prefix_equals_truncate(contract, log):
    created = contract.append({"type": "topic-create", "payload": {"id": "t1"}}, "human")
    assert isinstance(created, Accept)
    prefix_seq = created.event.seq
    early = contract.fold(prefix_seq)

    contract.append({"type": "topic-create", "payload": {"id": "t2"}}, "human")

    later = contract.fold(prefix_seq)
    assert early == later  # recomputing the prefix is stable
    assert early.seq == prefix_seq
    assert "t2" not in early.topics

    full = contract.fold()
    assert full.seq == log.head().seq
    assert "t2" in full.topics


def test_put_and_append_through_contract(contract):
    digest = contract.put(b"payload")
    assert contract.resolve(digest) == b"payload"
    result = contract.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest}}, "human"
    )
    assert isinstance(result, Accept)
    assert contract.fold().artifacts[digest].digest == digest


def test_verify_delegates_to_the_chain(contract):
    assert contract.verify() is True
    contract.append({"type": "topic-create", "payload": {"id": "t1"}}, "human")
    assert contract.verify() is True


def test_verify_blobs_catches_corrupt_content(contract, tmp_path):
    digest = contract.put(b"authentic bytes")
    assert isinstance(
        contract.append(
            {"type": "artifact-arrived", "payload": {"sha256": digest}}, "human"
        ),
        Accept,
    )
    assert contract.verify() is True
    assert contract.verify(blobs=True) is True

    blob = tmp_path / "cas" / digest[:2] / digest[2:]
    raw = bytearray(blob.read_bytes())
    raw[0] ^= 0xFF
    blob.write_bytes(bytes(raw))

    assert contract.verify() is True  # the chain is untouched
    assert contract.verify(blobs=True) is False  # but the content is not


def test_folding_does_not_amend_the_record(contract, log):
    contract.append({"type": "topic-create", "payload": {"id": "t1"}}, "human")
    before = [(event.seq, event.hash) for event in log.events()]
    contract.fold()
    contract.fold(1)
    assert [(event.seq, event.hash) for event in log.events()] == before


def test_verify_checkpoint_delegates(contract, log):
    contract.append(
        {"type": "topic-create", "payload": {"id": "t1", "name": "One"}}, "human"
    )
    data = save_checkpoint(contract.fold(), log.head().hash)
    assert contract.verify_checkpoint(data) is True
    flipped = data[:-1] + bytes([data[-1] ^ 1])
    assert contract.verify_checkpoint(flipped) is False


def test_surface_is_the_read_write_split(contract):
    public = {name for name in dir(contract) if not name.startswith("_")}
    assert public == {
        "append",
        "checkpoint",
        "fold",
        "fold_json",
        "head_hash",
        "put",
        "resolve",
        "verify",
        "verify_checkpoint",
    }


def test_fold_json_matches_the_checkpoint_rendering(contract):
    from bonsai.checkpoint import fold_to_json

    contract.append(
        {"type": "topic-create", "payload": {"id": "t1", "name": "One"}}, "human"
    )
    assert contract.fold_json() == fold_to_json(contract.fold())
    assert contract.fold_json(0)["seq"] == 0


def test_head_hash_matches_the_log_head(contract, log):
    assert contract.head_hash() is None
    contract.append({"type": "topic-create", "payload": {"id": "t1"}}, "human")
    assert contract.head_hash() == log.head().hash


def test_checkpoint_round_trips_through_the_facade(contract):
    contract.append(
        {"type": "topic-create", "payload": {"id": "t1", "name": "One"}}, "human"
    )
    data = contract.checkpoint()
    assert contract.verify_checkpoint(data) is True

    contract.append({"type": "topic-create", "payload": {"id": "t2"}}, "human")
    assert contract.verify_checkpoint(data) is True  # a prefix checkpoint stays valid

    prefix = contract.checkpoint(1)
    assert contract.verify_checkpoint(prefix) is True
    assert contract.verify_checkpoint(contract.checkpoint(0)) is True
