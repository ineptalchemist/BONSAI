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
    "valid_name",
]

_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")


class TrunkError(Exception):
    """A user-facing registry problem (reported, no traceback)."""


def valid_name(name: str) -> bool:
    """A Trunk name is a filesystem-safe label, not a path."""
    return bool(_NAME.match(name))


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
        current = data.get("current")
        return cls(path, current if isinstance(current, str) else None, trunks)

    def save(self) -> None:
        data = json.dumps(
            {
                "current": self.current,
                "trunks": {name: str(path) for name, path in sorted(self.trunks.items())},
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

    def remove(self, name: str) -> Path | None:
        path = self.trunks.pop(name, None)
        if self.current == name:
            self.current = None
        return path

    def set_current(self, name: str) -> None:
        self.current = name
