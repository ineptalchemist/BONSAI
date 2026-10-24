"""Compatibility re-export: the analyzer now lives in the substrate.

The tokenizer moved to :mod:`bonsai.substrate.text` because the write gate needs
:func:`claim_key` for scar matching, and the substrate cannot import upward.
This module keeps the historical import path so retrieval code and tests do not
need to change. It is a re-export, not a second definition.
"""

from __future__ import annotations

from ..substrate.text import ANALYZER_VERSION, TOKEN, token_spans, tokens

__all__ = ["ANALYZER_VERSION", "TOKEN", "token_spans", "tokens"]
