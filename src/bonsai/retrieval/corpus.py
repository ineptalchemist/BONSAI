"""The ranking corpus: one record walker, one statistics shape.

``search`` and ``recall`` must agree about which records exist and what text
each one carries. If they each walked the fold themselves they would drift —
one would search an unkinded artifact the other filtered out, or report a topic
under its display name where the other reported an edit. So there is exactly
one enumerator (:func:`records`) and one hit constructor
(:func:`bonsai.search.make_hit`); the filter and the ranker differ only in how
they decide that a record matched.

The second seam here is :class:`Corpus`. Ranking needs two things: corpus
statistics and per-document term frequencies. :class:`ScanCorpus` computes both
in one pass over the records. A future indexed corpus can answer the same two
things from SQL — postings for df/tf, ``doc_len`` for lengths, ``meta`` for the
document count — without changing the scorer. That is why the interface is
``snapshot(query_terms)`` rather than "give me every token": it is the shape an
index can actually return, and it keeps memory O(documents x query terms)
instead of O(corpus).
"""

from __future__ import annotations

from collections.abc import Callable, Iterable, Iterator
from dataclasses import dataclass
from typing import Protocol

from ..projection.fold import Fold
from ..substrate.events import FactKind
from .text import tokens

__all__ = [
    "FIELD_ORDER",
    "TYPES",
    "Corpus",
    "Posting",
    "Record",
    "ScanCorpus",
    "Stats",
    "records",
    "resolve_scope",
]

#: The record types the read surface understands, in their reporting order.
TYPES = ("belief", "artifact", "fact", "topic")

#: Field precedence for a tie between fields. Terms matching and ranking both
#: use it; the legacy phrase path keeps its own historical order instead.
FIELD_ORDER = ("prose", "source_uri", "claim", "value", "reasonText", "name", "id")


@dataclass(frozen=True)
class Record:
    """One rankable record: its identity, its text, and its size.

    ``key`` is a digest for artifacts and beliefs, ``"<kind>:<claim_id>"`` for
    facts (the fold keys facts by ``(kind, claim_id)``, and a bare claim id is
    not unique), and the topic id for topics. ``fields`` maps a field name to
    one or more text chunks: almost always one, but a topic carries its display
    name plus every live name fact about it.
    """

    type: str
    key: str
    seq: int
    fields: dict[str, list[str]]
    size: int = 0


@dataclass(frozen=True)
class Stats:
    """Corpus statistics for one snapshot: what BM25 needs, plus diagnostics."""

    documents: int
    average_length: dict[str, float]  # field -> mean token count
    document_frequency: dict[str, int]  # query term -> docs containing it
    corpus_bytes: int  # sum of resolved blob sizes (fact/topic records are 0)
    max_document_bytes: int


@dataclass(frozen=True)
class Posting:
    """A record that contains at least one query term."""

    record: Record
    terms: dict[str, dict[str, int]]  # term -> field -> frequency
    lengths: dict[str, int]  # field -> token count


class Corpus(Protocol):
    """Anything that can produce statistics and postings for query terms."""

    def snapshot(self, terms: set[str]) -> tuple[Stats, list[Posting]]: ...


def resolve_scope(
    only: set[str] | None, kinds: set[str] | None
) -> set[str]:
    """Combine ``--in`` and ``--kind``; a kind filter implies artifacts only.

    One definition, used by both the CLI's validation and :func:`records`, so a
    rule cannot be enforced in one place and forgotten in the other.
    """
    wanted = set(TYPES) if only is None else set(only) & set(TYPES)
    if kinds is not None:
        if only is not None and wanted - {"artifact"}:
            raise ValueError(
                "--kind is artifact-only; use --in artifact or omit --in"
            )
        wanted &= {"artifact"}
    return wanted


def _blob(resolve: Callable[[str], bytes], digest: str) -> bytes | None:
    try:
        return resolve(digest)
    except KeyError:
        return None


def _decode(data: bytes) -> str:
    return data.decode("utf-8", errors="replace")


def records(
    folded: Fold,
    resolve: Callable[[str], bytes],
    *,
    only: set[str] | None = None,
    kinds: set[str] | None = None,
) -> Iterator[Record]:
    """Every live record in scope, in the fold's deterministic order.

    An artifact whose blob is unreadable is still emitted when it has a
    ``source_uri`` — the same allowance ``search`` has always made, so a
    damaged CAS cannot make a record unfindable by URI.
    """
    wanted = resolve_scope(only, kinds)

    if "belief" in wanted:
        for digest, belief in folded.beliefs.items():
            blob = _blob(resolve, digest)
            if blob is None:
                continue
            yield Record("belief", digest, belief.seq, {"prose": [_decode(blob)]}, len(blob))

    if "artifact" in wanted:
        for digest, artifact in folded.artifacts.items():
            if kinds is not None and (
                artifact.kind is None or artifact.kind.value not in kinds
            ):
                continue
            fields: dict[str, list[str]] = {}
            blob = _blob(resolve, digest)
            if blob is not None:
                fields["prose"] = [_decode(blob)]
            if artifact.source_uri:
                fields["source_uri"] = [artifact.source_uri]
            if not fields:
                continue
            yield Record(
                "artifact", digest, artifact.seq, fields, len(blob) if blob else 0
            )

    if "fact" in wanted:
        for (kind, claim_id), fact in folded.facts.items():
            # Organizational facts are not content. MEMBERSHIP is skipped here;
            # TRACK joins it (the `tracked` verb answers "is this tracked").
            # NAME is deliberately left in for now — a pre-existing asymmetry,
            # pinned rather than changed by this feature.
            if kind in (FactKind.MEMBERSHIP, FactKind.TRACK):
                continue
            value = "" if fact.value is None else str(fact.value)
            fields: dict[str, list[str]] = {"claim": [fact.claim], "value": [value]}
            if fact.reason_text:
                # A choice's reasoning is content too: make the "why" findable.
                fields["reasonText"] = [fact.reason_text]
            yield Record(
                "fact",
                f"{kind.value}:{claim_id}",
                fact.seq,
                fields,
            )

    if "topic" in wanted:
        extra_names: dict[str, list[str]] = {}
        for name, topic_id in folded.names.items():
            extra_names.setdefault(topic_id, []).append(name)
        for topic_id, topic in folded.topics.items():
            chunks: list[str] = []
            if topic.name:
                chunks.append(topic.name)
            chunks.extend(
                name
                for name in extra_names.get(topic_id, ())
                if name != topic.name
            )
            yield Record("topic", topic_id, 0, {"id": [topic_id], "name": chunks})


@dataclass
class ScanCorpus:
    """The linear corpus: one pass over records, no index, no cache."""

    source: Iterable[Record]

    def snapshot(self, terms: set[str]) -> tuple[Stats, list[Posting]]:
        wanted = set(terms)
        postings: list[Posting] = []
        frequency: dict[str, int] = dict.fromkeys(wanted, 0)
        totals: dict[str, int] = {}
        documents = 0
        corpus_bytes = 0
        max_document_bytes = 0

        for record in self.source:
            documents += 1
            corpus_bytes += record.size
            max_document_bytes = max(max_document_bytes, record.size)
            if not wanted:
                # A tokenless query still reports the corpus size; there is
                # nothing to count terms against, so skip tokenizing.
                continue
            lengths: dict[str, int] = {}
            matched: dict[str, dict[str, int]] = {}
            for field in FIELD_ORDER:
                chunks = record.fields.get(field)
                if not chunks:
                    continue
                count = 0
                for chunk in chunks:
                    for token in tokens(chunk):
                        count += 1
                        if token in wanted:
                            per_field = matched.setdefault(token, {})
                            per_field[field] = per_field.get(field, 0) + 1
                lengths[field] = count
                totals[field] = totals.get(field, 0) + count
            if not matched:
                continue
            for term in matched:
                frequency[term] += 1
            postings.append(Posting(record, matched, lengths))

        average = (
            {field: total / documents for field, total in totals.items()}
            if documents
            else {}
        )
        return (
            Stats(
                documents=documents,
                average_length=average,
                document_frequency=frequency,
                corpus_bytes=corpus_bytes,
                max_document_bytes=max_document_bytes,
            ),
            postings,
        )
