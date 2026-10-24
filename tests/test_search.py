"""Tests for bonsai.search — deterministic, model-free search over the fold."""

import json

import pytest

from bonsai.cli import main
from bonsai.projection.fold import fold
from bonsai.retrieval.search import TYPES, search
from bonsai.substrate.cas import CAS
from bonsai.substrate.log import Accept, Log


def arrive(log: Log, cas: CAS, data: bytes, uri: str | None = None, kind: str | None = None) -> str:
    digest = cas.put(data)
    payload: dict = {"sha256": digest}
    if uri:
        payload["source_uri"] = uri
    if kind:
        payload["kind"] = kind
    assert isinstance(log.append({"type": "artifact-arrived", "payload": payload}, "human"), Accept)
    return digest


def believe(log: Log, cas: CAS, text: str) -> str:
    digest = cas.put(text.encode("utf-8"))
    assert isinstance(log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human"), Accept)
    return digest


def topic(log: Log, topic_id: str, name: str | None = None) -> None:
    payload: dict = {"id": topic_id}
    if name:
        payload["name"] = name
    assert isinstance(log.append({"type": "topic-create", "payload": payload}, "human"), Accept)


def fact(log: Log, claim: str, kind: str, value, cites=None) -> None:
    payload: dict = {"claim": claim, "kind": kind, "value": value}
    if cites:
        payload["cites"] = cites
    assert isinstance(log.append({"type": "fact-added", "payload": payload}, "human"), Accept)


# ------------------------------------------------------------------- the scan


def test_matches_belief_prose(log, cas, contract):
    digest = believe(log, cas, "Mixing tasks hurts retrieval.")
    hits = search(fold(log), contract.resolve, "hurts")
    assert len(hits) == 1
    hit = hits[0]
    assert hit.type == "belief"
    assert hit.digest == digest
    assert hit.matched_field == "prose"
    assert hit.standing == "hypothesis"
    assert "hurts" in hit.snippet


def test_matches_artifact_prose(log, cas, contract):
    digest = arrive(log, cas, b"Contexts lose quality when tasks are unrelated.", "papers/clm.txt", "source")
    hits = search(fold(log), contract.resolve, "unrelated")
    assert len(hits) == 1
    assert hits[0].type == "artifact"
    assert hits[0].digest == digest
    assert hits[0].matched_field == "prose"
    assert hits[0].source_uri == "papers/clm.txt"
    assert hits[0].kind == "source"


def test_matches_artifact_source_uri(log, cas, contract):
    digest = arrive(log, cas, b"no matching text here", "papers/retrieval.txt", "source")
    hits = search(fold(log), contract.resolve, "retrieval")
    assert len(hits) == 1
    assert hits[0].digest == digest
    assert hits[0].matched_field == "source_uri"
    assert hits[0].snippet == "papers/retrieval.txt"


def test_matches_fact_claim(log, cas, contract):
    fact(log, "paper.count", "decision", "three")
    hits = search(fold(log), contract.resolve, "count")
    assert len(hits) == 1
    assert hits[0].type == "fact"
    assert hits[0].matched_field == "claim"
    assert hits[0].claim == "paper.count"


def test_matches_fact_value(log, cas, contract):
    fact(log, "paper.count", "decision", "three")
    hits = search(fold(log), contract.resolve, "three")
    assert len(hits) == 1
    assert hits[0].matched_field == "value"
    assert hits[0].value == "three"


def test_membership_facts_are_not_searched(log, cas, contract):
    topic(log, "retrieval")
    fact(log, '["retrieval", "abc"]', "membership", "abc")
    hits = search(fold(log), contract.resolve, "retrieval")
    # only the topic matches; the membership claim is organizational plumbing
    assert [hit.type for hit in hits] == ["topic"]


def test_track_facts_are_not_searched(log, cas, contract):
    fact(log, "notes_directory/tracked-note.md", "track", True)
    hits = search(fold(log), contract.resolve, "tracked-note")
    assert hits == []


def test_matches_topic_id_and_name(log, cas, contract):
    topic(log, "topic-mm", "Memory Model")
    by_id = search(fold(log), contract.resolve, "topic-mm")
    assert by_id[0].type == "topic"
    assert by_id[0].matched_field == "id"
    by_name = search(fold(log), contract.resolve, "memory")
    assert by_name[0].matched_field == "name"
    assert by_name[0].name == "Memory Model"


def test_case_insensitive_by_default(log, cas, contract):
    believe(log, cas, "Retrieval Quality")
    folded = fold(log)
    assert len(search(folded, contract.resolve, "RETRIEVAL")) == 1
    assert (
        len(
            search(
                folded,
                contract.resolve,
                "RETRIEVAL",
                match="phrase",
                case_sensitive=True,
            )
        )
        == 0
    )


def test_binary_artifact_does_not_crash(log, cas, contract):
    arrive(log, cas, b"\xff\xfe\x00\x01\x80\x81", "image.bin")
    hits = search(fold(log), contract.resolve, "binary")
    assert hits == []


def test_only_narrows_the_type(log, cas, contract):
    believe(log, cas, "alpha beta")
    arrive(log, cas, b"alpha beta", "x.txt")
    folded = fold(log)
    assert {hit.type for hit in search(folded, contract.resolve, "alpha")} == {"belief", "artifact"}
    assert [hit.type for hit in search(folded, contract.resolve, "alpha", only={"artifact"})] == ["artifact"]


def test_kind_narrows_artifacts_and_implies_artifact_only(log, cas, contract):
    schema = arrive(log, cas, b"shared guide", "guide.md", "schema")
    note = arrive(log, cas, b"shared note", "note.md", "note")
    unkinded = arrive(log, cas, b"shared raw", "raw.md")
    believe(log, cas, "shared belief")
    topic(log, "shared")

    folded = fold(log)
    hits = search(folded, contract.resolve, "shared", kinds={"schema"})
    assert [hit.digest for hit in hits] == [schema]
    assert hits[0].type == "artifact"
    assert hits[0].kind == "schema"

    # non-artifacts never match a kind filter; an unkinded artifact never does
    assert {hit.type for hit in hits} == {"artifact"}
    assert {hit.digest for hit in search(folded, contract.resolve, "shared", kinds={"note"})} == {note}
    assert unkinded not in {
        hit.digest
        for hit in search(folded, contract.resolve, "shared", kinds={"schema", "note"})
    }


def test_empty_and_unmatched_queries(log, cas, contract):
    believe(log, cas, "something")
    folded = fold(log)
    assert search(folded, contract.resolve, "") == []
    assert search(folded, contract.resolve, "nothing-here") == []


def test_snippet_is_a_window_around_the_match(log, cas, contract):
    text = "start " + ("filler " * 40) + "needle " + ("filler " * 40) + "end"
    believe(log, cas, text)
    hit = search(fold(log), contract.resolve, "needle")[0]
    assert "needle" in hit.snippet
    assert hit.snippet.startswith("...")
    assert hit.snippet.endswith("...")


def test_results_are_ordered_by_type_then_recency(log, cas, contract):
    believe(log, cas, "shared word")
    arrive(log, cas, b"shared word one", "first.txt")
    arrive(log, cas, b"shared word two", "second.txt")
    topic(log, "shared")
    hits = search(fold(log), contract.resolve, "shared")
    assert [hit.type for hit in hits] == ["belief", "artifact", "artifact", "topic"]
    # two artifacts: the later arrival (seq desc) comes first
    assert hits[1].source_uri == "second.txt"
    assert hits[2].source_uri == "first.txt"


def test_sensitivity_is_surfaced_not_filtered(log, cas, contract):
    digest = arrive(log, cas, b"sensitive material", "secret.txt")
    assert isinstance(
        log.append({"type": "sensitivity-mark", "payload": {"target": digest}}, "human"),
        Accept,
    )
    hits = search(fold(log), contract.resolve, "sensitive")
    assert len(hits) == 1
    assert hits[0].sensitivity == ""


def test_types_constant_covers_the_fold_pools():
    assert TYPES == ("belief", "artifact", "fact", "topic")


# ------------------------------------------------------- tokenized (terms) mode


def test_terms_match_across_word_order(log, cas, contract):
    believe(log, cas, "The quality of retrieval degrades with distance.")
    folded = fold(log)
    assert [hit.type for hit in search(folded, contract.resolve, "retrieval quality")] == [
        "belief"
    ]


def test_terms_are_required_by_default(log, cas, contract):
    believe(log, cas, "alpha only")
    believe(log, cas, "alpha and beta")
    folded = fold(log)
    hits = search(folded, contract.resolve, "alpha beta")
    assert len(hits) == 1
    assert "beta" in hits[0].snippet


def test_any_terms_switches_to_or(log, cas, contract):
    believe(log, cas, "alpha only")
    believe(log, cas, "beta only")
    folded = fold(log)
    assert len(search(folded, contract.resolve, "alpha beta")) == 0
    assert len(search(folded, contract.resolve, "alpha beta", any_terms=True)) == 2


def test_terms_match_across_fields(log, cas, contract):
    arrive(log, cas, b"quality of context", "papers/retrieval.txt", "source")
    folded = fold(log)
    hits = search(folded, contract.resolve, "retrieval quality")
    assert len(hits) == 1
    assert hits[0].matched_field == "prose"  # both fields matched; prose wins
    assert "quality" in hits[0].snippet


def test_phrase_mode_keeps_the_legacy_field_precedence(log, cas, contract):
    arrive(log, cas, b"retrieval prose", "papers/retrieval.txt", "source")
    folded = fold(log)
    phrase = search(folded, contract.resolve, "retrieval", match="phrase")
    terms = search(folded, contract.resolve, "retrieval")
    assert phrase[0].matched_field == "source_uri"
    assert terms[0].matched_field == "prose"


def test_tokenless_query_falls_back_to_phrase(log, cas, contract):
    believe(log, cas, "日本語のテキスト")
    folded = fold(log)
    hits = search(folded, contract.resolve, "日本語")
    assert len(hits) == 1
    assert hits[0].matched_field == "prose"

    believe(log, cas, "a -- b")
    folded = fold(log)
    assert len(search(folded, contract.resolve, "--")) == 1


def test_mode_flags_are_rejected_out_of_mode(log, cas, contract):
    folded = fold(log)
    with pytest.raises(ValueError, match="phrase-only"):
        search(folded, contract.resolve, "x", case_sensitive=True)
    with pytest.raises(ValueError, match="terms-only"):
        search(folded, contract.resolve, "x", match="phrase", any_terms=True)
    with pytest.raises(ValueError, match="unknown match mode"):
        search(folded, contract.resolve, "x", match="fuzzy")


def test_terms_snippet_highlights_a_real_token(log, cas, contract):
    believe(log, cas, "a catalog of things, and a cat")
    folded = fold(log)
    hit = search(folded, contract.resolve, "cat")[0]
    # "cat" is a token here; the window is around it, not around "catalog"
    assert "cat" in hit.snippet


def test_contract_exposes_search_and_recall(log, cas, contract):
    believe(log, cas, "alpha beta")
    hits = contract.search("alpha")
    assert [hit.type for hit in hits] == ["belief"]

    rated = contract.recall("alpha beta")
    assert [item.hit.digest for item in rated] == [hits[0].digest]
    assert rated[0].score > 0


# ------------------------------------------------------------------ the CLI


def test_cli_search_text_and_json(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"Retrieval quality degrades.")
    assert main(["--root", root, "--author", "human", "arrive", str(paper), "--uri", "papers/clm.txt"]) == 0
    assert main(["--root", root, "--author", "human", "believe", "Mixing tasks hurts retrieval."]) == 0
    capsys.readouterr()

    assert main(["--root", root, "search", "retrieval"]) == 0
    out = capsys.readouterr().out
    assert 'search "retrieval" (2)' in out
    assert "belief" in out and "artifact" in out

    assert main(["--root", root, "search", "retrieval", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["query"] == "retrieval"
    assert [row["type"] for row in payload["results"]] == ["belief", "artifact"]
    assert all(len(row["digest"]) == 64 for row in payload["results"])


def test_cli_search_flags(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "believe", "alpha beta"]) == 0
    assert main(["--root", root, "--author", "human", "believe", "alpha gamma"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "search", "alpha", "--limit", "1", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["results"]) == 1

    assert main(["--root", root, "search", "alpha", "--in", "topic"]) == 0
    assert "no matches" in capsys.readouterr().out

    assert main(["--root", root, "search", "ALPHA", "--match", "phrase", "--case-sensitive"]) == 0
    assert "no matches" in capsys.readouterr().out


def test_cli_search_kind_filter(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    guide = tmp_path / "guide.md"
    guide.write_text("retrieval guide")
    note = tmp_path / "note.md"
    note.write_text("retrieval note")
    assert main(["--root", root, "--author", "human", "arrive", str(guide), "--kind", "schema"]) == 0
    assert main(["--root", root, "--author", "human", "arrive", str(note), "--kind", "note"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "search", "retrieval", "--kind", "schema", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert [row["kind"] for row in payload["results"]] == ["schema"]

    assert main([
        "--root", root, "search", "retrieval",
        "--kind", "schema", "--kind", "note", "--json",
    ]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert {row["kind"] for row in payload["results"]} == {"schema", "note"}

    assert main([
        "--root", root, "search", "retrieval",
        "--kind", "schema", "--in", "artifact", "--json",
    ]) == 0
    assert json.loads(capsys.readouterr().out)["results"]

    assert main([
        "--root", root, "search", "retrieval",
        "--kind", "schema", "--in", "belief",
    ]) == 2
    assert "--kind is artifact-only" in capsys.readouterr().err


def test_cli_search_sensitivity_suffix(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "secret.txt"
    paper.write_bytes(b"classified note")
    assert main(["--root", root, "--author", "human", "arrive", str(paper), "--uri", "secret.txt"]) == 0
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    digest = next(iter(json.loads(capsys.readouterr().out)["artifacts"]))
    assert main(["--root", root, "--author", "human", "mark", digest, "--level", "high"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "search", "classified"]) == 0
    assert "(marked (high))" in capsys.readouterr().out
