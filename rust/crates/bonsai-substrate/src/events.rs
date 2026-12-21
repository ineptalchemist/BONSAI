//! The event vocabulary and its structural validation.
//!
//! Every event is a JSON object ``{"type": ..., "payload": {...}}``; ``author``
//! travels separately. ``validate_event`` is payload-only and stateless: the
//! structural tier of the write-gate. Each failure carries both a message and
//! the reject reason it maps to, so the gate records a specific code instead of
//! collapsing every structural failure to ``invalid-payload``. Messages are
//! transcribed verbatim from the Python reference — they appear in the
//! conformance goldens as rejection detail.

use serde_json::Value;

use crate::identity::{canonical_json, is_digest, sha256_hex};

macro_rules! str_enum {
    ($name:ident { $($variant:ident => $s:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $s),+ }
            }

            // Deliberately Option: an unrecognized token is a lookup miss that
            // callers fall back on, not an error to propagate.
            #[allow(clippy::should_implement_trait)]
            pub fn from_str(s: &str) -> Option<$name> {
                match s { $($s => Some($name::$variant),)+ _ => None }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

str_enum!(EventType {
    ArtifactArrived => "artifact-arrived",
    Approval => "approval",
    ProposalDeclined => "proposal-declined",
    BeliefAdded => "belief-added",
    FactAdded => "fact-added",
    FactReplaced => "fact-replaced",
    Link => "link",
    Edge => "edge",
    Withdraw => "withdraw",
    RejectedClaim => "rejected-claim",
    SensitivityMark => "sensitivity-mark",
    TopicCreate => "topic-create",
    PolicySet => "policy-set",
});

str_enum!(ArtifactKind {
    Source => "source",
    Note => "note",
    Decision => "decision",
    Schema => "schema",
});

str_enum!(FactKind {
    Value => "value",
    Choice => "choice",
    Decision => "decision",
    Membership => "membership",
    Name => "name",
    Track => "track",
});

str_enum!(LinkRelation {
    Supports => "supports",
    Contradicts => "contradicts",
});

str_enum!(EdgeRelation {
    Subtopic => "subtopic",
    SeeAlso => "see-also",
});

str_enum!(WithdrawReason {
    Replaced => "replaced",
    False => "false",
});

str_enum!(Preset {
    Forbidden => "forbidden",
    Suggestions => "suggestions",
    FirstParty => "first-party",
});

str_enum!(ApprovalRole {
    Approver => "approver",
    Coauthor => "coauthor",
});

str_enum!(RejectReason {
    UnknownType => "unknown-type",
    MissingAuthor => "missing-author",
    InvalidPayload => "invalid-payload",
    ContentMissing => "content-missing",
    ContentEmpty => "content-empty",
    SupersedesSelf => "supersedes-self",
    SupersedesTargetMissing => "supersedes-target-missing",
    SupersedesCycle => "supersedes-cycle",
    FactValueRequiresCites => "fact-value-requires-cites",
    FactKindRetired => "fact-kind-retired",
    FactChoiceRequiresReason => "fact-choice-requires-reason",
    CitesUnresolvable => "cites-unresolvable",
    CiteTargetStale => "cite-target-stale",
    ClaimUnresolvable => "claim-unresolvable",
    TargetUnresolvable => "target-unresolvable",
    TopicMissing => "topic-missing",
    SubtopicCycle => "subtopic-cycle",
    WithdrawTargetMissing => "withdraw-target-missing",
    WithdrawTargetInvalid => "withdraw-target-invalid",
    WithdrawReasonRequired => "withdraw-reason-required",
    TargetNotOwned => "target-not-owned",
    ScarConflict => "scar-conflict",
    RescindsTargetMissing => "rescinds-target-missing",
    RescindsTargetNotScarred => "rescinds-target-not-scarred",
    RescindsContentMismatch => "rescinds-content-mismatch",
    RescindsNotLatest => "rescinds-not-latest",
    ApprovalRequired => "approval-required",
    ApprovalProposalMissing => "approval-proposal-missing",
    ApprovalProposalInvalid => "approval-proposal-invalid",
    ApprovalEventInvalid => "approval-event-invalid",
    ApprovalEventClaimed => "approval-event-claimed",
    ApprovalLineageStale => "approval-lineage-stale",
    ApprovalBatchConflict => "approval-batch-conflict",
    DeclineProposalMissing => "decline-proposal-missing",
    DeclineProposalInvalid => "decline-proposal-invalid",
    ProposalAlreadyApproved => "proposal-already-approved",
    ProposalAlreadyDeclined => "proposal-already-declined",
    Forbidden => "forbidden",
});

/// The content tiers co-authorship and batch approval cover.
pub const CONTENT_EVENT_TYPES: [EventType; 4] = [
    EventType::ArtifactArrived,
    EventType::BeliefAdded,
    EventType::FactAdded,
    EventType::FactReplaced,
];

/// The cap on an approval's free-text attestation.
pub const NOTE_MAX: usize = 200;

/// A structural failure: a human message and the reject code it maps to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub message: String,
    pub reason: RejectReason,
}

impl ValidationError {
    fn new(message: impl Into<String>) -> ValidationError {
        ValidationError {
            message: message.into(),
            reason: RejectReason::InvalidPayload,
        }
    }
    fn with(message: impl Into<String>, reason: RejectReason) -> ValidationError {
        ValidationError {
            message: message.into(),
            reason,
        }
    }
}

fn add(errors: &mut Vec<ValidationError>, message: impl Into<String>) {
    errors.push(ValidationError::new(message));
}

fn add_reason(errors: &mut Vec<ValidationError>, message: impl Into<String>, reason: RejectReason) {
    errors.push(ValidationError::with(message, reason));
}

/// The most specific reject code among ``errors`` (generic is the fallback).
pub fn primary_reason(errors: &[ValidationError]) -> RejectReason {
    for error in errors {
        if error.reason != RejectReason::InvalidPayload {
            return error.reason;
        }
    }
    RejectReason::InvalidPayload
}

fn number_is_integer(n: &serde_json::Number) -> bool {
    let s = n.to_string();
    !(s.contains('.') || s.contains('e') || s.contains('E'))
}

fn is_int(v: &Value) -> bool {
    matches!(v, Value::Number(n) if number_is_integer(n))
}

fn is_scalar(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) | Value::String(_) => true,
        Value::Number(n) => {
            number_is_integer(n) || n.as_f64().map(|f| f.is_finite()).unwrap_or(false)
        }
        _ => false,
    }
}

/// Python truthiness of a JSON value, for the ``cites`` presence rule.
fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            !(n.as_i64() == Some(0) || n.as_u64() == Some(0) || n.as_f64() == Some(0.0))
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

fn get<'a>(payload: &'a Value, key: &str) -> Option<&'a Value> {
    payload.get(key)
}

fn digest_field(payload: &Value, key: &str, errors: &mut Vec<ValidationError>, required: bool) {
    match get(payload, key) {
        None => {
            if required {
                add(errors, format!("{key} is required"));
            }
        }
        Some(v) => {
            if v.as_str().map(|s| !is_digest(s)).unwrap_or(true) {
                add(errors, format!("{key} must be a 64-hex sha256 digest"));
            }
        }
    }
}

fn str_field(
    payload: &Value,
    key: &str,
    errors: &mut Vec<ValidationError>,
    required: bool,
    nonempty: bool,
) {
    match get(payload, key) {
        None => {
            if required {
                add(errors, format!("{key} is required"));
            }
        }
        Some(v) => match v.as_str() {
            None => add(errors, format!("{key} must be a string")),
            Some(s) if nonempty && s.is_empty() => {
                add(errors, format!("{key} must be a non-empty string"))
            }
            Some(_) => {}
        },
    }
}

fn int_field(payload: &Value, key: &str, errors: &mut Vec<ValidationError>, required: bool) {
    match get(payload, key) {
        None => {
            if required {
                add(errors, format!("{key} is required"));
            }
        }
        Some(v) if !is_int(v) => add(errors, format!("{key} must be an integer")),
        Some(_) => {}
    }
}

fn enum_field(
    payload: &Value,
    key: &str,
    choices: &str,
    parse: impl Fn(&str) -> bool,
    errors: &mut Vec<ValidationError>,
    required: bool,
) {
    match get(payload, key) {
        None => {
            if required {
                add(errors, format!("{key} is required"));
            }
        }
        Some(v) => match v.as_str() {
            None => add(errors, format!("{key} must be one of: {choices}")),
            Some(s) if !parse(s) => add(errors, format!("{key} must be one of: {choices}")),
            Some(_) => {}
        },
    }
}

fn pointer_errors(obj: &Value) -> Vec<String> {
    match obj {
        Value::Object(map) => {
            let has_trunk = map.contains_key("trunk");
            let expected = if has_trunk { 4 } else { 3 };
            let has_exact = map.len() == expected
                && map.contains_key("hash")
                && map.contains_key("offset")
                && map.contains_key("length");
            if !has_exact {
                return vec![
                    "must have exactly the keys: hash, offset, length (optional: trunk)"
                        .to_string(),
                ];
            }
            let mut errors = Vec::new();
            if !map
                .get("hash")
                .and_then(Value::as_str)
                .map(is_digest)
                .unwrap_or(false)
            {
                errors.push("hash must be a 64-hex sha256 digest".to_string());
            }
            let offset = map.get("offset").and_then(Value::as_u64);
            if offset.is_none() {
                errors.push("offset must be a non-negative integer".to_string());
            }
            let length = map.get("length").and_then(Value::as_u64);
            if length.is_none() {
                errors.push("length must be a non-negative integer".to_string());
            }
            if let Some(trunk) = map.get("trunk") {
                if !trunk
                    .as_str()
                    .map(crate::trunk::valid_name)
                    .unwrap_or(false)
                {
                    errors.push("trunk must be a valid Trunk name".to_string());
                }
            }
            errors
        }
        _ => vec!["must be a pointer object {hash, offset, length}".to_string()],
    }
}

fn add_pointer_errors(errors: &mut Vec<ValidationError>, obj: &Value, prefix: &str) {
    for message in pointer_errors(obj) {
        add(errors, format!("{prefix} {message}"));
    }
}

fn validate_artifact_arrived(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    digest_field(payload, "sha256", &mut errors, true);
    int_field(payload, "size", &mut errors, false);
    str_field(payload, "mime", &mut errors, false, false);
    str_field(payload, "source_uri", &mut errors, false, false);
    enum_field(
        payload,
        "kind",
        "source, note, decision, schema",
        |s| ArtifactKind::from_str(s).is_some(),
        &mut errors,
        false,
    );
    digest_field(payload, "supersedes", &mut errors, false);
    errors
}

fn validate_belief_added(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    digest_field(payload, "sha256", &mut errors, true);
    digest_field(payload, "supersedes", &mut errors, false);
    digest_field(payload, "rescinds", &mut errors, false);
    errors
}

fn validate_fact(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    str_field(payload, "claim", &mut errors, true, true);
    let kind: Option<FactKind> = match get(payload, "kind") {
        None => {
            add(&mut errors, "kind is required");
            None
        }
        Some(v) => match v.as_str() {
            None => {
                add(
                    &mut errors,
                    "kind must be one of: value, choice, membership, name, track",
                );
                None
            }
            Some(s) => match FactKind::from_str(s) {
                None => {
                    add(
                        &mut errors,
                        "kind must be one of: value, choice, membership, name, track",
                    );
                    None
                }
                Some(k) => {
                    if k == FactKind::Decision {
                        add_reason(
                            &mut errors,
                            "decision is retired (D86): use a decision artifact, or a choice fact with a reason",
                            RejectReason::FactKindRetired,
                        );
                    }
                    Some(k)
                }
            },
        },
    };
    match get(payload, "value") {
        None => add(&mut errors, "value is required"),
        Some(v) => match v {
            Value::Number(n) if n.as_f64().map(|f| !f.is_finite()).unwrap_or(false) => add(
                &mut errors,
                "value must be finite: NaN and Infinity are not valid JSON",
            ),
            v if !is_scalar(v) => add(&mut errors, "value must be a JSON scalar"),
            _ => {}
        },
    }
    if kind == Some(FactKind::Value) && !payload.get("cites").is_some_and(is_truthy) {
        // cites is required (non-empty) for a value fact.
        add_reason(
            &mut errors,
            "cites is required (non-empty) for a value fact",
            RejectReason::FactValueRequiresCites,
        );
    }
    if kind == Some(FactKind::Choice) {
        let reason = payload.get("reasonText");
        let blank = match reason {
            Some(Value::String(s)) => s.trim().is_empty(),
            _ => true,
        };
        if blank {
            add_reason(
                &mut errors,
                "reasonText is required (non-empty) for a choice fact",
                RejectReason::FactChoiceRequiresReason,
            );
        }
    } else if payload.get("reasonText").is_some() {
        add(&mut errors, "reasonText is only valid on a choice fact");
    }
    if let Some(cites) = payload.get("cites") {
        match cites {
            Value::Array(items) => {
                for (index, obj) in items.iter().enumerate() {
                    add_pointer_errors(&mut errors, obj, &format!("cites[{index}]"));
                }
            }
            // A null cite is present-but-not-a-list in the reference.
            Value::Null => add(&mut errors, "cites must be a list of pointers"),
            _ => add(&mut errors, "cites must be a list of pointers"),
        }
    }
    errors
}

fn validate_link(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    digest_field(payload, "claim", &mut errors, true);
    match get(payload, "target") {
        None => add(&mut errors, "target is required"),
        Some(v) => add_pointer_errors(&mut errors, v, "target"),
    }
    enum_field(
        payload,
        "relation",
        "supports, contradicts",
        |s| LinkRelation::from_str(s).is_some(),
        &mut errors,
        true,
    );
    // A historical cite is the deliberate citation of a superseded version
    // (D63's pattern); it must say why. reasonText is only valid there.
    let historical = match get(payload, "historical") {
        None => false,
        Some(Value::Bool(h)) => *h,
        Some(_) => {
            add(&mut errors, "historical must be a boolean");
            false
        }
    };
    if historical {
        let blank = match payload.get("reasonText") {
            Some(Value::String(s)) => s.trim().is_empty(),
            _ => true,
        };
        if blank {
            add_reason(
                &mut errors,
                "reasonText is required (non-empty) on a historical cite",
                RejectReason::InvalidPayload,
            );
        }
    } else if payload.get("reasonText").is_some() {
        add(&mut errors, "reasonText is only valid on a historical cite");
    }
    errors
}

fn validate_edge(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    str_field(payload, "from", &mut errors, true, true);
    str_field(payload, "to", &mut errors, true, true);
    enum_field(
        payload,
        "relation",
        "subtopic, see-also",
        |s| EdgeRelation::from_str(s).is_some(),
        &mut errors,
        true,
    );
    errors
}

fn validate_withdraw(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    digest_field(payload, "target", &mut errors, true);
    match get(payload, "reason") {
        None => add_reason(
            &mut errors,
            "reason is required",
            RejectReason::WithdrawReasonRequired,
        ),
        Some(_) => enum_field(
            payload,
            "reason",
            "replaced, false",
            |s| WithdrawReason::from_str(s).is_some(),
            &mut errors,
            true,
        ),
    }
    str_field(payload, "reasonText", &mut errors, false, false);
    errors
}

fn validate_approval(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    if let Value::Object(map) = payload {
        let allowed = ["proposal", "event", "role", "batch", "batch_size", "note"];
        let mut extra: Vec<String> = map
            .keys()
            .filter(|k| !allowed.contains(&k.as_str()))
            .cloned()
            .collect();
        extra.sort();
        if !extra.is_empty() {
            add(
                &mut errors,
                format!("payload has unexpected key(s): {}", extra.join(", ")),
            );
        }
    }
    digest_field(payload, "proposal", &mut errors, true);
    digest_field(payload, "event", &mut errors, true);
    enum_field(
        payload,
        "role",
        "approver, coauthor",
        |s| ApprovalRole::from_str(s).is_some(),
        &mut errors,
        false,
    );
    let has_batch = payload.get("batch").is_some();
    let has_batch_size = payload.get("batch_size").is_some();
    if has_batch != has_batch_size {
        add(&mut errors, "batch and batch_size must be given together");
    }
    digest_field(payload, "batch", &mut errors, false);
    if has_batch_size {
        int_field(payload, "batch_size", &mut errors, true);
        if let Some(Value::Number(n)) = payload.get("batch_size") {
            if let Some(v) = n.as_i64() {
                if v <= 0 {
                    add(&mut errors, "batch_size must be a positive integer");
                }
            }
        }
    }
    if let Some(note) = payload.get("note") {
        match note {
            Value::String(s) => {
                if s.chars().count() > NOTE_MAX {
                    add(
                        &mut errors,
                        format!("note must be at most {NOTE_MAX} characters"),
                    );
                }
            }
            Value::Null => {}
            _ => str_field(payload, "note", &mut errors, false, false),
        }
    }
    errors
}

fn validate_rejected_claim(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    match get(payload, "event") {
        None => add(&mut errors, "event is required"),
        Some(Value::Object(_)) => {}
        Some(_) => add(
            &mut errors,
            "event must be a dict (the refused event as submitted)",
        ),
    }
    str_field(payload, "author", &mut errors, false, false);
    str_field(payload, "reason", &mut errors, true, true);
    errors
}

fn validate_proposal_declined(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    if let Value::Object(map) = payload {
        let allowed = ["proposal", "reasonText"];
        let mut extra: Vec<String> = map
            .keys()
            .filter(|k| !allowed.contains(&k.as_str()))
            .cloned()
            .collect();
        extra.sort();
        if !extra.is_empty() {
            add(
                &mut errors,
                format!("payload has unexpected key(s): {}", extra.join(", ")),
            );
        }
    }
    digest_field(payload, "proposal", &mut errors, true);
    str_field(payload, "reasonText", &mut errors, false, false);
    errors
}

fn validate_sensitivity_mark(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    digest_field(payload, "target", &mut errors, true);
    str_field(payload, "level", &mut errors, false, false);
    errors
}

fn validate_topic_create(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    str_field(payload, "id", &mut errors, true, true);
    str_field(payload, "name", &mut errors, false, false);
    if payload.get("name").is_some()
        && payload.get("name").filter(|v| !v.is_null())
            == payload.get("id").filter(|v| !v.is_null())
    {
        add(&mut errors, "id and name must differ");
    }
    errors
}

fn validate_policy_set(payload: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    if let Value::Object(map) = payload {
        let allowed = ["agent"];
        let mut extra: Vec<String> = map
            .keys()
            .filter(|k| !allowed.contains(&k.as_str()))
            .cloned()
            .collect();
        extra.sort();
        if !extra.is_empty() {
            add(
                &mut errors,
                format!("payload has unexpected key(s): {}", extra.join(", ")),
            );
        }
    }
    match get(payload, "agent") {
        None => add(&mut errors, "agent is required"),
        Some(_) => enum_field(
            payload,
            "agent",
            "forbidden, suggestions, first-party",
            |s| Preset::from_str(s).is_some(),
            &mut errors,
            true,
        ),
    }
    errors
}

fn validate_for(event_type: EventType, payload: &Value) -> Vec<ValidationError> {
    match event_type {
        EventType::ArtifactArrived => validate_artifact_arrived(payload),
        EventType::Approval => validate_approval(payload),
        EventType::ProposalDeclined => validate_proposal_declined(payload),
        EventType::BeliefAdded => validate_belief_added(payload),
        EventType::FactAdded | EventType::FactReplaced => validate_fact(payload),
        EventType::Link => validate_link(payload),
        EventType::Edge => validate_edge(payload),
        EventType::Withdraw => validate_withdraw(payload),
        EventType::RejectedClaim => validate_rejected_claim(payload),
        EventType::SensitivityMark => validate_sensitivity_mark(payload),
        EventType::TopicCreate => validate_topic_create(payload),
        EventType::PolicySet => validate_policy_set(payload),
    }
}

/// Structural (payload-only) validation; an empty list means valid.
pub fn validate_event(type_: &str, payload: &Value) -> Vec<ValidationError> {
    if !payload.is_object() {
        return vec![ValidationError::new("payload must be a dict")];
    }
    match EventType::from_str(type_) {
        None => vec![ValidationError::new(format!(
            "unknown event type: {}",
            crate::identity::py_repr_str(type_)
        ))],
        Some(t) => validate_for(t, payload),
    }
}

/// The fields that make two events *the same record* (never editable).
pub fn identity_projection(type_: &str, payload: &Value) -> Value {
    let none = Value::Null;
    let get = |key: &str| payload.get(key).cloned().unwrap_or_else(|| none.clone());
    match EventType::from_str(type_) {
        Some(EventType::ArtifactArrived) => {
            if payload
                .get("source_uri")
                .and_then(Value::as_str)
                .unwrap_or("")
                .is_empty()
            {
                return serde_json::json!({"sha256": get("sha256")});
            }
            serde_json::json!({"source_uri": get("source_uri"), "supersedes": get("supersedes")})
        }
        Some(EventType::BeliefAdded) => {
            serde_json::json!({"supersedes": get("supersedes"), "rescinds": get("rescinds")})
        }
        Some(EventType::FactAdded) | Some(EventType::FactReplaced) => {
            serde_json::json!({"claim": get("claim"), "kind": get("kind")})
        }
        _ => serde_json::json!({}),
    }
}

/// The type's content digest: exactly what an edit must change.
pub fn content_id(type_: &str, payload: &Value) -> String {
    match EventType::from_str(type_) {
        Some(EventType::ArtifactArrived) | Some(EventType::BeliefAdded) => payload
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Some(EventType::FactAdded) | Some(EventType::FactReplaced) => {
            let triple = serde_json::json!({
                "value": payload.get("value").cloned().unwrap_or(Value::Null),
                "reasonText": payload.get("reasonText").cloned().unwrap_or(Value::Null),
                "cites": payload.get("cites").cloned().unwrap_or(Value::Null),
            });
            sha256_hex(&canonical_json(&triple).expect("scalar triple is canonicalizable"))
        }
        _ => sha256_hex(&canonical_json(payload).expect("payload is canonicalizable")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_reason_prefers_specific() {
        let mut errors = Vec::new();
        add(&mut errors, "generic");
        add_reason(&mut errors, "specific", RejectReason::FactKindRetired);
        assert_eq!(primary_reason(&errors), RejectReason::FactKindRetired);
    }

    #[test]
    fn fact_value_requires_cites() {
        let p = serde_json::json!({"claim": "x", "kind": "value", "value": 1});
        let errors = validate_fact(&p);
        assert_eq!(
            primary_reason(&errors),
            RejectReason::FactValueRequiresCites
        );
    }

    #[test]
    fn unknown_type_message() {
        let errors = validate_event("not-a-type", &serde_json::json!({}));
        assert_eq!(errors[0].message, "unknown event type: 'not-a-type'");
    }
}
