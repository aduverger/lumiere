use std::cell::RefCell;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// Reusable `nucleo-matcher` wrapper with a shared UTF-32 scratch buffer.
pub struct FuzzyMatcher {
    matcher: Matcher,
    haystack_buf: Vec<char>,
}

impl Default for FuzzyMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl FuzzyMatcher {
    pub fn new() -> Self {
        Self {
            matcher: Matcher::new(Config::DEFAULT),
            haystack_buf: Vec::new(),
        }
    }

    pub fn parse_pattern(query: &str) -> Pattern {
        Pattern::parse(query, CaseMatching::Smart, Normalization::Smart)
    }

    pub fn score(&mut self, pattern: &Pattern, text: &str) -> Option<u32> {
        self.haystack_buf.clear();
        let haystack = Utf32Str::new(text, &mut self.haystack_buf);
        pattern.score(haystack, &mut self.matcher)
    }

    pub fn indices(&mut self, pattern: &Pattern, text: &str, out: &mut Vec<u32>) -> Option<u32> {
        self.haystack_buf.clear();
        let haystack = Utf32Str::new(text, &mut self.haystack_buf);
        out.clear();
        pattern.indices(haystack, &mut self.matcher, out)
    }
}

thread_local! {
    static SCRATCH_MATCHER: RefCell<FuzzyMatcher> = RefCell::new(FuzzyMatcher::new());
}

/// Filters and ranks `items` against `query` using smart-case fuzzy matching.
///
/// Preserves original order when `query` is empty; otherwise returns matching item
/// indices sorted by descending score with original index breaking ties.
pub fn fuzzy_filter_indices<T>(
    items: &[T],
    query: &str,
    mut text_of: impl FnMut(&T) -> &str,
) -> Vec<usize> {
    fuzzy_filter_multi(items, query, |item, visit| visit(text_of(item)))
}

/// Filters and ranks `items` where each item can match any of multiple candidate strings,
/// keeping the highest score per item.
pub fn fuzzy_filter_multi<T>(
    items: &[T],
    query: &str,
    mut candidates_of: impl FnMut(&T, &mut dyn FnMut(&str)),
) -> Vec<usize> {
    if query.is_empty() {
        return (0..items.len()).collect();
    }

    let pattern = FuzzyMatcher::parse_pattern(query);
    let mut scored: Vec<(usize, u32)> = Vec::new();
    SCRATCH_MATCHER.with(|cell| {
        let mut matcher = cell.borrow_mut();
        for (idx, item) in items.iter().enumerate() {
            let mut best: Option<u32> = None;
            candidates_of(item, &mut |candidate| {
                if let Some(score) = matcher.score(&pattern, candidate) {
                    best = Some(best.map_or(score, |prev| prev.max(score)));
                }
            });
            if let Some(score) = best {
                scored.push((idx, score));
            }
        }
    });

    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.into_iter().map(|(idx, _)| idx).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fuzzy_filter_indices_preserves_order_on_empty_and_ranks_matches() {
        let items = ["src/a_b_c.rs", "src/abc.rs", "src/xyz.rs"];
        assert_eq!(fuzzy_filter_indices(&items, "", |s| s), vec![0, 1, 2]);
        assert_eq!(fuzzy_filter_indices(&items, "abc", |s| s), vec![1, 0]);
        assert_eq!(
            fuzzy_filter_indices(&items, "ABC", |s| s),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn test_fuzzy_filter_multi_uses_best_candidate_per_item() {
        let items = [
            ("Working tree", Some("HEAD..-")),
            ("origin/main", Some("origin/main...-")),
            ("feat/search", Some("feat/search...-")),
        ];
        let matched = fuzzy_filter_multi(&items, "head", |&(label, spec), visit| {
            visit(label);
            if let Some(spec) = spec {
                visit(spec);
            }
        });
        assert_eq!(matched, vec![0]);
    }
}
