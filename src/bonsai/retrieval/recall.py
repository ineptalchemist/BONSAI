"""BM25F ranking over the live fold: candidate generation, never an answer.

``recall`` is the ranked arm of the read surface. It reports live records with a
BM25F score and the terms that matched, ordered by score. It is deliberately
**not** authoritative: a caller resolves each hit through the fold for standing,
kind, sensitivity, and citations, and the reader (taproot) judges relevance.
``search`` stays a filter with a fixed order.

Scoring is textbook BM25F with the fields combined at term-frequency level::

    idf(t)   = ln(1 + (N - n_t + 0.5) / (n_t + 0.5))
    tf'(t,D) = SUM_f  w_f * tf(t,D,f) / (1 - b + b * len(D,f) / avgdl_f)
    score(D) = SUM_t  idf(t) * tf'(t,D) * (k1 + 1) / (k1 + tf'(t,D))

Combining at tf level, rather than summing per-field scores, counts ``idf`` once
per term. Summing per field would count it once per field and let a term that
appears in both prose and a source URI outrank a document that discusses it more.

Determinism: terms are summed in sorted order, fields in ``FIELD_ORDER``, and
scores are rounded to six decimals before the sort. Two runs over the same log
produce identical output. Byte-identity across platforms is *not* claimed —
``math.log`` is the platform's libm — but after six-decimal rounding it is
overwhelmingly likely.

The scorer (:func:`rank`) takes statistics and postings, never a fold: it has no
CAS, no clock, and no model, so it is testable with a hand-written corpus. Hit
hydration lives in :func:`recall_result`, which is the only place that needs the
fold.
"""

from __future__ import annotations

import math
from collections.abc import Callable
from dataclasses import dataclass

from ..projection.fold import Fold
from .corpus import FIELD_ORDER, Posting, ScanCorpus, Stats, records
from .search import Hit, clip, make_hit, matched_chunk, terms_snippet
from .text import ANALYZER_VERSION, tokens

__all__ = [
    "K1",
    "WEIGHTS",
    "B",
    "Rated",
    "RecallResult",
    "Scored",
    "rank",
    "recall",
    "recall_result",
]

#: Field weights. Short, discriminating fields outrank running prose.
WEIGHTS = {
    "prose": 1.0,
    "source_uri": 2.0,
    "claim": 2.0,
    "value": 1.5,
    "reasonText": 1.5,
    "name": 2.0,
    "id": 2.0,
}

K1 = 1.2
B = 0.75

_TYPE_ORDER = {"belief": 0, "artifact": 1, "fact": 2, "topic": 3}


@dataclass(frozen=True)
class Scored:
    """A posting with its score — still no fold, so still pure."""

    posting: Posting
    score: float
    matched_terms: tuple[str, ...]
    matched_field: str

    def sort_key(self) -> tuple:
        record = self.posting.record
        return (
            -self.score,
            _TYPE_ORDER[record.type],
            -record.seq,
            record.key,
        )


@dataclass(frozen=True)
class Rated:
    """A score attached to a resolved hit; ties fall back to search's order."""

    hit: Hit
    score: float
    matched_terms: tuple[str, ...]

    def rank_key(self) -> tuple:
        return (-self.score, *self.hit.sort_key())


@dataclass(frozen=True)
class RecallResult:
    """Ranked hits plus the corpus statistics they were ranked against."""

    results: list[Rated]
    stats: Stats
    analyzer_version: int = ANALYZER_VERSION


def rank(
    stats: Stats,
    postings: list[Posting],
    terms: set[str],
    *,
    weights: dict[str, float] = WEIGHTS,
    k1: float = K1,
    b: float = B,
) -> list[Scored]:
    """Score postings with BM25F; returns scores, not hits.

    ``terms`` is the query's token set. Only terms present in ``stats`` get an
    idf (a term no document contains contributes nothing, by construction).
    """
    if stats.documents == 0 or not postings:
        return []

    ordered = sorted(set(terms))
    idf: dict[str, float] = {}
    for term in ordered:
        frequency = stats.document_frequency.get(term, 0)
        if frequency:
            idf[term] = math.log(
                1 + (stats.documents - frequency + 0.5) / (frequency + 0.5)
            )

    scored: list[Scored] = []
    for posting in postings:
        # A term with no corpus frequency cannot contribute; ignoring it keeps
        # `rank` total over hand-built inputs instead of raising KeyError.
        matched = tuple(
            term for term in ordered if term in posting.terms and term in idf
        )
        if not matched:
            continue
        contributions: dict[str, dict[str, float]] = {}
        score = 0.0
        for term in matched:
            per_field = posting.terms[term]
            virtual = 0.0
            parts: dict[str, float] = {}
            for field in FIELD_ORDER:
                count = per_field.get(field)
                if not count:
                    continue
                average = stats.average_length.get(field, 0.0)
                if average <= 0:
                    continue
                norm = 1 - b + b * posting.lengths.get(field, 0) / average
                if norm <= 0:
                    continue
                value = weights.get(field, 1.0) * count / norm
                virtual += value
                parts[field] = value
            if virtual <= 0:
                continue
            score += idf[term] * virtual * (k1 + 1) / (k1 + virtual)
            contributions[term] = parts
        if not contributions:
            continue

        # The highest-idf term anchors the reported field; ties go to the
        # lexicographically smallest term (matched is sorted).
        anchor = max(matched, key=lambda term: idf.get(term, 0.0))
        matched_field = ""
        best = 0.0
        for field in FIELD_ORDER:
            value = contributions.get(anchor, {}).get(field, 0.0)
            if value > best:
                matched_field, best = field, value

        scored.append(
            Scored(
                posting=posting,
                score=round(score, 6),
                matched_terms=matched,
                matched_field=matched_field,
            )
        )

    scored.sort(key=Scored.sort_key)
    return scored


def recall_result(
    folded: Fold,
    resolve: Callable[[str], bytes],
    query: str,
    *,
    only: set[str] | None = None,
    kinds: set[str] | None = None,
    require_all: bool = False,
    limit: int | None = None,
    weights: dict[str, float] = WEIGHTS,
    k1: float = K1,
    b: float = B,
) -> RecallResult:
    """Rank the live records matching ``query``, with the corpus statistics.

    ``limit`` truncates *before* hit hydration, so a small page does not pay to
    build snippets for results it will not show.
    """
    terms = set(tokens(query))
    corpus = ScanCorpus(records(folded, resolve, only=only, kinds=kinds))
    stats, postings = corpus.snapshot(terms)
    if not terms:
        return RecallResult([], stats)

    if require_all:
        postings = [
            posting for posting in postings if terms <= set(posting.terms)
        ]

    scored = rank(stats, postings, terms, weights=weights, k1=k1, b=b)
    if limit is not None:
        scored = scored[: max(0, limit)]

    results: list[Rated] = []
    for item in scored:
        record = item.posting.record
        chunks = record.fields.get(item.matched_field) or [""]
        chunk = matched_chunk(chunks, set(item.matched_terms))
        if item.matched_field == "prose":
            snippet = terms_snippet(chunk, set(item.matched_terms))
        else:
            snippet = clip(chunk)
        results.append(
            Rated(
                hit=make_hit(folded, record, item.matched_field, snippet),
                score=item.score,
                matched_terms=item.matched_terms,
            )
        )
    return RecallResult(results, stats)


def recall(
    folded: Fold,
    resolve: Callable[[str], bytes],
    query: str,
    *,
    only: set[str] | None = None,
    kinds: set[str] | None = None,
    require_all: bool = False,
) -> list[Rated]:
    """The ranked hits alone — the shape the contract exposes."""
    return recall_result(
        folded, resolve, query, only=only, kinds=kinds, require_all=require_all
    ).results
