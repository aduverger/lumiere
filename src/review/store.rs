//! Unified per-(repository, review-target) persistence in
//! `$XDG_STATE_HOME/lumiere/<repo-hash>/reviews/<target-hash>.json`,
//! protected by advisory file locking and atomic rename.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::thread::Thread;
use crate::diff::{DiffOptions, HunkFingerprint, PrInfo};
use crate::vcs::{CommitReference, VcsBackend};

const SCHEMA_VERSION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    Branch {
        name: String,
    },
    Pr {
        owner: String,
        repo: String,
        number: u64,
    },
    Commit {
        sha: String,
    },
    Detached,
}

impl ReviewTarget {
    pub fn branch(name: impl Into<String>) -> Self {
        Self::Branch { name: name.into() }
    }

    pub fn key(&self) -> String {
        match self {
            Self::Branch { name } => format!("branch:{name}"),
            Self::Pr {
                owner,
                repo,
                number,
            } => format!("pr:{owner}/{repo}#{number}"),
            Self::Commit { sha } => format!("commit:{sha}"),
            Self::Detached => "detached".to_string(),
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            Self::Commit { sha } => format!("commit:{}", &sha[..sha.len().min(12)]),
            _ => self.key(),
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let query = query.trim();
        if query.is_empty() {
            return false;
        }
        if self.key() == query || self.display_label() == query {
            return true;
        }
        match self {
            Self::Branch { name } => name == query,
            Self::Pr { number, .. } => {
                query == format!("#{number}") || query == format!("pr:{number}")
            }
            Self::Commit { sha } => {
                let prefix = query.strip_prefix("commit:").unwrap_or(query);
                prefix.len() >= 4 && sha.starts_with(prefix)
            }
            Self::Detached => false,
        }
    }
}

pub fn current_review_target(backend: &dyn VcsBackend) -> ReviewTarget {
    if let Ok(Some(name)) = backend.get_current_branch() {
        ReviewTarget::Branch { name }
    } else if let Some(sha) = backend.working_copy_review_id() {
        ReviewTarget::Commit { sha }
    } else {
        ReviewTarget::Detached
    }
}

pub fn resolve_review_target(
    options: Option<&DiffOptions>,
    pr_info: Option<&PrInfo>,
    backend: &dyn VcsBackend,
) -> ReviewTarget {
    if let Some(pr) = pr_info {
        return ReviewTarget::Pr {
            owner: pr.repo_owner.clone(),
            repo: pr.repo_name.clone(),
            number: pr.number,
        };
    }

    if let Some(reference) = options.and_then(|o| o.reference.as_ref()) {
        let target_ref = match reference {
            CommitReference::Range { to, .. }
            | CommitReference::TripleDots { to, .. }
            | CommitReference::Single(to) => Some(to.trim()),
            CommitReference::RangeToWorkingTree { .. }
            | CommitReference::MergeBaseToWorkingTree { .. } => None,
        };
        if let Some(target_ref) = target_ref {
            if target_ref == "HEAD" || target_ref == "@" {
                return current_review_target(backend);
            }
            if let Some(name) = backend.resolve_branch_name(target_ref) {
                return ReviewTarget::Branch { name };
            }
            if let Ok(sha) = backend.resolve_ref(target_ref) {
                return ReviewTarget::Commit { sha };
            }
        }
    }

    current_review_target(backend)
}

pub fn diff_fingerprint(old_content: &str, new_content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update((old_content.len() as u64).to_le_bytes());
    hasher.update(old_content.as_bytes());
    hasher.update((new_content.len() as u64).to_le_bytes());
    hasher.update(new_content.as_bytes());
    hasher.finalize()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedFileState {
    pub fingerprint: String,
    #[serde(default)]
    pub viewed: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub hunks: BTreeSet<HunkFingerprint>,
}

impl ViewedFileState {
    pub fn is_empty(&self) -> bool {
        !self.viewed && self.hunks.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedState {
    #[serde(default)]
    pub files: BTreeMap<String, ViewedFileState>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commits: BTreeMap<String, BTreeMap<String, ViewedFileState>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewedScope<'a> {
    Files,
    Commit(&'a str),
}

impl ViewedState {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.commits.is_empty()
    }

    pub fn viewed_file_count(&self) -> usize {
        let top = self.files.values().filter(|entry| entry.viewed).count();
        let stacked: usize = self
            .commits
            .values()
            .flat_map(|files| files.values())
            .filter(|entry| entry.viewed)
            .count();
        top + stacked
    }

    pub fn entries(&self, scope: ViewedScope<'_>) -> Option<&BTreeMap<String, ViewedFileState>> {
        match scope {
            ViewedScope::Files => Some(&self.files),
            ViewedScope::Commit(commit_id) => self.commits.get(commit_id),
        }
    }

    pub fn set_file_state(
        &mut self,
        scope: ViewedScope<'_>,
        filename: String,
        entry: ViewedFileState,
    ) {
        if entry.is_empty() {
            self.remove_files(scope, [filename]);
            return;
        }
        match scope {
            ViewedScope::Files => {
                self.files.insert(filename, entry);
            }
            ViewedScope::Commit(commit_id) => {
                self.commits
                    .entry(commit_id.to_string())
                    .or_default()
                    .insert(filename, entry);
            }
        }
    }

    pub fn unmark_files_viewed<I, S>(&mut self, scope: ViewedScope<'_>, filenames: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let unmark_in = |entries: &mut BTreeMap<String, ViewedFileState>, name: &str| {
            let remove = if let Some(entry) = entries.get_mut(name) {
                entry.viewed = false;
                entry.is_empty()
            } else {
                false
            };
            if remove {
                entries.remove(name);
            }
        };

        match scope {
            ViewedScope::Files => {
                for name in filenames {
                    unmark_in(&mut self.files, name.as_ref());
                }
            }
            ViewedScope::Commit(commit_id) => {
                if let Some(entries) = self.commits.get_mut(commit_id) {
                    for name in filenames {
                        unmark_in(entries, name.as_ref());
                    }
                    if entries.is_empty() {
                        self.commits.remove(commit_id);
                    }
                }
            }
        }
    }

    pub fn remove_files<I, S>(&mut self, scope: ViewedScope<'_>, filenames: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        match scope {
            ViewedScope::Files => {
                for name in filenames {
                    self.files.remove(name.as_ref());
                }
            }
            ViewedScope::Commit(commit_id) => {
                if let Some(entries) = self.commits.get_mut(commit_id) {
                    for name in filenames {
                        entries.remove(name.as_ref());
                    }
                    if entries.is_empty() {
                        self.commits.remove(commit_id);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub version: u64,
    pub repository: String,
    pub target: ReviewTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_head: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub threads: Vec<Thread>,
    #[serde(default)]
    pub viewed: ViewedState,
}

impl Review {
    fn empty(repository: String, target: ReviewTarget) -> Self {
        Self {
            version: SCHEMA_VERSION,
            repository,
            target,
            last_seen_head: None,
            updated_at: 0,
            threads: Vec::new(),
            viewed: ViewedState::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.threads.is_empty() && self.viewed.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreStamp(SystemTime, u64);

#[derive(Clone, Debug)]
pub struct ReviewStore {
    reviews_dir: PathBuf,
    repository_common_dir: PathBuf,
    target: ReviewTarget,
    target_hash: String,
}

impl ReviewStore {
    pub fn for_repository(common_dir: &Path, target: ReviewTarget) -> Result<Self, String> {
        let state_dir = default_state_dir()
            .ok_or_else(|| "no state directory is available on this system".to_string())?;
        Ok(Self::in_state_dir(&state_dir, common_dir, target))
    }

    pub fn in_state_dir(state_dir: &Path, common_dir: &Path, target: ReviewTarget) -> Self {
        let (repo_dir, canonical_common_dir) = repository_state_directory(state_dir, common_dir);
        let target_hash = short_hash(target.key().as_bytes());
        Self {
            reviews_dir: repo_dir.join("reviews"),
            repository_common_dir: canonical_common_dir,
            target,
            target_hash,
        }
    }

    pub fn target(&self) -> &ReviewTarget {
        &self.target
    }

    fn file_path(&self) -> PathBuf {
        self.reviews_dir.join(format!("{}.json", self.target_hash))
    }

    fn lock_path(&self) -> PathBuf {
        self.reviews_dir.join(format!("{}.lock", self.target_hash))
    }

    pub fn stamp(&self) -> Option<StoreStamp> {
        let metadata = fs::metadata(self.file_path()).ok()?;
        Some(StoreStamp(metadata.modified().ok()?, metadata.len()))
    }

    pub fn load(&self) -> Result<Review, String> {
        let Some(review) = read_versioned_json::<Review>(&self.file_path(), SCHEMA_VERSION)? else {
            return Ok(Review::empty(
                self.repository_common_dir.to_string_lossy().into_owned(),
                self.target.clone(),
            ));
        };
        Ok(review)
    }

    pub fn update<T>(
        &self,
        last_seen_head: Option<&str>,
        change: impl FnOnce(&mut Review) -> T,
    ) -> Result<(Review, T), String> {
        let _lock = acquire_store_lock(&self.reviews_dir, &self.lock_path())?;

        let stored = self.load()?;
        let mut review = stored.clone();
        let outcome = change(&mut review);
        let content_changed = review.threads != stored.threads || review.viewed != stored.viewed;
        if content_changed {
            if review.is_empty() {
                match fs::remove_file(self.file_path()) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(format!(
                            "cannot remove {}: {error}",
                            self.file_path().display()
                        ));
                    }
                }
            } else {
                review.version = SCHEMA_VERSION;
                review.repository = self.repository_common_dir.to_string_lossy().into_owned();
                review.target = self.target.clone();
                if let Some(head) = last_seen_head {
                    review.last_seen_head = Some(head.to_string());
                }
                review.updated_at = now_seconds();
                write_json_atomically(
                    &self.reviews_dir,
                    &format!("{}.json", self.target_hash),
                    &review,
                )?;
            }
        }
        Ok((review, outcome))
    }

    pub fn clear(&self) -> Result<bool, String> {
        let existed = match fs::remove_file(self.file_path()) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                return Err(format!(
                    "cannot remove {}: {error}",
                    self.file_path().display()
                ));
            }
        };
        let _ = fs::remove_file(self.lock_path());
        Ok(existed)
    }

    pub fn list_for_repository(common_dir: &Path) -> Result<Vec<Review>, String> {
        let state_dir = default_state_dir()
            .ok_or_else(|| "no state directory is available on this system".to_string())?;
        Self::list_in_state_dir(&state_dir, common_dir)
    }

    pub fn list_in_state_dir(state_dir: &Path, common_dir: &Path) -> Result<Vec<Review>, String> {
        let (repo_dir, _) = repository_state_directory(state_dir, common_dir);
        let reviews_dir = repo_dir.join("reviews");
        let entries = match fs::read_dir(&reviews_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(format!(
                    "cannot list reviews in {}: {error}",
                    reviews_dir.display()
                ));
            }
        };

        let mut reviews = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            if let Some(review) = read_versioned_json::<Review>(&path, SCHEMA_VERSION)? {
                reviews.push(review);
            }
        }
        reviews.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.target.key().cmp(&b.target.key()))
        });
        Ok(reviews)
    }

    pub fn clear_all_for_repository(common_dir: &Path) -> Result<usize, String> {
        let state_dir = default_state_dir()
            .ok_or_else(|| "no state directory is available on this system".to_string())?;
        Self::clear_all_in_state_dir(&state_dir, common_dir)
    }

    pub fn clear_all_in_state_dir(state_dir: &Path, common_dir: &Path) -> Result<usize, String> {
        let (repo_dir, _) = repository_state_directory(state_dir, common_dir);
        let reviews_dir = repo_dir.join("reviews");
        let entries = match fs::read_dir(&reviews_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => {
                return Err(format!(
                    "cannot list reviews in {}: {error}",
                    reviews_dir.display()
                ));
            }
        };

        let mut cleared = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path.extension().and_then(|ext| ext.to_str());
            if ext == Some("json") {
                fs::remove_file(&path)
                    .map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
                cleared += 1;
            } else if ext == Some("lock") {
                let _ = fs::remove_file(&path);
            }
        }
        Ok(cleared)
    }
}

fn short_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn repository_state_directory(state_dir: &Path, common_dir: &Path) -> (PathBuf, PathBuf) {
    let canonical = common_dir
        .canonicalize()
        .unwrap_or_else(|_| common_dir.to_path_buf());
    let root_hash = short_hash(canonical.to_string_lossy().as_bytes());
    (state_dir.join(root_hash), canonical)
}

fn read_versioned_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    expected_version: u64,
) -> Result<Option<T>, String> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let invalid = |error: serde_json::Error| format!("{} is not valid: {error}", path.display());
    let json: serde_json::Value = serde_json::from_str(&content).map_err(invalid)?;
    let version = json.get("version").and_then(serde_json::Value::as_u64);
    if version != Some(expected_version) {
        return Err(format!(
            "{} has schema version {}, but this lumiere reads version {expected_version}",
            path.display(),
            version.map_or("unknown".to_string(), |v| v.to_string()),
        ));
    }
    serde_json::from_value(json).map(Some).map_err(invalid)
}

fn acquire_store_lock(directory: &Path, lock_path: &Path) -> Result<File, String> {
    let failed = |action: &str, error: std::io::Error| {
        format!("cannot {action} in {}: {error}", directory.display())
    };
    fs::create_dir_all(directory).map_err(|error| failed("create the folder", error))?;
    let lock = File::create(lock_path).map_err(|error| failed("create the lock", error))?;
    lock.lock()
        .map_err(|error| failed("take the lock", error))?;
    Ok(lock)
}

fn write_json_atomically<T: Serialize>(
    directory: &Path,
    file_name: &str,
    value: &T,
) -> Result<(), String> {
    let failed = |action: &str, error: std::io::Error| {
        format!("cannot {action} in {}: {error}", directory.display())
    };
    let json = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    let temporary_path = directory.join(format!("{file_name}.{}.tmp", std::process::id()));
    fs::write(&temporary_path, json).map_err(|error| failed("write review", error))?;
    fs::rename(&temporary_path, directory.join(file_name))
        .map_err(|error| failed("replace review", error))
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
fn default_state_dir() -> Option<PathBuf> {
    Some(std::env::temp_dir().join(format!("lumiere-test-state-{}", std::process::id())))
}

#[cfg(not(test))]
fn default_state_dir() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .map(|state_dir| state_dir.join("lumiere"))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::review::thread::{AnnotationTarget, Comment};

    fn store_in(state_dir: &Path, branch: &str) -> ReviewStore {
        ReviewStore::in_state_dir(
            state_dir,
            Path::new("/work/api/.git"),
            ReviewTarget::branch(branch),
        )
    }

    fn file_thread(body: &str) -> Thread {
        Thread::new(
            "src/api.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::human(body.to_string(), true),
        )
    }

    #[test]
    fn test_review_round_trip_isolation_listing_and_clear() {
        let state_dir = TempDir::new().unwrap();
        let main_store = store_in(state_dir.path(), "main");
        let feat_store = store_in(state_dir.path(), "feat/auth");
        assert!(main_store.load().unwrap().is_empty());

        let thread = file_thread("rename this");
        main_store
            .update(Some("1111111"), |review| {
                review.threads.push(thread.clone());
                review.viewed.set_file_state(
                    ViewedScope::Files,
                    "src/api.rs".to_string(),
                    ViewedFileState {
                        fingerprint: diff_fingerprint("old\n", "new\n"),
                        viewed: true,
                        hunks: BTreeSet::new(),
                    },
                );
            })
            .unwrap();

        feat_store
            .update(Some("2222222"), |review| {
                review.viewed.set_file_state(
                    ViewedScope::Files,
                    "src/auth.rs".to_string(),
                    ViewedFileState {
                        fingerprint: diff_fingerprint("a\n", "b\n"),
                        viewed: true,
                        hunks: BTreeSet::new(),
                    },
                );
            })
            .unwrap();

        // Branches are completely isolated.
        assert_eq!(main_store.load().unwrap().threads, vec![thread]);
        assert!(feat_store.load().unwrap().threads.is_empty());
        assert_eq!(feat_store.load().unwrap().viewed.files.len(), 1);

        let listed =
            ReviewStore::list_in_state_dir(state_dir.path(), Path::new("/work/api/.git")).unwrap();
        assert_eq!(listed.len(), 2);

        assert!(main_store.clear().unwrap());
        assert!(!main_store.clear().unwrap());
        assert!(main_store.load().unwrap().is_empty());
        assert_eq!(feat_store.load().unwrap().viewed.files.len(), 1);

        let cleared =
            ReviewStore::clear_all_in_state_dir(state_dir.path(), Path::new("/work/api/.git"))
                .unwrap();
        assert_eq!(cleared, 1);
        assert!(
            ReviewStore::list_in_state_dir(state_dir.path(), Path::new("/work/api/.git"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_clearing_all_content_removes_empty_review_file() {
        let state_dir = TempDir::new().unwrap();
        let store = store_in(state_dir.path(), "feat/temp");
        store
            .update(None, |review| review.threads.push(file_thread("note")))
            .unwrap();
        assert!(store.file_path().exists());

        store.update(None, |review| review.threads.clear()).unwrap();
        assert!(!store.file_path().exists());
    }

    #[test]
    fn test_two_writers_appending_at_once_keep_every_comment() {
        let state_dir = TempDir::new().unwrap();
        let thread = file_thread("first");
        let thread_id = thread.id.clone();
        store_in(state_dir.path(), "main")
            .update(None, |review| review.threads.push(thread))
            .unwrap();

        let writers: Vec<_> = (0..2)
            .map(|writer| {
                let state_path = state_dir.path().to_path_buf();
                let thread_id = thread_id.clone();
                std::thread::spawn(move || {
                    let store = store_in(&state_path, "main");
                    for reply in 0..20 {
                        store
                            .update(None, |review| {
                                let thread = review
                                    .threads
                                    .iter_mut()
                                    .find(|t| t.id == thread_id)
                                    .unwrap();
                                thread.comments.push(Comment::agent(
                                    format!("writer {writer} reply {reply}"),
                                    "pi".to_string(),
                                ));
                            })
                            .unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }

        let review = store_in(state_dir.path(), "main").load().unwrap();
        assert_eq!(review.threads[0].comments.len(), 41);
    }

    #[test]
    fn test_unknown_schema_version_is_rejected_and_left_untouched() {
        let state_dir = TempDir::new().unwrap();
        let store = store_in(state_dir.path(), "main");
        store
            .update(None, |review| review.threads.push(file_thread("first")))
            .unwrap();
        let newer = fs::read_to_string(store.file_path())
            .unwrap()
            .replace("\"version\": 1", "\"version\": 2");
        fs::write(store.file_path(), &newer).unwrap();

        let load_error = store.load().unwrap_err();
        let update_error = store
            .update(None, |review| review.threads.clear())
            .unwrap_err();

        assert!(load_error.contains("has schema version 2, but this lumiere reads version 1"));
        assert_eq!(update_error, load_error);
        assert_eq!(fs::read_to_string(store.file_path()).unwrap(), newer);
    }
}
