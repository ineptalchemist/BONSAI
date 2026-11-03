"""Provenance: origin/authority, co-authorship, batch approval, and their reads."""

import json
from pathlib import Path

import pytest

from bonsai.cli import main
from bonsai.projection.batch import batch_token
from bonsai.projection.checkpoint import (
    load_checkpoint,
    save_checkpoint,
    verify_checkpoint,
)
from bonsai.projection.conventions import check
from bonsai.projection.fold import fact_provenance_key, fold, membership_key
from bonsai.substrate.cas import CAS
from bonsai.substrate.events import FactKind, RejectReason
from bonsai.substrate.identity import canonical_json, claim_id
from bonsai.substrate.log import Accept, Log, Reject


def _arrive(
    log: Log,
    cas,
    data: bytes,
    *,
    author: str = "human",
    uri: str | None = None,
    kind: str | None = None,
    supersedes: str | None = None,
):
    digest = cas.put(data)
    payload: dict = {"sha256": digest}
    if uri is not None:
        payload["source_uri"] = uri
    if kind is not None:
        payload["kind"] = kind
    if supersedes is not None:
        payload["supersedes"] = supersedes
    return digest, log.append({"type": "artifact-arrived", "payload": payload}, author)


def _propose(
    log: Log,
    cas,
    data: bytes,
    *,
    uri: str | None = None,
    kind: str | None = None,
    supersedes: str | None = None,
):
    """Submit an agent artifact write; assert it became an approval-required proposal."""
    digest = cas.put(data)
    payload: dict = {"sha256": digest}
    if uri is not None:
        payload["source_uri"] = uri
    if kind is not None:
        payload["kind"] = kind
    if supersedes is not None:
        payload["supersedes"] = supersedes
    result = log.append({"type": "artifact-arrived", "payload": payload}, "agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_REQUIRED
    assert result.proposal is not None
    return digest, result.proposal


def _approve(
    log: Log,
    proposal: str,
    event: str,
    *,
    author: str = "human",
    role: str | None = None,
    **extra,
):
    payload: dict = {"proposal": proposal, "event": event}
    if role is not None:
        payload["role"] = role
    payload.update(extra)
    return log.append({"type": "approval", "payload": payload}, author)


def _provenance(log: Log, digest: str):
    return fold(log).provenance[f"artifact:{digest}"]


# ------------------------------------------------------------------ validation


def test_approval_refuses_unknown_keys():
    from bonsai.substrate.events import validate_event

    errors = validate_event(
        "approval",
        {"proposal": "0" * 64, "event": "1" * 64, "origin": "human"},
    )
    assert any("unexpected key" in error.message for error in errors)


def test_approval_requires_batch_and_size_together():
    from bonsai.substrate.events import validate_event

    errors = validate_event(
        "approval", {"proposal": "0" * 64, "event": "1" * 64, "batch": "2" * 64}
    )
    assert any("together" in error.message for error in errors)


def test_approval_note_is_capped():
    from bonsai.substrate.events import NOTE_MAX, validate_event

    errors = validate_event(
        "approval",
        {
            "proposal": "0" * 64,
            "event": "1" * 64,
            "note": "x" * (NOTE_MAX + 1),
        },
    )
    assert any("at most" in error.message for error in errors)
    assert validate_event(
        "approval",
        {"proposal": "0" * 64, "event": "1" * 64, "note": "x" * NOTE_MAX},
    ) == []


def test_approval_role_vocabulary():
    from bonsai.substrate.events import validate_event

    assert validate_event(
        "approval",
        {"proposal": "0" * 64, "event": "1" * 64, "role": "coauthor"},
    ) == []
    errors = validate_event(
        "approval",
        {"proposal": "0" * 64, "event": "1" * 64, "role": "author"},
    )
    assert errors


# ------------------------------------------------------------------------ gate


def test_coauthor_artifact_approval(log, cas):
    _draft, proposal = _propose(log, cas, b"draft", uri="doc.md", kind="note")
    edited, accepted = _arrive(
        log, cas, b"edited", uri="doc.md", kind="note", author="human"
    )
    assert isinstance(accepted, Accept)

    result = _approve(log, proposal, accepted.event.hash, role="coauthor")
    assert isinstance(result, Accept)
    prov = _provenance(log, edited)
    assert prov.origin == "co-authored"
    assert prov.authority == "human"
    assert prov.role == "coauthor"
    assert prov.approved_by == "human"
    assert prov.proposal == proposal


def test_coauthor_requires_a_real_edit(log, cas):
    draft, proposal = _propose(log, cas, b"same", uri="doc.md")
    accepted_digest, accepted = _arrive(
        log, cas, b"same", uri="doc.md", author="human"
    )
    assert accepted_digest == draft
    result = _approve(log, proposal, accepted.event.hash, role="coauthor")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_EVENT_INVALID
    assert "must change the content" in (result.detail or "")


def test_coauthor_identity_mismatch_refused(log, cas):
    _draft, proposal = _propose(log, cas, b"draft", uri="doc.md")
    _digest, accepted = _arrive(log, cas, b"other", uri="different.md", author="human")
    result = _approve(log, proposal, accepted.event.hash, role="coauthor")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_EVENT_INVALID


def test_coauthor_type_mismatch_refused(log, cas):
    _draft, proposal = _propose(log, cas, b"draft", uri="doc.md")
    belief = cas.put(b"a claim")
    accepted = log.append(
        {"type": "belief-added", "payload": {"sha256": belief}}, "human"
    )
    assert isinstance(accepted, Accept)
    result = _approve(log, proposal, accepted.event.hash, role="coauthor")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_EVENT_INVALID


def test_rekind_cannot_be_coauthored(log, cas):
    digest = cas.put(b"bytes")
    proposed = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest, "kind": "note"}},
        "agent",
    )
    assert isinstance(proposed, Reject)
    accepted = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest, "kind": "decision"}},
        "human",
    )
    assert isinstance(accepted, Accept)
    result = _approve(log, proposed.proposal, accepted.event.hash, role="coauthor")
    assert isinstance(result, Reject)
    assert "rekind" in (result.detail or "")


def test_second_approval_of_one_event_refused(log, cas):
    draft, first = _propose(log, cas, b"draft")
    # A second submission of the same event, before the acceptance, so the
    # accepted event is later than both proposals.
    second = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": draft}}, "agent"
    )
    assert isinstance(second, Reject) and second.proposal is not None
    _digest, accepted = _arrive(log, cas, b"draft", author="human")

    assert isinstance(_approve(log, first, accepted.event.hash), Accept)
    result = _approve(log, second.proposal, accepted.event.hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_EVENT_CLAIMED


def test_empty_source_uri_cannot_be_coauthored(log, cas):
    digest = cas.put(b"draft")
    proposed = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": digest, "source_uri": ""},
        },
        "agent",
    )
    assert isinstance(proposed, Reject) and proposed.proposal is not None
    edited = cas.put(b"edited")
    accepted = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": edited, "source_uri": ""},
        },
        "human",
    )
    assert isinstance(accepted, Accept)
    result = _approve(log, proposed.proposal, accepted.event.hash, role="coauthor")
    assert isinstance(result, Reject)
    assert "rekind" in (result.detail or "")


def test_record_refusal_only_accepts_approval_preflights(log, cas):
    recorded = log.record_refusal(
        {"type": "approval", "payload": {"proposal": "0" * 64}},
        "human",
        RejectReason.APPROVAL_LINEAGE_STALE,
    )
    assert recorded.proposal is not None
    with pytest.raises(ValueError):
        log.record_refusal(
            {"type": "approval", "payload": {"proposal": "0" * 64}},
            "human",
            RejectReason.APPROVAL_REQUIRED,
        )
    with pytest.raises(ValueError):
        log.record_refusal(
            {"type": "artifact-arrived", "payload": {"sha256": "0" * 64}},
            "human",
            RejectReason.APPROVAL_LINEAGE_STALE,
        )


def test_check_reports_a_duplicate_document_head(log, cas):
    _arrive(log, cas, b"one", uri="doc.md", author="human")
    _arrive(log, cas, b"two", uri="doc.md", author="human")
    findings = check(fold(log))
    assert any(finding.code == "document-fork" for finding in findings)


def test_no_supersedes_proposal_is_stale_when_the_document_appeared(log, cas):
    # The agent proposes a new document; no head exists yet, so no supersedes.
    _draft, proposal = _propose(log, cas, b"v1 draft", uri="doc.md")
    # A human lands a version after the proposal.
    _arrive(log, cas, b"v2 human", uri="doc.md", author="human")
    _accepted, accepted = _arrive(
        log, cas, b"v1 draft", uri="doc.md", author="human"
    )

    result = _approve(log, proposal, accepted.event.hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_LINEAGE_STALE
    assert "gained a version" in (result.detail or "")


def test_no_supersede_opt_out_against_an_older_head_is_approvable(log, cas):
    # A head exists before the proposal; the omission is the human's choice.
    _arrive(log, cas, b"v1", uri="doc.md", author="human")
    _draft, proposal = _propose(log, cas, b"v2 draft", uri="doc.md")
    _accepted, accepted = _arrive(
        log, cas, b"v2 draft", uri="doc.md", author="human"
    )

    result = _approve(log, proposal, accepted.event.hash)
    assert isinstance(result, Accept)
    # The explicit opt-out forked the document, and `check` says so.
    assert any(
        finding.code == "document-fork" for finding in check(fold(log))
    )


def test_duplicate_successor_version_is_not_a_fork(log, cas):
    """A second live arrival of the same bytes is one version, not two heads."""
    first, _ = _arrive(log, cas, b"v1", uri="doc.md", author="human")
    _arrive(log, cas, b"v2", uri="doc.md", supersedes=first, author="human")
    _arrive(log, cas, b"v2", uri="doc.md", supersedes=first, author="human")
    _draft, proposal = _propose(log, cas, b"v2", uri="doc.md", supersedes=first)
    _digest, accepted = _arrive(
        log, cas, b"v2", uri="doc.md", supersedes=first, author="human"
    )

    result = _approve(log, proposal, accepted.event.hash)
    assert isinstance(result, Accept)


def test_stale_supersedes_refused(log, cas):
    first, _ = _arrive(log, cas, b"v1", uri="doc.md", author="human")
    _draft, proposal = _propose(log, cas, b"v2", uri="doc.md", supersedes=first)
    _third, _ = _arrive(log, cas, b"v3", uri="doc.md", supersedes=first, author="human")
    _accepted, accepted = _arrive(
        log, cas, b"v2", uri="doc.md", supersedes=first, author="human"
    )
    assert isinstance(accepted, Accept)

    result = _approve(log, proposal, accepted.event.hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_LINEAGE_STALE


# ------------------------------------------------------------------------ fold


def test_human_direct_provenance(log, cas):
    digest, _ = _arrive(log, cas, b"human text")
    prov = _provenance(log, digest)
    assert prov.origin == "human"
    assert prov.authority == "human"
    assert prov.approved_by is None


def test_root_direct_provenance(log, cas):
    digest, _ = _arrive(log, cas, b"root text", author="root")
    prov = _provenance(log, digest)
    assert prov.origin == "human"
    assert prov.authority == "root"


def test_agent_direct_provenance_first_party(log, cas):
    assert isinstance(
        log.append(
            {"type": "policy-set", "payload": {"agent": "first-party"}}, "human"
        ),
        Accept,
    )
    digest, result = _arrive(log, cas, b"agent text", author="agent")
    assert isinstance(result, Accept)
    prov = _provenance(log, digest)
    assert prov.origin == "agent"
    assert prov.authority == "direct"


def test_agent_approved_provenance(log, cas):
    draft, proposal = _propose(log, cas, b"draft")
    _digest, accepted = _arrive(log, cas, b"draft", author="human")
    assert isinstance(_approve(log, proposal, accepted.event.hash), Accept)
    prov = _provenance(log, draft)
    assert prov.origin == "agent"
    assert prov.authority == "human"
    assert prov.approved_by == "human"
    assert prov.proposal == proposal


def test_system_mirror_provenance(log, cas):
    first, _ = _arrive(log, cas, b"v1", uri="doc.md", author="human")
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {"claim": "doc.md", "kind": "track", "value": True},
            },
            "human",
        ),
        Accept,
    )
    second, result = _arrive(
        log, cas, b"v2", uri="doc.md", supersedes=first, author="system"
    )
    assert isinstance(result, Accept)
    prov = _provenance(log, second)
    assert prov.origin == "system"
    assert prov.authority == "none"


def test_fact_provenance_keyed_by_kind(log, cas):
    artifact, _ = _arrive(log, cas, b"evidence", kind="source", author="human")
    span = {"hash": artifact, "offset": 0, "length": 4}
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {"claim": "k", "kind": "value", "value": "v", "cites": [span]},
            },
            "human",
        ),
        Accept,
    )
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {
                    "claim": "k",
                    "kind": "choice",
                    "value": "c",
                    "reasonText": "because",
                },
            },
            "human",
        ),
        Accept,
    )
    provenance = fold(log).provenance
    value_key = fact_provenance_key(FactKind.VALUE, claim_id("k"))
    choice_key = fact_provenance_key(FactKind.CHOICE, claim_id("k"))
    assert value_key in provenance and choice_key in provenance


def test_organizational_facts_keep_author_only(log, cas):
    assert isinstance(
        log.append({"type": "topic-create", "payload": {"id": "t1"}}, "human"),
        Accept,
    )
    assert isinstance(
        log.append(
            {
                "type": "fact-added",
                "payload": {
                    "claim": membership_key("t1", "x"),
                    "kind": "membership",
                    "value": "x",
                },
            },
            "human",
        ),
        Accept,
    )
    provenance = fold(log).provenance
    assert not any(key.startswith("fact:membership:") for key in provenance)
    assert not any(key.startswith("fact:name:") for key in provenance)
    assert not any(key.startswith("fact:track:") for key in provenance)


def test_provenance_follows_the_fold_event_not_the_digest(log, cas):
    draft, proposal = _propose(log, cas, b"bytes", uri="doc.md")
    _digest, accepted = _arrive(log, cas, b"bytes", uri="doc.md", author="human")
    assert isinstance(_approve(log, proposal, accepted.event.hash), Accept)

    assert isinstance(
        log.append(
            {
                "type": "withdraw",
                "payload": {"target": accepted.event.hash, "reason": "replaced"},
            },
            "human",
        ),
        Accept,
    )
    _digest, again = _arrive(log, cas, b"bytes", uri="doc.md", author="human")
    assert isinstance(again, Accept)

    prov = _provenance(log, draft)
    assert prov.origin == "human"
    assert prov.approved_by is None


def test_checkpoint_round_trips_provenance(log, cas):
    _draft, proposal = _propose(log, cas, b"draft", uri="doc.md")
    _digest, accepted = _arrive(log, cas, b"draft", uri="doc.md", author="human")
    assert isinstance(_approve(log, proposal, accepted.event.hash), Accept)

    folded = fold(log)
    data = save_checkpoint(folded, log.head().hash)
    assert load_checkpoint(data) == folded
    assert verify_checkpoint(data, log) is True


def test_prechange_checkpoint_without_provenance_fails_verify(log, cas):
    _draft, proposal = _propose(log, cas, b"draft")
    _digest, accepted = _arrive(log, cas, b"draft", author="human")
    assert isinstance(_approve(log, proposal, accepted.event.hash), Accept)

    folded = fold(log)
    document = json.loads(save_checkpoint(folded, log.head().hash))
    document["fold"].pop("provenance", None)
    assert verify_checkpoint(canonical_json(document), log) is False


# ------------------------------------------------------------------------- CLI


def _store(tmp_path):
    return str(tmp_path / "store")


def _open_store(root: str) -> Log:
    return Log(Path(root) / "log.db", CAS.local(Path(root) / "cas"))


def _tree(tmp_path, names: dict[str, str]):
    tree = tmp_path / "tree"
    tree.mkdir()
    for name, text in names.items():
        (tree / name).write_text(text)
    return tree


def test_cli_sync_propose_and_batch(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "alpha\n", "b.md": "beta\n"})
    assert main(["--root", root, "init"]) == 0

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    out = capsys.readouterr().out
    assert "2 proposals recorded" in out
    assert "2 blobs cached" in out

    assert main(["--root", root, "queue", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["proposals"]
    assert len(rows) == 2 and all(row["status"] == "pending" for row in rows)

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--dry-run",
            ]
        )
        == 0
    )
    out = capsys.readouterr().out
    token = out.split("batch token: ")[1].split()[0]
    assert "--plan " + token in out

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--plan",
                "0" * 64,
            ]
        )
        == 2
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--plan",
                token,
            ]
        )
        == 0
    )
    assert "approved 2 of 2" in capsys.readouterr().out

    assert main(["--root", root, "view", "tree/a.md", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["origin"] == "agent"
    assert payload["authority"] == "human"
    assert payload["approved_by"] == "human"
    assert payload["batch"] == token
    assert payload["batch_size"] == 2


def test_cli_sync_propose_requires_agent_and_suggestions(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "alpha\n"})
    assert main(["--root", root, "init"]) == 0

    assert (
        main(["--root", root, "--author", "human", "sync", str(tree), "--propose"])
        == 2
    )
    assert "requires --author agent" in capsys.readouterr().err

    assert (
        main(
            ["--root", root, "--author", "human", "policy", "--set", "first-party"]
        )
        == 0
    )
    capsys.readouterr()
    assert (
        main(["--root", root, "--author", "agent", "sync", str(tree), "--propose"])
        == 2
    )
    assert "suggestions" in capsys.readouterr().err


def test_cli_agent_bulk_sync_refused(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "alpha\n"})
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "agent", "sync", str(tree)]) == 2
    assert "use --propose" in capsys.readouterr().err


def test_cli_agent_value_fact_proposal_and_approval(tmp_path, capsys):
    root = _store(tmp_path)
    evidence = tmp_path / "evidence.md"
    evidence.write_text("evidence\n")
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "arrive",
                str(evidence),
                "--uri",
                "evidence.md",
                "--kind",
                "source",
            ]
        )
        == 0
    )
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    digest = next(iter(json.loads(capsys.readouterr().out)["artifacts"]))

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "fact",
                "boot.loader",
                "value",
                "systemd-boot",
                "--cite",
                f"{digest}:0:4",
            ]
        )
        == 1
    )
    assert "approval-required" in capsys.readouterr().err

    assert main(["--root", root, "queue", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["proposals"]
    assert len(rows) == 1
    assert rows[0]["proposed"] == "fact-added"

    assert main(["--root", root, "--author", "human", "approve", "--last"]) == 0
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "view",
                "boot.loader",
                "--type",
                "fact",
                "--fact-kind",
                "value",
                "--json",
            ]
        )
        == 0
    )
    payload = json.loads(capsys.readouterr().out)
    assert payload["kind"] == "value"
    assert payload["origin"] == "agent"
    assert payload["authority"] == "human"
    assert payload["approved_by"] == "human"
    assert payload["cites"]


def test_cli_agent_value_fact_requires_a_cite(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    assert (
        main(["--root", root, "--author", "agent", "fact", "k", "value", "v"])
        == 1
    )
    assert "fact-value-requires-cites" in capsys.readouterr().err
    assert main(["--root", root, "queue", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["proposals"] == []


def test_cli_approve_edit_artifact(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "draft body\n"})
    edited = tmp_path / "edited.md"
    edited.write_text("edited body with more detail\n")
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--uri",
                "tree/a.md",
                "--edit",
                str(edited),
                "--note",
                "tightened the opening",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "view", "tree/a.md", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["origin"] == "co-authored"
    assert payload["authority"] == "human"
    assert payload["role"] == "coauthor"
    assert payload["note"] == "tightened the opening"

    assert main(["--root", root, "view", "tree/a.md"]) == 0
    text = capsys.readouterr().out
    assert "co-authored, human-approved" in text
    assert "tightened the opening" in text


def test_cli_approve_edit_identical_refused(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "same body\n"})
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--uri",
                "tree/a.md",
                "--edit",
                str(tree / "a.md"),
            ]
        )
        == 2
    )
    assert "identical" in capsys.readouterr().err

    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["artifacts"] == {}


def _propose_choice(root, claim="boot.loader", value="systemd-boot", reason="simpler"):
    code = main(
        [
            "--root", root, "--author", "agent", "fact",
            claim, "choice", value, "--reason", reason,
        ]
    )
    assert code == 1


def test_cli_approve_edit_choice_fact(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    _propose_choice(root)
    capsys.readouterr()
    edited = tmp_path / "edited.json"
    edited.write_text(json.dumps({"value": "grub", "reasonText": "legacy MBR needed"}))
    assert (
        main(
            [
                "--root", root, "--author", "human", "approve",
                "--last", "--edit", str(edited),
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "view", "boot.loader", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["origin"] == "co-authored"
    assert payload["authority"] == "human"
    assert payload["role"] == "coauthor"
    assert payload["value"] == "grub"
    assert payload["reasonText"] == "legacy MBR needed"


def test_cli_approve_edit_value_fact(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    doc = tmp_path / "doc.md"
    doc.write_text("evidence body\n")
    assert main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "doc.md"]) == 0
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    digest = next(iter(json.loads(capsys.readouterr().out)["artifacts"]))
    assert (
        main(
            [
                "--root", root, "--author", "agent", "fact",
                "paper.model", "value", "old", "--cite", digest,
            ]
        )
        == 1
    )
    capsys.readouterr()
    edited = tmp_path / "edited.json"
    edited.write_text(
        json.dumps({"value": "new", "cites": [{"hash": digest, "offset": 0, "length": 14}]})
    )
    assert (
        main(
            [
                "--root", root, "--author", "human", "approve",
                "--last", "--edit", str(edited),
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "view", "paper.model", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["origin"] == "co-authored"
    assert payload["value"] == "new"


def test_cli_approve_edit_fact_identical_refused(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    _propose_choice(root)
    capsys.readouterr()
    edited = tmp_path / "edited.json"
    edited.write_text(json.dumps({"value": "systemd-boot", "reasonText": "simpler"}))
    assert (
        main(
            [
                "--root", root, "--author", "human", "approve",
                "--last", "--edit", str(edited),
            ]
        )
        == 2
    )
    assert "identical" in capsys.readouterr().err


def test_cli_approve_edit_fact_identity_key_refused(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    _propose_choice(root)
    capsys.readouterr()
    edited = tmp_path / "edited.json"
    edited.write_text(json.dumps({"claim": "other", "value": "grub", "reasonText": "x"}))
    assert (
        main(
            [
                "--root", root, "--author", "human", "approve",
                "--last", "--edit", str(edited),
            ]
        )
        == 2
    )
    assert "claim and kind are fixed" in capsys.readouterr().err


def test_cli_approve_edit_organizational_fact_refused(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "topic", "memory"]) == 0
    doc = tmp_path / "doc.md"
    doc.write_text("body\n")
    assert main(["--root", root, "--author", "human", "arrive", str(doc), "--uri", "doc.md"]) == 0
    capsys.readouterr()
    assert main(["--root", root, "fold", "--json"]) == 0
    digest = next(iter(json.loads(capsys.readouterr().out)["artifacts"]))
    assert main(["--root", root, "--author", "agent", "link", "memory", digest]) == 1
    capsys.readouterr()
    edited = tmp_path / "edited.json"
    edited.write_text(json.dumps({"value": "grub"}))
    assert (
        main(
            [
                "--root", root, "--author", "human", "approve",
                "--last", "--edit", str(edited),
            ]
        )
        == 2
    )
    assert "organizational" in capsys.readouterr().err


def test_cli_approve_edit_fact_mime_refused(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    _propose_choice(root)
    capsys.readouterr()
    edited = tmp_path / "edited.json"
    edited.write_text(json.dumps({"value": "grub", "reasonText": "x"}))
    assert (
        main(
            [
                "--root", root, "--author", "human", "approve",
                "--last", "--edit", str(edited), "--mime", "text/plain",
            ]
        )
        == 2
    )
    assert "--mime/--kind apply to an edited artifact only" in capsys.readouterr().err


def test_cli_approve_edit_belief(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "agent", "believe", "draft claim"]) == 1
    capsys.readouterr()
    edited = tmp_path / "edited.txt"
    edited.write_text("edited claim\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--last",
                "--edit",
                str(edited),
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    beliefs = json.loads(capsys.readouterr().out)["beliefs"]
    assert len(beliefs) == 1
    digest = next(iter(beliefs))
    assert main(["--root", root, "view", digest, "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["origin"] == "co-authored"
    assert payload["role"] == "coauthor"


def test_cli_stale_approval_leaves_no_orphan(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"doc.md": "v1\n"})
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "sync", str(tree)]) == 0
    capsys.readouterr()

    (tree / "doc.md").write_text("v2 draft\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    # Move the document's head past the proposal.
    (tree / "doc.md").write_text("v3 human\n")
    assert main(["--root", root, "--author", "human", "sync", str(tree)]) == 0
    capsys.readouterr()

    assert main(["--root", root, "queue", "--ids"]) == 0
    proposal = capsys.readouterr().out.strip()
    assert main(["--root", root, "fold", "--json"]) == 0
    before = len(json.loads(capsys.readouterr().out)["artifacts"])

    assert main(["--root", root, "--author", "human", "approve", proposal]) == 1
    assert "already has a live successor" in capsys.readouterr().err
    assert main(["--root", root, "log", "--tail", "3"]) == 0
    log_out = capsys.readouterr().out
    assert "approval-lineage-stale" in log_out
    assert f"proposal {proposal[:12]}" in log_out

    assert main(["--root", root, "fold", "--json"]) == 0
    after = len(json.loads(capsys.readouterr().out)["artifacts"])
    assert after == before  # the pre-check appended no accepted event


def test_cli_no_supersedes_proposal_is_stale_when_the_document_appeared(
    tmp_path, capsys
):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"doc.md": "v1 draft\n"})
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    # A human lands a version after the proposal.
    (tree / "doc.md").write_text("v2 human\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "arrive",
                str(tree / "doc.md"),
                "--uri",
                "tree/doc.md",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "approve", "--last"]) == 1
    captured = capsys.readouterr()
    assert "gained a version after this proposal" in captured.err
    assert "approval-lineage-stale" in captured.err

    assert main(["--root", root, "fold", "--json"]) == 0
    artifacts = json.loads(capsys.readouterr().out)["artifacts"]
    assert len(artifacts) == 1  # only the human's version landed


def test_cli_verbatim_approval_with_a_current_target(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"doc.md": "v1\n"})
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "sync", str(tree)]) == 0
    capsys.readouterr()

    (tree / "doc.md").write_text("v2 draft\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    # The head did not move, so a verbatim approval must succeed.
    assert main(["--root", root, "--author", "human", "approve", "--last"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "view", "tree/doc.md", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["origin"] == "agent"
    assert payload["authority"] == "human"


def test_cli_batch_plan_refuses_a_changed_set(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "alpha\n"})
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--dry-run",
            ]
        )
        == 0
    )
    token = capsys.readouterr().out.split("batch token: ")[1].split()[0]

    # A proposal appended after the human read the plan changes the token.
    (tree / "b.md").write_text("beta\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--plan",
                token,
            ]
        )
        == 2
    )
    captured = capsys.readouterr()
    assert "changed since the dry run" in captured.err
    assert "batch plan (2 proposals)" in captured.out


def test_cli_batch_refuses_two_pending_versions_of_one_document(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"doc.md": "v1 draft\n"})
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()
    (tree / "doc.md").write_text("v2 draft\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "2 versions of 'tree/doc.md'" in captured.err
    token = captured.out.split("batch token: ")[1].split()[0]

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--plan",
                token,
            ]
        )
        == 1
    )
    captured = capsys.readouterr()
    assert "approved 0 of 2" in captured.out
    assert "versions of 'tree/doc.md'" in captured.err

    assert main(["--root", root, "fold", "--json"]) == 0
    assert json.loads(capsys.readouterr().out)["artifacts"] == {}
    assert main(["--root", root, "queue", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["proposals"]) == 2


def test_cli_batch_limit_cannot_hide_a_document_conflict(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "v1\n", "b.md": "b\n"})
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()
    (tree / "a.md").write_text("v2\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "queue", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["proposals"]) == 3

    # The first two by proposal order are a-v1 and b; a-v1 must still be
    # refused because a-v2 is pending outside the --limit window.
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--limit",
                "2",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "versions of 'tree/a.md'" in captured.err
    token = captured.out.split("batch token: ")[1].split()[0]

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--limit",
                "2",
                "--plan",
                token,
            ]
        )
        == 1
    )
    captured = capsys.readouterr()
    assert "approved 1 of 2" in captured.out
    assert "versions of 'tree/a.md'" in captured.err

    assert main(["--root", root, "queue", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["proposals"]) == 2


def test_cli_batch_refuses_two_pending_versions_of_one_fact(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "fact",
                "boot",
                "choice",
                "a",
                "--reason",
                "first",
            ]
        )
        == 1
    )
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "fact",
                "boot",
                "choice",
                "b",
                "--reason",
                "second",
            ]
        )
        == 1
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "choice proposals for claim" in captured.err
    token = captured.out.split("batch token: ")[1].split()[0]

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--plan",
                token,
            ]
        )
        == 1
    )
    assert "approved 0 of 2" in capsys.readouterr().out


def test_cli_batch_conflict_spans_fact_add_and_replace(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    log = _open_store(root)
    added = log.append(
        {
            "type": "fact-added",
            "payload": {
                "claim": "boot",
                "kind": "choice",
                "value": "a",
                "reasonText": "first",
            },
        },
        "agent",
    )
    replaced = log.append(
        {
            "type": "fact-replaced",
            "payload": {
                "claim": "boot",
                "kind": "choice",
                "value": "b",
                "reasonText": "second",
            },
        },
        "agent",
    )
    assert isinstance(added, Reject) and added.proposal is not None
    assert isinstance(replaced, Reject) and replaced.proposal is not None
    log.close()
    capsys.readouterr()

    # A fact-added batch must see the fact-replaced sibling for the same key.
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "2 choice proposals for claim" in captured.err
    token = captured.out.split("batch token: ")[1].split()[0]
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--plan",
                token,
            ]
        )
        == 1
    )
    captured = capsys.readouterr()
    assert "approved 0 of 1" in captured.out
    assert "choice proposals for claim" in captured.err

    # The fact-replaced batch sees the fact-added sibling too.
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-replaced",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "2 choice proposals for claim" in captured.err
    token = captured.out.split("batch token: ")[1].split()[0]
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-replaced",
                "--plan",
                token,
            ]
        )
        == 1
    )
    assert "approved 0 of 1" in capsys.readouterr().out

    # A single approval also warns about the cross-type sibling.
    assert (
        main(["--root", root, "--author", "human", "approve", added.proposal])
        == 0
    )
    assert "other choice proposals for claim" in capsys.readouterr().err


def test_cli_batch_plan_refuses_when_a_conflicting_sibling_is_approved(
    tmp_path, capsys
):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    log = _open_store(root)
    added = log.append(
        {
            "type": "fact-added",
            "payload": {
                "claim": "boot",
                "kind": "choice",
                "value": "a",
                "reasonText": "first",
            },
        },
        "agent",
    )
    replaced = log.append(
        {
            "type": "fact-replaced",
            "payload": {
                "claim": "boot",
                "kind": "choice",
                "value": "b",
                "reasonText": "second",
            },
        },
        "agent",
    )
    assert isinstance(added, Reject) and added.proposal is not None
    assert isinstance(replaced, Reject) and replaced.proposal is not None
    log.close()
    capsys.readouterr()

    # Dry-run the add; the replace sibling makes it conflicted.
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "choice proposals for claim" in captured.err
    old_token = captured.out.split("batch token: ")[1].split()[0]

    # Approve the sibling separately. The add is no longer conflicted, but the
    # reviewed plan said it was, so its token must no longer match.
    assert (
        main(["--root", root, "--author", "human", "approve", replaced.proposal])
        == 0
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--plan",
                old_token,
            ]
        )
        == 2
    )
    captured = capsys.readouterr()
    assert "changed since the dry run" in captured.err
    assert "choice proposals for claim" not in captured.err
    new_token = captured.out.split("batch token: ")[1].split()[0]
    assert new_token != old_token

    # Re-review: the new plan approves the add deliberately.
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--plan",
                new_token,
            ]
        )
        == 0
    )
    assert "approved 1 of 1" in capsys.readouterr().out


def test_cli_batch_fact_conflict_respects_kind(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    log = _open_store(root)
    membership = log.append(
        {
            "type": "fact-added",
            "payload": {"claim": "k", "kind": "membership", "value": "item"},
        },
        "agent",
    )
    choice = log.append(
        {
            "type": "fact-added",
            "payload": {
                "claim": "k",
                "kind": "choice",
                "value": "c",
                "reasonText": "because",
            },
        },
        "agent",
    )
    assert isinstance(membership, Reject) and membership.proposal is not None
    assert isinstance(choice, Reject) and choice.proposal is not None
    log.close()
    capsys.readouterr()

    # Same claim, different kinds: different fold keys, so no conflict.
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "proposals for claim" not in captured.err
    token = captured.out.split("batch token: ")[1].split()[0]

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "fact-added",
                "--plan",
                token,
            ]
        )
        == 0
    )
    assert "approved 2 of 2" in capsys.readouterr().out

    assert main(["--root", root, "fold", "--json"]) == 0
    facts = json.loads(capsys.readouterr().out)["facts"]
    assert {record["kind"] for record in facts} == {"membership", "choice"}


def test_cli_batch_ignores_conflicts_of_another_type(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "agent", "believe", "a claim"]) == 1
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "fact",
                "boot",
                "choice",
                "systemd-boot",
                "--reason",
                "simpler",
            ]
        )
        == 1
    )
    capsys.readouterr()

    # The fact proposal is pending, but a belief batch must not see it.
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "belief-added",
                "--dry-run",
            ]
        )
        == 0
    )
    captured = capsys.readouterr()
    assert "proposals for claim" not in captured.err
    token = captured.out.split("batch token: ")[1].split()[0]

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "belief-added",
                "--plan",
                token,
            ]
        )
        == 0
    )
    assert "approved 1 of 1" in capsys.readouterr().out
    assert main(["--root", root, "queue", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["proposals"]) == 1


def test_cli_single_approve_warns_about_a_pending_sibling(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "v1\n"})
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()
    (tree / "a.md").write_text("v2\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "queue", "--ids"]) == 0
    ids = capsys.readouterr().out.split()
    assert len(ids) == 2
    assert main(["--root", root, "--author", "human", "approve", ids[0]]) == 0
    captured = capsys.readouterr()
    assert "other versions of" in captured.err
    assert "fork" in captured.err


def test_cli_batch_dry_run_command_is_complete(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"a.md": "alpha\n"})
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--uri",
                "tree/a",
                "--limit",
                "1",
                "--note",
                "sweep",
                "--dry-run",
            ]
        )
        == 0
    )
    out = capsys.readouterr().out
    next_line = next(line for line in out.splitlines() if "next:" in line)
    assert f"--root {root}" in next_line
    assert "--uri tree/a" in next_line
    assert "--limit 1" in next_line
    assert "--note sweep" in next_line
    assert "--plan " in next_line


def test_cli_single_approve_refuses_batch_only_flags(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    assert (
        main(["--root", root, "--author", "human", "approve", "--last", "--limit", "1"])
        == 2
    )
    assert "only valid with --batch" in capsys.readouterr().err


def test_cli_batch_edit_refused(tmp_path, capsys):
    root = _store(tmp_path)
    assert main(["--root", root, "init"]) == 0
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--edit",
                "whatever",
            ]
        )
        == 2
    )
    assert "cannot be combined" in capsys.readouterr().err


def test_cli_batch_partial_failure(tmp_path, capsys):
    root = _store(tmp_path)
    tree = _tree(tmp_path, {"doc.md": "v1\n"})
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "sync", str(tree)]) == 0
    capsys.readouterr()

    (tree / "doc.md").write_text("v2 draft\n")
    (tree / "fresh.md").write_text("fresh\n")
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "agent",
                "sync",
                str(tree),
                "--propose",
                "--kind",
                "note",
            ]
        )
        == 0
    )
    capsys.readouterr()

    # Move doc.md's head after the proposal so its supersedes target is stale.
    (tree / "doc.md").write_text("v3 human\n")
    assert main(["--root", root, "--author", "human", "sync", str(tree)]) == 0
    capsys.readouterr()

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--dry-run",
            ]
        )
        == 0
    )
    out = capsys.readouterr().out
    token = out.split("batch token: ")[1].split()[0]

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "approve",
                "--batch",
                "--type",
                "artifact-arrived",
                "--plan",
                token,
            ]
        )
        == 1
    )
    out, err = capsys.readouterr()
    assert "approved 1 of 2" in out
    assert "failed" in err and "live successor" in err


# ----------------------------------------------------------------- check/search


def test_check_accepts_a_valid_batch_token(log, cas):
    _draft, proposal = _propose(log, cas, b"draft")
    _digest, accepted = _arrive(log, cas, b"draft", author="human")
    token = batch_token([proposal], [])
    assert isinstance(
        _approve(log, proposal, accepted.event.hash, batch=token, batch_size=1),
        Accept,
    )
    findings = check(fold(log), log)
    assert not any(
        finding.code == "batch-token-mismatch" for finding in findings
    )


def test_check_batch_token_mismatch(log, cas):
    _draft, proposal = _propose(log, cas, b"draft")
    _digest, accepted = _arrive(log, cas, b"draft", author="human")
    assert isinstance(
        _approve(log, proposal, accepted.event.hash, batch="0" * 64, batch_size=1),
        Accept,
    )
    findings = check(fold(log), log)
    assert any(finding.code == "batch-token-mismatch" for finding in findings)
    assert not any(
        finding.code == "batch-token-mismatch" for finding in check(fold(log))
    )


def test_check_batch_type_mismatch(log, cas):
    _draft, proposal = _propose(log, cas, b"draft")
    _digest, accepted = _arrive(log, cas, b"draft", author="human")
    token = "a" * 64
    assert isinstance(
        _approve(log, proposal, accepted.event.hash, batch=token, batch_size=2),
        Accept,
    )

    belief = cas.put(b"a claim")
    proposed_belief = log.append(
        {"type": "belief-added", "payload": {"sha256": belief}}, "agent"
    )
    assert isinstance(proposed_belief, Reject)
    accepted_belief = log.append(
        {"type": "belief-added", "payload": {"sha256": belief}}, "human"
    )
    assert isinstance(accepted_belief, Accept)
    assert isinstance(
        _approve(
            log,
            proposed_belief.proposal,
            accepted_belief.event.hash,
            batch=token,
            batch_size=2,
        ),
        Accept,
    )

    findings = check(fold(log), log)
    assert any(finding.code == "batch-type-mismatch" for finding in findings)


def test_search_origin_and_approved_filters(tmp_path, capsys):
    root = _store(tmp_path)
    human_file = tmp_path / "human.md"
    agent_file = tmp_path / "agent.md"
    human_file.write_text("shared content human\n")
    agent_file.write_text("shared content agent\n")
    assert main(["--root", root, "init"]) == 0
    assert (
        main(["--root", root, "--author", "human", "arrive", str(human_file), "--uri", "human.md"])
        == 0
    )
    assert (
        main(["--root", root, "--author", "agent", "arrive", str(agent_file), "--uri", "agent.md"])
        == 1
    )
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "approve", "--last"]) == 0
    capsys.readouterr()

    # No approval filter: both origins are returned.
    assert main(["--root", root, "search", "shared", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["results"]
    assert len(rows) == 2

    assert main(["--root", root, "search", "shared", "--origin", "human", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["results"]
    assert [row["source_uri"] for row in rows] == ["human.md"]

    assert main(["--root", root, "search", "shared", "--approved", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["results"]
    assert [row["source_uri"] for row in rows] == ["agent.md"]

    assert main(["--root", root, "search", "shared", "--unapproved", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["results"]
    assert [row["source_uri"] for row in rows] == ["human.md"]
