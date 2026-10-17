"""Tests for the bonsai command-line interface."""

import json

from bonsai.cli import main


def test_cli_full_flow(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"Retrieval quality degrades when contexts mix unrelated tasks.")
    capsys.readouterr()

    assert main(["--root", root, "put", str(paper)]) == 0
    assert len(capsys.readouterr().out.strip()) == 64

    assert main(["--root", root, "arrive", str(paper)]) == 0
    assert main(["--root", root, "believe", "Mixing tasks hurts retrieval."]) == 0
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    belief = next(iter(folded["beliefs"]))
    evidence = next(iter(folded["evidence"]))

    assert main(["--root", root, "link", belief, evidence]) == 0
    assert main(["--root", root, "fold"]) == 0
    assert "substantiated" in capsys.readouterr().out

    assert main(["--root", root, "log", "--tail", "10"]) == 0
    out = capsys.readouterr().out
    assert "evidence-arrived" in out
    assert "rejected-claim" not in out

    assert main(["--root", root, "verify"]) == 0
    assert "chain ok" in capsys.readouterr().out


def test_cli_agent_write_is_rejected_and_recorded(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0

    code = main(["--root", root, "--author", "agent", "believe", "an agent proposal"])
    out = capsys.readouterr().out
    assert code == 1
    assert "approval-required" in out

    assert main(["--root", root, "log"]) == 0
    assert "rejected-claim" in capsys.readouterr().out


def test_cli_fact_file_and_topic(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"0123456789")
    assert main(["--root", root, "arrive", str(paper)]) == 0
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    evidence = next(iter(json.loads(capsys.readouterr().out)["evidence"]))

    assert main(["--root", root, "topic", "t1", "--name", "One"]) == 0
    assert main(["--root", root, "file", "t1", evidence]) == 0
    assert (
        main(["--root", root, "fact", "deploy.hash", "value", "abc", "--cite", f"{evidence}:0:5"])
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    assert folded["membership"] == {"t1": [evidence]}
    assert any(record["kind"] == "value" for record in folded["facts"])

    # a value fact with no cite is refused by the gate
    code = main(["--root", root, "fact", "deploy.hash", "value", "zzz"])
    assert code == 1
    assert "fact-value-requires-cites" in capsys.readouterr().out
