"""Item resolution for link, rekind, and unlink (D71)."""

import json
from pathlib import Path

import pytest

from bonsai.cli import main
from bonsai.cli.common import CliError
from bonsai.cli.resolve import _resolve_item
from bonsai.contract import Contract
from bonsai.projection.fold import Artifact, Belief, Fold, membership_key
from bonsai.substrate.cas import CAS
from bonsai.substrate.events import ArtifactKind
from bonsai.substrate.identity import claim_id, sha256_hex
from bonsai.substrate.log import Accept, Log


def _store(tmp_path: Path) -> str:
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    return root


def _fold(root: str, capsys) -> dict:
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    return json.loads(capsys.readouterr().out)


def _arrive(
    root: str,
    path: Path,
    uri: str,
    kind: str = "note",
    *,
    no_supersede: bool = False,
) -> str:
    argv = [
        "--root",
        root,
        "--author",
        "human",
        "arrive",
        str(path),
        "--uri",
        uri,
        "--kind",
        kind,
    ]
    if no_supersede:
        argv.append("--no-supersede")
    assert main(argv) == 0
    return sha256_hex(path.read_bytes())


def _topic(root: str, topic_id: str, name: str) -> None:
    assert main([
        "--root",
        root,
        "--author",
        "human",
        "topic",
        topic_id,
        "--name",
        name,
    ]) == 0


def _members(root: str, topic_id: str, capsys) -> list[str]:
    return _fold(root, capsys)["membership"].get(topic_id, [])


def test_link_by_uri_files_the_head(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", "docs/doc.md"]) == 0
    assert _members(root, "t1", capsys) == [digest]


def test_link_by_unique_artifact_prefix(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", digest[:12]]) == 0
    assert _members(root, "t1", capsys) == [digest]


def test_link_by_belief_prefix(tmp_path, capsys):
    root = _store(tmp_path)
    _topic(root, "t1", "T1")
    prose = "A belief about retrieval."
    assert main(["--root", root, "--author", "human", "believe", prose]) == 0
    digest = sha256_hex(prose.encode())
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", digest[:12]]) == 0
    assert _members(root, "t1", capsys) == [digest]


def test_link_by_value_fact_claim_id(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("source text")
    digest = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    _topic(root, "t2", "T2")
    assert main([
        "--root", root, "--author", "human", "fact", "paper.count", "value", "42",
        "--cite", f"{digest}:0:6",
    ]) == 0
    cid = claim_id("paper.count")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", cid]) == 0
    assert main(["--root", root, "--author", "human", "link", "t2", cid[:12]]) == 0
    folded = _fold(root, capsys)
    assert folded["membership"]["t1"] == [cid]
    assert folded["membership"]["t2"] == [cid]


def test_link_by_full_digest(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", digest]) == 0
    assert _members(root, "t1", capsys) == [digest]


def test_link_refuses_a_withdrawn_full_digest(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    assert main([
        "--root", root, "--author", "human", "withdraw", digest, "--reason", "false",
    ]) == 0
    capsys.readouterr()
    before = _fold(root, capsys)["seq"]

    code = main(["--root", root, "--author", "human", "link", "t1", digest])
    err = capsys.readouterr().err
    assert code == 2
    assert "unresolved item" in err
    assert _fold(root, capsys)["seq"] == before


def test_link_refuses_an_unknown_uri(tmp_path, capsys):
    root = _store(tmp_path)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    code = main(["--root", root, "--author", "human", "link", "t1", "docs/missing.md"])
    err = capsys.readouterr().err
    assert code == 2
    assert "unresolved item" in err


def test_ambiguous_prefix_is_refused():
    artifact_digest = "abcd" + "0" * 60
    belief_digest = "abcd" + "1" * 60
    folded = Fold(
        seq=1,
        topics={},
        membership={},
        artifacts={
            artifact_digest: Artifact(
                digest=artifact_digest,
                size=1,
                mime=None,
                source_uri="docs/a.md",
                kind=ArtifactKind.NOTE,
                author="human",
                seq=1,
            )
        },
        beliefs={
            belief_digest: Belief(
                digest=belief_digest,
                author="human",
                seq=2,
                standing="hypothesis",
            )
        },
        links=[],
        facts={},
        names={},
        sensitivity={},
        misc=[],
    )

    with pytest.raises(CliError) as excinfo:
        _resolve_item(folded, "abcd")
    message = str(excinfo.value)
    assert "2 live item digests" in message
    assert artifact_digest in message
    assert belief_digest in message


def test_link_refuses_an_ambiguous_bare_filename(tmp_path, capsys):
    root = _store(tmp_path)
    first = tmp_path / "a" / "doc.md"
    first.parent.mkdir()
    first.write_text("aaa")
    second = tmp_path / "b" / "doc.md"
    second.parent.mkdir()
    second.write_text("bbb")
    _arrive(root, first, "docs/a/doc.md")
    _arrive(root, second, "docs/b/doc.md")
    _topic(root, "t1", "T1")
    capsys.readouterr()

    code = main(["--root", root, "--author", "human", "link", "t1", "doc.md"])
    err = capsys.readouterr().err
    assert code == 2
    assert "2 source uris match" in err
    assert "docs/a/doc.md" in err
    assert "docs/b/doc.md" in err


def test_link_by_uri_files_the_current_head(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    first = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    doc.write_text("second")
    second = _arrive(root, doc, "docs/doc.md")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", "docs/doc.md"]) == 0
    folded = _fold(root, capsys)
    assert folded["membership"]["t1"] == [second]
    assert folded["artifacts"][first]["current"] is False
    assert folded["artifacts"][second]["current"] is True


def test_link_by_full_digest_of_a_non_current_version(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    first = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    doc.write_text("second")
    _arrive(root, doc, "docs/doc.md")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", first]) == 0
    assert _members(root, "t1", capsys) == [first]


def test_rekind_by_uri_keeps_identity(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "docs/doc.md", kind="note")
    capsys.readouterr()

    assert main([
        "--root", root, "--author", "human", "rekind", "docs/doc.md", "decision",
    ]) == 0
    folded = _fold(root, capsys)
    assert list(folded["artifacts"]) == [digest]
    assert folded["artifacts"][digest]["kind"] == "decision"


def test_rekind_by_uri_targets_the_head(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    first = _arrive(root, doc, "docs/doc.md", kind="note")
    doc.write_text("second")
    second = _arrive(root, doc, "docs/doc.md", kind="note")
    capsys.readouterr()

    assert main([
        "--root", root, "--author", "human", "rekind", "docs/doc.md", "source",
    ]) == 0
    folded = _fold(root, capsys)
    assert folded["artifacts"][second]["kind"] == "source"
    assert folded["artifacts"][first]["kind"] == "note"


def test_rekind_refuses_a_belief(tmp_path, capsys):
    root = _store(tmp_path)
    prose = "A belief."
    assert main(["--root", root, "--author", "human", "believe", prose]) == 0
    digest = sha256_hex(prose.encode())
    capsys.readouterr()

    code = main(["--root", root, "--author", "human", "rekind", digest, "note"])
    err = capsys.readouterr().err
    assert code == 2
    assert "artifact" in err


def test_uppercase_digest_and_uri(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "notes/Human Readable/README.md")
    _topic(root, "t1", "T1")
    _topic(root, "t2", "T2")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", digest.upper()]) == 0
    assert main([
        "--root", root, "--author", "human", "link", "t2",
        "notes/Human Readable/README.md",
    ]) == 0
    folded = _fold(root, capsys)
    assert folded["membership"]["t1"] == [digest]
    assert folded["membership"]["t2"] == [digest]


def test_short_hex_reference_is_not_a_prefix(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", digest[:3]]) == 2


def test_unlink_by_uri_removes_the_document_filing(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    capsys.readouterr()
    assert main(["--root", root, "--author", "human", "link", "t1", "docs/doc.md"]) == 0
    doc.write_text("second")
    _arrive(root, doc, "docs/doc.md")
    capsys.readouterr()

    assert main([
        "--root", root, "--author", "human", "unlink", "t1", "docs/doc.md",
        "--reason", "replaced",
    ]) == 0
    assert _members(root, "t1", capsys) == []


def test_unlink_by_digest_stays_version_scoped(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    first = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    doc.write_text("second")
    second = _arrive(root, doc, "docs/doc.md")
    capsys.readouterr()
    assert main(["--root", root, "--author", "human", "link", "t1", "docs/doc.md"]) == 0
    capsys.readouterr()

    code = main([
        "--root", root, "--author", "human", "unlink", "t1", first,
        "--reason", "false",
    ])
    assert code == 2
    assert main([
        "--root", root, "--author", "human", "unlink", "t1", second,
        "--reason", "replaced",
    ]) == 0
    assert _members(root, "t1", capsys) == []


def test_unlink_reaches_a_pre_d71_literal_uri_filing(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    contract = Contract(cas, log)
    result = contract.append(
        {
            "type": "fact-added",
            "payload": {
                "claim": membership_key("t1", "docs/doc.md"),
                "kind": "membership",
                "value": "docs/doc.md",
            },
        },
        "human",
    )
    assert isinstance(result, Accept)
    log.close()
    capsys.readouterr()

    assert main([
        "--root", root, "--author", "human", "unlink", "t1", "docs/doc.md",
        "--reason", "false",
    ]) == 0
    assert _members(root, "t1", capsys) == []


def test_unlink_reaches_a_withdrawn_digest_filing(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    digest = _arrive(root, doc, "docs/doc.md")
    _topic(root, "t1", "T1")
    capsys.readouterr()
    assert main(["--root", root, "--author", "human", "link", "t1", digest]) == 0
    assert main([
        "--root", root, "--author", "human", "withdraw", digest, "--reason", "false",
    ]) == 0
    capsys.readouterr()

    assert main([
        "--root", root, "--author", "human", "unlink", "t1", digest,
        "--reason", "false",
    ]) == 0
    assert _members(root, "t1", capsys) == []


def test_closed_cycle_uri_resolves_to_the_latest_arrival(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("A")
    first = _arrive(root, doc, "docs/doc.md")
    doc.write_text("B")
    _arrive(root, doc, "docs/doc.md")
    doc.write_text("A")
    assert _arrive(root, doc, "docs/doc.md") == first
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "link", "t1", "docs/doc.md"]) == 0
    assert _members(root, "t1", capsys) == [first]


def test_multiple_current_heads_refuse_a_uri(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    _arrive(root, doc, "docs/doc.md")
    doc.write_text("second")
    _arrive(root, doc, "docs/doc.md", no_supersede=True)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    code = main(["--root", root, "--author", "human", "link", "t1", "docs/doc.md"])
    err = capsys.readouterr().err
    assert code == 2
    assert "2 current heads" in err
    assert "pass a digest" in err
