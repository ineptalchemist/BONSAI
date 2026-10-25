"""Forks as a derived view over the topic DAG (D89).

A *fork* is an open design question. Fork topics are the direct subtopics of the
topic whose display name is ``forks`` — a name convention, like ``_root`` (D9),
not a privileged id.

A decision *closes* a fork by being filed (membership) under that fork's topic: a
fork with at least one live member whose artifact kind is ``decision`` is closed;
otherwise it is open. Only a **decision artifact** closes a fork — a keyed
``choice`` fact filed there does not, because a fork is closed by a recorded
choice with its reasoning in a document.

Filings follow the same lineage rule the rest of the projection uses (D63): the
filed version resolves to its live head — even when that filed version was
later withdrawn — so filing a superseded version still closes the fork and
reports the head. Each closing decision carries its author, so a reader can
tell a human-committed closure from an agent-authored one.

Nothing is stored — the status is a pure function of the fold, so "what's still
open" is a query, never a hand-maintained table.
"""

from __future__ import annotations

from dataclasses import dataclass

from ..substrate.events import ArtifactKind
from .fold import Fold, artifact_heads

__all__ = ["FORK_ROOT_NAME", "Fork", "ForkDecision", "fork_root", "fork_roots", "forks"]

#: The name convention for the fork root topic (a name, not a magic id).
FORK_ROOT_NAME = "forks"


@dataclass(frozen=True)
class ForkDecision:
    """One decision that closes a fork: the live head and who authored it."""

    digest: str
    author: str
    filed: tuple[str, ...]  # the digests that were filed to cover this head


@dataclass(frozen=True)
class Fork:
    """One fork: its topic, display name, and the decisions filed under it."""

    topic_id: str
    name: str | None
    decisions: tuple[ForkDecision, ...]

    @property
    def closed(self) -> bool:
        return bool(self.decisions)


def fork_roots(folded: Fold) -> list[str]:
    """Every topic id whose display name is ``forks``, sorted (usually 0 or 1)."""
    return sorted(
        topic_id
        for topic_id, topic in folded.topics.items()
        if topic.name == FORK_ROOT_NAME
    )


def fork_root(folded: Fold) -> str | None:
    """The unique topic named ``forks``; ``None`` when there is none or several."""
    roots = fork_roots(folded)
    return roots[0] if len(roots) == 1 else None


def _filed_heads(folded: Fold, topic_id: str) -> dict[str, set[str]]:
    """A fork topic's filings resolved to their live lineage heads (D63).

    The walk starts from the filed digest even when that version was later
    withdrawn: a version belongs to its document, so a live successor still
    means the document is filed. The value is the set of digests that were
    *filed*, kept as provenance. A non-artifact filing resolves to itself and
    is dropped by the kind check downstream.
    """
    resolved: dict[str, set[str]] = {}
    for item in folded.membership.get(topic_id, ()):
        for head in artifact_heads(folded, item):
            resolved.setdefault(head, set()).add(item)
    return resolved


def forks(folded: Fold) -> list[Fork]:
    """Every fork as ``(topic, name, closing decisions)``, ordered by name then id."""
    root = fork_root(folded)
    if root is None:
        return []
    out: list[Fork] = []
    for topic_id in folded.topics[root].subtopics:
        topic = folded.topics.get(topic_id)
        if topic is None:  # an edge to a withdrawn/missing topic is not a fork
            continue
        decisions = tuple(
            ForkDecision(
                digest=head,
                author=folded.artifacts[head].author,
                filed=tuple(sorted(filed)),
            )
            for head, filed in sorted(_filed_heads(folded, topic_id).items())
            if head in folded.artifacts
            and folded.artifacts[head].kind is ArtifactKind.DECISION
        )
        out.append(Fork(topic_id, topic.name, decisions))
    return sorted(out, key=lambda fork: (fork.name or fork.topic_id, fork.topic_id))
