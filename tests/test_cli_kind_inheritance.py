"""Kind inheritance for sync and arrive (D72)."""

import json
from pathlib import Path

from bonsai.cli import main
from bonsai.substrate.identity import sha256_hex


def _store(tmp_path: Path) -> str:
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    return root


def _fold(root: str, capsys) -> dict:
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    return json.loads(capsys.readouterr().out)


def _sync(root: str, vault: Path, *options: str) -> None:
    assert main([
        "--root", root, "--author", "human", "sync", str(vault), *options,
    ]) == 0


def _current(folded: dict) -> dict:
    current = [artifact for artifact in folded["artifacts"].values() if artifact["current"]]
    assert len(current) == 1
    return current[0]


def _latest(folded: dict) -> dict:
    return max(folded["artifacts"].values(), key=lambda artifact: artifact["seq"])


def test_sync_new_file_uses_kind(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")

    _sync(root, vault, "--kind", "decision")
    assert _current(_fold(root, capsys))["kind"] == "decision"


def test_sync_changed_file_keeps_its_kind(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    (vault / "a.md").write_text("two")

    _sync(root, vault, "--kind", "note")
    folded = _fold(root, capsys)
    assert _current(folded)["kind"] == "decision"
    assert len(folded["artifacts"]) == 2


def test_sync_changed_file_inherits_without_a_flag(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    (vault / "a.md").write_text("two")

    _sync(root, vault)
    assert _current(_fold(root, capsys))["kind"] == "decision"


def test_sync_unclassified_changed_file_takes_kind(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault)
    (vault / "a.md").write_text("two")

    _sync(root, vault, "--kind", "note")
    assert _current(_fold(root, capsys))["kind"] == "note"


def test_sync_kind_all_forces_a_changed_file(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    (vault / "a.md").write_text("two")

    _sync(root, vault, "--kind-all", "note")
    assert _current(_fold(root, capsys))["kind"] == "note"


def test_sync_kind_all_rekinds_an_unchanged_file(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    before = _fold(root, capsys)["seq"]

    _sync(root, vault, "--kind-all", "note")
    after = _fold(root, capsys)
    assert _current(after)["kind"] == "note"
    assert after["seq"] == before + 1
    assert len(after["artifacts"]) == 1

    _sync(root, vault, "--kind-all", "note")
    out = capsys.readouterr().out
    assert "0 kind-only" in out
    assert _fold(root, capsys)["seq"] == after["seq"]


def test_sync_kind_all_groups_duplicate_files_by_digest(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("same")
    (vault / "b.md").write_text("same")
    _sync(root, vault, "--kind", "decision")
    before = _fold(root, capsys)["seq"]

    _sync(root, vault, "--kind-all", "note")
    folded = _fold(root, capsys)
    assert len(folded["artifacts"]) == 1
    assert _current(folded)["kind"] == "note"
    assert folded["seq"] == before + 1

    _sync(root, vault, "--kind-all", "note")
    assert capsys.readouterr().out.count("kind-only") == 1
    assert _fold(root, capsys)["seq"] == folded["seq"]


def test_sync_kind_all_dry_run_shows_the_rekind(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    before = _fold(root, capsys)["seq"]

    _sync(root, vault, "--kind-all", "note", "--dry-run")
    out = capsys.readouterr().out
    assert "rekind" in out
    assert "decision -> note" in out
    folded = _fold(root, capsys)
    assert folded["seq"] == before
    assert _current(folded)["kind"] == "decision"


def test_sync_no_supersede_still_inherits(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    (vault / "a.md").write_text("two")

    _sync(root, vault, "--no-supersede")
    folded = _fold(root, capsys)
    current = [a for a in folded["artifacts"].values() if a["current"]]
    assert len(current) == 2
    assert _latest(folded)["kind"] == "decision"


def test_sync_kind_all_with_no_supersede_forces(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    (vault / "a.md").write_text("two")

    _sync(root, vault, "--no-supersede", "--kind-all", "note")
    assert _latest(_fold(root, capsys))["kind"] == "note"


def test_sync_withdrawn_predecessor_is_new(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault, "--kind", "decision")
    digest = next(iter(_fold(root, capsys)["artifacts"]))
    assert main([
        "--root", root, "--author", "human", "withdraw", digest, "--reason", "false",
    ]) == 0
    (vault / "a.md").write_text("two")

    _sync(root, vault, "--kind", "note")
    folded = _fold(root, capsys)
    assert len(folded["artifacts"]) == 1
    assert _current(folded)["kind"] == "note"


def test_sync_refuses_kind_and_kind_all_together(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")

    code = main([
        "--root", root, "--author", "human", "sync", str(vault),
        "--kind", "note", "--kind-all", "decision",
    ])
    assert code == 2
    assert "not both" in capsys.readouterr().err
    assert _fold(root, capsys)["seq"] == 0


def test_arrive_inherits_the_document_kind(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "a.md"
    doc.write_text("one")
    assert main([
        "--root", root, "--author", "human", "arrive", str(doc),
        "--uri", "docs/a.md", "--kind", "decision",
    ]) == 0
    doc.write_text("two")

    assert main([
        "--root", root, "--author", "human", "arrive", str(doc),
        "--uri", "docs/a.md",
    ]) == 0
    assert _latest(_fold(root, capsys))["kind"] == "decision"


def test_arrive_kind_wins_over_inheritance(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "a.md"
    doc.write_text("one")
    assert main([
        "--root", root, "--author", "human", "arrive", str(doc),
        "--uri", "docs/a.md", "--kind", "decision",
    ]) == 0
    doc.write_text("two")

    assert main([
        "--root", root, "--author", "human", "arrive", str(doc),
        "--uri", "docs/a.md", "--kind", "note",
    ]) == 0
    assert _latest(_fold(root, capsys))["kind"] == "note"


def test_arrive_supersedes_target_supplies_the_kind(tmp_path, capsys):
    root = _store(tmp_path)
    first = tmp_path / "a.md"
    first.write_text("A")
    assert main([
        "--root", root, "--author", "human", "arrive", str(first),
        "--uri", "docs/a.md", "--kind", "decision",
    ]) == 0
    second = tmp_path / "b.md"
    second.write_text("B")
    assert main([
        "--root", root, "--author", "human", "arrive", str(second),
        "--uri", "docs/b.md", "--kind", "source",
    ]) == 0
    replacement = tmp_path / "c.md"
    replacement.write_text("C")

    assert main([
        "--root", root, "--author", "human", "arrive", str(replacement),
        "--uri", "docs/c.md", "--supersedes", sha256_hex(b"A"),
    ]) == 0
    assert _latest(_fold(root, capsys))["kind"] == "decision"


def test_arrive_dangling_supersedes_falls_back_to_the_uri(tmp_path, capsys):
    root = _store(tmp_path)
    doc = tmp_path / "a.md"
    doc.write_text("one")
    assert main([
        "--root", root, "--author", "human", "arrive", str(doc),
        "--uri", "docs/a.md", "--kind", "decision",
    ]) == 0
    doc.write_text("two")

    assert main([
        "--root", root, "--author", "human", "arrive", str(doc),
        "--uri", "docs/a.md", "--supersedes", "0" * 64,
    ]) == 0
    folded = _fold(root, capsys)
    assert _latest(folded)["kind"] == "decision"
    assert _latest(folded)["supersedes"] == "0" * 64


def test_sync_a_to_b_to_a_is_idempotent(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("A")
    _sync(root, vault, "--kind", "decision")
    (vault / "a.md").write_text("B")
    _sync(root, vault)
    (vault / "a.md").write_text("A")
    _sync(root, vault)
    before = _fold(root, capsys)["seq"]

    _sync(root, vault)
    out = capsys.readouterr().out
    assert "nothing to commit" in out
    folded = _fold(root, capsys)
    assert folded["seq"] == before
    assert folded["artifacts"][sha256_hex(b"A")]["kind"] == "decision"
