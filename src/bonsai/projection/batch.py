"""Batch approval: the plan token and the conflict grouping.

Pure helpers shared by the CLI (which prints and checks the token) and
``check`` (which recomputes it from a landed batch). Keeping them in one place
is what stops the two from disagreeing about what the token commits to.
"""

from __future__ import annotations

from collections.abc import Iterable

from ..substrate.events import EventType
from ..substrate.identity import canonical_json, claim_id, sha256_hex

__all__ = ["batch_conflicts", "batch_token"]


def batch_token(selected: Iterable[str], conflicts: Iterable[str]) -> str:
    """The plan token: selected proposal hashes plus the selected conflicts.

    ``conflicts`` is the subset of ``selected`` that belongs to a conflict group
    at plan time. Including it makes the token change when a sibling is
    resolved (or appears) between ``--dry-run`` and ``--plan``, so the plan
    cannot silently land a value the human saw as blocked. A full batch has no
    conflicted members (the commit refuses them), so its token's conflict
    component is empty and ``check`` can recompute it from the approvals alone.
    """
    return sha256_hex(
        canonical_json({"selected": sorted(selected), "conflicts": sorted(conflicts)})
    )


def batch_conflicts(
    items: Iterable[tuple[str, dict]],
) -> dict[tuple, list[str]]:
    """Group ``(proposal_hash, embedded_event)`` pairs that collide on one item.

    Artifacts collide on a non-empty source URI; facts collide on
    ``(kind, claim_id)`` across both ``fact-added`` and ``fact-replaced``.
    Beliefs, links, edges, and rekind arrivals (no URI) are not grouped.
    """
    groups: dict[tuple, list[str]] = {}
    for proposal_hash, embedded in items:
        event_type = embedded.get("type")
        payload = embedded.get("payload") or {}
        if event_type == EventType.ARTIFACT_ARRIVED.value:
            uri = payload.get("source_uri")
            if not (isinstance(uri, str) and uri):
                continue
            key = ("artifact", uri)
        elif event_type in (
            EventType.FACT_ADDED.value,
            EventType.FACT_REPLACED.value,
        ):
            key = (
                "fact",
                str(payload.get("kind")),
                claim_id(str(payload.get("claim", ""))),
            )
        else:
            continue
        groups.setdefault(key, []).append(proposal_hash)
    return {key: hashes for key, hashes in groups.items() if len(hashes) > 1}
