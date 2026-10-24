"""Shared CLI plumbing: store resolution, opening, writes, and labels.

Every command module resolves its store through ``_store_root``, opens it with
``_open``, and (for writes) states an author and relays the event through
``_write``. Exit codes and ``_short`` live here because every module returns an
exit code and every module truncates an id the same way.
"""

from __future__ import annotations

import errno
import os
import shlex
import sys
from pathlib import Path

from ..contract import Contract
from ..substrate.cas import CAS
from ..substrate.events import RejectReason
from ..substrate.log import Log, Reject
from ..substrate.trunk import TrunkError, TrunkRegistry

_DEFAULT_ROOT = "~/.bonsai"

# Exit codes. A gate refusal is a normal outcome, not a failure — it is recorded
# in the log — so it must not be indistinguishable from a mistyped argument or a
# bug. argparse uses 2 for a usage error, so this stays in that convention.
EXIT_OK = 0
EXIT_REFUSED = 1  # a refused write, or a check that answered no
EXIT_USAGE = 2  # bad input or an unresolvable reference
EXIT_INTERNAL = 70  # an unexpected failure — a bug, not a refusal


class CliError(Exception):
    """A user-facing failure (reported, no traceback)."""


def _short(value: str, full: bool) -> str:
    return value if full else value[:12]


def _author(args) -> str:
    """The declared author for a write.

    There is deliberately no default: a silent one would grant the highest
    practical authority to whatever invoked the CLI. The author is
    unauthenticated until attestation lands (T3), so the caller states it.
    """
    if args.author is None:
        raise CliError(
            "a write requires an explicit --author (human, agent, root, or system)"
        )
    return args.author


def _registry() -> TrunkRegistry:
    try:
        return TrunkRegistry.load()
    except TrunkError as error:
        raise CliError(str(error)) from None


def _trunk_path(name: str) -> Path:
    registry = _registry()
    path = registry.get(name)
    if path is None:
        raise CliError(f"no Trunk named {name!r}; run `climb` to list them")
    if not path.is_dir():
        raise CliError(f"Trunk {name!r} points at a missing directory: {path}")
    return path


def _store_root(args) -> Path:
    """The store a command targets.

    Precedence: ``--root`` > ``--trunk`` > ``BONSAI_ROOT`` > ``BONSAI_TRUNK`` >
    the registry's current Trunk > ``~/.bonsai``. A Trunk name is resolved
    through the registry, and a missing target is refused rather than created,
    so a typo cannot silently start a fresh store.
    """
    if args.root is not None and args.trunk is not None:
        raise CliError("give --root or --trunk, not both")
    if args.root is not None:
        return Path(args.root).expanduser()
    if args.trunk is not None:
        return _trunk_path(args.trunk)
    env_root = os.environ.get("BONSAI_ROOT")
    if env_root:
        return Path(env_root).expanduser()
    env_trunk = os.environ.get("BONSAI_TRUNK")
    if env_trunk:
        return _trunk_path(env_trunk)
    current = _registry().current
    if current is not None:
        return _trunk_path(current)
    return Path(_DEFAULT_ROOT).expanduser()


def _reject_trunk_flag(args) -> None:
    """`--trunk` targets a store for a data command; the Trunk commands take the
    name positionally, so a `--trunk` there is a mistake, not a preference."""
    if args.trunk is not None:
        raise CliError(
            "--trunk selects a store for a data command; "
            "plant/climb/chop take the Trunk name positionally"
        )


def _open(root: Path) -> tuple[Contract, Log]:
    cas = CAS.local(root / "cas")
    log = Log(root / "log.db", cas)
    return Contract(cas, log), log


def _read_bytes(path: str) -> bytes:
    try:
        return Path(path).read_bytes()
    except OSError as error:
        raise CliError(str(error)) from None


def _write_restored(destination: str, data: bytes) -> None:
    """Write restored bytes owner-only (0600), refusing a symlinked destination.

    A restored blob is store content and may be sensitive; the default
    ``write_bytes`` would make it world-readable. ``O_NOFOLLOW`` refuses to
    write *through* a symlink, so ``--out`` cannot be aimed at something else.
    The chmod also tightens a pre-existing destination whose mode was wider.
    """
    flags = os.O_WRONLY | os.O_CREAT | os.O_TRUNC | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(destination, flags, 0o600)
    except OSError as error:
        if error.errno == errno.ELOOP:
            raise CliError(f"refusing to write through a symlink: {destination}") from None
        raise CliError(str(error)) from None
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
        os.chmod(destination, 0o600)
    except OSError as error:
        raise CliError(str(error)) from None


def _resolve_blob(contract: Contract, digest: str) -> bytes:
    try:
        return contract.resolve(digest)
    except KeyError:
        raise CliError(f"no blob {digest[:12]} in the CAS") from None
    except ValueError as error:
        raise CliError(str(error)) from None


def _blob_size(contract: Contract, digest: str) -> int:
    return len(_resolve_blob(contract, digest))


def _print_reject(result: Reject, *, log: Log | None = None, context: str = "") -> None:
    """Print a gate refusal, and the next step when it recorded a proposal.

    A ``require-approval`` refusal is not a mistake to fix — it is a proposal a
    human has to resolve. Naming it here saves the caller a ``queue`` round-trip
    and removes the chance of approving the wrong one. The id is printed as a
    prefix; ``approve`` accepts a unique prefix.
    """
    detail = f" ({result.detail})" if result.detail else ""
    print(f"rejected: {result.reason}{detail}{context}", file=sys.stderr)
    if result.reason != RejectReason.APPROVAL_REQUIRED or not result.proposal:
        return
    print(f"  proposal {result.proposal[:12]} recorded", file=sys.stderr)
    root = f"--root {shlex.quote(str(log.path.parent))} " if log is not None else ""
    print(
        f"  approve: bonsai {root}--author human approve {result.proposal[:12]}",
        file=sys.stderr,
    )


def _write(contract: Contract, event: dict, author: str, *, log: Log | None = None) -> int:
    result = contract.append(event, author)
    if isinstance(result, Reject):
        _print_reject(result, log=log)
        return EXIT_REFUSED
    print(f"accepted: seq {result.event.seq}  {result.event.hash[:12]}")
    return EXIT_OK
