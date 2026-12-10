//! Global fuzzy search index across all files in a diff.

use std::fmt::Write;

use super::FuzzyMatcher;
use crate::diff::{compute_side_by_side, ChangeType, DiffLine, DiffSide, FileDiff};

const MAX_RESULTS: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalSearchEntry {
    pub file_index: usize,
    pub sbs_line_index: usize,
    pub side: DiffSide,
    pub line_no: usize,
    pub change: ChangeType,
    pub prefix_chars: usize,
    pub haystack: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScoredResult {
    pub entry_index: usize,
    pub score: u32,
    pub match_indices: Vec<u32>,
}

pub struct GlobalSearchIndex {
    entries: Vec<GlobalSearchEntry>,
    matcher: FuzzyMatcher,
}

impl GlobalSearchIndex {
    pub fn build(file_diffs: &[FileDiff], tab_width: usize) -> Self {
        let mut entries = Vec::new();
        for (file_idx, file) in file_diffs.iter().enumerate() {
            if file.is_binary {
                continue;
            }
            let sbs = compute_side_by_side(&file.old_content, &file.new_content, tab_width);
            index_file_sbs_entries(&mut entries, file_idx, &file.filename, &sbs);
        }

        Self {
            entries,
            matcher: FuzzyMatcher::new(),
        }
    }

    pub fn search(&mut self, query: &str) -> Vec<ScoredResult> {
        if query.is_empty() {
            return Vec::new();
        }

        let pattern = FuzzyMatcher::parse_pattern(query);
        let mut scored: Vec<ScoredResult> = Vec::with_capacity(self.entries.len() / 4);
        let mut indices_buf: Vec<u32> = Vec::new();

        for (i, entry) in self.entries.iter().enumerate() {
            if let Some(score) = self
                .matcher
                .indices(&pattern, &entry.haystack, &mut indices_buf)
            {
                scored.push(ScoredResult {
                    entry_index: i,
                    score,
                    match_indices: indices_buf.clone(),
                });
            }
        }

        let cmp = |a: &ScoredResult, b: &ScoredResult| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.entry_index.cmp(&b.entry_index))
        };
        if scored.len() > MAX_RESULTS {
            scored.select_nth_unstable_by(MAX_RESULTS, cmp);
            scored.truncate(MAX_RESULTS);
        }
        scored.sort_by(cmp);
        scored
    }

    pub fn entry(&self, index: usize) -> Option<&GlobalSearchEntry> {
        self.entries.get(index)
    }

    pub fn entries(&self) -> &[GlobalSearchEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn index_file_sbs_entries(
    entries: &mut Vec<GlobalSearchEntry>,
    file_index: usize,
    filename: &str,
    sbs: &[DiffLine],
) {
    let filename_chars = filename.chars().count();
    let mut push_line = |sbs_line_index: usize,
                         change: ChangeType,
                         side: DiffSide,
                         line: Option<&(usize, String)>| {
        let Some((line_no, text)) = line else {
            return;
        };
        if text.trim().is_empty() {
            return;
        }
        let mut haystack = String::with_capacity(filename.len() + 10 + text.len());
        let _ = write!(haystack, "{filename}:{line_no}  ");
        let prefix_chars = filename_chars + (haystack.len() - filename.len());
        haystack.push_str(text);
        entries.push(GlobalSearchEntry {
            file_index,
            sbs_line_index,
            side,
            line_no: *line_no,
            change,
            prefix_chars,
            haystack,
        });
    };

    for (sbs_idx, line) in sbs.iter().enumerate() {
        let change = line.change_type;
        match change {
            ChangeType::Equal | ChangeType::Insert => {
                push_line(sbs_idx, change, DiffSide::New, line.new_line.as_ref());
            }
            ChangeType::Delete => {
                push_line(sbs_idx, change, DiffSide::Old, line.old_line.as_ref());
            }
            ChangeType::Modified => {
                push_line(sbs_idx, change, DiffSide::Old, line.old_line.as_ref());
                push_line(sbs_idx, change, DiffSide::New, line.new_line.as_ref());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_global_search_index_skips_binary_tracks_change_types_and_utf8_prefix() {
        let mut binary = FileDiff::from_contents("img.png".into(), "old".into(), "new".into());
        binary.is_binary = true;
        let text = FileDiff::from_contents(
            "café/mod.rs".into(),
            "fn old_name() {}\nkeep\n".into(),
            "fn new_name() {}\nkeep\n".into(),
        );

        let mut index = GlobalSearchIndex::build(&[binary, text], 4);
        assert_eq!(index.len(), 3);
        let entry = index.entry(0).unwrap();
        assert_eq!(entry.file_index, 1);
        assert_eq!(entry.change, ChangeType::Modified);
        assert_eq!(entry.side, DiffSide::Old);
        assert_eq!(
            entry
                .haystack
                .chars()
                .take(entry.prefix_chars)
                .collect::<String>(),
            "café/mod.rs:1  "
        );

        let results = index.search("new_name");
        assert_eq!(results.len(), 1);
        let hit = index.entry(results[0].entry_index).unwrap();
        assert_eq!(hit.side, DiffSide::New);
        assert_eq!(hit.line_no, 1);
        assert!(!results[0].match_indices.is_empty());
    }
}
