use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use git2::{
    BranchType, Commit, Delta, DiffDelta, DiffOptions as GitDiffOptions, ErrorCode, FileMode,
    ObjectFormat, Patch, ReferenceType, Repository, Status, StatusOptions, Tree,
};

use super::backend::{BranchRef, FileStatus, StackedCommitInfo, VcsBackend, VcsError};

const GIT_EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const GIT_EMPTY_TREE_SHA256: &str =
    "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";
const MAX_WORKDIR_STATS_BYTES: u64 = 512 * 1024 * 1024;
const BINARY_SNIFF_BYTES: usize = 8000;

fn empty_tree_sha(format: ObjectFormat) -> &'static str {
    match format {
        ObjectFormat::Sha1 => GIT_EMPTY_TREE_SHA1,
        ObjectFormat::Sha256 => GIT_EMPTY_TREE_SHA256,
    }
}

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
        let reference = reference.trim();
        Self::validate_ref_format(reference)?;
        let obj = self
            .repo
            .revparse_single(reference)
            .map_err(|_| VcsError::InvalidRef(reference.to_string()))?;
        obj.peel_to_commit()
            .map_err(|_| VcsError::InvalidRef(reference.to_string()))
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
    ) -> Result<Vec<(String, FileStatus)>, VcsError> {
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
                Some((path, status))
            })
            .collect())
    }

    fn compare_tree_blob_with_workdir(
        &self,
        tree: Option<&Tree<'_>>,
        rel_path: &Path,
    ) -> Option<FileStatus> {
        let old_blob = tree
            .and_then(|t| t.get_path(rel_path).ok())
            .and_then(|entry| self.repo.find_blob(entry.id()).ok());
        let full_path = self.working_tree_root.join(rel_path);
        let meta = match fs::symlink_metadata(&full_path) {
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
                return Some(if old_blob.is_some() {
                    FileStatus::Modified
                } else {
                    FileStatus::Added
                });
            }
        };
        match (old_blob, meta) {
            (None, None) => None,
            (None, Some(_)) => Some(FileStatus::Added),
            (Some(_), None) => Some(FileStatus::Deleted),
            (Some(old), Some(meta)) => {
                if !meta.is_file() || meta.len() != old.size() as u64 {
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

pub fn compute_git_diff_stats(
    repo_root: &Path,
    old_ref: &str,
    new_ref: Option<&str>,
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
    let empty_tree = empty_tree_sha(repo.object_format());
    let old_tree = if old_ref.is_empty() || old_ref == empty_tree {
        None
    } else {
        tree_for(old_ref)
    };

    let mut opts = GitDiffOptions::new();
    opts.ignore_submodules(true);
    if let Some(filter) = file_filter {
        if filter.is_empty() {
            return Some((0, 0));
        }
        opts.disable_pathspec_match(true);
        for path in filter {
            opts.pathspec(path);
        }
    }

    match new_ref {
        Some(to) => {
            let new_tree = tree_for(to)?;
            let diff = repo
                .diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), Some(&mut opts))
                .ok()?;
            let stats = diff.stats().ok()?;
            Some((stats.insertions(), stats.deletions()))
        }
        None => compute_workdir_diff_stats(&repo, old_tree.as_ref(), &mut opts),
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
    opts.include_untracked(true).recurse_untracked_dirs(true);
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
    fn get_changed_files(&self, reference: &str) -> Result<Vec<String>, VcsError> {
        Ok(self
            .get_changed_files_with_status(reference)?
            .into_iter()
            .map(|(path, _)| path)
            .collect())
    }

    fn get_changed_files_with_status(
        &self,
        reference: &str,
    ) -> Result<Vec<(String, FileStatus)>, VcsError> {
        let reference = reference.trim();

        if let Some((from, to)) = reference
            .split_once("...")
            .or_else(|| reference.split_once(".."))
        {
            return self.get_range_changed_files_with_status(from, to);
        }

        let commit = self.resolve_commit(reference)?;
        let tree = commit
            .tree()
            .map_err(|e| VcsError::Other(format!("failed to get commit tree: {e}")))?;
        let parent_tree = if commit.parent_count() > 0 {
            commit.parent(0).ok().and_then(|p| p.tree().ok())
        } else {
            None
        };

        self.diff_tree_deltas(parent_tree.as_ref(), Some(&tree))
    }

    fn get_file_content_at_ref(&self, reference: &str, path: &Path) -> Result<String, VcsError> {
        let tree = self.resolve_tree(reference)?;
        let entry = tree
            .get_path(path)
            .map_err(|_| VcsError::FileNotFound(path.display().to_string()))?;
        let blob = self
            .repo
            .find_blob(entry.id())
            .map_err(|_| VcsError::FileNotFound(path.display().to_string()))?;

        Ok(String::from_utf8_lossy(blob.content()).into_owned())
    }

    fn get_files_content_at_ref(&self, reference: &str, paths: &[&Path]) -> Vec<Option<String>> {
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

    fn resolve_ref(&self, reference: &str) -> Result<String, VcsError> {
        Ok(self.resolve_commit(reference)?.id().to_string())
    }

    fn get_working_tree_changed_files(&self) -> Result<Vec<String>, VcsError> {
        Ok(self
            .get_working_tree_changed_files_with_status()?
            .into_iter()
            .map(|(path, _)| path)
            .collect())
    }

    fn get_working_tree_changed_files_with_status(
        &self,
    ) -> Result<Vec<(String, FileStatus)>, VcsError> {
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
            .include_ignored(false);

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

        Ok(files.into_iter().collect())
    }

    fn get_merge_base(&self, ref1: &str, ref2: &str) -> Result<String, VcsError> {
        let oid1 = self.resolve_commit(ref1)?.id();
        let oid2 = self.resolve_commit(ref2)?.id();

        let merge_base = self
            .repo
            .merge_base(oid1, oid2)
            .map_err(|e| VcsError::Other(format!("failed to find merge base: {e}")))?;

        Ok(merge_base.to_string())
    }

    fn working_copy_parent_ref(&self) -> &'static str {
        "HEAD"
    }

    fn get_range_changed_files(&self, from: &str, to: &str) -> Result<Vec<String>, VcsError> {
        Ok(self
            .get_range_changed_files_with_status(from, to)?
            .into_iter()
            .map(|(path, _)| path)
            .collect())
    }

    fn get_range_changed_files_with_status(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, FileStatus)>, VcsError> {
        let from_tree = self.resolve_tree(from)?;
        let to_tree = self.resolve_tree(to)?;
        self.diff_tree_deltas(Some(&from_tree), Some(&to_tree))
    }

    fn get_parent_ref_or_empty(&self, reference: &str) -> Result<String, VcsError> {
        let commit = self.resolve_commit(reference)?;
        if commit.parent_count() > 0 {
            Ok(format!("{}^", reference.trim()))
        } else {
            Ok(empty_tree_sha(self.repo.object_format()).to_string())
        }
    }

    fn get_commits_in_range(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Vec<StackedCommitInfo>, VcsError> {
        let from_oid = self.resolve_commit(from)?.id();
        let to_oid = self.resolve_commit(to)?.id();

        let mut revwalk = self
            .repo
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
            let commit = self
                .repo
                .find_commit(oid)
                .map_err(|e| VcsError::Other(format!("failed to find commit: {e}")))?;

            let commit_id = oid.to_string();
            let short_id = commit_id[..7.min(commit_id.len())].to_string();
            let summary = commit.summary().ok().flatten().unwrap_or("").to_string();

            if self
                .get_changed_files(&commit_id)
                .is_ok_and(|files| !files.is_empty())
            {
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

    fn name(&self) -> &'static str {
        "git"
    }

    fn working_tree_root(&self) -> &Path {
        &self.working_tree_root
    }

    fn repository_common_dir(&self) -> &Path {
        &self.common_dir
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
            let Ok(Some(name)) = branch.name() else {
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
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn test_basic_commit_and_content_queries() {
        let dir = init_repo();
        let backend = GitBackend::new(dir.path()).expect("open repo");

        assert!(backend
            .get_changed_files("HEAD")
            .unwrap()
            .contains(&"README.md".to_string()));
        assert!(backend.get_current_branch().unwrap().is_some());
        assert_eq!(
            backend
                .get_file_content_at_ref("HEAD", Path::new("README.md"))
                .unwrap(),
            "hello\n"
        );
        assert!(matches!(
            backend.get_file_content_at_ref("HEAD", Path::new("missing.txt")),
            Err(VcsError::FileNotFound(_))
        ));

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
        assert!(backend.get_working_tree_changed_files().unwrap().is_empty());

        fs::write(dir.path().join("README.md"), "modified\n").unwrap();
        fs::write(dir.path().join("new.txt"), "new file\n").unwrap();

        let files = backend.get_working_tree_changed_files().unwrap();
        assert!(files.contains(&"README.md".to_string()));
        assert!(files.contains(&"new.txt".to_string()));

        fs::write(dir.path().join("README.md"), "hello\n").unwrap();
        fs::remove_file(dir.path().join("new.txt")).unwrap();
        assert!(backend.get_working_tree_changed_files().unwrap().is_empty());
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
            .get_working_tree_changed_files_with_status()
            .unwrap();
        files.sort_by(|a, b| a.0.cmp(&b.0));

        assert_eq!(
            files,
            vec![
                ("deleted_rewritten.txt".to_string(), FileStatus::Modified),
                ("still_diff.txt".to_string(), FileStatus::Modified),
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
    fn test_parent_ref_or_empty_for_root_and_child_commits() {
        let dir = init_repo();
        let backend = GitBackend::new(dir.path()).unwrap();

        assert_eq!(
            backend.get_parent_ref_or_empty("HEAD").unwrap(),
            GIT_EMPTY_TREE_SHA1
        );

        fs::write(dir.path().join("README.md"), "second\n").unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "second"]);

        assert_eq!(backend.get_parent_ref_or_empty("HEAD").unwrap(), "HEAD^");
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
            compute_git_diff_stats(p, GIT_EMPTY_TREE_SHA1, Some("HEAD"), None),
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

        assert_eq!(compute_git_diff_stats(p, "HEAD", None, None), Some((8, 3)));
        assert_eq!(
            compute_git_diff_stats(
                p,
                "HEAD",
                None,
                Some(&["modified.rs".to_string(), "nested/untracked.rs".to_string()])
            ),
            Some((4, 1))
        );
        assert_eq!(
            compute_git_diff_stats(p, "HEAD", None, Some(&[])),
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
            assert!(compute_git_diff_stats(p, "HEAD", None, None).is_some());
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
        assert_eq!(
            backend.get_parent_ref_or_empty("HEAD").unwrap(),
            GIT_EMPTY_TREE_SHA256
        );
        assert_eq!(
            compute_git_diff_stats(p, GIT_EMPTY_TREE_SHA256, Some("HEAD"), None),
            Some((2, 0))
        );
        assert_eq!(
            backend
                .get_file_content_at_ref("HEAD", Path::new("sub/lib.rs"))
                .unwrap(),
            "line 1\nline 2\n"
        );

        fs::write(p.join("sub/lib.rs"), "line 1\nline 2 updated\nline 3\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "second sha256"]);

        assert_eq!(backend.get_parent_ref_or_empty("HEAD").unwrap(), "HEAD^");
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
            .get_working_tree_changed_files_with_status()
            .unwrap();
        wt_files.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            wt_files,
            vec![
                ("sub/lib.rs".to_string(), FileStatus::Modified),
                ("untracked.txt".to_string(), FileStatus::Added),
            ]
        );
        assert_eq!(compute_git_diff_stats(p, "HEAD", None, None), Some((2, 0)));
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
        init_opts.initial_head("main");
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
}
