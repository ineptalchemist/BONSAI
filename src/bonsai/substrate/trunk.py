"""Trunk management: named, fully independent bonsai stores.

A **Trunk** is to bonsai what a vault is to Obsidian — a separate container of
information with its own CAS and log. Trunks are fully independent: nothing is
shared between them, so deleting one cannot touch another and a search never
crosses a boundary. Nothing here is a substrate concept; this is a thin registry
over the store roots the CLI already accepts with ``--root``.

The registry is a small JSON file under the user config dir::

    {"current": "work", "trunks": {"work": "/abs/path", "personal": "/abs/path"}}

A registry *file* (rather than a fixed directory convention) lets a Trunk live
anywhere, including a synced or encrypted location. ``current`` is the Trunk a
command targets when neither ``--root`` nor ``--trunk`` is given.
"""

from __future__ import annotations

import contextlib
import json
import os
import re
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

__all__ = [
    "TrunkError",
    "TrunkRegistry",
    "default_config_path",
    "default_store_path",
    "path_for_uri",
    "uri_for_path",
    "valid_name",
    "valid_root_label",
]

_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")


class TrunkError(Exception):
    """A user-facing registry problem (reported, no traceback)."""


def valid_name(name: str) -> bool:
    """A Trunk name is a filesystem-safe label, not a path."""
    return bool(_NAME.match(name))


def valid_root_label(label: str) -> bool:
    """A source-root label is one clean path component.

    It becomes the URI's first component, so it must not contain ``/``, ``.``,
    or ``..`` — the same single-component rule ``link --under`` uses.
    """
    return bool(_NAME.match(label))


def default_config_path() -> Path:
    base = os.environ.get("XDG_CONFIG_HOME")
    root = Path(base).expanduser() if base else Path.home() / ".config"
    return root / "bonsai" / "trunks.json"


def default_store_path(name: str) -> Path:
    base = os.environ.get("XDG_DATA_HOME")
    root = Path(base).expanduser() if base else Path.home() / ".local" / "share"
    return root / "bonsai" / name


@dataclass
class TrunkRegistry:
    """The name → store-path map plus the current Trunk."""

    path: Path
    current: str | None = None
    trunks: dict[str, Path] = field(default_factory=dict)
    # Per-Trunk source roots: label -> host path. The label is the portable
    # half (it is already the first component of every recorded source URI);
    # the path is host config, so a store moved to another machine reports
    # `unresolvable` until re-registered rather than carrying a stale address.
    roots: dict[str, dict[str, Path]] = field(default_factory=dict)

    @classmethod
    def load(cls, path: Path | None = None) -> TrunkRegistry:
        path = path or default_config_path()
        if not path.exists():
            return cls(path)
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            raise TrunkError(f"cannot read the trunk registry {path}: {error}") from None
        if not isinstance(data, dict):
            raise TrunkError(f"the trunk registry {path} is not a JSON object")
        raw = data.get("trunks", {})
        if raw is None:
            raw = {}
        if not isinstance(raw, dict):
            raise TrunkError(
                f"the trunk registry {path} has a malformed 'trunks' (expected an object)"
            )
        trunks: dict[str, Path] = {}
        for name, value in raw.items():
            if not isinstance(name, str) or not isinstance(value, str) or not value:
                raise TrunkError(
                    f"the trunk registry {path} has a malformed entry {name!r}: {value!r}"
                )
            trunks[name] = Path(value).expanduser()
        raw_roots = data.get("roots", {})
        if raw_roots is None:
            raw_roots = {}
        if not isinstance(raw_roots, dict):
            raise TrunkError(
                f"the trunk registry {path} has a malformed 'roots' (expected an object)"
            )
        roots: dict[str, dict[str, Path]] = {}
        for trunk_name, mapping in raw_roots.items():
            if not isinstance(trunk_name, str) or not isinstance(mapping, dict):
                raise TrunkError(
                    f"the trunk registry {path} has a malformed roots entry "
                    f"{trunk_name!r}: {mapping!r}"
                )
            labels: dict[str, Path] = {}
            for label, value in mapping.items():
                if not isinstance(label, str) or not isinstance(value, str) or not value:
                    raise TrunkError(
                        f"the trunk registry {path} has a malformed root "
                        f"{trunk_name!r}/{label!r}: {value!r}"
                    )
                labels[label] = Path(value).expanduser()
            roots[trunk_name] = labels
        current = data.get("current")
        return cls(
            path,
            current if isinstance(current, str) else None,
            trunks,
            roots,
        )

    def save(self) -> None:
        data = json.dumps(
            {
                "current": self.current,
                "trunks": {name: str(path) for name, path in sorted(self.trunks.items())},
                "roots": {
                    trunk: {
                        label: str(root) for label, root in sorted(mapping.items())
                    }
                    for trunk, mapping in sorted(self.roots.items())
                },
            },
            indent=2,
            sort_keys=True,
        ) + "\n"
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
        except OSError as error:
            raise TrunkError(f"cannot create {self.path.parent}: {error}") from None
        tmp = None
        try:
            fd, tmp = tempfile.mkstemp(dir=self.path.parent, prefix=".trunks-")
            with os.fdopen(fd, "w", encoding="utf-8") as handle:
                handle.write(data)
            os.replace(tmp, self.path)
        except OSError as error:
            if tmp is not None:
                with contextlib.suppress(OSError):
                    os.unlink(tmp)
            raise TrunkError(f"cannot write the trunk registry {self.path}: {error}") from None

    def get(self, name: str) -> Path | None:
        return self.trunks.get(name)

    def add(self, name: str, path: Path) -> None:
        self.trunks[name] = path

    def roots_for(self, trunk: str) -> dict[str, Path]:
        """The roots registered for one Trunk (label -> host path)."""
        return dict(self.roots.get(trunk, {}))

    def add_root(self, trunk: str, label: str, path: Path) -> None:
        self.roots.setdefault(trunk, {})[label] = path

    def remove(self, name: str) -> Path | None:
        self.roots.pop(name, None)
        path = self.trunks.pop(name, None)
        if self.current == name:
            self.current = None
        return path

    def set_current(self, name: str) -> None:
        self.current = name


def uri_for_path(path: Path, roots: dict[str, Path]) -> tuple[str, str] | None:
    """Resolve an absolute path through the registered roots (longest first).

    Returns ``(label, uri)`` with a posix relpath, or ``None`` when the path is
    under no registered root. The label is the portable half; the path is host
    config. Nested roots resolve to the most specific match, so registering
    both ``notes`` and ``notes/sub`` addresses each file by its nearest root.
    """
    try:
        resolved = Path(path).expanduser().resolve()
    except OSError:
        return None
    best: tuple[int, str, Path] | None = None
    for label, root in roots.items():
        try:
            root_resolved = Path(root).expanduser().resolve()
        except OSError:
            continue
        if resolved == root_resolved or root_resolved in resolved.parents:
            depth = len(root_resolved.parts)
            if best is None or depth > best[0]:
                best = (depth, label, root_resolved)
    if best is None:
        return None
    _depth, label, root = best
    rel = resolved.relative_to(root).as_posix()
    if rel in ("", "."):
        return label, label
    return label, f"{label}/{rel}"


def path_for_uri(uri: str, roots: dict[str, Path]) -> Path | None:
    """Resolve a recorded URI back to disk via its first path component.

    ``None`` means the root label is not registered (report ``unresolvable``);
    a ``..`` that would escape the root is refused the same way.
    """
    label, separator, rel = uri.partition("/")
    root = roots.get(label)
    if root is None or not separator or not rel:
        return None
    try:
        root_resolved = Path(root).expanduser().resolve()
        resolved = (root_resolved / rel).resolve()
    except OSError:
        return None
    if resolved != root_resolved and root_resolved not in resolved.parents:
        return None
    return resolved
