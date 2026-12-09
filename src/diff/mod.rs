pub mod algo;
pub mod context;
pub mod github;
pub mod highlight;
pub mod watcher;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;

use crate::review::agent::AgentHostKind;
use crate::vcs::{compute_git_diff_stats, CommitReference, StackedEntry, VcsBackend};

pub use crate::vcs::FileStatus;
pub use algo::{
    compute_hunk_fingerprints, compute_line_stats, compute_side_by_side, count_added_removed,
    find_hunk_starts, hide_unchanged_rows, hunk_comment_lines, hunk_lines_on, match_viewed_hunks,
    HunkFingerprint, HUNK_CONTEXT_ROWS,
};
pub use context::ContextConfig;
pub use github::PrInfo;

pub struct DiffOptions {
    pub reference: Option<CommitReference>,
    pub pr: Option<String>,
    pub detect_pr: bool,
    pub file: Option<Vec<String>>,
    pub watch: bool,
    pub theme: Option<String>,
    pub stacked: bool,
    pub focus: Option<String>,
    pub origin: Option<String>,
    pub show_sidebar: bool,
    pub settings: DiffViewSettings,
    pub agent_host: Option<AgentHostKind>,
    pub agent_target: Option<String>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            reference: None,
            pr: None,
            detect_pr: false,
            file: None,
            watch: false,
            theme: None,
            stacked: false,
            focus: None,
            origin: None,
            show_sidebar: true,
            settings: DiffViewSettings::default(),
            agent_host: None,
            agent_target: None,
        }
    }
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

#[derive(Clone, Debug, Default)]
pub enum DiffSource {
    #[default]
    Eager,
    Vcs {
        old_ref: String,
        new_ref: Option<String>,
    },
}

pub struct StatsUpdate {
    pub generation: u64,
    pub added: usize,
    pub removed: usize,
}

pub fn spawn_stats_job(
    generation: u64,
    repo_root: PathBuf,
    source: &DiffSource,
    file_filter: Option<Vec<String>>,
    tx: Sender<StatsUpdate>,
) {
    let DiffSource::Vcs { old_ref, new_ref } = source else {
        return;
    };
    let old_ref = old_ref.clone();
    let new_ref = new_ref.clone();
    thread::spawn(move || {
        if let Some((added, removed)) = compute_git_diff_stats(
            &repo_root,
            &old_ref,
            new_ref.as_deref(),
            file_filter.as_deref(),
        ) {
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
pub const DEFAULT_SCROLL_LINES: usize = 3;
pub const DEFAULT_MAX_INLINE_THREAD_ROWS: usize = 10;
pub const DEFAULT_MAX_ANCHOR_PREVIEW_LINES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffViewSettings {
    pub context: ContextConfig,
    pub tab_width: usize,
    pub hunk_context: usize,
    pub wrap: bool,
    pub hunks_only: bool,
    pub scroll_lines: usize,
    pub max_inline_thread_rows: usize,
    pub max_anchor_preview_lines: usize,
}

impl Default for DiffViewSettings {
    fn default() -> Self {
        Self {
            context: ContextConfig::default(),
            tab_width: DEFAULT_TAB_WIDTH,
            hunk_context: HUNK_CONTEXT_ROWS,
            wrap: false,
            hunks_only: true,
            scroll_lines: DEFAULT_SCROLL_LINES,
            max_inline_thread_rows: DEFAULT_MAX_INLINE_THREAD_ROWS,
            max_anchor_preview_lines: DEFAULT_MAX_ANCHOR_PREVIEW_LINES,
        }
    }
}

#[derive(Clone, Debug)]
pub struct InlineSegment {
    pub text: String,
    pub emphasized: bool,
}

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

    pub fn line_number(&self, panel: DiffPanelFocus) -> Option<usize> {
        match panel {
            DiffPanelFocus::Old => self.old_line.as_ref().map(|(n, _)| *n),
            DiffPanelFocus::New | DiffPanelFocus::None => self.new_line.as_ref().map(|(n, _)| *n),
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

/// Which panel side of the diff is targeted. Serialized in stored review JSON files.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffPanelFocus {
    #[default]
    None,
    Old,
    New,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DiffFullscreen {
    #[default]
    None,
    OldOnly,
    NewOnly,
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
    pub pinned_ranges: Vec<(DiffPanelFocus, RangeInclusive<usize>)>,
}

impl ComputedDiff {
    pub fn build(
        file_index: usize,
        diff: &FileDiff,
        settings: &DiffViewSettings,
        pinned_ranges: Vec<(DiffPanelFocus, RangeInclusive<usize>)>,
    ) -> Self {
        let mut rows =
            compute_side_by_side(&diff.old_content, &diff.new_content, settings.tab_width);
        let stats = compute_line_stats(&rows);
        if settings.hunks_only {
            rows = hide_unchanged_rows(rows, settings.hunk_context, |row| {
                pinned_ranges.iter().any(|(panel, lines)| {
                    row.line_number(*panel)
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

pub enum DiffRefs {
    WorkingTree,
    Single(String),
    Range { from: String, to: String },
    RangeToWorkingTree { from: String },
}

impl DiffRefs {
    pub fn resolve_with_warning(
        reference: Option<&CommitReference>,
        backend: &dyn VcsBackend,
    ) -> (Self, Option<String>) {
        match reference {
            None => (Self::WorkingTree, None),
            Some(CommitReference::Single(sha)) => (Self::Single(sha.clone()), None),
            Some(CommitReference::Range { from, to }) => (
                Self::Range {
                    from: from.clone(),
                    to: to.clone(),
                },
                None,
            ),
            Some(CommitReference::TripleDots { from, to }) => {
                match backend.get_merge_base(from, to) {
                    Ok(merge_base) => (
                        Self::Range {
                            from: merge_base,
                            to: to.clone(),
                        },
                        None,
                    ),
                    Err(e) => (
                        Self::Range {
                            from: from.clone(),
                            to: to.clone(),
                        },
                        Some(format!(
                            "no merge-base for {from}...{to} ({e}); using {from}"
                        )),
                    ),
                }
            }
            Some(CommitReference::RangeToWorkingTree { from }) => {
                (Self::RangeToWorkingTree { from: from.clone() }, None)
            }
            Some(CommitReference::MergeBaseToWorkingTree { from }) => {
                match backend.get_merge_base(from, backend.working_copy_parent_ref()) {
                    Ok(merge_base) => (Self::RangeToWorkingTree { from: merge_base }, None),
                    Err(e) => (
                        Self::RangeToWorkingTree { from: from.clone() },
                        Some(format!("no merge-base for {from}...- ({e}); using {from}")),
                    ),
                }
            }
        }
    }

    pub fn from_options(options: &DiffOptions, backend: &dyn VcsBackend) -> Self {
        Self::resolve_with_warning(options.reference.as_ref(), backend).0
    }
}

pub fn validate_reference(
    reference: Option<&CommitReference>,
    backend: &dyn VcsBackend,
) -> Result<(), String> {
    let revisions: Vec<&str> = match reference {
        None => Vec::new(),
        Some(CommitReference::Single(rev)) => vec![rev.as_str()],
        Some(CommitReference::Range { from, to } | CommitReference::TripleDots { from, to }) => {
            vec![from.as_str(), to.as_str()]
        }
        Some(
            CommitReference::RangeToWorkingTree { from }
            | CommitReference::MergeBaseToWorkingTree { from },
        ) => vec![from.as_str()],
    };
    for revision in revisions {
        backend
            .resolve_ref(revision)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn changed_files_with_status(
    refs: &DiffRefs,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> Vec<(String, FileStatus)> {
    let files: Vec<(String, FileStatus)> = match refs {
        DiffRefs::Single(sha) => backend
            .get_changed_files_with_status(sha)
            .unwrap_or_default(),
        DiffRefs::Range { from, to } => backend
            .get_range_changed_files_with_status(from, to)
            .unwrap_or_default(),
        DiffRefs::WorkingTree => backend
            .get_working_tree_changed_files_with_status()
            .unwrap_or_default(),
        DiffRefs::RangeToWorkingTree { from } => {
            let head_ref = backend.working_copy_parent_ref();
            let range_files = backend
                .get_range_changed_files_with_status(from, head_ref)
                .unwrap_or_default();
            let wt_files = backend
                .get_working_tree_changed_files_with_status()
                .unwrap_or_default();
            let mut merged: Vec<Option<(String, FileStatus)>> = Vec::new();
            let mut index_by_path: HashMap<String, usize> = HashMap::new();
            for (path, status) in range_files {
                index_by_path.insert(path.clone(), merged.len());
                merged.push(Some((path, status)));
            }
            let mut overlap_indices: Vec<usize> = Vec::new();
            let mut seen_overlap: HashSet<usize> = HashSet::new();
            for (path, wt_status) in wt_files {
                if let Some(&idx) = index_by_path.get(&path) {
                    if seen_overlap.insert(idx) {
                        overlap_indices.push(idx);
                    }
                } else {
                    index_by_path.insert(path.clone(), merged.len());
                    merged.push(Some((path, wt_status)));
                }
            }
            if !overlap_indices.is_empty() {
                reconcile_overlap_with_workdir(from, &mut merged, &overlap_indices, backend);
            }
            merged.into_iter().flatten().collect()
        }
    };

    match file_filter {
        Some(filter) => files
            .into_iter()
            .filter(|(f, _)| filter.contains(f))
            .collect(),
        None => files,
    }
}

fn reconcile_overlap_with_workdir(
    from: &str,
    merged: &mut [Option<(String, FileStatus)>],
    overlap_indices: &[usize],
    backend: &dyn VcsBackend,
) {
    let old_contents = {
        let overlap_paths: Vec<&Path> = overlap_indices
            .iter()
            .filter_map(|&idx| merged[idx].as_ref().map(|(p, _)| Path::new(p.as_str())))
            .collect();
        backend.get_files_content_at_ref(from, &overlap_paths)
    };
    let root = backend.working_tree_root();
    for (&idx, old_content) in overlap_indices.iter().zip(old_contents) {
        let Some((path, _)) = merged[idx].as_ref() else {
            continue;
        };
        let full_path = root.join(path);
        let new_content = match fs::symlink_metadata(&full_path) {
            Ok(meta) if meta.is_file() => Some(fs::read_to_string(&full_path).ok()),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                None
            }
            Ok(_) | Err(_) => Some(None),
        };
        let net_status = match (old_content, new_content) {
            (None, None) => None,
            (None, Some(_)) => Some(FileStatus::Added),
            (Some(_), None) => Some(FileStatus::Deleted),
            (Some(old), Some(Some(new))) if old == new => None,
            (Some(_), Some(_)) => Some(FileStatus::Modified),
        };
        match net_status {
            Some(status) => {
                if let Some(entry) = merged[idx].as_mut() {
                    entry.1 = status;
                }
            }
            None => merged[idx] = None,
        }
    }
}

pub fn get_changed_files(options: &DiffOptions, backend: &dyn VcsBackend) -> Vec<String> {
    let refs = DiffRefs::from_options(options, backend);
    changed_files_with_status(&refs, options.file.as_deref(), backend)
        .into_iter()
        .map(|(path, _)| path)
        .collect()
}

fn vcs_source_for(refs: &DiffRefs, backend: &dyn VcsBackend) -> DiffSource {
    let old_ref = match refs {
        DiffRefs::Single(sha) => backend.get_parent_ref_or_empty(sha).unwrap_or_default(),
        DiffRefs::Range { from, .. } | DiffRefs::RangeToWorkingTree { from } => from.clone(),
        DiffRefs::WorkingTree => backend.working_copy_parent_ref().to_string(),
    };
    let new_ref = match refs {
        DiffRefs::Single(sha) => Some(sha.clone()),
        DiffRefs::Range { to, .. } => Some(to.clone()),
        DiffRefs::WorkingTree | DiffRefs::RangeToWorkingTree { .. } => None,
    };
    DiffSource::Vcs { old_ref, new_ref }
}

pub fn load_file_content(
    diff: &mut FileDiff,
    source: &DiffSource,
    backend: &dyn VcsBackend,
) -> bool {
    if diff.loaded {
        return false;
    }
    let DiffSource::Vcs { old_ref, new_ref } = source else {
        diff.loaded = true;
        return false;
    };
    let path = Path::new(&diff.filename);
    let old_content = if old_ref.is_empty() {
        String::new()
    } else {
        backend
            .get_file_content_at_ref(old_ref, path)
            .unwrap_or_default()
    };
    let new_content = match new_ref {
        Some(to) => backend
            .get_file_content_at_ref(to, path)
            .unwrap_or_default(),
        None => {
            fs::read_to_string(backend.working_tree_root().join(&diff.filename)).unwrap_or_default()
        }
    };
    diff.apply_contents(old_content, new_content);
    true
}

pub fn load_selected_file_contents(
    diffs: &mut [FileDiff],
    indices: &[usize],
    source: &DiffSource,
    backend: &dyn VcsBackend,
) -> bool {
    let DiffSource::Vcs { old_ref, new_ref } = source else {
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
    let old_contents: Vec<String> = if old_ref.is_empty() {
        vec![String::new(); unloaded_indices.len()]
    } else {
        backend
            .get_files_content_at_ref(old_ref, &paths)
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect()
    };
    let new_contents: Vec<String> = match new_ref {
        Some(to) => backend
            .get_files_content_at_ref(to, &paths)
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect(),
        None => {
            let root = backend.working_tree_root();
            unloaded_indices
                .iter()
                .map(|&i| fs::read_to_string(root.join(&diffs[i].filename)).unwrap_or_default())
                .collect()
        }
    };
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

fn pending_diffs_for_refs(
    refs: &DiffRefs,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let files = changed_files_with_status(refs, file_filter, backend);
    let source = vcs_source_for(refs, backend);
    let diffs = files
        .into_iter()
        .map(|(filename, status)| FileDiff::pending(filename, status))
        .collect();
    (diffs, source)
}

fn load_lazy_for_refs(
    refs: &DiffRefs,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let (mut diffs, source) = pending_diffs_for_refs(refs, file_filter, backend);
    if backend.name() != "git" {
        load_all_file_contents(&mut diffs, &source, backend);
        return (diffs, DiffSource::Eager);
    }
    (diffs, source)
}

pub fn load_lazy_file_diffs(
    options: &DiffOptions,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let refs = DiffRefs::from_options(options, backend);
    load_lazy_for_refs(&refs, options.file.as_deref(), backend)
}

pub fn load_lazy_file_diffs_with_warning(
    options: &DiffOptions,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource, Option<String>) {
    let (refs, warning) = DiffRefs::resolve_with_warning(options.reference.as_ref(), backend);
    let (diffs, source) = load_lazy_for_refs(&refs, options.file.as_deref(), backend);
    (diffs, source, warning)
}

pub fn load_lazy_single_commit_diffs(
    commit_id: &str,
    file_filter: &Option<Vec<String>>,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    load_lazy_for_refs(
        &DiffRefs::Single(commit_id.to_string()),
        file_filter.as_deref(),
        backend,
    )
}

pub fn load_lazy_stacked_entry_diffs(
    entry: &StackedEntry,
    file_filter: &Option<Vec<String>>,
    backend: &dyn VcsBackend,
) -> (Vec<FileDiff>, DiffSource) {
    let refs = match entry {
        StackedEntry::Commit(commit) => DiffRefs::Single(commit.commit_id.clone()),
        StackedEntry::WorkingTree => DiffRefs::WorkingTree,
    };
    load_lazy_for_refs(&refs, file_filter.as_deref(), backend)
}

pub fn resolve_stacked_entries(
    reference: Option<&CommitReference>,
    file_filter: Option<&[String]>,
    backend: &dyn VcsBackend,
) -> Result<Vec<StackedEntry>, String> {
    let Some(reference) = reference else {
        return Ok(Vec::new());
    };
    let (from, to, include_working_tree) = match reference {
        CommitReference::Single(_) => return Ok(Vec::new()),
        CommitReference::Range { from, to } => (from.clone(), to.clone(), false),
        CommitReference::TripleDots { from, to } => {
            let base = backend
                .get_merge_base(from, to)
                .unwrap_or_else(|_| from.clone());
            (base, to.clone(), false)
        }
        CommitReference::RangeToWorkingTree { from } => (
            from.clone(),
            backend.working_copy_parent_ref().to_string(),
            true,
        ),
        CommitReference::MergeBaseToWorkingTree { from } => {
            let head = backend.working_copy_parent_ref();
            let base = backend
                .get_merge_base(from, head)
                .unwrap_or_else(|_| from.clone());
            (base, head.to_string(), true)
        }
    };

    let mut entries: Vec<StackedEntry> = backend
        .get_commits_in_range(&from, &to)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(StackedEntry::Commit)
        .collect();

    if include_working_tree
        && !changed_files_with_status(&DiffRefs::WorkingTree, file_filter, backend).is_empty()
    {
        entries.push(StackedEntry::WorkingTree);
    }

    Ok(entries)
}

pub fn load_file_diffs(options: &DiffOptions, backend: &dyn VcsBackend) -> Vec<FileDiff> {
    let refs = DiffRefs::from_options(options, backend);
    let (mut diffs, source) = pending_diffs_for_refs(&refs, options.file.as_deref(), backend);
    load_all_file_contents(&mut diffs, &source, backend);
    diffs
}

pub fn load_single_commit_diffs(
    commit_id: &str,
    file_filter: &Option<Vec<String>>,
    backend: &dyn VcsBackend,
) -> Vec<FileDiff> {
    let (mut diffs, source) = pending_diffs_for_refs(
        &DiffRefs::Single(commit_id.to_string()),
        file_filter.as_deref(),
        backend,
    );
    load_all_file_contents(&mut diffs, &source, backend);
    diffs
}

#[cfg(test)]
mod tests {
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

    fn options_for(reference: Option<CommitReference>) -> DiffOptions {
        DiffOptions {
            reference,
            ..DiffOptions::default()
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
        let diffs = load_file_diffs(&options_for(None), &backend);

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
            &options_for(Some(CommitReference::RangeToWorkingTree {
                from: "HEAD~1".to_string(),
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

        let filtered = load_single_commit_diffs(
            &commits[0].commit_id,
            &Some(vec!["a.txt".to_string()]),
            &backend,
        );
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].status, FileStatus::Added);
        assert_eq!(filtered[0].new_content, "commit A\n");

        let modified = load_single_commit_diffs(&commits[1].commit_id, &None, &backend);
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
            let mut names: Vec<String> = load_file_diffs(&options_for(Some(reference)), &backend)
                .into_iter()
                .map(|d| d.filename)
                .collect();
            names.sort();
            names
        };

        assert_eq!(
            filenames_for(CommitReference::MergeBaseToWorkingTree {
                from: "trunk".to_string(),
            }),
            vec!["feature.txt", "uncommitted.txt"],
        );
        assert_eq!(
            filenames_for(CommitReference::RangeToWorkingTree {
                from: "trunk".to_string(),
            }),
            vec!["feature.txt", "trunk-only.txt", "uncommitted.txt"],
        );
        assert_eq!(
            validate_reference(
                Some(&CommitReference::MergeBaseToWorkingTree {
                    from: "missing".to_string(),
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
        let options = options_for(None);
        let (mut lazy_diffs, source) = load_lazy_file_diffs(&options, &backend);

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

        let DiffSource::Vcs { old_ref, new_ref } = &source else {
            panic!("expected Vcs diff source");
        };
        let git_stats = compute_git_diff_stats(p, old_ref, new_ref.as_deref(), None).unwrap();
        let eager_stats = lazy_diffs.iter().fold((0usize, 0usize), |(a, r), d| {
            let (da, dr) = count_added_removed(&d.old_content, &d.new_content);
            (a + da, r + dr)
        });
        assert_eq!(git_stats, eager_stats);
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
        let options = options_for(Some(CommitReference::RangeToWorkingTree {
            from: "HEAD~1".to_string(),
        }));
        let (initial, _) = load_lazy_file_diffs(&options, &backend);
        assert_eq!(initial.len(), 5);

        fs::write(p.join("reverted.txt"), "base\n").unwrap();
        fs::remove_file(p.join("added_removed.txt")).unwrap();
        fs::write(p.join("deleted_restored.txt"), "same\n").unwrap();
        fs::write(p.join("deleted_changed.txt"), "new\n").unwrap();

        let (reloaded, _) = load_lazy_file_diffs(&options, &backend);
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
            from: "trunk".to_string(),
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
