"""Tests for bonsai.recall — deterministic BM25F candidate generation."""

import json
import math

from bonsai.cli import main
from bonsai.projection.fold import fold
from bonsai.retrieval.corpus import Posting, Record, Stats
from bonsai.retrieval.recall import K1, WEIGHTS, B, Scored, rank, recall, recall_result
from bonsai.substrate.cas import CAS
from bonsai.substrate.log import Accept, Log


def arrive(
    log: Log,
    cas: CAS,
    data: bytes,
    uri: str | None = None,
    kind: str | None = None,
) -> str:
    digest = cas.put(data)
    payload: dict = {"sha256": digest}
    if uri:
        payload["source_uri"] = uri
    if kind:
        payload["kind"] = kind
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": payload}, "human"),
        Accept,
    )
    return digest


def believe(log: Log, cas: CAS, text: str) -> str:
    digest = cas.put(text.encode("utf-8"))
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human"),
        Accept,
    )
    return digest


def topic(log: Log, topic_id: str, name: str | None = None) -> None:
    payload: dict = {"id": topic_id}
    if name:
        payload["name"] = name
    assert isinstance(
        log.append({"type": "topic-create", "payload": payload}, "human"), Accept
    )


def fact(log: Log, claim: str, kind: str, value, cites=None) -> None:
    payload: dict = {"claim": claim, "kind": kind, "value": value}
    if cites:
        payload["cites"] = cites
    assert isinstance(
        log.append({"type": "fact-added", "payload": payload}, "human"), Accept
    )


# ------------------------------------------------------------------ the scorer


def _scored(*postings: Posting, stats: Stats, terms: set[str]) -> list[Scored]:
    return rank(stats, list(postings), terms)


def test_bm25f_scores_a_hand_computed_corpus():
    """Three docs, one field, query 'alpha beta' — values derived by hand."""
    stats = Stats(
        documents=3,
        average_length={"prose": 8 / 3},
        document_frequency={"alpha": 2, "beta": 2},
        corpus_bytes=0,
        max_document_bytes=0,
    )
    postings = [
        Posting(
            Record("artifact", "a", 3, {}),
            {"alpha": {"prose": 1}, "beta": {"prose": 2}},
            {"prose": 3},
        ),
        Posting(
            Record("artifact", "b", 2, {}),
            {"alpha": {"prose": 1}},
            {"prose": 2},
        ),
        Posting(
            Record("artifact", "c", 1, {}),
            {"beta": {"prose": 1}},
            {"prose": 3},
        ),
    ]

    scored = _scored(*postings, stats=stats, terms={"alpha", "beta"})

    assert [(item.posting.record.key, item.score) for item in scored] == [
        ("a", 1.071445),
        ("b", 0.523548),
        ("c", 0.447139),
    ]


def test_bm25f_combines_fields_at_term_frequency_level():
    """One doc, term in prose and source_uri — weighted tf, one idf."""
    stats = Stats(
        documents=1,
        average_length={"prose": 2.0, "source_uri": 1.0},
        document_frequency={"alpha": 1},
        corpus_bytes=0,
        max_document_bytes=0,
    )
    posting = Posting(
        Record("artifact", "a", 1, {}),
        {"alpha": {"prose": 1, "source_uri": 1}},
        {"prose": 2, "source_uri": 1},
    )

    scored = _scored(posting, stats=stats, terms={"alpha"})

    # vf = 1/(0.25+0.75*2/2) + 2.0/(0.25+0.75*1/1) = 1.0 + 2.0 = 3.0
    # idf = ln(1 + (1-1+0.5)/(1+0.5)) = ln(4/3)
    idf = math.log(4 / 3)
    expected = round(idf * 3.0 * (K1 + 1) / (K1 + 3.0), 6)
    assert scored[0].score == expected
    # The anchor term's strongest field is the URI, where the weight is 2.0.
    assert scored[0].matched_field == "source_uri"


def test_rank_is_independent_of_posting_order():
    stats = Stats(
        documents=3,
        average_length={"prose": 8 / 3},
        document_frequency={"alpha": 2, "beta": 2},
        corpus_bytes=0,
        max_document_bytes=0,
    )
    a = Posting(
        Record("artifact", "a", 3, {}),
        {"alpha": {"prose": 1}, "beta": {"prose": 2}},
        {"prose": 3},
    )
    b = Posting(
        Record("artifact", "b", 2, {}),
        {"alpha": {"prose": 1}},
        {"prose": 2},
    )
    c = Posting(
        Record("artifact", "c", 1, {}),
        {"beta": {"prose": 1}},
        {"prose": 3},
    )
    forward = rank(stats, [a, b, c], {"alpha", "beta"})
    backward = rank(stats, [c, b, a], {"alpha", "beta"})
    assert [(i.posting.record.key, i.score) for i in forward] == [
        (i.posting.record.key, i.score) for i in backward
    ]


def test_equal_scores_fall_back_to_the_search_order():
    stats = Stats(
        documents=2,
        average_length={"prose": 1.0},
        document_frequency={"alpha": 2},
        corpus_bytes=0,
        max_document_bytes=0,
    )
    older = Posting(
        Record("artifact", "older", 1, {}), {"alpha": {"prose": 1}}, {"prose": 1}
    )
    newer = Posting(
        Record("artifact", "newer", 2, {}), {"alpha": {"prose": 1}}, {"prose": 1}
    )
    scored = rank(stats, [older, newer], {"alpha"})
    # same score; seq descending puts the newer arrival first
    assert [item.posting.record.key for item in scored] == ["newer", "older"]


def test_rank_with_no_documents_or_no_postings():
    empty = Stats(0, {}, {}, 0, 0)
    assert rank(empty, [], {"alpha"}) == []
    stats = Stats(1, {"prose": 1.0}, {"alpha": 1}, 0, 0)
    assert rank(stats, [], {"alpha"}) == []


def test_rank_ignores_a_term_the_statistics_do_not_know():
    stats = Stats(1, {"prose": 1.0}, {"alpha": 1}, 0, 0)
    posting = Posting(
        Record("artifact", "a", 1, {}),
        {"alpha": {"prose": 1}, "ghost": {"prose": 1}},
        {"prose": 2},
    )
    scored = rank(stats, [posting], {"alpha", "ghost"})
    assert scored[0].matched_terms == ("alpha",)
    assert scored[0].matched_field == "prose"


# ----------------------------------------------------------------- integration


def test_recall_ranks_matches_and_reports_fields(log, cas, contract):
    believe(log, cas, "Mixing tasks hurts retrieval quality.")
    arrive(log, cas, b"Context compression is separate from retrieval.", "papers/x.txt", "source")
    folded = fold(log)

    hits = recall(folded, contract.resolve, "retrieval quality")
    assert hits
    assert all(hit.score > 0 for hit in hits)
    assert hits[0].matched_terms == ("quality", "retrieval")
    assert all(hit.hit.sensitivity is None for hit in hits)


def test_recall_defaults_to_any_term_and_all_narrows(log, cas, contract):
    believe(log, cas, "alpha")
    believe(log, cas, "alpha beta")
    believe(log, cas, "gamma")
    folded = fold(log)

    loose = recall(folded, contract.resolve, "alpha beta")
    strict = recall(folded, contract.resolve, "alpha beta", require_all=True)
    assert len(loose) == 2
    assert len(strict) == 1
    assert strict[0].matched_terms == ("alpha", "beta")


def test_recall_skips_membership_and_respects_filters(log, cas, contract):
    topic(log, "retrieval")
    fact(log, '["retrieval", "abc"]', "membership", "abc")
    believe(log, cas, "retrieval belief")
    arrive(log, cas, b"retrieval artifact", "x.txt", "source")
    folded = fold(log)

    hits = recall(folded, contract.resolve, "retrieval")
    assert {hit.hit.type for hit in hits} == {"belief", "artifact", "topic"}

    only_beliefs = recall(folded, contract.resolve, "retrieval", only={"belief"})
    assert [hit.hit.type for hit in only_beliefs] == ["belief"]


def test_recall_skips_track_facts(log, cas, contract):
    fact(log, "notes_directory/tracked-note.md", "track", True)
    assert recall(fold(log), contract.resolve, "tracked") == []


def test_recall_kind_filter_narrows_artifacts(log, cas, contract):
    arrive(log, cas, b"shared guide", "guide.md", "schema")
    arrive(log, cas, b"shared note", "note.md", "note")
    folded = fold(log)

    hits = recall(folded, contract.resolve, "shared", kinds={"schema"})
    assert [hit.hit.kind for hit in hits] == ["schema"]
    both = recall(folded, contract.resolve, "shared", kinds={"schema", "note"})
    assert len(both) == 2


def test_recall_is_byte_identical_across_runs(log, cas, contract):
    believe(log, cas, "alpha beta gamma")
    arrive(log, cas, b"alpha gamma", "x.txt", "source")
    folded = fold(log)

    first = recall(folded, contract.resolve, "alpha gamma")
    second = recall(folded, contract.resolve, "alpha gamma")
    assert [(i.hit.type, i.hit.seq, i.score, i.matched_terms) for i in first] == [
        (i.hit.type, i.hit.seq, i.score, i.matched_terms) for i in second
    ]


def test_recall_zero_token_query_returns_nothing(log, cas, contract):
    believe(log, cas, "alpha")
    folded = fold(log)
    assert recall(folded, contract.resolve, "日本語") == []
    assert recall(folded, contract.resolve, "--") == []
    assert recall_result(folded, contract.resolve, "日本語").stats.documents == 1


def test_recall_empty_corpus(log, contract):
    folded = fold(log)
    assert recall(folded, contract.resolve, "anything") == []


def test_recall_reports_the_corpus_it_ranked(log, cas, contract):
    believe(log, cas, "alpha beta")
    folded = fold(log)
    result = recall_result(folded, contract.resolve, "alpha")
    assert result.stats.documents == 1
    assert result.stats.corpus_bytes == len(b"alpha beta")
    assert result.analyzer_version == 1


def test_duplicate_bytes_in_two_pools_are_two_documents(log, cas, contract):
    text = "shared text"
    digest = cas.put(text.encode("utf-8"))
    assert isinstance(
        log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human"),
        Accept,
    )
    assert isinstance(
        log.append(
            {"type": "artifact-arrived", "payload": {"sha256": digest}}, "human"
        ),
        Accept,
    )
    folded = fold(log)
    hits = recall(folded, contract.resolve, "shared")
    assert {hit.hit.type for hit in hits} == {"belief", "artifact"}
    assert len({hit.hit.type for hit in hits}) == 2


# -------------------------------------------------------------------- the CLI


def test_cli_recall_text_and_json(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"Retrieval quality degrades with distance.")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(paper), "--uri", "papers/clm.txt"])
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "recall", "retrieval quality"]) == 0
    out = capsys.readouterr().out
    assert 'recall "retrieval quality" (1)' in out
    assert "artifact" in out

    assert main(["--root", root, "recall", "retrieval", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["method"] == "scan"
    assert payload["analyzer_version"] == 1
    assert payload["params"]["k1"] == K1
    assert payload["params"]["b"] == B
    assert payload["params"]["weights"] == WEIGHTS
    assert payload["corpus"]["documents"] == 1
    assert payload["corpus"]["bytes"] == len(b"Retrieval quality degrades with distance.")
    assert payload["results"][0]["matched_terms"] == ["retrieval"]
    assert isinstance(payload["results"][0]["score"], float)


def test_cli_recall_limit_and_filters(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    for text in ("alpha one", "alpha two", "alpha three"):
        assert main(["--root", root, "--author", "human", "believe", text]) == 0
    capsys.readouterr()

    assert main(["--root", root, "recall", "alpha", "--limit", "2", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["results"]) == 2

    assert main(["--root", root, "recall", "alpha", "--in", "artifact"]) == 0
    assert "no matches" in capsys.readouterr().out


def test_cli_recall_rejects_a_kind_for_non_artifacts(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "believe", "alpha"]) == 0
    capsys.readouterr()

    assert (
        main(["--root", root, "recall", "alpha", "--kind", "schema", "--in", "belief"])
        == 2
    )
    assert "artifact-only" in capsys.readouterr().err


def test_cli_recall_hints_at_search_for_tokenless_queries(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "recall", "日本語"]) == 0
    captured = capsys.readouterr()
    assert "no matches" in captured.out
    assert "search --phrase" in captured.err
