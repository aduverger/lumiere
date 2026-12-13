//! Forked headless Pi agent host driven over `pi --mode rpc` stdio JSONL.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{json, Value};

use super::fork_ledger::{AttachPlan, ForkLedger, ForkLock, ForkRecord, SessionSnapshot};
use super::headless::{
    collapse_whitespace, find_binary_on_path, read_lf_line, scan_jsonl_head_and_tail,
    shutdown_child, StderrBuffer, StderrCollector, SHUTDOWN_GRACE,
};
use super::{
    rank_targets, AgentHost, AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus,
    HeadlessPermissions, KnownAgent, ReviewScope, ScopeMatch, SessionTargetInfo,
};

const HARNESS: &str = "pi";
const NEW_SESSION_ID: &str = "new";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PROMPT_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const HEAD_SCAN_LIMIT: usize = 128 * 1024;
const TAIL_SCAN_LIMIT: usize = 32 * 1024;
const SUMMARY_MAX_CHARS: usize = 80;
const READ_ONLY_TOOLS: &str = "read,grep,find,ls,lumiere_reply";

#[derive(Clone, Debug)]
struct PiSessionMeta {
    id: String,
    cwd: PathBuf,
    path: PathBuf,
    summary: String,
    updated_at: u64,
    snapshot: Option<SessionSnapshot>,
}

struct PiSessionShared {
    state: AgentState,
    exited: bool,
    detaching: bool,
    settled_seq: u64,
    pending_responses: HashMap<String, Sender<Result<Value, String>>>,
}

impl PiSessionShared {
    fn new() -> Self {
        Self {
            state: AgentState::Idle,
            exited: false,
            detaching: false,
            settled_seq: 0,
            pending_responses: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct ForkIdentity {
    fork_id: String,
    fork_path: Option<PathBuf>,
}

struct ActivePiSession {
    fork_id: String,
    parent_id: Option<String>,
    fork_path: Option<PathBuf>,
    cwd: PathBuf,
    summary: String,
    child: Child,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<PiSessionShared>>,
    stderr: StderrCollector,
    stderr_buffer: StderrBuffer,
    reader_handle: Option<thread::JoinHandle<()>>,
    next_req_id: Arc<AtomicU64>,
    fork_lock: ForkLock,
}

struct RunningPiProcess {
    child: Child,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<PiSessionShared>>,
    stderr: StderrCollector,
    stderr_buffer: StderrBuffer,
    reader_handle: Option<thread::JoinHandle<()>>,
    next_req_id: Arc<AtomicU64>,
    fork_identity: Arc<Mutex<Option<ForkIdentity>>>,
}

impl RunningPiProcess {
    fn spawn(cmd: &mut Command, ledger: ForkLedger) -> Result<Self, String> {
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("cannot start pi: {err}"))?;
        let Some(stdin) = child.stdin.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("pi started without stdin pipe".to_string());
        };
        let Some(stdout) = child.stdout.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("pi started without stdout pipe".to_string());
        };
        let Some(stderr_pipe) = child.stderr.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("pi started without stderr pipe".to_string());
        };

        let stderr = StderrCollector::spawn(stderr_pipe);
        let stderr_buffer = stderr.buffer();
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let shared = Arc::new(Mutex::new(PiSessionShared::new()));
        let fork_identity = Arc::new(Mutex::new(None));
        let reader_handle = spawn_stdout_reader(
            stdout,
            ReaderContext {
                stdin: Arc::clone(&stdin),
                shared: Arc::clone(&shared),
                stderr: stderr_buffer.clone(),
                ledger,
                fork_identity: Arc::clone(&fork_identity),
            },
        );
        Ok(Self {
            child,
            stdin,
            shared,
            stderr,
            stderr_buffer,
            reader_handle: Some(reader_handle),
            next_req_id: Arc::new(AtomicU64::new(1)),
            fork_identity,
        })
    }

    fn abort(mut self) {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .detaching = true;
        self.stdin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        shutdown_child(&mut self.child, SHUTDOWN_GRACE);
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
        self.stderr.join();
    }
}

struct ReaderContext {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<PiSessionShared>>,
    stderr: StderrBuffer,
    ledger: ForkLedger,
    fork_identity: Arc<Mutex<Option<ForkIdentity>>>,
}

enum SpawnMode {
    New {
        work_dir: PathBuf,
    },
    Fork {
        parent_path: PathBuf,
        work_dir: PathBuf,
    },
    Resume {
        fork_path_or_id: String,
        work_dir: PathBuf,
        lock: ForkLock,
    },
}

struct AttachSpec {
    mode: SpawnMode,
    parent_id: Option<String>,
    parent_snapshot: Option<SessionSnapshot>,
    summary: String,
}

pub(super) struct PiRpcHost {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    session_dir_override: Option<PathBuf>,
    agent_dir_override: Option<PathBuf>,
    active: Mutex<Option<ActivePiSession>>,
}

impl PiRpcHost {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        Some(Self {
            binary,
            permissions,
            ledger,
            session_dir_override: None,
            agent_dir_override: None,
            active: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
        session_dir_override: Option<PathBuf>,
        agent_dir_override: Option<PathBuf>,
    ) -> Self {
        Self {
            binary,
            permissions,
            ledger: ForkLedger::in_state_dir(state_dir),
            session_dir_override,
            agent_dir_override,
            active: Mutex::new(None),
        }
    }

    fn effective_session_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.session_dir_override {
            return Some(dir.clone());
        }
        std::env::var("PI_CODING_AGENT_SESSION_DIR")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| expand_tilde(&v))
    }

    fn effective_agent_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.agent_dir_override {
            return Some(dir.clone());
        }
        if let Some(env_dir) = std::env::var("PI_CODING_AGENT_DIR")
            .ok()
            .filter(|v| !v.is_empty())
        {
            return Some(expand_tilde(&env_dir));
        }
        dirs::home_dir().map(|home| home.join(".pi").join("agent"))
    }

    fn sessions_root(&self) -> Option<PathBuf> {
        self.effective_agent_dir().map(|dir| dir.join("sessions"))
    }

    fn scan_sessions_for_scope(&self, scope: &ReviewScope) -> Vec<(ScopeMatch, PiSessionMeta)> {
        let dirs = if let Some(custom_dir) = self.effective_session_dir() {
            vec![custom_dir]
        } else if let Some(root) = self.sessions_root() {
            matching_session_dirs(&root, scope)
        } else {
            return Vec::new();
        };

        let mut found = Vec::new();
        let mut seen_ids = HashSet::new();
        for dir in dirs {
            for path in list_jsonl_files(&dir) {
                let Some(meta) = parse_pi_session_file(&path) else {
                    continue;
                };
                let Some(tier) = scope.match_cwd(&meta.cwd) else {
                    continue;
                };
                if seen_ids.insert(meta.id.clone()) {
                    found.push((tier, meta));
                }
            }
        }
        found
    }

    fn find_session_meta(&self, hint: &str, scope: Option<&ReviewScope>) -> Option<PiSessionMeta> {
        let hint_path = Path::new(hint);
        if hint_path.is_file() {
            return parse_pi_session_file(hint_path);
        }

        if let Some(scope) = scope {
            if let Some((_, meta)) = self
                .scan_sessions_for_scope(scope)
                .into_iter()
                .find(|(_, meta)| meta.id == hint)
            {
                return Some(meta);
            }
        }

        let dirs = self.all_session_dirs();
        let mut prefix_matches = Vec::new();
        for dir in dirs {
            for path in list_jsonl_files(&dir) {
                let Some(meta) = parse_pi_session_file(&path) else {
                    continue;
                };
                if meta.id == hint {
                    return Some(meta);
                }
                if hint.len() >= 6 && meta.id.starts_with(hint) {
                    prefix_matches.push(meta);
                }
            }
        }
        if prefix_matches.len() == 1 {
            prefix_matches.pop()
        } else {
            None
        }
    }

    fn all_session_dirs(&self) -> Vec<PathBuf> {
        if let Some(custom_dir) = self.effective_session_dir() {
            return vec![custom_dir];
        }
        let Some(root) = self.sessions_root() else {
            return Vec::new();
        };
        let Ok(entries) = fs::read_dir(root) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect()
    }

    fn plan_attach(
        &self,
        id: &str,
        scope: &ReviewScope,
        force_new_fork: bool,
    ) -> Result<AttachSpec, String> {
        let default_work_dir = scope
            .roots
            .first()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        if id == NEW_SESSION_ID {
            return Ok(AttachSpec {
                mode: SpawnMode::New {
                    work_dir: default_work_dir,
                },
                parent_id: None,
                parent_snapshot: None,
                summary: "New pi session".to_string(),
            });
        }

        let meta = self
            .find_session_meta(id, Some(scope))
            .ok_or_else(|| format!("pi session not found: {id}"))?;
        let work_dir = if meta.cwd.is_dir() {
            meta.cwd.clone()
        } else {
            default_work_dir
        };

        let is_standalone = self
            .ledger
            .snapshot()
            .is_owned_standalone(HARNESS, &meta.id);
        let plan = if is_standalone {
            self.ledger
                .plan_attach_owned_session(HARNESS, &meta.id, meta.snapshot, force_new_fork)
        } else {
            self.ledger
                .plan_attach_parent(HARNESS, &meta.id, meta.snapshot, force_new_fork)
        };

        match plan {
            AttachPlan::ResumeFork { record, lock } => {
                let fork_path_or_id = record
                    .fork_path
                    .as_ref()
                    .map_or_else(|| record.fork_id.clone(), |p| p.display().to_string());
                Ok(AttachSpec {
                    mode: SpawnMode::Resume {
                        fork_path_or_id,
                        work_dir,
                        lock,
                    },
                    parent_id: if is_standalone { None } else { Some(meta.id) },
                    parent_snapshot: if is_standalone { None } else { meta.snapshot },
                    summary: meta.summary,
                })
            }
            AttachPlan::ForkParent => Ok(AttachSpec {
                mode: SpawnMode::Fork {
                    parent_path: meta.path,
                    work_dir,
                },
                parent_id: Some(meta.id),
                parent_snapshot: meta.snapshot,
                summary: meta.summary,
            }),
        }
    }

    fn build_command(&self, mode: &SpawnMode) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["--mode", "rpc"]);

        if let Some(session_dir) = &self.session_dir_override {
            cmd.arg("--session-dir").arg(session_dir);
        }
        if let Some(agent_dir) = &self.agent_dir_override {
            cmd.env("PI_CODING_AGENT_DIR", agent_dir);
        }

        let work_dir = match mode {
            SpawnMode::New { work_dir } => work_dir,
            SpawnMode::Fork {
                parent_path,
                work_dir,
            } => {
                cmd.arg("--fork").arg(parent_path);
                work_dir
            }
            SpawnMode::Resume {
                fork_path_or_id,
                work_dir,
                ..
            } => {
                cmd.arg("--session").arg(fork_path_or_id);
                work_dir
            }
        };

        if self.permissions == HeadlessPermissions::ReadOnly {
            cmd.args(["--tools", READ_ONLY_TOOLS, "--no-mcp"]);
        }

        cmd.current_dir(work_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn detach_active_session(&self) {
        let session = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(session) = session {
            self.teardown_session(session);
        }
    }

    fn teardown_session(&self, mut session: ActivePiSession) {
        {
            let mut shared = session
                .shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            shared.detaching = true;
            for (_, tx) in shared.pending_responses.drain() {
                let _ = tx.send(Err("pi session detached".to_string()));
            }
        }
        session
            .stdin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        shutdown_child(&mut session.child, SHUTDOWN_GRACE);
        if let Some(handle) = session.reader_handle.take() {
            let _ = handle.join();
        }
        session.stderr.join();

        if let Some(path) = &session.fork_path {
            if let Some(snapshot) = SessionSnapshot::from_path(path) {
                let _ = self
                    .ledger
                    .update_fork_snapshot(HARNESS, &session.fork_id, snapshot);
            } else if session.parent_id.is_none() {
                let _ = self.ledger.remove_record(HARNESS, &session.fork_id);
            }
        }
        drop(session.fork_lock);
    }

    fn spawn_and_handshake(&self, spec: AttachSpec) -> Result<ActivePiSession, String> {
        let mut cmd = self.build_command(&spec.mode);
        let work_dir = spec.mode.work_dir().to_path_buf();
        let existing_lock = spec.mode.into_lock();

        let proc = RunningPiProcess::spawn(&mut cmd, self.ledger.clone())?;
        let (fork_id, fork_path, summary) = match fetch_initial_state(&proc, spec.summary) {
            Ok(info) => info,
            Err(err) => {
                proc.abort();
                return Err(err);
            }
        };

        if self.permissions == HeadlessPermissions::ReadOnly {
            if let Err(err) = verify_read_only_extension(
                &proc.stdin,
                &proc.shared,
                &proc.stderr_buffer,
                &proc.next_req_id,
            ) {
                proc.abort();
                return Err(err);
            }
        }

        let fork_lock = match existing_lock {
            Some(lock) => lock,
            None => match self.ledger.try_lock_fork(HARNESS, &fork_id) {
                Ok(Some(lock)) => lock,
                Ok(None) => {
                    proc.abort();
                    return Err(format!("pi session {fork_id} is locked by another Lumiere"));
                }
                Err(err) => {
                    proc.abort();
                    return Err(err);
                }
            },
        };

        *proc
            .fork_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(ForkIdentity {
            fork_id: fork_id.clone(),
            fork_path: fork_path.clone(),
        });

        let fork_snapshot = fork_path.as_deref().and_then(SessionSnapshot::from_path);
        let record = ForkRecord {
            harness: HARNESS.to_string(),
            parent_id: spec.parent_id.clone(),
            parent_snapshot: spec.parent_snapshot,
            fork_id: fork_id.clone(),
            fork_path: fork_path.clone(),
            fork_snapshot,
            created_at: 0,
            updated_at: 0,
        };
        if let Err(err) = self.ledger.upsert_record(record) {
            proc.abort();
            drop(fork_lock);
            return Err(err);
        }

        Ok(ActivePiSession {
            fork_id,
            parent_id: spec.parent_id,
            fork_path,
            cwd: work_dir,
            summary,
            child: proc.child,
            stdin: proc.stdin,
            shared: proc.shared,
            stderr: proc.stderr,
            stderr_buffer: proc.stderr_buffer,
            reader_handle: proc.reader_handle,
            next_req_id: proc.next_req_id,
            fork_lock,
        })
    }
}

impl SpawnMode {
    fn work_dir(&self) -> &Path {
        match self {
            Self::New { work_dir }
            | Self::Fork { work_dir, .. }
            | Self::Resume { work_dir, .. } => work_dir,
        }
    }

    fn into_lock(self) -> Option<ForkLock> {
        match self {
            Self::Resume { lock, .. } => Some(lock),
            Self::New { .. } | Self::Fork { .. } => None,
        }
    }
}

fn fetch_initial_state(
    proc: &RunningPiProcess,
    fallback_summary: String,
) -> Result<(String, Option<PathBuf>, String), String> {
    let state_data = send_rpc_command(
        &proc.stdin,
        &proc.shared,
        &proc.stderr_buffer,
        &proc.next_req_id,
        json!({ "type": "get_state" }),
        HANDSHAKE_TIMEOUT,
    )
    .map_err(|err| format!("pi failed to initialize: {err}"))?;

    let fork_id = state_data
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| "pi get_state response did not include sessionId".to_string())?;
    let fork_path = state_data
        .get("sessionFile")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let summary = state_data
        .get("sessionName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or(fallback_summary, ToString::to_string);
    Ok((fork_id, fork_path, summary))
}

impl Drop for PiRpcHost {
    fn drop(&mut self) {
        self.detach_active_session();
    }
}

impl AgentHost for PiRpcHost {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        HARNESS
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let scanned = self.scan_sessions_for_scope(scope);
        let ledger = self.ledger.snapshot();
        let visible_ids: HashSet<&str> = scanned.iter().map(|(_, m)| m.id.as_str()).collect();

        let ranked = rank_targets(scanned.iter().filter_map(|(tier, meta)| {
            if ledger.is_owned_child_fork(HARNESS, &meta.id, &visible_ids) {
                return None;
            }
            let (fork_status, fork_record) =
                ledger.classify_parent(HARNESS, &meta.id, meta.snapshot);
            let resume_id = match (fork_status, fork_record) {
                (ForkStatus::ResumableFork, Some(record)) => record.fork_id.as_str(),
                _ => meta.id.as_str(),
            };
            let target = AgentTarget {
                id: meta.id.clone(),
                location: meta.summary.clone(),
                cwd: meta.cwd.clone(),
                status: AgentStatus::known(KnownAgent::Pi, AgentState::Idle),
                kind: AgentTargetKind::Session(SessionTargetInfo {
                    summary: meta.summary.clone(),
                    updated_at: Some(meta.updated_at),
                    is_new: false,
                    resume_command: Some(format!("pi --session {resume_id}")),
                    fork_status,
                    parent_id: None,
                }),
            };
            Some(((*tier, meta.updated_at), target))
        }));

        let new_cwd = scope.roots.first().cloned().unwrap_or_default();
        let mut targets = Vec::with_capacity(ranked.len() + 1);
        targets.push(new_pi_session_target(new_cwd));
        targets.extend(ranked);
        targets
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if target_hint == NEW_SESSION_ID {
            let cwd = std::env::current_dir().unwrap_or_default();
            return Some(new_pi_session_target(cwd));
        }

        {
            let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(session) = active.as_ref() {
                if session.fork_id == target_hint
                    || session.parent_id.as_deref() == Some(target_hint)
                {
                    return Some(active_session_target(session));
                }
            }
        }

        let meta = self.find_session_meta(target_hint, None)?;
        let ledger = self.ledger.snapshot();
        let (fork_status, fork_record) = ledger.classify_parent(HARNESS, &meta.id, meta.snapshot);
        let resume_id = match (fork_status, fork_record) {
            (ForkStatus::ResumableFork, Some(record)) => record.fork_id.as_str(),
            _ => meta.id.as_str(),
        };
        Some(AgentTarget {
            id: meta.id.clone(),
            location: meta.summary.clone(),
            cwd: meta.cwd,
            status: AgentStatus::known(KnownAgent::Pi, AgentState::Idle),
            kind: AgentTargetKind::Session(SessionTargetInfo {
                summary: meta.summary,
                updated_at: Some(meta.updated_at),
                is_new: false,
                resume_command: Some(format!("pi --session {resume_id}")),
                fork_status,
                parent_id: None,
            }),
        })
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let session = active.as_ref()?;
        if session.fork_id != id {
            return None;
        }
        let shared = session
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let state = if shared.exited {
            AgentState::Error
        } else {
            shared.state.clone()
        };
        Some(AgentStatus::known(KnownAgent::Pi, state))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let (stdin, shared, stderr, next_req_id) = {
            let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(session) = active.as_ref().filter(|s| s.fork_id == id) else {
                return Err("pi session is not attached".to_string());
            };
            (
                Arc::clone(&session.stdin),
                Arc::clone(&session.shared),
                session.stderr_buffer.clone(),
                Arc::clone(&session.next_req_id),
            )
        };

        let seq_before = {
            let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.exited {
                return Err(exit_error_message(&stderr));
            }
            guard.settled_seq
        };

        let response = send_rpc_command(
            &stdin,
            &shared,
            &stderr,
            &next_req_id,
            json!({
                "type": "prompt",
                "message": message,
                "streamingBehavior": "followUp",
            }),
            PROMPT_ACK_TIMEOUT,
        )?;

        let disposition = response
            .get("disposition")
            .and_then(Value::as_str)
            .unwrap_or("started");
        if matches!(disposition, "started" | "queued") {
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.exited && guard.settled_seq == seq_before {
                guard.state = AgentState::Working;
            }
        }
        Ok(())
    }

    fn attach_agent(
        &self,
        id: &str,
        scope: &ReviewScope,
        force_new_fork: bool,
    ) -> Result<Option<AgentTarget>, String> {
        self.detach_active_session();
        let spec = self.plan_attach(id, scope, force_new_fork)?;
        let session = self.spawn_and_handshake(spec)?;
        let target = active_session_target(&session);
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) = Some(session);
        Ok(Some(target))
    }

    fn detach_agent(&self, id: &str) {
        let to_stop = {
            let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            if active.as_ref().is_some_and(|session| session.fork_id == id) {
                active.take()
            } else {
                None
            }
        };
        if let Some(session) = to_stop {
            self.teardown_session(session);
        }
    }

    fn detach_active(&self) -> bool {
        self.detach_active_session();
        true
    }
}

fn new_pi_session_target(cwd: PathBuf) -> AgentTarget {
    AgentTarget {
        id: NEW_SESSION_ID.to_string(),
        location: "+ New pi session".to_string(),
        cwd,
        status: AgentStatus::known(KnownAgent::Pi, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "+ New pi session".to_string(),
            updated_at: None,
            is_new: true,
            resume_command: None,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    }
}

fn active_session_target(session: &ActivePiSession) -> AgentTarget {
    let state = {
        let shared = session
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if shared.exited {
            AgentState::Error
        } else {
            shared.state.clone()
        }
    };
    AgentTarget {
        id: session.fork_id.clone(),
        location: session.summary.clone(),
        cwd: session.cwd.clone(),
        status: AgentStatus::known(KnownAgent::Pi, state),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: session.summary.clone(),
            updated_at: None,
            is_new: false,
            resume_command: Some(format!("pi --session {}", session.fork_id)),
            fork_status: ForkStatus::ResumableFork,
            parent_id: session.parent_id.clone(),
        }),
    }
}

fn verify_read_only_extension(
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    shared: &Arc<Mutex<PiSessionShared>>,
    stderr: &StderrBuffer,
    next_req_id: &AtomicU64,
) -> Result<(), String> {
    let data = send_rpc_command(
        stdin,
        shared,
        stderr,
        next_req_id,
        json!({ "type": "get_commands" }),
        HANDSHAKE_TIMEOUT,
    )
    .map_err(|err| format!("pi read-only capability check failed: {err}"))?;

    let has_lumiere = data
        .get("commands")
        .and_then(Value::as_array)
        .is_some_and(|commands| {
            commands.iter().any(|cmd| {
                cmd.get("name").and_then(Value::as_str) == Some("lumiere")
                    && cmd.get("source").and_then(Value::as_str) == Some("extension")
            })
        });
    if has_lumiere {
        Ok(())
    } else {
        Err(
            "pi read-only mode requires the @aduverger/pi-lumiere extension (lumiere_reply tool); \
             install it with `pi install npm:@aduverger/pi-lumiere` or use `headless_permissions = \"auto\"`"
                .to_string(),
        )
    }
}

fn send_rpc_command(
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    shared: &Arc<Mutex<PiSessionShared>>,
    stderr: &StderrBuffer,
    next_req_id: &AtomicU64,
    mut payload: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let req_id = format!("lumiere-{}", next_req_id.fetch_add(1, Ordering::Relaxed));
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("id".to_string(), Value::String(req_id.clone()));
    }
    let line = serde_json::to_string(&payload).map_err(|err| err.to_string())?;

    let (tx, rx) = mpsc::channel();
    {
        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.exited {
            return Err(exit_error_message(stderr));
        }
        guard.pending_responses.insert(req_id.clone(), tx);
    }

    let write_result = write_json_line(stdin, &line);
    if let Err(err) = write_result {
        shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_responses
            .remove(&req_id);
        return Err(err);
    }

    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pending_responses
                .remove(&req_id);
            Err("pi did not respond in time".to_string())
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(exit_error_message(stderr)),
    }
}

fn write_json_line(stdin: &Arc<Mutex<Option<ChildStdin>>>, line: &str) -> Result<(), String> {
    let mut guard = stdin.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(pipe) = guard.as_mut() else {
        return Err("pi stdin is closed".to_string());
    };
    pipe.write_all(line.as_bytes())
        .and_then(|()| pipe.write_all(b"\n"))
        .and_then(|()| pipe.flush())
        .map_err(|err| format!("cannot write to pi: {err}"))
}

fn spawn_stdout_reader(stdout: ChildStdout, ctx: ReaderContext) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        while let Ok(Some(line)) = read_lf_line(&mut reader, &mut buf) {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<Value>(&line) {
                handle_stdout_record(&ctx, &record);
            }
        }

        let error_msg = exit_error_message(&ctx.stderr);
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.exited = true;
        if !guard.detaching {
            guard.state = AgentState::Error;
        }
        for (_, tx) in guard.pending_responses.drain() {
            let _ = tx.send(Err(error_msg.clone()));
        }
    })
}

fn handle_stdout_record(ctx: &ReaderContext, record: &Value) {
    let Some(record_type) = record.get("type").and_then(Value::as_str) else {
        return;
    };
    match record_type {
        "response" => handle_rpc_response(ctx, record),
        "extension_ui_request" => handle_extension_ui_request(&ctx.stdin, record),
        "agent_start" => {
            let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.exited {
                guard.state = AgentState::Working;
            }
        }
        "agent_settled" => {
            {
                let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
                if !guard.exited {
                    guard.state = AgentState::Idle;
                    guard.settled_seq = guard.settled_seq.wrapping_add(1);
                }
            }
            refresh_fork_snapshot(ctx);
        }
        _ => {}
    }
}

fn handle_rpc_response(ctx: &ReaderContext, record: &Value) {
    let Some(req_id) = record.get("id").and_then(Value::as_str) else {
        return;
    };
    let sender = ctx
        .shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pending_responses
        .remove(req_id);
    let Some(tx) = sender else {
        return;
    };
    let success = record
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if success {
        let data = record.get("data").cloned().unwrap_or(Value::Null);
        let _ = tx.send(Ok(data));
    } else {
        let error = record
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("pi command failed")
            .to_string();
        let _ = tx.send(Err(error));
    }
}

fn handle_extension_ui_request(stdin: &Arc<Mutex<Option<ChildStdin>>>, record: &Value) {
    let Some(method) = record.get("method").and_then(Value::as_str) else {
        return;
    };
    // Only interactive dialog methods expect an `extension_ui_response`; fire-and-forget
    // methods (`notify`, `setStatus`, `setWidget`, `setTitle`, `set_editor_text`) do not.
    if !matches!(method, "select" | "confirm" | "input" | "editor") {
        return;
    }
    let Some(id) = record.get("id").and_then(Value::as_str) else {
        return;
    };
    let cancel = json!({
        "type": "extension_ui_response",
        "id": id,
        "cancelled": true,
    });
    if let Ok(line) = serde_json::to_string(&cancel) {
        let _ = write_json_line(stdin, &line);
    }
}

fn refresh_fork_snapshot(ctx: &ReaderContext) {
    let identity = ctx
        .fork_identity
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let Some(ForkIdentity {
        fork_id,
        fork_path: Some(fork_path),
    }) = identity
    else {
        return;
    };
    if let Some(snapshot) = SessionSnapshot::from_path(&fork_path) {
        let _ = ctx.ledger.update_fork_snapshot(HARNESS, &fork_id, snapshot);
    }
}

fn exit_error_message(stderr: &StderrBuffer) -> String {
    let tail = stderr.tail();
    if tail.is_empty() {
        "pi process exited unexpectedly".to_string()
    } else {
        format!("pi exited: {tail}")
    }
}

pub(super) fn encode_pi_cwd(cwd: &Path) -> String {
    let raw = cwd.to_string_lossy();
    let stripped = raw.trim_start_matches(['/', '\\']);
    let encoded: String = stripped
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{encoded}--")
}

fn matching_session_dirs(sessions_root: &Path, scope: &ReviewScope) -> Vec<PathBuf> {
    let mut exact_names = HashSet::new();
    let mut root_prefixes = Vec::new();

    for root in &scope.roots {
        collect_encoded_root(root, &mut exact_names, &mut root_prefixes);
        if let Ok(canonical) = root.canonicalize() {
            if canonical != *root {
                collect_encoded_root(&canonical, &mut exact_names, &mut root_prefixes);
            }
        }
    }
    if let Some(parent) = &scope.parent_workspace {
        exact_names.insert(encode_pi_cwd(parent));
        if let Ok(canonical) = parent.canonicalize() {
            exact_names.insert(encode_pi_cwd(&canonical));
        }
    }

    let Ok(entries) = fs::read_dir(sessions_root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        let matches_exact = exact_names.contains(&name);
        let matches_subdir = name.ends_with("--")
            && root_prefixes
                .iter()
                .any(|prefix| name.starts_with(prefix.as_str()));
        if matches_exact || matches_subdir {
            dirs.push(path);
        }
    }
    dirs
}

fn collect_encoded_root(
    root: &Path,
    exact_names: &mut HashSet<String>,
    root_prefixes: &mut Vec<String>,
) {
    let encoded = encode_pi_cwd(root);
    if let Some(stem) = encoded.strip_suffix("--") {
        let prefix = format!("{stem}-");
        if !root_prefixes.contains(&prefix) {
            root_prefixes.push(prefix);
        }
    }
    exact_names.insert(encoded);
}

fn list_jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .collect()
}

fn parse_pi_session_file(path: &Path) -> Option<PiSessionMeta> {
    let metadata = fs::metadata(path).ok()?;
    let updated_at = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let snapshot = SessionSnapshot::from_path(path);

    let mut id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut session_name: Option<String> = None;
    let mut first_user_message: Option<String> = None;

    scan_jsonl_head_and_tail(path, HEAD_SCAN_LIMIT, TAIL_SCAN_LIMIT, |line| {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(entry_type) = entry.get("type").and_then(Value::as_str) else {
            return;
        };
        match entry_type {
            "session" if id.is_none() => {
                id = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                cwd = entry
                    .get("cwd")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
            }
            "session_info" => {
                session_name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|name| collapse_whitespace(name, SUMMARY_MAX_CHARS));
            }
            "message" if first_user_message.is_none() => {
                if let Some(text) = extract_user_message_text(&entry) {
                    first_user_message = Some(collapse_whitespace(&text, SUMMARY_MAX_CHARS));
                }
            }
            _ => {}
        }
    })
    .ok()?;

    let id = id?;
    let cwd = cwd?;
    let summary = session_name
        .or(first_user_message)
        .unwrap_or_else(|| "(empty session)".to_string());

    Some(PiSessionMeta {
        id,
        cwd,
        path: path.to_path_buf(),
        summary,
        updated_at,
        snapshot,
    })
}

fn extract_user_message_text(entry: &Value) -> Option<String> {
    let message = entry.get("message")?;
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let content = message.get("content")?;
    if let Some(text) = content.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    let parts = content.as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join(" "))
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}
