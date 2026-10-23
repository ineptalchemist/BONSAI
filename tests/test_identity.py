"""Tests for bonsai.identity — the content-identity primitives."""

import hashlib

import pytest

from bonsai.substrate.identity import (
    Span,
    canonical_json,
    claim_id,
    is_digest,
    normalize_json,
    sha256_hex,
)


def test_is_digest():
    assert is_digest("a" * 64)
    assert is_digest("0123456789abcdef" * 4)
    for bad in ("", "a" * 63, "a" * 65, "A" * 64, "a" * 63 + "/", "aa/etc/hostname"):
        assert not is_digest(bad), bad
    assert not is_digest(None)
    assert not is_digest(b"a" * 64)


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


def test_canonical_json_rejects_non_finite_floats():
    # NaN/Infinity are not valid JSON (RFC 8259) — refuse rather than emit them
    with pytest.raises(ValueError):
        canonical_json({"v": float("nan")})
    with pytest.raises(ValueError):
        canonical_json({"v": float("inf")})
    with pytest.raises(ValueError):
        canonical_json([1.0, float("-inf")])
    # an ordinary finite float is fine
    assert canonical_json({"v": 1.5}) == b'{"v":1.5}'


def test_claim_id_stable():
    assert claim_id("some.key") == claim_id("some.key")
    assert claim_id("x") == sha256_hex(canonical_json("x"))
    assert claim_id("a") != claim_id("b")


def test_canonical_json_normalizes_to_nfc():
    nfc = "caf\u00e9"  # é as one code point
    nfd = "cafe\u0301"  # e + combining acute
    assert nfc != nfd
    assert canonical_json(nfd) == canonical_json(nfc)
    # dict keys are normalized too, so key order/identity is spelling-independent
    assert canonical_json({nfd: 1}) == canonical_json({nfc: 1})


def test_normalize_json_is_idempotent_and_leaves_non_strings():
    assert normalize_json(normalize_json("cafe\u0301")) == "caf\u00e9"
    assert normalize_json([1, None, True, {"k": "cafe\u0301"}]) == [
        1,
        None,
        True,
        {"k": "caf\u00e9"},
    ]


def test_claim_id_is_spelling_independent():
    assert claim_id("cafe\u0301") == claim_id("caf\u00e9")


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
