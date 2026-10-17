"""The read/write split facade — the only surface a consumer imports.

Read side (the narrow surface a consumer couples to): ``fold``, ``resolve``,
``verify``, ``verify_checkpoint``. Write side: ``put``, ``append``. A consumer
(taproot) relays writes with **no write authority** — the model authors, the
consumer forwards, and the log's gate is the sole authority on what lands
(D24). That is the swappability boundary: "integrate, don't commit."
"""

from __future__ import annotations

from .cas import CAS
from .checkpoint import verify_checkpoint as validate_checkpoint
from .fold import Fold
from .fold import fold as fold_log
from .identity import Span
from .log import Accept, Log, Reject

__all__ = ["Contract"]


class Contract:
    """The read/write split over a CAS and a Log."""

    def __init__(self, cas: CAS, log: Log) -> None:
        self._cas = cas
        self._log = log

    # ------------------------------------------------------------ read side

    def fold(self, seq: int | None = None) -> Fold:
        """The fold of the log prefix ``[0..seq]`` (inclusive); None folds all."""
        return fold_log(self._log, seq)

    def resolve(self, ptr: Span | str) -> bytes:
        """Bytes for a pointer: a Span returns its exact slice; a digest the whole blob.

        Raises ``KeyError`` for an unknown digest, ``ValueError`` for an
        out-of-range span. Facts are not resolvable here (they are inline in
        the fold); artifacts and belief prose are (both CAS blobs).
        """
        if isinstance(ptr, Span):
            return self._cas.read_span(ptr.hash, ptr.offset, ptr.length)
        return self._cas.get(ptr)

    def verify(self) -> bool:
        """Chain integrity (recompute every link and digest)."""
        return self._log.verify()

    def verify_checkpoint(self, data: bytes) -> bool:
        """Whether a checkpoint matches a fresh re-fold of this log."""
        return validate_checkpoint(data, self._log)

    # ----------------------------------------------------------- write side

    def put(self, data: bytes) -> str:
        """Store bytes in the CAS; returns the digest."""
        return self._cas.put(data)

    def append(self, event: dict, author: str) -> Accept | Reject:
        """Relay a write to the gate. The gate decides; refusals are recorded."""
        return self._log.append(event, author)
