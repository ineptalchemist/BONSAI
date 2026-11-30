//! Decline-path gate reasons. `proposal-declined` is reachable only through a
//! direct `Log::append` — the CLI resolves its target first, so a missing hash
//! never reaches the gate. These pin all four `decline_check` outcomes at the
//! substrate boundary, plus the accepted case.

use std::path::PathBuf;

use bonsai_substrate::cas::Cas;
use bonsai_substrate::events::{EventType, RejectReason};
use bonsai_substrate::log::{AppendResult, Log};
use serde_json::json;

fn temp_store(name: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bonsai-rs-decline-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("create temp store");
    p
}

fn expect_reject(r: AppendResult, want: RejectReason) {
    match r {
        AppendResult::Reject(rej) => assert_eq!(rej.reason, want),
        AppendResult::Accept(_) => panic!("expected {want:?}, got accept"),
    }
}

/// An agent belief write is gated and recorded as an approval-required
/// proposal; the refusal carries the proposal's hash and the rejected-claim
/// retains the embedded event the human must replay.
fn propose_belief(log: &mut Log, cas: &Cas) -> (String, serde_json::Value) {
    let blob = cas.put(b"the moon is made of cheese");
    let event = json!({"type": "belief-added", "payload": {"sha256": blob}});
    match log.append(&event, "agent") {
        AppendResult::Reject(rej) => {
            assert_eq!(rej.reason, RejectReason::ApprovalRequired);
            (rej.proposal.expect("refusal records a proposal"), event)
        }
        AppendResult::Accept(_) => panic!("agent belief write must be proposed"),
    }
}

#[test]
fn decline_reasons_are_distinct() {
    let work = temp_store("reasons");
    let cas = Cas::local(work.join("cas"));
    let mut log = Log::new(work.join("log.db"), cas.clone());

    // No such event.
    expect_reject(
        log.append(
            &json!({"type": "proposal-declined", "payload": {"proposal": "0".repeat(64)}}),
            "human",
        ),
        RejectReason::DeclineProposalMissing,
    );

    // A real event that is not an approval-required proposal.
    let blob = cas.put(b"a note");
    let accepted = match log.append(
        &json!({
            "type": "artifact-arrived",
            "payload": {"sha256": blob, "source_uri": "vault/a.md", "kind": "note"},
        }),
        "human",
    ) {
        AppendResult::Accept(a) => a,
        AppendResult::Reject(rej) => panic!("artifact should be accepted: {:?}", rej.reason),
    };
    expect_reject(
        log.append(
            &json!({"type": "proposal-declined", "payload": {"proposal": accepted.event.hash}}),
            "human",
        ),
        RejectReason::DeclineProposalInvalid,
    );

    // Approved, then declined: the human replays the proposed event, then
    // approves it against the proposal, and only then is the decline refused.
    let (proposal, event) = propose_belief(&mut log, &cas);
    let accepted = match log.append(&event, "human") {
        AppendResult::Accept(a) => a,
        AppendResult::Reject(rej) => panic!("human replay should be accepted: {:?}", rej.reason),
    };
    assert!(matches!(
        log.append(
            &json!({
                "type": "approval",
                "payload": {"proposal": proposal, "event": accepted.event.hash},
            }),
            "human"
        ),
        AppendResult::Accept(_)
    ));
    expect_reject(
        log.append(
            &json!({"type": "proposal-declined", "payload": {"proposal": proposal}}),
            "human",
        ),
        RejectReason::ProposalAlreadyApproved,
    );
}

#[test]
fn decline_of_a_pending_proposal_is_accepted() {
    let work = temp_store("accepted");
    let cas = Cas::local(work.join("cas"));
    let mut log = Log::new(work.join("log.db"), cas.clone());
    let (proposal, _) = propose_belief(&mut log, &cas);

    match log.append(
        &json!({"type": "proposal-declined", "payload": {"proposal": proposal}}),
        "human",
    ) {
        AppendResult::Accept(a) => assert_eq!(a.event.event_type, EventType::ProposalDeclined),
        AppendResult::Reject(rej) => panic!("decline should be accepted: {:?}", rej.reason),
    }

    // A second decline is refused.
    expect_reject(
        log.append(
            &json!({"type": "proposal-declined", "payload": {"proposal": proposal}}),
            "human",
        ),
        RejectReason::ProposalAlreadyDeclined,
    );
}
