"""The conformance harness: replay a scenario against a fresh store.

A scenario (``conformance/scenarios/*.json``) is a scripted sequence of gate
writes plus read-side vectors. The same runner emits goldens (``run.py emit``)
and checks an implementation against them (``run.py verify`` and
``tests/test_conformance.py``). The golden is *everything observable* — chained
events, recorded refusals, the fold, checkpoints, search/recall output, and the
derived views — minus wall-clock metadata (``created_at``).

Placeholder substitution inside scenario payloads and step fields:

- ``$blob:<name>``            — the sha256 of the blob named in ``blobs``.
- ``$event:<label>``          — the hash of the event a labeled step recorded
                                (the accepted event, or the rejected-claim for
                                a refusal — a proposal hash for approvals).
- ``$claimid:<text>``         — the claim id of a fact's claim key
                                (NFC-normalized, as the gate would store it).
- ``$membership:<topic>:<blob>`` — the v1 membership claim key for the pair.

Every step declares its expected outcome (``"expect": "accept"`` or
``"expect": {"reject": "<reason>"}``); a mismatch fails the run, so a scenario
can never drift from the behavior it pins.
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from bonsai.contract import Contract
from bonsai.projection.checkpoint import fold_to_json
from bonsai.projection.conventions import check
from bonsai.projection.forks import forks
from bonsai.projection.graph import to_dot, to_mermaid, to_tree, topic_graph
from bonsai.retrieval.recall import recall_result
from bonsai.substrate.cas import CAS
from bonsai.substrate.events import RejectReason
from bonsai.substrate.identity import (
    canonical_json,
    claim_id,
    normalize_json,
    sha256_hex,
)
from bonsai.substrate.log import Accept, Event, Log

__all__ = ["ScenarioError", "render", "run_scenario", "scenario_paths"]


class ScenarioError(AssertionError):
    """A scenario's declared expectation does not match the implementation."""


#: The Hit dataclass's fields, in declaration order (fixed for goldens).
_HIT_FIELDS = (
    "type",
    "seq",
    "matched_field",
    "snippet",
    "digest",
    "claim",
    "claim_id",
    "topic_id",
    "standing",
    "value",
    "name",
    "source_uri",
    "kind",
    "sensitivity",
    "origin",
    "authority",
    "approved_by",
)


def scenario_paths(conformance_dir: Path, name: str | None = None) -> list[Path]:
    """Scenario files in sorted order, optionally narrowed to one stem."""
    paths = sorted((conformance_dir / "scenarios").glob("*.json"))
    if name is not None:
        paths = [path for path in paths if path.stem == name]
        if not paths:
            raise ScenarioError(f"no scenario named {name!r}")
    return paths


def _substitute(obj: Any, ctx: dict[str, dict[str, str]]) -> Any:
    if isinstance(obj, str):
        if obj.startswith("$blob:"):
            return ctx["blob"][obj[len("$blob:") :]]
        if obj.startswith("$event:"):
            return ctx["event"][obj[len("$event:") :]]
        if obj.startswith("$claimid:"):
            # The gate NFC-normalizes a claim before keying it (claim_id).
            return claim_id(normalize_json(obj[len("$claimid:") :]))
        if obj.startswith("$membership:"):
            _prefix, topic, blob = obj.split(":", 2)
            return canonical_json([topic, ctx["blob"][blob]]).decode("utf-8")
        return obj
    if isinstance(obj, list):
        return [_substitute(item, ctx) for item in obj]
    if isinstance(obj, dict):
        return {key: _substitute(value, ctx) for key, value in obj.items()}
    return obj


def _event_json(event: Event) -> dict:
    """The deterministic projection of a chained event (no wall-clock field)."""
    return {
        "seq": event.seq,
        "type": str(event.type),
        "payload": event.payload,
        "author": event.author,
        "prev_hash": event.prev_hash,
        "hash": event.hash,
    }


def _hit_json(hit: Any) -> dict:
    return {field: getattr(hit, field) for field in _HIT_FIELDS}


def _stats_json(stats: Any) -> dict:
    return {
        "documents": stats.documents,
        "average_length": stats.average_length,
        "document_frequency": stats.document_frequency,
        "corpus_bytes": stats.corpus_bytes,
        "max_document_bytes": stats.max_document_bytes,
    }


def _forks_json(folded: Any) -> list:
    return [
        {
            "topic_id": fork.topic_id,
            "name": fork.name,
            "closed": fork.closed,
            "decisions": [
                {"digest": d.digest, "author": d.author, "filed": list(d.filed)}
                for d in fork.decisions
            ],
        }
        for fork in forks(folded)
    ]


def _check_json(folded: Any, log: Log) -> list:
    return [
        {
            "code": violation.code,
            "subject": violation.subject,
            "message": violation.message,
            "severity": violation.severity,
        }
        for violation in check(folded, log)
    ]


def _graph_json(folded: Any) -> dict:
    graph = topic_graph(folded)
    return {
        "tree": to_tree(graph, seq=folded.seq),
        "mermaid": to_mermaid(graph, seq=folded.seq),
        "dot": to_dot(graph, seq=folded.seq),
    }


def _reject_golden(log: Log, result: Any, label: str) -> dict:
    recorded = log.get_by_hash(result.proposal) if result.proposal else None
    return {
        "label": label,
        "outcome": "reject",
        "reason": result.reason.value,
        "detail": result.detail,
        "rejected_claim": _event_json(recorded) if recorded is not None else None,
    }


def _run_step(log: Log, ctx: dict[str, dict[str, str]], step: dict) -> dict:
    """Replay one step; returns its golden entry. Raises ScenarioError on drift."""
    label = step.get("label")
    author = _substitute(step.get("author"), ctx)
    event = _substitute(step["event"], ctx)
    expect = step.get("expect", "accept")
    want_reject = expect.get("reject") if isinstance(expect, dict) else None

    if step.get("op", "append") == "record_refusal":
        result: Any = log.record_refusal(
            event,
            author,
            RejectReason(step["reason"]),
            step.get("detail"),
        )
    else:
        result = log.append(event, author)

    accepted = isinstance(result, Accept)
    if want_reject is None and not accepted:
        raise ScenarioError(
            f"step {label!r}: expected accept, got reject "
            f"({result.reason.value}: {result.detail})"
        )
    if want_reject is not None:
        if accepted:
            raise ScenarioError(
                f"step {label!r}: expected reject {want_reject!r}, got accept"
            )
        if result.reason.value != want_reject:
            raise ScenarioError(
                f"step {label!r}: expected reject {want_reject!r}, "
                f"got {result.reason.value!r} ({result.detail})"
            )
        golden = _reject_golden(log, result, label)
        if label:
            # A refusal's recorded rejected-claim is its addressable event —
            # an approval names it as the proposal.
            ctx["event"][label] = result.proposal
        return golden

    golden = {
        "label": label,
        "outcome": "accept",
        "event": _event_json(result.event),
    }
    if label:
        ctx["event"][label] = result.event.hash
    return golden


def _run_queries(contract: Contract, queries: list[dict]) -> list:
    goldens = []
    for entry in queries:
        if "search" in entry:
            args = dict(entry["search"])
            query = args.pop("query")
            for key in ("only", "kinds", "origins"):
                if key in args:
                    args[key] = set(args[key])
            hits = contract.search(query, **args)
            goldens.append(
                {
                    "arm": "search",
                    "args": entry["search"],
                    "hits": [_hit_json(hit) for hit in hits],
                }
            )
        elif "recall" in entry:
            args = dict(entry["recall"])
            query = args.pop("query")
            for key in ("only", "kinds"):
                if key in args:
                    args[key] = set(args[key])
            result = recall_result(contract.fold(), contract.resolve, query, **args)
            goldens.append(
                {
                    "arm": "recall",
                    "args": entry["recall"],
                    "stats": _stats_json(result.stats),
                    "results": [
                        {
                            "score": rated.score,
                            "matched_terms": list(rated.matched_terms),
                            "hit": _hit_json(rated.hit),
                        }
                        for rated in result.results
                    ],
                }
            )
        else:
            raise ScenarioError(f"unknown query arm: {entry!r}")
    return goldens


def run_scenario(scenario_path: Path, work: Path) -> dict:
    """Replay one scenario against a fresh store under ``work``; return the golden."""
    scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
    cas = CAS.local(work / "cas")
    log = Log(work / "log.db", cas)
    try:
        contract = Contract(cas, log)
        ctx: dict[str, dict[str, str]] = {"blob": {}, "event": {}}
        for name, spec in scenario.get("blobs", {}).items():
            data = (
                spec.encode("utf-8")
                if isinstance(spec, str)
                else bytes.fromhex(spec["hex"])
            )
            ctx["blob"][name] = cas.put(data)

        steps = [_run_step(log, ctx, step) for step in scenario.get("steps", [])]

        head = log.head()
        folded = contract.fold()
        checkpoint = contract.checkpoint()
        golden: dict[str, Any] = {
            "scenario": scenario_path.stem,
            "steps": steps,
            "head": head.hash if head else None,
            "verify": log.verify(),
            "fold": fold_to_json(folded),
            "checkpoint": {
                "sha256": sha256_hex(checkpoint),
                "json": checkpoint.decode("utf-8"),
            },
            "checkpoint_verifies": contract.verify_checkpoint(checkpoint),
            "prefix_folds": [
                {
                    "seq": seq,
                    "fold": contract.fold_json(seq),
                    "checkpoint_sha256": sha256_hex(contract.checkpoint(seq)),
                    "checkpoint_verifies": contract.verify_checkpoint(
                        contract.checkpoint(seq)
                    ),
                }
                for seq in scenario.get("prefix_folds", [])
            ],
            "queries": _run_queries(contract, scenario.get("queries", [])),
        }
        views = scenario.get("views", [])
        rendered: dict[str, Any] = {}
        if "forks" in views:
            rendered["forks"] = _forks_json(folded)
        if "check" in views:
            rendered["check"] = _check_json(folded, log)
        if "graph" in views:
            rendered["graph"] = _graph_json(folded)
        if rendered:
            golden["views"] = rendered
        return golden
    finally:
        log.close()


def render(golden: dict) -> str:
    """The canonical golden text: sorted keys, two-space indent, trailing newline."""
    return json.dumps(golden, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
