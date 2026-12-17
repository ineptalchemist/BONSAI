#!/usr/bin/env python3
"""Check relative links in all Markdown files and fail on missing local targets.

Covers inline links/images ``[text](target)`` and reference definitions
``[ref]: target``. Absolute URLs (http:, mailto:, ...), fragment-only
links (``#anchor``), and the fragment part of ``file.md#anchor`` are not
resolved. A leading ``/`` is resolved against the repository root, like
GitHub does. Exits 1 listing every broken target.
"""

from __future__ import annotations

import re
import sys
import urllib.parse
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SKIP_DIRS = {".jj", ".git", "node_modules", "target"}

# Inline links/images: [text](target "title") — also the image form ![alt](t).
INLINE_LINK = re.compile(r"\[[^\]]*\]\(\s*<?([^)<>\s]+)>?(?:\s+\"[^\"]*\")?\s*\)")
# Reference definitions: [ref]: target (optionally in angle brackets, with title).
REFERENCE_LINK = re.compile(r"^ {0,3}\[[^\]]+\]:\s+<?([^<>\s]+)>?(?:\s+\"[^\"]*\")?\s*$")

SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.\-]*:")


def find_md_files() -> list[Path]:
    return sorted(
        p
        for p in REPO_ROOT.rglob("*.md")
        if not any(part in SKIP_DIRS for part in p.relative_to(REPO_ROOT).parts)
    )


def is_skippable(target: str) -> bool:
    return (
        not target
        or target.startswith("#")
        or bool(SCHEME.match(target))
    )


def resolve(md_file: Path, target: str) -> Path:
    target = urllib.parse.unquote(target.split("#", 1)[0])
    if not target:
        return md_file  # fragment-only link
    if target.startswith("/"):
        return REPO_ROOT / target.lstrip("/")
    return (md_file.parent / target).resolve()


def broken_links(md_file: Path) -> list[str]:
    broken = []
    for lineno, line in enumerate(
        md_file.read_text(encoding="utf-8", errors="replace").splitlines(), 1
    ):
        targets = [m.group(1) for m in INLINE_LINK.finditer(line)]
        ref = REFERENCE_LINK.match(line)
        if ref:
            targets.append(ref.group(1))
        for raw in targets:
            if is_skippable(raw):
                continue
            if not resolve(md_file, raw).exists():
                broken.append(f"{md_file.relative_to(REPO_ROOT)}:{lineno}: {raw}")
    return broken


def main() -> int:
    missing = []
    for md_file in find_md_files():
        missing.extend(broken_links(md_file))
    if missing:
        print(f"Broken relative links in Markdown ({len(missing)}):")
        for entry in missing:
            print(f"  {entry}")
        return 1
    files = find_md_files()
    print(f"OK: {len(files)} Markdown files, all relative links resolve.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
