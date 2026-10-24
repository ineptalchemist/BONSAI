"""Tests for the note-tracking verbs: track / untrack / refresh / tracked."""

import json

import pytest

from bonsai.cli import main
from bonsai.projection.fold import fold, tracked_facts
from bonsai.substrate.cas import CAS
from bonsai.substrate.log import Log
from bonsai.substrate.trunk import TrunkRegistry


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


@pytest.fixture()
def vault(xdg, tmp_path, capsys):
    assert main(["plant", "work"]) == 0
    root = tmp_path / "vault"
    root.mkdir()
    (root / "x.md").write_text("first version")
    assert main(["roots", "add", "vault", str(root)]) == 0
    capsys.readouterr()
    return root


def _folded():
    registry = TrunkRegistry.load()
    store = registry.get(registry.current)
    cas = CAS.local(store / "cas")
    log = Log(store / "log.db", cas)
    return fold(log), log


def test_track_arrives_and_marks(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    assert "tracked: vault/x.md (mirrored)" in capsys.readouterr().out

    folded, _log = _folded()
    tracked = tracked_facts(folded)
    assert set(tracked) == {"vault/x.md"}
    assert tracked["vault/x.md"].value is True
    assert len(folded.artifacts) == 1


def test_track_is_idempotent(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    capsys.readouterr()
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    assert "already tracked" in capsys.readouterr().out
    folded, _log = _folded()
    assert len(folded.artifacts) == 1


def test_agent_track_of_an_existing_document_is_a_proposal(vault, capsys):
    # a human puts the bytes in first, without tracking
    assert (
        main(
            [
                "--author",
                "human",
                "arrive",
                str(vault / "x.md"),
                "--uri",
                "vault/x.md",
            ]
        )
        == 0
    )
    capsys.readouterr()
    assert main(["--author", "agent", "track", "vault/x.md"]) == 1
    captured = capsys.readouterr()
    assert "approval-required" in captured.err
    assert "proposal" in captured.err
    folded, _log = _folded()
    assert tracked_facts(folded) == {}


def test_agent_cannot_track_a_new_file(vault, capsys):
    assert main(["--author", "agent", "track", str(vault / "x.md")]) == 2
    assert "agent may only track an existing document" in capsys.readouterr().err


def test_refresh_mirrors_a_changed_tracked_note(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    first = next(iter(_folded()[0].artifacts))
    (vault / "x.md").write_text("second version")
    capsys.readouterr()

    assert main(["--author", "system", "refresh"]) == 0
    assert "1 refreshed" in capsys.readouterr().out

    folded, _log = _folded()
    assert len(folded.artifacts) == 2
    assert folded.artifacts[first].current is False
    heads = [artifact for artifact in folded.artifacts.values() if artifact.current]
    assert len(heads) == 1
    assert heads[0].supersedes == first
    assert heads[0].kind.value == "note"  # inherited from the tracked version


def test_refresh_dry_run_commits_nothing(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    (vault / "x.md").write_text("second version")
    capsys.readouterr()

    assert main(["--author", "system", "refresh", "--dry-run"]) == 0
    assert "would refresh" in capsys.readouterr().out
    assert len(_folded()[0].artifacts) == 1


def test_refresh_reports_source_gone(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    (vault / "x.md").unlink()
    capsys.readouterr()

    assert main(["--author", "system", "refresh"]) == 0
    assert "source-gone" in capsys.readouterr().out


def test_refresh_reports_unresolvable(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    registry = TrunkRegistry.load()
    registry.roots.clear()
    registry.save()
    capsys.readouterr()

    assert main(["--author", "system", "refresh"]) == 0
    assert "unresolvable" in capsys.readouterr().out


def test_refresh_is_mechanically_authored(vault, capsys):
    """The mirror writes as `system`; an agent refresh is still only a proposal."""
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    (vault / "x.md").write_text("second version")
    capsys.readouterr()

    assert main(["--author", "agent", "refresh"]) == 1
    assert "approval-required" in capsys.readouterr().err
    # nothing was mirrored
    assert len(_folded()[0].artifacts) == 1


def test_untrack_stops_mirroring_and_keeps_versions(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    (vault / "x.md").write_text("second version")
    assert main(["--author", "system", "refresh"]) == 0
    capsys.readouterr()

    assert (
        main(["--author", "human", "untrack", "vault/x.md", "--reason", "false"])
        == 0
    )
    assert "untracked: vault/x.md" in capsys.readouterr().out

    folded, _log = _folded()
    assert tracked_facts(folded) == {}
    assert len(folded.artifacts) == 2  # versions stay live

    (vault / "x.md").write_text("third version")
    capsys.readouterr()
    assert main(["--author", "system", "refresh"]) == 0
    assert len(_folded()[0].artifacts) == 2  # no longer mirrored


def test_retrack_after_untrack(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    assert (
        main(["--author", "human", "untrack", "vault/x.md", "--reason", "false"])
        == 0
    )
    capsys.readouterr()
    assert main(["--author", "human", "track", "vault/x.md"]) == 0
    assert set(tracked_facts(_folded()[0])) == {"vault/x.md"}


def test_tracked_reports_current(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    capsys.readouterr()
    assert main(["tracked", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["tracked"]
    assert [(row["uri"], row["state"]) for row in rows] == [
        ("vault/x.md", "current")
    ]
    assert rows[0]["head"] and rows[0]["date"]


def test_tracked_reports_behind_without_writing(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    (vault / "x.md").write_text("edited, not yet mirrored")
    capsys.readouterr()
    assert main(["tracked"]) == 0
    out = capsys.readouterr().out
    assert "behind" in out and "vault/x.md" in out
    assert len(_folded()[0].artifacts) == 1  # the report never writes


def test_tracked_stale_filter(vault, capsys):
    (vault / "y.md").write_text("second note")
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    assert main(["--author", "human", "track", str(vault / "y.md")]) == 0
    (vault / "x.md").write_text("edited")
    capsys.readouterr()
    assert main(["tracked", "--stale", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["tracked"]
    assert [(row["uri"], row["state"]) for row in rows] == [("vault/x.md", "behind")]


def test_tracked_reports_source_gone_and_moved(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    (vault / "x.md").rename(vault / "y.md")
    capsys.readouterr()

    assert main(["tracked", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["tracked"]
    assert rows[0]["state"] == "source-gone"

    assert main(["tracked", "--deep", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["tracked"]
    assert rows[0]["state"] == "moved"
    assert rows[0]["path"].endswith("y.md")


def test_tracked_reports_unresolvable(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    registry = TrunkRegistry.load()
    registry.roots.clear()
    registry.save()
    capsys.readouterr()
    assert main(["tracked", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["tracked"]
    assert rows[0]["state"] == "unresolvable"


def test_tracked_reports_no_version(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    digest = next(iter(_folded()[0].artifacts))
    assert (
        main(["--author", "human", "withdraw", digest, "--reason", "false"]) == 0
    )
    capsys.readouterr()
    assert main(["tracked", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["tracked"]
    assert rows[0]["state"] == "no-version"


def test_tracked_with_nothing_tracked(vault, capsys):
    capsys.readouterr()
    assert main(["tracked"]) == 0
    assert "no tracked sources" in capsys.readouterr().out


def test_sync_preflight_commits_nothing_on_refusal(vault, capsys):
    (vault / "b.md").write_text("untracked")
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    (vault / "x.md").write_text("changed")
    capsys.readouterr()

    # `system` may mirror only the tracked file. The untracked one is refused,
    # so pre-flight must stop the whole batch before the first append.
    assert (
        main(
            [
                "--author",
                "system",
                "sync",
                str(vault),
                "--uri-prefix",
                "vault",
            ]
        )
        == 1
    )
    captured = capsys.readouterr()
    assert "nothing committed" in captured.err
    folded, _log = _folded()
    assert len(folded.artifacts) == 1  # x.md's original version only


def test_view_marks_a_tracked_artifact(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    capsys.readouterr()
    assert main(["view", "vault/x.md"]) == 0
    assert "tracked: yes" in capsys.readouterr().out

    assert main(["view", "vault/x.md", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["tracked"] is True


def test_view_does_not_mark_an_untracked_artifact(vault, capsys):
    assert (
        main(
            [
                "--author",
                "human",
                "arrive",
                str(vault / "x.md"),
                "--uri",
                "vault/x.md",
            ]
        )
        == 0
    )
    capsys.readouterr()
    assert main(["view", "vault/x.md"]) == 0
    assert "tracked: yes" not in capsys.readouterr().out

    assert main(["view", "vault/x.md", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["tracked"] is False


def test_untrack_requires_a_reason(vault):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    with pytest.raises(SystemExit) as exit_info:
        main(["--author", "human", "untrack", "vault/x.md"])
    assert exit_info.value.code == 2


def test_agent_untrack_is_forbidden(vault, capsys):
    assert main(["--author", "human", "track", str(vault / "x.md")]) == 0
    capsys.readouterr()
    assert (
        main(["--author", "agent", "untrack", "vault/x.md", "--reason", "false"])
        == 1
    )
    assert "forbidden" in capsys.readouterr().err
    assert set(tracked_facts(_folded()[0])) == {"vault/x.md"}
