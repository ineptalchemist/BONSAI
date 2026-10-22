"""Deterministic, model-free search over the fold.

Search is a **filter**, not a ranker: it reports records whose text contains the
query, in a fixed, reproducible order. Relevance, composition, and recall
quality belong to taproot — the reader — so nothing here invokes a model and
nothing here claims to. Keeping it deterministic keeps it testable and keeps C3
intact on the read path.

The scan covers the live fold plus the CAS prose it points at (artifacts and
beliefs). There is no index in v1: a store this size does not need one, and an
index would be a cache with its own invalidation story — the same reason
checkpoints live outside the log. An index, if growth ever demands it, belongs
behind this same `search` surface.

Matching is case-insensitive substring by default. An artifact `kinds` filter
narrows hits by provenance kind. A hit names the *field* that
matched (``prose``, ``source_uri``, ``claim``, ``value``, ``id``, ``name``) and
carries a clipped snippet around the first match for prose, or the matched value
itself for short fields. Sensitivity is surfaced, never filtered: withholding is
the policy layer's job (taproot), not a search concern.
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass

from .fold import Fold

__all__ = ["TYPES", "Hit", "search"]

#: The record types search understands, in the order results are reported.
TYPES = ("belief", "artifact", "fact", "topic")

_TYPE_ORDER = {name: index for index, name in enumerate(TYPES)}

_SNIPPET_RADIUS = 60  # characters kept on each side of a prose match
_CLIP = 160  # characters kept for a short-field match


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

    def sort_key(self) -> tuple[int, int, str]:
        return (_TYPE_ORDER[self.type], -self.seq, _identity(self))


def _identity(hit: Hit) -> str:
    return hit.digest or hit.claim_id or hit.topic_id or ""


def _contains(haystack: str, needle: str, case_sensitive: bool) -> int:
    if case_sensitive:
        return haystack.find(needle)
    return haystack.lower().find(needle.lower())


def _clip(text: str, limit: int = _CLIP) -> str:
    collapsed = " ".join(text.split())
    return collapsed[:limit] + "..." if len(collapsed) > limit else collapsed


def _snippet(text: str, query: str, case_sensitive: bool) -> str:
    """A window around the first match in whitespace-collapsed text."""
    collapsed = " ".join(text.split())
    index = _contains(collapsed, query, case_sensitive)
    if index < 0:
        return _clip(collapsed)
    start = max(0, index - _SNIPPET_RADIUS)
    end = min(len(collapsed), index + len(query) + _SNIPPET_RADIUS)
    prefix = "..." if start > 0 else ""
    suffix = "..." if end < len(collapsed) else ""
    return prefix + collapsed[start:end] + suffix


def _prose(resolve: Callable[[str], bytes], digest: str) -> str | None:
    try:
        return resolve(digest).decode("utf-8", errors="replace")
    except KeyError:
        return None


def _sensitivity(folded: Fold, digest: str) -> str | None:
    if digest not in folded.sensitivity:
        return None
    return folded.sensitivity[digest] or ""


def search(
    folded: Fold,
    resolve: Callable[[str], bytes],
    query: str,
    *,
    only: set[str] | None = None,
    kinds: set[str] | None = None,
    case_sensitive: bool = False,
) -> list[Hit]:
    """Find records whose text contains ``query``; ordered, never ranked.

    ``resolve`` maps a digest to its bytes (``Contract.resolve``). ``only``
    restricts the record types searched; ``None`` searches all of them.
    ``kinds`` restricts artifact hits to those provenance kinds and implies
    artifact-only search; an unkinded artifact never matches a kind filter.
    """
    if not query:
        return []
    wanted = set(TYPES) if only is None else set(only) & set(TYPES)
    if kinds is not None:
        wanted &= {"artifact"}
    if not wanted:
        return []

    hits: list[Hit] = []

    if "belief" in wanted:
        for digest, belief in folded.beliefs.items():
            prose = _prose(resolve, digest)
            if prose is None or _contains(prose, query, case_sensitive) < 0:
                continue
            hits.append(
                Hit(
                    type="belief",
                    seq=belief.seq,
                    matched_field="prose",
                    snippet=_snippet(prose, query, case_sensitive),
                    digest=digest,
                    standing=belief.standing,
                    sensitivity=_sensitivity(folded, digest),
                )
            )

    if "artifact" in wanted:
        for digest, artifact in folded.artifacts.items():
            if kinds is not None and (
                artifact.kind is None or artifact.kind.value not in kinds
            ):
                continue
            matched = None
            if artifact.source_uri and _contains(
                artifact.source_uri, query, case_sensitive
            ) >= 0:
                matched = "source_uri", _clip(artifact.source_uri)
            else:
                prose = _prose(resolve, digest)
                if prose is not None and _contains(prose, query, case_sensitive) >= 0:
                    matched = "prose", _snippet(prose, query, case_sensitive)
            if matched is None:
                continue
            field, snippet = matched
            hits.append(
                Hit(
                    type="artifact",
                    seq=artifact.seq,
                    matched_field=field,
                    snippet=snippet,
                    digest=digest,
                    source_uri=artifact.source_uri,
                    kind=str(artifact.kind) if artifact.kind else None,
                    sensitivity=_sensitivity(folded, digest),
                )
            )

    if "fact" in wanted:
        for fact in folded.facts.values():
            # Membership facts are organizational plumbing, not content.
            if fact.kind.value == "membership":
                continue
            rendered = "" if fact.value is None else str(fact.value)
            if _contains(fact.claim, query, case_sensitive) >= 0:
                field, snippet = "claim", _clip(fact.claim)
            elif _contains(rendered, query, case_sensitive) >= 0:
                field, snippet = "value", _clip(rendered)
            else:
                continue
            hits.append(
                Hit(
                    type="fact",
                    seq=fact.seq,
                    matched_field=field,
                    snippet=snippet,
                    claim=fact.claim,
                    claim_id=fact.claim_id,
                    value=fact.value,
                    sensitivity=_sensitivity(folded, fact.claim_id),
                )
            )

    if "topic" in wanted:
        extra_names: dict[str, list[str]] = {}
        for name, topic_id in folded.names.items():
            extra_names.setdefault(topic_id, []).append(name)
        for topic_id, topic in folded.topics.items():
            if _contains(topic_id, query, case_sensitive) >= 0:
                field, snippet = "id", _clip(topic_id)
            elif topic.name is not None and _contains(
                topic.name, query, case_sensitive
            ) >= 0:
                field, snippet = "name", _clip(topic.name)
            else:
                field, snippet = None, ""
                for name in extra_names.get(topic_id, ()):
                    if name != topic.name and _contains(name, query, case_sensitive) >= 0:
                        field, snippet = "name", _clip(name)
                        break
                if field is None:
                    continue
            hits.append(
                Hit(
                    type="topic",
                    seq=0,  # a topic carries no seq in the fold
                    matched_field=field,
                    snippet=snippet,
                    topic_id=topic_id,
                    name=topic.name,
                )
            )

    hits.sort(key=Hit.sort_key)
    return hits
