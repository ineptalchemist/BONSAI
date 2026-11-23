//! bonsai-substrate: identity, canonical JSON, CAS, events, log + write-gate,
//! authority. This is the load-bearing half of the port — the hash chain and
//! the gate — gated on the conformance corpus (`conformance/`).
//!
//! Layering (port plan SS6): `bonsai-substrate` imports nothing from the other
//! crates; everything here is the substrate the fold and retrieval build on.
//! The trunk registry (`trunk.rs` in the Python reference) is deferred to the
//! CLI slice — it is registry/config plumbing, not exercised by the
//! conformance gate.

pub mod authority;
pub mod cas;
pub mod events;
pub mod identity;
pub mod log;
pub mod text;
pub mod trunk;

pub use authority::{Actor, Policy};
pub use cas::{Cas, LocalBackend};
pub use events::{
    ApprovalRole, ArtifactKind, EdgeRelation, EventType, FactKind, LinkRelation,
    Preset, RejectReason, ValidationError, WithdrawReason,
};
pub use identity::{canonical_json, claim_id, is_digest, normalize_json, sha256_hex, Span};
pub use log::{Accept, Event, Log, Reject};
