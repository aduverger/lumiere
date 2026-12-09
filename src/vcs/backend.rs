use std::path::Path;
use thiserror::Error;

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

/// Abstraction over git and jj backends.
///
/// Note: This trait intentionally does not require `Send + Sync` bounds.
/// The VCS backend is used synchronously from a single thread - there's no
/// cross-thread sharing needed. `JjBackend` holds `jj_lib::Workspace` which may
/// not be thread-safe, so adding these bounds would prevent jj support.
pub trait VcsBackend {
    /// Get list of changed files for a commit or range.
    fn get_changed_files(&self, reference: &str) -> Result<Vec<String>, VcsError>;

    /// Get changed files with their status without reading file contents.
    fn get_changed_files_with_status(
        &self,
        reference: &str,
    ) -> Result<Vec<(String, FileStatus)>, VcsError> {
        Ok(self
            .get_changed_files(reference)?
            .into_iter()
            .map(|path| (path, FileStatus::Modified))
            .collect())
    }

    /// Get file content at a specific ref.
    fn get_file_content_at_ref(&self, reference: &str, path: &Path) -> Result<String, VcsError>;

    /// Batch-fetch file contents at a single ref. Backends may override this to resolve
    /// the commit/tree once for the whole batch.
    fn get_files_content_at_ref(&self, reference: &str, paths: &[&Path]) -> Vec<Option<String>> {
        paths
            .iter()
            .map(|p| self.get_file_content_at_ref(reference, p).ok())
            .collect()
    }

    /// Get current branch name (or bookmark for jj).
    fn get_current_branch(&self) -> Result<Option<String>, VcsError>;

    /// Resolve a reference to a canonical commit SHA.
    /// Works with any ref type: git SHA, jj change ID, @, @-, bookmarks, branches, etc.
    fn resolve_ref(&self, reference: &str) -> Result<String, VcsError>;

    /// Get list of files changed in working tree (staged + unstaged + untracked).
    /// For git: combines diff --name-only, diff --cached --name-only, ls-files --others.
    /// For jj: diffs @ tree vs @- tree.
    fn get_working_tree_changed_files(&self) -> Result<Vec<String>, VcsError>;

    fn get_working_tree_changed_files_with_status(
        &self,
    ) -> Result<Vec<(String, FileStatus)>, VcsError> {
        Ok(self
            .get_working_tree_changed_files()?
            .into_iter()
            .map(|path| (path, FileStatus::Modified))
            .collect())
    }

    /// Get the merge base (common ancestor) of two refs.
    /// Used for triple-dot diffs (`A...B`).
    /// For git: runs `git merge-base <ref1> <ref2>`.
    /// For jj: uses revset to find common ancestor.
    fn get_merge_base(&self, ref1: &str, ref2: &str) -> Result<String, VcsError>;

    /// Get the parent reference for working tree comparisons.
    /// For git: returns "HEAD".
    /// For jj: returns "@-".
    fn working_copy_parent_ref(&self) -> &'static str;

    /// Get list of files changed between two refs (range diff).
    /// For git: runs `git diff --name-only <from> <to>`.
    /// For jj: diffs the trees of the two commits.
    fn get_range_changed_files(&self, from: &str, to: &str) -> Result<Vec<String>, VcsError>;

    fn get_range_changed_files_with_status(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, FileStatus)>, VcsError> {
        Ok(self
            .get_range_changed_files(from, to)?
            .into_iter()
            .map(|path| (path, FileStatus::Modified))
            .collect())
    }

    /// Get the parent ref for a commit, or the empty tree SHA for root commits.
    /// This handles the edge case where a commit has no parent (first commit).
    /// For git: returns "SHA^" if parent exists, else git empty tree SHA.
    /// For jj: returns "@-" or equivalent parent ref.
    fn get_parent_ref_or_empty(&self, reference: &str) -> Result<String, VcsError>;

    /// Get list of commits in a range for stacked diff mode.
    /// Returns commits in chronological order (oldest first).
    /// Excludes commits with no file changes (e.g., merge commits).
    ///
    /// For git: `git log --reverse from..to`, filtered by diff-tree
    /// For jj: revset `from::to`, filtered by tree diff
    fn get_commits_in_range(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Vec<StackedCommitInfo>, VcsError>;

    /// Get the name of this VCS backend ("git" or "jj").
    fn name(&self) -> &'static str;

    /// Root directory of the working tree. File paths returned by this backend
    /// are relative to it.
    fn working_tree_root(&self) -> &Path;

    /// Shared repository directory across linked worktrees/workspaces (e.g. Git's
    /// `--git-common-dir` or Jujutsu's `.jj/repo`), used to identify the logical repository.
    fn repository_common_dir(&self) -> &Path {
        self.working_tree_root()
    }

    /// Resolve a user-supplied reference to a branch/bookmark name if it names one.
    fn resolve_branch_name(&self, _reference: &str) -> Option<String> {
        None
    }

    /// List local and remote branches/bookmarks available for comparison.
    fn list_branches(&self) -> Result<Vec<BranchRef>, VcsError> {
        Ok(Vec::new())
    }

    /// Detect the repository's default base branch (e.g. `origin/main` or `main`), if any.
    fn default_base_branch(&self) -> Option<String> {
        None
    }

    /// Stable identifier for the current working-copy commit (HEAD SHA for git,
    /// change ID for jj), used as `last_seen_head` and detached-HEAD fallback.
    fn working_copy_review_id(&self) -> Option<String> {
        self.resolve_ref(self.working_copy_parent_ref()).ok()
    }
}
