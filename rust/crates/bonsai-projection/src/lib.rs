//! bonsai-projection: fold, checkpoint, schema, conventions, graph, forks,
//! batch. Depends only on bonsai-substrate.
//!
//! The fold is the whole product: a deterministic, model-free projection of the
//! log. Everything here is a pure function of the fold (plus the log for the
//! batch audit), gated on the conformance corpus.

pub mod activity;
pub mod batch;
pub mod checkpoint;
pub mod conventions;
pub mod fold;
pub mod forks;
pub mod graph;
pub mod kgraph;
pub mod schema;
pub mod stale;

pub use fold::{
    fold, Artifact, Belief, Fact, Fold, Link, Provenance, Scar, Topic,
};
