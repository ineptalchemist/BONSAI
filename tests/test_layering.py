"""Pin the package layering: imports point inward, never back out.

substrate -> projection -> retrieval -> contract -> cli

A new package, or a backward edge, fails here -- which is the point.
"""

from __future__ import annotations

import ast
from pathlib import Path

SRC = Path(__file__).resolve().parent.parent / "src" / "bonsai"
ROOT = "<root>"

ALLOWED: dict[str, set[str]] = {
    ROOT: {ROOT, "substrate", "projection", "retrieval", "cli"},
    "substrate": {"substrate"},
    "projection": {"substrate", "projection"},
    "retrieval": {"substrate", "projection", "retrieval"},
    "cli": {"substrate", "projection", "retrieval", "cli", ROOT},
}


def _package(path: Path) -> str:
    return ROOT if path.parent == SRC else path.parent.name


def _target(file_pkg: str, node: ast.ImportFrom) -> str | None:
    """The bonsai package an ImportFrom lands in, or None if it is not ours."""
    if node.level:
        chain = [] if file_pkg == ROOT else [file_pkg]
        depth = len(chain) - (node.level - 1)
        if depth < 0:
            return None
        parts = chain[:depth] + (node.module.split(".") if node.module else [])
    elif node.module == "bonsai":
        return ROOT
    elif node.module and node.module.startswith("bonsai."):
        parts = node.module.split(".")[1:]
    else:
        return None

    head = parts[0] if parts else file_pkg
    return head if head in ALLOWED else ROOT


def _imports(path: Path) -> list[tuple[str, int]]:
    pkg = _package(path)
    found: list[tuple[str, int]] = []
    for node in ast.walk(ast.parse(path.read_text())):
        if not isinstance(node, ast.ImportFrom):
            continue
        target = _target(pkg, node)
        if target is not None:
            found.append((target, node.lineno))
    return found


def test_every_package_is_registered() -> None:
    seen = {_package(p) for p in SRC.rglob("*.py")}
    assert seen <= set(ALLOWED), f"unregistered package(s): {sorted(seen - set(ALLOWED))}"


def test_imports_point_inward() -> None:
    violations = []
    for path in sorted(SRC.rglob("*.py")):
        pkg = _package(path)
        for target, lineno in _imports(path):
            if target not in ALLOWED[pkg]:
                rel = path.relative_to(SRC.parent.parent)
                violations.append(f"{rel}:{lineno}: {pkg} may not import {target}")
    assert not violations, "\n".join(violations)
