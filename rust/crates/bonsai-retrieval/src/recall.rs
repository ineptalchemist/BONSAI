//! BM25F ranking over the live fold: candidate generation, never an answer.
//!
//! Scoring is textbook BM25F with fields combined at term-frequency level;
//! scores are rounded to six decimals (round-half-even, matching Python's
//! ``round``) before the sort, and terms are summed in sorted order, fields in
//! ``FIELD_ORDER``. Tie-breaks match the reference: the highest-idf term
//! anchoring the field is the *lexicographically smallest* on a tie, and the
//! matched field keeps the *first* field with the max contribution.

use std::collections::{HashMap, HashSet};

use bonsai_projection::fold::Fold;

use crate::corpus::{records, Posting, Record, ScanCorpus, Stats, FIELD_ORDER};
use crate::search::{make_hit, Hit, matched_chunk, terms_snippet, clip};
use crate::text::tokens;

const K1: f64 = 1.2;
const B: f64 = 0.75;

fn field_weight(field: &str) -> f64 {
    match field {
        "prose" => 1.0,
        "source_uri" => 2.0,
        "claim" => 2.0,
        "value" => 1.5,
        "reasonText" => 1.5,
        "name" => 2.0,
        "id" => 2.0,
        _ => 1.0,
    }
}

fn type_order(t: &str) -> u8 {
    match t {
        "belief" => 0,
        "artifact" => 1,
        "fact" => 2,
        _ => 3,
    }
}

/// Python ``round(x, ndigits=6)``: round the *exact* double value to six decimal
/// places with round-half-even. (``(x*1e6).round_ties_even()/1e6`` double-rounds,
/// e.g. it maps 2.0000005 to 2.0 where Python gives 2.000001.) 20 fixed-point
/// digits capture the exact expansion to well past the 10^-6 granularity.
fn round6(x: f64) -> f64 {
    if x == 0.0 {
        return x;
    }
    let neg = x < 0.0;
    let s = format!("{:.20}", x.abs());
    let Some((int_str, frac_str)) = s.split_once('.') else {
        return x;
    };
    if int_str.len() > 20 {
        // Far outside the score range; no representable change at 1e-6.
        return x;
    }
    let frac: Vec<u8> = frac_str.bytes().map(|b| b - b'0').collect();
    let first_dropped = frac[6];
    let sticky = frac[7..].iter().any(|&d| d != 0);
    let kept_frac: i128 = (0..6).fold(0, |acc, i| acc * 10 + frac[i] as i128);
    let int_val: i128 = int_str.parse().unwrap_or(0);
    let scaled = int_val * 1_000_000 + kept_frac;
    let round_up =
        first_dropped > 5 || (first_dropped == 5 && (sticky || frac[5] % 2 == 1));
    let rounded = scaled + round_up as i128;
    let v = rounded as f64 / 1_000_000.0;
    if neg {
        -v
    } else {
        v
    }
}

/// A posting with its score — still no fold, so still pure.
#[derive(Debug, Clone)]
pub struct Scored {
    pub posting: Posting,
    pub score: f64,
    pub matched_terms: Vec<String>,
    pub matched_field: &'static str,
}

/// A score attached to a resolved hit; ties fall back to search's order.
#[derive(Debug, Clone)]
pub struct Rated {
    pub hit: Hit,
    pub score: f64,
    pub matched_terms: Vec<String>,
}

/// Ranked hits plus the corpus statistics they were ranked against.
#[derive(Debug, Clone)]
pub struct RecallResult {
    pub results: Vec<Rated>,
    pub stats: Stats,
    pub analyzer_version: u32,
}

/// Score postings with BM25F; returns scores, not hits.
pub fn rank(
    stats: &Stats,
    postings: &[Posting],
    terms: &HashSet<String>,
) -> Vec<Scored> {
    if stats.documents == 0 || postings.is_empty() {
        return Vec::new();
    }

    let mut ordered: Vec<&String> = terms.iter().collect();
    ordered.sort();
    let mut idf: HashMap<String, f64> = HashMap::new();
    for term in &ordered {
        let frequency = stats.document_frequency.get(*term).copied().unwrap_or(0);
        if frequency > 0 {
            let n = stats.documents as f64;
            let f = frequency as f64;
            idf.insert((*term).clone(), (1.0 + (n - f + 0.5) / (f + 0.5)).ln());
        }
    }

    let mut scored: Vec<Scored> = Vec::new();
    for posting in postings {
        let matched: Vec<&String> = ordered
            .iter()
            .copied()
            .filter(|term| posting.terms.contains_key(*term) && idf.contains_key(*term))
            .collect();
        if matched.is_empty() {
            continue;
        }
        let mut contributions: HashMap<String, HashMap<&'static str, f64>> = HashMap::new();
        let mut score = 0.0;
        for term in &matched {
            let per_field = &posting.terms[*term];
            let mut virtual_tf = 0.0;
            let mut parts: HashMap<&'static str, f64> = HashMap::new();
            for field in FIELD_ORDER {
                let Some(count) = per_field.get(field) else {
                    continue;
                };
                let average = stats.average_length.get(field).copied().unwrap_or(0.0);
                if average <= 0.0 {
                    continue;
                }
                let norm = 1.0 - B + B * posting.lengths.get(field).copied().unwrap_or(0) as f64 / average;
                if norm <= 0.0 {
                    continue;
                }
                let value = field_weight(field) * *count as f64 / norm;
                virtual_tf += value;
                parts.insert(field, value);
            }
            if virtual_tf <= 0.0 {
                continue;
            }
            score += idf[*term] * virtual_tf * (K1 + 1.0) / (K1 + virtual_tf);
            contributions.insert((*term).clone(), parts);
        }
        if contributions.is_empty() {
            continue;
        }

        // The highest-idf term anchors the reported field; ties go to the
        // lexicographically smallest term (matched is sorted).
        let anchor = matched.iter().copied().fold(matched[0], |best, term| {
            if idf[term] > idf[best] {
                term
            } else {
                best
            }
        });
        let mut matched_field: &'static str = "";
        let mut best = 0.0;
        for field in FIELD_ORDER {
            let value = contributions.get(anchor).and_then(|m| m.get(field)).copied().unwrap_or(0.0);
            if value > best {
                matched_field = field;
                best = value;
            }
        }

        scored.push(Scored {
            posting: posting.clone(),
            score: round6(score),
            matched_terms: matched.into_iter().cloned().collect(),
            matched_field,
        });
    }

    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap()
            .then_with(|| {
                type_order(a.posting.record.r#type).cmp(&type_order(b.posting.record.r#type))
            })
            .then_with(|| b.posting.record.seq.cmp(&a.posting.record.seq))
            .then_with(|| a.posting.record.key.cmp(&b.posting.record.key))
    });
    scored
}

/// Rank the live records matching ``query``, with the corpus statistics.
pub fn recall_result<F>(
    folded: &Fold,
    resolve: &F,
    query: &str,
    only: Option<&HashSet<&str>>,
    kinds: Option<&HashSet<&str>>,
    require_all: bool,
) -> RecallResult
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    let terms: HashSet<String> = tokens(query).into_iter().collect();
    let corpus = ScanCorpus {
        source: records(folded, resolve, only, kinds),
    };
    let (stats, mut postings) = corpus.snapshot(&terms);
    if terms.is_empty() {
        return RecallResult { results: Vec::new(), stats, analyzer_version: 1 };
    }

    if require_all {
        postings.retain(|posting| terms.is_subset(&posting.terms.keys().cloned().collect()));
    }

    let scored = rank(&stats, &postings, &terms);

    let mut results: Vec<Rated> = Vec::new();
    for item in scored {
        let record: &Record = &item.posting.record;
        let chunks = record.fields.get(item.matched_field).map(|v| v.as_slice()).unwrap_or(&[]);
        let chunk = if chunks.is_empty() {
            String::new()
        } else {
            matched_chunk(chunks, &item.matched_terms.iter().cloned().collect())
        };
        let snippet = if item.matched_field == "prose" {
            terms_snippet(&chunk, &item.matched_terms.iter().cloned().collect())
        } else {
            clip(&chunk)
        };
        results.push(Rated {
            hit: make_hit(folded, record, item.matched_field, snippet),
            score: item.score,
            matched_terms: item.matched_terms,
        });
    }

    RecallResult {
        results,
        stats,
        analyzer_version: 1,
    }
}

/// The ranked hits alone — the shape the contract exposes.
pub fn recall<F>(
    folded: &Fold,
    resolve: &F,
    query: &str,
    only: Option<&HashSet<&str>>,
    kinds: Option<&HashSet<&str>>,
    require_all: bool,
) -> Vec<Rated>
where
    F: Fn(&str) -> Option<Vec<u8>>,
{
    recall_result(folded, resolve, query, only, kinds, require_all).results
}

#[cfg(test)]
mod tests {
    use super::round6;

    #[test]
    // The 3.14159265 / 3.141593 row is a rounding fixture, not an
    // approximation of PI.
    #[allow(clippy::approx_constant)]
    fn round6_matches_python() {
        let cases: &[(f64, f64)] = &[
            (2.0000005, 2.000001),
            (2.0000004, 2.0),
            (0.1234565, 0.123456),
            (0.1234564, 0.123456),
            (1.5, 1.5),
            (2.5, 2.5),
            (1.2345678, 1.234568),
            (9.9999999, 10.0),
            (0.0000005, 0.0),
            (123.456789, 123.456789),
            (3.14159265, 3.141593),
            (0.1, 0.1),
            (0.05, 0.05),
        ];
        for (x, want) in cases {
            assert_eq!(round6(*x), *want, "round6({x})");
        }
    }
}
