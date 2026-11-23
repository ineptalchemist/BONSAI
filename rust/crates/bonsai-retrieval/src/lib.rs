//! bonsai-retrieval: text, corpus, deterministic search, BM25F recall.
//!
//! Search is a filter with a fixed order; recall is the ranked arm. BM25F
//! arithmetic order is pinned and scores are rounded to six decimals (with
//! round-half-even, matching Python's ``round``) so the conformance goldens
//! reproduce byte-for-byte.

pub mod corpus;
pub mod recall;
pub mod search;
pub mod text;

pub use corpus::{Record, Stats, TYPES};
pub use recall::{rank, recall, recall_result, Rated, RecallResult, Scored};
pub use search::{search, Hit};
