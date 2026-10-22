"""Deterministic convention checks over the fold.

Read-only and model-free (C3): every rule is a pure function of the fold, so a
check is replayable and testable. A convention is *reported*, never
gate-enforced — the write already landed, and this says whether it reads as
intended. Scope is membership and ``_root`` is a naming convention (D9/D64),
so nothing here privileges an id.

The rules are structural only. Whether a schema is *useful* or *accurate* is a
reader's judgment; no check reads blob content.
"""

from __future__ import annotations

from dataclasses import dataclass

from .events import ArtifactKind
from .fold import Fold, lineage_component
from .schema import SchemaFiling, schema_filings

__all__ = ["Violation", "check"]

_ERROR = "error"
_WARNING = "warning"
_SEVERITY = {_ERROR: 0, _WARNING: 1}


@dataclass(frozen=True)
class Violation:
    """One convention finding: a stable code, a subject, and a severity."""

    code: str
    subject: str
    message: str
    severity: str = _ERROR

    def sort_key(self) -> tuple[int, str, str]:
        return (_SEVERITY.get(self.severity, 2), self.code, self.subject)


def _filed_under_live_topic(folded: Fold, digest: str) -> bool:
    """Whether a version in ``digest``'s lineage is filed under a live topic.

    Membership facts can outlive their topic. A filing under a withdrawn topic
    keeps the schema out of ``misc`` (``misc`` counts every membership) while no
    topic displays it, so the check walks the lineage component against the ids
    of topics that still exist.
    """
    component = lineage_component(digest, folded.superseded_by)
    return any(
        component & folded.membership.get(topic_id, set())
        for topic_id in folded.topics
    )


def _unfiled_schemas(folded: Fold) -> list[Violation]:
    """One finding per unfiled schema *document* (lineage component)."""
    violations: list[Violation] = []
    seen: set[frozenset[str]] = set()
    for digest, artifact in folded.artifacts.items():
        if artifact.kind is not ArtifactKind.SCHEMA:
            continue
        component = lineage_component(digest, folded.superseded_by)
        key = frozenset(component)
        if key in seen:
            continue
        seen.add(key)
        if _filed_under_live_topic(folded, digest):
            continue
        head = next(
            (
                member
                for member in sorted(component)
                if member in folded.artifacts and folded.artifacts[member].current
            ),
            digest,
        )
        violations.append(
            Violation("schema-unfiled", head, "a schema is filed in no live topic")
        )
    return violations


def _ambiguous_topics(filings: dict[str, list[SchemaFiling]]) -> list[Violation]:
    """Topics carrying more than one schema document.

    Two heads in one topic are either unrelated documents or one document that
    forked; the ``filed`` provenance sets tell them apart (a fork shares the
    ancestor that was filed).
    """
    violations: list[Violation] = []
    for topic_id, topic_filings in filings.items():
        if len(topic_filings) < 2:
            continue
        filed_sets = [set(filing.filed) for filing in topic_filings]
        forked = any(
            filed_sets[i] & filed_sets[j]
            for i in range(len(filed_sets))
            for j in range(i + 1, len(filed_sets))
        )
        heads = ", ".join(filing.head[:12] for filing in topic_filings)
        what = "one document forked into" if forked else "unrelated"
        violations.append(
            Violation(
                "schema-ambiguous",
                topic_id,
                f"{len(topic_filings)} schema heads ({what}: {heads})",
            )
        )
    return violations


def _kind_drift(folded: Fold) -> list[Violation]:
    """A current head that is not a schema though its lineage contains one."""
    violations: list[Violation] = []
    seen: set[frozenset[str]] = set()
    for digest, artifact in folded.artifacts.items():
        if not artifact.current or artifact.kind is ArtifactKind.SCHEMA:
            continue
        component = lineage_component(digest, folded.superseded_by)
        key = frozenset(component)
        if key in seen:
            continue
        seen.add(key)
        if any(
            folded.artifacts[member].kind is ArtifactKind.SCHEMA
            for member in component
            if member in folded.artifacts
        ):
            violations.append(
                Violation(
                    "schema-kind-drift",
                    digest,
                    "the current head is not a schema but its lineage contains one",
                    _WARNING,
                )
            )
    return violations


def _store_schema_missing(
    folded: Fold, filings: dict[str, list[SchemaFiling]]
) -> list[Violation]:
    if filings.get("_root"):
        return []
    if "_root" not in folded.topics:
        message = "the store root topic '_root' does not exist"
    else:
        message = "no schema is filed at the store root topic '_root'"
    return [Violation("store-schema-missing", "_root", message, _WARNING)]


def check(folded: Fold) -> list[Violation]:
    """Every schema-convention finding, in deterministic order."""
    filings = schema_filings(folded)
    violations = (
        _unfiled_schemas(folded)
        + _ambiguous_topics(filings)
        + _kind_drift(folded)
        + _store_schema_missing(folded, filings)
    )
    violations.sort(key=Violation.sort_key)
    return violations
