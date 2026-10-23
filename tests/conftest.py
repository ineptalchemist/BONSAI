"""Shared test fixtures.

``cas`` and ``log`` were copy-pasted into four test modules; they live here now.
Per-module helper functions (``arrive``, ``topic``, ``fact``, …) stay local —
they differ slightly between modules and a shared module would not pay for the
indirection.
"""

from pathlib import Path

import pytest

from bonsai.contract import Contract
from bonsai.substrate.cas import CAS
from bonsai.substrate.log import Log


@pytest.fixture()
def cas(tmp_path: Path) -> CAS:
    return CAS.local(tmp_path / "cas")


@pytest.fixture()
def log(tmp_path: Path, cas: CAS) -> Log:
    return Log(tmp_path / "log.db", cas)


@pytest.fixture()
def contract(cas: CAS, log: Log) -> Contract:
    return Contract(cas, log)
