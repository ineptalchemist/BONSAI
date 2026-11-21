//! Batch approval: the plan token. ``batch_conflicts`` (the conflict grouping)
//! is CLI-side plumbing and is deferred to the CLI slice; only ``batch_token``
//! is needed by the conventions audit.

use bonsai_substrate::identity::{canonical_json, sha256_hex};
use serde_json::Value;

/// The plan token: selected proposal hashes plus the selected conflicts.
pub fn batch_token(selected: &[String], conflicts: &[String]) -> String {
    let mut sel = selected.to_vec();
    sel.sort();
    let mut con = conflicts.to_vec();
    con.sort();
    let envelope = serde_json::json!({"selected": sel, "conflicts": con});
    sha256_hex(&canonical_json(&envelope).expect("batch token"))
}

// Kept to document the deferred CLI grouping shape; unused in the audit.
#[allow(dead_code)]
fn _batch_conflicts_shape(_items: &[(String, Value)]) {}
