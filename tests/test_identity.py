"""Tests for bonsai.identity — the content-identity primitives."""

import hashlib

import pytest

from bonsai.identity import Span, canonical_json, claim_id, sha256_hex


def test_sha256_matches_hashlib():
    assert sha256_hex(b"x") == hashlib.sha256(b"x").hexdigest()
    assert sha256_hex(b"") == hashlib.sha256(b"").hexdigest()


def test_canonical_json_order_independent():
    assert canonical_json({"a": 1, "b": 2}) == canonical_json({"b": 2, "a": 1})
    inner_a = {"x": [1, 2], "y": {"z": True}}
    inner_b = {"y": {"z": True}, "x": [1, 2]}
    assert canonical_json({"outer": inner_a}) == canonical_json({"outer": inner_b})


def test_canonical_json_compact():
    assert canonical_json({"a": 1}) == b'{"a":1}'
    assert b" " not in canonical_json({"a": [1, 2], "b": {"c": 3}})


def test_canonical_json_utf8():
    data = canonical_json("h\u00e9llo \u2014 ok")
    assert data == '"h\u00e9llo \u2014 ok"'.encode("utf-8")
    assert b"\\u" not in data


def test_canonical_json_rejects_non_json():
    with pytest.raises(TypeError):
        canonical_json({"k": object()})


def test_claim_id_stable():
    assert claim_id("some.key") == claim_id("some.key")
    assert claim_id("x") == sha256_hex(canonical_json("x"))
    assert claim_id("a") != claim_id("b")


def test_span_validation():
    h = sha256_hex(b"blob")
    span = Span(hash=h, offset=3, length=5)
    assert span.to_pointer() == {"hash": h, "offset": 3, "length": 5}
    assert Span.from_pointer(span.to_pointer()) == span

    # A zero-length span at offset 0 is legal.
    assert Span(hash=h, offset=0, length=0).to_pointer()["length"] == 0

    with pytest.raises(ValueError):
        Span(hash=h, offset=-1, length=1)
    with pytest.raises(ValueError):
        Span(hash=h, offset=0, length=-1)
    with pytest.raises(ValueError):
        Span(hash="A" * 64, offset=0, length=1)  # uppercase hex
    with pytest.raises(ValueError):
        Span(hash="ab" * 31, offset=0, length=1)  # wrong length
    with pytest.raises(ValueError):
        Span(hash="not-a-digest", offset=0, length=1)
