use super::{ChangeType, DiffLine, DiffSide, InlineSegment};

/// Configured diff layout policy.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DiffLayout {
    #[default]
    Auto,
    Split,
    Unified,
}

/// Concrete layout active for the current diff pane width.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum ActiveDiffLayout {
    #[default]
    Split,
    Unified,
}

/// Minimum diff-pane width (in columns) required for `DiffLayout::Auto` to use split view.
pub const AUTO_SPLIT_MIN_WIDTH: u16 = 160;

impl DiffLayout {
    #[must_use]
    pub const fn resolve(self, diff_pane_width: u16) -> ActiveDiffLayout {
        match self {
            Self::Split => ActiveDiffLayout::Split,
            Self::Unified => ActiveDiffLayout::Unified,
            Self::Auto => {
                if diff_pane_width >= AUTO_SPLIT_MIN_WIDTH {
                    ActiveDiffLayout::Split
                } else {
                    ActiveDiffLayout::Unified
                }
            }
        }
    }
}

/// One row in a zero-copy unified projection, referencing a canonical split row by index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnifiedRow {
    Equal(u32),
    Delete(u32),
    Insert(u32),
}

#[derive(Clone, Copy, Debug)]
enum RowMode {
    Full,
    DeleteOnly,
    InsertOnly,
}

impl UnifiedRow {
    const fn parts(self) -> (usize, RowMode) {
        match self {
            Self::Equal(idx) => (idx as usize, RowMode::Full),
            Self::Delete(idx) => (idx as usize, RowMode::DeleteOnly),
            Self::Insert(idx) => (idx as usize, RowMode::InsertOnly),
        }
    }
}

/// Zero-copy borrowed view of one diff row (split or unified).
#[derive(Clone, Copy, Debug)]
pub struct DiffRowRef<'a> {
    row: &'a DiffLine,
    mode: RowMode,
}

impl<'a> DiffRowRef<'a> {
    #[must_use]
    pub const fn old_line(&self) -> Option<&'a (usize, String)> {
        match self.mode {
            RowMode::InsertOnly => None,
            RowMode::Full | RowMode::DeleteOnly => self.row.old_line.as_ref(),
        }
    }

    #[must_use]
    pub const fn new_line(&self) -> Option<&'a (usize, String)> {
        match self.mode {
            RowMode::DeleteOnly => None,
            RowMode::Full | RowMode::InsertOnly => self.row.new_line.as_ref(),
        }
    }

    #[must_use]
    pub const fn change_type(&self) -> ChangeType {
        match self.mode {
            RowMode::Full => self.row.change_type,
            RowMode::DeleteOnly => ChangeType::Delete,
            RowMode::InsertOnly => ChangeType::Insert,
        }
    }

    #[must_use]
    pub fn old_segments(&self) -> Option<&'a [InlineSegment]> {
        match self.mode {
            RowMode::InsertOnly => None,
            RowMode::Full | RowMode::DeleteOnly => self.row.old_segments.as_deref(),
        }
    }

    #[must_use]
    pub fn new_segments(&self) -> Option<&'a [InlineSegment]> {
        match self.mode {
            RowMode::DeleteOnly => None,
            RowMode::Full | RowMode::InsertOnly => self.row.new_segments.as_deref(),
        }
    }

    #[must_use]
    pub const fn hidden_lines(&self) -> usize {
        match self.mode {
            RowMode::Full => self.row.hidden_lines,
            RowMode::DeleteOnly | RowMode::InsertOnly => 0,
        }
    }

    #[must_use]
    pub const fn line(&self, side: DiffSide) -> Option<&'a (usize, String)> {
        match side {
            DiffSide::Old => self.old_line(),
            DiffSide::New => self.new_line(),
        }
    }

    #[must_use]
    pub fn line_number(&self, side: DiffSide) -> Option<usize> {
        self.line(side).map(|(n, _)| *n)
    }

    #[must_use]
    pub const fn unified_side(&self) -> DiffSide {
        match self.change_type() {
            ChangeType::Delete => DiffSide::Old,
            ChangeType::Equal | ChangeType::Insert | ChangeType::Modified => DiffSide::New,
        }
    }
}

/// Zero-copy borrowed sequence of either canonical split rows or unified rows.
#[derive(Clone, Copy, Debug)]
pub enum DiffRows<'a> {
    Split(&'a [DiffLine]),
    Unified {
        split: &'a [DiffLine],
        entries: &'a [UnifiedRow],
    },
}

impl<'a> DiffRows<'a> {
    pub const EMPTY: Self = Self::Split(&[]);

    #[must_use]
    pub const fn len(self) -> usize {
        match self {
            Self::Split(rows) => rows.len(),
            Self::Unified { entries, .. } => entries.len(),
        }
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn get(self, index: usize) -> Option<DiffRowRef<'a>> {
        match self {
            Self::Split(rows) => rows.get(index).map(|row| DiffRowRef {
                row,
                mode: RowMode::Full,
            }),
            Self::Unified { split, entries } => entries.get(index).and_then(|&entry| {
                let (split_idx, mode) = entry.parts();
                split.get(split_idx).map(|row| DiffRowRef { row, mode })
            }),
        }
    }

    pub fn iter(self) -> impl DoubleEndedIterator<Item = DiffRowRef<'a>> + ExactSizeIterator + 'a {
        (0..self.len()).map(move |idx| match self {
            Self::Split(rows) => DiffRowRef {
                row: &rows[idx],
                mode: RowMode::Full,
            },
            Self::Unified { split, entries } => {
                let (split_idx, mode) = entries[idx].parts();
                DiffRowRef {
                    row: &split[split_idx],
                    mode,
                }
            }
        })
    }
}

/// Lazily projected zero-copy unified representation derived from a canonical [`super::ComputedDiff`].
pub struct UnifiedDiff {
    pub entries: Vec<UnifiedRow>,
    pub hunks: Vec<usize>,
}

/// Projects canonical side-by-side rows into zero-copy unified row entries
/// (`-` lines then `+` lines per hunk), preserving word-diff emphasis and 1:1 hunk indexing.
pub fn project_unified_rows(rows: &[DiffLine]) -> (Vec<UnifiedRow>, Vec<usize>) {
    let mut unified = Vec::with_capacity(rows.len());
    let mut hunks = Vec::new();
    let mut i = 0;

    while i < rows.len() {
        if matches!(rows[i].change_type, ChangeType::Equal) {
            unified.push(UnifiedRow::Equal(i as u32));
            i += 1;
            continue;
        }

        let hunk_start = i;
        while i < rows.len() && !matches!(rows[i].change_type, ChangeType::Equal) {
            i += 1;
        }

        hunks.push(unified.len());
        for (offset, row) in rows[hunk_start..i].iter().enumerate() {
            if row.old_line.is_some() {
                unified.push(UnifiedRow::Delete((hunk_start + offset) as u32));
            }
        }
        for (offset, row) in rows[hunk_start..i].iter().enumerate() {
            if row.new_line.is_some() {
                unified.push(UnifiedRow::Insert((hunk_start + offset) as u32));
            }
        }
    }

    (unified, hunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{compute_side_by_side, find_hunk_starts, hunk_lines_on};

    #[test]
    fn test_project_unified_rows_groups_hunks_and_preserves_word_segments() {
        let old = "keep 1\nlet a = 1;\nlet b = 2;\nkeep 2\nremoved only\nkeep 3\n";
        let new = "keep 1\nlet a = 10;\nlet b = 20;\nlet c = 30;\nkeep 2\nkeep 3\n";
        let split = compute_side_by_side(old, new, 4);
        let split_hunks = find_hunk_starts(&split);
        let (entries, unified_hunks) = project_unified_rows(&split);
        let unified = DiffRows::Unified {
            split: &split,
            entries: &entries,
        };

        assert_eq!(unified_hunks.len(), split_hunks.len());
        assert_eq!(unified_hunks, vec![1, 7]);

        let kinds: Vec<(ChangeType, Option<usize>, Option<usize>)> = unified
            .iter()
            .map(|r| {
                (
                    r.change_type(),
                    r.line_number(DiffSide::Old),
                    r.line_number(DiffSide::New),
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                (ChangeType::Equal, Some(1), Some(1)),
                (ChangeType::Delete, Some(2), None),
                (ChangeType::Delete, Some(3), None),
                (ChangeType::Insert, None, Some(2)),
                (ChangeType::Insert, None, Some(3)),
                (ChangeType::Insert, None, Some(4)),
                (ChangeType::Equal, Some(4), Some(5)),
                (ChangeType::Delete, Some(5), None),
                (ChangeType::Equal, Some(6), Some(6)),
            ]
        );

        assert!(unified.get(1).unwrap().old_segments().is_some());
        assert!(unified.get(3).unwrap().new_segments().is_some());
        assert!(unified.get(5).unwrap().new_segments().is_none());

        assert_eq!(
            hunk_lines_on(unified, unified_hunks[0], DiffSide::Old),
            hunk_lines_on(DiffRows::Split(&split), split_hunks[0], DiffSide::Old)
        );
        assert_eq!(
            hunk_lines_on(unified, unified_hunks[0], DiffSide::New),
            hunk_lines_on(DiffRows::Split(&split), split_hunks[0], DiffSide::New)
        );
    }
}
