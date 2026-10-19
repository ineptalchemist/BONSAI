"""Tests for the bonsai command-line interface."""

import json

import pytest

from bonsai.cli import main


def _events_from_log(out: str) -> list[tuple[int, str, str]]:
    """Parse `bonsai log --full` rows into (seq, type, hash)."""
    rows = []
    for line in out.splitlines():
        parts = line.split()
        if len(parts) >= 4 and parts[0].isdigit():
            rows.append((int(parts[0]), parts[1], parts[3]))
    return rows


def test_cli_full_flow(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"Retrieval quality degrades when contexts mix unrelated tasks.")
    capsys.readouterr()

    assert main(["--root", root, "put", str(paper)]) == 0
    assert len(capsys.readouterr().out.strip()) == 64

    assert main(["--root", root, "--author", "human", "arrive", str(paper)]) == 0
    assert main(["--root", root, "--author", "human", "believe", "Mixing tasks hurts retrieval."]) == 0
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    belief = next(iter(folded["beliefs"]))
    artifact = next(iter(folded["artifacts"]))

    assert main(["--root", root, "--author", "human", "link", belief, artifact]) == 0
    assert main(["--root", root, "fold"]) == 0
    out = capsys.readouterr().out
    assert "substantiated" in out
    assert "links (1)" in out
    assert "[artifact]" in out

    assert main(["--root", root, "log", "--tail", "10"]) == 0
    out = capsys.readouterr().out
    assert "artifact-arrived" in out
    assert "rejected-claim" not in out

    assert main(["--root", root, "verify"]) == 0
    assert "chain ok" in capsys.readouterr().out


def test_cli_agent_write_is_rejected_and_recorded(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0

    code = main(["--root", root, "--author", "agent", "believe", "an agent proposal"])
    err = capsys.readouterr().err
    assert code == 1  # a refused write is a normal outcome, not a usage error
    assert "approval-required" in err

    assert main(["--root", root, "log"]) == 0
    assert "rejected-claim" in capsys.readouterr().out


def test_cli_fact_file_and_topic(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"0123456789")
    assert main(["--root", root, "--author", "human", "arrive", str(paper)]) == 0
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    artifact = next(iter(json.loads(capsys.readouterr().out)["artifacts"]))

    assert main(["--root", root, "--author", "human", "topic", "t1", "--name", "One"]) == 0
    assert main(["--root", root, "--author", "human", "file", "t1", artifact]) == 0
    assert (
        main(
            ["--root", root, "--author", "human", "fact", "deploy.hash", "value", "abc",
             "--cite", f"{artifact}:0:5"]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    assert folded["membership"] == {"t1": [artifact]}
    assert any(record["kind"] == "value" for record in folded["facts"])

    # a value fact with no cite is refused by the gate
    code = main(["--root", root, "--author", "human", "fact", "deploy.hash", "value", "zzz"])
    assert code == 1
    assert "fact-value-requires-cites" in capsys.readouterr().err


def test_cli_sync_and_history(tmp_path, capsys):
    root = str(tmp_path / "store")
    vault = tmp_path / "vault"
    (vault / "sub").mkdir(parents=True)
    (vault / "a.md").write_text("first version")
    (vault / "sub" / "b.md").write_text("b content")
    (vault / ".hidden.md").write_text("hidden")
    (vault / "skip.txt").write_text("not markdown")

    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    out = capsys.readouterr().out
    assert "2 new" in out
    assert "vault/a.md" in out and "vault/sub/b.md" in out
    assert ".hidden.md" not in out
    assert "skip.txt" not in out

    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    assert "nothing to commit" in capsys.readouterr().out

    (vault / "a.md").write_text("second version")
    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    assert "1 changed" in capsys.readouterr().out

    assert main(["--root", root, "history", "vault/a.md", "--full"]) == 0
    out = capsys.readouterr().out
    assert "2 versions" in out
    digests = [
        line.split()[-1] for line in out.splitlines() if line.strip().startswith("seq")
    ]
    latest_digest, old_digest = digests[0], digests[1]

    # a bare filename resolves when unique
    assert main(["--root", root, "history", "a.md"]) == 0
    assert "2 versions" in capsys.readouterr().out

    restored = tmp_path / "restored.md"
    assert main(["--root", root, "show", old_digest, "--out", str(restored)]) == 0
    assert restored.read_text() == "first version"
    capsys.readouterr()

    assert main(["--root", root, "diff", old_digest, latest_digest]) == 0
    out = capsys.readouterr().out
    assert "-first version" in out
    assert "+second version" in out


def test_cli_sync_dry_run_and_exclude(tmp_path, capsys):
    root = str(tmp_path / "store")
    vault = tmp_path / "vault"
    (vault / "sub").mkdir(parents=True)
    (vault / "a.md").write_text("alpha")
    (vault / "sub" / "b.md").write_text("beta")

    assert (
        main(["--root", root, "sync", str(vault), "--dry-run", "--exclude", "sub/*"]) == 0
    )
    out = capsys.readouterr().out
    assert "dry run" in out
    assert "a.md" in out
    assert "b.md" not in out

    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["seq"] == 0  # nothing was committed


def test_cli_verify_reports_broken_content(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"original bytes")
    assert main(["--root", root, "--author", "human", "arrive", str(paper)]) == 0
    capsys.readouterr()

    assert main(["--root", root, "verify"]) == 0
    out = capsys.readouterr().out
    assert "chain ok" in out and "content ok" in out

    blob = next(p for p in (tmp_path / "store" / "cas").rglob("*") if p.is_file())
    raw = bytearray(blob.read_bytes())
    raw[0] ^= 0xFF
    blob.write_bytes(bytes(raw))

    assert main(["--root", root, "verify"]) == 1
    out = capsys.readouterr().out
    assert "chain ok" in out and "CONTENT BROKEN" in out


def test_cli_withdraw_by_digest_and_by_event_hash(tmp_path, capsys):
    root = str(tmp_path / "store")
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"to be revoked")
    assert main(["--root", root, "put", str(paper)]) == 0
    digest = capsys.readouterr().out.strip()
    assert main(["--root", root, "--author", "human", "arrive", str(paper)]) == 0
    capsys.readouterr()

    # by digest: resolved to the arrival event
    assert main(["--root", root, "--author", "human", "withdraw", digest, "--reason", "false", "--text", "wrong file"]) == 0
    assert "accepted" in capsys.readouterr().out
    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["artifacts"] == {}

    # a second attempt has no live event to resolve — a usage error, not a refusal
    assert main(["--root", root, "--author", "human", "withdraw", digest, "--reason", "false"]) == 2
    assert "no event or live artifact/belief" in capsys.readouterr().err


def test_cli_withdraw_by_event_hash_refuses_un_withdraw(tmp_path, capsys):
    root = str(tmp_path / "store")
    paper = tmp_path / "p.txt"
    paper.write_bytes(b"revocable")
    assert main(["--root", root, "--author", "human", "arrive", str(paper)]) == 0

    assert main(["--root", root, "log", "--full"]) == 0
    arrival = _events_from_log(capsys.readouterr().out)[0]
    assert arrival[1] == "artifact-arrived"

    assert main(["--root", root, "--author", "human", "withdraw", arrival[2], "--reason", "false"]) == 0
    assert "accepted" in capsys.readouterr().out

    assert main(["--root", root, "log", "--full"]) == 0
    withdraw = _events_from_log(capsys.readouterr().out)[1]
    assert withdraw[1] == "withdraw"

    # D19: the gate refuses a withdraw of a withdraw, and records the refusal
    assert main(["--root", root, "--author", "human", "withdraw", withdraw[2], "--reason", "false"]) == 1
    assert "withdraw-target-invalid" in capsys.readouterr().err


def test_cli_withdraw_unknown_target(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "withdraw", "deadbeef", "--reason", "false"]) == 2
    assert "no event or live artifact/belief" in capsys.readouterr().err


def test_cli_sync_rearrives_a_withdrawn_file(tmp_path, capsys):
    root = str(tmp_path / "store")
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("recover me")

    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    assert "1 new" in capsys.readouterr().out

    assert main(["--root", root, "fold", "--json"]) == 0
    digest = next(iter(json.loads(capsys.readouterr().out)["artifacts"]))

    # revoke the arrival, then re-sync the unchanged bytes
    assert main(["--root", root, "--author", "human", "withdraw", digest, "--reason", "false"]) == 0
    assert "accepted" in capsys.readouterr().out
    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["artifacts"] == {}

    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    assert "1 new" in capsys.readouterr().out
    assert main(["--root", root, "fold", "--json"]) == 0
    assert digest in json.loads(capsys.readouterr().out)["artifacts"]


def test_cli_fact_refuses_non_finite_value(tmp_path, capsys):
    root = str(tmp_path / "store")
    for bad in ("NaN", "Infinity", "1e999"):
        assert main(["--root", root, "--author", "human", "fact", "k", "decision", bad]) == 2
        assert "not a finite JSON number" in capsys.readouterr().err

    # the earlier catch means no event was authored at all
    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["seq"] == 0

    # lowercase stays a plain string (the escape hatch for the literal text)
    assert main(["--root", root, "--author", "human", "fact", "k", "decision", "nan"]) == 0
    assert "accepted" in capsys.readouterr().out


def test_cli_exit_codes_are_distinct(tmp_path, capsys, monkeypatch):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    capsys.readouterr()

    # a usage error — an unresolvable reference — is 2, not a refusal
    assert main(["--root", root, "show", "not-a-digest"]) == 2
    assert "error:" in capsys.readouterr().err

    # argparse's own usage error is also 2
    with pytest.raises(SystemExit) as exit_info:
        main(["--root", root, "arrive"])  # missing the required file argument
    assert exit_info.value.code == 2

    # an unexpected failure is 70, never confusable with a refusal
    from bonsai import cli

    def _boom(_args):
        raise RuntimeError("boom")

    monkeypatch.setattr(cli, "_cmd_verify", _boom)
    assert cli.main(["--root", root, "verify"]) == 70
    err = capsys.readouterr().err
    assert "internal error" in err


def test_cli_write_requires_an_author(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    capsys.readouterr()

    # a write with no --author is a usage error, not a refusal
    assert main(["--root", root, "believe", "a claim"]) == 2
    assert "--author" in capsys.readouterr().err

    # nothing was authored
    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["seq"] == 0

    # reads need no author
    assert main(["--root", root, "fold"]) == 0
    assert main(["--root", root, "verify"]) == 0

    # a dry-run sync writes nothing, so it needs no author either
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("x")
    assert main(["--root", root, "sync", str(vault), "--dry-run"]) == 0


def test_cli_show_out_is_owner_only_and_refuses_symlinks(tmp_path, capsys):
    import stat as stat_module

    root = str(tmp_path / "store")
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"sensitive bytes")
    assert main(["--root", root, "put", str(paper)]) == 0
    digest = capsys.readouterr().out.strip()

    # a fresh restore is owner-only, not world-readable
    target = tmp_path / "restored.bin"
    assert main(["--root", root, "show", digest, "--out", str(target)]) == 0
    assert target.read_bytes() == b"sensitive bytes"
    assert stat_module.S_IMODE(target.stat().st_mode) == 0o600

    # a pre-existing wider destination is tightened
    target.chmod(0o644)
    assert main(["--root", root, "show", digest, "--out", str(target)]) == 0
    assert stat_module.S_IMODE(target.stat().st_mode) == 0o600

    # a symlinked destination is refused, and the link's target is untouched
    elsewhere = tmp_path / "elsewhere.txt"
    elsewhere.write_bytes(b"do not overwrite")
    link = tmp_path / "link.bin"
    link.symlink_to(elsewhere)
    assert main(["--root", root, "show", digest, "--out", str(link)]) == 2
    assert "symlink" in capsys.readouterr().err
    assert elsewhere.read_bytes() == b"do not overwrite"


def test_cli_sync_does_not_follow_symlinked_dirs(tmp_path, capsys):
    root = str(tmp_path / "store")
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "real.md").write_text("real")
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "secret.md").write_text("must not be ingested")
    (vault / "link").symlink_to(outside, target_is_directory=True)
    (vault / "loop").symlink_to(vault, target_is_directory=True)  # must not recurse

    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    out = capsys.readouterr().out
    assert "1 new" in out
    assert "real.md" in out
    assert "secret.md" not in out

    assert main(["--root", root, "fold", "--json"]) == 0
    artifacts = json.loads(capsys.readouterr().out)["artifacts"]
    assert len(artifacts) == 1
    assert next(iter(artifacts.values()))["source_uri"].endswith("real.md")


def test_cli_mark(tmp_path, capsys):
    root = str(tmp_path / "store")
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"sensitive source")
    assert main(["--root", root, "put", str(paper)]) == 0
    digest = capsys.readouterr().out.strip()
    assert main(["--root", root, "--author", "human", "arrive", str(paper)]) == 0
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "mark", digest, "--level", "high"]) == 0
    assert "accepted" in capsys.readouterr().out

    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["sensitivity"] == {digest: "high"}
    assert main(["--root", root, "fold"]) == 0
    assert "sensitivity" in capsys.readouterr().out

    # an agent may not mark; the refusal is recorded
    assert main(["--root", root, "--author", "agent", "mark", digest]) == 1
    assert "forbidden" in capsys.readouterr().err

    # a write needs an author, and the target must be a digest
    assert main(["--root", root, "mark", digest]) == 2
    assert "--author" in capsys.readouterr().err
    assert main(["--root", root, "--author", "human", "mark", "not-a-digest"]) == 1
    assert "invalid-payload" in capsys.readouterr().err


def test_cli_believe_supersedes_marks_lineage(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "--author", "human", "believe", "the first position"]) == 0
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    old = next(iter(json.loads(capsys.readouterr().out)["beliefs"]))

    assert (
        main(["--root", root, "--author", "human", "believe", "the revised position",
              "--supersedes", old])
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    beliefs = json.loads(capsys.readouterr().out)["beliefs"]
    assert len(beliefs) == 2
    newer = next(digest for digest in beliefs if digest != old)
    assert beliefs[old]["current"] is False
    assert beliefs[newer]["supersedes"] == old
    assert beliefs[newer]["current"] is True

    assert main(["--root", root, "fold"]) == 0
    out = capsys.readouterr().out
    assert "[current]" in out
    assert f"[superseded by {newer[:12]}]" in out


def test_cli_show_writes_exact_bytes(tmp_path, capsysbinary):
    root = str(tmp_path / "store")
    paper = tmp_path / "paper.bin"
    paper.write_bytes(b"\x00\x01binary payload")
    assert main(["--root", root, "put", str(paper)]) == 0
    digest = capsysbinary.readouterr().out.decode().strip()

    assert main(["--root", root, "show", digest]) == 0
    assert capsysbinary.readouterr().out == b"\x00\x01binary payload"


def test_cli_sync_kind(tmp_path, capsys):
    root = str(tmp_path / "store")
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("note content")

    assert main(["--root", root, "--author", "human", "sync", str(vault), "--kind", "note"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    artifact = next(iter(folded["artifacts"].values()))
    assert artifact["kind"] == "note"

    assert main(["--root", root, "fold"]) == 0
    assert "[note]" in capsys.readouterr().out
