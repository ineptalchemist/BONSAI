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
from dataclasses import dataclass
from typing import Any

__all__ = ["Span", "canonical_json", "claim_id", "sha256_hex"]

_HEX_DIGITS = frozenset("0123456789abcdef")


def sha256_hex(data: bytes) -> str:
    """Bare sha256 digest of ``data`` as a lowercase hex string. Never a path."""
    return hashlib.sha256(data).hexdigest()


def canonical_json(obj: Any) -> bytes:
    """Deterministic, order-independent, compact, UTF-8 JSON bytes.

    ``sort_keys=True`` makes dict order irrelevant; the ``(",", ":")``
    separators drop all insignificant whitespace; ``ensure_ascii=False`` keeps
    non-ASCII text as UTF-8 rather than escapes. Raises ``TypeError`` on
    non-JSON types. Callers must keep numeric types consistent (``int`` vs
    ``float`` is not coerced).
    """
    return json.dumps(
        obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False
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
        if len(self.hash) != 64 or not all(c in _HEX_DIGITS for c in self.hash):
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
