"""bonsai — append-only, content-addressed agent-memory substrate.

``view = fold(log)``: the graph is a deterministic, model-free projection of
the event log, never a stored source of truth. ``Contract`` is the only
surface a consumer (taproot) imports; writes relay through its gate.
"""

from .cas import CAS
from .contract import Contract
from .fold import Fold, fold
from .identity import Span, claim_id, sha256_hex
from .log import Accept, Event, Log, Reject

__all__ = [
    "CAS",
    "Accept",
    "Contract",
    "Event",
    "Fold",
    "Log",
    "Reject",
    "Span",
    "claim_id",
    "fold",
    "sha256_hex",
]
