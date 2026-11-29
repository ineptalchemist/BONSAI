//! The authority ladder and the default write policy.
//!
//! Actors are ordered root > human > agent. The policy maps ``(actor, event
//! type)`` — plus a discriminator for edges (the relation) and facts (the kind)
//! — to ``"allow"`` or ``"require-approval"``. A missing key is forbidden.
//!
//! ``system`` is a side-channel identity *outside* that ladder, with exactly one
//! capability (mirror a tracked source); its authority is payload-conditional
//! and enforced in the gate's stateful layer, so it has no row here.

use std::collections::HashMap;

use crate::events::{EdgeRelation, EventType, FactKind, Preset};

use Actor::*;
use EventType::*;

/// The trust-ladder actors (plus the mechanical mirror).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Actor {
    Root,
    Human,
    Agent,
    System,
}

impl Actor {
    pub fn as_str(self) -> &'static str {
        match self {
            Actor::Root => "root",
            Actor::Human => "human",
            Actor::Agent => "agent",
            Actor::System => "system",
        }
    }

    pub fn from_str(s: &str) -> Option<Actor> {
        match s {
            "root" => Some(Actor::Root),
            "human" => Some(Actor::Human),
            "agent" => Some(Actor::Agent),
            "system" => Some(Actor::System),
            _ => None,
        }
    }
}

/// A policy row key: an actor, an event type, and an optional discriminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PolicyKey {
    pub actor: Actor,
    pub event: EventType,
    pub discriminator: Option<&'static str>,
}

pub type Policy = HashMap<PolicyKey, &'static str>;

const fn key(actor: Actor, event: EventType) -> PolicyKey {
    PolicyKey { actor, event, discriminator: None }
}

const fn key_disc(actor: Actor, event: EventType, discriminator: &'static str) -> PolicyKey {
    PolicyKey { actor, event, discriminator: Some(discriminator) }
}

const ALLOW: &str = "allow";
const REQUIRE_APPROVAL: &str = "require-approval";

fn build_default_policy() -> Policy {
    let mut p = Policy::new();
    // root — everything a human can.
    for e in [
        BeliefAdded, Approval, ProposalDeclined, Edge, ArtifactArrived, FactAdded, FactReplaced, Link,
        SensitivityMark, TopicCreate, Withdraw, PolicySet,
    ] {
        p.insert(key(Root, e), ALLOW);
        p.insert(key(Human, e), ALLOW);
    }
    // system — the machine mediator (D96/D97 mirror): it ingests the human's
    // own files and records the tracked-set pointer. Nothing else. These were
    // missing at D85, which made the watcher unusable on any default-preset
    // Trunk; they are allowances for mechanical mediation, not for authorship.
    p.insert(key(System, ArtifactArrived), ALLOW);
    p.insert(key_disc(System, FactAdded, FactKind::Track.as_str()), ALLOW);
    // agent — suggestions only, and every one is gated in v1.
    p.insert(key(Agent, ArtifactArrived), REQUIRE_APPROVAL);
    p.insert(key(Agent, BeliefAdded), REQUIRE_APPROVAL);
    p.insert(key(Agent, Link), REQUIRE_APPROVAL);
    // topic-create is a direct agent write (not gated): the review surface is
    // the notify/prompt, so automation is not blocked by the topic index.
    p.insert(key(Agent, TopicCreate), ALLOW);
    p.insert(key_disc(Agent, Edge, EdgeRelation::SeeAlso.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactAdded, FactKind::Membership.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactReplaced, FactKind::Membership.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactAdded, FactKind::Track.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactReplaced, FactKind::Track.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactAdded, FactKind::Value.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactReplaced, FactKind::Value.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactAdded, FactKind::Choice.as_str()), REQUIRE_APPROVAL);
    p.insert(key_disc(Agent, FactReplaced, FactKind::Choice.as_str()), REQUIRE_APPROVAL);
    p.insert(key(Agent, PolicySet), REQUIRE_APPROVAL);
    p
}

/// The agent rows a preset may move. Everything else is pinned.
pub const RELAXABLE_KEYS: [PolicyKey; 13] = [
    key(Agent, EventType::ArtifactArrived),
    key(Agent, EventType::BeliefAdded),
    key(Agent, EventType::Link),
    key(Agent, EventType::TopicCreate),
    key_disc(Agent, EventType::Edge, EdgeRelation::SeeAlso.as_str()),
    key_disc(Agent, EventType::Edge, EdgeRelation::Subtopic.as_str()),
    key_disc(Agent, EventType::FactAdded, FactKind::Membership.as_str()),
    key_disc(Agent, EventType::FactReplaced, FactKind::Membership.as_str()),
    key_disc(Agent, EventType::FactAdded, FactKind::Track.as_str()),
    key_disc(Agent, EventType::FactReplaced, FactKind::Track.as_str()),
    key_disc(Agent, EventType::FactAdded, FactKind::Value.as_str()),
    key_disc(Agent, EventType::FactReplaced, FactKind::Value.as_str()),
    key(Agent, EventType::Withdraw),
];

/// The rows that move in one direction only: no preset lifts a choice to
/// ``allow`` (D87), but ``forbidden`` clears it all the same.
pub const PROPOSAL_ONLY_KEYS: [PolicyKey; 2] = [
    key_disc(Agent, EventType::FactAdded, FactKind::Choice.as_str()),
    key_disc(Agent, EventType::FactReplaced, FactKind::Choice.as_str()),
];

/// The effective policy under a named agent preset.
pub fn effective_policy(preset: Preset) -> Policy {
    let mut policy = build_default_policy();
    match preset {
        Preset::Forbidden => {
            for k in RELAXABLE_KEYS.iter().chain(PROPOSAL_ONLY_KEYS.iter()) {
                policy.remove(k);
            }
        }
        Preset::FirstParty => {
            for k in RELAXABLE_KEYS.iter() {
                policy.insert(*k, ALLOW);
            }
        }
        Preset::Suggestions => {}
    }
    policy
}

/// The verdict under ``policy``: ``"allow"``, ``"require-approval"``, or None
/// (forbidden — a missing key, an unknown actor, or an unknown event type).
pub fn policy_decision(
    policy: &Policy,
    actor: &str,
    type_: &str,
    relation: Option<&str>,
) -> Option<&'static str> {
    let actor = Actor::from_str(actor)?;
    let event = EventType::from_str(type_)?;
    if let Some(rel) = relation {
        // A specific row wins; the discriminator is one of the enum strings.
        if let Some((_, verdict)) = policy
            .iter()
            .find(|(k, _)| k.actor == actor && k.event == event && k.discriminator == Some(rel))
        {
            return Some(verdict);
        }
    }
    policy.get(&key(actor, event)).copied()
}

/// The consumer-facing predicate for a caller that wants a yes/no answer.
pub fn may_write(
    policy: &Policy,
    actor: &str,
    type_: &str,
    relation: Option<&str>,
) -> bool {
    policy_decision(policy, actor, type_, relation) == Some(ALLOW)
}
