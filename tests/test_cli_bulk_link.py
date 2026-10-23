"""Bulk membership filing from live arrivals (D73)."""

import json
from pathlib import Path

from bonsai.cli import main
from bonsai.contract import Contract
from bonsai.projection.fold import membership_key
from bonsai.substrate.cas import CAS
from bonsai.substrate.identity import sha256_hex
from bonsai.substrate.log import Accept, Log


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


def _topic(root: str, topic_id: str, name: str) -> None:
    assert main([
        "--root", root, "--author", "human", "topic", topic_id, "--name", name,
    ]) == 0


def _members(root: str, topic_id: str, capsys) -> list[str]:
    return _fold(root, capsys)["membership"].get(topic_id, [])


def _link_under(root: str, topic_id: str, *options: str) -> int:
    return main([
        "--root", root, "--author", "human", "link", topic_id, *options,
    ])


def test_under_files_every_live_document(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    (vault / "sub").mkdir()
    (vault / "sub" / "b.md").write_text("b")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", vault.name) == 0
    assert sorted(_members(root, "t1", capsys)) == sorted([
        sha256_hex(b"a"),
        sha256_hex(b"b"),
    ])


def test_under_is_path_component_aware(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "taproot").mkdir()
    (vault / "taproot" / "a.md").write_text("a")
    (vault / "taproot_business").mkdir()
    (vault / "taproot_business" / "b.md").write_text("b")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", f"{vault.name}/taproot") == 0
    assert _members(root, "t1", capsys) == [sha256_hex(b"a")]


def test_multiple_selectors(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "one").mkdir()
    (vault / "one" / "a.md").write_text("a")
    (vault / "two").mkdir()
    (vault / "two" / "b.md").write_text("b")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(
        root,
        "t1",
        "--under", f"{vault.name}/one",
        "--under", f"{vault.name}/two",
    ) == 0
    assert sorted(_members(root, "t1", capsys)) == sorted([
        sha256_hex(b"a"),
        sha256_hex(b"b"),
    ])


def test_except_carves_out_a_subtree(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "agent_notes").mkdir()
    (vault / "agent_notes" / "root.md").write_text("root")
    (vault / "agent_notes" / "archive").mkdir()
    (vault / "agent_notes" / "archive" / "old.md").write_text("old")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(
        root,
        "t1",
        "--under", f"{vault.name}/agent_notes",
        "--except", f"{vault.name}/agent_notes/archive",
    ) == 0
    assert _members(root, "t1", capsys) == [sha256_hex(b"root")]


def test_rerun_is_a_no_op(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    assert _link_under(root, "t1", "--under", vault.name) == 0
    before = _fold(root, capsys)["seq"]

    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 0" in out
    assert "already filed 1" in out
    assert _fold(root, capsys)["seq"] == before


def test_version_chain_is_filed_once(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    first = sha256_hex(b"one")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    assert _link_under(root, "t1", "--under", vault.name) == 0
    assert _members(root, "t1", capsys) == [first]

    (vault / "a.md").write_text("two")
    second = sha256_hex(b"two")
    _sync(root, vault)
    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 0" in out
    assert "already filed 1" in out
    assert _members(root, "t1", capsys) == [first]

    assert main([
        "--root", root, "--author", "human", "unlink", "t1", first,
        "--reason", "replaced",
    ]) == 0
    assert _link_under(root, "t1", "--under", vault.name) == 0
    assert _members(root, "t1", capsys) == [second]


def test_duplicate_uris_share_one_membership(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a").mkdir()
    (vault / "a" / "x.md").write_text("same")
    (vault / "b").mkdir()
    (vault / "b" / "x.md").write_text("same")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 1" in out
    assert "duplicate digest 1" in out
    assert _members(root, "t1", capsys) == [sha256_hex(b"same")]

    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 0" in out
    assert "already filed 2" in out
    assert "duplicate digest 0" in out


def test_multiple_current_heads_are_skipped(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("one")
    _sync(root, vault)
    (vault / "a.md").write_text("two")
    _sync(root, vault, "--no-supersede")
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 0" in out
    assert "ambiguous 1" in out
    assert _members(root, "t1", capsys) == []


def test_closed_cycle_files_the_latest_arrival(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("A")
    _sync(root, vault)
    (vault / "a.md").write_text("B")
    _sync(root, vault)
    (vault / "a.md").write_text("A")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 1" in out
    assert "cyclic 1" in out
    assert _members(root, "t1", capsys) == [sha256_hex(b"A")]


def test_pre_d71_literal_uri_filing_is_already_filed(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    uri = f"{vault.name}/a.md"
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    contract = Contract(cas, log)
    result = contract.append(
        {
            "type": "fact-added",
            "payload": {
                "claim": membership_key("t1", uri),
                "kind": "membership",
                "value": uri,
            },
        },
        "human",
    )
    assert isinstance(result, Accept)
    log.close()
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 0" in out
    assert "already filed 1" in out
    assert _members(root, "t1", capsys) == [uri]


def test_unknown_topic_exits_two(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    before = _fold(root, capsys)["seq"]

    assert _link_under(root, "nope", "--under", vault.name) == 2
    assert _fold(root, capsys)["seq"] == before


def test_selector_combinations_are_refused(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(root, "t1") == 2
    assert _link_under(root, "t1", "deadbeef", "--under", vault.name) == 2
    assert _link_under(root, "t1", "deadbeef", "--dry-run") == 2
    assert _link_under(root, "t1", "--except", "x") == 2
    assert _link_under(root, "t1", "--under", "") == 2


def test_agent_bulk_is_refused(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    before = _fold(root, capsys)["seq"]

    code = main([
        "--root", root, "--author", "agent", "link", "t1", "--under", vault.name,
    ])
    err = capsys.readouterr().err
    assert code == 2
    assert "human/root only" in err
    assert _fold(root, capsys)["seq"] == before


def test_dry_run_writes_nothing(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    before = _fold(root, capsys)["seq"]

    assert _link_under(root, "t1", "--under", vault.name, "--dry-run") == 0
    out = capsys.readouterr().out
    assert "would link" in out
    assert "nothing committed" in out
    assert _fold(root, capsys)["seq"] == before


def test_a_selector_matching_nothing_exits_two(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", "nope") == 2
    err = capsys.readouterr().err
    assert "no live artifacts under nope" in err
    assert "no live artifacts under any --under selector" in err


def test_mixed_selectors_warn_but_link(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()

    assert _link_under(
        root, "t1", "--under", vault.name, "--under", "nope",
    ) == 0
    out = capsys.readouterr().out
    assert "linked 1" in out


def test_withdrawn_document_is_not_selected(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    (vault / "b.md").write_text("b")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    digest = sha256_hex(b"a")
    assert main([
        "--root", root, "--author", "human", "withdraw", digest, "--reason", "false",
    ]) == 0
    capsys.readouterr()

    assert _link_under(root, "t1", "--under", vault.name) == 0
    out = capsys.readouterr().out
    assert "linked 1" in out
    assert _members(root, "t1", capsys) == [sha256_hex(b"b")]


def test_bulk_appends_no_artifact_arrivals(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    capsys.readouterr()
    cas = CAS.local(Path(root) / "cas")
    log = Log(Path(root) / "log.db", cas)
    before = len(list(log.events()))

    assert _link_under(root, "t1", "--under", vault.name) == 0
    events = list(log.events())[before:]
    log.close()
    assert len(events) == 1
    assert str(events[0].type) == "fact-added"
    assert events[0].payload["kind"] == "membership"


def test_bulk_requires_an_author(tmp_path, capsys):
    root = _store(tmp_path)
    vault = tmp_path / "vault"
    vault.mkdir()
    (vault / "a.md").write_text("a")
    _sync(root, vault)
    _topic(root, "t1", "T1")
    before = _fold(root, capsys)["seq"]

    code = main(["--root", root, "link", "t1", "--under", vault.name])
    assert code == 2
    assert _fold(root, capsys)["seq"] == before
