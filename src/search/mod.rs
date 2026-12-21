mod fuzzy;
pub mod global;

pub use fuzzy::{fuzzy_filter_indices, fuzzy_filter_multi};

use crate::diff::{ChangeType, DiffFullscreen, DiffLine, DiffSide};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub line_index: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub side: DiffSide,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineSearchMatches<'a> {
    matches: &'a [SearchMatch],
    current_offset: Option<usize>,
}

impl<'a> LineSearchMatches<'a> {
    pub const EMPTY: Self = Self {
        matches: &[],
        current_offset: None,
    };

    pub const fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }

    pub const fn as_slice(&self) -> &'a [SearchMatch] {
        self.matches
    }

    pub fn match_at(&self, byte_pos: usize) -> Option<bool> {
        self.matches
            .iter()
            .enumerate()
            .find(|(_, m)| byte_pos >= m.start_col && byte_pos < m.end_col)
            .map(|(idx, _)| self.current_offset == Some(idx))
    }
}

#[derive(Default, Clone)]
pub struct SearchState {
    active: bool,
    query: String,
    matches: Vec<SearchMatch>,
    current_match: Option<usize>,
    dirty: bool,
    last_fullscreen: DiffFullscreen,
    last_unified: bool,
}

/// Finds all case-insensitive occurrences of `query_lower` in `text`, returning valid
/// UTF-8 byte ranges into the original `text`.
fn find_case_insensitive_byte_ranges(text: &str, query_lower: &str) -> Vec<(usize, usize)> {
    if query_lower.is_empty() || text.is_empty() {
        return Vec::new();
    }

    if text.is_ascii() && query_lower.is_ascii() {
        let text_lower = text.to_ascii_lowercase();
        let query_len = query_lower.len();
        let mut ranges = Vec::new();
        let mut start = 0;
        while let Some(pos) = text_lower[start..].find(query_lower) {
            let abs_pos = start + pos;
            ranges.push((abs_pos, abs_pos + query_len));
            start = abs_pos + 1;
        }
        return ranges;
    }

    // Build lowered text while mapping each lowered byte index back to its original
    // char's (start_byte, end_byte) in `text` so multi-byte and expanding case folds
    // (like 'İ' -> "i\u{307}") always produce valid UTF-8 slice boundaries.
    let mut text_lower = String::with_capacity(text.len());
    let mut orig_bounds: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lower_ch in ch.to_lowercase() {
            let start_len = text_lower.len();
            text_lower.push(lower_ch);
            for _ in start_len..text_lower.len() {
                orig_bounds.push((orig_start, orig_end));
            }
        }
    }

    let query_len = query_lower.len();
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < text_lower.len() {
        let Some(pos) = text_lower[start..].find(query_lower) else {
            break;
        };
        let abs_pos = start + pos;
        let abs_end = abs_pos + query_len;
        if let (Some(&(orig_start, _)), Some(&(_, orig_end))) = (
            orig_bounds.get(abs_pos),
            orig_bounds.get(abs_end.saturating_sub(1)),
        ) {
            if orig_start < orig_end {
                ranges.push((orig_start, orig_end));
            }
        }
        let step = text_lower[abs_pos..]
            .chars()
            .next()
            .map_or(1, char::len_utf8);
        start = abs_pos + step;
    }
    ranges
}

impl SearchState {
    pub fn start_forward(&mut self) {
        self.active = true;
        self.clear();
    }

    pub fn cancel(&mut self) {
        self.active = false;
        self.clear();
    }

    pub fn clear(&mut self) {
        self.query.clear();
        self.matches.clear();
        self.current_match = None;
        self.dirty = false;
    }

    pub fn confirm(&mut self) {
        self.active = false;
    }

    pub fn push_char(&mut self, c: char) {
        self.query.push(c);
        self.dirty = true;
    }

    pub fn pop_char(&mut self) {
        if self.query.pop().is_some() {
            self.mark_query_changed();
        }
    }

    pub fn edit_query(&mut self, edit: impl FnOnce(&mut String)) {
        edit(&mut self.query);
        self.mark_query_changed();
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.mark_query_changed();
    }

    fn mark_query_changed(&mut self) {
        if self.query.is_empty() {
            self.matches.clear();
            self.current_match = None;
            self.dirty = false;
        } else {
            self.dirty = true;
        }
    }

    pub fn invalidate(&mut self) {
        if !self.query.is_empty() {
            self.dirty = true;
        }
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn has_query(&self) -> bool {
        !self.query.is_empty()
    }

    fn push_line_matches(
        &mut self,
        line_index: usize,
        line: Option<&(usize, String)>,
        side: DiffSide,
        query_lower: &str,
    ) {
        let Some((_, text)) = line else {
            return;
        };
        for (start_col, end_col) in find_case_insensitive_byte_ranges(text, query_lower) {
            self.matches.push(SearchMatch {
                line_index,
                start_col,
                end_col,
                side,
            });
        }
    }

    pub fn sync(&mut self, lines: &[DiffLine], fullscreen: DiffFullscreen, unified: bool) {
        if !self.dirty && self.last_fullscreen == fullscreen && self.last_unified == unified {
            return;
        }
        self.update_matches(lines, fullscreen, unified);
    }

    fn update_matches(&mut self, lines: &[DiffLine], fullscreen: DiffFullscreen, unified: bool) {
        self.dirty = false;
        self.last_fullscreen = fullscreen;
        self.last_unified = unified;

        if self.query.is_empty() {
            self.matches.clear();
            self.current_match = None;
            return;
        }

        let prev_match = self
            .current_match
            .and_then(|idx| self.matches.get(idx))
            .map(|m| (m.line_index, m.start_col, m.end_col, m.side));

        self.matches.clear();
        let query_lower = self.query.to_lowercase();

        for (i, line) in lines.iter().enumerate() {
            if unified {
                if line.hidden_lines > 0 {
                    continue;
                }
                match line.change_type {
                    ChangeType::Delete => {
                        self.push_line_matches(
                            i,
                            line.old_line.as_ref(),
                            DiffSide::Old,
                            &query_lower,
                        );
                    }
                    ChangeType::Insert | ChangeType::Equal => {
                        self.push_line_matches(
                            i,
                            line.new_line.as_ref(),
                            DiffSide::New,
                            &query_lower,
                        );
                    }
                    ChangeType::Modified => {
                        self.push_line_matches(
                            i,
                            line.old_line.as_ref(),
                            DiffSide::Old,
                            &query_lower,
                        );
                        self.push_line_matches(
                            i,
                            line.new_line.as_ref(),
                            DiffSide::New,
                            &query_lower,
                        );
                    }
                }
            } else {
                if !matches!(fullscreen, DiffFullscreen::NewOnly) {
                    self.push_line_matches(i, line.old_line.as_ref(), DiffSide::Old, &query_lower);
                }
                if !matches!(fullscreen, DiffFullscreen::OldOnly) {
                    self.push_line_matches(i, line.new_line.as_ref(), DiffSide::New, &query_lower);
                }
            }
        }

        if let Some((line_idx, start, end, side)) = prev_match {
            self.current_match = self.matches.iter().position(|m| {
                m.line_index == line_idx
                    && m.start_col == start
                    && m.end_col == end
                    && m.side == side
            });

            if self.current_match.is_none() && !self.matches.is_empty() {
                self.current_match = self
                    .matches
                    .iter()
                    .position(|m| m.line_index >= line_idx)
                    .or(Some(0));
            }
        }
    }

    pub fn find_next(&mut self) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let next = (self.current_match.unwrap_or(0) + 1) % self.matches.len();
        self.current_match = Some(next);
        Some(self.matches[next].line_index)
    }

    pub fn find_prev(&mut self) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let current = self.current_match.unwrap_or(0);
        let prev = if current == 0 {
            self.matches.len() - 1
        } else {
            current - 1
        };
        self.current_match = Some(prev);
        Some(self.matches[prev].line_index)
    }

    pub fn jump_to_first_match(&mut self, current_scroll: usize) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let idx = self
            .matches
            .iter()
            .position(|m| m.line_index >= current_scroll)
            .unwrap_or(0);
        self.current_match = Some(idx);
        Some(self.matches[idx].line_index)
    }

    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    pub fn current_match_index(&self) -> Option<usize> {
        self.current_match
    }

    pub fn get_matches_for_line(&self, line_index: usize, side: DiffSide) -> LineSearchMatches<'_> {
        if self.matches.is_empty() {
            return LineSearchMatches::EMPTY;
        }
        let target = (line_index, side);
        let start = self
            .matches
            .partition_point(|m| (m.line_index, m.side) < target);
        if start == self.matches.len() {
            return LineSearchMatches::EMPTY;
        }
        let tail = &self.matches[start..];
        let count = tail.partition_point(|m| (m.line_index, m.side) == target);
        if count == 0 {
            return LineSearchMatches::EMPTY;
        }
        let end = start + count;
        let current_offset = self
            .current_match
            .filter(|&idx| idx >= start && idx < end)
            .map(|idx| idx - start);
        LineSearchMatches {
            matches: &self.matches[start..end],
            current_offset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::compute_side_by_side;

    #[test]
    fn test_search_handles_multibyte_utf8_and_expanding_case_folds_without_panicking() {
        let lines = compute_side_by_side("", "café CAFÉ İstanbul ⚠️ éé\n", 4);
        let mut search = SearchState::default();
        search.set_query("é");
        search.sync(&lines, DiffFullscreen::NewOnly, false);
        assert_eq!(search.match_count(), 4);
        let text = &lines[0].new_line.as_ref().unwrap().1;
        for m in &search.matches {
            assert!(text.is_char_boundary(m.start_col));
            assert!(text.is_char_boundary(m.end_col));
            assert_eq!(text[m.start_col..m.end_col].to_lowercase(), "é");
        }

        // 'İ' expands to 2 code points on .to_lowercase()
        search.set_query("istanbul");
        search.sync(&lines, DiffFullscreen::NewOnly, false);
        for m in &search.matches {
            assert!(text.is_char_boundary(m.start_col));
            assert!(text.is_char_boundary(m.end_col));
        }
    }

    #[test]
    fn test_binary_search_line_matches_and_sync_fullscreen_tracking() {
        let lines = compute_side_by_side("alpha beta\nfoo foo\n", "alpha gamma\nfoo bar foo\n", 4);
        let mut search = SearchState::default();
        search.set_query("foo");
        search.sync(&lines, DiffFullscreen::None, false);
        assert_eq!(search.match_count(), 4);

        // No matches on line 0; line 1 has two on Old and two on New.
        assert!(search.get_matches_for_line(0, DiffSide::Old).is_empty());
        assert!(search.get_matches_for_line(0, DiffSide::New).is_empty());
        assert_eq!(
            search
                .get_matches_for_line(1, DiffSide::Old)
                .as_slice()
                .len(),
            2
        );
        assert_eq!(
            search
                .get_matches_for_line(1, DiffSide::New)
                .as_slice()
                .len(),
            2
        );

        // Advance current match onto the second Old match (index 1), then first New match (index 2).
        search.jump_to_first_match(0);
        assert_eq!(
            search.get_matches_for_line(1, DiffSide::Old).match_at(0),
            Some(true)
        );
        assert_eq!(
            search.get_matches_for_line(1, DiffSide::Old).match_at(4),
            Some(false)
        );
        assert_eq!(
            search.get_matches_for_line(1, DiffSide::Old).match_at(3),
            None
        );

        search.find_next();
        search.find_next();
        assert_eq!(
            search.get_matches_for_line(1, DiffSide::Old).match_at(0),
            Some(false)
        );
        assert_eq!(
            search.get_matches_for_line(1, DiffSide::New).match_at(0),
            Some(true)
        );

        // Switching fullscreen recomputes automatically in `sync` without manual invalidation.
        search.sync(&lines, DiffFullscreen::NewOnly, false);
        assert_eq!(search.match_count(), 2);
        assert!(search.get_matches_for_line(1, DiffSide::Old).is_empty());
        assert_eq!(
            search
                .get_matches_for_line(1, DiffSide::New)
                .as_slice()
                .len(),
            2
        );

        // Clearing query empties matches immediately.
        search.edit_query(String::clear);
        assert_eq!(search.match_count(), 0);
        assert!(search.get_matches_for_line(1, DiffSide::New).is_empty());
    }

    #[test]
    fn test_unified_search_deduplicates_equal_lines_and_separates_deleted_inserted_sides() {
        let split = compute_side_by_side("same foo\nold foo\n", "same foo\nnew foo\n", 4);
        let (unified, _) = crate::diff::project_unified_rows(&split);
        let mut search = SearchState::default();
        search.set_query("foo");
        search.sync(&unified, DiffFullscreen::None, true);

        // Equal row 0 is indexed once (on New), Delete row 1 on Old, Insert row 2 on New.
        assert_eq!(search.match_count(), 3);
        assert!(search.get_matches_for_line(0, DiffSide::Old).is_empty());
        assert_eq!(
            search
                .get_matches_for_line(0, DiffSide::New)
                .as_slice()
                .len(),
            1
        );
        assert_eq!(
            search
                .get_matches_for_line(1, DiffSide::Old)
                .as_slice()
                .len(),
            1
        );
        assert!(search.get_matches_for_line(1, DiffSide::New).is_empty());
        assert_eq!(
            search
                .get_matches_for_line(2, DiffSide::New)
                .as_slice()
                .len(),
            1
        );
    }
}
