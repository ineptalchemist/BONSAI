"""The conformance gate: the implementation must reproduce every golden.

Each scenario replays against a fresh store and the result is compared to the
committed golden — chained events, recorded refusals, the fold, checkpoints,
search/recall output, and the derived views. The two coverage tests pin the
corpus's own completeness: every event type and every reject reason must be
exercised, so a new event type or refusal code fails here until the corpus
grows a scenario for it.
"""

from __future__ import annotations

import json
import sys
import tempfile
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "conformance"))

from harness import run_scenario, scenario_paths

from bonsai.substrate.events import EventType, RejectReason

CONFORMANCE = Path(__file__).resolve().parents[1] / "conformance"

_SCENARIOS = scenario_paths(CONFORMANCE)


@pytest.mark.parametrize("path", _SCENARIOS, ids=[p.stem for p in _SCENARIOS])
def test_scenario_reproduces_golden(path: Path) -> None:
    golden_path = CONFORMANCE / "goldens" / f"{path.stem}.golden.json"
    assert golden_path.exists(), (
        f"no golden for {path.stem}: uv run python conformance/run.py emit"
    )
    stored = json.loads(golden_path.read_text(encoding="utf-8"))
    with tempfile.TemporaryDirectory() as work:
        current = run_scenario(path, Path(work))
    assert current == stored, (
        f"{path.stem} drifts from its golden — re-emit if the change is "
        "intended, or fix the regression"
    )


def _golden_steps() -> list[dict]:
    steps: list[dict] = []
    for path in _SCENARIOS:
        golden = json.loads(
            (CONFORMANCE / "goldens" / f"{path.stem}.golden.json").read_text(
                encoding="utf-8"
            )
        )
        steps.extend(golden["steps"])
    return steps


def test_every_event_type_is_exercised() -> None:
    covered = {
        step["event"]["type"] for step in _golden_steps() if step["outcome"] == "accept"
    }
    if any(step["outcome"] == "reject" for step in _golden_steps()):
        covered.add(str(EventType.REJECTED_CLAIM))
    assert covered == {str(member) for member in EventType}


def test_every_reject_reason_is_exercised() -> None:
    covered = {
        step["reason"] for step in _golden_steps() if step["outcome"] == "reject"
    }
    assert covered == {str(member) for member in RejectReason}
