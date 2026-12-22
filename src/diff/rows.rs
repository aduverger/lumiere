use std::mem::size_of;
use std::ops::RangeInclusive;
use std::sync::OnceLock;

use super::{
    compute_line_stats, compute_side_by_side, find_hunk_starts, hide_unchanged_rows,
    project_unified_rows, DiffSettings, FileDiff,
};

#[derive(Clone, Debug)]
pub struct InlineSegment {
    pub text: String,
    pub emphasized: bool,
}

/// Which side of a side-by-side diff (`old` = left/base, `new` = right/target).
/// Serialized as `"old"` / `"new"` in stored review JSON files.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum DiffSide {
    Old,
    New,
}

impl DiffSide {
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Old => Self::New,
            Self::New => Self::Old,
        }
    }
}

#[derive(Debug)]
pub struct DiffLine {
    pub old_line: Option<(usize, String)>,
    pub new_line: Option<(usize, String)>,
    pub change_type: ChangeType,
    pub old_segments: Option<Vec<InlineSegment>>,
    pub new_segments: Option<Vec<InlineSegment>>,
    /// Above zero on a separator row standing for folded unchanged lines.
    pub hidden_lines: usize,
}

impl DiffLine {
    pub fn separator(hidden_lines: usize) -> Self {
        Self {
            old_line: None,
            new_line: None,
            change_type: ChangeType::Equal,
            old_segments: None,
            new_segments: None,
            hidden_lines,
        }
    }

    pub fn line_number(&self, side: DiffSide) -> Option<usize> {
        match side {
            DiffSide::Old => self.old_line.as_ref().map(|(n, _)| *n),
            DiffSide::New => self.new_line.as_ref().map(|(n, _)| *n),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeType {
    Equal,
    Delete,
    Insert,
    Modified,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineStats {
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DiffFullscreen {
    #[default]
    None,
    OldOnly,
    NewOnly,
}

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

/// Lazily projected zero-copy unified representation derived from a canonical [`ComputedDiff`].
pub struct UnifiedDiff {
    pub entries: Vec<UnifiedRow>,
    pub hunks: Vec<usize>,
}

/// Cached computed representation of one `FileDiff` for fast rendering, hunk navigation,
/// and horizontal scrolling without rescanning large files every frame.
pub struct ComputedDiff {
    pub settings: DiffSettings,
    pub rows: Vec<DiffLine>,
    pub hunks: Vec<usize>,
    pub stats: LineStats,
    pub max_old_width: usize,
    pub max_new_width: usize,
    pub pinned_ranges: Vec<(DiffSide, RangeInclusive<usize>)>,
    estimated_bytes: usize,
    unified: OnceLock<UnifiedDiff>,
}

fn inline_segments_bytes(segments: Option<&Vec<InlineSegment>>) -> usize {
    segments.map_or(0, |segs| {
        segs.capacity() * size_of::<InlineSegment>()
            + segs.iter().map(|s| s.text.capacity()).sum::<usize>()
    })
}

impl ComputedDiff {
    pub const fn estimated_bytes(&self) -> usize {
        self.estimated_bytes
    }

    pub fn unified(&self) -> &UnifiedDiff {
        self.unified.get_or_init(|| {
            let (entries, hunks) = project_unified_rows(&self.rows);
            UnifiedDiff { entries, hunks }
        })
    }

    pub fn rows_for(&self, unified: bool) -> DiffRows<'_> {
        if unified {
            DiffRows::Unified {
                split: self.rows.as_slice(),
                entries: self.unified().entries.as_slice(),
            }
        } else {
            DiffRows::Split(self.rows.as_slice())
        }
    }

    pub fn build(
        diff: &FileDiff,
        settings: &DiffSettings,
        pinned_ranges: Vec<(DiffSide, RangeInclusive<usize>)>,
    ) -> Self {
        let mut rows =
            compute_side_by_side(&diff.old_content, &diff.new_content, settings.tab_width);
        let stats = compute_line_stats(&rows);
        if settings.hunks_only {
            rows = hide_unchanged_rows(rows, settings.hunk_context, |row| {
                pinned_ranges.iter().any(|(side, lines)| {
                    row.line_number(*side)
                        .is_some_and(|line| lines.contains(&line))
                })
            });
        }
        let hunks = find_hunk_starts(&rows);
        let mut max_old_width = 0usize;
        let mut max_new_width = 0usize;
        let mut estimated_bytes =
            rows.capacity() * size_of::<DiffLine>() + hunks.capacity() * size_of::<usize>();
        for row in &rows {
            if let Some((_, text)) = &row.old_line {
                estimated_bytes += text.capacity();
                let width = if text.is_ascii() {
                    text.len()
                } else {
                    text.chars().count()
                };
                max_old_width = max_old_width.max(width);
            }
            if let Some((_, text)) = &row.new_line {
                estimated_bytes += text.capacity();
                let width = if text.is_ascii() {
                    text.len()
                } else {
                    text.chars().count()
                };
                max_new_width = max_new_width.max(width);
            }
            estimated_bytes += inline_segments_bytes(row.old_segments.as_ref());
            estimated_bytes += inline_segments_bytes(row.new_segments.as_ref());
        }
        Self {
            settings: settings.clone(),
            rows,
            hunks,
            stats,
            max_old_width,
            max_new_width,
            pinned_ranges,
            estimated_bytes,
            unified: OnceLock::new(),
        }
    }
}
