use tree_sitter::Tree;

use crate::diff::highlight::FileHighlighter;
use crate::diff::{ComputedDiff, DiffSide};

pub const DEFAULT_CACHE_BUDGET_BYTES: usize = 4 * 1024 * 1024;
const TREE_BYTES_PER_SOURCE_BYTE: usize = 4;

pub fn estimate_trees_bytes(
    old_tree: Option<&Tree>,
    old_source_len: usize,
    new_tree: Option<&Tree>,
    new_source_len: usize,
) -> usize {
    let old_bytes = if old_tree.is_some() {
        old_source_len.saturating_mul(TREE_BYTES_PER_SOURCE_BYTE)
    } else {
        0
    };
    let new_bytes = if new_tree.is_some() {
        new_source_len.saturating_mul(TREE_BYTES_PER_SOURCE_BYTE)
    } else {
        0
    };
    old_bytes.saturating_add(new_bytes)
}

struct FileCacheEntry {
    file_index: usize,
    diff: Option<ComputedDiff>,
    highlighters: Option<(FileHighlighter, FileHighlighter)>,
    trees: Option<(Option<Tree>, Option<Tree>)>,
    diff_bytes: usize,
    highlighters_bytes: usize,
    trees_bytes: usize,
}

impl FileCacheEntry {
    fn new(file_index: usize) -> Self {
        Self {
            file_index,
            diff: None,
            highlighters: None,
            trees: None,
            diff_bytes: 0,
            highlighters_bytes: 0,
            trees_bytes: 0,
        }
    }

    const fn total_bytes(&self) -> usize {
        self.diff_bytes
            .saturating_add(self.highlighters_bytes)
            .saturating_add(self.trees_bytes)
    }
}

/// Byte-bounded LRU cache for per-file derived diff state (computed rows, syntax
/// highlighters, and Tree-sitter ASTs).
///
/// The currently active file is never evicted so files larger than the budget can
/// still be viewed, and are dropped as soon as another file becomes active.
pub struct FileCache {
    entries: Vec<FileCacheEntry>,
    active_file: Option<usize>,
    total_bytes: usize,
    budget_bytes: usize,
}

impl Default for FileCache {
    fn default() -> Self {
        Self::with_budget(DEFAULT_CACHE_BUDGET_BYTES)
    }
}

impl FileCache {
    pub fn with_budget(budget_bytes: usize) -> Self {
        Self {
            entries: Vec::new(),
            active_file: None,
            total_bytes: 0,
            budget_bytes,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.active_file = None;
        self.total_bytes = 0;
    }

    pub fn remove(&mut self, file_index: usize) {
        if let Some(pos) = self.position(file_index) {
            let removed = self.entries.remove(pos);
            self.total_bytes = self.total_bytes.saturating_sub(removed.total_bytes());
        }
    }

    /// Drops only the cached `ComputedDiff` for `file_index`, preserving warm syntax
    /// highlighters and Tree-sitter ASTs.
    pub fn clear_diff(&mut self, file_index: usize) {
        if let Some(pos) = self.position(file_index) {
            let old_bytes = self.entries[pos].diff_bytes;
            self.entries[pos].diff = None;
            self.entries[pos].diff_bytes = 0;
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
        }
    }

    /// Marks `file_index` as the active file, promotes it to most-recently-used,
    /// and evicts older non-active entries over budget. Returns `true` if the
    /// active file changed.
    pub fn activate(&mut self, file_index: usize) -> bool {
        if self.active_file == Some(file_index) {
            return false;
        }
        self.active_file = Some(file_index);
        if let Some(pos) = self.position(file_index) {
            let entry = self.entries.remove(pos);
            self.entries.push(entry);
        }
        self.evict_to_budget();
        true
    }

    pub fn active_diff(&self) -> Option<&ComputedDiff> {
        let active = self.active_file?;
        self.diff(active)
    }

    pub fn diff(&self, file_index: usize) -> Option<&ComputedDiff> {
        self.entry(file_index).and_then(|e| e.diff.as_ref())
    }

    pub fn active_highlighters(&self) -> Option<(&FileHighlighter, &FileHighlighter)> {
        let active = self.active_file?;
        self.entry(active)
            .and_then(|e| e.highlighters.as_ref())
            .map(|(old_hl, new_hl)| (old_hl, new_hl))
    }

    pub fn has_trees(&self, file_index: usize) -> bool {
        self.entry(file_index).is_some_and(|e| e.trees.is_some())
    }

    pub fn syntax_tree(&self, file_index: usize, side: DiffSide) -> Option<&Tree> {
        let (old_tree, new_tree) = self.entry(file_index)?.trees.as_ref()?;
        match side {
            DiffSide::Old => old_tree.as_ref(),
            DiffSide::New => new_tree.as_ref(),
        }
    }

    pub fn set_diff(&mut self, file_index: usize, diff: ComputedDiff) {
        self.active_file = Some(file_index);
        let new_bytes = diff.estimated_bytes();
        let idx = self.touch_or_insert(file_index);
        let old_bytes = self.entries[idx].diff_bytes;
        self.entries[idx].diff = Some(diff);
        self.entries[idx].diff_bytes = new_bytes;
        self.adjust_total_bytes(old_bytes, new_bytes);
        self.evict_to_budget();
    }

    pub fn get_or_insert_highlighters(
        &mut self,
        file_index: usize,
        build: impl FnOnce() -> (FileHighlighter, FileHighlighter),
    ) -> (&FileHighlighter, &FileHighlighter) {
        self.active_file = Some(file_index);
        let idx = self.touch_or_insert(file_index);
        if self.entries[idx].highlighters.is_none() {
            let pair = build();
            let new_bytes = pair
                .0
                .estimated_bytes()
                .saturating_add(pair.1.estimated_bytes());
            let old_bytes = self.entries[idx].highlighters_bytes;
            self.entries[idx].highlighters = Some(pair);
            self.entries[idx].highlighters_bytes = new_bytes;
            self.adjust_total_bytes(old_bytes, new_bytes);
        }
        self.evict_to_budget();
        let last = self.entries.len() - 1;
        let (old_hl, new_hl) = self.entries[last]
            .highlighters
            .get_or_insert_with(|| (FileHighlighter::default(), FileHighlighter::default()));
        (old_hl, new_hl)
    }

    pub fn set_trees(
        &mut self,
        file_index: usize,
        old_tree: Option<Tree>,
        new_tree: Option<Tree>,
        new_bytes: usize,
    ) {
        self.active_file = Some(file_index);
        let idx = self.touch_or_insert(file_index);
        let old_bytes = self.entries[idx].trees_bytes;
        self.entries[idx].trees = Some((old_tree, new_tree));
        self.entries[idx].trees_bytes = new_bytes;
        self.adjust_total_bytes(old_bytes, new_bytes);
        self.evict_to_budget();
    }

    #[cfg(test)]
    pub fn has_highlighters(&self, file_index: usize) -> bool {
        self.entry(file_index)
            .is_some_and(|e| e.highlighters.is_some())
    }

    #[cfg(test)]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    fn position(&self, file_index: usize) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| e.file_index == file_index)
    }

    fn entry(&self, file_index: usize) -> Option<&FileCacheEntry> {
        self.entries
            .iter()
            .rev()
            .find(|e| e.file_index == file_index)
    }

    fn touch_or_insert(&mut self, file_index: usize) -> usize {
        if let Some(pos) = self.position(file_index) {
            if pos + 1 < self.entries.len() {
                let entry = self.entries.remove(pos);
                self.entries.push(entry);
            }
        } else {
            self.entries.push(FileCacheEntry::new(file_index));
        }
        self.entries.len() - 1
    }

    fn adjust_total_bytes(&mut self, old_bytes: usize, new_bytes: usize) {
        self.total_bytes = self
            .total_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
    }

    fn evict_to_budget(&mut self) {
        let mut idx = 0;
        while self.total_bytes > self.budget_bytes && idx < self.entries.len() {
            if self.active_file == Some(self.entries[idx].file_index) {
                idx += 1;
                continue;
            }
            let evicted = self.entries.remove(idx);
            self.total_bytes = self.total_bytes.saturating_sub(evicted.total_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;
    use crate::diff::{DiffSettings, FileDiff};

    fn sample_computed(file_index: usize, lines: usize) -> ComputedDiff {
        let mut old = String::new();
        let mut new = String::new();
        for i in 0..lines {
            let _ = writeln!(old, "let a_{i} = {i};");
            let _ = writeln!(new, "let b_{i} = {};", i + 1);
        }
        let diff = FileDiff::from_contents(format!("file_{file_index}.rs"), old, new);
        ComputedDiff::build(&diff, &DiffSettings::default(), Vec::new(), Vec::new())
    }

    #[test]
    fn test_lru_eviction_respects_budget_and_recency() {
        let d0 = sample_computed(0, 10);
        let d1 = sample_computed(1, 10);
        let d2 = sample_computed(2, 10);
        let entry_bytes = d0.estimated_bytes();
        let budget = entry_bytes * 2 + entry_bytes / 2;

        let mut cache = FileCache::with_budget(budget);
        cache.set_diff(0, d0);
        cache.set_diff(1, d1);
        assert!(cache.diff(0).is_some());
        assert!(cache.diff(1).is_some());

        // Accessing file 0 promotes it ahead of file 1 so inserting file 2 evicts file 1.
        assert!(cache.activate(0));

        cache.set_diff(2, d2);
        assert!(cache.total_bytes() <= budget);
        assert!(cache.diff(0).is_some());
        assert!(cache.diff(1).is_none());
        assert!(cache.diff(2).is_some());
    }

    #[test]
    fn test_oversized_active_file_stays_until_switched_away() {
        let small = sample_computed(0, 5);
        let huge = sample_computed(1, 200);
        let budget = small.estimated_bytes() * 2;
        assert!(huge.estimated_bytes() > budget);

        let mut cache = FileCache::with_budget(budget);
        cache.set_diff(0, small);
        cache.set_diff(1, huge);
        // Active oversized file stays, older file evicted.
        assert!(cache.diff(0).is_none());
        assert!(cache.diff(1).is_some());
        assert!(cache.active_diff().is_some());

        // Switching to another file immediately evicts the oversized entry.
        assert!(cache.activate(2));
        assert!(cache.diff(1).is_none());
        assert_eq!(cache.total_bytes(), 0);
    }

    #[test]
    fn test_replacing_diff_preserves_highlighters_and_tracks_bytes() {
        let mut cache = FileCache::with_budget(DEFAULT_CACHE_BUDGET_BYTES);
        let small = sample_computed(0, 5);
        let large = sample_computed(0, 40);
        let large_diff_bytes = large.estimated_bytes();

        cache.set_diff(0, small);
        let mut built_count = 0;
        cache.get_or_insert_highlighters(0, || {
            built_count += 1;
            (
                FileHighlighter::new("fn a() {}\n", "a.rs"),
                FileHighlighter::new("fn b() {}\n", "a.rs"),
            )
        });
        let hl_bytes = cache
            .active_highlighters()
            .map(|(o, n)| o.estimated_bytes() + n.estimated_bytes())
            .unwrap();
        assert_eq!(built_count, 1);

        // Replacing diff keeps highlighters and updates total_bytes accurately.
        cache.set_diff(0, large);
        assert!(cache.has_highlighters(0));
        assert_eq!(cache.total_bytes(), large_diff_bytes + hl_bytes);

        cache.get_or_insert_highlighters(0, || {
            built_count += 1;
            (FileHighlighter::default(), FileHighlighter::default())
        });
        assert_eq!(built_count, 1);

        cache.remove(0);
        assert_eq!(cache.total_bytes(), 0);
        assert!(cache.diff(0).is_none());
    }

    #[test]
    fn test_clear_diff_preserves_highlighters_and_trees_and_updates_bytes() {
        let mut cache = FileCache::with_budget(DEFAULT_CACHE_BUDGET_BYTES);
        let diff = sample_computed(0, 12);
        cache.set_diff(0, diff);
        cache.get_or_insert_highlighters(0, || {
            (
                FileHighlighter::new("fn a() {}\n", "a.rs"),
                FileHighlighter::new("fn b() {}\n", "a.rs"),
            )
        });
        cache.set_trees(0, None, None, 128);
        let hl_bytes = cache
            .active_highlighters()
            .map(|(o, n)| o.estimated_bytes() + n.estimated_bytes())
            .unwrap();

        cache.clear_diff(0);
        assert!(cache.diff(0).is_none());
        assert!(cache.has_highlighters(0));
        assert!(cache.has_trees(0));
        assert_eq!(cache.total_bytes(), hl_bytes + 128);
    }
}
