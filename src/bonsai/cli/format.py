"""Text and JSON renderers for CLI records.

The presentation layer: one place decides how a topic, belief, artifact, fact,
link, or the whole fold is shown to a human or a machine. It never mutates
anything; the fold and the log are read-only inputs.
"""

from __future__ import annotations

import json

from ..contract import Contract
from ..projection.fold import (
    Fold,
    Provenance,
    artifact_provenance_key,
    belief_provenance_key,
    event_provenance,
    fact_provenance_key,
    parse_membership_key,
    resolved_items,
)
from ..projection.schema import schema_filings
from ..substrate.events import EventType, FactKind, LinkRelation
from ..substrate.identity import Span, claim_id
from ..substrate.log import Event, Log
from .common import _short


def _excerpt(contract: Contract, digest: str) -> str:
    try:
        text = " ".join(contract.resolve(digest).decode("utf-8", errors="replace").split())
    except KeyError:
        return "(prose missing from the CAS)"
    return text[:64] + "..." if len(text) > 64 else text


def _clip(text: str, limit: int) -> str:
    return text[:limit] + "..." if len(text) > limit else text


def _span_text(contract: Contract, span: Span, limit: int = 120) -> str:
    """The cited bytes as one clipped line; a bad pointer never breaks a view."""
    try:
        data = contract.resolve(span)
    except KeyError:
        return "(blob missing from the CAS)"
    except ValueError as error:
        return f"(span unreadable: {error})"
    return _clip(" ".join(data.decode("utf-8", errors="replace").split()), limit)


def _sensitivity_json(folded: Fold, digest: str) -> dict | None:
    if digest not in folded.sensitivity:
        return None
    return {"level": folded.sensitivity[digest]}


def _sensitivity_label(folded: Fold, digest: str) -> str | None:
    if digest not in folded.sensitivity:
        return None
    level = folded.sensitivity[digest]
    return f"marked ({level})" if level else "marked"


def _sensitivity_suffix(sensitivity: str | None) -> str:
    if sensitivity is None:
        return ""
    return f"  (marked ({sensitivity}))" if sensitivity else "  (marked)"


def _provenance_label(
    folded: Fold, prov: Provenance | None, *, full: bool = False
) -> str:
    """The human-facing origin/authority pair, with batch progress when known."""
    if prov is None:
        return "unknown provenance"
    if prov.authority == "none" or prov.origin == "system":
        label = "mirror (no authority)"
    elif prov.origin == "co-authored":
        label = f"co-authored, {prov.authority}-approved"
    elif prov.origin == "agent":
        label = (
            f"agent-authored, {prov.authority}-approved"
            if prov.approved_by
            else "agent-authored (direct)"
        )
    elif prov.approved_by:
        label = f"human-authored, {prov.authority}-approved"
    elif prov.authority == "root":
        label = "human-authored (root)"
    else:
        label = "human-authored"
    if prov.batch:
        landed = folded.batch_counts.get(prov.batch, 0)
        planned = prov.batch_size if prov.batch_size is not None else landed
        label += f" (batch {landed} of {planned})"
    return label


def _provenance_fields(prov: Provenance | None) -> dict:
    """Flat JSON fields for an item's provenance (all None when unknown)."""
    return {
        "origin": prov.origin if prov is not None else None,
        "authority": prov.authority if prov is not None else None,
        "approved_by": prov.approved_by if prov is not None else None,
        "proposal": prov.proposal if prov is not None else None,
        "batch": prov.batch if prov is not None else None,
        "batch_size": prov.batch_size if prov is not None else None,
        "role": prov.role if prov is not None else None,
        "note": prov.note if prov is not None else None,
    }


def _provenance_lines(
    folded: Fold, prov: Provenance | None, log: Log, *, full: bool
) -> list[str]:
    """The text pair plus the proposal pointer, never a bare author."""
    lines = [f"  provenance: {_provenance_label(folded, prov, full=full)}"]
    if prov is not None and prov.proposal is not None:
        proposal = log.get_by_hash(prov.proposal)
        seq_text = f" (seq {proposal.seq})" if proposal is not None else ""
        lines.append(f"  proposal: {_short(prov.proposal, full)}{seq_text}")
    if prov is not None and prov.role == "coauthor":
        lines.append("  co-authorship: the accepted content differs from the draft")
    if prov is not None and prov.note:
        lines.append(f'  note: "{prov.note}"')
    return lines


def _link_target_label(folded: Fold, link) -> str:
    """A link target's kind when it is an artifact, else its live type."""
    if link.target_kind:
        return str(link.target_kind)
    if link.target.hash in folded.beliefs:
        return "belief"
    if link.target.hash in folded.artifacts:
        return "artifact"
    return "unresolved"


def _belief_links(folded: Fold, digest: str) -> list:
    return [link for link in folded.links if link.claim == digest]


def _superseding(folded: Fold, digest: str) -> list[str]:
    return sorted(
        belief.digest
        for belief in folded.beliefs.values()
        if belief.supersedes == digest
    )


def _belief_prose(contract: Contract, digest: str) -> str:
    try:
        return contract.resolve(digest).decode("utf-8", errors="replace")
    except KeyError:
        return "(prose missing from the CAS)"


def _linked_in(folded: Fold, item_id: str) -> list[str]:
    """The topics an item is linked into (reverse membership)."""
    return sorted(
        topic_id for topic_id, items in folded.membership.items() if item_id in items
    )


def _topic_parents(folded: Fold, topic_id: str) -> list[str]:
    """The topics whose ``subtopics`` contain ``topic_id`` (direct parents only)."""
    return sorted(
        parent for parent, topic in folded.topics.items() if topic_id in topic.subtopics
    )


def _topic_ref(folded: Fold, topic_id: str) -> str:
    """A topic id, marked when the topic no longer exists (an orphaned edge)."""
    return topic_id if topic_id in folded.topics else f"{topic_id} (orphaned)"


def _artifact_versions(log: Log, folded: Fold, uri: str) -> list[dict]:
    """Every recorded arrival for one source URI, newest first."""
    versions = []
    for event in log.events():
        if event.type != EventType.ARTIFACT_ARRIVED:
            continue
        if event.payload.get("source_uri") != uri:
            continue
        digest = event.payload["sha256"]
        versions.append(
            {
                "seq": event.seq,
                "digest": digest,
                "size": event.payload.get("size"),
                "created_at": event.created_at,
                "live": digest in folded.artifacts,
            }
        )
    versions.sort(key=lambda row: row["seq"], reverse=True)
    return versions


def _fact_history(folded: Fold, log: Log, fact) -> list[dict]:
    """Every add/replace event behind one fact (the fold keeps only the latest)."""
    events = list(log.events())
    withdrawn = log.withdrawn()
    history = []
    for event in events:
        if event.type not in (EventType.FACT_ADDED, EventType.FACT_REPLACED):
            continue
        payload = event.payload
        if FactKind(payload["kind"]) != fact.kind:
            continue
        if claim_id(payload["claim"]) != fact.claim_id:
            continue
        if fact.kind in (FactKind.VALUE, FactKind.CHOICE, FactKind.DECISION):
            prov = event_provenance(log, event)
            prov_label = _provenance_label(folded, prov)
            prov_fields = _provenance_fields(prov)
        else:
            prov_label = event.author
            prov_fields = _provenance_fields(None)
        history.append(
            {
                "seq": event.seq,
                "type": str(event.type),
                "value": payload["value"],
                # The per-step "why" (D87): a choice's reversal trail is the
                # point, so each step keeps the reason it was written with.
                "reasonText": payload.get("reasonText"),
                "author": event.author,
                "created_at": event.created_at,
                "live": event.hash not in withdrawn,
                "provenance": prov_label,
                **prov_fields,
            }
        )
    return history


def _topic_items(folded: Fold, topic_id: str) -> tuple[list, list, list, list]:
    """Split a topic's linked items into (artifacts, beliefs, facts, unresolved).

    Artifacts are resolved to their current head(s) along live ``supersedes``
    edges (D63); each entry carries its artifact and the digest(s) that were
    actually filed. Beliefs, facts, and unresolvable strings resolve to
    themselves. Membership facts are not validated for item resolvability at
    the gate, so a stale link is possible; it is reported rather than dropped.
    """
    artifacts, beliefs, facts, unresolved = [], [], [], []
    for item, filed in sorted(resolved_items(folded, topic_id).items()):
        if item in folded.artifacts:
            artifacts.append((folded.artifacts[item], sorted(filed)))
        elif item in folded.beliefs:
            beliefs.append(folded.beliefs[item])
        else:
            matched = [fact for fact in folded.facts.values() if fact.claim_id == item]
            if matched:
                facts.extend(matched)
            else:
                unresolved.append(item)
    return artifacts, beliefs, facts, unresolved


# --- JSON renderers -----------------------------------------------------------
def _link_json(link, folded: Fold, contract: Contract) -> dict:
    return {
        "claim": link.claim,
        "relation": str(link.relation),
        "target": link.target.to_pointer(),
        "target_kind": str(link.target_kind) if link.target_kind else None,
        "target_type": (
            "artifact"
            if link.target.hash in folded.artifacts
            else "belief"
            if link.target.hash in folded.beliefs
            else None
        ),
        "excerpt": _span_text(contract, link.target),
        "author": link.author,
        "event_seq": link.seq,
    }


def _topic_json(topic, folded: Fold, contract: Contract) -> dict:
    artifacts, beliefs, facts, unresolved = _topic_items(folded, topic.id)
    return {
        "seq": folded.seq,
        "type": "topic",
        "id": topic.id,
        "name": topic.name,
        "parents": _topic_parents(folded, topic.id),
        "ancestors": sorted(topic.ancestors(folded.topics)),
        "subtopics": sorted(topic.subtopics),
        "see_also": sorted(topic.see_also),
        "orphaned": sorted(
            topic_id
            for topic_id in topic.subtopics | topic.see_also
            if topic_id not in folded.topics
        ),
        "schemas": [
            filing.head for filing in schema_filings(folded).get(topic.id, [])
        ],
        "artifacts": [
            {
                "digest": artifact.digest,
                "kind": str(artifact.kind) if artifact.kind else None,
                "mime": artifact.mime,
                "size": artifact.size,
                "source_uri": artifact.source_uri,
                "filed_as": filed,
            }
            for artifact, filed in artifacts
        ],
        "beliefs": [
            {
                "digest": belief.digest,
                "standing": belief.standing,
                "current": belief.current,
                "excerpt": _excerpt(contract, belief.digest),
            }
            for belief in beliefs
        ],
        "facts": [
            {
                "claim_id": fact.claim_id,
                "claim": fact.claim,
                "kind": str(fact.kind),
                "value": fact.value,
            }
            for fact in facts
        ],
        "unresolved": unresolved,
    }


def _stale_supports(folded: Fold, claim: str) -> list:
    """Supports whose target artifact is live but no longer current (D62)."""
    return [
        link
        for link in folded.links
        if link.claim == claim
        and link.relation is LinkRelation.SUPPORTS
        and link.target.hash in folded.artifacts
        and not folded.artifacts[link.target.hash].current
    ]


def _belief_json(belief, folded: Fold, contract: Contract) -> dict:
    return {
        "seq": folded.seq,
        "type": "belief",
        "digest": belief.digest,
        "author": belief.author,
        "event_seq": belief.seq,
        **_provenance_fields(
            folded.provenance.get(belief_provenance_key(belief.digest))
        ),
        "standing": belief.standing,
        "current": belief.current,
        "supersedes": belief.supersedes,
        "scarred_by": belief.scarred_by,
        "superseded_by": _superseding(folded, belief.digest),
        "stale_supports": [
            {
                "target": link.target.hash,
                "superseded_by": folded.superseded_by.get(link.target.hash, []),
            }
            for link in _stale_supports(folded, belief.digest)
        ],
        "sensitivity": _sensitivity_json(folded, belief.digest),
        "prose": _belief_prose(contract, belief.digest),
        "linked_in": _linked_in(folded, belief.digest),
        "links": [
            _link_json(link, folded, contract)
            for link in _belief_links(folded, belief.digest)
        ],
        "links_in": [
            _link_json(link, folded, contract)
            for link in folded.links
            if link.target.hash == belief.digest
        ],
    }


def _scar_for(folded: Fold, target: str):
    """The scar whose target is ``target`` (there is at most one live withdraw)."""
    for scar in folded.scars:
        if scar.target == target:
            return scar
    return None


def _scar_json(scar) -> dict:
    return {
        "event": scar.event,
        "target": scar.target,
        "author": scar.author,
        "event_seq": scar.seq,
        "reason_text": scar.reason_text,
        "claim_key": list(scar.claim_key) if scar.claim_key else [],
        "reversals": scar.reversals,
    }


def _scar_line(scar, *, full: bool) -> str:
    reason = f'  "{scar.reason_text}"' if scar.reason_text else ""
    reversals = (
        "  reversed by " + ", ".join(_short(ref, full) for ref in scar.reversals)
        if scar.reversals
        else ""
    )
    return (
        f"  seq {scar.seq:<5} {_short(scar.event, full):<12} -> "
        f"{_short(scar.target, full):<12} {scar.author:<6}{reason}{reversals}"
    )


def _artifact_json(artifact, folded: Fold, log: Log, contract: Contract) -> dict:
    incoming = [link for link in folded.links if link.target.hash == artifact.digest]
    return {
        "seq": folded.seq,
        "type": "artifact",
        "digest": artifact.digest,
        "author": artifact.author,
        "event_seq": artifact.seq,
        **_provenance_fields(
            folded.provenance.get(artifact_provenance_key(artifact.digest))
        ),
        "kind": str(artifact.kind) if artifact.kind else None,
        "mime": artifact.mime,
        "size": artifact.size,
        "source_uri": artifact.source_uri,
        "supersedes": artifact.supersedes,
        "current": artifact.current,
        "superseded_by": folded.superseded_by.get(artifact.digest, []),
        "sensitivity": _sensitivity_json(folded, artifact.digest),
        "linked_in": _linked_in(folded, artifact.digest),
        "links_in": [
            _link_json(link, folded, contract) for link in incoming
        ],
        "versions": (
            _artifact_versions(log, folded, artifact.source_uri)
            if artifact.source_uri
            else []
        ),
    }


def _fact_json(fact, folded: Fold, log: Log, contract: Contract) -> dict:
    pair = (
        parse_membership_key(fact.claim)
        if fact.kind == FactKind.MEMBERSHIP
        else None
    )
    return {
        "seq": folded.seq,
        "type": "fact",
        "claim_id": fact.claim_id,
        "claim": fact.claim,
        "kind": str(fact.kind),
        "value": fact.value,
        "reasonText": fact.reason_text,
        "membership": {"topic": pair[0], "item": pair[1]} if pair else None,
        "author": fact.author,
        "event_seq": fact.seq,
        **_provenance_fields(
            folded.provenance.get(fact_provenance_key(fact.kind, fact.claim_id))
        ),
        "sensitivity": _sensitivity_json(folded, fact.claim_id),
        "linked_in": _linked_in(folded, fact.claim_id),
        "cites": [
            {**span.to_pointer(), "text": _span_text(contract, span)}
            for span in fact.cites or []
        ],
        "links": [
            _link_json(link, folded, contract)
            for link in folded.links
            if link.claim == fact.claim_id
        ],
        "history": _fact_history(folded, log, fact),
    }


# --- text renderers -----------------------------------------------------------
def _topic_text(topic, folded: Fold, contract: Contract, *, full: bool) -> str:
    lines = [f"topic {topic.id}" + (f'  "{topic.name}"' if topic.name else "")]
    parents = _topic_parents(folded, topic.id)
    if parents:
        lines.append("  parents: " + ", ".join(parents))
    if topic.subtopics:
        lines.append(
            "  subtopics: "
            + ", ".join(_topic_ref(folded, child) for child in sorted(topic.subtopics))
        )
    if topic.see_also:
        lines.append(
            "  see-also: "
            + ", ".join(_topic_ref(folded, peer) for peer in sorted(topic.see_also))
        )
    schema_heads = [
        filing.head for filing in schema_filings(folded).get(topic.id, [])
    ]
    if len(schema_heads) == 1:
        lines.append(f"  schema: {_short(schema_heads[0], full)}")
    elif schema_heads:
        lines.append(
            f"  schema: ambiguous ({len(schema_heads)}): "
            + ", ".join(_short(head, full) for head in schema_heads)
        )
    artifacts, beliefs, facts, unresolved = _topic_items(folded, topic.id)
    if not (artifacts or beliefs or facts or unresolved):
        lines.append("  (no linked items)")
    if artifacts:
        lines.append(f"  artifacts ({len(artifacts)})")
        for artifact, filed in artifacts:
            bits = [f"[{artifact.kind}]" if artifact.kind else "[artifact]"]
            if artifact.size is not None:
                bits.append(f"{artifact.size} B")
            if artifact.mime:
                bits.append(artifact.mime)
            if artifact.source_uri:
                bits.append(artifact.source_uri)
            line = f"    {_short(artifact.digest, full)}  " + "  ".join(bits)
            if filed != [artifact.digest]:
                via = ", ".join(
                    _short(digest, full) for digest in filed if digest != artifact.digest
                )
                line += f"  (filed as {via})"
            lines.append(line)
    if beliefs:
        lines.append(f"  beliefs ({len(beliefs)})")
        for belief in beliefs:
            mark = "[current]" if belief.current else "[superseded]"
            lines.append(
                f'    {belief.standing:<15} {_short(belief.digest, full)}  {mark}  '
                f'"{_excerpt(contract, belief.digest)}"'
            )
    if facts:
        lines.append(f"  facts ({len(facts)})")
        for fact in facts:
            pair = (
                parse_membership_key(fact.claim)
                if fact.kind == FactKind.MEMBERSHIP
                else None
            )
            if pair is not None:
                lines.append(f"    membership  {pair[0]} <- {_short(pair[1], full)}")
            else:
                lines.append(f"    {fact.kind!s:<10} {fact.claim} = {fact.value!r}")
    if unresolved:
        lines.append(f"  unresolved ({len(unresolved)})")
        for item in unresolved:
            lines.append(f"    {_short(item, full)}")
    return "\n".join(lines)


def _belief_text(
    belief, folded: Fold, log: Log, contract: Contract, *, full: bool
) -> str:
    lines = [f"belief {_short(belief.digest, full)}  (event seq {belief.seq})"]
    lines.extend(
        _provenance_lines(
            folded,
            folded.provenance.get(belief_provenance_key(belief.digest)),
            log,
            full=full,
        )
    )
    lines.append(f"  standing: {belief.standing}")
    if belief.scarred_by is not None:
        scar = _scar_for(folded, belief.scarred_by)
        reason = f' — "{scar.reason_text}"' if scar and scar.reason_text else ""
        lines.append(
            f"  [scar] re-asserts refuted {_short(belief.scarred_by, full)}{reason}"
        )
    if belief.current:
        lines.append("  current: yes")
    else:
        successors = _superseding(folded, belief.digest)
        lines.append(
            "  current: no — superseded by "
            + ", ".join(_short(digest, full) for digest in successors)
        )
    if belief.supersedes is not None:
        lines.append(f"  supersedes: {_short(belief.supersedes, full)}")
    stale = _stale_supports(folded, belief.digest)
    if stale:
        lines.append(
            f"  stale supports: {len(stale)} (citing superseded artifact versions)"
        )
    mark = _sensitivity_label(folded, belief.digest)
    if mark:
        lines.append(f"  sensitivity: {mark}")
    linked = _linked_in(folded, belief.digest)
    if linked:
        lines.append("  linked in: " + ", ".join(linked))
    lines.append("  prose:")
    lines.extend("    " + line for line in _belief_prose(contract, belief.digest).splitlines())
    links = _belief_links(folded, belief.digest)
    lines.append(f"  links out ({len(links)})")
    for link in links:
        span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
        lines.append(
            f"    {link.relation!s:<12} -> {_short(link.target.hash, full)}"
            f"  [{_link_target_label(folded, link)}]  {span}"
            f'  "{_span_text(contract, link.target)}"'
        )
    incoming = [link for link in folded.links if link.target.hash == belief.digest]
    lines.append(f"  links in ({len(incoming)})")
    for link in incoming:
        span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
        lines.append(
            f"    {link.relation!s:<12} <- {_short(link.claim, full)}"
            f"  {span}  \"{_span_text(contract, link.target)}\""
        )
    return "\n".join(lines)


def _artifact_text(artifact, folded: Fold, log: Log, contract: Contract, *, full: bool) -> str:
    lines = [f"artifact {_short(artifact.digest, full)}  (event seq {artifact.seq})"]
    head = []
    if artifact.kind:
        head.append(f"kind: {artifact.kind}")
    if artifact.mime:
        head.append(f"mime: {artifact.mime}")
    if artifact.size is not None:
        head.append(f"size: {artifact.size} B")
    if head:
        lines.append("  " + "  ".join(head))
    if artifact.source_uri:
        lines.append(f"  uri: {artifact.source_uri}")
    if artifact.supersedes is not None:
        lines.append(f"  supersedes: {_short(artifact.supersedes, full)}")
    successors = folded.superseded_by.get(artifact.digest, [])
    if successors:
        lines.append(
            "  current: no — superseded by "
            + ", ".join(_short(digest, full) for digest in successors)
        )
    else:
        lines.append("  current: yes")
    lines.extend(
        _provenance_lines(
            folded,
            folded.provenance.get(artifact_provenance_key(artifact.digest)),
            log,
            full=full,
        )
    )
    mark = _sensitivity_label(folded, artifact.digest)
    if mark:
        lines.append(f"  sensitivity: {mark}")
    linked = _linked_in(folded, artifact.digest)
    if linked:
        lines.append("  linked in: " + ", ".join(linked))
    incoming = [link for link in folded.links if link.target.hash == artifact.digest]
    lines.append(f"  links in ({len(incoming)})")
    for link in incoming:
        span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
        lines.append(
            f"    {link.relation!s:<12} {_short(link.claim, full)} -> {span}"
            f'  "{_span_text(contract, link.target)}"'
        )
    versions = (
        _artifact_versions(log, folded, artifact.source_uri)
        if artifact.source_uri
        else []
    )
    if len(versions) > 1:
        lines.append(f"  versions ({len(versions)})")
        for row in versions:
            size = f'{row["size"]} B' if row["size"] is not None else "-"
            status = "live" if row["live"] else "withdrawn"
            lines.append(
                f'    seq {row["seq"]:<5} {_short(row["digest"], full)}  '
                f'{size:>9}  {status}'
            )
    return "\n".join(lines)


def _fact_text(fact, folded: Fold, log: Log, contract: Contract, *, full: bool) -> str:
    pair = (
        parse_membership_key(fact.claim)
        if fact.kind == FactKind.MEMBERSHIP
        else None
    )
    if pair is not None:
        title = f"fact membership  {pair[0]} <- {_short(pair[1], full)}"
    elif fact.kind == FactKind.NAME:
        title = f"fact name  {fact.claim!r} -> {fact.value}"
    else:
        title = f"fact {fact.kind}  {fact.claim}"
    lines = [f"{title}  (event seq {fact.seq})"]
    lines.append(f"  value: {fact.value!r}")
    if fact.reason_text:
        lines.append(f"  reason: {fact.reason_text!r}")
    prov = folded.provenance.get(fact_provenance_key(fact.kind, fact.claim_id))
    if prov is None:
        # An organizational fact (membership, name, track) is not content and
        # keeps its raw author; the pair would be a category error.
        lines.append(f"  author: {fact.author}")
    else:
        lines.extend(_provenance_lines(folded, prov, log, full=full))
    mark = _sensitivity_label(folded, fact.claim_id)
    if mark:
        lines.append(f"  sensitivity: {mark}")
    linked = _linked_in(folded, fact.claim_id)
    if linked:
        lines.append("  linked in: " + ", ".join(linked))
    cites = fact.cites or []
    if cites:
        lines.append(f"  cites ({len(cites)})")
        for span in cites:
            lines.append(
                f"    {_short(span.hash, full)}"
                f" [{span.offset}..{span.offset + span.length})"
                f'  "{_span_text(contract, span)}"'
            )
    links = [link for link in folded.links if link.claim == fact.claim_id]
    if links:
        lines.append(f"  links out ({len(links)})")
        for link in links:
            span = f"[{link.target.offset}..{link.target.offset + link.target.length})"
            lines.append(
                f"    {link.relation!s:<12} -> {_short(link.target.hash, full)}"
                f"  [{_link_target_label(folded, link)}]  {span}"
                f'  "{_span_text(contract, link.target)}"'
            )
    history = _fact_history(folded, log, fact)
    if len(history) > 1:
        lines.append(f"  history ({len(history)})")
        for row in history:
            status = "" if row["live"] else "  (withdrawn)"
            line = (
                f'    seq {row["seq"]:<5} {row["type"]:<14} '
                f'{row["value"]!r}  {row["provenance"]}{status}'
            )
            if row["reasonText"]:
                line += f'  -- {row["reasonText"]!r}'
            lines.append(line)
    return "\n".join(lines)


# --- the whole fold -----------------------------------------------------------
def _format_fold(folded: Fold, contract: Contract, *, full: bool) -> str:
    lines = [f"fold at seq {folded.seq}"]

    if folded.topics:
        lines.append(f"\ntopics ({len(folded.topics)})")
        for topic_id in sorted(folded.topics):
            topic = folded.topics[topic_id]
            label = f' "{topic.name}"' if topic.name else ""
            bits = []
            if topic.subtopics:
                bits.append("subtopics: " + ", ".join(sorted(topic.subtopics)))
            if topic.see_also:
                bits.append("see-also: " + ", ".join(sorted(topic.see_also)))
            extra = f"  ({'; '.join(bits)})" if bits else ""
            lines.append(f"  {topic_id}{label}{extra}")

    if folded.beliefs:
        lines.append(f"\nbeliefs ({len(folded.beliefs)})")
        superseded_by = {
            belief.supersedes: digest
            for digest, belief in folded.beliefs.items()
            if belief.supersedes is not None
        }
        for digest in sorted(folded.beliefs, key=lambda d: folded.beliefs[d].seq):
            belief = folded.beliefs[digest]
            if belief.current:
                mark = "[current]"
            else:
                mark = f"[superseded by {_short(superseded_by.get(digest, ''), full)}]"
            if belief.scarred_by is not None:
                mark = f"[scar] {mark}"
            lines.append(
                f'  {belief.standing:<15} {_short(digest, full)}  {mark}  '
                f'"{_excerpt(contract, digest)}"'
            )

    if folded.scars:
        lines.append(f"\nscars ({len(folded.scars)})")
        for scar in folded.scars:
            lines.append(_scar_line(scar, full=full))

    if folded.links:
        lines.append(f"\nlinks ({len(folded.links)})")
        for link_record in folded.links:
            if link_record.target_kind:
                label = str(link_record.target_kind)
            elif link_record.target.hash in folded.artifacts:
                label = "artifact"
            elif link_record.target.hash in folded.beliefs:
                label = "belief"
            else:
                label = "?"
            lines.append(
                f"  {link_record.relation!s:<12} {_short(link_record.claim, full)}"
                f" -> {_short(link_record.target.hash, full)}  [{label}]"
            )

    if folded.artifacts:
        lines.append(f"\nartifacts ({len(folded.artifacts)})")
        for digest in sorted(folded.artifacts):
            artifact = folded.artifacts[digest]
            parts = []
            if artifact.kind:
                parts.append(f"[{artifact.kind}]")
            parts.extend(
                part
                for part in (
                    artifact.mime,
                    f"{artifact.size} B" if artifact.size is not None else None,
                    artifact.source_uri,
                )
                if part
            )
            lines.append(f"  {_short(digest, full)}  {'  '.join(parts)}".rstrip())

    if folded.facts:
        lines.append(f"\nregistry ({len(folded.facts)})")
        for kind, fact_id in sorted(folded.facts, key=lambda key: (key[0].value, key[1])):
            fact = folded.facts[(kind, fact_id)]
            label = fact.claim
            if kind == FactKind.MEMBERSHIP:
                pair = parse_membership_key(label)
                if pair is not None:
                    lines.append(f"  membership {pair[0]} <- {_short(pair[1], full)}")
                    continue
            line = f"  {kind!s:<10} {label} = {fact.value!r}"
            if fact.reason_text:
                reason = fact.reason_text
                if len(reason) > 100:
                    reason = reason[:97] + "..."
                line += f"  -- {reason}"
            lines.append(line)

    if folded.membership:
        lines.append("\nmembership")
        for topic_id in sorted(folded.membership):
            items = ", ".join(
                _short(item, full) for item in sorted(folded.membership[topic_id])
            )
            lines.append(f"  {topic_id}: {items}")

    if folded.names:
        lines.append("\nnames")
        for name in sorted(folded.names):
            lines.append(f"  {name!r} -> {folded.names[name]}")

    if folded.sensitivity:
        lines.append("\nsensitivity")
        for digest in sorted(folded.sensitivity):
            level = folded.sensitivity[digest]
            lines.append(f"  {_short(digest, full)}" + (f"  ({level})" if level else ""))

    if folded.misc:
        count = len(folded.misc)
        shown = ", ".join(_short(item, full) for item in folded.misc[:10])
        more = f" (+{count - 10} more)" if count > 10 else ""
        lines.append(f"\nmisc ({count}): {shown}{more}")

    return "\n".join(lines)


# --- search and log summaries -------------------------------------------------
def _search_hit_json(hit) -> dict:
    return {
        "type": hit.type,
        "seq": hit.seq,
        "matched_field": hit.matched_field,
        "snippet": hit.snippet,
        "digest": hit.digest,
        "claim": hit.claim,
        "claim_id": hit.claim_id,
        "topic_id": hit.topic_id,
        "standing": hit.standing,
        "value": hit.value,
        "name": hit.name,
        "source_uri": hit.source_uri,
        "kind": hit.kind,
        "sensitivity": hit.sensitivity,
        "origin": hit.origin,
        "authority": hit.authority,
        "approved_by": hit.approved_by,
    }


def _search_line(hit, full: bool) -> str:
    if hit.type == "belief":
        return (
            f"belief    {_short(hit.digest, full):<12} {hit.standing:<15} "
            f'"{hit.snippet}"{_sensitivity_suffix(hit.sensitivity)}'
        )
    if hit.type == "artifact":
        kind = f"[{hit.kind}]" if hit.kind else "[artifact]"
        uri = hit.source_uri or ""
        return (
            f"artifact  {_short(hit.digest, full):<12} {kind:<12} {uri}"
            f'  "{hit.snippet}"{_sensitivity_suffix(hit.sensitivity)}'
        )
    if hit.type == "fact":
        # The snippet adds information only when the reason matched; for a
        # claim or value match it would just repeat what the line already says.
        detail = f'  "{hit.snippet}"' if hit.matched_field == "reasonText" else ""
        return (
            f"fact      {hit.claim} = {hit.value!r}{detail}"
            f"{_sensitivity_suffix(hit.sensitivity)}"
        )
    name = f'"{hit.name}"' if hit.name else ""
    return f"topic     {_short(hit.topic_id, full):<12} {name}".rstrip()


def _recall_hit_json(rated) -> dict:
    """A search hit plus the two fields a ranker adds."""
    payload = _search_hit_json(rated.hit)
    payload["score"] = rated.score
    payload["matched_terms"] = list(rated.matched_terms)
    return payload


def _recall_line(rated, full: bool) -> str:
    return f"{rated.score:>8.3f}  " + _search_line(rated.hit, full)


def _summarize(event: Event, full: bool) -> str:
    return _summarize_event(event.type, event.payload, full)


def _summarize_event(type_, payload: dict, full: bool) -> str:
    summary = json.dumps(payload, ensure_ascii=False)
    if type_ == EventType.REJECTED_CLAIM:
        embedded = payload.get("event") or {}
        refused = embedded.get("type") if isinstance(embedded, dict) else None
        summary = f"{payload['reason']}  (refused {refused})"
        if refused == EventType.APPROVAL.value:
            proposal = (embedded.get("payload") or {}).get("proposal")
            if isinstance(proposal, str):
                summary += f"  proposal {_short(proposal, full)}"
    elif type_ == EventType.APPROVAL:
        proposal = payload.get("proposal")
        event = payload.get("event")
        summary = (
            f"approves {_short(proposal if isinstance(proposal, str) else '?', full)}"
            f" -> {_short(event if isinstance(event, str) else '?', full)}"
        )
        if payload.get("role") == "coauthor":
            summary += "  [coauthor]"
        if payload.get("batch"):
            summary += f"  [batch {_short(payload['batch'], full)}]"
        if payload.get("note"):
            summary += f'  "{payload["note"]}"'
    elif type_ == EventType.POLICY_SET:
        summary = f"agent -> {payload.get('agent', '?')}"
    elif type_ == EventType.FACT_ADDED or type_ == EventType.FACT_REPLACED:
        summary = f"{payload['kind']}  {payload['claim']} = {payload['value']!r}"
        if payload.get("reasonText"):
            summary += f"  -- {payload['reasonText']!r}"
        if payload["kind"] == "membership":
            pair = parse_membership_key(payload["claim"])
            if pair is not None:
                summary = f"membership  {pair[0]} <- {_short(pair[1], full)}"
    elif type_ == EventType.ARTIFACT_ARRIVED:
        uri = f"  {payload['source_uri']}" if payload.get("source_uri") else ""
        summary = _short(payload["sha256"], full) + uri
    elif type_ == EventType.BELIEF_ADDED:
        summary = _short(payload["sha256"], full)
    elif type_ == EventType.WITHDRAW:
        summary = f"{_short(payload['target'], full)}  ({payload['reason']})"
    elif type_ == EventType.EDGE:
        summary = f"{payload['from']} -> {payload['to']}  ({payload['relation']})"
    elif type_ == EventType.LINK:
        target = payload["target"]["hash"]
        summary = (
            f"{_short(payload['claim'], full)} -> {_short(target, full)}  ({payload['relation']})"
        )
    elif type_ == EventType.TOPIC_CREATE:
        summary = payload["id"] + (f'  "{payload["name"]}"' if payload.get("name") else "")
    elif type_ == EventType.SENSITIVITY_MARK:
        level = f"  ({payload['level']})" if payload.get("level") else ""
        summary = _short(payload["target"], full) + level
    return summary if full else summary[:80]
