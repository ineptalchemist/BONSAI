"""Tests for refuted scars: verdict-anchored negative knowledge.

A scar exists when a belief is withdrawn with ``reason: false``. It is derived
from the log (never stored), binds the target's event digest and claim key, and
refuses a re-assertion unless the new belief declares ``rescinds``.
"""

import json

from bonsai.cli import main
from bonsai.projection.fold import fold
from bonsai.substrate.events import EventType, RejectReason
from bonsai.substrate.log import Accept, Log, Reject


def believe(log: Log, cas, text: str, author: str = "human", **extra):
    """Put prose and append a belief-added; return (digest, result)."""
    digest = cas.put(text.encode("utf-8"))
    result = log.append(
        {"type": "belief-added", "payload": {"sha256": digest, **extra}}, author
    )
    return digest, result


def scar(log: Log, cas, text: str = "Friday deploys are safe"):
    """Create a refuted scar; return (belief digest, belief event hash)."""
    digest, result = believe(log, cas, text)
    assert isinstance(result, Accept)
    withdrawn = log.append(
        {
            "type": "withdraw",
            "payload": {
                "target": result.event.hash,
                "reason": "false",
                "reasonText": "the Friday deploy caused an incident",
            },
        },
        "human",
    )
    assert isinstance(withdrawn, Accept)
    return digest, result.event.hash


# ------------------------------------------------------------ scar derivation


def test_withdraw_false_creates_a_scar(log, cas):
    digest, event_hash = scar(log, cas)
    folded = fold(log)
    assert len(folded.scars) == 1
    recorded = folded.scars[0]
    assert recorded.target == event_hash
    assert recorded.claim_key == (
        "are",
        "deploys",
        "friday",
        "safe",
    )
    assert recorded.reason_text == "the Friday deploy caused an incident"
    assert recorded.author == "human"
    assert digest not in folded.beliefs  # the scarred claim is withdrawn, not live


def test_withdraw_replaced_is_not_a_scar(log, cas):
    _digest, result = believe(log, cas, "the old wording")
    assert isinstance(result, Accept)
    withdrawn = log.append(
        {
            "type": "withdraw",
            "payload": {"target": result.event.hash, "reason": "replaced"},
        },
        "human",
    )
    assert isinstance(withdrawn, Accept)
    assert fold(log).scars == []


def test_withdraw_false_on_a_fact_does_not_scar(log, cas):
    result = log.append(
        {
            "type": "fact-added",
            "payload": {"claim": "deploy-day", "kind": "decision", "value": "Friday"},
        },
        "human",
    )
    assert isinstance(result, Accept)
    withdrawn = log.append(
        {
            "type": "withdraw",
            "payload": {"target": result.event.hash, "reason": "false"},
        },
        "human",
    )
    assert isinstance(withdrawn, Accept)
    assert fold(log).scars == []


# --------------------------------------------------------------- the write gate


def test_exact_resubmission_is_rejected_and_recorded(log, cas):
    digest, _event_hash = scar(log, cas)
    result = log.append(
        {"type": "belief-added", "payload": {"sha256": digest}}, "human"
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.SCAR_CONFLICT
    assert result.proposal is not None
    recorded = log.get_by_hash(result.proposal)
    assert recorded is not None
    assert recorded.type is EventType.REJECTED_CLAIM
    assert recorded.payload["reason"] == "scar-conflict"


def test_literal_reassertion_in_another_spelling_is_rejected(log, cas):
    scar(log, cas, "Friday deploys are safe")
    _digest, result = believe(log, cas, "safe are deploys Friday")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.SCAR_CONFLICT


def test_a_different_claim_is_not_rejected(log, cas):
    scar(log, cas, "Friday deploys are safe")
    _digest, result = believe(log, cas, "Friday deploys need a rollback plan")
    assert isinstance(result, Accept)


def test_the_scar_survives_a_log_reopen(tmp_path, cas):
    from bonsai.substrate.log import Log

    path = tmp_path / "reopen.db"
    first = Log(path, cas)
    digest, _event_hash = scar(first, cas)
    first.close()
    second = Log(path, cas)
    result = second.append(
        {"type": "belief-added", "payload": {"sha256": digest}}, "human"
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.SCAR_CONFLICT
    second.close()


# ------------------------------------------------------------------- reversal


def test_rescinds_admits_the_reversal_and_keeps_the_scar(log, cas):
    _digest, event_hash = scar(log, cas, "Friday deploys are safe")
    # The reversal re-asserts the same claim: same prose, same digest, declared.
    _rev, result = believe(log, cas, "Friday deploys are safe", rescinds=event_hash)
    assert isinstance(result, Accept)
    folded = fold(log)
    assert len(folded.scars) == 1
    assert folded.scars[0].reversals == [result.event.hash]


def test_a_second_reassertion_after_a_reversal_is_still_rejected(log, cas):
    _digest, event_hash = scar(log, cas, "Friday deploys are safe")
    _rev, reversal = believe(log, cas, "safe are deploys Friday", rescinds=event_hash)
    assert isinstance(reversal, Accept)
    _again, result = believe(log, cas, "Friday deploys are safe")
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.SCAR_CONFLICT


def test_rescinds_names_a_missing_event(log, cas):
    scar(log, cas)
    _digest, result = believe(
        log, cas, "Friday deploys are safe", rescinds="0" * 64
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.RESCINDS_TARGET_MISSING


def test_rescinds_names_an_unscarred_event(log, cas):
    _digest, plain = believe(log, cas, "an unrelated claim")
    assert isinstance(plain, Accept)
    _digest2, result = believe(
        log, cas, "another claim entirely", rescinds=plain.event.hash
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.RESCINDS_TARGET_NOT_SCARRED


def test_rescinds_content_must_match_the_scar(log, cas):
    _digest, event_hash = scar(log, cas, "Friday deploys are safe")
    _digest2, result = believe(
        log, cas, "a completely different claim", rescinds=event_hash
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.RESCINDS_CONTENT_MISMATCH


def test_checkpoint_round_trip_preserves_scars(log, cas):
    from bonsai.projection.checkpoint import (
        load_checkpoint,
        save_checkpoint,
        verify_checkpoint,
    )

    scar(log, cas)
    folded = fold(log)
    data = save_checkpoint(folded, log.head().hash)
    loaded = load_checkpoint(data)
    assert loaded.scars == folded.scars
    assert verify_checkpoint(data, log)


def test_rescinds_must_name_the_latest_verdict(log, cas):
    _digest, first = scar(log, cas, "Friday deploys are safe")
    _rev, reversal = believe(log, cas, "Friday deploys are safe", rescinds=first)
    assert isinstance(reversal, Accept)
    refuted_again = log.append(
        {
            "type": "withdraw",
            "payload": {"target": reversal.event.hash, "reason": "false"},
        },
        "human",
    )
    assert isinstance(refuted_again, Accept)

    # The older scar is no longer the standing verdict.
    _stale, stale = believe(log, cas, "Friday deploys are safe", rescinds=first)
    assert isinstance(stale, Reject)
    assert stale.reason is RejectReason.RESCINDS_NOT_LATEST

    # Rescinding the newest verdict is the way back in.
    _current, current = believe(
        log, cas, "Friday deploys are safe", rescinds=reversal.event.hash
    )
    assert isinstance(current, Accept)


def test_a_withdrawn_reversal_disappears_but_the_scar_stays(log, cas):
    _digest, event_hash = scar(log, cas, "Friday deploys are safe")
    _rev, reversal = believe(log, cas, "Friday deploys are safe", rescinds=event_hash)
    assert isinstance(reversal, Accept)
    withdrawn = log.append(
        {
            "type": "withdraw",
            "payload": {"target": reversal.event.hash, "reason": "replaced"},
        },
        "human",
    )
    assert isinstance(withdrawn, Accept)

    folded = fold(log)
    assert folded.scars[0].reversals == []
    _again, blocked = believe(log, cas, "Friday deploys are safe")
    assert isinstance(blocked, Reject)
    assert blocked.reason is RejectReason.SCAR_CONFLICT


def test_a_tokenless_rescind_requires_exact_content(log, cas):
    _digest, event_hash = scar(log, cas, "日本語の主張")
    _other, result = believe(log, cas, "中文的另一个主张", rescinds=event_hash)
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.RESCINDS_CONTENT_MISMATCH


# ------------------------------------------------------------- fold backstop


def test_fold_labels_a_reassertion_that_predates_the_scar(log, cas):
    _digest, first = believe(log, cas, "Friday deploys are safe")
    assert isinstance(first, Accept)
    _digest2, second = believe(log, cas, "safe are deploys Friday")
    assert isinstance(second, Accept)  # no scar exists yet
    withdrawn = log.append(
        {
            "type": "withdraw",
            "payload": {"target": first.event.hash, "reason": "false"},
        },
        "human",
    )
    assert isinstance(withdrawn, Accept)

    folded = fold(log)
    assert folded.beliefs[second.event.payload["sha256"]].scarred_by == first.event.hash


def test_tokenless_claim_scars_by_digest_only(log, cas):
    digest, event_hash = scar(log, cas, "日本語の主張")
    folded = fold(log)
    assert folded.scars[0].claim_key is None

    # The exact bytes are still caught (digest key).
    result = log.append(
        {"type": "belief-added", "payload": {"sha256": digest}}, "human"
    )
    assert isinstance(result, Reject)
    assert result.reason is RejectReason.SCAR_CONFLICT

    # A different tokenless claim is not matched by an empty key.
    _other, accepted = believe(log, cas, "中文的另一个主张")
    assert isinstance(accepted, Accept)
    assert event_hash  # the scar exists; the empty key is simply absent


# ----------------------------------------------------------------------- CLI


def test_cli_scars_text_and_json(tmp_path, capsys):
    root = str(tmp_path / "store")
    assert main(["--root", root, "init"]) == 0
    assert main(["--root", root, "--author", "human", "believe", "Friday deploys are safe"]) == 0
    capsys.readouterr()

    assert main(["--root", root, "fold", "--json"]) == 0
    folded = json.loads(capsys.readouterr().out)
    digest = next(iter(folded["beliefs"]))

    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "withdraw",
                digest,
                "--reason",
                "false",
                "--text",
                "it caused an incident",
            ]
        )
        == 0
    )
    capsys.readouterr()

    assert main(["--root", root, "scars", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert payload["scar_key_version"] == 1
    assert len(payload["scars"]) == 1
    assert payload["scars"][0]["reason_text"] == "it caused an incident"

    assert main(["--root", root, "scars"]) == 0
    out = capsys.readouterr().out
    assert "scars (1)" in out
    assert "it caused an incident" in out

    # The declared reversal is the only way back in, and it keeps the scar.
    scarred = payload["scars"][0]["target"]
    assert (
        main(
            [
                "--root",
                root,
                "--author",
                "human",
                "believe",
                "Friday deploys are safe",
                "--rescinds",
                scarred,
            ]
        )
        == 0
    )
    capsys.readouterr()
    assert main(["--root", root, "scars", "--json"]) == 0
    payload = json.loads(capsys.readouterr().out)
    assert len(payload["scars"][0]["reversals"]) == 1

    # A fresh re-assertion is still refused.
    code = main(["--root", root, "--author", "human", "believe", "Friday deploys are safe"])
    assert code == 1
    assert "scar-conflict" in capsys.readouterr().err
