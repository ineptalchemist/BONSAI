"""Tests for bonsai.cas — content-addressed blob storage."""

import hashlib
import stat
from pathlib import Path

import pytest

from bonsai.substrate.cas import CAS


class MemoryBackend:
    """A trivial in-memory backend; proves Backend is a real seam."""

    def __init__(self) -> None:
        self._blobs: dict[str, bytes] = {}

    def put(self, digest: str, data: bytes) -> None:
        self._blobs[digest] = data

    def get(self, digest: str) -> bytes:
        return self._blobs[digest]

    def has(self, digest: str) -> bool:
        return digest in self._blobs


@pytest.fixture()
def cas(tmp_path: Path) -> CAS:
    return CAS.local(tmp_path)


def test_put_get_roundtrip(cas):
    digest = cas.put(b"some bytes")
    assert digest == hashlib.sha256(b"some bytes").hexdigest()
    assert cas.get(digest) == b"some bytes"


def test_put_idempotent(cas, tmp_path):
    assert cas.put(b"payload") == cas.put(b"payload")
    files = [p for p in tmp_path.rglob("*") if p.is_file()]
    assert len(files) == 1


def test_has(cas):
    assert cas.has(cas.put(b"present"))
    assert not cas.has("0" * 64)


def test_get_missing_raises_keyerror(cas):
    with pytest.raises(KeyError):
        cas.get("0" * 64)


def test_verify_true(cas):
    assert cas.verify(cas.put(b"intact"))


def test_verify_tamper(cas, tmp_path):
    digest = cas.put(b"original")
    blob = tmp_path / digest[:2] / digest[2:]
    raw = bytearray(blob.read_bytes())
    raw[0] ^= 0xFF  # same length, one flipped byte
    blob.write_bytes(bytes(raw))
    assert not cas.verify(digest)


def test_verify_missing_digest_false(cas):
    assert not cas.verify("0" * 64)


def test_read_span_exact(cas):
    digest = cas.put(b"0123456789")
    assert cas.read_span(digest, 2, 4) == b"2345"
    assert cas.read_span(digest, 0, 10) == b"0123456789"
    assert cas.read_span(digest, 10, 0) == b""


def test_read_span_out_of_range(cas):
    digest = cas.put(b"0123456789")
    with pytest.raises(ValueError):
        cas.read_span(digest, 5, 6)
    with pytest.raises(ValueError):
        cas.read_span(digest, -1, 1)
    with pytest.raises(ValueError):
        cas.read_span(digest, 0, -1)


def test_read_rejects_non_digest(cas):
    """C1: a digest is never a path — a traversal-shaped string is refused."""
    with pytest.raises(ValueError):
        cas.get("aa/etc/hostname")
    with pytest.raises(ValueError):
        cas.has("aa/etc/hostname")
    with pytest.raises(ValueError):
        cas.verify("aa/etc/hostname")
    with pytest.raises(ValueError):
        cas.read_span("aa/etc/hostname", 0, 1)


def test_read_rejects_malformed_digest(cas):
    for bad in ("", "0" * 63, "0" * 65, "Z" * 64, "0" * 64 + "/x", "0" * 64 + "0"):
        with pytest.raises(ValueError):
            cas.get(bad)


def test_digest_cannot_escape_the_store(tmp_path):
    """Regression: a crafted digest must not read a file outside the store.

    ``root / "aa" / "/<abs path>"`` drops ``root`` because pathlib replaces the
    accumulated prefix with an absolute component — the shape of the C1
    traversal. Validation at the seam must refuse it before any file is read.
    """
    outside = tmp_path / "outside.txt"
    outside.write_bytes(b"not yours")
    store = tmp_path / "store"
    store.mkdir()
    escape = "aa" + outside.as_posix()
    with pytest.raises(ValueError):
        CAS.local(store).get(escape)



def test_fanout_layout(cas, tmp_path):
    digest = cas.put(b"fanout")
    assert (tmp_path / digest[:2] / digest[2:]).read_bytes() == b"fanout"


def test_store_is_created_owner_only(cas, tmp_path):
    digest = cas.put(b"owner only")
    blob = tmp_path / digest[:2] / digest[2:]

    assert stat.S_IMODE(blob.stat().st_mode) == 0o600
    assert stat.S_IMODE(tmp_path.stat().st_mode) == 0o700
    assert stat.S_IMODE((tmp_path / digest[:2]).stat().st_mode) == 0o700


def test_backend_seam():
    cas = CAS(MemoryBackend())
    digest = cas.put(b"in memory")
    assert cas.has(digest)
    assert cas.get(digest) == b"in memory"
    assert cas.verify(digest)
    assert cas.read_span(digest, 3, 2) == b"me"
