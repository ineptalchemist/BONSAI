"""The tokenizer: one definition of a term, and the analyzer version.

Search and ranking must agree on what a word is, and a snippet must be able to
find the word it highlights. Both facts come from one regex and one function:
``token_spans`` scans the **original** text (so the offsets it returns are valid
for a snippet window) and casefolds each match. ``tokens`` is a projection of
it.

This module lives in the substrate because the write gate needs it: a scar key
is a deterministic function of a belief's prose, and the gate must compute it
without importing upward. Retrieval re-exports the same definitions
(``bonsai.retrieval.text``), so there is one tokenizer, not two.

Matching on the original text rather than on a casefolded copy is deliberate:
``str.casefold`` can change length, which would shift every position after the
first such character and put a snippet in the wrong place. Because the
character class is ASCII, casefolding here only lowercases, so a token's value
can never diverge from its shape.

The ASCII class has a cost, stated plainly: a non-ASCII letter separates tokens
(``Straße`` is ``stra`` + ``e``) and text with no ASCII letters at all (CJK, for
one) produces no tokens. ``search`` compensates with a phrase fallback when the
query yields nothing; ``recall`` cannot see such text. A Unicode-aware analyzer
is a later ``ANALYZER_VERSION``, not a bug fix.

There is no stemming and no stopword list in v1: stopwords would break
identifier queries (``paper.count``), and idf already discounts common terms.
Stemming is a real recall improvement and a second variable, so it waits behind
``ANALYZER_VERSION = 2``.

``ANALYZER_VERSION`` is stored in any derived index and echoed in ``recall``
output. A change to tokenization changes results with no log event, so it must
bump the version and force a rebuild.
"""

from __future__ import annotations

import re

__all__ = [
    "ANALYZER_VERSION",
    "SCAR_KEY_VERSION",
    "TOKEN",
    "claim_key",
    "token_spans",
    "tokens",
]

#: Bumped whenever tokenization changes. Part of every index envelope.
ANALYZER_VERSION = 1

#: Bumped whenever :func:`claim_key` changes. A scar key is derived state; a
#: key change alters gate behavior with no log event, so it is versioned the
#: same way the analyzer is.
SCAR_KEY_VERSION = 1

#: Matched against the original text. Underscore is a separator, not a
#: token character: `snake_case` filenames are common here, and a user searches
#: "photo automation", not the exact underscored identifier.
TOKEN = re.compile(r"[A-Za-z0-9]+")


def token_spans(text: str) -> list[tuple[int, int, str]]:
    """``(start, end, token)`` for every token, offsets valid in ``text``."""
    return [
        (match.start(), match.end(), match.group(0).casefold())
        for match in TOKEN.finditer(text)
    ]


def tokens(text: str) -> list[str]:
    """The token sequence of ``text`` — the analyzer's only public shape."""
    return [token for _, _, token in token_spans(text)]


def claim_key(text: str) -> tuple[str, ...]:
    """The order-insensitive token bag of a claim — a scar and gate key.

    An empty tuple means "no analyzable tokens" (non-Latin or punctuation-only
    prose). Callers must treat an empty key as *absent*, never as a key: an
    empty key would otherwise match every other empty-key claim.
    """
    return tuple(sorted(set(tokens(text))))
