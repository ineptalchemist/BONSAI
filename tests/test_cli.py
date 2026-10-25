"""Tests for the bonsai command-line interface."""

import json
import shlex
from pathlib import Path

import pytest

from bonsai.cli import main
from bonsai.substrate.cas import CAS
from bonsai.substrate.identity import claim_id, sha256_hex
from bonsai.substrate.log import Accept, Log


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

    assert main(["--root", root, "--author", "human", "cite", belief, artifact]) == 0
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
    assert main(["--root", root, "--author", "human", "link", "t1", artifact]) == 0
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


def test_cli_fact_choice_requires_a_reason(tmp_path, capsys):
    root = str(tmp_path / "store")
    # a choice without --reason is refused by the gate (exit 1: recorded refusal)
    assert main([
        "--root", root, "--author", "human", "fact", "boot", "choice", "systemd-boot",
    ]) == 1
    assert "reason" in capsys.readouterr().err.lower()

    # with a reason it lands, and `view` shows it
    assert main([
        "--root", root, "--author", "human", "fact", "boot", "choice",
        "systemd-boot", "--reason", "simpler for UEFI-only",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "view", "boot", "--fact-kind", "choice"]) == 0
    out = capsys.readouterr().out
    assert "value: 'systemd-boot'" in out
    assert "reason: 'simpler for UEFI-only'" in out


def test_cli_choice_history_keeps_each_reason(tmp_path, capsys):
    root = str(tmp_path / "store")
    for value, reason in (
        ("systemd-boot", "UEFI-only, no config regen"),
        ("grub", "needed legacy MBR support after all"),
    ):
        assert main([
            "--root", root, "--author", "human", "fact", "boot.loader",
            "choice", value, "--reason", reason,
        ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "view", "boot.loader", "--fact-kind", "choice"]) == 0
    out = capsys.readouterr().out
    assert "history (2)" in out
    # the reversal trail keeps the "why" of every step, not just the value
    assert "'UEFI-only, no config regen'" in out
    assert "'needed legacy MBR support after all'" in out

    assert main([
        "--root", root, "view", "boot.loader", "--fact-kind", "choice", "--json",
    ]) == 0
    history = json.loads(capsys.readouterr().out)["history"]
    assert [row["reasonText"] for row in history] == [
        "UEFI-only, no config regen",
        "needed legacy MBR support after all",
    ]


def test_cli_forks_refuses_an_ambiguous_root(tmp_path, capsys):
    root = str(tmp_path / "store")
    for topic_id in ("t0", "t1"):
        assert main([
            "--root", root, "--author", "human", "topic", topic_id, "--name", "forks",
        ]) == 0
    capsys.readouterr()

    # refused as an unresolvable reference: stderr and exit 2, and `--json`
    # never emits prose on stdout
    assert main(["--root", root, "forks", "--json"]) == 2
    captured = capsys.readouterr()
    assert captured.out == ""
    assert "named `forks`" in captured.err


def test_cli_forks_derives_open_and_closed(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "--author", "human", "topic", "t0", "--name", "forks"]) == 0
    assert main(["--root", root, "--author", "human", "topic", "T2", "--name", "slot layer"]) == 0
    assert main(["--root", root, "--author", "human", "subtopic", "t0", "T2"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "forks"]) == 0
    assert "1 open, 0 closed" in capsys.readouterr().out

    doc = tmp_path / "decision.md"
    doc.write_text("# decision\n\nWe chose topics.\n", encoding="utf-8")
    assert main([
        "--root", root, "--author", "human", "arrive", str(doc), "--kind", "decision",
    ]) == 0
    assert main(["--root", root, "--author", "human", "link", "T2", str(doc)]) == 0
    capsys.readouterr()

    assert main(["--root", root, "forks", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["forks"][0]["closed"] is True
    assert payload["forks"][0]["decisions"][0]["author"] == "human"


def test_cli_fact_refuses_non_finite_value(tmp_path, capsys):
    root = str(tmp_path / "store")
    for bad in ("NaN", "Infinity", "1e999"):
        assert main(["--root", root, "--author", "human", "fact", "k", "name", bad]) == 2
        assert "not a finite JSON number" in capsys.readouterr().err

    # the earlier catch means no event was authored at all
    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["seq"] == 0

    # lowercase stays a plain string (the escape hatch for the literal text)
    assert main(["--root", root, "--author", "human", "fact", "k", "name", "nan"]) == 0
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
    # dispatch resolves handlers from cli's namespace; pin that assumption so
    # patching read's real function cannot silently hollow this test out
    assert cli._parser().parse_args(["verify"]).handler is _boom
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


def test_cli_arrive_schema_kind(tmp_path, capsys):
    root = str(tmp_path / "store")
    guide = tmp_path / "guide.md"
    guide.write_text("# Store guide\n")

    assert main([
        "--root", root, "--author", "human", "arrive", str(guide), "--kind", "schema",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    artifact = next(iter(folded["artifacts"].values()))
    assert artifact["kind"] == "schema"

    assert main(["--root", root, "fold"]) == 0
    assert "[schema]" in capsys.readouterr().out


# --------------------------------------------------------------- navigation

def _seed_navigation_store(tmp_path, capsys):
    """A small store: a topic DAG, linked items, links, and a citable value fact."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    work = tmp_path / "work"
    work.mkdir()
    paper = work / "paper.txt"
    paper.write_bytes(b"Retrieval quality degrades when contexts mix unrelated tasks.")
    artifact = sha256_hex(paper.read_bytes())
    supportive = sha256_hex(b"Mixing tasks hurts retrieval.")
    contrary = sha256_hex(b"Context mixing has no effect.")

    assert main([
        "--root", root, "--author", "human", "arrive", str(paper),
        "--uri", "papers/clm.txt", "--kind", "source",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "believe",
        "Mixing tasks hurts retrieval.",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "believe",
        "Context mixing has no effect.",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "cite", supportive, artifact,
        "--offset", "0", "--length", "26",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "cite", contrary, artifact,
        "--offset", "0", "--length", "26", "--relation", "contradicts",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "retrieval",
        "--name", "Retrieval",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "memory", "--name", "Memory",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "fact", "Retrieval", "name", "retrieval",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "fact", "paper.count", "value", "42",
        "--cite", f"{artifact}:0:9",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "link", "retrieval", artifact,
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "link", "retrieval", supportive,
    ]) == 0

    # Edges have no CLI verb yet (a write-side gap); append one directly.
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    created = log.append(
        {
            "type": "edge",
            "payload": {
                "from": "retrieval", "to": "memory", "relation": "subtopic"
            },
        },
        "human",
    )
    assert isinstance(created, Accept)
    log.close()
    capsys.readouterr()
    return root, artifact, supportive, contrary


def test_cli_topics_lists_names_counts_and_parents(tmp_path, capsys):
    root, *_ = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "topics"]) == 0
    out = capsys.readouterr().out
    assert "topics (2)" in out
    assert 'retrieval "Retrieval"' in out
    assert 'memory "Memory"' in out
    assert "subtopics" in out
    assert "parents: retrieval" in out
    assert "misc: 2 unlinked items" in out

    assert main(["--root", root, "topics", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    rows = {row["id"]: row for row in payload["topics"]}
    assert set(rows) == {"retrieval", "memory"}
    assert rows["retrieval"]["subtopics"] == ["memory"]
    assert rows["memory"]["parents"] == ["retrieval"]
    assert rows["retrieval"]["items"] == 2
    assert len(payload["misc"]) == 2


def test_cli_view_topic_by_name_id_and_case(tmp_path, capsys):
    root, artifact, supportive, _ = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "view", "Retrieval"]) == 0
    out = capsys.readouterr().out
    assert 'topic retrieval  "Retrieval"' in out
    assert "subtopics: memory" in out
    assert "artifacts (1)" in out
    assert "[source]" in out and "papers/clm.txt" in out
    assert "beliefs (1)" in out and "substantiated" in out

    assert main(["--root", root, "view", "RETRIEVAL"]) == 0  # case-insensitive
    assert "topic retrieval" in capsys.readouterr().out

    assert main(["--root", root, "view", "memory"]) == 0
    out = capsys.readouterr().out
    assert "parents: retrieval" in out
    assert "(no linked items)" in out

    assert main(["--root", root, "view", "retrieval", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["id"] == "retrieval"
    assert payload["subtopics"] == ["memory"]
    assert payload["artifacts"][0]["digest"] == artifact
    assert payload["beliefs"][0]["digest"] == supportive


def test_cli_view_belief_shows_prose_links_and_span(tmp_path, capsys):
    root, artifact, supportive, contrary = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "view", supportive[:12]]) == 0
    out = capsys.readouterr().out
    assert "standing: substantiated" in out
    assert "current: yes" in out
    assert "Mixing tasks hurts retrieval." in out
    assert "linked in: retrieval" in out
    assert f"-> {artifact[:12]}" in out
    assert "[source]" in out
    assert "Retrieval quality degrades" in out

    assert main(["--root", root, "view", contrary[:12]]) == 0
    out = capsys.readouterr().out
    assert "standing: unsubstantiated" in out
    assert "contradicts" in out

    assert main(["--root", root, "view", supportive[:12], "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["prose"] == "Mixing tasks hurts retrieval."
    assert payload["standing"] == "substantiated"
    assert payload["links"][0]["target"]["hash"] == artifact
    assert payload["links"][0]["excerpt"].startswith("Retrieval quality")

    # a claim-vs-claim contradiction lands as an incoming link on the target
    assert main([
        "--root", root, "--author", "human", "cite", supportive, contrary,
        "--offset", "0", "--length", "9", "--relation", "contradicts",
    ]) == 0
    capsys.readouterr()
    assert main(["--root", root, "view", contrary[:12]]) == 0
    out = capsys.readouterr().out
    assert "links in (1)" in out and supportive[:12] in out

    assert main(["--root", root, "view", contrary[:12], "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["links_in"][0]["claim"] == supportive


def test_cli_view_artifact_by_prefix_uri_and_full_digest(tmp_path, capsys):
    root, artifact, supportive, contrary = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "view", artifact[:8]]) == 0
    out = capsys.readouterr().out
    assert "kind: source" in out
    assert "uri: papers/clm.txt" in out
    assert "links in (2)" in out
    assert "supports" in out and "contradicts" in out
    assert "linked in: retrieval" in out

    assert main(["--root", root, "view", "clm.txt"]) == 0  # a uri suffix
    assert "artifact " + artifact[:12] in capsys.readouterr().out

    assert main(["--root", root, "view", artifact[:8], "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["source_uri"] == "papers/clm.txt"
    assert payload["kind"] == "source"
    assert len(payload["links_in"]) == 2
    assert {record["claim"] for record in payload["links_in"]} == {
        supportive,
        contrary,
    }
    assert payload["versions"][0]["live"] is True


def test_cli_view_artifact_lists_versions(tmp_path, capsys):
    root, *_ = _seed_navigation_store(tmp_path, capsys)
    paper = tmp_path / "work" / "paper.txt"
    paper.write_bytes(b"Revised: retrieval quality degrades when contexts mix tasks.")
    assert main([
        "--root", root, "--author", "human", "arrive", str(paper),
        "--uri", "papers/clm.txt", "--kind", "source",
    ]) == 0
    latest = sha256_hex(paper.read_bytes())
    capsys.readouterr()

    assert main(["--root", root, "view", "papers/clm.txt"]) == 0
    out = capsys.readouterr().out
    assert f"artifact {latest[:12]}" in out
    assert "versions (2)" in out


def test_cli_view_fact_value_cites_and_history(tmp_path, capsys):
    root, artifact, *_ = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "view", "paper.count", "--type", "fact"]) == 0
    out = capsys.readouterr().out
    assert "fact value  paper.count" in out
    assert "value: 42" in out
    assert "cites (1)" in out
    assert '"Retrieval"' in out

    # a second kind under the same claim key: with --type fact the ref is
    # ambiguous, and --fact-kind narrows it
    assert main([
        "--root", root, "--author", "human", "fact", "paper.count", "name",
        "keep both",
    ]) == 0
    capsys.readouterr()
    code = main(["--root", root, "view", "paper.count", "--type", "fact"])
    err = capsys.readouterr().err
    assert code == 2
    assert "ambiguous" in err and "--fact-kind" in err

    assert main([
        "--root", root, "view", "paper.count", "--fact-kind", "name",
    ]) == 0
    assert "value: 'keep both'" in capsys.readouterr().out

    # a later value replaces the current one; the log keeps both
    assert main([
        "--root", root, "--author", "human", "fact", "paper.count", "value", "43",
        "--cite", f"{artifact}:0:9",
    ]) == 0
    capsys.readouterr()

    # withdrawing the superseded event keeps its row, marked honestly
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    old_event = next(
        event.hash
        for event in log.events()
        if str(event.type) == "fact-added" and event.payload.get("value") == 42
    )
    log.close()
    assert main([
        "--root", root, "--author", "human", "withdraw", old_event,
        "--reason", "replaced",
    ]) == 0
    capsys.readouterr()

    assert main([
        "--root", root, "view", "paper.count", "--fact-kind", "value",
    ]) == 0
    out = capsys.readouterr().out
    assert "value: 43" in out
    assert "history (2)" in out
    assert "42" in out and "(withdrawn)" in out
    assert "43" in out


def test_cli_links_outgoing_incoming_and_fact_subject(tmp_path, capsys):
    root, artifact, supportive, contrary = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "links", supportive[:12]]) == 0
    out = capsys.readouterr().out
    assert "outgoing (1)" in out and "supports" in out
    assert "incoming (0)" in out

    assert main(["--root", root, "links", artifact[:8]]) == 0
    out = capsys.readouterr().out
    assert "outgoing (0)" in out
    assert "incoming (2)" in out
    assert supportive[:12] in out and contrary[:12] in out

    # a value fact is a valid link subject; its claim id is the anchor
    claim = claim_id("paper.count")
    assert main([
        "--root", root, "--author", "human", "cite", claim, artifact,
        "--offset", "0", "--length", "9",
    ]) == 0
    capsys.readouterr()
    assert main(["--root", root, "links", claim[:10]]) == 0
    out = capsys.readouterr().out
    assert "outgoing (1)" in out and "supports" in out

    assert main(["--root", root, "view", "paper.count", "--type", "fact"]) == 0
    out = capsys.readouterr().out
    assert "links out (1)" in out and "[source]" in out

    code = main(["--root", root, "links", "retrieval"])
    assert code == 2
    assert "use `view`" in capsys.readouterr().err


def test_cli_names_list_and_resolve(tmp_path, capsys):
    root, *_ = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "names"]) == 0
    out = capsys.readouterr().out
    assert "names (1)" in out
    assert "'Retrieval' -> retrieval" in out

    assert main(["--root", root, "names", "Retrieval"]) == 0
    assert capsys.readouterr().out.strip() == "retrieval"

    assert main(["--root", root, "names", "memory"]) == 0  # display-name fallback
    assert capsys.readouterr().out.strip() == "memory"

    assert main(["--root", root, "names", "Retrieval", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload == {"name": "Retrieval", "id": "retrieval"}

    assert main(["--root", root, "names", "nope"]) == 2


def test_cli_show_span_and_uri(tmp_path, capsys):
    root, artifact, *_ = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "show", f"{artifact[:8]}:0:9"]) == 0
    assert capsys.readouterr().out == "Retrieval"

    assert main(["--root", root, "show", f"{artifact}:0:26"]) == 0
    assert capsys.readouterr().out == "Retrieval quality degrades"

    assert main(["--root", root, "show", "--uri", "clm.txt"]) == 0
    assert capsys.readouterr().out.startswith("Retrieval quality degrades")

    assert main(["--root", root, "show", artifact[:8]]) == 0
    assert capsys.readouterr().out.startswith("Retrieval quality degrades")

    slice_file = tmp_path / "slice.txt"
    assert main([
        "--root", root, "show", f"{artifact[:8]}:0:9", "--out", str(slice_file),
    ]) == 0
    assert slice_file.read_text() == "Retrieval"

    assert main(["--root", root, "show"]) == 2
    assert main(["--root", root, "show", artifact[:8], "--uri", "clm.txt"]) == 2
    assert main(["--root", root, "show", f"{artifact[:8]}:0:9999"]) == 2


def test_cli_view_reports_ambiguous_reference(tmp_path, capsys):
    root, artifact, *_ = _seed_navigation_store(tmp_path, capsys)
    # key a value fact by the artifact digest: one 64-hex string is now both
    assert main([
        "--root", root, "--author", "human", "fact", artifact, "value", "1",
        "--cite", f"{artifact}:0:1",
    ]) == 0
    capsys.readouterr()

    code = main(["--root", root, "view", artifact])
    err = capsys.readouterr().err
    assert code == 2
    assert "ambiguous" in err and "artifact" in err and "fact" in err

    assert main(["--root", root, "view", artifact, "--type", "artifact"]) == 0
    assert "artifact " + artifact[:12] in capsys.readouterr().out


def test_cli_view_surfaces_sensitivity(tmp_path, capsys):
    root, artifact, supportive, _ = _seed_navigation_store(tmp_path, capsys)
    assert main([
        "--root", root, "--author", "human", "mark", artifact, "--level", "high",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "view", artifact[:8]]) == 0
    assert "sensitivity: marked (high)" in capsys.readouterr().out

    # inherited along the supports link, without a level of its own
    assert main(["--root", root, "view", supportive[:12]]) == 0
    assert "sensitivity: marked" in capsys.readouterr().out


def test_cli_view_unknown_reference_and_short_prefix(tmp_path, capsys):
    root, *_ = _seed_navigation_store(tmp_path, capsys)

    assert main(["--root", root, "view", "no-such-thing"]) == 2
    assert "no record matches" in capsys.readouterr().err
    assert main(["--root", root, "view", "ab"]) == 2


# -------------------------------------------------------------------- edges

def _seed_edge_store(tmp_path, capsys):
    """Three named topics and no edges, so each test controls the DAG."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "memory", "--name", "Memory",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "agent-memory",
        "--name", "Agent memory",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "retrieval",
        "--name", "Retrieval",
    ]) == 0
    capsys.readouterr()
    return root


def _event_hash(root, predicate):
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    try:
        return next(event.hash for event in log.events() if predicate(event))
    finally:
        log.close()


def test_cli_subtopic_writes_and_renders(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)

    assert main([
        "--root", root, "--author", "human", "subtopic", "memory", "agent-memory",
    ]) == 0
    assert "accepted" in capsys.readouterr().out

    assert main(["--root", root, "view", "memory"]) == 0
    assert "subtopics: agent-memory" in capsys.readouterr().out

    assert main(["--root", root, "topics"]) == 0
    assert "parents: memory" in capsys.readouterr().out

    assert main(["--root", root, "edges"]) == 0
    out = capsys.readouterr().out
    assert "subtopic" in out and "memory -> agent-memory" in out


def test_cli_see_also_is_symmetric(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)

    assert main([
        "--root", root, "--author", "human", "see-also", "retrieval", "memory",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "view", "retrieval"]) == 0
    assert "see-also: memory" in capsys.readouterr().out
    assert main(["--root", root, "view", "memory"]) == 0
    assert "see-also: retrieval" in capsys.readouterr().out


def test_cli_edge_name_resolution_and_ambiguity(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)

    # display names resolve
    assert main([
        "--root", root, "--author", "human", "subtopic", "Memory", "Agent memory",
    ]) == 0
    assert main(["--root", root, "edges"]) == 0
    assert "memory -> agent-memory" in capsys.readouterr().out

    # give a second topic the same display name; an exact id must still work
    assert main([
        "--root", root, "--author", "human", "topic", "memory", "--name", "Retrieval",
    ]) == 0
    capsys.readouterr()
    assert main([
        "--root", root, "--author", "human", "subtopic", "memory", "retrieval",
    ]) == 0
    capsys.readouterr()

    code = main([
        "--root", root, "--author", "human", "subtopic", "Retrieval", "memory",
    ])
    err = capsys.readouterr().err
    assert code == 2
    assert "ambiguous topic" in err and "memory" in err and "retrieval" in err

    code = main([
        "--root", root, "--author", "human", "see-also", "nope", "memory",
    ])
    assert code == 2
    assert "no topic matches" in capsys.readouterr().err


def test_cli_subtopic_rejects_self_and_cycles(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)
    assert main([
        "--root", root, "--author", "human", "subtopic", "memory", "agent-memory",
    ]) == 0
    capsys.readouterr()

    code = main([
        "--root", root, "--author", "human", "subtopic", "agent-memory", "memory",
    ])
    err = capsys.readouterr().err
    assert code == 1 and "subtopic-cycle" in err

    code = main([
        "--root", root, "--author", "human", "subtopic", "memory", "memory",
    ])
    err = capsys.readouterr().err
    assert code == 1 and "subtopic-cycle" in err

    # both refusals are recorded, not dropped
    assert main(["--root", root, "log"]) == 0
    assert capsys.readouterr().out.count("rejected-claim") == 2


def test_cli_edge_agent_policy_is_unchanged(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)

    code = main([
        "--root", root, "--author", "agent", "subtopic", "memory", "agent-memory",
    ])
    err = capsys.readouterr().err
    assert code == 1 and "forbidden" in err

    code = main([
        "--root", root, "--author", "agent", "see-also", "memory", "retrieval",
    ])
    err = capsys.readouterr().err
    assert code == 1 and "approval-required" in err

    assert main(["--root", root, "log"]) == 0
    assert capsys.readouterr().out.count("rejected-claim") == 2


def test_cli_edges_lists_hashes_and_filters(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)
    assert main([
        "--root", root, "--author", "human", "subtopic", "memory", "agent-memory",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "see-also", "agent-memory", "retrieval",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "edges"]) == 0
    out = capsys.readouterr().out
    assert "edges (2)" in out
    assert "memory -> agent-memory" in out
    assert "agent-memory -> retrieval" in out

    assert main(["--root", root, "edges", "agent-memory"]) == 0
    assert "edges for agent-memory (2)" in capsys.readouterr().out
    assert main(["--root", root, "edges", "retrieval"]) == 0
    assert "edges for retrieval (1)" in capsys.readouterr().out

    assert main(["--root", root, "edges", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["topic"] is None
    assert len(payload["edges"]) == 2
    assert all(len(row["hash"]) == 64 for row in payload["edges"])
    assert {row["relation"] for row in payload["edges"]} == {"subtopic", "see-also"}
    assert not any(row["orphaned"] for row in payload["edges"])


def test_cli_edge_duplicates_are_visible_in_edges(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)
    for _ in range(2):
        assert main([
            "--root", root, "--author", "human", "subtopic", "memory",
            "agent-memory",
        ]) == 0
    capsys.readouterr()

    # the tree collapses the duplicate; the listing does not
    assert main(["--root", root, "view", "memory"]) == 0
    assert "subtopics: agent-memory" in capsys.readouterr().out
    assert main(["--root", root, "edges", "--json"]) == 0
    edges = json.loads(capsys.readouterr().out)["edges"]
    assert len(edges) == 2
    assert edges[0]["hash"] != edges[1]["hash"]

    # withdrawing one leaves the relationship in the tree
    assert main([
        "--root", root, "--author", "human", "withdraw", edges[0]["hash"],
        "--reason", "replaced",
    ]) == 0
    capsys.readouterr()
    assert main(["--root", root, "edges", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["edges"]) == 1
    assert main(["--root", root, "view", "memory"]) == 0
    assert "subtopics: agent-memory" in capsys.readouterr().out


def test_cli_edges_marks_orphans_and_withdraws_an_edge(tmp_path, capsys):
    root = _seed_edge_store(tmp_path, capsys)
    assert main([
        "--root", root, "--author", "human", "subtopic", "memory", "agent-memory",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "see-also", "agent-memory", "retrieval",
    ]) == 0
    capsys.readouterr()

    # withdraw the child topic: both of its edges become orphaned
    topic_hash = _event_hash(
        root,
        lambda event: str(event.type) == "topic-create"
        and event.payload["id"] == "agent-memory",
    )
    assert main([
        "--root", root, "--author", "human", "withdraw", topic_hash,
        "--reason", "false", "--text", "testing orphan handling",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "edges"]) == 0
    out = capsys.readouterr().out
    assert out.count("(orphaned)") == 2
    assert main(["--root", root, "view", "memory"]) == 0
    assert "agent-memory (orphaned)" in capsys.readouterr().out
    assert main(["--root", root, "edges", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert all(row["orphaned"] for row in payload["edges"])

    # the D37 removal flow: hash from `edges`, then withdraw
    assert main([
        "--root", root, "--author", "human", "subtopic", "memory", "retrieval",
    ]) == 0
    capsys.readouterr()
    assert main(["--root", root, "edges", "memory", "--json"]) == 0
    edges = json.loads(capsys.readouterr().out)["edges"]
    target = next(
        row for row in edges if row["to"] == "retrieval" and row["relation"] == "subtopic"
    )
    assert main([
        "--root", root, "--author", "human", "withdraw", target["hash"],
        "--reason", "replaced", "--text", "re-parented",
    ]) == 0
    capsys.readouterr()
    assert main(["--root", root, "edges", "memory", "--json"]) == 0
    remaining = json.loads(capsys.readouterr().out)["edges"]
    assert not any(
        row["to"] == "retrieval" and row["relation"] == "subtopic"
        for row in remaining
    )


# ---------------------------------------------------------------- membership

def _event_count(root):
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    try:
        return len(list(log.events()))
    finally:
        log.close()


def test_cli_file_resolves_topic_names(tmp_path, capsys):
    root, _, _, contrary = _seed_navigation_store(tmp_path, capsys)

    assert main([
        "--root", root, "--author", "human", "link", "Retrieval", contrary,
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    assert contrary in folded["membership"]["retrieval"]
    assert "Retrieval" not in folded["membership"]

    assert main(["--root", root, "view", "retrieval"]) == 0
    assert contrary[:12] in capsys.readouterr().out


def test_cli_file_ambiguous_name_is_refused(tmp_path, capsys):
    root, artifact, *_ = _seed_navigation_store(tmp_path, capsys)
    assert main([
        "--root", root, "--author", "human", "topic", "memory", "--name", "Retrieval",
    ]) == 0
    capsys.readouterr()

    before = _event_count(root)
    code = main(["--root", root, "--author", "human", "link", "Retrieval", artifact])
    assert code == 2
    assert "ambiguous topic" in capsys.readouterr().err
    assert _event_count(root) == before


def test_cli_unlink_removes_a_link(tmp_path, capsys):
    root, artifact, supportive, _ = _seed_navigation_store(tmp_path, capsys)

    assert main([
        "--root", root, "--author", "human", "unlink", "retrieval", artifact,
        "--reason", "false", "--text", "wrong topic",
    ]) == 0
    out = capsys.readouterr().out
    assert "unlinked" in out and "1 event(s) withdrawn" in out

    assert main(["--root", root, "view", "retrieval"]) == 0
    out = capsys.readouterr().out
    assert artifact[:12] not in out
    assert supportive[:12] in out  # the other link is untouched

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    assert artifact not in folded["membership"]["retrieval"]
    assert artifact in folded["misc"]

    # the item itself and its links are untouched
    assert main(["--root", root, "view", artifact[:8]]) == 0
    out = capsys.readouterr().out
    assert "links in (2)" in out
    assert "linked in:" not in out

    # re-linking works; the withdrawal scar stays in the log
    assert main([
        "--root", root, "--author", "human", "link", "retrieval", artifact,
    ]) == 0
    capsys.readouterr()
    assert main(["--root", root, "view", "retrieval"]) == 0
    assert artifact[:12] in capsys.readouterr().out


def test_cli_unlink_by_display_name(tmp_path, capsys):
    root, _, _, contrary = _seed_navigation_store(tmp_path, capsys)

    assert main([
        "--root", root, "--author", "human", "link", "Memory", contrary,
    ]) == 0
    capsys.readouterr()
    assert main([
        "--root", root, "--author", "human", "unlink", "Memory", contrary,
        "--reason", "false",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "view", "memory"]) == 0
    assert "(no linked items)" in capsys.readouterr().out


def test_cli_unlink_without_a_link(tmp_path, capsys):
    root, *_ = _seed_navigation_store(tmp_path, capsys)
    before = _event_count(root)

    code = main([
        "--root", root, "--author", "human", "unlink", "retrieval", "deadbeef",
        "--reason", "false",
    ])
    assert code == 2
    assert "no link" in capsys.readouterr().err
    assert _event_count(root) == before


def test_cli_unlink_requires_a_reason(tmp_path, capsys):
    root, artifact, *_ = _seed_navigation_store(tmp_path, capsys)

    with pytest.raises(SystemExit) as raised:
        main(["--root", root, "--author", "human", "unlink", "retrieval", artifact])
    assert raised.value.code == 2


def test_cli_unlink_withdraws_every_live_duplicate(tmp_path, capsys):
    root, artifact, *_ = _seed_navigation_store(tmp_path, capsys)
    # the seed linked the artifact once; link it again
    assert main([
        "--root", root, "--author", "human", "link", "retrieval", artifact,
    ]) == 0
    capsys.readouterr()

    assert main([
        "--root", root, "--author", "human", "unlink", "retrieval", artifact,
        "--reason", "false", "--text", "linked twice",
    ]) == 0
    assert "2 event(s) withdrawn" in capsys.readouterr().out

    # neither event can resurrect the link
    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    assert artifact not in folded["membership"].get("retrieval", [])

    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    try:
        withdraws = [event for event in log.events() if str(event.type) == "withdraw"]
    finally:
        log.close()
    assert len(withdraws) == 2
    assert all(event.payload["reason"] == "false" for event in withdraws)
    assert all(
        event.payload.get("reasonText") == "linked twice" for event in withdraws
    )


def _seed_topic_dag(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "retrieval", "--name", "Retrieval",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "memory", "--name", "Memory",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "subtopic", "retrieval", "memory",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "see-also", "retrieval", "memory",
    ]) == 0
    capsys.readouterr()
    return root


def test_cli_graph_renders_mermaid_and_dot(tmp_path, capsys):
    root = _seed_topic_dag(tmp_path, capsys)

    assert main(["--root", root, "graph"]) == 0
    out = capsys.readouterr().out
    assert "flowchart TD" in out
    assert 't0["Memory"]' in out
    assert 't1["Retrieval"]' in out
    assert "t1 --> t0" in out  # retrieval is the parent
    assert out.count(" -.- ") == 1  # one deduped peer edge

    assert main(["--root", root, "graph", "--format", "dot"]) == 0
    out = capsys.readouterr().out
    assert "digraph bonsai {" in out
    assert "t1 -> t0;" in out
    assert "t0 -> t1 [dir=none, style=dotted];" in out


def test_cli_graph_full_widens_an_unnamed_label(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "a-long-opaque-topic-id",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "graph"]) == 0
    assert 't0["a-long-opaqu"]' in capsys.readouterr().out

    assert main(["--root", root, "graph", "--full"]) == 0
    assert 't0["a-long-opaque-topic-id"]' in capsys.readouterr().out


def test_cli_graph_seq_stops_at_the_prefix(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "a", "--name", "Alpha",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "topic", "b", "--name", "Beta",
    ]) == 0
    assert main([
        "--root", root, "--author", "human", "subtopic", "a", "b",
    ]) == 0
    capsys.readouterr()

    assert main(["--root", root, "graph", "--seq", "1"]) == 0
    out = capsys.readouterr().out
    assert "(fold at seq 1)" in out
    assert 't0["Alpha"]' in out
    assert "Beta" not in out
    assert " --> " not in out

    assert main(["--root", root, "graph", "--seq", "3"]) == 0
    out = capsys.readouterr().out
    assert "(fold at seq 3)" in out
    assert "Beta" in out
    assert "t0 --> t1" in out


def test_cli_graph_empty_store(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "graph"]) == 0
    assert "%% no topics" in capsys.readouterr().out

    assert main(["--root", root, "graph", "--format", "dot"]) == 0
    assert 'empty [label="no topics"]' in capsys.readouterr().out

    assert main(["--root", root, "graph", "--format", "tree"]) == 0
    assert "no topics" in capsys.readouterr().out


def test_cli_graph_tree_format(tmp_path, capsys):
    root = _seed_topic_dag(tmp_path, capsys)

    assert main(["--root", root, "graph", "--format", "tree"]) == 0
    out = capsys.readouterr().out
    assert "(fold at seq 4)" in out
    assert "Retrieval" in out
    assert "└── Memory" in out
    assert "peers: Memory <-> Retrieval" in out


def test_cli_graph_is_read_only(tmp_path, capsys):
    root = _seed_topic_dag(tmp_path, capsys)
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    try:
        before = len(list(log.events()))
    finally:
        log.close()

    assert main(["--root", root, "graph"]) == 0
    assert main(["--root", root, "graph", "--format", "dot"]) == 0
    capsys.readouterr()

    log = Log(Path(root) / "log.db", cas)
    try:
        after = len(list(log.events()))
    finally:
        log.close()
    assert after == before


def test_cli_rekind_changes_the_kind_without_moving_identity(tmp_path, capsys):
    """D60/D61: rekind appends a kind-carrying arrival; bytes, links stay put."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"primary material")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(paper), "--kind", "note"])
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    digest = next(iter(json.loads(capsys.readouterr().out)["artifacts"]))

    assert main(["--root", root, "--author", "human", "rekind", digest[:12], "source"]) == 0
    assert "re-kinded" in capsys.readouterr().out

    assert main(["--root", root, "fold", "--json"]) == 0
    artifact = json.loads(capsys.readouterr().out)["artifacts"][digest]
    assert artifact["kind"] == "source"

    # A digest that resolves to no live artifact is bad input (exit 2).
    assert main(["--root", root, "--author", "human", "rekind", "deadbeef", "note"]) == 2


def _fold(root, capsys):
    assert main(["--root", root, "fold", "--json"]) == 0
    return json.loads(capsys.readouterr().out)


def test_cli_arrive_auto_supersedes_a_changed_uri(tmp_path, capsys):
    """D62: a re-arrival of the same URI names the version it replaces."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "docs/doc.md"])
        == 0
    )
    capsys.readouterr()

    doc.write_text("second")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "docs/doc.md"])
        == 0
    )
    capsys.readouterr()

    folded = _fold(root, capsys)
    artifacts = [
        (digest, artifact)
        for digest, artifact in folded["artifacts"].items()
        if artifact["source_uri"] == "docs/doc.md"
    ]
    assert len(artifacts) == 2
    head = next(artifact for _, artifact in artifacts if artifact["current"])
    old_digest, _ = next(
        (digest, artifact) for digest, artifact in artifacts if not artifact["current"]
    )
    assert head["supersedes"] == old_digest

    # --no-supersede leaves the new version unrelated.
    doc.write_text("third")
    assert (
        main([
            "--root", root, "--author", "human", "arrive", str(doc),
            "--uri", "docs/doc.md", "--no-supersede",
        ])
        == 0
    )
    capsys.readouterr()
    folded = _fold(root, capsys)
    third = [
        artifact
        for artifact in folded["artifacts"].values()
        if artifact["source_uri"] == "docs/doc.md" and artifact["seq"] > 2
    ]
    assert len(third) == 1
    assert third[0]["supersedes"] is None


def test_cli_sync_auto_supersedes_changed_files(tmp_path, capsys):
    root = str(tmp_path / "store")
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    capsys.readouterr()

    (vault / "a.md").write_text("two")
    assert main(["--root", root, "--author", "human", "sync", str(vault)]) == 0
    capsys.readouterr()

    folded = _fold(root, capsys)
    artifacts = [
        (digest, artifact)
        for digest, artifact in folded["artifacts"].items()
        if artifact["source_uri"] == "vault/a.md"
    ]
    assert len(artifacts) == 2
    head = next(artifact for _, artifact in artifacts if artifact["current"])
    old_digest, _ = next(
        (digest, artifact) for digest, artifact in artifacts if not artifact["current"]
    )
    assert head["supersedes"] == old_digest


def test_cli_topic_view_resolves_a_superseded_filing(tmp_path, capsys):
    """D63: the topic lists the current head and notes the filed version."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "docs/doc.md"])
        == 0
    )
    capsys.readouterr()
    folded = _fold(root, capsys)
    old = next(iter(folded["artifacts"]))
    assert main(["--root", root, "--author", "human", "topic", "t1", "--name", "T"]) == 0
    assert main(["--root", root, "--author", "human", "link", "t1", old]) == 0
    capsys.readouterr()

    doc.write_text("second")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "docs/doc.md"])
        == 0
    )
    capsys.readouterr()
    folded = _fold(root, capsys)
    new = next(
        digest for digest, artifact in folded["artifacts"].items() if digest != old
    )

    assert main(["--root", root, "view", "t1"]) == 0
    out = capsys.readouterr().out
    assert new[:12] in out
    assert old[:12] in out and "(filed as" in out

    assert main(["--root", root, "topics"]) == 0
    assert "1 items" in capsys.readouterr().out


def test_cli_belief_flags_stale_supports(tmp_path, capsys):
    """D62: standing is unchanged, but a superseded target is surfaced."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    doc = tmp_path / "doc.md"
    doc.write_text("first")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "docs/doc.md"])
        == 0
    )
    assert main(["--root", root, "--author", "human", "believe", "a supported claim"]) == 0
    capsys.readouterr()

    folded = _fold(root, capsys)
    old = next(iter(folded["artifacts"]))
    belief = next(iter(folded["beliefs"]))
    assert (
        main(["--root", root, "--author", "human", "cite", belief, old, "--length", "5"])
        == 0
    )
    capsys.readouterr()

    doc.write_text("second")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "docs/doc.md"])
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "view", belief]) == 0
    out = capsys.readouterr().out
    assert "standing: substantiated" in out
    assert "stale supports: 1" in out


def test_cli_arrive_refuses_a_self_supersede(tmp_path, capsys):
    """A write naming its own digest as supersedes is refused (supersedes-self)."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    doc = tmp_path / "doc.md"
    doc.write_text("only version")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "docs/doc.md"])
        == 0
    )
    capsys.readouterr()
    digest = next(iter(_fold(root, capsys)["artifacts"]))

    code = main([
        "--root", root, "--author", "human", "arrive", str(doc),
        "--uri", "docs/doc.md", "--supersedes", digest,
    ])
    assert code == 1
    assert "supersedes-self" in capsys.readouterr().err

    artifact = _fold(root, capsys)["artifacts"][digest]
    assert artifact["current"] is True
    assert artifact["supersedes"] is None


def test_cli_check_reports_findings_and_exit_codes(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    capsys.readouterr()

    # An empty store has only the root-schema warning, which does not fail...
    assert main(["--root", root, "check"]) == 0
    assert "store-schema-missing" in capsys.readouterr().out
    # ...unless --strict promotes it.
    assert main(["--root", root, "check", "--strict"]) == 1
    capsys.readouterr()

    # An unfiled schema is a hard finding.
    guide = tmp_path / "guide.md"
    guide.write_bytes(b"# guide")
    assert (
        main(["--root", root, "--author", "human", "arrive", str(guide), "--kind", "schema"])
        == 0
    )
    capsys.readouterr()
    assert main(["--root", root, "check"]) == 1
    assert "schema-unfiled" in capsys.readouterr().out

    assert main(["--root", root, "check", "--json"]) == 1
    payload = json.loads(capsys.readouterr().out)
    assert "schema-unfiled" in {violation["code"] for violation in payload["violations"]}


def test_cli_agent_artifact_is_queued_then_approved(tmp_path, capsys):
    """An agent may propose an artifact of any kind; a human approves it."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    guide = tmp_path / "guide.md"
    guide.write_bytes(b"# guide")
    capsys.readouterr()

    code = main(
        ["--root", root, "--author", "agent", "arrive", str(guide), "--kind", "schema"]
    )
    assert code == 1
    assert "approval-required" in capsys.readouterr().err

    assert main(["--root", root, "queue", "--json"]) == 0
    proposals = json.loads(capsys.readouterr().out)["proposals"]
    assert len(proposals) == 1
    assert proposals[0]["proposed"] == "artifact-arrived"

    assert (
        main(["--root", root, "--author", "human", "approve", proposals[0]["proposal"]])
        == 0
    )
    capsys.readouterr()
    artifacts = _fold(root, capsys)["artifacts"]
    assert any(spec["kind"] == "schema" for spec in artifacts.values())


def _propose(root, capsys, path, *extra):
    """Run an agent write and return the proposal id the refusal named."""
    capsys.readouterr()
    code = main(["--root", root, "--author", "agent", "arrive", str(path), *extra])
    assert code == 1
    err = capsys.readouterr().err
    marker = next(line for line in err.splitlines() if line.strip().startswith("proposal "))
    return marker.split()[1]


def test_cli_refusal_names_the_proposal_and_a_working_approve(tmp_path, capsys):
    """A refusal prints the proposal and the command that resolves it."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.md"
    paper.write_bytes(b"# paper")
    capsys.readouterr()

    assert main(["--root", root, "--author", "agent", "arrive", str(paper)]) == 1
    err = capsys.readouterr().err
    assert "--author human approve" in err

    marker = next(line for line in err.splitlines() if line.strip().startswith("proposal "))
    proposal = marker.split()[1]
    assert len(proposal) == 12

    # The hint must be runnable as printed — including the store location.
    hint = next(line for line in err.splitlines() if line.strip().startswith("approve: "))
    assert main(shlex.split(hint.strip()[len("approve: bonsai ") :])) == 0
    assert "approved:" in capsys.readouterr().out


def test_cli_approve_by_source_uri(tmp_path, capsys, monkeypatch):
    """D71: a proposal resolves by the URI its artifact recorded."""
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    note = tmp_path / "note.md"
    note.write_bytes(b"# note")

    _propose(root, capsys, note, "--uri", "vault/note.md")

    assert main(["--root", root, "--author", "human", "approve", "--uri", "vault/note.md"]) == 0
    out = capsys.readouterr().out
    assert "artifact-arrived" in out
    assert "vault/note.md" in out


def test_cli_approve_by_unique_uri_suffix(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    note = tmp_path / "note.md"
    note.write_bytes(b"# note")
    _propose(root, capsys, note, "--uri", "vault/deeper/note.md")

    assert main(["--root", root, "--author", "human", "approve", "--uri", "note.md"]) == 0
    assert "vault/deeper/note.md" in capsys.readouterr().out


def test_cli_approve_by_uri_refuses_two_matching_proposals(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    first = tmp_path / "a.md"
    first.write_bytes(b"# a")
    second = tmp_path / "b.md"
    second.write_bytes(b"# b")
    _propose(root, capsys, first, "--uri", "vault/same.md")
    _propose(root, capsys, second, "--uri", "vault/same.md")

    assert main(["--root", root, "--author", "human", "approve", "--uri", "vault/same.md"]) == 2
    assert "pending proposals carry" in capsys.readouterr().err


def test_cli_approve_by_digest(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.md"
    paper.write_bytes(b"# paper")
    _propose(root, capsys, paper)

    digest = sha256_hex(b"# paper")
    assert main(["--root", root, "--author", "human", "approve", "--digest", digest[:8]]) == 0
    assert "approved:" in capsys.readouterr().out

    # The same selector must not match an already-approved proposal.
    assert main(["--root", root, "--author", "human", "approve", "--digest", digest[:8]]) == 2
    assert "queue empty" in capsys.readouterr().err


def test_cli_approve_last_takes_the_newest(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.md"
    paper.write_bytes(b"# paper")
    _propose(root, capsys, paper)
    capsys.readouterr()
    assert main(["--root", root, "--author", "agent", "believe", "a claim"]) == 1
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "approve", "--last"]) == 0
    out = capsys.readouterr().out
    assert "belief-added" in out

    # The artifact proposal is still pending; the belief one is gone.
    assert main(["--root", root, "queue", "--type", "belief-added"]) == 0
    assert "queue empty" in capsys.readouterr().out
    assert main(["--root", root, "queue", "--type", "artifact-arrived"]) == 0
    assert "artifact-arrived" in capsys.readouterr().out


def test_cli_approve_requires_exactly_one_selector(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.md"
    paper.write_bytes(b"# paper")
    proposal = _propose(root, capsys, paper)

    assert main(["--root", root, "--author", "human", "approve"]) == 2
    assert "name the proposal once" in capsys.readouterr().err
    assert main(["--root", root, "--author", "human", "approve", proposal, "--last"]) == 2
    assert "name the proposal once" in capsys.readouterr().err


def test_cli_approve_uri_needs_a_uri_carrying_proposal(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "agent", "believe", "a claim"]) == 1
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "approve", "--uri", "vault/x.md"]) == 2
    assert "no pending proposal" in capsys.readouterr().err


def test_cli_queue_filters_and_ids(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.md"
    paper.write_bytes(b"# paper")
    _propose(root, capsys, paper, "--uri", "vault/paper.md")
    capsys.readouterr()
    assert main(["--root", root, "--author", "agent", "believe", "a claim"]) == 1
    capsys.readouterr()
    assert main(["--root", root, "--author", "agent", "believe", "another claim"]) == 1
    capsys.readouterr()

    assert main(["--root", root, "queue", "--type", "artifact-arrived"]) == 0
    out = capsys.readouterr().out
    assert "proposals (1)" in out
    assert "artifact-arrived" in out

    assert main(["--root", root, "queue", "--uri", "vault/"]) == 0
    out = capsys.readouterr().out
    assert "proposals (1)" in out
    assert "vault/paper.md" in out

    assert main(["--root", root, "queue", "--limit", "2"]) == 0
    assert "proposals (2)" in capsys.readouterr().out

    assert main(["--root", root, "queue", "--ids"]) == 0
    ids = capsys.readouterr().out.split()
    assert len(ids) == 3
    assert all(len(identifier) == 64 for identifier in ids)

    assert main(["--root", root, "queue", "--ids", "--limit", "0"]) == 0
    assert capsys.readouterr().out.strip() == ""


def test_cli_check_topic_scopes_the_report(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert (
        main(["--root", root, "--author", "human", "topic", "alpha", "--name", "Alpha"])
        == 0
    )
    capsys.readouterr()

    # A schema-less topic is a warning scoped to that topic, not a store finding.
    assert main(["--root", root, "check", "--topic", "Alpha"]) == 0
    out = capsys.readouterr().out
    assert "topic-schema-missing" in out
    assert "topic alpha" in out

    # An unresolvable topic is a usage error, not a check result.
    assert main(["--root", root, "check", "--topic", "nope"]) == 2
