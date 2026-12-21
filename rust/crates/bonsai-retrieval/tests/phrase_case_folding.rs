//! Phrase search must return snippets cut from the original text even when
//! full lowercasing expands a character (U+0130 is one source char but two
//! lowered chars).

use bonsai_projection::fold::{Belief, Fold};
use bonsai_retrieval::search::{search, Hit};

fn search_belief(body: &str, query: &str, match_: &str, case_sensitive: bool) -> Vec<Hit> {
    let digest = "a".repeat(64);
    let mut folded = Fold::default();
    folded.beliefs.insert(
        digest.clone(),
        Belief {
            digest: digest.clone(),
            author: "human".to_string(),
            seq: 1,
            standing: "live".to_string(),
            supersedes: None,
            current: true,
            scarred_by: None,
        },
    );
    let resolve = |key: &str| (key == digest).then(|| body.as_bytes().to_vec());
    search(
        &folded,
        &resolve,
        query,
        None,
        None,
        None,
        None,
        match_,
        false,
        case_sensitive,
    )
}

#[test]
fn case_insensitive_phrase_snippet_handles_expanding_lowercase() {
    let body = format!("{}alpha", "İ".repeat(70));
    let hits = search_belief(&body, "alpha", "phrase", false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "prose");
    let expected = format!("...{}alpha", "İ".repeat(60));
    assert_eq!(hits[0].snippet, expected);
    assert_eq!(hits[0].snippet.chars().count(), 68);
    assert!(hits[0].snippet.contains("alpha"));

    let sensitive = search_belief(&body, "alpha", "phrase", true);
    assert_eq!(sensitive.len(), 1);
    assert_eq!(sensitive[0].snippet, expected);
}

#[test]
fn expansion_before_multiple_matches_keeps_each_modes_window() {
    let body = format!("{}Alpha {}alpha", "İ".repeat(70), "İ".repeat(70));
    let first = format!("...{}Alpha {}...", "İ".repeat(60), "İ".repeat(59));
    let second = format!("...{}alpha", "İ".repeat(60));

    let insensitive = search_belief(&body, "alpha", "phrase", false);
    assert_eq!(insensitive.len(), 1);
    assert_eq!(insensitive[0].snippet, first);

    let upper_query = search_belief(&body, "ALPHA", "phrase", false);
    assert_eq!(upper_query.len(), 1);
    assert_eq!(upper_query[0].snippet, first);

    let sensitive_lower = search_belief(&body, "alpha", "phrase", true);
    assert_eq!(sensitive_lower.len(), 1);
    assert_eq!(sensitive_lower[0].snippet, second);

    let sensitive_mixed = search_belief(&body, "Alpha", "phrase", true);
    assert_eq!(sensitive_mixed.len(), 1);
    assert_eq!(sensitive_mixed[0].snippet, first);

    assert!(search_belief(&body, "ALPHA", "phrase", true).is_empty());
}

#[test]
fn phrase_query_with_expanding_chars_snippets_matched_original_span() {
    // The match is after 70 expanded chars and covers "İ\u{0307}" (two
    // original chars); its lowered form is three chars.
    let body = format!("{}xİ\u{307}{}", "İ".repeat(70), "y".repeat(80));
    let expected = format!("...{}xİ\u{307}{}...", "İ".repeat(59), "y".repeat(60));
    for case_sensitive in [false, true] {
        let hits = search_belief(&body, "İ\u{307}", "phrase", case_sensitive);
        assert_eq!(hits.len(), 1, "case_sensitive={case_sensitive}");
        assert_eq!(hits[0].snippet, expected);
    }

    // "İ" lowercases to two chars but still matches one original char; a
    // two-char lowered query "i\u{307}" also matches that one original char.
    let body = format!("{}İ{}", "x".repeat(80), "y".repeat(80));
    let expected = format!("...{}İ{}...", "x".repeat(60), "y".repeat(60));
    for query in ["İ", "i\u{307}"] {
        let hits = search_belief(&body, query, "phrase", false);
        assert_eq!(hits.len(), 1, "query={query:?}");
        assert_eq!(hits[0].snippet, expected);
    }
}

#[test]
fn phrase_matches_final_sigma_both_directions() {
    let upper = "ΟΔΟΣ";
    let lower = "οδος";
    for (body, query, expected) in [
        (upper, lower, upper),
        (lower, "ΟΔΟΣ", lower),
        (upper, "ΟΔΟΣ", upper),
        (lower, lower, lower),
    ] {
        let hits = search_belief(body, query, "phrase", false);
        assert_eq!(hits.len(), 1, "body={body:?} query={query:?}");
        assert_eq!(hits[0].matched_field, "prose");
        assert_eq!(hits[0].snippet, expected);
    }
    assert!(search_belief(upper, lower, "phrase", true).is_empty());
    let sensitive = search_belief(upper, upper, "phrase", true);
    assert_eq!(sensitive.len(), 1);
    assert_eq!(sensitive[0].snippet, upper);
}

#[test]
fn final_sigma_snippet_window_aligns_with_expansions() {
    let body = format!("{}ΟΔΟΣ{}", "İ".repeat(70), ".".repeat(80));
    let expected = format!("...{}ΟΔΟΣ{}...", "İ".repeat(60), ".".repeat(60));
    for query in ["οδος", "ΟΔΟΣ"] {
        let hits = search_belief(&body, query, "phrase", false);
        assert_eq!(hits.len(), 1, "query={query:?}");
        assert_eq!(hits[0].snippet, expected);
    }
}

#[test]
fn medial_and_final_sigma_stay_distinct() {
    let medial_body = "ΟΔΟΣΑ";
    assert!(search_belief(medial_body, "οδος", "phrase", false).is_empty());
    let hits = search_belief(medial_body, "οδοσα", "phrase", false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet, medial_body);

    let final_body = "ΟΔΟΣ";
    assert!(search_belief(final_body, "οδοσ", "phrase", false).is_empty());
    let hits = search_belief(final_body, "οδος", "phrase", false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet, final_body);

    // Case-ignorable combining mark before a following cased letter makes
    // sigma medial, not final.
    let marked = "ΟΔΟΣ\u{301}Α";
    let hits = search_belief(marked, "οδοσ\u{301}α", "phrase", false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet, marked);
    assert!(search_belief(marked, "οδος\u{301}α", "phrase", false).is_empty());
}

#[test]
fn terms_mode_snippet_stays_original_on_expanding_text() {
    let body = format!("{}alpha", "İ".repeat(70));
    let expected = format!("...{}alpha", "İ".repeat(60));
    let hits = search_belief(&body, "alpha", "terms", false);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].matched_field, "prose");
    assert_eq!(hits[0].snippet, expected);
}
