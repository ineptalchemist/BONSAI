"""Tests for trunk management: named, fully independent stores."""

import json
import shutil
from pathlib import Path

import pytest

from bonsai.cli import main
from bonsai.substrate.trunk import (
    TrunkError,
    TrunkRegistry,
    path_for_uri,
    uri_for_path,
    valid_name,
    valid_root_label,
)


@pytest.fixture()
def xdg(tmp_path, monkeypatch):
    """A throwaway config + data home, and no ambient BONSAI_* variables."""
    config = tmp_path / "config"
    data = tmp_path / "data"
    monkeypatch.setenv("XDG_CONFIG_HOME", str(config))
    monkeypatch.setenv("XDG_DATA_HOME", str(data))
    monkeypatch.delenv("BONSAI_ROOT", raising=False)
    monkeypatch.delenv("BONSAI_TRUNK", raising=False)
    return config, data


def _registry() -> TrunkRegistry:
    return TrunkRegistry.load()


def test_valid_name():
    assert valid_name("work")
    assert valid_name("work-2.1")
    assert not valid_name("")
    assert not valid_name("../escape")
    assert not valid_name("has space")


def test_registry_roundtrip(tmp_path):
    reg = TrunkRegistry(tmp_path / "trunks.json")
    reg.add("work", Path("/tmp/work"))
    reg.current = "work"
    reg.save()

    loaded = TrunkRegistry.load(tmp_path / "trunks.json")
    assert loaded.current == "work"
    assert loaded.get("work") == Path("/tmp/work")
    assert loaded.remove("work") == Path("/tmp/work")
    assert loaded.current is None


def test_valid_root_label():
    assert valid_root_label("notes_directory")
    assert valid_root_label("work.2")
    assert not valid_root_label("")
    assert not valid_root_label("a/b")
    assert not valid_root_label("..")
    assert not valid_root_label("has space")


def test_registry_roots_roundtrip(tmp_path):
    reg = TrunkRegistry(tmp_path / "trunks.json")
    reg.add("work", Path("/tmp/work"))
    reg.add_root("work", "notes", Path("/home/oca/notes"))
    reg.save()

    loaded = TrunkRegistry.load(tmp_path / "trunks.json")
    assert loaded.roots_for("work") == {"notes": Path("/home/oca/notes")}
    assert loaded.roots_for("personal") == {}
    loaded.remove("work")
    assert loaded.roots == {}


def test_registry_rejects_malformed_roots(tmp_path):
    path = tmp_path / "trunks.json"
    path.write_text(json.dumps({"roots": {"work": "oops"}}), encoding="utf-8")
    with pytest.raises(TrunkError):
        TrunkRegistry.load(path)
    path.write_text(json.dumps({"roots": {"work": {"x": 1}}}), encoding="utf-8")
    with pytest.raises(TrunkError):
        TrunkRegistry.load(path)


def test_uri_for_path_resolves_the_longest_root(tmp_path):
    notes = tmp_path / "notes"
    sub = notes / "sub"
    sub.mkdir(parents=True)
    target = sub / "x.md"
    target.write_text("x")
    roots = {"notes": notes, "nested": sub}
    assert uri_for_path(target, roots) == ("nested", "nested/x.md")
    assert uri_for_path(notes / "y.md", {"notes": notes}) == ("notes", "notes/y.md")
    assert uri_for_path(notes, {"notes": notes}) == ("notes", "notes")
    assert uri_for_path(tmp_path / "elsewhere.md", {"notes": notes}) is None


def test_path_for_uri_roundtrips_and_refuses_unregistered(tmp_path):
    notes = tmp_path / "notes"
    notes.mkdir()
    target = notes / "x.md"
    target.write_text("x")
    roots = {"notes": notes}
    assert path_for_uri("notes/x.md", roots) == target.resolve()
    assert path_for_uri("other/x.md", roots) is None
    assert path_for_uri("notes", roots) is None
    # a `..` escape is refused
    assert path_for_uri("notes/../secret.md", roots) is None


def test_roots_add_and_list(xdg, tmp_path, capsys):
    assert main(["plant", "work"]) == 0
    source = tmp_path / "vault"
    source.mkdir()
    capsys.readouterr()
    assert main(["roots", "add", "vault", str(source)]) == 0
    assert "root 'vault'" in capsys.readouterr().out
    assert main(["roots", "--json"]) == 0
    assert json.loads(capsys.readouterr().out) == {"vault": str(source.resolve())}


def test_roots_add_validation(xdg, tmp_path, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["roots", "add", "a/b", str(tmp_path)]) == 2
    assert main(["roots", "add", "vault", "relative"]) == 2
    assert main(["roots", "add", "vault", str(tmp_path / "missing")]) == 2


def test_roots_add_duplicate_label_refused(xdg, tmp_path, capsys):
    assert main(["plant", "work"]) == 0
    one = tmp_path / "one"
    two = tmp_path / "two"
    one.mkdir()
    two.mkdir()
    assert main(["roots", "add", "vault", str(one)]) == 0
    assert main(["roots", "add", "vault", str(two)]) == 2
    assert "already has root" in capsys.readouterr().err


def test_roots_requires_a_trunk(xdg, capsys):
    # no Trunk at all → usage error, not a silent ~/.bonsai fallback
    assert main(["roots"]) == 2
    assert "no current Trunk" in capsys.readouterr().err


def test_roots_refuses_root_flag(xdg, tmp_path, capsys):
    # roots are keyed by Trunk name; a bare --root store has no name to key by
    assert main(["plant", "work"]) == 0
    assert main(["--root", str(tmp_path / "store"), "roots"]) == 2
    assert "per Trunk" in capsys.readouterr().err


def test_roots_honours_bonsai_trunk(xdg, tmp_path, monkeypatch, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "personal"]) == 0
    source = tmp_path / "vault"
    source.mkdir()
    capsys.readouterr()
    monkeypatch.setenv("BONSAI_TRUNK", "work")
    assert main(["roots", "add", "vault", str(source)]) == 0
    assert _registry().roots_for("work") == {"vault": source.resolve()}
    assert _registry().roots_for("personal") == {}


def test_plant_creates_and_climbs(xdg, capsys):
    assert main(["plant", "work"]) == 0
    out = capsys.readouterr().out
    assert "planted 'work'" in out
    assert "climbed into 'work'" in out

    _config, data = xdg
    registry = _registry()
    path = registry.get("work")
    assert path == data / "bonsai" / "work"
    assert path.is_dir()
    assert (path / "log.db").exists()
    assert registry.current == "work"


def test_plant_duplicate_is_usage_error(xdg, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "work"]) == 2
    assert "already registered" in capsys.readouterr().err


def test_plant_custom_path(xdg, tmp_path):
    target = tmp_path / "elsewhere"
    assert main(["plant", "work", "--path", str(target)]) == 0
    assert (target / "log.db").exists()
    assert _registry().get("work") == target.resolve()


def test_plant_relative_path_is_stored_absolute(xdg, tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    assert main(["plant", "work", "--path", "rel"]) == 0
    stored = _registry().get("work")
    assert stored.is_absolute()
    assert (stored / "log.db").exists()


def test_plant_on_existing_file_is_clean_error(xdg, tmp_path, capsys):
    blocker = tmp_path / "not-a-dir"
    blocker.write_text("")
    assert main(["plant", "work", "--path", str(blocker)]) == 2
    assert "cannot create a store" in capsys.readouterr().err
    assert _registry().get("work") is None


def test_chop_non_current_does_not_say_now_in(xdg, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "personal"]) == 0
    assert main(["climb", "work"]) == 0
    capsys.readouterr()
    assert main(["chop", "personal"]) == 0
    out = capsys.readouterr().out
    assert "chopped 'personal'" in out
    assert "now in" not in out
    assert _registry().current == "work"


def test_save_unwritable_parent_raises_trunk_error(tmp_path):
    blocker = tmp_path / "blocker"
    blocker.write_text("")
    reg = TrunkRegistry(blocker / "trunks.json")
    reg.add("x", Path("/tmp/x"))
    with pytest.raises(TrunkError):
        reg.save()


def test_climb_switches_current(xdg):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "personal"]) == 0
    assert _registry().current == "personal"
    assert main(["climb", "work"]) == 0
    assert _registry().current == "work"


def test_climb_lists_with_current_marked(xdg, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "personal"]) == 0
    capsys.readouterr()
    assert main(["climb"]) == 0
    out = capsys.readouterr().out
    assert "personal" in out and "work" in out
    assert "* personal" in out


def test_climb_json(xdg, capsys):
    assert main(["plant", "work"]) == 0
    capsys.readouterr()
    assert main(["climb", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["current"] == "work"
    assert payload["trunks"] == [
        {"name": "work", "path": payload["trunks"][0]["path"], "current": True, "exists": True}
    ]


def test_climb_unknown_is_usage_error(xdg, capsys):
    assert main(["climb", "nope"]) == 2
    assert "no Trunk named" in capsys.readouterr().err


def test_store_isolation(xdg, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "personal"]) == 0
    capsys.readouterr()

    # current is personal
    assert main(["--author", "human", "believe", "personal claim"]) == 0
    assert main(["--trunk", "work", "--author", "human", "believe", "work claim"]) == 0
    capsys.readouterr()

    assert main(["--trunk", "work", "search", "claim", "--json"]) == 0
    work = json.loads(capsys.readouterr().out)["results"]
    assert [row["snippet"] for row in work] == ["work claim"]

    assert main(["search", "claim", "--json"]) == 0
    personal = json.loads(capsys.readouterr().out)["results"]
    assert [row["snippet"] for row in personal] == ["personal claim"]


def test_chop_unregisters_without_deleting(xdg):
    assert main(["plant", "work"]) == 0
    path = _registry().get("work")
    assert main(["chop", "work"]) == 0
    assert _registry().get("work") is None
    assert path.exists()


def test_chop_delete_removes_store(xdg):
    assert main(["plant", "work"]) == 0
    path = _registry().get("work")
    assert main(["chop", "work", "--delete", "--force"]) == 0
    assert not path.exists()


def test_chop_delete_requires_force(xdg, capsys):
    assert main(["plant", "work"]) == 0
    path = _registry().get("work")
    capsys.readouterr()

    assert main(["chop", "work", "--delete"]) == 2
    captured = capsys.readouterr()
    assert "will permanently delete" in captured.out
    assert "pass --force" in captured.err
    # nothing was removed or unregistered
    assert path.exists()
    assert _registry().get("work") == path


def test_force_requires_delete(xdg, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["chop", "work", "--force"]) == 2
    assert "--force requires --delete" in capsys.readouterr().err


def test_chop_current_hands_off(xdg, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "personal"]) == 0
    assert main(["chop", "personal"]) == 0
    assert _registry().current == "work"
    assert "now in 'work'" in capsys.readouterr().out


def test_trunk_flag_and_env(xdg, capsys, monkeypatch):
    assert main(["plant", "work"]) == 0
    assert main(["plant", "personal"]) == 0
    capsys.readouterr()

    assert main(["--trunk", "work", "--author", "human", "believe", "via flag"]) == 0
    monkeypatch.setenv("BONSAI_TRUNK", "work")
    assert main(["--author", "human", "believe", "via env"]) == 0
    capsys.readouterr()

    assert main(["--trunk", "work", "search", "via", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["results"]) == 2
    assert main(["--trunk", "personal", "search", "via", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["results"] == []


def test_root_and_trunk_together_refused(xdg, tmp_path, capsys):
    assert main(["plant", "work"]) == 0
    assert main(["--root", str(tmp_path / "other"), "--trunk", "work", "init"]) == 2
    assert "not both" in capsys.readouterr().err


def test_unknown_trunk_refused(xdg, capsys):
    assert main(["--trunk", "nope", "fold"]) == 2
    assert "no Trunk named" in capsys.readouterr().err


@pytest.mark.parametrize("command", [["plant", "foo"], ["climb"], ["chop", "x"]])
def test_trunk_flag_rejected_on_management_commands(xdg, capsys, command):
    assert main(["--trunk", "work", *command]) == 2
    assert "--trunk" in capsys.readouterr().err


def test_climb_missing_shows_hint(xdg, capsys):
    assert main(["plant", "work"]) == 0
    shutil.rmtree(_registry().get("work"))
    assert main(["climb"]) == 0
    out = capsys.readouterr().out
    assert "(missing)" in out
    assert "chop" in out


def test_chop_delete_symlink_refused(xdg, tmp_path, capsys):
    assert main(["plant", "work"]) == 0
    store = _registry().get("work")
    link = tmp_path / "link-store"
    link.symlink_to(store)
    registry = _registry()
    registry.add("link", link)
    registry.save()

    assert main(["chop", "link", "--delete"]) == 2
    assert "symlink" in capsys.readouterr().err
    assert store.exists()  # the real store survives


def test_load_rejects_malformed_registry(tmp_path):
    path = tmp_path / "trunks.json"

    path.write_text(json.dumps({"trunks": {"work": 123}}), encoding="utf-8")
    with pytest.raises(TrunkError):
        TrunkRegistry.load(path)

    path.write_text(json.dumps({"trunks": "oops"}), encoding="utf-8")
    with pytest.raises(TrunkError):
        TrunkRegistry.load(path)

    path.write_text(json.dumps([1, 2, 3]), encoding="utf-8")
    with pytest.raises(TrunkError):
        TrunkRegistry.load(path)


def test_chop_last_trunk_warns_fallback(xdg, capsys):
    assert main(["plant", "work"]) == 0
    capsys.readouterr()
    assert main(["chop", "work"]) == 0
    out = capsys.readouterr().out
    assert "default store" in out
    assert _registry().current is None
