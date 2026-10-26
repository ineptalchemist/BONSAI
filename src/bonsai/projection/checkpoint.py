"""Checkpoints: a discardable, verifiable cache of fold output.

A checkpoint lives **outside** the log — it is never an event — and holds only
fold output (structure, latest values, derived state), never a consumer's
annotations. It is bound to one exact chain state by the hash of the event at
the folded seq, and verified by re-folding from the log and comparing
structurally. The consumer owns snapshot policy; correctness stays here.
"""

from __future__ import annotations

import json

from ..substrate.events import ArtifactKind, FactKind, LinkRelation
from ..substrate.identity import Span, canonical_json
from ..substrate.log import Log
from .fold import Artifact, Belief, Fact, Fold, Link, Provenance, Scar, Topic, fold

__all__ = ["fold_to_json", "load_checkpoint", "save_checkpoint", "verify_checkpoint"]


def fold_to_json(fold_obj: Fold) -> dict:
    """A JSON-native, deterministic rendering of a Fold (sets become sorted lists)."""
    return {
        "seq": fold_obj.seq,
        "topics": {
            topic_id: {
                "name": topic.name,
                "subtopics": sorted(topic.subtopics),
                "see_also": sorted(topic.see_also),
            }
            for topic_id, topic in fold_obj.topics.items()
        },
        "membership": {
            topic_id: sorted(members)
            for topic_id, members in fold_obj.membership.items()
        },
        "artifacts": {
            digest: {
                "size": artifact.size,
                "mime": artifact.mime,
                "source_uri": artifact.source_uri,
                "kind": artifact.kind.value if artifact.kind is not None else None,
                "author": artifact.author,
                "seq": artifact.seq,
                "supersedes": artifact.supersedes,
                "current": artifact.current,
            }
            for digest, artifact in fold_obj.artifacts.items()
        },
        "beliefs": {
            digest: {
                "author": belief.author,
                "seq": belief.seq,
                "standing": belief.standing,
                "supersedes": belief.supersedes,
                "current": belief.current,
                "scarred_by": belief.scarred_by,
            }
            for digest, belief in fold_obj.beliefs.items()
        },
        "scars": [
            {
                "event": scar.event,
                "target": scar.target,
                "claim_key": list(scar.claim_key) if scar.claim_key else None,
                "reason_text": scar.reason_text,
                "author": scar.author,
                "seq": scar.seq,
                "reversals": list(scar.reversals),
            }
            for scar in fold_obj.scars
        ],
        "links": [
            {
                "claim": link.claim,
                "target": link.target.to_pointer(),
                "relation": link.relation.value,
                "author": link.author,
                "seq": link.seq,
                "target_kind": (
                    link.target_kind.value if link.target_kind is not None else None
                ),
            }
            for link in fold_obj.links
        ],
        "facts": [
            {
                "kind": fact.kind.value,
                "claim_id": key_claim_id,
                "claim": fact.claim,
                "value": fact.value,
                "cites": [citation.to_pointer() for citation in fact.cites or []],
                "author": fact.author,
                "seq": fact.seq,
                "reason_text": fact.reason_text,
            }
            for (kind, key_claim_id), fact in sorted(
                fold_obj.facts.items(), key=lambda item: (item[0][0].value, item[0][1])
            )
        ],
        "names": dict(fold_obj.names),
        "sensitivity": dict(fold_obj.sensitivity),
        "misc": list(fold_obj.misc),
        "provenance": {
            key: {
                "origin": prov.origin,
                "authority": prov.authority,
                "approved_by": prov.approved_by,
                "proposal": prov.proposal,
                "batch": prov.batch,
                "batch_size": prov.batch_size,
                "role": prov.role,
                "note": prov.note,
            }
            for key, prov in fold_obj.provenance.items()
        },
        "batch_counts": dict(fold_obj.batch_counts),
    }


def _reason_text(record: dict) -> str | None:
    """The inline reasoning, when present and well-typed.

    ``None`` for a checkpoint written before the field existed (forward
    compatibility); a non-string value is malformed checkpoint data and is
    refused rather than carried into the fold.
    """
    value = record.get("reason_text")
    if value is not None and not isinstance(value, str):
        raise ValueError("reason_text must be a string or null")
    return value


def _fold_from_json(payload: dict) -> Fold:
    topics = {
        topic_id: Topic(
            id=topic_id,
            name=spec["name"],
            subtopics=set(spec["subtopics"]),
            see_also=set(spec["see_also"]),
        )
        for topic_id, spec in payload["topics"].items()
    }
    facts = {
        (FactKind(record["kind"]), record["claim_id"]): Fact(
            claim_id=record["claim_id"],
            claim=record["claim"],
            kind=FactKind(record["kind"]),
            value=record["value"],
            cites=[Span.from_pointer(pointer) for pointer in record["cites"]] or None,
            author=record["author"],
            seq=record["seq"],
            reason_text=_reason_text(record),
        )
        for record in payload["facts"]
    }
    artifacts = {
        digest: Artifact(
            digest=digest,
            size=spec["size"],
            mime=spec["mime"],
            source_uri=spec["source_uri"],
            kind=ArtifactKind(spec["kind"]) if spec["kind"] is not None else None,
            author=spec["author"],
            seq=spec["seq"],
            supersedes=spec.get("supersedes"),
            current=spec.get("current", True),
        )
        for digest, spec in payload["artifacts"].items()
    }
    superseded_by: dict[str, list[str]] = {}
    for digest, artifact in artifacts.items():
        if artifact.supersedes is not None:
            superseded_by.setdefault(artifact.supersedes, []).append(digest)
    for successors in superseded_by.values():
        successors.sort()
    for digest, artifact in artifacts.items():
        artifact.current = digest not in superseded_by
    return Fold(
        seq=payload["seq"],
        topics=topics,
        membership={
            topic_id: set(members)
            for topic_id, members in payload["membership"].items()
        },
        artifacts=artifacts,
        beliefs={
            digest: Belief(
                digest=digest,
                author=spec["author"],
                seq=spec["seq"],
                standing=spec["standing"],
                supersedes=spec["supersedes"],
                current=spec["current"],
                scarred_by=spec.get("scarred_by"),
            )
            for digest, spec in payload["beliefs"].items()
        },
        scars=[
            Scar(
                event=spec["event"],
                target=spec["target"],
                claim_key=tuple(spec["claim_key"]) if spec.get("claim_key") else None,
                reason_text=spec.get("reason_text"),
                author=spec["author"],
                seq=spec["seq"],
                reversals=list(spec.get("reversals", [])),
            )
            for spec in payload.get("scars", [])
        ],
        links=[
            Link(
                claim=record["claim"],
                target=Span.from_pointer(record["target"]),
                relation=LinkRelation(record["relation"]),
                author=record["author"],
                seq=record["seq"],
                target_kind=(
                    ArtifactKind(record["target_kind"])
                    if record["target_kind"] is not None
                    else None
                ),
            )
            for record in payload["links"]
        ],
        facts=facts,
        names=dict(payload["names"]),
        sensitivity=dict(payload["sensitivity"]),
        misc=list(payload["misc"]),
        superseded_by=superseded_by,
        provenance={
            key: Provenance(
                origin=record["origin"],
                authority=record["authority"],
                approved_by=record.get("approved_by"),
                proposal=record.get("proposal"),
                batch=record.get("batch"),
                batch_size=record.get("batch_size"),
                role=record.get("role"),
                note=record.get("note"),
            )
            for key, record in payload.get("provenance", {}).items()
        },
        batch_counts=dict(payload.get("batch_counts", {})),
    )


def save_checkpoint(fold_obj: Fold, head_hash: str) -> bytes:
    """Serialize fold output plus the chain hash of the event at ``fold_obj.seq``.

    ``head_hash`` names the hash of the event at the folded ``seq`` — the *head*
    only when the fold covers the whole log, an interior event for a prefix
    checkpoint, which is why verification reads it as an anchor. (The envelope
    key keeps the build spec's name.) ``Contract.checkpoint`` fills it from the
    log; a consumer using the substrate directly passes ``log.head().hash`` for
    a head checkpoint or the folded event's own hash for a prefix ("" for an
    empty fold).
    """
    return canonical_json(
        {"seq": fold_obj.seq, "head_hash": head_hash, "fold": fold_to_json(fold_obj)}
    )


def _fold_from_document(document: object) -> Fold:
    """Rebuild a fold from a checkpoint's ``fold`` payload, or raise ``ValueError``.

    A hand-written decoder meets arbitrary shapes: a list where an object is
    expected, a dict where a list is expected, a missing field, an unknown enum
    spelling. Every such failure must surface uniformly as ``ValueError`` so the
    callers can treat "malformed" as one thing — ``load_checkpoint`` raises it,
    ``verify_checkpoint`` returns ``False``.
    """
    if not isinstance(document, dict):
        # A wrong type is still just "malformed input" to every caller here, and
        # they handle one case; the uniform ValueError is deliberate.
        raise ValueError("checkpoint fold must be an object")  # noqa: TRY004
    try:
        return _fold_from_json(document)
    except (AttributeError, KeyError, TypeError, ValueError) as error:
        raise ValueError(f"checkpoint fold is malformed: {error}") from None


def load_checkpoint(data: bytes) -> Fold:
    """Reconstruct a checkpoint's Fold; raises ValueError/TypeError on malformed data."""
    try:
        document = json.loads(data)
    except ValueError as error:
        raise ValueError(f"checkpoint is not valid JSON: {error}") from None
    if not isinstance(document, dict) or "fold" not in document:
        raise TypeError("checkpoint envelope must be an object with a fold payload")
    folded = _fold_from_document(document["fold"])
    if document.get("seq") != folded.seq:
        raise ValueError("checkpoint envelope seq does not match the fold")
    return folded


def verify_checkpoint(data: bytes, log: Log) -> bool:
    """Whether the checkpoint matches a fresh re-fold of the log at its seq.

    Four checks, any failure returning ``False`` rather than raising: the log's
    own chain is intact, the envelope parses, the log's event at ``seq`` carries
    the stored ``head_hash`` (the chain binding), and a fresh fold equals the
    stored fold structurally.
    """
    if not log.verify():
        return False
    try:
        document = json.loads(data)
    except ValueError:
        return False
    if not isinstance(document, dict):
        return False
    seq = document.get("seq")
    head_hash = document.get("head_hash")
    if not isinstance(seq, int) or not isinstance(head_hash, str):
        return False
    try:
        loaded = _fold_from_document(document["fold"])
    except (KeyError, ValueError):
        return False
    if loaded.seq != seq:
        return False

    if seq == 0:
        if head_hash != "":
            return False
    else:
        anchored = log.event_at(seq)
        if anchored is None or anchored.hash != head_hash:
            return False

    return fold(log, seq) == loaded
