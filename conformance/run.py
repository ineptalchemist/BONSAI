"""Emit or verify conformance goldens.

Usage (from the repo root):

    uv run python conformance/run.py emit [scenario]    # (re)write goldens
    uv run python conformance/run.py verify [scenario]  # recompute and diff

``verify`` exits 1 on any drift and prints a unified diff. The pytest wrapper
(``tests/test_conformance.py``) runs the same check in the normal suite.
"""

from __future__ import annotations

import argparse
import difflib
import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from harness import render, run_scenario, scenario_paths

CONFORMANCE = Path(__file__).resolve().parent


def _diff(path: Path, stored: dict, current: dict) -> str:
    return "\n".join(
        difflib.unified_diff(
            render(stored).splitlines(),
            render(current).splitlines(),
            fromfile=f"goldens/{path.stem}.golden.json",
            tofile="recomputed",
            lineterm="",
        )
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("emit", "verify"))
    parser.add_argument("scenario", nargs="?", default=None)
    args = parser.parse_args()

    failed = 0
    for path in scenario_paths(CONFORMANCE, args.scenario):
        with tempfile.TemporaryDirectory() as work:
            current = run_scenario(path, Path(work))
        golden_path = CONFORMANCE / "goldens" / f"{path.stem}.golden.json"
        if args.command == "emit":
            golden_path.write_text(render(current), encoding="utf-8")
            print(f"emitted {golden_path.name}")
            continue
        if not golden_path.exists():
            print(f"{path.stem}: MISSING golden — run emit", file=sys.stderr)
            failed += 1
            continue
        stored = json.loads(golden_path.read_text(encoding="utf-8"))
        if stored == current:
            print(f"{path.stem}: ok")
        else:
            print(f"{path.stem}: DRIFT")
            print(_diff(path, stored, current))
            failed += 1
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
