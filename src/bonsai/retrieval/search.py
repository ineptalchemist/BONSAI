"""Deterministic, model-free search over the fold.

Search is a **filter**, not a ranker: it reports records whose text matches the
query, in a fixed, reproducible order. Relevance, composition, and recall
quality belong to the reader — ``recall`` (``bonsai.recall``) is the ranked arm,
and even that only produces candidates. Nothing here invokes a model and nothing
here claims to, which keeps C3 intact on the read path.

Two matching modes:

- ``match="terms"`` (the default) tokenizes the query and requires every term to
  appear somewhere in the record. Terms may be split across fields, so an
  artifact whose prose says "quality" and whose URI says "retrieval" matches
  ``retrieval quality``.
- ``match="phrase"`` is the original behavior: the whole query as one substring,
  with the original per-field precedence. It is kept as the compatibility mode,
  which is why ``--phrase`` output stays byte-identical to the
  pre-tokenization implementation.

A query that tokenizes to nothing (CJK, punctuation-only) falls back to phrase
matching rather than silently matching nothing.

The scan covers the live fold plus the CAS prose it points at (artifacts and
beliefs), through the one record walker in ``bonsai.corpus``. There is no index:
a store this size does not need one, and an index would be a cache with its own
invalidation story — the same reason checkpoints live outside the log. If growth
ever demands one, it slots behind ``recall`` rather than here, so search results
can never depend on whether an index exists.

A hit names the *field* that matched (``prose``, ``source_uri``, ``claim``,
``value``, ``reasonText``, ``id``, ``name``) and carries a clipped snippet
around the first match for prose, or the matched value itself for short
fields. Sensitivity is
surfaced, never filtered: withholding is the policy layer's job (taproot), not a
search concern.
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

from ..projection.fold import (
    Fold,
    Provenance,
    artifact_provenance_key,
    belief_provenance_key,
    fact_provenance_key,
)
from ..substrate.events import FactKind
from .corpus import FIELD_ORDER, TYPES, Record, records
from .text import token_spans, tokens

__all__ = [
    "TYPES",
    "Hit",
    "clip",
    "make_hit",
    "matched_chunk",
    "search",
    "terms_snippet",
]

_TYPE_ORDER = {name: index for index, name in enumerate(TYPES)}

_SNIPPET_RADIUS = 60  # characters kept on each side of a prose match
_CLIP = 160  # characters kept for a short-field match

_MATCH_MODES = ("terms", "phrase")


@dataclass(frozen=True)
class Hit:
    """One matching record, with the field that matched and its evidence."""

    type: str
    seq: int
    matched_field: str
    snippet: str
    digest: str | None = None  # belief / artifact
    claim: str | None = None  # fact
    claim_id: str | None = None  # fact
    topic_id: str | None = None  # topic
    standing: str | None = None  # belief
    value: object = None  # fact
    name: str | None = None  # topic
    source_uri: str | None = None  # artifact
    kind: str | None = None  # artifact
    sensitivity: str | None = None  # None = unmarked, "" = marked, else the level
    origin: str | None = None  # human | agent | co-authored | system
    authority: str | None = None  # human | root | direct | none
    approved_by: str | None = None  # the approver, or None for a direct write

    def sort_key(self) -> tuple[int, int, str]:
        return (_TYPE_ORDER[self.type], -self.seq, _identity(self))


def _identity(hit: Hit) -> str:
    return hit.digest or hit.claim_id or hit.topic_id or ""


def _contains(haystack: str, needle: str, case_sensitive: bool) -> int:
    if case_sensitive:
        return haystack.find(needle)
    return haystack.lower().find(needle.lower())


def clip(text: str, limit: int = _CLIP) -> str:
    """Collapse whitespace and keep at most ``limit`` characters."""
    collapsed = " ".join(text.split())
    return collapsed[:limit] + "..." if len(collapsed) > limit else collapsed


def _snippet(text: str, query: str, case_sensitive: bool) -> str:
    """A window around the first literal match in whitespace-collapsed text."""
    collapsed = " ".join(text.split())
    index = _contains(collapsed, query, case_sensitive)
    if index < 0:
        return clip(collapsed)
    start = max(0, index - _SNIPPET_RADIUS)
    end = min(len(collapsed), index + len(query) + _SNIPPET_RADIUS)
    prefix = "..." if start > 0 else ""
    suffix = "..." if end < len(collapsed) else ""
    return prefix + collapsed[start:end] + suffix


def terms_snippet(text: str, terms: set[str]) -> str:
    """A window around the earliest occurrence of any query term.

    Offsets come from :func:`bonsai.text.token_spans` over the collapsed text,
    so the window lands on a real term rather than on a substring of one.
    """
    collapsed = " ".join(text.split())
    for start, end, token in token_spans(collapsed):
        if token not in terms:
            continue
        window_start = max(0, start - _SNIPPET_RADIUS)
        window_end = min(len(collapsed), end + _SNIPPET_RADIUS)
        prefix = "..." if window_start > 0 else ""
        suffix = "..." if window_end < len(collapsed) else ""
        return prefix + collapsed[window_start:window_end] + suffix
    return clip(collapsed)


def _sensitivity(folded: Fold, digest: str) -> str | None:
    if digest not in folded.sensitivity:
        return None
    return folded.sensitivity[digest] or ""


def _provenance_for(folded: Fold, record: Record) -> Provenance | None:
    if record.type == "belief":
        return folded.provenance.get(belief_provenance_key(record.key))
    if record.type == "artifact":
        return folded.provenance.get(artifact_provenance_key(record.key))
    if record.type == "fact":
        kind_value, claim_id = record.key.split(":", 1)
        return folded.provenance.get(fact_provenance_key(FactKind(kind_value), claim_id))
    return None


def make_hit(
    folded: Fold, record: Record, matched_field: str, snippet: str
) -> Hit:
    """Build a hit from the fold — the one constructor both matchers use.

    Keeping it in one place is what stops the filter and the ranker from
    disagreeing about a record's standing, kind, sensitivity, or provenance.
    """
    prov = _provenance_for(folded, record)
    provenance = {
        "origin": prov.origin if prov is not None else None,
        "authority": prov.authority if prov is not None else None,
        "approved_by": prov.approved_by if prov is not None else None,
    }
    if record.type == "belief":
        belief = folded.beliefs[record.key]
        return Hit(
            type="belief",
            seq=record.seq,
            matched_field=matched_field,
            snippet=snippet,
            digest=record.key,
            standing=belief.standing,
            sensitivity=_sensitivity(folded, record.key),
            **provenance,
        )
    if record.type == "artifact":
        artifact = folded.artifacts[record.key]
        return Hit(
            type="artifact",
            seq=record.seq,
            matched_field=matched_field,
            snippet=snippet,
            digest=record.key,
            source_uri=artifact.source_uri,
            kind=str(artifact.kind) if artifact.kind else None,
            sensitivity=_sensitivity(folded, record.key),
            **provenance,
        )
    if record.type == "fact":
        kind_value, claim_id = record.key.split(":", 1)
        fact = folded.facts[(FactKind(kind_value), claim_id)]
        return Hit(
            type="fact",
            seq=record.seq,
            matched_field=matched_field,
            snippet=snippet,
            claim=fact.claim,
            claim_id=fact.claim_id,
            value=fact.value,
            sensitivity=_sensitivity(folded, fact.claim_id),
            **provenance,
        )
    topic = folded.topics[record.key]
    return Hit(
        type="topic",
        seq=record.seq,
        matched_field=matched_field,
        snippet=snippet,
        topic_id=record.key,
        name=topic.name,
    )


def _phrase_hits(
    folded: Fold,
    resolve: Callable[[str], bytes],
    query: str,
    *,
    only: set[str] | None,
    kinds: set[str] | None,
    case_sensitive: bool,
) -> list[Hit]:
    """The original search: one substring, the original field precedence."""
    hits: list[Hit] = []
    for record in records(folded, resolve, only=only, kinds=kinds):
        fields = record.fields
        matched: tuple[str, str] | None = None

        if record.type == "belief":
            prose = fields["prose"][0]
            if _contains(prose, query, case_sensitive) >= 0:
                matched = "prose", _snippet(prose, query, case_sensitive)
        elif record.type == "artifact":
            uri = fields.get("source_uri", [""])[0]
            if uri and _contains(uri, query, case_sensitive) >= 0:
                matched = "source_uri", clip(uri)
            elif "prose" in fields and _contains(
                fields["prose"][0], query, case_sensitive
            ) >= 0:
                matched = "prose", _snippet(
                    fields["prose"][0], query, case_sensitive
                )
        elif record.type == "fact":
            claim = fields["claim"][0]
            value = fields["value"][0]
            reasons = fields.get("reasonText", [])
            if _contains(claim, query, case_sensitive) >= 0:
                matched = "claim", clip(claim)
            elif _contains(value, query, case_sensitive) >= 0:
                matched = "value", clip(value)
            elif reasons and _contains(reasons[0], query, case_sensitive) >= 0:
                matched = "reasonText", _snippet(reasons[0], query, case_sensitive)
        else:
            if _contains(record.key, query, case_sensitive) >= 0:
                matched = "id", clip(record.key)
            else:
                for name in fields["name"]:
                    if _contains(name, query, case_sensitive) >= 0:
                        matched = "name", clip(name)
                        break

        if matched is None:
            continue
        hits.append(make_hit(folded, record, matched[0], matched[1]))
    return hits


def _field_terms(chunks: list[str], terms: set[str]) -> set[str]:
    found: set[str] = set()
    for chunk in chunks:
        for token in tokens(chunk):
            if token in terms:
                found.add(token)
    return found


def matched_chunk(chunks: list[str], terms: set[str]) -> str:
    """The chunk holding the most query terms; ties go to the earlier chunk."""
    best = chunks[0] if chunks else ""
    best_count = -1
    for chunk in chunks:
        count = len(_field_terms([chunk], terms))
        if count > best_count:
            best, best_count = chunk, count
    return best


def _terms_hits(
    folded: Fold,
    resolve: Callable[[str], bytes],
    terms: list[str],
    *,
    only: set[str] | None,
    kinds: set[str] | None,
    require_all: bool,
) -> list[Hit]:
    wanted = set(terms)
    hits: list[Hit] = []
    for record in records(folded, resolve, only=only, kinds=kinds):
        per_field: dict[str, set[str]] = {}
        best_chunk: dict[str, str] = {}
        for field in FIELD_ORDER:
            chunks = record.fields.get(field)
            if not chunks:
                continue
            found: set[str] = set()
            chunk = chunks[0]
            chunk_count = -1
            for candidate in chunks:
                candidate_terms = _field_terms([candidate], wanted)
                found |= candidate_terms
                if len(candidate_terms) > chunk_count:
                    chunk, chunk_count = candidate, len(candidate_terms)
            per_field[field] = found
            best_chunk[field] = chunk

        present: set[str] = set()
        for found in per_field.values():
            present |= found
        if require_all:
            if not wanted <= present:
                continue
        elif not present:
            continue

        matched_field = ""
        best_count = 0
        for field in FIELD_ORDER:
            count = len(per_field.get(field, ()))
            if count > best_count:
                matched_field, best_count = field, count

        snippet_source = best_chunk[matched_field]
        if matched_field == "prose":
            snippet = terms_snippet(snippet_source, wanted)
        else:
            snippet = clip(snippet_source)
        hits.append(make_hit(folded, record, matched_field, snippet))
    return hits


def search(
    folded: Fold,
    resolve: Callable[[str], bytes],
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
    """Find records whose text matches ``query``; ordered, never ranked.

    ``resolve`` maps a digest to its bytes (``Contract.resolve``). ``only``
    restricts the record types searched; ``None`` searches all of them.
    ``kinds`` restricts artifact hits to those provenance kinds and implies
    artifact-only search; an unkinded artifact never matches a kind filter.
    ``origins`` and ``approved`` filter on the derived provenance pair.
    ``match="terms"`` requires every token of the query (``any_terms`` relaxes
    that to any token); ``match="phrase"`` is the original substring behavior
    and is the only mode in which ``case_sensitive`` means anything.
    """
    if not query:
        return []
    if match not in _MATCH_MODES:
        raise ValueError(f"unknown match mode {match!r}; use terms or phrase")
    if case_sensitive and match != "phrase":
        raise ValueError("--case-sensitive is phrase-only; add --phrase")
    if any_terms and match != "terms":
        raise ValueError("--any is terms-only")

    query_terms = tokens(query)
    if match == "terms" and not query_terms:
        match = "phrase"  # a query with no tokens can only be a literal

    if match == "phrase":
        hits = _phrase_hits(
            folded,
            resolve,
            query,
            only=only,
            kinds=kinds,
            case_sensitive=case_sensitive,
        )
    else:
        hits = _terms_hits(
            folded,
            resolve,
            query_terms,
            only=only,
            kinds=kinds,
            require_all=not any_terms,
        )

    if origins is not None:
        hits = [hit for hit in hits if hit.origin in origins]
    if approved is not None:
        hits = [
            hit
            for hit in hits
            if (hit.approved_by is not None) == approved
        ]

    hits.sort(key=Hit.sort_key)
    return hits
