pub mod algo;
pub mod context;
pub mod github;
pub mod highlight;
pub mod watcher;

use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::OnceLock;
use std::thread;

use crate::vcs::{ChangedFile, CommitReference, StackedEntry, TreeRef, VcsBackend};

pub use crate::vcs::FileStatus;
pub use algo::{
    compute_hunk_fingerprints, compute_line_stats, compute_side_by_side, count_added_removed,
    find_hunk_starts, hide_unchanged_rows, hunk_comment_lines, hunk_lines_on, match_viewed_hunks,
    project_unified_rows, HunkFingerprint, HUNK_CONTEXT_ROWS,
};
pub use context::ContextConfig;
pub use github::PrInfo;

/// Pure VCS diff selection query (independent of UI, theme, or agent settings).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffQuery {
    pub reference: Option<CommitReference>,
    pub file_filter: Option<Vec<String>>,
}

pub struct FileDiff {
    pub filename: String,
    pub old_content: String,
    pub new_content: String,
    pub status: FileStatus,
    pub is_binary: bool,
    pub loaded: bool,
}

impl FileDiff {
    pub fn from_contents(filename: String, old_content: String, new_content: String) -> Self {
        let mut diff = Self::pending(filename, FileStatus::Modified);
        diff.apply_contents(old_content, new_content);
        diff
    }

    pub fn pending(filename: String, status: FileStatus) -> Self {
        Self {
            filename,
            old_content: String::new(),
            new_content: String::new(),
            status,
            is_binary: false,
            loaded: false,
        }
    }

    pub fn apply_contents(&mut self, old_content: String, new_content: String) {
        self.status = FileStatus::from_contents(&old_content, &new_content);
        self.is_binary = is_binary_content(&old_content) || is_binary_content(&new_content);
        self.old_content = old_content;
        self.new_content = new_content;
        self.loaded = true;
    }

    pub fn is_new_file(&self) -> bool {
        self.old_content.is_empty() && !self.new_content.is_empty()
    }

    pub fn is_deleted_file(&self) -> bool {
        !self.old_content.is_empty() && self.new_content.is_empty()
    }

    pub fn effective_fullscreen(&self, requested: DiffFullscreen) -> DiffFullscreen {
        if self.is_new_file() {
            DiffFullscreen::NewOnly
        } else if self.is_deleted_file() {
            DiffFullscreen::OldOnly
        } else {
            requested
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DiffSource {
    #[default]
    Eager,
    Vcs {
        from: TreeRef,
        to: TreeRef,
    },
}

pub struct StatsUpdate {
    pub generation: u64,
    pub added: usize,
    pub removed: usize,
}

pub fn spawn_stats_job(
    generation: u64,
    source: &DiffSource,
    file_filter: Option<Vec<String>>,
    backend: &dyn VcsBackend,
    tx: Sender<StatsUpdate>,
) {
    let DiffSource::Vcs { from, to } = source else {
        return;
    };
    let Some(job) = backend.stats_job(from, to, file_filter) else {
        return;
    };
    thread::spawn(move || {
        if let Some((added, removed)) = job() {
            let _ = tx.send(StatsUpdate {
                generation,
                added,
                removed,
            });
        }
    });
}

pub fn is_binary_content(content: &str) -> bool {
    content.bytes().take(8192).any(|b| b == 0)
}

pub fn expand_tabs(s: &str, tab_width: usize) -> String {
    if !s.contains('\t') {
        return s.to_string();
    }
    if tab_width == 0 {
        return s.replace('\t', "");
    }
    let mut result = String::with_capacity(s.len());
    let mut col = 0;
    for c in s.chars() {
        if c == '\t' {
            let spaces = tab_width - (col % tab_width);
            for _ in 0..spaces {
                result.push(' ');
            }
            col += spaces;
        } else {
            result.push(c);
            col += 1;
        }
    }
    result
}

pub const DEFAULT_TAB_WIDTH: usize = 4;

/// Diff-engine settings governing row pairing, tab expansion, and hunk folding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffSettings {
    pub tab_width: usize,
    pub hunk_context: usize,
    pub hunks_only: bool,
}

impl Default for DiffSettings {
    fn default() -> Self {
        Self {
            tab_width: DEFAULT_TAB_WIDTH,
            hunk_context: HUNK_CONTEXT_ROWS,
            hunks_only: true,
        }
    }
}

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
pub enum UnifiedRowKind {
    Equal = 0,
    Delete = 1,
    Insert = 2,
}

/// Compact 4-byte index into canonical split rows for zero-copy unified projection.
/// Top 2 bits encode [`UnifiedRowKind`]; lower 30 bits store the split row index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnifiedRowEntry(u32);

impl UnifiedRowEntry {
    const KIND_SHIFT: u32 = 30;
    const INDEX_MASK: u32 = (1 << Self::KIND_SHIFT) - 1;

    #[must_use]
    pub const fn new(split_index: usize, kind: UnifiedRowKind) -> Self {
        Self(((kind as u32) << Self::KIND_SHIFT) | ((split_index as u32) & Self::INDEX_MASK))
    }

    #[must_use]
    pub const fn split_index(self) -> usize {
        (self.0 & Self::INDEX_MASK) as usize
    }

    #[must_use]
    pub const fn kind(self) -> UnifiedRowKind {
        match self.0 >> Self::KIND_SHIFT {
            1 => UnifiedRowKind::Delete,
            2 => UnifiedRowKind::Insert,
            _ => UnifiedRowKind::Equal,
        }
    }
}

/// Borrowed view of one rendered diff row (either split or zero-copy unified).
#[derive(Clone, Copy, Debug)]
pub struct DiffRowRef<'a> {
    pub old_line: Option<&'a (usize, String)>,
    pub new_line: Option<&'a (usize, String)>,
    pub change_type: ChangeType,
    pub old_segments: Option<&'a [InlineSegment]>,
    pub new_segments: Option<&'a [InlineSegment]>,
    pub hidden_lines: usize,
}

impl<'a> DiffRowRef<'a> {
    #[must_use]
    pub fn from_split(row: &'a DiffLine) -> Self {
        Self {
            old_line: row.old_line.as_ref(),
            new_line: row.new_line.as_ref(),
            change_type: row.change_type,
            old_segments: row.old_segments.as_deref(),
            new_segments: row.new_segments.as_deref(),
            hidden_lines: row.hidden_lines,
        }
    }

    #[must_use]
    pub fn from_unified(row: &'a DiffLine, kind: UnifiedRowKind) -> Self {
        match kind {
            UnifiedRowKind::Equal => Self {
                old_line: row.old_line.as_ref(),
                new_line: row.new_line.as_ref(),
                change_type: ChangeType::Equal,
                old_segments: None,
                new_segments: None,
                hidden_lines: row.hidden_lines,
            },
            UnifiedRowKind::Delete => Self {
                old_line: row.old_line.as_ref(),
                new_line: None,
                change_type: ChangeType::Delete,
                old_segments: row.old_segments.as_deref(),
                new_segments: None,
                hidden_lines: 0,
            },
            UnifiedRowKind::Insert => Self {
                old_line: None,
                new_line: row.new_line.as_ref(),
                change_type: ChangeType::Insert,
                old_segments: None,
                new_segments: row.new_segments.as_deref(),
                hidden_lines: 0,
            },
        }
    }

    #[must_use]
    pub fn line_number(&self, side: DiffSide) -> Option<usize> {
        match side {
            DiffSide::Old => self.old_line.map(|(n, _)| *n),
            DiffSide::New => self.new_line.map(|(n, _)| *n),
        }
    }

    #[must_use]
    pub const fn unified_side(&self) -> DiffSide {
        match self.change_type {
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
        entries: &'a [UnifiedRowEntry],
    },
}

impl<'a> From<&'a [DiffLine]> for DiffRows<'a> {
    fn from(rows: &'a [DiffLine]) -> Self {
        Self::Split(rows)
    }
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
            Self::Split(rows) => rows.get(index).map(DiffRowRef::from_split),
            Self::Unified { split, entries } => entries.get(index).and_then(|entry| {
                split
                    .get(entry.split_index())
                    .map(|row| DiffRowRef::from_unified(row, entry.kind()))
            }),
        }
    }

    pub fn iter(self) -> impl DoubleEndedIterator<Item = DiffRowRef<'a>> + ExactSizeIterator + 'a {
        (0..self.len()).map(move |idx| match self {
            Self::Split(rows) => DiffRowRef::from_split(&rows[idx]),
            Self::Unified { split, entries } => {
                let entry = entries[idx];
                DiffRowRef::from_unified(&split[entry.split_index()], entry.kind())
            }
        })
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

/// Lazily projected zero-copy unified representation derived from a canonical [`ComputedDiff`].
pub struct UnifiedDiff {
    pub entries: Vec<UnifiedRowEntry>,
    pub hunks: Vec<usize>,
}

/// Cached computed representation of one `FileDiff` for fast rendering, hunk navigation,
/// and horizontal scrolling without rescanning large files every frame.
pub struct ComputedDiff {
    pub file_index: usize,
    pub rows: Vec<DiffLine>,
    pub hunks: Vec<usize>,
    pub stats: LineStats,
    pub max_old_width: usize,
    pub max_new_width: usize,
    pub pinned_ranges: Vec<(DiffSide, RangeInclusive<usize>)>,
    unified: OnceLock<UnifiedDiff>,
}

impl ComputedDiff {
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
        file_index: usize,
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
        for row in &rows {
            if let Some((_, text)) = &row.old_line {
                let width = if text.is_ascii() {
                    text.len()
                } else {
                    text.chars().count()
                };
                max_old_width = max_old_width.max(width);
            }
            if let Some((_, text)) = &row.new_line {
                let width = if text.is_ascii() {
                    text.len()
                } else {
                    text.chars().count()
                };
                max_new_width = max_new_width.max(width);
            }
        }
        Self {
            file_index,
            rows,
            hunks,
            stats,
            max_old_width,
            max_new_width,
            pinned_ranges,
            unified: OnceLock::new(),
        }
    }
}

pub fn get_current_branch(backend: &dyn VcsBackend) -> String {
    backend
        .get_current_branch()
        .ok()
        .flatten()
        .unwrap_or_else(|| "unknown".to_string())
}

fn resolve_tree_pair(
    reference: Option<&CommitReference>,
    backend: &dyn VcsBackend,
) -> (TreeRef, TreeRef, Option<String>) {
    let default_parent = backend.working_copy_parent_ref();
    match reference {
        None => (
            TreeRef::Commit(default_parent.to_string()),
            TreeRef::WorkingTree,
            None,
        ),
        Some(CommitReference::Single(sha)) => (
            backend.parent_tree_ref(sha).unwrap_or(TreeRef::Empty),
            TreeRef::Commit(sha.clone()),
            None,
        ),
        Some(CommitReference::Range { from, to }) => (
            TreeRef::Commit(
                CommitReference::resolve_endpoint(from.as_deref(), default_parent).to_string(),
            ),
            TreeRef::Commit(
                CommitReference::resolve_endpoint(to.as_deref(), default_parent).to_string(),
            ),
            None,
        ),
        Some(CommitReference::TripleDots { from, to }) => {
            let from_ref = CommitReference::resolve_endpoint(from.as_deref(), default_parent);
            let to_ref = CommitReference::resolve_endpoint(to.as_deref(), default_parent);
            match backend.get_merge_base(from_ref, to_ref) {
                Ok(merge_base) => (
                    TreeRef::Commit(merge_base),
                    TreeRef::Commit(to_ref.to_string()),
                    None,
                ),
                Err(e) => (
                    TreeRef::Commit(from_ref.to_string()),
                    TreeRef::Commit(to_ref.to_string()),
                    Some(format!(
                        "no merge-base for {from_ref}...{to_ref} ({e}); using {from_ref}"
                    )),
                ),
            }
        }
        Some(CommitReference::RangeToWorkingTree { from }) => (
            TreeRef::Commit(
                CommitReference::resolve_endpoint(from.as_deref(), default_parent).to_string(),
            ),
            TreeRef::WorkingTree,
            None,
        ),
        Some(CommitReference::MergeBaseToWorkingTree { from }) => {
            let from_ref = CommitReference::resolve_endpoint(from.as_deref(), default_parent);
            match backend.get_merge_base(from_ref, default_parent) {
                Ok(merge_base) => (TreeRef::Commit(merge_base), TreeRef::WorkingTree, None),
                Err(e) => (
                    TreeRef::Commit(from_ref.to_string()),
                    TreeRef::WorkingTree,
                    Some(format!(
                        "no merge-base for {from_ref}...- ({e}); using {from_ref}"
                    )),
                ),
            }
        }
    }
}

pub fn validate_reference(
    reference: Option<&CommitReference>,
    backend: &dyn VcsBackend,
) -> Result<(), String> {
    let default_parent = backend.working_copy_parent_ref();
    let revisions: Vec<&str> = match reference {
        None => Vec::new(),
        Some(CommitReference::Single(rev)) => vec![rev.as_str()],
        Some(CommitReference::Range { from, to } | CommitReference::TripleDots { from, to }) => {
            vec![
                CommitReference::resolve_endpoint(from.as_deref(), default_parent),
                CommitReference::resolve_endpoint(to.as_deref(), default_parent),
            ]
        }
        Some(
            CommitReference::RangeToWorkingTree { from }
            | CommitReference::MergeBaseToWorkingTree { from },
        ) => vec![CommitReference::resolve_endpoint(
            from.as_deref(),
            default_parent,
        )],
    };
    for revision in revisions {
        backend
            .resolve_ref(revision)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn changed_files_for_pair(
    from: &TreeRef,
    to: &TreeRef,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> Vec<ChangedFile> {
    let files = backend.changed_files(from, to).unwrap_or_default();
    match file_filter {
        Some(filter) => files
            .into_iter()
            .filter(|file| filter.contains(&file.path))
            .collect(),
        None => files,
    }
}

pub fn get_changed_files(query: &DiffQuery, backend: &dyn VcsBackend) -> Vec<String> {
    let (from, to, _) = resolve_tree_pair(query.reference.as_ref(), backend);
    changed_files_for_pair(&from, &to, query.file_filter.as_deref(), backend)
        .into_iter()
        .map(|file| file.path)
        .collect()
}

pub fn load_file_content(
    diff: &mut FileDiff,
    source: &DiffSource,
    backend: &dyn VcsBackend,
) -> bool {
    load_selected_file_contents(std::slice::from_mut(diff), &[0], source, backend)
}

pub fn load_selected_file_contents(
    diffs: &mut [FileDiff],
    indices: &[usize],
    source: &DiffSource,
    backend: &dyn VcsBackend,
) -> bool {
    let DiffSource::Vcs { from, to } = source else {
        return false;
    };
    let mut seen = HashSet::new();
    let unloaded_indices: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| i < diffs.len() && !diffs[i].loaded && seen.insert(i))
        .collect();
    if unloaded_indices.is_empty() {
        return false;
    }
    let paths: Vec<&Path> = unloaded_indices
        .iter()
        .map(|&i| Path::new(diffs[i].filename.as_str()))
        .collect();
    let old_contents: Vec<String> = backend
        .read_files(from, &paths)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect();
    let new_contents: Vec<String> = backend
        .read_files(to, &paths)
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect();
    for ((idx, old_content), new_content) in unloaded_indices
        .into_iter()
        .zip(old_contents)
        .zip(new_contents)
    {
        diffs[idx].apply_contents(old_content, new_content);
    }
    true
}

pub fn load_all_file_contents(
    diffs: &mut [FileDiff],
    source: &DiffSource,
    backend: &dyn VcsBackend,
) {
    let all_indices: Vec<usize> = (0..diffs.len()).collect();
    load_selected_file_contents(diffs, &all_indices, source, backend);
}

fn pending_diffs_for_pair(
    from: TreeRef,
    to: TreeRef,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let files = changed_files_for_pair(&from, &to, file_filter, backend);
    let diffs = files
        .into_iter()
        .map(|file| FileDiff::pending(file.path, file.status))
        .collect();
    (diffs, DiffSource::Vcs { from, to })
}

fn load_lazy_for_pair(
    from: TreeRef,
    to: TreeRef,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let supports_bg_stats = backend.stats_job(&from, &to, None).is_some();
    let (mut diffs, source) = pending_diffs_for_pair(from, to, file_filter, backend);
    if !supports_bg_stats {
        load_all_file_contents(&mut diffs, &source, backend);
        return (diffs, DiffSource::Eager);
    }
    (diffs, source)
}

pub fn load_lazy_file_diffs(
    query: &DiffQuery,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let (from, to, _) = resolve_tree_pair(query.reference.as_ref(), backend);
    load_lazy_for_pair(from, to, query.file_filter.as_deref(), backend)
}

pub fn load_lazy_file_diffs_with_warning(
    query: &DiffQuery,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource, Option<String>) {
    let (from, to, warning) = resolve_tree_pair(query.reference.as_ref(), backend);
    let (diffs, source) = load_lazy_for_pair(from, to, query.file_filter.as_deref(), backend);
    (diffs, source, warning)
}

pub fn load_lazy_stacked_entry_diffs(
    entry: &StackedEntry,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let (from, to) = match entry {
        StackedEntry::Commit(commit) => (
            backend
                .parent_tree_ref(&commit.commit_id)
                .unwrap_or(TreeRef::Empty),
            TreeRef::Commit(commit.commit_id.clone()),
        ),
        StackedEntry::WorkingTree => (
            TreeRef::Commit(backend.working_copy_parent_ref().to_string()),
            TreeRef::WorkingTree,
        ),
    };
    load_lazy_for_pair(from, to, file_filter, backend)
}

pub fn resolve_stacked_entries(
    reference: Option<&CommitReference>,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> Result<Vec<StackedEntry>, String> {
    let Some(reference) = reference else {
        return Ok(Vec::new());
    };
    let default_parent = backend.working_copy_parent_ref();
    let (from, to, include_working_tree) = match reference {
        CommitReference::Single(_) => return Ok(Vec::new()),
        CommitReference::Range { from, to } => (
            CommitReference::resolve_endpoint(from.as_deref(), default_parent).to_string(),
            CommitReference::resolve_endpoint(to.as_deref(), default_parent).to_string(),
            false,
        ),
        CommitReference::TripleDots { from, to } => {
            let from_ref = CommitReference::resolve_endpoint(from.as_deref(), default_parent);
            let to_ref = CommitReference::resolve_endpoint(to.as_deref(), default_parent);
            let base = backend
                .get_merge_base(from_ref, to_ref)
                .unwrap_or_else(|_| from_ref.to_string());
            (base, to_ref.to_string(), false)
        }
        CommitReference::RangeToWorkingTree { from } => (
            CommitReference::resolve_endpoint(from.as_deref(), default_parent).to_string(),
            default_parent.to_string(),
            true,
        ),
        CommitReference::MergeBaseToWorkingTree { from } => {
            let from_ref = CommitReference::resolve_endpoint(from.as_deref(), default_parent);
            let base = backend
                .get_merge_base(from_ref, default_parent)
                .unwrap_or_else(|_| from_ref.to_string());
            (base, default_parent.to_string(), true)
        }
    };

    let mut entries: Vec<StackedEntry> = backend
        .get_commits_in_range(&from, &to)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(StackedEntry::Commit)
        .collect();

    let wt_from = TreeRef::Commit(default_parent.to_string());
    if include_working_tree
        && !changed_files_for_pair(&wt_from, &TreeRef::WorkingTree, file_filter, backend).is_empty()
    {
        entries.push(StackedEntry::WorkingTree);
    }

    Ok(entries)
}

#[cfg(test)]
pub fn load_file_diffs(query: &DiffQuery, backend: &dyn VcsBackend) -> Vec<FileDiff> {
    let (from, to, _) = resolve_tree_pair(query.reference.as_ref(), backend);
    let (mut diffs, source) =
        pending_diffs_for_pair(from, to, query.file_filter.as_deref(), backend);
    load_all_file_contents(&mut diffs, &source, backend);
    diffs
}

#[cfg(test)]
pub fn load_single_commit_diffs(
    commit_id: &str,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> Vec<FileDiff> {
    let from = backend.parent_tree_ref(commit_id).unwrap_or(TreeRef::Empty);
    let to = TreeRef::Commit(commit_id.to_string());
    let (mut diffs, source) = pending_diffs_for_pair(from, to, file_filter, backend);
    load_all_file_contents(&mut diffs, &source, backend);
    diffs
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::vcs::test_utils::git;
    use crate::vcs::GitBackend;

    fn init_repo() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        git(dir.path(), &["init"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test User"]);
        dir
    }

    fn query_for(reference: Option<CommitReference>) -> DiffQuery {
        DiffQuery {
            reference,
            ..DiffQuery::default()
        }
    }

    #[test]
    fn test_load_file_diffs_working_tree_untracked_in_new_dir() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("existing.txt"), "existing content\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "initial"]);

        fs::create_dir_all(p.join("new_dir")).unwrap();
        fs::write(p.join("new_dir/file1.txt"), "file 1\n").unwrap();
        fs::write(p.join("new_dir/file2.txt"), "file 2\n").unwrap();

        let backend = GitBackend::new(p).unwrap();
        let diffs = load_file_diffs(&query_for(None), &backend);

        let file1 = diffs
            .iter()
            .find(|d| d.filename == "new_dir/file1.txt")
            .expect("file1 included");
        assert!(diffs.iter().any(|d| d.filename == "new_dir/file2.txt"));
        assert_eq!(file1.status, FileStatus::Added);
        assert!(file1.old_content.is_empty());
        assert_eq!(file1.new_content, "file 1\n");
    }

    #[test]
    fn test_load_file_diffs_range_to_working_tree() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("base.txt"), "base\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "base"]);

        fs::write(p.join("committed.txt"), "committed\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "add committed"]);

        fs::write(p.join("uncommitted.txt"), "uncommitted\n").unwrap();
        fs::write(p.join("base.txt"), "base modified\n").unwrap();

        let backend = GitBackend::new(p).unwrap();
        let diffs = load_file_diffs(
            &query_for(Some(CommitReference::RangeToWorkingTree {
                from: Some("HEAD~1".to_string()),
            })),
            &backend,
        );

        let base = diffs.iter().find(|d| d.filename == "base.txt").unwrap();
        assert_eq!(base.old_content, "base\n");
        assert_eq!(base.new_content, "base modified\n");

        let committed = diffs
            .iter()
            .find(|d| d.filename == "committed.txt")
            .unwrap();
        assert_eq!(committed.old_content, "");
        assert_eq!(committed.new_content, "committed\n");
        assert!(diffs.iter().any(|d| d.filename == "uncommitted.txt"));
    }

    #[test]
    fn test_load_single_commit_diffs_and_stacked_commits() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("base.txt"), "base\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "base"]);

        fs::write(p.join("a.txt"), "commit A\n").unwrap();
        fs::write(p.join("skip.txt"), "skip\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "commit A"]);

        fs::write(p.join("a.txt"), "commit B\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "commit B"]);

        let backend = GitBackend::new(p).unwrap();
        let commits = backend.get_commits_in_range("HEAD~2", "HEAD").unwrap();
        assert_eq!(commits.len(), 2);

        let filter = ["a.txt".to_string()];
        let filtered = load_single_commit_diffs(&commits[0].commit_id, Some(&filter), &backend);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].status, FileStatus::Added);
        assert_eq!(filtered[0].new_content, "commit A\n");

        let modified = load_single_commit_diffs(&commits[1].commit_id, None, &backend);
        assert_eq!(modified.len(), 1);
        assert_eq!(modified[0].status, FileStatus::Modified);
        assert_eq!(modified[0].old_content, "commit A\n");
        assert_eq!(modified[0].new_content, "commit B\n");
    }

    #[test]
    fn test_merge_base_to_working_tree_ignores_commits_added_to_the_base_branch() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("shared.txt"), "shared\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "shared"]);
        git(p, &["checkout", "-b", "trunk"]);

        git(p, &["checkout", "-b", "feature"]);
        fs::write(p.join("feature.txt"), "feature\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "feature"]);

        git(p, &["checkout", "trunk"]);
        fs::write(p.join("trunk-only.txt"), "trunk\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "trunk moves ahead"]);

        git(p, &["checkout", "feature"]);
        fs::write(p.join("uncommitted.txt"), "uncommitted\n").unwrap();

        let backend = GitBackend::new(p).unwrap();
        let filenames_for = |reference: CommitReference| -> Vec<String> {
            let mut names: Vec<String> = load_file_diffs(&query_for(Some(reference)), &backend)
                .into_iter()
                .map(|d| d.filename)
                .collect();
            names.sort();
            names
        };

        assert_eq!(
            filenames_for(CommitReference::MergeBaseToWorkingTree {
                from: Some("trunk".to_string()),
            }),
            vec!["feature.txt", "uncommitted.txt"],
        );
        assert_eq!(
            filenames_for(CommitReference::RangeToWorkingTree {
                from: Some("trunk".to_string()),
            }),
            vec!["feature.txt", "trunk-only.txt", "uncommitted.txt"],
        );
        assert_eq!(
            filenames_for(CommitReference::RangeToWorkingTree { from: None }),
            vec!["uncommitted.txt"],
        );
        assert_eq!(
            filenames_for(CommitReference::Range {
                from: Some("trunk".to_string()),
                to: None,
            }),
            vec!["feature.txt", "trunk-only.txt"],
        );
        assert_eq!(
            validate_reference(
                Some(&CommitReference::MergeBaseToWorkingTree {
                    from: Some("missing".to_string()),
                }),
                &backend,
            ),
            Err("invalid reference: missing".to_string()),
        );
    }

    #[test]
    fn test_lazy_file_diffs_defer_blob_reads_and_stats_match_eager() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("keep.rs"), "line1\nline2\n").unwrap();
        fs::write(p.join("remove.rs"), "gone1\ngone2\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "init"]);

        fs::write(p.join("keep.rs"), "line1\nline2 edited\nline3\n").unwrap();
        fs::remove_file(p.join("remove.rs")).unwrap();
        fs::write(p.join("added.rs"), "new1\nnew2\nnew3\n").unwrap();

        let backend = GitBackend::new(p).unwrap();
        let query = query_for(None);
        let (mut lazy_diffs, source) = load_lazy_file_diffs(&query, &backend);

        assert_eq!(lazy_diffs.len(), 3);
        assert!(lazy_diffs
            .iter()
            .all(|d| !d.loaded && d.old_content.is_empty() && d.new_content.is_empty()));
        let status_of = |diffs: &[FileDiff], name: &str| {
            diffs.iter().find(|d| d.filename == name).unwrap().status
        };
        assert_eq!(status_of(&lazy_diffs, "keep.rs"), FileStatus::Modified);
        assert_eq!(status_of(&lazy_diffs, "remove.rs"), FileStatus::Deleted);
        assert_eq!(status_of(&lazy_diffs, "added.rs"), FileStatus::Added);

        let keep_idx = lazy_diffs
            .iter()
            .position(|d| d.filename == "keep.rs")
            .unwrap();
        assert!(load_file_content(
            &mut lazy_diffs[keep_idx],
            &source,
            &backend
        ));
        assert!(!load_file_content(
            &mut lazy_diffs[keep_idx],
            &source,
            &backend
        ));
        assert!(lazy_diffs[keep_idx].loaded);
        assert_eq!(lazy_diffs[keep_idx].old_content, "line1\nline2\n");
        assert_eq!(
            lazy_diffs[keep_idx].new_content,
            "line1\nline2 edited\nline3\n"
        );
        assert_eq!(lazy_diffs.iter().filter(|d| d.loaded).count(), 1);

        load_all_file_contents(&mut lazy_diffs, &source, &backend);
        assert!(lazy_diffs.iter().all(|d| d.loaded));

        let DiffSource::Vcs { from, to } = &source else {
            panic!("expected Vcs diff source");
        };
        let bg_stats = backend.stats_job(from, to, None).expect("stats job")().unwrap();
        let eager_stats = lazy_diffs.iter().fold((0usize, 0usize), |(a, r), d| {
            let (da, dr) = count_added_removed(&d.old_content, &d.new_content);
            (a + da, r + dr)
        });
        assert_eq!(bg_stats, eager_stats);
    }

    #[test]
    fn test_range_to_working_tree_omits_reverted_files_and_reconciles_net_status() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("reverted.txt"), "base\n").unwrap();
        fs::write(p.join("deleted_restored.txt"), "same\n").unwrap();
        fs::write(p.join("deleted_changed.txt"), "old\n").unwrap();
        fs::write(p.join("kept.txt"), "before\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "base"]);

        fs::write(p.join("reverted.txt"), "committed change\n").unwrap();
        fs::write(p.join("added_removed.txt"), "temp\n").unwrap();
        fs::remove_file(p.join("deleted_restored.txt")).unwrap();
        fs::remove_file(p.join("deleted_changed.txt")).unwrap();
        fs::write(p.join("kept.txt"), "after\n").unwrap();
        git(p, &["add", "-A"]);
        git(p, &["commit", "-m", "feature changes"]);

        let backend = GitBackend::new(p).unwrap();
        let query = query_for(Some(CommitReference::RangeToWorkingTree {
            from: Some("HEAD~1".to_string()),
        }));
        let (initial, _) = load_lazy_file_diffs(&query, &backend);
        assert_eq!(initial.len(), 5);

        fs::write(p.join("reverted.txt"), "base\n").unwrap();
        fs::remove_file(p.join("added_removed.txt")).unwrap();
        fs::write(p.join("deleted_restored.txt"), "same\n").unwrap();
        fs::write(p.join("deleted_changed.txt"), "new\n").unwrap();

        let (reloaded, _) = load_lazy_file_diffs(&query, &backend);
        let mut results: Vec<(String, FileStatus)> = reloaded
            .into_iter()
            .map(|diff| (diff.filename, diff.status))
            .collect();
        results.sort_by(|a, b| a.0.cmp(&b.0));

        assert_eq!(
            results,
            vec![
                ("deleted_changed.txt".to_string(), FileStatus::Modified),
                ("kept.txt".to_string(), FileStatus::Modified),
            ]
        );
    }

    #[test]
    fn test_resolve_stacked_entries_includes_working_tree_only_when_dirty() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("base.txt"), "base\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "base"]);
        git(p, &["checkout", "-b", "trunk"]);

        git(p, &["checkout", "-b", "feat"]);
        fs::write(p.join("c1.txt"), "one\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "commit 1"]);

        fs::write(p.join("c2.txt"), "two\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "commit 2"]);

        let backend = GitBackend::new(p).unwrap();
        let merge_base_ref = CommitReference::MergeBaseToWorkingTree {
            from: Some("trunk".to_string()),
        };

        assert!(resolve_stacked_entries(None, None, &backend)
            .unwrap()
            .is_empty());
        assert!(resolve_stacked_entries(
            Some(&CommitReference::Single("HEAD".to_string())),
            None,
            &backend
        )
        .unwrap()
        .is_empty());

        let clean = resolve_stacked_entries(Some(&merge_base_ref), None, &backend).unwrap();
        assert_eq!(clean.len(), 2);
        assert!(clean.iter().all(|entry| !entry.is_working_tree()));

        fs::write(p.join("dirty.txt"), "wip\n").unwrap();
        let dirty = resolve_stacked_entries(Some(&merge_base_ref), None, &backend).unwrap();
        assert_eq!(dirty.len(), 3);
        assert!(dirty[2].is_working_tree());
        assert_eq!(
            dirty[0].commit().map(|c| c.summary.as_str()),
            Some("commit 1")
        );
        assert_eq!(
            dirty[1].commit().map(|c| c.summary.as_str()),
            Some("commit 2")
        );
    }
}
