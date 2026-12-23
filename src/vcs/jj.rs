//! Jujutsu (jj) backend implementation using jj-lib.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::{AsyncReadExt, StreamExt};
use jiff::ZonedDateTime;
use jj_lib::backend::{CommitId, MergedTreeValue, TreeValue};
use jj_lib::commit::Commit;
use jj_lib::config::StackedConfig;
use jj_lib::conflict_labels::ConflictLabels;
use jj_lib::conflicts::{
    materialize_merge_result_to_bytes, try_materialize_file_conflict_value, ConflictMarkerStyle,
    ConflictMaterializeOptions,
};
use jj_lib::default_backend_factories::{
    default_backend_factories, default_working_copy_factories,
};
use jj_lib::files::{FileMergeHunkLevel, MergeOptions};
use jj_lib::fileset::FilesetAliasesMap;
use jj_lib::matchers::EverythingMatcher;
use jj_lib::merge::SameChange;
use jj_lib::merged_tree::MergedTree;
use jj_lib::object_id::ObjectId;
use jj_lib::repo::{ReadonlyRepo, Repo};
use jj_lib::repo_path::{RepoPath, RepoPathBuf};
use jj_lib::revset::{
    RevsetAliasesMap, RevsetDiagnostics, RevsetExtensions, RevsetParseContext,
    RevsetWorkspaceContext, SymbolResolver, SymbolResolverExtension,
};
use jj_lib::settings::UserSettings;
use jj_lib::ui_path::RepoPathUiConverter;
use jj_lib::workspace::{DefaultWorkspaceLoaderFactory, Workspace, WorkspaceLoaderFactory};
use pollster::FutureExt;

use super::backend::{
    BranchRef, ChangedFile, FileStatus, StackedCommitInfo, TreeRef, VcsBackend, VcsError, WatchSpec,
};
use super::VcsKind;

fn detect_git_syntax(ref_str: &str) -> Option<String> {
    let s = ref_str.trim();

    if s == "HEAD" {
        return Some("@-".to_string());
    }

    if let Some(rest) = s.strip_prefix("HEAD~").or_else(|| s.strip_prefix("HEAD^")) {
        if let Ok(n) = rest.parse::<usize>() {
            return Some(format!("@{}", "-".repeat(n + 1)));
        }
    }

    if s == "HEAD~" || s == "HEAD^" {
        return Some("@--".to_string());
    }

    None
}

fn format_ref_error(ref_str: &str, base_error: &str) -> VcsError {
    if let Some(suggestion) = detect_git_syntax(ref_str) {
        VcsError::Other(format!(
            "'{ref_str}' is git syntax, use '{suggestion}' instead"
        ))
    } else {
        VcsError::InvalidRef(base_error.to_string())
    }
}

fn truncate_hash(hash: &str, max_len: usize) -> &str {
    if hash.is_empty() {
        return hash;
    }
    &hash[..max_len.min(hash.len())]
}

/// Jujutsu backend using jj-lib for native repo access.
pub struct JjBackend {
    workspace: Workspace,
    repo: RefCell<Arc<ReadonlyRepo>>,
    settings: UserSettings,
    workspace_path: PathBuf,
}

impl JjBackend {
    pub fn new(workspace_path: &Path) -> Result<Self, VcsError> {
        let config = StackedConfig::with_defaults();
        let settings = UserSettings::from_config_and_home_dir(config, dirs::home_dir())
            .map_err(|e| VcsError::Other(format!("failed to create settings: {e}")))?;

        let loader = DefaultWorkspaceLoaderFactory
            .create(workspace_path)
            .map_err(|e| VcsError::Other(format!("failed to load workspace: {e}")))?;
        let workspace = loader
            .load(
                &settings,
                &default_backend_factories(),
                &default_working_copy_factories(),
            )
            .map_err(|e| VcsError::Other(format!("failed to load workspace: {e}")))?;

        let repo = workspace
            .load_at_head()
            .block_on()
            .map_err(|e| VcsError::Other(format!("failed to load repo: {e}")))?;

        Ok(Self {
            workspace,
            repo: RefCell::new(repo),
            settings,
            workspace_path: workspace_path.to_path_buf(),
        })
    }

    fn current_repo(&self) -> Arc<ReadonlyRepo> {
        Arc::clone(&self.repo.borrow())
    }

    fn with_revset_context<T, F>(&self, f: F) -> Result<T, VcsError>
    where
        F: FnOnce(&RevsetParseContext) -> Result<T, VcsError>,
    {
        let path_converter = RepoPathUiConverter::Fs {
            cwd: self.workspace_path.clone(),
            base: self.workspace_path.clone(),
        };
        let workspace_ctx = RevsetWorkspaceContext {
            path_converter: &path_converter,
            workspace_name: self.workspace.workspace_name(),
        };

        let context = RevsetParseContext {
            aliases_map: &RevsetAliasesMap::default(),
            local_variables: HashMap::new(),
            user_email: self.settings.user_email(),
            current_time: ZonedDateTime::now(),
            default_ignored_remote: None,
            fileset_aliases_map: &FilesetAliasesMap::default(),
            extensions: &RevsetExtensions::default(),
            workspace: Some(workspace_ctx),
        };

        f(&context)
    }

    fn open_git_repo(&self) -> Option<git2::Repository> {
        let repo = self.current_repo();
        if let Some(git_backend) = repo
            .store()
            .backend_impl::<jj_lib::git_backend::GitBackend>()
        {
            if let Ok(git_repo) = git2::Repository::open(git_backend.git_repo_path()) {
                return Some(git_repo);
            }
        }
        let store_dir = self.workspace.repo_path().join("store");
        if let Ok(target) = std::fs::read_to_string(store_dir.join("git_target")) {
            let target = target.trim();
            if !target.is_empty() {
                if let Ok(git_repo) = git2::Repository::open(store_dir.join(target)) {
                    return Some(git_repo);
                }
            }
        }
        git2::Repository::open(self.working_tree_root())
            .ok()
            .or_else(|| git2::Repository::open(store_dir.join("git")).ok())
    }

    fn resolve_single_commit(&self, revset_str: &str) -> Result<Commit, VcsError> {
        let repo = self.current_repo();
        let repo_ref = repo.as_ref();

        let revset_result = self.with_revset_context(|context| {
            let mut diagnostics = RevsetDiagnostics::new();
            let expression = jj_lib::revset::parse(&mut diagnostics, revset_str, context)
                .map_err(|e| format_ref_error(revset_str, &format!("parse error: {e}")))?;

            let symbol_resolver =
                SymbolResolver::new(repo_ref, &([] as [&Box<dyn SymbolResolverExtension>; 0]));

            let resolved = expression
                .resolve_user_expression(repo_ref, &symbol_resolver)
                .block_on()
                .map_err(|e| format_ref_error(revset_str, &format!("resolution error: {e}")))?;

            let revset = resolved
                .evaluate()
                .map_err(|e| VcsError::Other(format!("evaluation error: {e}")))?;

            let commit_id = async { revset.stream().next().await }
                .block_on()
                .ok_or_else(|| {
                    format_ref_error(revset_str, &format!("revision '{revset_str}' not found"))
                })?
                .map_err(|e| VcsError::Other(format!("iterator error: {e}")))?;

            repo_ref
                .store()
                .get_commit(&commit_id)
                .map_err(|e| VcsError::Other(format!("failed to load commit: {e}")))
        });

        if revset_result.is_ok() {
            return revset_result;
        }
        if let Some(commit_id) = CommitId::try_from_hex(revset_str.trim()) {
            if let Ok(commit) = repo_ref.store().get_commit(&commit_id) {
                return Ok(commit);
            }
        }
        revset_result
    }

    fn resolve_merged_tree(&self, tree_ref: &TreeRef) -> Result<MergedTree, VcsError> {
        match tree_ref {
            TreeRef::Empty => Ok(self.current_repo().store().empty_merged_tree()),
            TreeRef::Commit(rev) => Ok(self.resolve_single_commit(rev)?.tree()),
            TreeRef::WorkingTree => Ok(self.resolve_single_commit("@")?.tree()),
        }
    }

    fn materialize_conflict(
        repo: &dyn Repo,
        path: &RepoPath,
        value: &MergedTreeValue,
    ) -> Result<Option<String>, VcsError> {
        let labels = ConflictLabels::unlabeled();
        let file_conflict = try_materialize_file_conflict_value(repo.store(), path, value, &labels)
            .block_on()
            .map_err(|e| VcsError::Other(format!("failed to materialize conflict: {e}")))?;

        match file_conflict {
            Some(file) => {
                let options = ConflictMaterializeOptions {
                    marker_style: ConflictMarkerStyle::Git,
                    marker_len: None,
                    merge: MergeOptions {
                        hunk_level: FileMergeHunkLevel::Line,
                        same_change: SameChange::Accept,
                    },
                };

                let content = materialize_merge_result_to_bytes(&file.contents, &labels, &options);
                Ok(Some(String::from_utf8_lossy(&content).into_owned()))
            }
            None => Ok(Some(
                "<<<<<<< Conflict (non-file)\n(complex conflict - file vs non-file)\n>>>>>>>\n"
                    .to_string(),
            )),
        }
    }

    fn read_path_from_tree(repo: &ReadonlyRepo, tree: &MergedTree, path: &Path) -> Option<String> {
        let path_str = path.to_string_lossy().into_owned();
        let repo_path = RepoPathBuf::from_internal_string(path_str).ok()?;
        let value = tree.path_value(&repo_path).block_on().ok()?;

        if let Some(resolved) = value.as_resolved() {
            match resolved {
                Some(TreeValue::File { id, .. }) => {
                    let mut content = Vec::new();
                    let mut reader = repo.store().read_file(&repo_path, id).block_on().ok()?;
                    async { reader.read_to_end(&mut content).await }
                        .block_on()
                        .ok()?;
                    Some(String::from_utf8_lossy(&content).into_owned())
                }
                Some(TreeValue::Symlink(id)) => {
                    repo.store().read_symlink(&repo_path, id).block_on().ok()
                }
                _ => None,
            }
        } else {
            Self::materialize_conflict(repo, &repo_path, &value)
                .ok()
                .flatten()
        }
    }

    fn diff_trees(from_tree: &MergedTree, to_tree: &MergedTree) -> Vec<ChangedFile> {
        let diff_stream = from_tree.diff(to_tree, &EverythingMatcher);
        let entries: Vec<_> = async { diff_stream.collect().await }.block_on();
        entries
            .into_iter()
            .map(|entry| {
                let path = entry.path.as_internal_file_string().to_string();
                let status = match entry.values {
                    Ok(diff) if diff.before.is_absent() && !diff.after.is_absent() => {
                        FileStatus::Added
                    }
                    Ok(diff) if !diff.before.is_absent() && diff.after.is_absent() => {
                        FileStatus::Deleted
                    }
                    _ => FileStatus::Modified,
                };
                ChangedFile { path, status }
            })
            .collect()
    }

    fn parent_tree_of(repo: &ReadonlyRepo, commit: &Commit) -> Result<MergedTree, VcsError> {
        if commit.parent_ids().is_empty() {
            Ok(repo.store().empty_merged_tree())
        } else {
            let parent = repo
                .store()
                .get_commit(&commit.parent_ids()[0])
                .map_err(|e| VcsError::Other(format!("failed to get parent: {e}")))?;
            Ok(parent.tree())
        }
    }

    fn format_range_error(from: &str, to: &str) -> VcsError {
        for r in [from, to] {
            if let Some(suggestion) = detect_git_syntax(r) {
                return VcsError::Other(format!("'{r}' is git syntax, use '{suggestion}' instead"));
            }
        }
        VcsError::InvalidRef(format!("invalid range: {from}..{to}"))
    }
}

impl VcsBackend for JjBackend {
    fn kind(&self) -> VcsKind {
        VcsKind::Jj
    }

    fn working_tree_root(&self) -> &Path {
        self.workspace.workspace_root()
    }

    fn repository_common_dir(&self) -> &Path {
        self.workspace.repo_path()
    }

    fn working_copy_parent_ref(&self) -> &'static str {
        "@-"
    }

    fn working_copy_spec_label(&self) -> &'static str {
        "@-..@"
    }

    fn is_working_copy_ref(&self, reference: &str) -> bool {
        reference.trim() == "@"
    }

    fn refresh(&self) {
        if let Ok(repo) = self.workspace.load_at_head().block_on() {
            *self.repo.borrow_mut() = repo;
        }
    }

    fn resolve_ref(&self, reference: &str) -> Result<String, VcsError> {
        let commit = self.resolve_single_commit(reference.trim())?;
        Ok(commit.id().hex())
    }

    fn get_merge_base(&self, ref1: &str, ref2: &str) -> Result<String, VcsError> {
        let revset_str = format!("latest(heads(::({}) & ::({})))", ref1.trim(), ref2.trim());
        match self.resolve_single_commit(&revset_str) {
            Ok(commit) => Ok(commit.id().hex()),
            Err(err) => self
                .open_git_repo()
                .and_then(|repo| super::git::merge_base_in_git(&repo, ref1, ref2).ok())
                .ok_or(err),
        }
    }

    fn parent_tree_ref(&self, reference: &str) -> Result<TreeRef, VcsError> {
        let commit = self.resolve_single_commit(reference)?;
        match commit.parent_ids().first() {
            Some(parent_id) => Ok(TreeRef::Commit(parent_id.hex())),
            None => Ok(TreeRef::Empty),
        }
    }

    fn changed_files(&self, from: &TreeRef, to: &TreeRef) -> Result<Vec<ChangedFile>, VcsError> {
        let from_tree = self.resolve_merged_tree(from)?;
        let to_tree = self.resolve_merged_tree(to)?;
        Ok(Self::diff_trees(&from_tree, &to_tree))
    }

    fn read_files(&self, at: &TreeRef, paths: &[&Path]) -> Vec<Option<String>> {
        if matches!(at, TreeRef::Empty) {
            return vec![None; paths.len()];
        }
        let Ok(tree) = self.resolve_merged_tree(at) else {
            return vec![None; paths.len()];
        };
        let repo = self.current_repo();
        paths
            .iter()
            .map(|path| Self::read_path_from_tree(repo.as_ref(), &tree, path))
            .collect()
    }

    fn get_current_branch(&self) -> Result<Option<String>, VcsError> {
        let wc_commit = self.resolve_single_commit("@")?;
        let wc_commit_id = wc_commit.id();
        let repo = self.current_repo();

        for (name, target) in repo.view().local_bookmarks() {
            if let Some(commit_id) = target.as_normal() {
                if commit_id == wc_commit_id {
                    return Ok(Some(name.as_str().to_string()));
                }
            }
        }

        Ok(None)
    }

    fn resolve_branch_name(&self, reference: &str) -> Option<String> {
        let reference = reference.trim();
        let repo = self.current_repo();
        if let Some((name, _)) = repo
            .view()
            .local_bookmarks()
            .find(|(name, target)| !target.is_absent() && name.as_str() == reference)
        {
            return Some(name.as_str().to_string());
        }
        for (symbol, remote_ref) in repo.view().all_remote_bookmarks() {
            if remote_ref.target.is_absent() || symbol.remote.as_str() == "git" {
                continue;
            }
            let qualified = format!("{}@{}", symbol.name.as_str(), symbol.remote.as_str());
            if qualified == reference {
                return Some(qualified);
            }
        }
        None
    }

    fn list_branches(&self) -> Result<Vec<BranchRef>, VcsError> {
        let current = self.get_current_branch().ok().flatten();
        let repo = self.current_repo();
        let mut list = Vec::new();
        for (name, target) in repo.view().local_bookmarks() {
            if target.is_absent() {
                continue;
            }
            let name_str = name.as_str().to_string();
            let is_current = current.as_deref() == Some(name_str.as_str());
            list.push(BranchRef {
                name: name_str,
                is_remote: false,
                is_current,
            });
        }
        for (symbol, remote_ref) in repo.view().all_remote_bookmarks() {
            if remote_ref.target.is_absent() || symbol.remote.as_str() == "git" {
                continue;
            }
            list.push(BranchRef {
                name: format!("{}@{}", symbol.name.as_str(), symbol.remote.as_str()),
                is_remote: true,
                is_current: false,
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
        for candidate in ["main@origin", "master@origin", "main", "master"] {
            if self.resolve_single_commit(candidate).is_ok() {
                return Some(candidate.to_string());
            }
        }
        None
    }

    fn working_copy_review_id(&self) -> Option<String> {
        self.resolve_single_commit("@")
            .ok()
            .map(|commit| commit.change_id().hex())
    }

    fn get_commits_in_range(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Vec<StackedCommitInfo>, VcsError> {
        let from = from.trim();
        let to = to.trim();
        let repo = self.current_repo();
        let repo_ref = repo.as_ref();

        let revset_str = format!("({from}::{to}) ~ ({from})");

        let revset_result = self.with_revset_context(|context| {
            let mut diagnostics = RevsetDiagnostics::new();
            let expression = jj_lib::revset::parse(&mut diagnostics, &revset_str, context)
                .map_err(|_| Self::format_range_error(from, to))?;

            let symbol_resolver =
                SymbolResolver::new(repo_ref, &([] as [&Box<dyn SymbolResolverExtension>; 0]));

            let resolved = expression
                .resolve_user_expression(repo_ref, &symbol_resolver)
                .block_on()
                .map_err(|_| Self::format_range_error(from, to))?;

            let revset = resolved
                .evaluate()
                .map_err(|e| VcsError::Other(format!("evaluation error: {e}")))?;

            let mut commits = Vec::new();
            let commit_ids: Vec<_> = async { revset.stream().collect().await }.block_on();
            for commit_id_result in commit_ids {
                let commit_id = commit_id_result
                    .map_err(|e| VcsError::Other(format!("iterator error: {e}")))?;

                let commit = repo_ref
                    .store()
                    .get_commit(&commit_id)
                    .map_err(|e| VcsError::Other(format!("failed to load commit: {e}")))?;

                let parent_tree = Self::parent_tree_of(repo_ref, &commit)?;
                if Self::diff_trees(&parent_tree, &commit.tree()).is_empty() {
                    continue;
                }

                let hex = commit.id().hex();
                commits.push(StackedCommitInfo {
                    short_id: truncate_hash(&hex, 12).to_string(),
                    commit_id: hex,
                    change_id: Some(commit.change_id().hex()),
                    summary: commit
                        .description()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string(),
                });
            }

            commits.reverse();
            Ok(commits)
        });
        match revset_result {
            Ok(commits) => Ok(commits),
            Err(err) => self
                .open_git_repo()
                .and_then(|repo| super::git::commits_in_git_range(&repo, from, to).ok())
                .ok_or(err),
        }
    }

    fn remote_urls(&self) -> Vec<(String, String)> {
        self.open_git_repo()
            .map(|repo| super::git::list_remote_urls(&repo))
            .unwrap_or_default()
    }

    fn git_dir(&self) -> Option<PathBuf> {
        self.open_git_repo().map(|repo| repo.path().to_path_buf())
    }

    fn watch_spec(&self) -> WatchSpec {
        let root = self.working_tree_root().to_path_buf();
        let mut metadata_non_recursive = Vec::new();
        let op_heads = self.workspace.repo_path().join("op_heads").join("heads");
        if op_heads.is_dir() {
            metadata_non_recursive.push(op_heads);
        }
        let is_ignored: Option<crate::vcs::IgnoreMatcher> = if cfg!(target_os = "linux") {
            git2::Repository::open(&root)
                .ok()
                .map(|repo| -> crate::vcs::IgnoreMatcher {
                    Box::new(move |rel: &Path| repo.is_path_ignored(rel).unwrap_or(false))
                })
        } else {
            None
        };
        WatchSpec {
            root,
            ignored_dir_names: vec![".jj", ".git"],
            metadata_non_recursive,
            metadata_recursive: Vec::new(),
            is_ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vcs::test_utils::JjRepoGuard;

    fn at_parent() -> TreeRef {
        TreeRef::Commit("@-".to_string())
    }

    #[test]
    fn test_jj_backend_new_succeeds_on_jj_repo() {
        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        let backend = JjBackend::new(&repo.dir);
        assert!(
            backend.is_ok(),
            "JjBackend::new should succeed on jj repo: {:?}",
            backend.err()
        );
    }

    #[test]
    fn test_jj_backend_new_fails_on_non_jj_dir() {
        let temp = tempfile::TempDir::new().unwrap();
        let result = JjBackend::new(temp.path());
        assert!(result.is_err());
    }

    #[test]
    fn test_read_files_and_refresh_picks_up_new_commits() {
        use std::fs;

        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        let backend = JjBackend::new(&repo.dir).expect("should load backend");
        assert_eq!(
            backend.read_files(
                &TreeRef::WorkingTree,
                &[Path::new("README.md"), Path::new("nonexistent.txt")]
            ),
            vec![Some("hello\n".to_string()), None]
        );

        fs::write(repo.dir.join("file1.txt"), "content of file1\n").expect("write file1");
        fs::write(repo.dir.join("Cargo.lock"), "lockfile\n").expect("write Cargo.lock");
        crate::vcs::test_utils::jj(&repo.dir, &["status"]);

        // `refresh()` reloads ReadonlyRepo without recreating JjBackend.
        backend.refresh();

        let files = backend
            .changed_files(&at_parent(), &TreeRef::WorkingTree)
            .expect("changed files after refresh");
        assert!(files.contains(&ChangedFile {
            path: "file1.txt".to_string(),
            status: FileStatus::Added,
        }));
        assert!(files.contains(&ChangedFile {
            path: "Cargo.lock".to_string(),
            status: FileStatus::Added,
        }));
        assert_eq!(
            backend.read_files(
                &TreeRef::WorkingTree,
                &[Path::new("file1.txt"), Path::new("README.md")]
            ),
            vec![
                Some("content of file1\n".to_string()),
                Some("hello\n".to_string())
            ]
        );
    }

    #[test]
    fn test_get_current_branch_returns_none_without_bookmark() {
        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        let backend = JjBackend::new(&repo.dir).expect("should load backend");
        assert_eq!(backend.get_current_branch().unwrap(), None);
    }

    #[test]
    fn test_resolve_ref_variants() {
        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        let backend = JjBackend::new(&repo.dir).expect("should load backend");
        let sha = backend.resolve_ref("@").expect("resolve @");
        assert_eq!(sha.len(), 40);
        assert!(sha.chars().all(|c| c.is_ascii_hexdigit()));

        let parent_sha = backend.resolve_ref("@-").expect("resolve @-");
        assert_eq!(parent_sha.len(), 40);

        let prefix = &sha[..8];
        assert_eq!(backend.resolve_ref(prefix).expect("prefix"), sha);
        assert!(backend.resolve_ref("nonexistent_ref_xyz").is_err());
    }

    #[test]
    fn test_working_tree_changed_files_empty_after_commit() {
        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        let backend = JjBackend::new(&repo.dir).expect("should load backend");
        let initial = backend
            .changed_files(&at_parent(), &TreeRef::WorkingTree)
            .expect("initial");
        assert!(initial.iter().any(|f| f.path == "README.md"));

        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "initial"]);
        crate::vcs::test_utils::jj(&repo.dir, &["new"]);
        backend.refresh();

        let files = backend
            .changed_files(&at_parent(), &TreeRef::WorkingTree)
            .expect("after new");
        assert!(files.is_empty());
    }

    #[test]
    fn test_get_merge_base_returns_ancestor() {
        use std::fs;

        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "base"]);
        crate::vcs::test_utils::jj(&repo.dir, &["new"]);

        fs::write(repo.dir.join("branch.txt"), "branch\n").expect("write branch file");
        crate::vcs::test_utils::jj(&repo.dir, &["status"]);
        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "branch commit"]);
        crate::vcs::test_utils::jj(&repo.dir, &["bookmark", "create", "feature"]);

        crate::vcs::test_utils::jj(&repo.dir, &["new", "@--"]);
        fs::write(repo.dir.join("main.txt"), "main\n").expect("write main file");
        crate::vcs::test_utils::jj(&repo.dir, &["status"]);
        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "main commit"]);

        let backend = JjBackend::new(&repo.dir).expect("should load backend");
        let merge_base = backend
            .get_merge_base("@", "feature")
            .expect("should find merge base");
        assert_eq!(merge_base.len(), 40);
        assert!(backend.get_merge_base("@", "nonexistent_ref_xyz").is_err());
    }

    #[test]
    fn test_parent_tree_ref_for_commit_and_root() {
        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        let backend = JjBackend::new(&repo.dir).expect("should load backend");
        let root_id = backend.resolve_ref("@-").expect("root id");
        assert_eq!(
            backend.parent_tree_ref("@").expect("parent of @"),
            TreeRef::Commit(root_id)
        );
        assert_eq!(
            backend.parent_tree_ref("root()").expect("parent of root()"),
            TreeRef::Empty
        );
    }

    #[test]
    fn test_get_commits_in_range_and_stacked_diff() {
        use crate::diff::load_single_commit_diffs;
        use std::fs;

        let Some(repo) = JjRepoGuard::new() else {
            eprintln!("Skipping test: jj not available");
            return;
        };

        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "commit A"]);
        crate::vcs::test_utils::jj(&repo.dir, &["new"]);

        fs::write(repo.dir.join("b.txt"), "commit B content\n").expect("write b");
        crate::vcs::test_utils::jj(&repo.dir, &["status"]);
        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "commit B"]);
        crate::vcs::test_utils::jj(&repo.dir, &["new"]);

        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "empty commit"]);
        crate::vcs::test_utils::jj(&repo.dir, &["new"]);

        fs::write(repo.dir.join("c.txt"), "commit C content\n").expect("write c");
        crate::vcs::test_utils::jj(&repo.dir, &["status"]);
        crate::vcs::test_utils::jj(&repo.dir, &["describe", "-m", "commit C"]);

        let backend = JjBackend::new(&repo.dir).expect("should load backend");
        assert!(backend.get_commits_in_range("@", "@").unwrap().is_empty());

        let commits = backend
            .get_commits_in_range("@---", "@")
            .expect("should get commits");
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].summary, "commit B");
        assert_eq!(commits[1].summary, "commit C");
        assert_eq!(commits[0].commit_id.len(), 40);
        assert_eq!(commits[0].short_id.len(), 12);
        assert!(commits[0].change_id.is_some());

        let diffs_b = load_single_commit_diffs(&commits[0].commit_id, None, &backend);
        assert_eq!(diffs_b.len(), 1);
        assert_eq!(diffs_b[0].filename, "b.txt");
        assert_eq!(diffs_b[0].status, FileStatus::Added);
        assert_eq!(diffs_b[0].new_content, "commit B content\n");

        let diffs_c = load_single_commit_diffs(&commits[1].commit_id, None, &backend);
        assert_eq!(diffs_c.len(), 1);
        assert_eq!(diffs_c[0].filename, "c.txt");
        assert_eq!(diffs_c[0].new_content, "commit C content\n");
    }

    fn init_jj_lib_workspace() -> (tempfile::TempDir, Arc<ReadonlyRepo>) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let config = StackedConfig::with_defaults();
        let settings =
            UserSettings::from_config_and_home_dir(config, dirs::home_dir()).expect("jj settings");
        let (_workspace, repo) = Workspace::init_simple(
            &settings,
            dir.path(),
            jj_lib::ref_name::WorkspaceName::DEFAULT,
        )
        .block_on()
        .expect("init jj workspace");
        (dir, repo)
    }

    fn sig_at(millis: i64) -> jj_lib::backend::Signature {
        jj_lib::backend::Signature {
            name: "Test User".to_string(),
            email: "test@example.com".to_string(),
            timestamp: jj_lib::backend::Timestamp {
                timestamp: jj_lib::backend::MillisSinceEpoch(millis),
                tz_offset: 0,
            },
        }
    }

    #[test]
    fn test_get_merge_base_criss_cross_is_deterministic() {
        let (dir, repo) = init_jj_lib_workspace();
        let empty_tree = repo.store().empty_merged_tree();
        let root_id = repo.store().root_commit_id().clone();

        let mut tx = repo.start_transaction();
        let base = tx
            .repo_mut()
            .new_commit(vec![root_id], empty_tree.clone())
            .set_description("base")
            .set_author(sig_at(1_000))
            .set_committer(sig_at(1_000))
            .write()
            .block_on()
            .expect("write base");
        let side_a = tx
            .repo_mut()
            .new_commit(vec![base.id().clone()], empty_tree.clone())
            .set_description("side a")
            .set_author(sig_at(3_000))
            .set_committer(sig_at(3_000))
            .write()
            .block_on()
            .expect("write side a");
        let side_b = tx
            .repo_mut()
            .new_commit(vec![base.id().clone()], empty_tree.clone())
            .set_description("side b")
            .set_author(sig_at(2_000))
            .set_committer(sig_at(2_000))
            .write()
            .block_on()
            .expect("write side b");
        let m1 = tx
            .repo_mut()
            .new_commit(
                vec![side_a.id().clone(), side_b.id().clone()],
                empty_tree.clone(),
            )
            .set_description("merge 1")
            .set_author(sig_at(4_000))
            .set_committer(sig_at(4_000))
            .write()
            .block_on()
            .expect("write m1");
        let m2 = tx
            .repo_mut()
            .new_commit(vec![side_b.id().clone(), side_a.id().clone()], empty_tree)
            .set_description("merge 2")
            .set_author(sig_at(5_000))
            .set_committer(sig_at(5_000))
            .write()
            .block_on()
            .expect("write m2");
        tx.commit("criss-cross").block_on().expect("commit tx");

        let backend = JjBackend::new(dir.path()).expect("should load backend");
        let m1_hex = m1.id().hex();
        let m2_hex = m2.id().hex();
        let side_a_hex = side_a.id().hex();

        assert_eq!(
            backend.get_merge_base(&m1_hex, &m2_hex).unwrap(),
            side_a_hex
        );
        assert_eq!(
            backend.get_merge_base(&m2_hex, &m1_hex).unwrap(),
            side_a_hex
        );
        assert!(backend
            .get_merge_base(&m1_hex, "nonexistent_ref_xyz")
            .is_err());
    }

    #[test]
    fn test_read_files_reads_symlink_target() {
        use jj_lib::merged_tree_builder::MergedTreeBuilder;

        let (dir, repo) = init_jj_lib_workspace();
        let root_id = repo.store().root_commit_id().clone();
        let link_path = RepoPathBuf::from_internal_string("readme_link".to_string()).unwrap();
        let symlink_id = repo
            .store()
            .write_symlink(&link_path, "README.md")
            .block_on()
            .expect("write symlink");

        let mut tree_builder = MergedTreeBuilder::new(repo.store().empty_merged_tree());
        tree_builder.set_or_remove(link_path, Some(TreeValue::Symlink(symlink_id)));
        let tree = tree_builder.write_tree().block_on().expect("write tree");

        let mut tx = repo.start_transaction();
        let commit = tx
            .repo_mut()
            .new_commit(vec![root_id], tree)
            .set_description("add symlink")
            .write()
            .block_on()
            .expect("write commit");
        tx.commit("add symlink").block_on().expect("commit tx");

        let backend = JjBackend::new(dir.path()).expect("should load backend");
        assert_eq!(
            backend.read_files(
                &TreeRef::Commit(commit.id().hex()),
                &[Path::new("readme_link")]
            ),
            vec![Some("README.md".to_string())]
        );
    }

    #[test]
    fn test_detect_git_syntax() {
        assert_eq!(detect_git_syntax("HEAD").unwrap(), "@-");
        assert_eq!(detect_git_syntax("HEAD~2").unwrap(), "@---");
        assert_eq!(detect_git_syntax("HEAD^3").unwrap(), "@----");
        assert_eq!(detect_git_syntax("HEAD~").unwrap(), "@--");
        assert!(detect_git_syntax("@").is_none());
        assert!(detect_git_syntax("main").is_none());
        assert!(detect_git_syntax("abc123").is_none());
    }
}
