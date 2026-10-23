"""Tests for the T1 approval queue: proposals, `approve`, and the approval event."""

import json

from bonsai.cli import main
from bonsai.projection.fold import fold
from bonsai.substrate.cas import CAS
from bonsai.substrate.events import EventType, RejectReason, validate_event
from bonsai.substrate.log import Accept, Log, Reject


def _proposal_hash(log: Log) -> str:
    """The single recorded approval-required proposal."""
    for event in log.events():
        if (
            event.type == EventType.REJECTED_CLAIM
            and event.payload.get("reason") == RejectReason.APPROVAL_REQUIRED.value
        ):
            return event.hash
    raise AssertionError("no approval proposal recorded")


def _believe(log: Log, cas: CAS, text: bytes = b"a claim", author: str = "agent"):
    digest = cas.put(text)
    return log.append({"type": "belief-added", "payload": {"sha256": digest}}, author)


def _approve(log: Log, proposal: str, event: str, author: str = "human"):
    return log.append(
        {"type": "approval", "payload": {"proposal": proposal, "event": event}}, author
    )


# ----------------------------------------------------------------- the gate


def test_agent_proposal_is_recorded_with_approval_reason(log, cas):
    result = _believe(log, cas)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_REQUIRED

    proposal = list(log.events())[-1]
    assert proposal.type == EventType.REJECTED_CLAIM
    assert proposal.payload["reason"] == "approval-required"
    assert proposal.payload["author"] == "agent"
    assert proposal.payload["event"]["type"] == "belief-added"


def test_approval_accepts_and_links(log, cas):
    _believe(log, cas)
    proposal = _proposal_hash(log)

    digest = cas.put(b"a claim")
    accepted = log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human")
    assert isinstance(accepted, Accept)

    approval = _approve(log, proposal, accepted.event.hash)
    assert isinstance(approval, Accept)
    assert proposal not in {event.hash for event in log.events() if event.type == EventType.BELIEF_ADDED}
    assert digest in fold(log).beliefs


def test_approval_rejects_a_mismatched_event(log, cas):
    _believe(log, cas, b"the proposed claim")
    proposal = _proposal_hash(log)

    other = cas.put(b"a different claim")
    accepted = log.append({"type": "belief-added", "payload": {"sha256": other}}, "human")
    assert isinstance(accepted, Accept)

    result = _approve(log, proposal, accepted.event.hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_EVENT_INVALID


def test_approval_cannot_precede_the_proposal(log, cas):
    digest = cas.put(b"a claim")
    accepted = log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human")
    assert isinstance(accepted, Accept)

    _believe(log, cas, b"a claim")  # the same content, proposed after the fact
    proposal = _proposal_hash(log)

    result = _approve(log, proposal, accepted.event.hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_EVENT_INVALID


def test_approval_is_single_use(log, cas):
    _believe(log, cas)
    proposal = _proposal_hash(log)
    digest = cas.put(b"a claim")
    accepted = log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human")
    assert isinstance(accepted, Accept)

    assert isinstance(_approve(log, proposal, accepted.event.hash), Accept)
    second = _approve(log, proposal, accepted.event.hash)
    assert isinstance(second, Reject)
    assert second.reason is RejectReason.APPROVAL_PROPOSAL_INVALID


def test_approval_requires_a_rejected_claim_proposal(log, cas):
    accepted = log.append({"type": "topic-create", "payload": {"id": "t1"}}, "human")
    assert isinstance(accepted, Accept)

    result = _approve(log, accepted.event.hash, accepted.event.hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_PROPOSAL_INVALID


def test_approval_requires_an_existing_proposal(log, cas):
    accepted = log.append({"type": "topic-create", "payload": {"id": "t1"}}, "human")
    assert isinstance(accepted, Accept)

    result = _approve(log, "0" * 64, accepted.event.hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_PROPOSAL_MISSING


def test_agent_may_not_approve(log, cas):
    _believe(log, cas)
    proposal = _proposal_hash(log)
    digest = cas.put(b"a claim")
    accepted = log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human")
    assert isinstance(accepted, Accept)

    result = _approve(log, proposal, accepted.event.hash, author="agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.FORBIDDEN


def test_an_approval_cannot_be_withdrawn(log, cas):
    _believe(log, cas)
    proposal = _proposal_hash(log)
    digest = cas.put(b"a claim")
    accepted = log.append({"type": "belief-added", "payload": {"sha256": digest}}, "human")
    approval = _approve(log, proposal, accepted.event.hash)
    assert isinstance(approval, Accept)

    result = log.append(
        {"type": "withdraw", "payload": {"target": approval.event.hash, "reason": "replaced"}},
        "human",
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.WITHDRAW_TARGET_INVALID


def test_approval_payload_requires_digests():
    errors = validate_event("approval", {})
    assert len(errors) == 2
    assert all(error.reason is RejectReason.INVALID_PAYLOAD for error in errors)


# ------------------------------------------------------------------ the CLI


def test_cli_queue_and_approve(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0

    assert main(["--root", root, "--author", "agent", "believe", "an agent proposal"]) == 1
    assert "approval-required" in capsys.readouterr().err

    assert main(["--root", root, "queue", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["proposals"]
    assert len(rows) == 1
    assert rows[0]["status"] == "pending"
    assert rows[0]["submitter"] == "agent"
    assert rows[0]["proposed"] == "belief-added"
    proposal = rows[0]["proposal"]

    assert main(["--root", root, "--author", "human", "approve", proposal[:8]]) == 0
    out = capsys.readouterr().out
    assert "approved:" in out
    assert "approval seq" in out

    assert main(["--root", root, "queue"]) == 0
    assert "queue empty" in capsys.readouterr().out

    assert main(["--root", root, "queue", "--all", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["proposals"]
    assert rows[0]["status"] == "approved"

    assert main(["--root", root, "fold", "--json"]) == 0
    assert len(json.loads(capsys.readouterr().out)["beliefs"]) == 1

    assert main(["--root", root, "log", "--tail", "10"]) == 0
    out = capsys.readouterr().out
    assert "approval" in out and "approves" in out


def test_cli_approve_twice_is_a_usage_error(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "agent", "believe", "one claim"]) == 1
    capsys.readouterr()
    assert main(["--root", root, "queue", "--json"]) == 0
    proposal = json.loads(capsys.readouterr().out)["proposals"][0]["proposal"]

    assert main(["--root", root, "--author", "human", "approve", proposal]) == 0
    assert main(["--root", root, "--author", "human", "approve", proposal]) == 2


def test_cli_agent_cannot_approve(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "agent", "believe", "one claim"]) == 1
    capsys.readouterr()
    assert main(["--root", root, "queue", "--json"]) == 0
    proposal = json.loads(capsys.readouterr().out)["proposals"][0]["proposal"]

    assert main(["--root", root, "--author", "agent", "approve", proposal]) == 2
    assert "human or root" in capsys.readouterr().err


def test_cli_approve_rejects_a_non_proposal(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "topic", "t1"]) == 0
    capsys.readouterr()
    assert main(["--root", root, "log", "--full"]) == 0
    topic_hash = next(
        line.split()[3] for line in capsys.readouterr().out.splitlines() if line.split()[1] == "topic-create"
    )

    assert main(["--root", root, "--author", "human", "approve", topic_hash]) == 2
    assert "not a proposal" in capsys.readouterr().err


def test_cli_queue_ignores_forbidden_agent_writes(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "topic", "parent"]) == 0
    assert main(["--root", root, "--author", "human", "topic", "child"]) == 0
    assert main(["--root", root, "--author", "agent", "subtopic", "parent", "child"]) == 1
    assert "forbidden" in capsys.readouterr().err

    assert main(["--root", root, "queue"]) == 0
    assert "queue empty" in capsys.readouterr().out


def test_cli_approve_fails_when_the_world_moved_on(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    paper = tmp_path / "paper.txt"
    paper.write_bytes(b"evidence text")
    assert main(["--root", root, "--author", "human", "arrive", str(paper)]) == 0
    assert main(["--root", root, "--author", "human", "believe", "a claim"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    belief = next(iter(folded["beliefs"]))
    artifact = next(iter(folded["artifacts"]))

    assert main(["--root", root, "--author", "agent", "cite", belief, artifact]) == 1
    assert "approval-required" in capsys.readouterr().err
    assert main(["--root", root, "queue", "--json"]) == 0
    proposal = json.loads(capsys.readouterr().out)["proposals"][0]["proposal"]

    # the target is gone by the time the human approves
    assert main(["--root", root, "--author", "human", "withdraw", artifact, "--reason", "false"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "--author", "human", "approve", proposal]) == 1
    assert "target-unresolvable" in capsys.readouterr().err

    # the proposal is still outstanding, and no approval was recorded
    assert main(["--root", root, "queue", "--json"]) == 0
    rows = json.loads(capsys.readouterr().out)["proposals"]
    assert len(rows) == 1 and rows[0]["status"] == "pending"
