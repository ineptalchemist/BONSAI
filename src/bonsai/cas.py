"""Content-addressed blob storage.

The digest *is* the address: a blob is stored under ``sha256(bytes)`` of its
own content, so identity never depends on location (C1). ``LocalBackend`` is
the v1 filesystem implementation (two-char fanout, atomic writes); ``Backend``
is the seam that keeps ``Span`` pointers valid if a remote store replaces it.
"""

from __future__ import annotations

import contextlib
import os
import tempfile
from pathlib import Path
from typing import Protocol

from .identity import sha256_hex

__all__ = ["CAS", "Backend", "LocalBackend"]


class Backend(Protocol):
    """The pluggable storage seam.

    A backend stores and retrieves opaque bytes by digest. The pointer form
    (:class:`~bonsai.identity.Span`) never changes when a backend is swapped
    (local now, S3-compatible later).
    """

    def put(self, digest: str, data: bytes) -> None:
        """Store ``data`` under ``digest``; idempotent."""
        ...

    def get(self, digest: str) -> bytes:
        """Return the bytes stored under ``digest``. Raises ``KeyError`` if absent."""
        ...

    def has(self, digest: str) -> bool:
        """Whether a blob is stored under ``digest``."""
        ...


class LocalBackend:
    """Filesystem fanout backend: ``root/<digest[:2]>/<digest[2:]>``.

    Two-level fanout (the restic/borg2 shape) keeps directories small while
    staying trivially browsable. Writes are atomic (temp file + ``os.replace``)
    and idempotent: storing an existing digest is a no-op.
    """

    def __init__(self, root: str | Path) -> None:
        self.root = Path(root)

    def _path(self, digest: str) -> Path:
        return self.root / digest[:2] / digest[2:]

    def put(self, digest: str, data: bytes) -> None:
        path = self._path(digest)
        if path.exists():
            return
        path.parent.mkdir(parents=True, exist_ok=True)
        fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=".tmp-")
        try:
            with os.fdopen(fd, "wb") as handle:
                handle.write(data)
            os.replace(tmp, path)
        except BaseException:
            with contextlib.suppress(OSError):
                os.unlink(tmp)
            raise

    def get(self, digest: str) -> bytes:
        try:
            return self._path(digest).read_bytes()
        except FileNotFoundError:
            raise KeyError(digest) from None

    def has(self, digest: str) -> bool:
        return self._path(digest).is_file()


class CAS:
    """Content-addressed blob store over a pluggable :class:`Backend`."""

    def __init__(self, backend: Backend) -> None:
        self._backend = backend

    @classmethod
    def local(cls, root: str | Path) -> CAS:
        """Convenience: ``CAS(LocalBackend(root))``."""
        return cls(LocalBackend(root))

    def put(self, data: bytes) -> str:
        """Store ``data`` under its own sha256; return the digest."""
        digest = sha256_hex(data)
        self._backend.put(digest, data)
        return digest

    def has(self, digest: str) -> bool:
        return self._backend.has(digest)

    def get(self, digest: str) -> bytes:
        """Return blob bytes for ``digest``. Raises ``KeyError`` if absent."""
        return self._backend.get(digest)

    def verify(self, digest: str) -> bool:
        """Whether the bytes stored under ``digest`` hash back to it.

        Tamper detection: a single flipped byte makes this False. An absent
        digest is also False (nothing stored means nothing verifies).
        """
        try:
            return sha256_hex(self.get(digest)) == digest
        except KeyError:
            return False

    def read_span(self, digest: str, offset: int, length: int) -> bytes:
        """The exact ``blob[offset : offset + length]`` sub-slice, bounds-checked.

        Raises ``ValueError`` on negative offset/length or when the span
        extends past the blob (``KeyError`` if the digest is absent).
        """
        if offset < 0 or length < 0:
            raise ValueError("offset/length must be non-negative")
        blob = self.get(digest)
        if offset + length > len(blob):
            raise ValueError(
                f"span out of range: offset={offset}, length={length}, "
                f"blob size={len(blob)}"
            )
        return blob[offset : offset + length]
