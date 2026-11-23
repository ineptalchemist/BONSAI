//! The tokenizer re-exported from the substrate, so there is one tokenizer, not
//! two (mirrors the Python `retrieval.text` re-export).

pub use bonsai_substrate::text::{claim_key, token_spans, tokens, ANALYZER_VERSION, SCAR_KEY_VERSION};
