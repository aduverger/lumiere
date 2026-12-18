//! Persistent ledger and per-fork OS advisory locks for forked headless agent sessions.
//!
//! Stored at `$XDG_STATE_HOME/lumiere/headless-forks.json` (`version: 1`) alongside
//! per-fork lock files under `$XDG_STATE_HOME/lumiere/locks/`.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use super::ForkStatus;
use crate::review::store::{
    acquire_store_lock, default_state_dir, now_seconds, read_versioned_json, short_hash,
    write_json_atomically,
};

const LEDGER_SCHEMA_VERSION: u64 = 1;
const LEDGER_FILE_NAME: &str = "headless-forks.json";
const LEDGER_LOCK_NAME: &str = "headless-forks.lock";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SessionSnapshot {
    pub modified_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_len: Option<u64>,
}

impl SessionSnapshot {
    pub const fn from_millis(modified_ms: u64) -> Self {
        Self {
            modified_ms,
            byte_len: None,
        }
    }

    pub fn from_metadata(metadata: &fs::Metadata) -> Option<Self> {
        let modified = metadata.modified().ok()?;
        let modified_ms = u64::try_from(modified.duration_since(UNIX_EPOCH).ok()?.as_millis())
            .unwrap_or(u64::MAX);
        Some(Self {
            modified_ms,
            byte_len: Some(metadata.len()),
        })
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        Self::from_metadata(&metadata)
    }

    pub const fn updated_at_secs(self) -> u64 {
        self.modified_ms / 1_000
    }

    pub fn is_unchanged(recorded: Option<Self>, current: Option<Self>) -> bool {
        let (Some(expected), Some(actual)) = (recorded, current) else {
            return false;
        };
        match (expected.byte_len, actual.byte_len) {
            (Some(_), Some(_)) => actual == expected,
            // Server-backed sessions (e.g. AGY ACP) report an in-memory `updatedAt` while live
            // that can revert a few seconds earlier to the last persisted turn timestamp after
            // restart, whereas any subsequent external edit strictly advances `modified_ms`.
            (None, None) => actual.modified_ms <= expected.modified_ms,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ForkRecord {
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_snapshot: Option<SessionSnapshot>,
    pub fork_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_snapshot: Option<SessionSnapshot>,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LedgerFile {
    version: u64,
    #[serde(default)]
    forks: Vec<ForkRecord>,
}

impl Default for LedgerFile {
    fn default() -> Self {
        Self {
            version: LEDGER_SCHEMA_VERSION,
            forks: Vec::new(),
        }
    }
}

/// Exclusive OS kernel advisory lock held while a headless subprocess owns a fork.
/// Released automatically by the kernel on drop, crash, or `SIGKILL`.
pub(super) struct ForkLock {
    _file: File,
}

pub(super) enum AttachPlan {
    ResumeFork { record: ForkRecord, lock: ForkLock },
    ForkParent,
}

/// Read-only in-memory snapshot of `headless-forks.json` for a single discovery pass.
#[derive(Clone, Debug)]
pub(super) struct LedgerSnapshot {
    forks: Vec<ForkRecord>,
    ledger: ForkLedger,
}

impl LedgerSnapshot {
    fn is_record_lumiere_exclusive(
        &self,
        record: &ForkRecord,
        current_fork_snapshot: Option<SessionSnapshot>,
    ) -> bool {
        if SessionSnapshot::is_unchanged(record.fork_snapshot, current_fork_snapshot) {
            return true;
        }
        self.ledger.is_fork_locked(&record.harness, &record.fork_id)
    }

    pub fn is_owned_child_fork(
        &self,
        harness: &str,
        session_id: &str,
        current_fork_snapshot: Option<SessionSnapshot>,
        visible_ids: &HashSet<&str>,
    ) -> bool {
        self.forks.iter().any(|record| {
            record.harness == harness
                && record.fork_id == session_id
                && record
                    .parent_id
                    .as_deref()
                    .is_some_and(|parent| visible_ids.contains(parent))
                && self.is_record_lumiere_exclusive(record, current_fork_snapshot)
        })
    }

    #[cfg(test)]
    pub fn classify_parent(
        &self,
        harness: &str,
        parent_id: &str,
        current_parent: Option<SessionSnapshot>,
    ) -> (ForkStatus, Option<&ForkRecord>) {
        self.classify_parent_with(harness, parent_id, current_parent, file_fork_snapshot)
    }

    pub fn classify_parent_with(
        &self,
        harness: &str,
        parent_id: &str,
        current_parent: Option<SessionSnapshot>,
        current_fork: impl Fn(&ForkRecord) -> Option<SessionSnapshot>,
    ) -> (ForkStatus, Option<&ForkRecord>) {
        let Some(record) = latest_exclusive_fork_for_parent(
            &self.forks,
            &self.ledger,
            harness,
            parent_id,
            &current_fork,
        ) else {
            return (ForkStatus::None, None);
        };
        let parent_unchanged =
            SessionSnapshot::is_unchanged(record.parent_snapshot, current_parent);
        if parent_unchanged {
            (ForkStatus::ResumableFork, Some(record))
        } else {
            (ForkStatus::ParentUpdated, Some(record))
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct ForkLedger {
    state_dir: PathBuf,
}

impl ForkLedger {
    pub fn default_ledger() -> Option<Self> {
        default_state_dir().map(Self::in_state_dir)
    }

    pub fn in_state_dir(state_dir: PathBuf) -> Self {
        Self { state_dir }
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    fn ledger_path(&self) -> PathBuf {
        self.state_dir.join(LEDGER_FILE_NAME)
    }

    fn ledger_lock_path(&self) -> PathBuf {
        self.state_dir.join(LEDGER_LOCK_NAME)
    }

    fn locks_dir(&self) -> PathBuf {
        self.state_dir.join("locks")
    }

    fn fork_lock_path(&self, harness: &str, fork_id: &str) -> PathBuf {
        let hash = short_hash(fork_id.as_bytes());
        self.locks_dir().join(format!("{harness}-{hash}.lock"))
    }

    fn load_file(&self) -> Result<LedgerFile, String> {
        Ok(
            read_versioned_json::<LedgerFile>(&self.ledger_path(), LEDGER_SCHEMA_VERSION)?
                .unwrap_or_default(),
        )
    }

    pub fn snapshot(&self) -> LedgerSnapshot {
        let forks = self.load_file().map(|file| file.forks).unwrap_or_default();
        LedgerSnapshot {
            forks,
            ledger: self.clone(),
        }
    }

    /// Returns `true` if another (or this) Lumiere instance currently holds the per-fork lock,
    /// without creating lock files during read-only discovery.
    pub fn is_fork_locked(&self, harness: &str, fork_id: &str) -> bool {
        let lock_path = self.fork_lock_path(harness, fork_id);
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
            return false;
        };
        matches!(file.try_lock(), Err(TryLockError::WouldBlock))
    }

    pub fn try_lock_fork(&self, harness: &str, fork_id: &str) -> Result<Option<ForkLock>, String> {
        let locks_dir = self.locks_dir();
        fs::create_dir_all(&locks_dir)
            .map_err(|err| format!("cannot create {}: {err}", locks_dir.display()))?;
        let lock_path = self.fork_lock_path(harness, fork_id);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|err| format!("cannot open {}: {err}", lock_path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(ForkLock { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => {
                Err(format!("cannot lock {}: {err}", lock_path.display()))
            }
        }
    }

    /// Plans how to attach to an existing listed session (`session_id`):
    /// 1. If an exclusive child fork exists for `session_id`, resume it only when both parent
    ///    and fork are unchanged and unlocked; otherwise fork (never falling through to mutate
    ///    a standalone parent directly while it has a folded child fork).
    /// 2. Otherwise, if `session_id` itself is an owned standalone (`parent_id: None`) session
    ///    and unchanged + unlocked, resume it directly; else fork.
    pub fn plan_attach_session(
        &self,
        harness: &str,
        session_id: &str,
        current_snapshot: Option<SessionSnapshot>,
    ) -> AttachPlan {
        self.plan_attach_session_with(harness, session_id, current_snapshot, file_fork_snapshot)
    }

    pub fn plan_attach_session_with(
        &self,
        harness: &str,
        session_id: &str,
        current_snapshot: Option<SessionSnapshot>,
        current_fork: impl Fn(&ForkRecord) -> Option<SessionSnapshot>,
    ) -> AttachPlan {
        let Ok(file) = self.load_file() else {
            return AttachPlan::ForkParent;
        };

        if let Some(record) =
            latest_exclusive_fork_for_parent(&file.forks, self, harness, session_id, &current_fork)
                .cloned()
        {
            let parent_unchanged =
                SessionSnapshot::is_unchanged(record.parent_snapshot, current_snapshot);
            if !parent_unchanged || !fork_unchanged(&record, &current_fork) {
                return AttachPlan::ForkParent;
            }
            return match self.try_lock_fork(harness, &record.fork_id) {
                Ok(Some(lock)) => AttachPlan::ResumeFork { record, lock },
                Ok(None) | Err(_) => AttachPlan::ForkParent,
            };
        }

        let Some(record) = file
            .forks
            .into_iter()
            .find(|r| r.harness == harness && r.fork_id == session_id && r.parent_id.is_none())
        else {
            return AttachPlan::ForkParent;
        };
        if !SessionSnapshot::is_unchanged(record.fork_snapshot, current_snapshot) {
            return AttachPlan::ForkParent;
        }
        match self.try_lock_fork(harness, session_id) {
            Ok(Some(lock)) => AttachPlan::ResumeFork { record, lock },
            Ok(None) | Err(_) => AttachPlan::ForkParent,
        }
    }

    pub fn upsert_record(&self, mut record: ForkRecord) -> Result<(), String> {
        let _lock = acquire_store_lock(&self.state_dir, &self.ledger_lock_path())?;
        let mut file = self.load_file()?;
        let now = now_seconds();
        if let Some(pos) = file
            .forks
            .iter()
            .position(|r| r.harness == record.harness && r.fork_id == record.fork_id)
        {
            let existing = file.forks.remove(pos);
            record.created_at = existing.created_at;
        } else if record.created_at == 0 {
            record.created_at = now;
        }
        record.updated_at = now;
        file.forks.push(record);
        self.prune_dead_records(&mut file.forks);
        file.version = LEDGER_SCHEMA_VERSION;
        write_json_atomically(&self.state_dir, LEDGER_FILE_NAME, &file)
    }

    pub fn update_fork_snapshot(
        &self,
        harness: &str,
        fork_id: &str,
        snapshot: SessionSnapshot,
    ) -> Result<(), String> {
        self.update_fork_snapshot_with_path(harness, fork_id, None, snapshot)
    }

    pub fn update_fork_snapshot_with_path(
        &self,
        harness: &str,
        fork_id: &str,
        fork_path: Option<&Path>,
        snapshot: SessionSnapshot,
    ) -> Result<(), String> {
        let _lock = acquire_store_lock(&self.state_dir, &self.ledger_lock_path())?;
        let mut file = self.load_file()?;
        let Some(existing) = file
            .forks
            .iter_mut()
            .find(|r| r.harness == harness && r.fork_id == fork_id)
        else {
            return Ok(());
        };
        if let Some(path) = fork_path {
            existing.fork_path = Some(path.to_path_buf());
        }
        existing.fork_snapshot = Some(snapshot);
        existing.updated_at = now_seconds();
        file.version = LEDGER_SCHEMA_VERSION;
        write_json_atomically(&self.state_dir, LEDGER_FILE_NAME, &file)
    }

    pub fn remove_record(&self, harness: &str, fork_id: &str) -> Result<(), String> {
        let _lock = acquire_store_lock(&self.state_dir, &self.ledger_lock_path())?;
        let mut file = self.load_file()?;
        let before = file.forks.len();
        file.forks
            .retain(|r| !(r.harness == harness && r.fork_id == fork_id));
        if file.forks.len() == before {
            return Ok(());
        }
        file.version = LEDGER_SCHEMA_VERSION;
        write_json_atomically(&self.state_dir, LEDGER_FILE_NAME, &file)
    }

    fn prune_dead_records(&self, forks: &mut Vec<ForkRecord>) {
        forks.retain(|record| {
            let Some(fork_path) = &record.fork_path else {
                return true;
            };
            if fork_path.exists() {
                return true;
            }
            // Keep records whose fork file hasn't flushed yet while a live session holds its lock.
            if let Ok(Some(dead_lock)) = self.try_lock_fork(&record.harness, &record.fork_id) {
                let _ = fs::remove_file(self.fork_lock_path(&record.harness, &record.fork_id));
                drop(dead_lock);
                false
            } else {
                true
            }
        });
    }
}

fn file_fork_snapshot(record: &ForkRecord) -> Option<SessionSnapshot> {
    record
        .fork_path
        .as_deref()
        .and_then(SessionSnapshot::from_path)
}

fn latest_exclusive_fork_for_parent<'a>(
    forks: &'a [ForkRecord],
    ledger: &ForkLedger,
    harness: &str,
    parent_id: &str,
    current_fork: &impl Fn(&ForkRecord) -> Option<SessionSnapshot>,
) -> Option<&'a ForkRecord> {
    forks
        .iter()
        .filter(|record| {
            if record.harness != harness || record.parent_id.as_deref() != Some(parent_id) {
                return false;
            }
            fork_unchanged(record, current_fork)
                || ledger.is_fork_locked(&record.harness, &record.fork_id)
        })
        .max_by_key(|record| record.updated_at)
}

fn fork_unchanged(
    record: &ForkRecord,
    current_fork: &impl Fn(&ForkRecord) -> Option<SessionSnapshot>,
) -> bool {
    SessionSnapshot::is_unchanged(record.fork_snapshot, current_fork(record))
}
