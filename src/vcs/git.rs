use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use git2::{
    BranchType, Commit, Delta, DiffDelta, DiffOptions as GitDiffOptions, ErrorCode, FileMode,
    Patch, ReferenceType, Repository, Status, StatusOptions, Tree,
};

use super::backend::{
    BranchRef, ChangedFile, FileStatus, StackedCommitInfo, StatsJob, TreeRef, VcsBackend, VcsError,
    WatchSpec,
};
use super::VcsKind;

const MAX_WORKDIR_STATS_BYTES: u64 = 512 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8000;

pub struct GitBackend {
    repo: Repository,
    working_tree_root: PathBuf,
    common_dir: PathBuf,
}

impl GitBackend {
    pub fn new(path: &Path) -> Result<Self, VcsError> {
        let repo = Repository::discover(path).map_err(|e| match e.code() {
            ErrorCode::NotFound => VcsError::NotARepository,
            _ => VcsError::Other(format!("failed to open git repository: {e}")),
        })?;
        let working_tree_root = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
        let common_dir = repo.commondir().to_path_buf();
        Ok(Self {
            repo,
            working_tree_root,
            common_dir,
        })
    }

    fn validate_ref_format(reference: &str) -> Result<(), VcsError> {
        if reference.trim().starts_with('-') {
            return Err(VcsError::InvalidRef(format!(
                "references cannot start with '-': {reference}"
            )));
        }
        Ok(())
    }

    fn resolve_commit(&self, reference: &str) -> Result<Commit<'_>, VcsError> {
        resolve_git_commit(&self.repo, reference)
    }

    fn resolve_tree(&self, reference: &str) -> Result<Tree<'_>, VcsError> {
        self.resolve_commit(reference)?
            .tree()
            .map_err(|e| VcsError::Other(format!("failed to get tree for {reference}: {e}")))
    }

    fn diff_tree_deltas(
        &self,
        from: Option<&Tree<'_>>,
        to: Option<&Tree<'_>>,
    ) -> Result<Vec<ChangedFile>, VcsError> {
        let diff = self
            .repo
            .diff_tree_to_tree(from, to, None)
            .map_err(|e| VcsError::Other(format!("failed to create diff: {e}")))?;

        Ok(diff
            .deltas()
            .filter_map(|d| {
                let path = d.new_file().path().and_then(|p| p.to_str())?.to_string();
                let status = match d.status() {
                    Delta::Added | Delta::Untracked => FileStatus::Added,
                    Delta::Deleted => FileStatus::Deleted,
                    _ => FileStatus::Modified,
                };
                Some(ChangedFile { path, status })
            })
            .collect())
    }

    fn working_tree_status_files(&self) -> Result<Vec<ChangedFile>, VcsError> {
        const INDEX_CHANGES: Status = Status::INDEX_NEW
            .union(Status::INDEX_MODIFIED)
            .union(Status::INDEX_DELETED)
            .union(Status::INDEX_RENAMED)
            .union(Status::INDEX_TYPECHANGE);
        const WT_CHANGES: Status = Status::WT_NEW
            .union(Status::WT_MODIFIED)
            .union(Status::WT_DELETED)
            .union(Status::WT_RENAMED)
            .union(Status::WT_TYPECHANGE);

        let mut opts = StatusOptions::new();
        opts.include_untracked(true)
            .recurse_untracked_dirs(true)
            .exclude_submodules(true)
            .include_ignored(false)
            .update_index(false);

        let statuses = self
            .repo
            .statuses(Some(&mut opts))
            .map_err(|e| VcsError::Other(format!("failed to get status: {e}")))?;

        let mut head_tree: Option<Option<Tree<'_>>> = None;
        let mut files: HashMap<String, FileStatus> = HashMap::new();
        for entry in statuses.iter() {
            let Ok(path) = entry.path() else {
                continue;
            };
            let st = entry.status();
            let status = if !st.contains(Status::CONFLICTED)
                && st.intersects(INDEX_CHANGES)
                && st.intersects(WT_CHANGES)
            {
                let tree = head_tree.get_or_insert_with(|| {
                    self.repo.head().ok().and_then(|h| h.peel_to_tree().ok())
                });
                let Some(net_status) =
                    self.compare_tree_blob_with_workdir(tree.as_ref(), Path::new(path))
                else {
                    continue;
                };
                net_status
            } else if st.intersects(Status::WT_NEW | Status::INDEX_NEW) {
                FileStatus::Added
            } else if st.intersects(Status::WT_DELETED | Status::INDEX_DELETED) {
                FileStatus::Deleted
            } else {
                FileStatus::Modified
            };
            files.entry(path.to_string()).or_insert(status);
        }

        Ok(files
            .into_iter()
            .map(|(path, status)| ChangedFile { path, status })
            .collect())
    }

    fn diff_tree_to_working_tree(
        &self,
        from_tree: Option<&Tree<'_>>,
    ) -> Result<Vec<ChangedFile>, VcsError> {
        let mut opts = GitDiffOptions::new();
        opts.ignore_submodules(true)
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .update_index(false);
        let diff = self
            .repo
            .diff_tree_to_workdir_with_index(from_tree, Some(&mut opts))
            .map_err(|e| VcsError::Other(format!("failed to diff working tree: {e}")))?;

        let mut seen = HashSet::new();
        let mut files = Vec::new();
        for delta in diff.deltas() {
            let Some(path) = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .and_then(|p| p.to_str())
            else {
                continue;
            };
            if !seen.insert(path.to_string()) {
                continue;
            }
            if let Some(status) = self.compare_tree_blob_with_workdir(from_tree, Path::new(path)) {
                files.push(ChangedFile {
                    path: path.to_string(),
                    status,
                });
            }
        }

        Ok(files)
    }

    fn compare_tree_blob_with_workdir(
        &self,
        tree: Option<&Tree<'_>>,
        rel_path: &Path,
    ) -> Option<FileStatus> {
        let old_entry = tree.and_then(|t| t.get_path(rel_path).ok());
        let full_path = self.working_tree_root.join(rel_path);
        let meta = if has_symlink_ancestor(&self.working_tree_root, rel_path) {
            None
        } else {
            match fs::symlink_metadata(&full_path) {
                Ok(meta) => Some(meta),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    None
                }
                Err(_) => {
                    return Some(if old_entry.is_some() {
                        FileStatus::Modified
                    } else {
                        FileStatus::Added
                    });
                }
            }
        };
        match (old_entry, meta) {
            (None, None) => None,
            (None, Some(_)) => Some(FileStatus::Added),
            (Some(_), None) => Some(FileStatus::Deleted),
            (Some(entry), Some(meta)) => {
                let old_is_symlink = entry.filemode() == i32::from(FileMode::Link);
                if meta.file_type().is_symlink() {
                    if !old_is_symlink {
                        return Some(FileStatus::Modified);
                    }
                    let Ok(old) = self.repo.find_blob(entry.id()) else {
                        return Some(FileStatus::Modified);
                    };
                    return match fs::read_link(&full_path) {
                        Ok(target) if old.content() == target.as_os_str().as_encoded_bytes() => {
                            None
                        }
                        _ => Some(FileStatus::Modified),
                    };
                }
                if old_is_symlink || !meta.is_file() {
                    return Some(FileStatus::Modified);
                }
                let header_size = self
                    .repo
                    .odb()
                    .ok()
                    .and_then(|odb| odb.read_header(entry.id()).ok())
                    .map(|(size, _)| size as u64);
                if header_size.is_some_and(|old_size| meta.len() != old_size) {
                    return Some(FileStatus::Modified);
                }
                let Ok(old) = self.repo.find_blob(entry.id()) else {
                    return Some(FileStatus::Modified);
                };
                if meta.len() != old.size() as u64 {
                    return Some(FileStatus::Modified);
                }
                match fs::read(&full_path) {
                    Ok(new) if old.content() == new.as_slice() => None,
                    _ => Some(FileStatus::Modified),
                }
            }
        }
    }
}

fn resolve_git_commit<'repo>(
    repo: &'repo Repository,
    reference: &str,
) -> Result<Commit<'repo>, VcsError> {
    let reference = reference.trim();
    GitBackend::validate_ref_format(reference)?;
    let obj = repo
        .revparse_single(reference)
        .map_err(|_| VcsError::InvalidRef(reference.to_string()))?;
    obj.peel_to_commit()
        .map_err(|_| VcsError::InvalidRef(reference.to_string()))
}

fn commit_has_changes(repo: &Repository, commit: &Commit<'_>) -> bool {
    let Ok(tree) = commit.tree() else {
        return false;
    };
    let parent_tree = if commit.parent_count() > 0 {
        commit.parent(0).ok().and_then(|p| p.tree().ok())
    } else {
        None
    };
    repo.diff_tree_to_tree(parent_tree.as_ref(), Some(&tree), None)
        .is_ok_and(|diff| diff.deltas().next().is_some())
}

pub(super) fn merge_base_in_git(
    repo: &Repository,
    ref1: &str,
    ref2: &str,
) -> Result<String, VcsError> {
    let oid1 = resolve_git_commit(repo, ref1)?.id();
    let oid2 = resolve_git_commit(repo, ref2)?.id();
    let merge_base = repo
        .merge_base(oid1, oid2)
        .map_err(|e| VcsError::Other(format!("failed to find merge base: {e}")))?;
    Ok(merge_base.to_string())
}

pub(super) fn commits_in_git_range(
    repo: &Repository,
    from: &str,
    to: &str,
) -> Result<Vec<StackedCommitInfo>, VcsError> {
    let from_oid = resolve_git_commit(repo, from)?.id();
    let to_oid = resolve_git_commit(repo, to)?.id();

    let mut revwalk = repo
        .revwalk()
        .map_err(|e| VcsError::Other(format!("failed to create revwalk: {e}")))?;
    revwalk
        .push(to_oid)
        .map_err(|e| VcsError::Other(format!("failed to push to revwalk: {e}")))?;
    revwalk
        .hide(from_oid)
        .map_err(|e| VcsError::Other(format!("failed to hide from revwalk: {e}")))?;

    let mut commits = Vec::new();
    for oid_result in revwalk {
        let oid = oid_result.map_err(|e| VcsError::Other(format!("revwalk error: {e}")))?;
        let commit = repo
            .find_commit(oid)
            .map_err(|e| VcsError::Other(format!("failed to find commit: {e}")))?;

        if commit_has_changes(repo, &commit) {
            let commit_id = oid.to_string();
            let short_id = commit_id[..7.min(commit_id.len())].to_string();
            let summary = commit.summary().ok().flatten().unwrap_or("").to_string();
            commits.push(StackedCommitInfo {
                commit_id,
                short_id,
                change_id: None,
                summary,
            });
        }
    }

    commits.reverse();
    Ok(commits)
}

pub(super) fn list_remote_urls(repo: &Repository) -> Vec<(String, String)> {
    let Ok(remotes) = repo.remotes() else {
        return Vec::new();
    };
    let mut entries: Vec<(String, String)> = remotes
        .iter()
        .flatten()
        .filter_map(|name| {
            let url = repo.find_remote(name).ok()?.url().ok()?.to_string();
            Some((name.to_string(), url))
        })
        .collect();
    entries.sort_by(|a, b| {
        let a_origin = a.0 != "origin";
        let b_origin = b.0 != "origin";
        a_origin.cmp(&b_origin).then_with(|| a.0.cmp(&b.0))
    });
    entries
}

fn is_unborn_head(repo: &Repository) -> bool {
    matches!(repo.head(), Err(e) if e.code() == ErrorCode::UnbornBranch)
}

fn compute_git_diff_stats(
    repo_root: &Path,
    from: &TreeRef,
    to: &TreeRef,
    file_filter: Option<&[String]>,
) -> Option<(usize, usize)> {
    let repo = Repository::discover(repo_root).ok()?;
    let tree_for = |rev: &str| {
        repo.revparse_single(rev.trim())
            .ok()?
            .peel_to_commit()
            .ok()?
            .tree()
            .ok()
    };
    let old_tree = match from {
        TreeRef::Empty => None,
        TreeRef::Commit(rev)
            if matches!(to, TreeRef::WorkingTree)
                && rev.trim() == "HEAD"
                && is_unborn_head(&repo) =>
        {
            None
        }
        TreeRef::Commit(rev) => Some(tree_for(rev)?),
        TreeRef::WorkingTree => return None,
    };

    let mut opts = GitDiffOptions::new();
    opts.ignore_submodules(true);
    if let Some(filter) = file_filter {
        if filter.is_empty() {
            return Some((0, 0));
        }
        opts.disable_pathspec_match(true);
        for path in filter {
            opts.pathspec(path).ok()?;
        }
    }

    match to {
        TreeRef::Empty => {
            let diff = repo
                .diff_tree_to_tree(old_tree.as_ref(), None, Some(&mut opts))
                .ok()?;
            let stats = diff.stats().ok()?;
            Some((stats.insertions(), stats.deletions()))
        }
        TreeRef::Commit(rev) => {
            let new_tree = tree_for(rev)?;
            let diff = repo
                .diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), Some(&mut opts))
                .ok()?;
            let stats = diff.stats().ok()?;
            Some((stats.insertions(), stats.deletions()))
        }
        TreeRef::WorkingTree => compute_workdir_diff_stats(&repo, old_tree.as_ref(), &mut opts),
    }
}

// Avoid `diff.stats()` on working-tree diffs: libgit2 mmaps working-tree files,
// which raises SIGBUS if another process or test truncates a file concurrently.
fn compute_workdir_diff_stats(
    repo: &Repository,
    old_tree: Option<&Tree<'_>>,
    opts: &mut GitDiffOptions,
) -> Option<(usize, usize)> {
    let workdir = repo.workdir()?;
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .update_index(false);
    let diff = repo
        .diff_tree_to_workdir_with_index(old_tree, Some(opts))
        .ok()?;

    let mut total_added = 0usize;
    let mut total_removed = 0usize;

    for delta in diff.deltas() {
        let old_blob = (!delta.old_file().id().is_zero())
            .then(|| repo.find_blob(delta.old_file().id()).ok())
            .flatten();
        let old_bytes = old_blob.as_ref().map_or(&[][..], |blob| blob.content());
        if is_binary_prefix(old_bytes) {
            continue;
        }
        let Some(new_bytes) = read_workdir_bytes(workdir, &delta) else {
            continue;
        };
        if old_bytes == new_bytes.as_slice() {
            continue;
        }
        let Ok(patch) = Patch::from_buffers(
            old_bytes,
            delta.old_file().path(),
            &new_bytes,
            delta.new_file().path(),
            None,
        ) else {
            continue;
        };
        if let Ok((_, additions, deletions)) = patch.line_stats() {
            total_added += additions;
            total_removed += deletions;
        }
    }

    Some((total_added, total_removed))
}

fn has_symlink_ancestor(root: &Path, rel_path: &Path) -> bool {
    let Some(parent) = rel_path.parent() else {
        return false;
    };
    let mut cur = root.to_path_buf();
    for component in parent.components() {
        cur.push(component);
        if fs::symlink_metadata(&cur).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

fn read_workdir_text(root: &Path, rel_path: &Path) -> Option<String> {
    if has_symlink_ancestor(root, rel_path) {
        return None;
    }
    let full_path = root.join(rel_path);
    let meta = fs::symlink_metadata(&full_path).ok()?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(&full_path).ok()?;
        return Some(target.to_string_lossy().into_owned());
    }
    fs::read_to_string(&full_path).ok()
}

fn is_binary_prefix(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|&b| b == 0)
}

fn read_workdir_bytes(workdir: &Path, delta: &DiffDelta<'_>) -> Option<Vec<u8>> {
    if delta.status() == Delta::Deleted {
        return Some(Vec::new());
    }
    let rel_path = delta.new_file().path()?;
    let full_path = workdir.join(rel_path);
    match delta.new_file().mode() {
        FileMode::Link => {
            let target = fs::read_link(&full_path).ok()?;
            Some(target.as_os_str().as_encoded_bytes().to_vec())
        }
        FileMode::Blob | FileMode::BlobExecutable | FileMode::Unreadable => {
            let file = fs::File::open(&full_path).ok()?;
            let meta = file.metadata().ok()?;
            let file_len = meta.len();
            if !meta.is_file() || file_len > MAX_WORKDIR_STATS_BYTES {
                return None;
            }
            let mut buf = Vec::with_capacity(BINARY_SNIFF_BYTES.min(file_len as usize));
            let mut reader = file.take(MAX_WORKDIR_STATS_BYTES + 1);
            reader
                .by_ref()
                .take(BINARY_SNIFF_BYTES as u64)
                .read_to_end(&mut buf)
                .ok()?;
            if buf.contains(&0) {
                return None;
            }
            if buf.len() == BINARY_SNIFF_BYTES {
                buf.reserve((file_len as usize).saturating_sub(buf.len()));
                reader.read_to_end(&mut buf).ok()?;
                if buf.len() as u64 > MAX_WORKDIR_STATS_BYTES {
                    return None;
                }
            }
            Some(buf)
        }
        _ => None,
    }
}

impl VcsBackend for GitBackend {
    fn kind(&self) -> VcsKind {
        VcsKind::Git
    }

    fn working_tree_root(&self) -> &Path {
        &self.working_tree_root
    }

    fn repository_common_dir(&self) -> &Path {
        &self.common_dir
    }

    fn working_copy_parent_ref(&self) -> &'static str {
        "HEAD"
    }

    fn working_copy_spec_label(&self) -> &'static str {
        "HEAD..-"
    }

    fn is_working_copy_ref(&self, reference: &str) -> bool {
        reference.trim() == "HEAD"
    }

    fn resolve_ref(&self, reference: &str) -> Result<String, VcsError> {
        Ok(self.resolve_commit(reference)?.id().to_string())
    }

    fn get_merge_base(&self, ref1: &str, ref2: &str) -> Result<String, VcsError> {
        merge_base_in_git(&self.repo, ref1, ref2)
    }

    fn parent_tree_ref(&self, reference: &str) -> Result<TreeRef, VcsError> {
        let commit = self.resolve_commit(reference)?;
        if commit.parent_count() > 0 {
            let parent_id = commit
                .parent_id(0)
                .map_err(|e| VcsError::Other(format!("failed to get parent commit: {e}")))?;
            Ok(TreeRef::Commit(parent_id.to_string()))
        } else {
            Ok(TreeRef::Empty)
        }
    }

    fn changed_files(&self, from: &TreeRef, to: &TreeRef) -> Result<Vec<ChangedFile>, VcsError> {
        if matches!(to, TreeRef::WorkingTree)
            && matches!(from, TreeRef::Commit(from_rev) if from_rev.trim() == "HEAD")
        {
            return self.working_tree_status_files();
        }
        let from_tree = match from {
            TreeRef::Empty => None,
            TreeRef::Commit(from_rev) => Some(self.resolve_tree(from_rev)?),
            TreeRef::WorkingTree => {
                return Err(VcsError::InvalidRef(
                    "working tree cannot be the base of a diff".to_string(),
                ));
            }
        };
        match to {
            TreeRef::Empty if from_tree.is_none() => Ok(Vec::new()),
            TreeRef::Empty => self.diff_tree_deltas(from_tree.as_ref(), None),
            TreeRef::Commit(to_rev) => {
                let to_tree = self.resolve_tree(to_rev)?;
                self.diff_tree_deltas(from_tree.as_ref(), Some(&to_tree))
            }
            TreeRef::WorkingTree => self.diff_tree_to_working_tree(from_tree.as_ref()),
        }
    }

    fn read_files(&self, at: &TreeRef, paths: &[&Path]) -> Vec<Option<String>> {
        match at {
            TreeRef::Empty => vec![None; paths.len()],
            TreeRef::Commit(reference) => {
                let Ok(tree) = self.resolve_tree(reference) else {
                    return vec![None; paths.len()];
                };
                paths
                    .iter()
                    .map(|path| {
                        let entry = tree.get_path(path).ok()?;
                        let blob = self.repo.find_blob(entry.id()).ok()?;
                        Some(String::from_utf8_lossy(blob.content()).into_owned())
                    })
                    .collect()
            }
            TreeRef::WorkingTree => paths
                .iter()
                .map(|path| read_workdir_text(&self.working_tree_root, path))
                .collect(),
        }
    }

    fn get_current_branch(&self) -> Result<Option<String>, VcsError> {
        let head = self
            .repo
            .head()
            .map_err(|e| VcsError::Other(format!("failed to get HEAD: {e}")))?;

        Ok(head
            .is_branch()
            .then(|| head.shorthand().ok().map(String::from))
            .flatten())
    }

    fn resolve_branch_name(&self, reference: &str) -> Option<String> {
        let reference = reference.trim();
        Self::validate_ref_format(reference).ok()?;
        let (_, resolved) = self.repo.revparse_ext(reference).ok()?;
        let resolved = resolved?;
        if resolved.is_branch() || resolved.is_remote() {
            resolved.shorthand().ok().map(String::from)
        } else {
            None
        }
    }

    fn list_branches(&self) -> Result<Vec<BranchRef>, VcsError> {
        let branches = self
            .repo
            .branches(None)
            .map_err(|e| VcsError::Other(format!("failed to list branches: {e}")))?;

        let mut list = Vec::new();
        for entry in branches {
            let Ok((branch, kind)) = entry else {
                continue;
            };
            if kind == BranchType::Remote && branch.get().kind() == Some(ReferenceType::Symbolic) {
                continue;
            }
            let Ok(name) = branch.name() else {
                continue;
            };
            if kind == BranchType::Remote && name.ends_with("/HEAD") {
                continue;
            }
            list.push(BranchRef {
                name: name.to_string(),
                is_remote: kind == BranchType::Remote,
                is_current: kind == BranchType::Local && branch.is_head(),
            });
        }
        list.sort_by(|a, b| {
            a.is_remote
                .cmp(&b.is_remote)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(list)
    }

    fn default_base_branch(&self) -> Option<String> {
        let remote_head = self
            .repo
            .find_reference("refs/remotes/origin/HEAD")
            .ok()
            .and_then(|head_ref| {
                head_ref
                    .symbolic_target()
                    .ok()
                    .flatten()
                    .and_then(|target| target.strip_prefix("refs/remotes/").map(str::to_string))
            });
        if let Some(short) = remote_head.filter(|s| self.resolve_commit(s).is_ok()) {
            return Some(short);
        }
        for candidate in ["origin/main", "origin/master", "main", "master"] {
            if self.resolve_commit(candidate).is_ok() {
                return Some(candidate.to_string());
            }
        }
        None
    }

    fn get_commits_in_range(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Vec<StackedCommitInfo>, VcsError> {
        commits_in_git_range(&self.repo, from, to)
    }

    fn origin_remote_url(&self) -> Option<String> {
        self.repo
            .find_remote("origin")
            .ok()?
            .url()
            .ok()
            .map(str::to_string)
    }

    fn remote_urls(&self) -> Vec<(String, String)> {
        list_remote_urls(&self.repo)
    }

    fn git_dir(&self) -> Option<PathBuf> {
        Some(self.repo.path().to_path_buf())
    }

    fn watch_spec(&self) -> WatchSpec {
        let git_dir = self.repo.path().to_path_buf();
        let common_dir = self.common_dir.clone();
        let mut metadata_non_recursive = vec![git_dir.clone()];
        if common_dir != git_dir {
            metadata_non_recursive.push(common_dir.clone());
        }
        let refs_dir = common_dir.join("refs");
        let metadata_recursive = if refs_dir.is_dir() {
            vec![refs_dir]
        } else {
            Vec::new()
        };
        let is_ignored: Option<crate::vcs::IgnoreMatcher> = if cfg!(target_os = "linux") {
            Repository::open(&self.working_tree_root).ok().map(
                |repo| -> crate::vcs::IgnoreMatcher {
                    Box::new(move |rel: &Path| repo.is_path_ignored(rel).unwrap_or(false))
                },
            )
        } else {
            None
        };
        WatchSpec {
            root: self.working_tree_root.clone(),
            ignored_dir_names: vec![".git"],
            metadata_non_recursive,
            metadata_recursive,
            is_ignored,
        }
    }

    fn stats_job(
        &self,
        from: &TreeRef,
        to: &TreeRef,
        file_filter: Option<Vec<String>>,
    ) -> Option<StatsJob> {
        let repo_root = self.working_tree_root.clone();
        let from = from.clone();
        let to = to.clone();
        Some(Box::new(move || {
            compute_git_diff_stats(&repo_root, &from, &to, file_filter.as_deref())
        }))
    }
}

#[cfg(test)]
mod tests {
    use git2::ObjectFormat;
    use tempfile::TempDir;

    use super::*;
    use crate::vcs::test_utils::git;

    fn init_repo() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        git(dir.path(), &["init"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test User"]);
        fs::write(dir.path().join("README.md"), "hello\n").expect("write README");
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "init"]);
        dir
    }

    fn head_ref() -> TreeRef {
        TreeRef::Commit("HEAD".to_string())
    }

    #[test]
    fn test_basic_commit_and_content_queries() {
        let dir = init_repo();
        let backend = GitBackend::new(dir.path()).expect("open repo");

        let root_changes = backend.changed_files(&TreeRef::Empty, &head_ref()).unwrap();
        assert_eq!(
            root_changes,
            vec![ChangedFile {
                path: "README.md".to_string(),
                status: FileStatus::Added,
            }]
        );
        assert!(backend.get_current_branch().unwrap().is_some());
        assert_eq!(
            backend.read_files(
                &head_ref(),
                &[Path::new("README.md"), Path::new("missing.txt")]
            ),
            vec![Some("hello\n".to_string()), None]
        );
        assert_eq!(
            backend.read_files(&TreeRef::Empty, &[Path::new("README.md")]),
            vec![None]
        );

        let sha = backend.resolve_ref("HEAD").unwrap();
        assert_eq!(sha.len(), 40);
        assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(backend.resolve_ref("nonexistent_ref_xyz").is_err());

        for reference in ["--upload-pack=evil", "-n"] {
            assert!(matches!(
                backend.resolve_ref(reference),
                Err(VcsError::InvalidRef(_))
            ));
        }
    }

    #[test]
    fn test_working_tree_changed_files() {
        let dir = init_repo();
        let backend = GitBackend::new(dir.path()).expect("open repo");
        assert!(backend
            .changed_files(&head_ref(), &TreeRef::WorkingTree)
            .unwrap()
            .is_empty());

        fs::write(dir.path().join("README.md"), "modified\n").unwrap();
        fs::write(dir.path().join("new.txt"), "new file\n").unwrap();

        let files = backend
            .changed_files(&head_ref(), &TreeRef::WorkingTree)
            .unwrap();
        assert!(files.iter().any(|f| f.path == "README.md"));
        assert!(files.iter().any(|f| f.path == "new.txt"));

        fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        fs::remove_file(dir.path().join("new.txt")).unwrap();
        assert!(backend
            .changed_files(&head_ref(), &TreeRef::WorkingTree)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_unborn_head_working_tree_diff_and_stats() {
        let dir = TempDir::new().expect("temp dir");
        let p = dir.path();
        git(p, &["init"]);
        fs::write(p.join("staged.rs"), "fn a() {}\nfn b() {}\n").unwrap();
        git(p, &["add", "staged.rs"]);
        fs::write(p.join("untracked.rs"), "fn c() {}\n").unwrap();

        let backend = GitBackend::new(p).expect("open unborn repo");
        let mut files = backend
            .changed_files(&head_ref(), &TreeRef::WorkingTree)
            .unwrap();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            files,
            vec![
                ChangedFile {
                    path: "staged.rs".to_string(),
                    status: FileStatus::Added,
                },
                ChangedFile {
                    path: "untracked.rs".to_string(),
                    status: FileStatus::Added,
                },
            ]
        );
        assert_eq!(
            compute_git_diff_stats(p, &head_ref(), &TreeRef::WorkingTree, None),
            Some((3, 0))
        );
        assert!(matches!(
            backend.changed_files(
                &TreeRef::Commit("missing_ref".to_string()),
                &TreeRef::WorkingTree
            ),
            Err(VcsError::InvalidRef(_))
        ));
    }

    #[test]
    fn test_working_tree_omits_staged_changes_reverted_in_workdir() {
        let dir = init_repo();
        let p = dir.path();
        fs::write(p.join("reverted.txt"), "v1\n").unwrap();
        fs::write(p.join("deleted_restored.txt"), "keep\n").unwrap();
        fs::write(p.join("deleted_rewritten.txt"), "old\n").unwrap();
        fs::write(p.join("still_diff.txt"), "a\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "seed"]);

        let backend = GitBackend::new(p).expect("open repo");

        fs::write(p.join("reverted.txt"), "v2\n").unwrap();
        fs::write(p.join("staged_new_deleted.txt"), "temp\n").unwrap();
        fs::remove_file(p.join("deleted_restored.txt")).unwrap();
        fs::remove_file(p.join("deleted_rewritten.txt")).unwrap();
        fs::write(p.join("still_diff.txt"), "b\n").unwrap();
        git(p, &["add", "-A"]);

        fs::write(p.join("reverted.txt"), "v1\n").unwrap();
        fs::remove_file(p.join("staged_new_deleted.txt")).unwrap();
        fs::write(p.join("deleted_restored.txt"), "keep\n").unwrap();
        fs::write(p.join("deleted_rewritten.txt"), "new\n").unwrap();
        fs::write(p.join("still_diff.txt"), "c\n").unwrap();

        let mut files = backend
            .changed_files(&head_ref(), &TreeRef::WorkingTree)
            .unwrap();
        files.sort_by(|a, b| a.path.cmp(&b.path));

        assert_eq!(
            files,
            vec![
                ChangedFile {
                    path: "deleted_rewritten.txt".to_string(),
                    status: FileStatus::Modified,
                },
                ChangedFile {
                    path: "still_diff.txt".to_string(),
                    status: FileStatus::Modified,
                },
            ]
        );
    }

    #[test]
    fn test_merge_base() {
        let dir = init_repo();
        let p = dir.path();

        git(p, &["checkout", "-b", "branch"]);
        fs::write(p.join("README.md"), "branch\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "branch commit"]);

        let base_branch = GitBackend::new(p).unwrap().resolve_ref("HEAD~1").unwrap();
        git(p, &["checkout", "-b", "other"]);
        fs::write(p.join("other.txt"), "other\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "other commit"]);

        let backend = GitBackend::new(p).unwrap();
        let merge_base = backend.get_merge_base("branch", "other").unwrap();
        assert_eq!(merge_base.len(), 40);
        assert_ne!(merge_base, base_branch);
        assert!(backend.get_merge_base("HEAD", "nonexistent_xyz").is_err());
    }

    #[test]
    fn test_parent_tree_ref_for_root_and_child_commits() {
        let dir = init_repo();
        let backend = GitBackend::new(dir.path()).unwrap();
        let root_sha = backend.resolve_ref("HEAD").unwrap();

        assert_eq!(backend.parent_tree_ref("HEAD").unwrap(), TreeRef::Empty);

        fs::write(dir.path().join("README.md"), "second\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "second"]);

        assert_eq!(
            backend.parent_tree_ref("HEAD").unwrap(),
            TreeRef::Commit(root_sha)
        );
    }

    #[test]
    fn test_commits_in_range_ordering_fields_and_empty_filtering() {
        let dir = init_repo();
        let p = dir.path();

        fs::write(p.join("file.txt"), "B\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "commit B"]);

        git(p, &["commit", "--allow-empty", "-m", "empty commit"]);

        fs::write(p.join("file.txt"), "C\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "commit C"]);

        let backend = GitBackend::new(p).unwrap();
        assert!(backend
            .get_commits_in_range("HEAD", "HEAD")
            .unwrap()
            .is_empty());

        let commits = backend.get_commits_in_range("HEAD~3", "HEAD").unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].summary, "commit B");
        assert_eq!(commits[1].summary, "commit C");
        assert_eq!(commits[0].commit_id.len(), 40);
        assert_eq!(commits[0].short_id.len(), 7);
        assert!(commits[0].change_id.is_none());
    }

    #[test]
    fn test_compute_git_diff_stats_handles_workdir_deltas_binaries_and_filters() {
        let dir = TempDir::new().expect("temp dir");
        let p = dir.path();
        git(p, &["init"]);
        git(p, &["config", "user.email", "test@example.com"]);
        git(p, &["config", "user.name", "Test User"]);
        fs::write(p.join("modified.rs"), "a\nb\n").unwrap();
        fs::write(p.join("deleted.rs"), "d1\nd2\n").unwrap();
        fs::write(p.join("control.txt"), "\x01\x02\x03\n").unwrap();
        fs::write(p.join("bin.dat"), b"\x00\x01\x02\x03").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "init"]);

        assert_eq!(
            compute_git_diff_stats(p, &TreeRef::Empty, &head_ref(), None),
            Some((5, 0))
        );

        fs::write(p.join("modified.rs"), "a\nb2\nc\n").unwrap();
        fs::remove_file(p.join("deleted.rs")).unwrap();
        fs::write(p.join("control.txt"), "\x01\x02\x03\nnext\n").unwrap();
        fs::write(p.join("staged.rs"), "s1\n").unwrap();
        git(p, &["add", "staged.rs"]);
        fs::write(p.join("staged.rs"), "s1\ns2\ns3\n").unwrap();
        fs::create_dir_all(p.join("nested")).unwrap();
        fs::write(p.join("nested/untracked.rs"), "u1\nu2\n").unwrap();
        fs::write(p.join("bin.dat"), b"\x00\x09\x08\x07\x06").unwrap();
        let mut large_bin = vec![b'x'; BINARY_SNIFF_BYTES + 2048];
        large_bin[100] = 0;
        fs::write(p.join("new.bin"), &large_bin).unwrap();

        assert_eq!(
            compute_git_diff_stats(p, &head_ref(), &TreeRef::WorkingTree, None),
            Some((8, 3))
        );
        assert_eq!(
            compute_git_diff_stats(
                p,
                &head_ref(),
                &TreeRef::WorkingTree,
                Some(&["modified.rs".to_string(), "nested/untracked.rs".to_string()])
            ),
            Some((4, 1))
        );
        assert_eq!(
            compute_git_diff_stats(p, &head_ref(), &TreeRef::WorkingTree, Some(&[])),
            Some((0, 0))
        );
    }

    #[test]
    fn test_compute_git_diff_stats_survives_concurrent_workdir_truncation() {
        use std::fmt::Write;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let dir = init_repo();
        let p = dir.path();
        let file = p.join("big.rs");
        let mut base = String::new();
        for i in 0..1500 {
            let _ = writeln!(base, "let base_{i} = {i};");
        }
        fs::write(&file, &base).unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "add big"]);

        let mut large = String::new();
        for i in 0..2500 {
            let _ = writeln!(large, "let line_{i} = {i};");
        }
        fs::write(&file, &large).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let writer_done = Arc::clone(&done);
        let writer_file = file.clone();
        let writer = std::thread::spawn(move || {
            for i in 0..150 {
                let content = if i % 2 == 0 {
                    "short\n"
                } else {
                    large.as_str()
                };
                fs::write(&writer_file, content).unwrap();
            }
            writer_done.store(true, Ordering::Release);
        });

        let mut polls = 0usize;
        while !done.load(Ordering::Acquire) || polls == 0 {
            assert!(compute_git_diff_stats(p, &head_ref(), &TreeRef::WorkingTree, None).is_some());
            polls += 1;
        }
        writer.join().unwrap();
    }

    #[test]
    fn test_sha256_repository_operations() {
        let dir = TempDir::new().expect("temp dir");
        let p = dir.path();
        let mut init_opts = git2::RepositoryInitOptions::new();
        init_opts.object_format(ObjectFormat::Sha256);
        Repository::init_opts(p, &init_opts).expect("init sha256 repo");
        git(p, &["config", "user.email", "test@example.com"]);
        git(p, &["config", "user.name", "Test User"]);
        fs::create_dir_all(p.join("sub")).unwrap();
        fs::write(p.join("sub/lib.rs"), "line 1\nline 2\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "init sha256"]);

        let backend = GitBackend::new(&p.join("sub")).expect("discover sha256 repo from subdir");
        let root_sha = backend.resolve_ref("HEAD").unwrap();
        assert_eq!(root_sha.len(), 64);
        assert!(root_sha.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(backend.parent_tree_ref("HEAD").unwrap(), TreeRef::Empty);
        assert_eq!(
            compute_git_diff_stats(p, &TreeRef::Empty, &head_ref(), None),
            Some((2, 0))
        );
        assert_eq!(
            backend.read_files(&head_ref(), &[Path::new("sub/lib.rs")]),
            vec![Some("line 1\nline 2\n".to_string())]
        );

        fs::write(p.join("sub/lib.rs"), "line 1\nline 2 updated\nline 3\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "second sha256"]);

        assert_eq!(
            backend.parent_tree_ref("HEAD").unwrap(),
            TreeRef::Commit(root_sha.clone())
        );
        let commits = backend.get_commits_in_range(&root_sha, "HEAD").unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].commit_id.len(), 64);
        assert_eq!(commits[0].summary, "second sha256");

        let merge_base = backend.get_merge_base(&root_sha, "HEAD").unwrap();
        assert_eq!(merge_base, root_sha);

        fs::write(
            p.join("sub/lib.rs"),
            "line 1\nline 2 updated\nline 3\nline 4\n",
        )
        .unwrap();
        fs::write(p.join("untracked.txt"), "new\n").unwrap();
        let mut wt_files = backend
            .changed_files(&head_ref(), &TreeRef::WorkingTree)
            .unwrap();
        wt_files.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(
            wt_files,
            vec![
                ChangedFile {
                    path: "sub/lib.rs".to_string(),
                    status: FileStatus::Modified,
                },
                ChangedFile {
                    path: "untracked.txt".to_string(),
                    status: FileStatus::Added,
                },
            ]
        );
        assert_eq!(
            compute_git_diff_stats(p, &head_ref(), &TreeRef::WorkingTree, None),
            Some((2, 0))
        );
    }

    #[test]
    fn test_discover_preserves_non_not_found_repository_errors() {
        let non_repo = TempDir::new().expect("temp dir");
        assert!(matches!(
            GitBackend::new(non_repo.path()),
            Err(VcsError::NotARepository)
        ));

        let broken_repo = init_repo();
        let config_path = broken_repo.path().join(".git/config");
        fs::write(
            &config_path,
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tobjectformat = unknown-format\n",
        )
        .unwrap();

        let Err(err) = GitBackend::new(broken_repo.path()) else {
            panic!("opening repo with unknown objectformat should fail");
        };
        assert!(
            matches!(err, VcsError::Other(ref msg) if msg.contains("unknown object format")),
            "expected VcsError::Other preserving libgit2 error, got: {err:?}"
        );
    }

    #[test]
    fn test_list_branches_and_default_base_branch() {
        let dir = TempDir::new().expect("temp dir");
        let p = dir.path();
        let mut init_opts = git2::RepositoryInitOptions::new();
        init_opts.initial_head("main").expect("set initial head");
        let repo = Repository::init_opts(p, &init_opts).expect("init repo");
        git(p, &["config", "user.email", "test@example.com"]);
        git(p, &["config", "user.name", "Test User"]);
        fs::write(p.join("README.md"), "hello\n").expect("write README");
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "init"]);

        let head_oid = repo.head().unwrap().target().unwrap();
        repo.reference("refs/remotes/origin/main", head_oid, true, "remote main")
            .unwrap();
        repo.reference_symbolic(
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
            true,
            "origin HEAD",
        )
        .unwrap();
        drop(repo);

        git(p, &["checkout", "-b", "feat/live-compare"]);

        let backend = GitBackend::new(p).unwrap();
        assert_eq!(
            backend.default_base_branch().as_deref(),
            Some("origin/main")
        );

        let branches = backend.list_branches().unwrap();
        assert!(branches.iter().all(|b| b.name != "origin/HEAD"));
        assert_eq!(
            branches,
            vec![
                BranchRef {
                    name: "feat/live-compare".to_string(),
                    is_remote: false,
                    is_current: true,
                },
                BranchRef {
                    name: "main".to_string(),
                    is_remote: false,
                    is_current: false,
                },
                BranchRef {
                    name: "origin/main".to_string(),
                    is_remote: true,
                    is_current: false,
                },
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_working_tree_symlink_reads_link_target_and_omits_reverted_symlink() {
        use std::os::unix::fs::symlink;

        let dir = init_repo();
        let p = dir.path();
        let outside = TempDir::new().expect("outside temp dir");
        let outside_secret = outside.path().join("secret.txt");
        fs::write(&outside_secret, "do not read target contents\n").unwrap();

        fs::write(p.join("target_a.txt"), "contents of a\n").unwrap();
        symlink("target_a.txt", p.join("link")).unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "add symlink"]);

        let backend = GitBackend::new(p).expect("open repo");

        fs::remove_file(p.join("link")).unwrap();
        symlink(&outside_secret, p.join("link")).unwrap();
        symlink("dangling_target.txt", p.join("broken_link")).unwrap();

        let outside_str = outside_secret.to_string_lossy().into_owned();
        assert_eq!(
            backend.read_files(&head_ref(), &[Path::new("link")]),
            vec![Some("target_a.txt".to_string())]
        );
        assert_eq!(
            backend.read_files(
                &TreeRef::WorkingTree,
                &[Path::new("link"), Path::new("broken_link")]
            ),
            vec![Some(outside_str), Some("dangling_target.txt".to_string())]
        );

        git(p, &["add", "link"]);
        fs::remove_file(p.join("link")).unwrap();
        fs::remove_file(p.join("broken_link")).unwrap();
        symlink("target_a.txt", p.join("link")).unwrap();
        assert!(
            backend
                .changed_files(&head_ref(), &TreeRef::WorkingTree)
                .unwrap()
                .is_empty(),
            "staged symlink reverted to HEAD target should produce no net diff"
        );

        fs::remove_file(p.join("link")).unwrap();
        fs::write(p.join("link"), "target_a.txt").unwrap();
        assert_eq!(
            backend
                .changed_files(&head_ref(), &TreeRef::WorkingTree)
                .unwrap(),
            vec![ChangedFile {
                path: "link".to_string(),
                status: FileStatus::Modified,
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_working_tree_does_not_traverse_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = init_repo();
        let p = dir.path();
        let outside = TempDir::new().expect("outside temp dir");
        fs::write(outside.path().join("file.txt"), "outside secret\n").unwrap();

        fs::create_dir(p.join("nested")).unwrap();
        fs::write(p.join("nested/file.txt"), "tracked content\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "add nested dir"]);

        let base_sha = GitBackend::new(p).unwrap().resolve_ref("HEAD").unwrap();
        fs::write(p.join("other.txt"), "other\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "second commit"]);

        fs::remove_dir_all(p.join("nested")).unwrap();
        symlink(outside.path(), p.join("nested")).unwrap();

        let backend = GitBackend::new(p).expect("open repo");
        assert_eq!(
            backend.read_files(
                &TreeRef::WorkingTree,
                &[Path::new("nested/file.txt"), Path::new("nested")]
            ),
            vec![None, Some(outside.path().to_string_lossy().into_owned())]
        );

        let changes = backend
            .changed_files(&TreeRef::Commit(base_sha), &TreeRef::WorkingTree)
            .unwrap();
        assert!(changes.contains(&ChangedFile {
            path: "nested/file.txt".to_string(),
            status: FileStatus::Deleted,
        }));
    }

    #[test]
    fn test_working_tree_queries_do_not_rewrite_index() {
        use std::time::{Duration, SystemTime};

        let dir = init_repo();
        let p = dir.path();
        let index_path = p.join(".git/index");
        let index_before = fs::read(&index_path).unwrap();

        let stale_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        fs::File::options()
            .write(true)
            .open(p.join("README.md"))
            .unwrap()
            .set_modified(stale_time)
            .unwrap();

        let backend = GitBackend::new(p).expect("open repo");
        assert!(backend
            .changed_files(&head_ref(), &TreeRef::WorkingTree)
            .unwrap()
            .is_empty());
        assert_eq!(
            backend
                .changed_files(&TreeRef::Empty, &TreeRef::WorkingTree)
                .unwrap(),
            vec![ChangedFile {
                path: "README.md".to_string(),
                status: FileStatus::Added,
            }]
        );
        assert_eq!(
            compute_git_diff_stats(p, &head_ref(), &TreeRef::WorkingTree, None),
            Some((0, 0))
        );
        assert_eq!(
            fs::read(&index_path).unwrap(),
            index_before,
            "read-only working-tree queries should not refresh or rewrite .git/index"
        );
    }
}
