//! The tokenizer: one definition of a term, and the analyzer version.
//!
//! Search and ranking must agree on what a word is, and the scar gate needs a
//! deterministic token bag of a belief's prose. Both facts come from one
//! character class — ASCII ``[A-Za-z0-9]+``, casefolded — so there is one
//! tokenizer. A non-ASCII letter separates tokens (``Straße`` is ``stra`` +
//! ``e``); text with no ASCII letters produces no tokens. ``claim_key`` returns
//! an empty bag for tokenless prose, which callers must treat as *absent*, never
//! as a key.

/// Bumped whenever tokenization changes. Part of every index envelope.
pub const ANALYZER_VERSION: u32 = 1;

/// Bumped whenever `claim_key` changes (a scar key is derived state).
pub const SCAR_KEY_VERSION: u32 = 1;

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// The token sequence of ``text`` — the analyzer's only public shape.
///
/// Offsets are character indices (not byte offsets), matching Python's
/// ``str`` semantics, so a snippet window over non-ASCII text stays valid.
pub fn token_spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut token = String::new();
    let mut char_idx = 0;
    for ch in text.chars() {
        let is_tok = ch.is_ascii() && is_token_byte(ch as u8);
        if is_tok {
            if start.is_none() {
                start = Some(char_idx);
            }
            token.push(ch.to_ascii_lowercase());
        } else if let Some(s) = start.take() {
            out.push((s, char_idx, std::mem::take(&mut token)));
        }
        char_idx += 1;
    }
    if let Some(s) = start {
        out.push((s, char_idx, token));
    }
    out
}

/// The token sequence of ``text``.
pub fn tokens(text: &str) -> Vec<String> {
    token_spans(text).into_iter().map(|(_, _, t)| t).collect()
}

/// The order-insensitive token bag of a claim — a scar and gate key.
///
/// An empty vector means "no analyzable tokens"; callers must treat it as
/// absent, never as a key.
pub fn claim_key(text: &str) -> Vec<String> {
    let mut bag: Vec<String> = tokens(text);
    bag.sort();
    bag.dedup();
    bag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_ascii() {
        assert_eq!(tokens("Hello, World-42"), vec!["hello", "world", "42"]);
    }

    #[test]
    fn non_ascii_separates() {
        // "Straße" -> "stra" + "e" (the ASCII class has a documented cost).
        assert_eq!(tokens("Stra\u{df}e"), vec!["stra", "e"]);
    }

    #[test]
    fn tokenless_is_empty() {
        assert!(tokens("月はチーズ").is_empty());
    }

    #[test]
    fn claim_key_is_sorted_unique_bag() {
        assert_eq!(
            claim_key("The moon is made of cheese!"),
            vec!["cheese", "is", "made", "moon", "of", "the"]
        );
        // A different spelling with the same token bag has the same key.
        assert_eq!(
            claim_key("Of cheese the moon is made."),
            claim_key("The moon is made of cheese.")
        );
        // A repeated word collapses: the key is a set, not a multiset
        // (parity with Python's `sorted(set(tokens))`).
        assert_eq!(
            claim_key("moon moon is cheese"),
            vec!["cheese", "is", "moon"]
        );
    }

    #[test]
    fn spans_are_char_offsets() {
        // The first token starts after a two-byte non-ASCII char.
        let spans = token_spans("é alpha");
        assert_eq!(spans[0], (2, 7, "alpha".to_string()));
    }
}
