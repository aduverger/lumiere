use std::path::{Path, PathBuf};
use thiserror::Error;

use super::VcsKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
}

impl FileStatus {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
        }
    }

    pub fn from_contents(old: &str, new: &str) -> Self {
        if old.is_empty() && !new.is_empty() {
            Self::Added
        } else if !old.is_empty() && new.is_empty() {
            Self::Deleted
        } else {
            Self::Modified
        }
    }
}

/// Snapshot endpoint for VCS diff and file-read queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRef {
    /// Empty tree (used as the parent of a root commit).
    Empty,
    /// A committed revision (SHA, branch, bookmark, or revset).
    Commit(String),
    /// The live working tree (staged + unstaged + untracked in Git; `@` in Jujutsu).
    WorkingTree,
}

/// A path returned by `VcsBackend::changed_files` with its net status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: String,
    pub status: FileStatus,
}

/// Predicate matching ignored relative paths when walking the working tree.
pub type IgnoreMatcher = Box<dyn Fn(&Path) -> bool + Send>;

/// Backend-supplied watch configuration so the filesystem watcher stays VCS-agnostic.
pub struct WatchSpec {
    pub root: PathBuf,
    /// Directory names to skip when walking the working tree (e.g. `".git"`, `".jj"`).
    pub ignored_dir_names: Vec<&'static str>,
    /// VCS metadata directories watched non-recursively (e.g. `.git`, common dir, `.jj/repo/op_heads/heads`).
    pub metadata_non_recursive: Vec<PathBuf>,
    /// VCS metadata directories watched recursively (e.g. `.git/refs`).
    pub metadata_recursive: Vec<PathBuf>,
    /// Optional relative-path ignore predicate (e.g. `.gitignore` via `git2`).
    pub is_ignored: Option<IgnoreMatcher>,
}

/// Background stats computation closure returned by backends that support async line stats.
pub type StatsJob = Box<dyn FnOnce() -> Option<(usize, usize)> + Send>;

/// Error types for VCS operations.
#[derive(Error, Debug)]
pub enum VcsError {
    #[error("invalid reference: {0}")]
    InvalidRef(String),

    #[error("file not found: {0}")]
    FileNotFound(String),

    #[error("not a repository")]
    NotARepository,

    #[error("command failed: {0}")]
    CommandFailed(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

/// Lightweight commit info for stacked diff navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackedCommitInfo {
    /// Full commit ID (git SHA or jj commit ID)
    pub commit_id: String,
    /// Short ID for display (7-12 chars)
    pub short_id: String,
    /// Change ID (jj only, None for git)
    pub change_id: Option<String>,
    /// First line of commit message
    pub summary: String,
}

/// A branch or bookmark reference offered by the live compare picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchRef {
    pub name: String,
    pub is_remote: bool,
    pub is_current: bool,
}

/// One step in stacked diff navigation: either a commit or trailing uncommitted working-tree changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StackedEntry {
    Commit(StackedCommitInfo),
    WorkingTree,
}

impl StackedEntry {
    pub const WORKING_TREE_VIEWED_KEY: &'static str = "working-tree";

    pub fn viewed_key(&self) -> &str {
        match self {
            Self::Commit(info) => info.commit_id.as_str(),
            Self::WorkingTree => Self::WORKING_TREE_VIEWED_KEY,
        }
    }

    pub fn commit(&self) -> Option<&StackedCommitInfo> {
        match self {
            Self::Commit(info) => Some(info),
            Self::WorkingTree => None,
        }
    }

    pub fn is_working_tree(&self) -> bool {
        matches!(self, Self::WorkingTree)
    }
}

/// Abstraction over Git and Jujutsu backends.
///
/// Intentionally omits `Send + Sync` because `JjBackend` holds `jj_lib::Workspace`
/// on the main thread; background jobs (stats, watch) obtain self-contained `Send`
/// handles from `stats_job()` and `watch_spec()`.
pub trait VcsBackend {
    fn kind(&self) -> VcsKind;

    fn name(&self) -> &'static str {
        self.kind().as_str()
    }

    /// Root directory of the working tree. File paths returned by this backend
    /// are relative to it.
    fn working_tree_root(&self) -> &Path;

    /// Shared repository directory across linked worktrees/workspaces (e.g. Git's
    /// `--git-common-dir` or Jujutsu's `.jj/repo`), used to identify the logical repository.
    fn repository_common_dir(&self) -> &Path {
        self.working_tree_root()
    }

    /// Parent reference for working-tree comparisons (`"HEAD"` for Git, `"@-"` for Jujutsu).
    fn working_copy_parent_ref(&self) -> &'static str;

    /// Display spec shown in the compare picker for working-tree changes (`"HEAD..-"` or `"@-..@"`).
    fn working_copy_spec_label(&self) -> &'static str;

    /// Whether `reference` names the current working-copy revision (`HEAD` for Git, `@` for Jujutsu).
    fn is_working_copy_ref(&self, reference: &str) -> bool;

    /// Reload any cached repository snapshot before reading updated diffs or refs.
    fn refresh(&self) {}

    /// Resolve a user-supplied reference to a canonical commit ID.
    fn resolve_ref(&self, reference: &str) -> Result<String, VcsError>;

    /// Get the merge base (common ancestor) of two refs.
    fn get_merge_base(&self, ref1: &str, ref2: &str) -> Result<String, VcsError>;

    /// Get the parent tree reference for a commit, or `TreeRef::Empty` for root commits.
    fn parent_tree_ref(&self, reference: &str) -> Result<TreeRef, VcsError>;

    /// List changed files and their net statuses between two snapshots without reading file contents.
    fn changed_files(&self, from: &TreeRef, to: &TreeRef) -> Result<Vec<ChangedFile>, VcsError>;

    /// Batch-read file contents at `at`, aligned 1:1 with `paths` (`None` when absent).
    fn read_files(&self, at: &TreeRef, paths: &[&Path]) -> Vec<Option<String>>;

    /// Get current branch name (or bookmark for Jujutsu).
    fn get_current_branch(&self) -> Result<Option<String>, VcsError>;

    /// Resolve a user-supplied reference to a branch/bookmark name if it names one.
    fn resolve_branch_name(&self, _reference: &str) -> Option<String> {
        None
    }

    /// List local and remote branches/bookmarks available for comparison.
    fn list_branches(&self) -> Result<Vec<BranchRef>, VcsError> {
        Ok(Vec::new())
    }

    /// Detect the repository's default base branch (e.g. `origin/main` or `main@origin`), if any.
    fn default_base_branch(&self) -> Option<String> {
        None
    }

    /// Stable identifier for the current working-copy commit (HEAD SHA for Git,
    /// change ID for Jujutsu), used as `last_seen_head` and detached-HEAD fallback.
    fn working_copy_review_id(&self) -> Option<String> {
        self.resolve_ref(self.working_copy_parent_ref()).ok()
    }

    /// Get commits in `(from..to]` in chronological order (oldest first),
    /// excluding commits with no file changes.
    fn get_commits_in_range(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Vec<StackedCommitInfo>, VcsError>;

    /// URL of the `origin` remote, if configured (used to resolve GitHub `owner/repo`).
    fn origin_remote_url(&self) -> Option<String> {
        self.remote_urls()
            .into_iter()
            .find(|(name, _)| name == "origin")
            .map(|(_, url)| url)
    }

    /// All configured Git remotes as `(name, url)` pairs (`origin` first when present).
    fn remote_urls(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Underlying Git directory (`--git-dir`) for running `git fetch`, if Git-backed.
    fn git_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Filesystem watch configuration for `--watch`.
    fn watch_spec(&self) -> WatchSpec {
        WatchSpec {
            root: self.working_tree_root().to_path_buf(),
            ignored_dir_names: Vec::new(),
            metadata_non_recursive: Vec::new(),
            metadata_recursive: Vec::new(),
            is_ignored: None,
        }
    }

    /// Optional background line-stats job for lazy diffs. Backends returning `None`
    /// fall back to eager content loading so totals are still accurate.
    fn stats_job(
        &self,
        _from: &TreeRef,
        _to: &TreeRef,
        _file_filter: Option<Vec<String>>,
    ) -> Option<StatsJob> {
        None
    }
}
