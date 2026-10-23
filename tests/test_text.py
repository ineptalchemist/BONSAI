"""Tests for bonsai.text — one tokenizer for matching and for snippets."""

from bonsai.retrieval.text import ANALYZER_VERSION, token_spans, tokens


def test_analyzer_version_is_recorded():
    assert ANALYZER_VERSION == 1


def test_token_shapes():
    assert tokens("Paper.Count") == ["paper", "count"]
    assert tokens("v3") == ["v3"]
    assert tokens("notes_directory/foo.md") == [
        "notes",
        "directory",
        "foo",
        "md",
    ]
    assert tokens("E-Mail") == ["e", "mail"]
    # Non-ASCII letters are separators, not letters: the class is ASCII.
    assert tokens("Straße") == ["stra", "e"]
    assert tokens("café") == ["caf"]
    assert tokens("日本語") == []
    assert tokens("--") == []
    assert tokens("") == []


def test_spans_slice_back_to_the_source():
    text = "Alpha_Beta v3 café Straße"
    found = token_spans(text)
    assert [(start, end) for start, end, _ in found] == sorted(
        (start, end) for start, end, _ in found
    )
    for start, end, token in found:
        assert text[start:end].casefold() == token


def test_whitespace_collapse_does_not_change_tokens():
    # Snippets collapse whitespace before scanning for spans; if collapsing
    # changed token boundaries the window would highlight the wrong word.
    assert tokens("alpha\nbeta\tgamma") == tokens("alpha beta gamma")


def test_under_and_digits_survive():
    assert tokens("seq_12 and 2026-10-23") == ["seq", "12", "and", "2026", "10", "23"]
