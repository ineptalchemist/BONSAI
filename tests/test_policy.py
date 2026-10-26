"""Tests for per-Trunk authority presets (D85).

Policy is a log event, not a file: a ``policy-set`` (root/human; an agent's is
queued) names a preset, and the gate derives the effective policy from the log
on open — latest wins, absence is ``suggestions``. The gate re-reads it, so a
long-lived Log cannot run on a stale (and more permissive) policy. These pin
the three presets, the pinned rows, the own-writes ownership rule, and the
replay-side defences.
"""

import json

import pytest

from bonsai.cli import main
from bonsai.projection.fold import membership_key
from bonsai.substrate.authority import (
    PROPOSAL_ONLY_KEYS,
    RELAXABLE_KEYS,
    Actor,
    effective_policy,
    policy_decision,
)
from bonsai.substrate.events import EventType, Preset, RejectReason
from bonsai.substrate.log import Accept, Log, Reject

# The two relaxable rows that default to forbidden (the other ten default to
# require-approval, so "suggestions" leaves them gated).
_DEFAULT_FORBIDDEN = {
    (Actor.AGENT, EventType.EDGE, "subtopic"),
    (Actor.AGENT, EventType.WITHDRAW),
}


def _set(log: Log, preset: str, author: str = "human") -> Accept | Reject:
    return log.append({"type": "policy-set", "payload": {"agent": preset}}, author)


def _membership(topic: str = "t", item: str = "x") -> dict:
    return {"claim": membership_key(topic, item), "kind": "membership", "value": item}


def _value(evidence: str) -> dict:
    return {
        "claim": "k",
        "kind": "value",
        "value": "v",
        "cites": [{"hash": evidence, "offset": 0, "length": 4}],
    }


# ------------------------------------------------------------------------- presets


def test_first_party_lifts_every_relaxable_row():
    policy = effective_policy(Preset.FIRST_PARTY)
    for key in RELAXABLE_KEYS:
        assert policy_decision(policy, *key) == "allow", key


def test_forbidden_clears_every_relaxable_row():
    policy = effective_policy(Preset.FORBIDDEN)
    for key in RELAXABLE_KEYS:
        assert policy_decision(policy, *key) is None, key


def test_forbidden_clears_choice_proposals_too():
    """`forbidden` promises no approvable agent proposals, choices included.

    A choice is never lifted (D87), but leaving its rows pinned would make it
    the one content proposal a forbidden Trunk still queues for approval (D85).
    """
    policy = effective_policy(Preset.FORBIDDEN)
    for key in PROPOSAL_ONLY_KEYS:
        assert policy_decision(policy, *key) is None, key


def test_forbidden_refuses_an_agent_choice_outright(log):
    assert isinstance(_set(log, "forbidden"), Accept)
    result = log.append(
        {
            "type": "fact-added",
            "payload": {"claim": "k", "kind": "choice", "value": "v", "reasonText": "r"},
        },
        "agent",
    )
    assert isinstance(result, Reject)
    # refused, not queued: `queue` lists approval-required refusals only
    assert result.reason is RejectReason.FORBIDDEN


def test_suggestions_keeps_the_default_verdicts():
    policy = effective_policy(Preset.SUGGESTIONS)
    for key in RELAXABLE_KEYS:
        expected = None if key in _DEFAULT_FORBIDDEN else "require-approval"
        assert policy_decision(policy, *key) == expected, key


def test_pinned_rows_survive_first_party():
    policy = effective_policy(Preset.FIRST_PARTY)
    # The rows no preset may move.
    assert policy_decision(policy, "agent", "policy-set") == "require-approval"
    assert policy_decision(policy, "agent", "approval") is None
    assert policy_decision(policy, "agent", "sensitivity-mark") is None
    # First-party is the D68 set: the naming registry, topic creation, and a
    # choice stay human/queued; value is now relaxable (2026-10-26).
    assert policy_decision(policy, "agent", "fact-added", "value") == "allow"
    assert policy_decision(policy, "agent", "fact-added", "decision") is None
    assert policy_decision(policy, "agent", "fact-added", "name") is None
    # A choice is proposal-only at every preset (D87): never lifted to allow.
    assert policy_decision(policy, "agent", "fact-added", "choice") == "require-approval"
    assert policy_decision(policy, "agent", "fact-replaced", "choice") == "require-approval"
    assert policy_decision(policy, "agent", "topic-create") is None
    # Human/root rows are untouched by construction.
    assert policy_decision(policy, "human", "withdraw") == "allow"


def test_unknown_preset_is_refused():
    with pytest.raises(ValueError):
        effective_policy("sovereign")


# ------------------------------------------------------------------ gate behavior


def test_default_is_suggestions(log):
    assert log.policy_preset() == "suggestions"
    assert log.may_write("agent", "fact-added", "membership") is False  # queued, not allowed


def test_agent_membership_gated_by_default(log):
    result = log.append({"type": "fact-added", "payload": _membership()}, "agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_REQUIRED


def test_suggestions_queues_an_agent_value_fact(log, cas):
    evidence = cas.put(b"evidence")
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": {"sha256": evidence}}, "human"),
        Accept,
    )
    result = log.append({"type": "fact-added", "payload": _value(evidence)}, "agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_REQUIRED
    assert result.proposal is not None


def test_first_party_lands_an_agent_value_fact(log, cas):
    evidence = cas.put(b"evidence")
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": {"sha256": evidence}}, "human"),
        Accept,
    )
    assert isinstance(_set(log, "first-party"), Accept)
    result = log.append({"type": "fact-added", "payload": _value(evidence)}, "agent")
    assert isinstance(result, Accept)


def test_forbidden_refuses_an_agent_value_fact(log, cas):
    evidence = cas.put(b"evidence")
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": {"sha256": evidence}}, "human"),
        Accept,
    )
    assert isinstance(_set(log, "forbidden"), Accept)
    result = log.append({"type": "fact-added", "payload": _value(evidence)}, "agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.FORBIDDEN


def test_human_sets_first_party_and_agent_writes_land(log):
    assert isinstance(_set(log, "first-party"), Accept)
    assert log.policy_preset() == "first-party"
    result = log.append({"type": "fact-added", "payload": _membership()}, "agent")
    assert isinstance(result, Accept)


def test_forbidden_blocks_agent_writes(log):
    assert isinstance(_set(log, "forbidden"), Accept)
    result = log.append({"type": "fact-added", "payload": _membership()}, "agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.FORBIDDEN


def test_agent_cannot_set_policy_directly(log):
    result = _set(log, "first-party", "agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_REQUIRED
    assert log.policy_preset() == "suggestions"  # unchanged


def test_latest_policy_set_wins(log):
    assert isinstance(_set(log, "forbidden"), Accept)
    assert isinstance(_set(log, "first-party"), Accept)
    assert log.policy_preset() == "first-party"


def test_downgrade_regates_agent_writes(log):
    assert isinstance(_set(log, "first-party"), Accept)
    assert isinstance(log.append({"type": "fact-added", "payload": _membership()}, "agent"), Accept)
    assert isinstance(_set(log, "suggestions"), Accept)
    result = log.append({"type": "fact-added", "payload": _membership()}, "agent")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_REQUIRED


def test_stale_policy_is_refreshed_in_an_open_log(tmp_path, cas):
    # The fail-open hazard: a consumer holding the store must not keep granting
    # a preset a human has since changed in another process.
    holder = Log(tmp_path / "log.db", cas)
    writer = Log(tmp_path / "log.db", cas)
    try:
        assert holder.may_write("agent", "fact-added", "membership") is False
        assert isinstance(_set(writer, "first-party"), Accept)
        assert holder.policy_preset() == "first-party"
        assert isinstance(
            holder.append({"type": "fact-added", "payload": _membership()}, "agent"),
            Accept,
        )
    finally:
        holder.close()
        writer.close()


def test_policy_derives_from_log_on_reopen(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    assert isinstance(_set(log, "first-party"), Accept)
    log.close()
    reopened = Log(tmp_path / "log.db", cas)
    try:
        assert reopened.policy_preset() == "first-party"
    finally:
        reopened.close()


def test_unknown_preset_fails_closed_on_open(tmp_path, cas):
    log = Log(tmp_path / "log.db", cas)
    log._chain(EventType.POLICY_SET, {"agent": "sovereign"}, "human")  # bypass the gate
    log.close()
    reopened = Log(tmp_path / "log.db", cas)
    try:
        assert reopened.policy_preset() == "forbidden"
        assert isinstance(
            reopened.append({"type": "fact-added", "payload": _membership()}, "agent"),
            Reject,
        )
    finally:
        reopened.close()


def test_agent_authored_policy_set_is_ignored_on_open(tmp_path, cas):
    # The live gate refuses this; replay must not honour a forged one either.
    log = Log(tmp_path / "log.db", cas)
    log._chain(EventType.POLICY_SET, {"agent": "first-party"}, "agent")
    log.close()
    reopened = Log(tmp_path / "log.db", cas)
    try:
        assert reopened.policy_preset() == "forbidden"
    finally:
        reopened.close()


# ------------------------------------------------------------ own-writes boundary


def test_first_party_agent_arrival(cas, log):
    assert isinstance(_set(log, "first-party"), Accept)
    digest = cas.put(b"scratch bytes")
    result = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest}}, "agent"
    )
    assert isinstance(result, Accept)


def test_agent_arrival_gated_by_default(cas, log):
    digest = cas.put(b"scratch bytes")
    result = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest}}, "agent"
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.APPROVAL_REQUIRED


def test_first_party_agent_withdraw(cas, log):
    assert isinstance(_set(log, "first-party"), Accept)
    digest = cas.put(b"scratch bytes")
    arrived = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest}}, "agent"
    )
    assert isinstance(arrived, Accept)
    withdrawn = log.append(
        {"type": "withdraw", "payload": {"target": arrived.event.hash, "reason": "false"}},
        "agent",
    )
    assert isinstance(withdrawn, Accept)


def test_agent_cannot_withdraw_human_content(cas, log):
    assert isinstance(_set(log, "first-party"), Accept)
    digest = cas.put(b"human artifact")
    human = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": digest}}, "human"
    )
    assert isinstance(human, Accept)
    result = log.append(
        {"type": "withdraw", "payload": {"target": human.event.hash, "reason": "false"}},
        "agent",
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.TARGET_NOT_OWNED


def test_agent_cannot_supersede_human_content(cas, log):
    assert isinstance(_set(log, "first-party"), Accept)
    human_digest = cas.put(b"human artifact")
    human = log.append(
        {"type": "artifact-arrived", "payload": {"sha256": human_digest}}, "human"
    )
    assert isinstance(human, Accept)
    agent_digest = cas.put(b"agent replacement")
    result = log.append(
        {
            "type": "artifact-arrived",
            "payload": {"sha256": agent_digest, "supersedes": human_digest},
        },
        "agent",
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.TARGET_NOT_OWNED


def test_agent_can_supersede_its_own_content(cas, log):
    assert isinstance(_set(log, "first-party"), Accept)
    first = cas.put(b"agent v1")
    second = cas.put(b"agent v2")
    assert isinstance(
        log.append({"type": "artifact-arrived", "payload": {"sha256": first}}, "agent"),
        Accept,
    )
    assert isinstance(
        log.append(
            {"type": "artifact-arrived", "payload": {"sha256": second, "supersedes": first}},
            "agent",
        ),
        Accept,
    )


def test_first_party_scar_lifecycle(cas, log):
    # Agent-managed scars are coherent in a scratch Trunk: the agent withdraws
    # its own claim as false, the re-assertion is refused, and the declared
    # reversal (rescinds) is the recovery path.
    assert isinstance(_set(log, "first-party"), Accept)
    digest = cas.put(b"the claim prose")
    belief = log.append({"type": "belief-added", "payload": {"sha256": digest}}, "agent")
    assert isinstance(belief, Accept)
    scar = log.append(
        {"type": "withdraw", "payload": {"target": belief.event.hash, "reason": "false"}},
        "agent",
    )
    assert isinstance(scar, Accept)
    redo = log.append({"type": "belief-added", "payload": {"sha256": digest}}, "agent")
    assert isinstance(redo, Reject)
    assert redo.reason is RejectReason.SCAR_CONFLICT
    rev = log.append(
        {"type": "belief-added", "payload": {"sha256": digest, "rescinds": belief.event.hash}},
        "agent",
    )
    assert isinstance(rev, Accept)


# ------------------------------------------------------------- event / read surface


def test_policy_set_is_not_withdrawable(log):
    event = _set(log, "first-party")
    assert isinstance(event, Accept)
    result = log.append(
        {"type": "withdraw", "payload": {"target": event.event.hash, "reason": "false"}},
        "human",
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.WITHDRAW_TARGET_INVALID
    assert log.policy_preset() == "first-party"


def test_policy_events_are_chained_and_verifiable(log):
    assert isinstance(_set(log, "first-party"), Accept)
    assert isinstance(_set(log, "forbidden"), Accept)
    assert log.verify()


def test_policy_set_excluded_from_fold(log, contract):
    assert isinstance(_set(log, "first-party"), Accept)
    folded = contract.fold()
    assert folded.seq >= 1  # the policy event advanced the log
    assert not folded.topics and not folded.artifacts and not folded.beliefs


def test_contract_surfaces_policy(log, contract):
    assert contract.policy() == "suggestions"
    assert contract.may_write("agent", "fact-added", "membership") is False
    assert isinstance(_set(log, "first-party"), Accept)
    assert contract.policy() == "first-party"
    assert contract.may_write("agent", "fact-added", "membership") is True


# --------------------------------------------------------------------------- CLI


def test_cli_policy_show_and_set(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0

    assert main(["--root", root, "policy"]) == 0
    assert "agent: suggestions" in capsys.readouterr().out

    assert main(["--root", root, "policy", "--json"]) == 0
    assert json.loads(capsys.readouterr().out) == {"agent": "suggestions"}

    assert main(["--root", root, "--author", "human", "policy", "--set", "first-party"]) == 0
    assert "policy: agent -> first-party" in capsys.readouterr().out
    assert main(["--root", root, "policy"]) == 0
    assert "agent: first-party" in capsys.readouterr().out

    # An agent may propose a preset but not set it.
    assert main(["--root", root, "--author", "agent", "policy", "--set", "forbidden"]) == 1
    err = capsys.readouterr().err
    assert "approval-required" in err
    assert "proposal" in err

    # A preset write without --author is a usage error.
    assert main(["--root", root, "policy", "--set", "suggestions"]) == 2
