"""Schema projection: the current schema for a scope, derived from the fold.

A schema's scope is its membership, not the enum (D64), so "the schema for a
topic" is a fold question, not a stored tag. Each filing is resolved to its
current lineage head, and only heads whose kind is ``schema`` are kept. Filing
any version of one document collapses to that document's single head, so "one
schema per topic" is really "one schema *document* per topic."

The result is derived, never enforced: a topic can have zero schemas, one, or
two (reported as ambiguous by :mod:`bonsai.conventions`). ``_root`` is a naming
convention here, not a privileged id (D9); ``store_schema`` is the only place
the name appears.
"""

from __future__ import annotations

from dataclasses import dataclass

from ..substrate.events import ArtifactKind
from .fold import Fold, resolved_items

__all__ = [
    "AmbiguousSchema",
    "SchemaFiling",
    "schema_filings",
    "schema_for",
    "store_schema",
]


@dataclass(frozen=True)
class SchemaFiling:
    """One topic's schema, resolved to the current lineage head."""

    topic_id: str
    head: str  # the digest a reader sees (current head)
    filed: frozenset[str]  # digests actually filed (provenance)


class AmbiguousSchema(Exception):
    """More than one schema document is filed in a topic."""

    def __init__(self, topic_id: str, heads: list[str]) -> None:
        self.topic_id = topic_id
        self.heads = heads
        super().__init__(
            f"topic {topic_id!r} has {len(heads)} schema heads: " + ", ".join(heads)
        )


def _topic_filings(folded: Fold, topic_id: str) -> list[SchemaFiling]:
    filings: list[SchemaFiling] = []
    for head, filed in resolved_items(folded, topic_id).items():
        artifact = folded.artifacts.get(head)
        if artifact is not None and artifact.kind is ArtifactKind.SCHEMA:
            filings.append(SchemaFiling(topic_id, head, frozenset(filed)))
    filings.sort(key=lambda filing: filing.head)
    return filings


def schema_filings(folded: Fold) -> dict[str, list[SchemaFiling]]:
    """topic id -> its schema filings, each resolved to the current head.

    A topic appears only when it has at least one live schema head filed.
    Filings are sorted by head, so the projection is deterministic.
    """
    result: dict[str, list[SchemaFiling]] = {}
    for topic_id in folded.topics:
        filings = _topic_filings(folded, topic_id)
        if filings:
            result[topic_id] = filings
    return result


def schema_for(folded: Fold, topic_id: str) -> SchemaFiling | None:
    """The single schema for a topic, or None; raises on two or more."""
    filings = _topic_filings(folded, topic_id)
    if len(filings) > 1:
        raise AmbiguousSchema(topic_id, [filing.head for filing in filings])
    return filings[0] if filings else None


def store_schema(folded: Fold) -> SchemaFiling | None:
    """The schema filed at the conventional root topic ``_root`` (D9/D64)."""
    if "_root" not in folded.topics:
        return None
    return schema_for(folded, "_root")
