"""Deterministic convention checks over the fold.

Read-only and model-free (C3): every rule is a pure function of the fold, except
the batch-grouping audits, which read the log's approval records — those are
human claims deliberately kept outside the fold. A convention is *reported*,
never gate-enforced — the write already landed, and this says whether it reads
as intended. Scope is membership and ``_root`` is a naming convention (D9/D64),
so nothing here privileges an id.

The rules are structural only — schema conventions, declared-lineage integrity,
and batch grouping. Whether a schema is *useful* or *accurate* is a reader's
judgment; no check reads blob content.
"""

from __future__ import annotations

from dataclasses import dataclass

from ..substrate.events import ArtifactKind, EventType
from ..substrate.log import Log
from .batch import batch_token
from .fold import Fold, lineage_component
from .schema import SchemaFiling, schema_filings

__all__ = ["Violation", "check", "check_topic"]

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

    ``fold.membership`` holds only live-topic filings, but a schema may have
    been filed at an older version in its lineage, so coverage is the lineage
    component rather than the digest itself.
    """
    component = lineage_component(digest, folded.superseded_by)
    return any(component & members for members in folded.membership.values())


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


def _ambiguous_violation(
    topic_id: str, topic_filings: list[SchemaFiling]
) -> Violation | None:
    """The ``schema-ambiguous`` finding for one topic, or None if unambiguous.

    Two heads in one topic are either unrelated documents or one document that
    forked; the ``filed`` provenance sets tell them apart (a fork shares the
    ancestor that was filed).
    """
    if len(topic_filings) < 2:
        return None
    filed_sets = [set(filing.filed) for filing in topic_filings]
    forked = any(
        filed_sets[i] & filed_sets[j]
        for i in range(len(filed_sets))
        for j in range(i + 1, len(filed_sets))
    )
    heads = ", ".join(filing.head[:12] for filing in topic_filings)
    what = "one document forked into" if forked else "unrelated"
    return Violation(
        "schema-ambiguous",
        topic_id,
        f"{len(topic_filings)} schema heads ({what}: {heads})",
    )


def _ambiguous_topics(filings: dict[str, list[SchemaFiling]]) -> list[Violation]:
    violations: list[Violation] = []
    for topic_id, topic_filings in filings.items():
        violation = _ambiguous_violation(topic_id, topic_filings)
        if violation is not None:
            violations.append(violation)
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


def _lineage_dangling(folded: Fold) -> list[Violation]:
    """A declared ``supersedes`` naming a digest not live in its own pool.

    Lineage is deliberately not resolvability-gated (D34/D62), so the pointer
    can dangle: the predecessor was never arrived (a typo, or a digest from
    another store) or was withdrawn. Both are reported; an artifact's dangling
    pointer also leaves a dead key in ``superseded_by``.
    """
    violations: list[Violation] = []
    for artifact in folded.artifacts.values():
        target = artifact.supersedes
        if target is not None and target not in folded.artifacts:
            violations.append(
                Violation(
                    "lineage-dangling",
                    artifact.digest,
                    f"supersedes names an artifact that is not live: {target[:12]}",
                    _WARNING,
                )
            )
    for belief in folded.beliefs.values():
        target = belief.supersedes
        if target is not None and target not in folded.beliefs:
            violations.append(
                Violation(
                    "lineage-dangling",
                    belief.digest,
                    f"supersedes names a belief that is not live: {target[:12]}",
                    _WARNING,
                )
            )
    return violations


def _document_forks(folded: Fold) -> list[Violation]:
    """Two or more current heads for one source URI (an undeclared fork).

    Artifact lineage is author-declared, so two arrivals for one URI that never
    name a predecessor both stay current. The fold cannot pick a head; ``sync``
    then refuses the document, and this reports the cause before that refusal
    surprises someone.
    """
    current: dict[str, list[str]] = {}
    for digest, artifact in folded.artifacts.items():
        if artifact.source_uri and artifact.current:
            current.setdefault(artifact.source_uri, []).append(digest)
    violations: list[Violation] = []
    for uri, heads in current.items():
        if len(heads) < 2:
            continue
        violations.append(
            Violation(
                "document-fork",
                uri,
                f"{len(heads)} current heads for one document: "
                + ", ".join(sorted(head[:12] for head in heads)),
                _WARNING,
            )
        )
    return violations


def _batch_findings(log: Log, limit_seq: int) -> list[Violation]:
    """Audit the human-claimed batch groupings (the approvals live outside the fold).

    Two claims can disagree with the record: a token that no longer recomputes
    from its landed proposals (a full batch has no conflicted members, so the
    token's conflict component is empty), and one token naming two event types
    (a batch is one type by construction). Only events at or before
    ``limit_seq`` are in scope, so a prefix fold is audited as of its own seq.
    """
    groups: dict[str, list[tuple[str, str]]] = {}
    planned: dict[str, int] = {}
    for event in log.events():
        if event.type != EventType.APPROVAL or event.seq > limit_seq:
            continue
        token = event.payload.get("batch")
        if not isinstance(token, str):
            continue
        accepted = log.get_by_hash(event.payload.get("event"))
        accepted_type = str(accepted.type) if accepted is not None else "?"
        groups.setdefault(token, []).append(
            (event.payload["proposal"], accepted_type)
        )
        size = event.payload.get("batch_size")
        if isinstance(size, int):
            planned[token] = size

    violations: list[Violation] = []
    for token, approvals in groups.items():
        types = {accepted_type for _proposal, accepted_type in approvals}
        if len(types) > 1:
            violations.append(
                Violation(
                    "batch-type-mismatch",
                    token,
                    f"{len(types)} event types share one batch token: "
                    + ", ".join(sorted(types)),
                )
            )
        expected = planned.get(token)
        if expected is not None and len(approvals) == expected:
            # A full batch has no conflicted members (the commit refuses them),
            # so its token's conflict component is empty and recomputes from
            # the landed proposal hashes alone.
            recomputed = batch_token((proposal for proposal, _ in approvals), ())
            if recomputed != token:
                violations.append(
                    Violation(
                        "batch-token-mismatch",
                        token,
                        "the token does not recompute from the landed proposals",
                    )
                )
    return violations


def check(folded: Fold, log: Log | None = None) -> list[Violation]:
    """Every schema-convention, lineage, and batch finding, deterministically.

    The batch audit needs the log (approvals are audit records, not fold
    content); every other rule is a pure function of ``folded``.
    """
    filings = schema_filings(folded)
    violations = (
        _unfiled_schemas(folded)
        + _ambiguous_topics(filings)
        + _kind_drift(folded)
        + _store_schema_missing(folded, filings)
        + _lineage_dangling(folded)
        + _document_forks(folded)
        + (_batch_findings(log, folded.seq) if log is not None else [])
    )
    violations.sort(key=Violation.sort_key)
    return violations


def check_topic(folded: Fold, topic_id: str) -> list[Violation]:
    """The per-topic schema check: exactly one schema document, or a report.

    Store-wide findings (unfiled schemas, kind drift, dangling lineage) are
    excluded — they do not belong to any single topic. ``topic-schema-missing``
    is raised only here: an arbitrary topic is not expected to carry a schema,
    so the store-wide check stays quiet about it.
    """
    filings = schema_filings(folded).get(topic_id, [])
    if not filings:
        return [
            Violation(
                "topic-schema-missing",
                topic_id,
                "no schema is filed in this topic",
                _WARNING,
            )
        ]
    violation = _ambiguous_violation(topic_id, filings)
    return [violation] if violation is not None else []
