//! bonsai-retrieval: text, corpus, deterministic search, BM25F recall.
//!
//! Port slice 4 (port plan SS8). BM25F arithmetic order is pinned; scores are
//! compared to 6 dp against the Python goldens.

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {}
}
