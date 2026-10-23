"""Content-identity primitives: hashing, canonical serialization, spans, claim ids.

Everything in bonsai hashes through these functions. Identity is
``sha256(bytes)`` — never a path (C1) — so a digest is the *only* address a
content-addressed object has. ``canonical_json`` is the chaining serialization:
the same logical value must produce the same bytes everywhere, so
:func:`sha256_hex` over it is a stable identity.
"""

from __future__ import annotations

import hashlib
import json
import unicodedata
from dataclasses import dataclass
from typing import Any

__all__ = ["Span", "canonical_json", "claim_id", "is_digest", "normalize_json", "sha256_hex"]

_HEX_DIGITS = frozenset("0123456789abcdef")


def is_digest(value: object) -> bool:
    """Whether ``value`` is a 64-character lowercase hex sha256 digest.

    The one definition of "a digest" — used by :class:`Span`, the event
    validator, and the CAS backend. Identity is never a path (C1), so this is
    also what keeps a digest-shaped string from ever being treated as one.
    """
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in _HEX_DIGITS for character in value)
    )


def sha256_hex(data: bytes) -> str:
    """Bare sha256 digest of ``data`` as a lowercase hex string. Never a path."""
    return hashlib.sha256(data).hexdigest()


def normalize_json(obj: Any, _seen: set[int] | None = None) -> Any:
    """A JSON-native copy with every string normalized to Unicode **NFC**.

    NFC and NFD are two byte spellings of the same text, so a canonical form
    that did not normalize would hash them to *different* identities — a claim
    key that renders identically would become a second fact. Dict keys are
    normalized as well as values; non-string leaves are returned unchanged.
    Raises ``ValueError`` on a circular reference (as ``json.dumps`` does), so a
    hostile payload is refused rather than recursed into.
    """
    if isinstance(obj, str):
        return unicodedata.normalize("NFC", obj)
    if isinstance(obj, (dict, list, tuple)):
        if _seen is None:
            _seen = set()
        if id(obj) in _seen:
            raise ValueError("circular reference")
        _seen.add(id(obj))
        try:
            if isinstance(obj, dict):
                return {
                    normalize_json(key, _seen): normalize_json(value, _seen)
                    for key, value in obj.items()
                }
            return [normalize_json(item, _seen) for item in obj]
        finally:
            _seen.discard(id(obj))
    return obj


def canonical_json(obj: Any) -> bytes:
    """Deterministic, order-independent, compact, UTF-8 JSON bytes.

    ``sort_keys=True`` makes dict order irrelevant; the ``(",", ":")``
    separators drop all insignificant whitespace; ``ensure_ascii=False`` keeps
    non-ASCII text as UTF-8 rather than escapes; and every string is normalized
    to NFC (via :func:`normalize_json`) so a spelling difference never changes
    identity. Raises ``TypeError`` on non-JSON types and ``ValueError`` on a
    non-finite float (``NaN``/``Infinity`` are not valid JSON). Callers must
    keep numeric types consistent (``int`` vs ``float`` is not coerced).
    """
    return json.dumps(
        normalize_json(obj),
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
        allow_nan=False,
    ).encode("utf-8")


@dataclass(frozen=True)
class Span:
    """A pointer to a byte range of a content-addressed blob: {hash, offset, length}."""

    hash: str  # 64-hex sha256 digest
    offset: int  # >= 0
    length: int  # >= 0

    def __post_init__(self) -> None:
        if self.offset < 0 or self.length < 0:
            raise ValueError("offset/length must be non-negative")
        if not is_digest(self.hash):
            raise ValueError("hash must be a 64-hex sha256 digest")

    def to_pointer(self) -> dict:
        """JSON-serializable form ``{"hash": ..., "offset": ..., "length": ...}``."""
        return {"hash": self.hash, "offset": self.offset, "length": self.length}

    @classmethod
    def from_pointer(cls, pointer: dict) -> Span:
        """Rebuild a Span from its JSON pointer form; validation re-runs."""
        return cls(
            hash=pointer["hash"], offset=pointer["offset"], length=pointer["length"]
        )


def claim_id(key: str) -> str:
    """Content-derived id of a fact's claim key.

    ``sha256_hex(canonical_json(key))`` — it hashes the *key*, not the value,
    so the id is stable across value changes. The key is an opaque canonical
    string; the caller owns key uniqueness within a fact kind (the registry
    groups by ``(kind, claim_id)``).
    """
    return sha256_hex(canonical_json(key))
