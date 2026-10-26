"""The read/write split facade — the only surface a consumer imports.

Read side (the narrow surface a consumer couples to): ``fold``, ``resolve``,
``verify``, ``verify_checkpoint``, plus ``search`` and ``recall``. The last two
are *derived conveniences*: they are pure functions of ``fold()`` and
``resolve()``, so they add no new source of truth and do not widen the
swappability boundary — a caller could compute them from the same two
primitives. Write side: ``put``, ``append``. A consumer (taproot) relays writes
with **no write authority** — the model authors, the consumer forwards, and the
log's gate is the sole authority on what lands (D24). That is the swappability
boundary: "integrate, don't commit."
"""

from __future__ import annotations

from .projection.checkpoint import fold_to_json
from .projection.checkpoint import save_checkpoint as serialize_checkpoint
from .projection.checkpoint import verify_checkpoint as validate_checkpoint
from .projection.fold import Fold
from .projection.fold import fold as fold_log
from .retrieval.recall import Rated
from .retrieval.recall import recall as recall_records
from .retrieval.search import Hit
from .retrieval.search import search as search_records
from .substrate.cas import CAS
from .substrate.events import EventType
from .substrate.identity import Span
from .substrate.log import Accept, Log, Reject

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

    def fold_json(self, seq: int | None = None) -> dict:
        """The fold as JSON-native data — the checkpoint's own rendering.

        A convenience for consumers that want to ship the fold over a wire or
        compare it structurally without reimplementing the encoding.
        """
        return fold_to_json(self.fold(seq))

    def head_hash(self) -> str | None:
        """The head event's hash, or None on an empty log.

        A string, not an ``Event``: the event model stays substrate-internal
        (D23), and this is what a checkpoint binds to.
        """
        head = self._log.head()
        return head.hash if head else None

    def checkpoint(self, seq: int | None = None) -> bytes:
        """Serialize a checkpoint of the fold at ``seq`` (default: the whole log).

        Binds the fold to the hash of the event at its seq — "" for an empty
        fold — so ``verify_checkpoint`` can tell a moved or rewritten log. This
        is the consumer's snapshot primitive; the consumer owns the policy.
        """
        folded = self.fold(seq)
        anchor = ""
        if folded.seq != 0:
            event = self._log.event_at(folded.seq)
            anchor = event.hash if event is not None else ""
        return serialize_checkpoint(folded, anchor)

    def resolve(self, ptr: Span | str) -> bytes:
        """Bytes for a pointer: a Span returns its exact slice; a digest the whole blob.

        Raises ``KeyError`` for an unknown digest, ``ValueError`` for an
        out-of-range span. Facts are not resolvable here (they are inline in
        the fold); artifacts and belief prose are (both CAS blobs).
        """
        if isinstance(ptr, Span):
            return self._cas.read_span(ptr.hash, ptr.offset, ptr.length)
        return self._cas.get(ptr)

    def verify(self, blobs: bool = False) -> bool:
        """Whether the chain (and, with ``blobs=True``, its content) is intact.

        Chain integrity alone never reads the CAS. ``blobs=True`` also re-hashes
        every artifact and belief blob the log references — D26 makes content
        integrity a first-class read operation, and a corrupt blob is otherwise
        served as authentic. Facts are inline in the log, so only artifacts and
        belief prose live in the CAS.
        """
        if not self._log.verify():
            return False
        return self._blobs_ok() if blobs else True

    def _blobs_ok(self) -> bool:
        digests: set[str] = set()
        for event in self._log.events():
            if event.type in (EventType.ARTIFACT_ARRIVED, EventType.BELIEF_ADDED):
                digests.add(event.payload["sha256"])
        return all(self._cas.verify(digest) for digest in digests)

    def verify_checkpoint(self, data: bytes) -> bool:
        """Whether a checkpoint matches a fresh re-fold of this log."""
        return validate_checkpoint(data, self._log)

    def policy(self) -> str:
        """The Trunk's current agent privilege preset (D85).

        One of ``forbidden`` / ``suggestions`` / ``first-party``, derived from
        the log's ``policy-set`` events (latest wins; ``suggestions`` when
        none). A consumer can surface it to explain whether a write lands
        directly or is queued for human approval.
        """
        return self._log.policy_preset()

    def may_write(self, actor: str, type_: str, relation: str | None = None) -> bool:
        """Whether ``actor`` may author this event under the current policy.

        The consumer-facing yes/no the gate itself does not need (it must tell
        *forbidden* from *require-approval*); a relay answers "may I write this
        here?" before attempting a write.
        """
        return self._log.may_write(actor, type_, relation)

    def search(
        self,
        query: str,
        *,
        only: set[str] | None = None,
        kinds: set[str] | None = None,
        origins: set[str] | None = None,
        approved: bool | None = None,
        match: str = "terms",
        any_terms: bool = False,
        case_sensitive: bool = False,
    ) -> list[Hit]:
        """Find records matching ``query`` in a fixed order; never ranked.

        A derived convenience over ``fold`` + ``resolve``: it reads no state the
        two primitives do not already expose, and it is model-free.
        """
        return search_records(
            self.fold(),
            self.resolve,
            query,
            only=only,
            kinds=kinds,
            origins=origins,
            approved=approved,
            match=match,
            any_terms=any_terms,
            case_sensitive=case_sensitive,
        )

    def recall(
        self,
        query: str,
        *,
        only: set[str] | None = None,
        kinds: set[str] | None = None,
        require_all: bool = False,
    ) -> list[Rated]:
        """Rank records matching ``query``; candidate generation, not an answer.

        The caller resolves each hit for standing, sensitivity, and citations.
        Same derivation rule as ``search``: fold + resolve, nothing more.
        """
        return recall_records(
            self.fold(),
            self.resolve,
            query,
            only=only,
            kinds=kinds,
            require_all=require_all,
        )

    # ----------------------------------------------------------- write side

    def put(self, data: bytes) -> str:
        """Store bytes in the CAS; returns the digest."""
        return self._cas.put(data)

    def append(self, event: dict, author: str) -> Accept | Reject:
        """Relay a write to the gate. The gate decides; refusals are recorded."""
        return self._log.append(event, author)
