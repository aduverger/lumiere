//! Forked headless Codex agent host driven over `codex app-server --stdio` JSON-RPC 2.0.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{json, Value};

use super::fork_ledger::{
    AttachPlan, ForkLedger, ForkLock, ForkRecord, LedgerSnapshot, SessionSnapshot,
};
use super::headless::{
    collapse_whitespace, exit_error_message, expand_tilde, find_binary_on_path,
    has_no_shell_metacharacters, is_allowed_lumiere_thread_argv, is_allowed_lumiere_thread_command,
    read_lf_line, shutdown_child, write_json_line, StderrBuffer, StderrCollector, SHUTDOWN_GRACE,
};
use super::{
    rank_targets, AgentHost, AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus,
    HeadlessPermissions, KnownAgent, ReviewScope, ScopeMatch, SessionTargetInfo,
};

const HARNESS: &str = "codex";
const NEW_SESSION_ID: &str = "new";
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_OP_TIMEOUT: Duration = Duration::from_secs(15);
const TURN_START_TIMEOUT: Duration = Duration::from_secs(10);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(2);
const HEAD_SCAN_LIMIT: usize = 128 * 1024;
const MAX_SCAN_DEPTH: usize = 4;
const SUMMARY_MAX_CHARS: usize = 80;

#[derive(Clone, Debug)]
struct CodexSessionMeta {
    id: String,
    cwd: PathBuf,
    summary: String,
    updated_at: u64,
    snapshot: Option<SessionSnapshot>,
}

struct CodexSessionShared {
    state: AgentState,
    exited: bool,
    detaching: bool,
    turn_in_flight: bool,
    active_turn_id: Option<String>,
    completed_before_ack: Option<String>,
    queued_turn_start_id: Option<u64>,
    queued_prompts: VecDeque<String>,
    pending_rpc: HashMap<u64, Sender<Result<Value, String>>>,
    interrupt_waiter: Option<Sender<()>>,
}

impl CodexSessionShared {
    fn new() -> Self {
        Self {
            state: AgentState::Idle,
            exited: false,
            detaching: false,
            turn_in_flight: false,
            active_turn_id: None,
            completed_before_ack: None,
            queued_turn_start_id: None,
            queued_prompts: VecDeque::new(),
            pending_rpc: HashMap::new(),
            interrupt_waiter: None,
        }
    }
}

#[derive(Clone)]
struct RpcHandle {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<CodexSessionShared>>,
    stderr: StderrBuffer,
    next_req_id: Arc<AtomicU64>,
}

impl RpcHandle {
    fn call(&self, method: &str, params: &Value, timeout: Duration) -> Result<Value, String> {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&payload).map_err(|err| err.to_string())?;

        let (tx, rx) = mpsc::channel();
        {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.exited {
                return Err(exit_error_message(HARNESS, &self.stderr));
            }
            guard.pending_rpc.insert(req_id, tx);
        }

        if let Err(err) = write_json_line(&self.stdin, &line, HARNESS, &self.stderr) {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending_rpc.remove(&req_id);
            guard.exited = true;
            if !guard.detaching {
                guard.state = AgentState::Error;
            }
            return Err(err);
        }

        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending_rpc
                    .remove(&req_id);
                Err(format!("codex did not respond to {method} in time"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(exit_error_message(HARNESS, &self.stderr))
            }
        }
    }

    fn notify(&self, method: &str, params: &Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&payload).map_err(|err| err.to_string())?;
        write_json_line(&self.stdin, &line, HARNESS, &self.stderr)
    }

    fn current_state(&self) -> AgentState {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.exited {
            AgentState::Error
        } else {
            shared.state.clone()
        }
    }
}

#[derive(Clone, Debug)]
struct ForkIdentity {
    fork_id: String,
    fork_path: Option<PathBuf>,
}

struct ReaderContext {
    rpc: RpcHandle,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    fork_identity: Arc<Mutex<Option<ForkIdentity>>>,
    lumiere_exe: Option<PathBuf>,
}

struct RunningCodexProcess {
    child: Child,
    rpc: RpcHandle,
    stderr: StderrCollector,
    reader_handle: Option<thread::JoinHandle<()>>,
    fork_identity: Arc<Mutex<Option<ForkIdentity>>>,
}

impl RunningCodexProcess {
    fn spawn(
        cmd: &mut Command,
        permissions: HeadlessPermissions,
        ledger: ForkLedger,
    ) -> Result<Self, String> {
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("cannot start codex: {err}"))?;
        let Some(stdin) = child.stdin.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("codex started without stdin pipe".to_string());
        };
        let Some(stdout) = child.stdout.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("codex started without stdout pipe".to_string());
        };
        let Some(stderr_pipe) = child.stderr.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("codex started without stderr pipe".to_string());
        };

        let stderr = StderrCollector::spawn(stderr_pipe);
        let rpc = RpcHandle {
            stdin: Arc::new(Mutex::new(Some(stdin))),
            shared: Arc::new(Mutex::new(CodexSessionShared::new())),
            stderr: stderr.buffer(),
            next_req_id: Arc::new(AtomicU64::new(1)),
        };
        let fork_identity = Arc::new(Mutex::new(None));
        let lumiere_exe = std::env::current_exe().ok();
        let reader_handle = spawn_stdout_reader(
            stdout,
            ReaderContext {
                rpc: rpc.clone(),
                permissions,
                ledger,
                fork_identity: Arc::clone(&fork_identity),
                lumiere_exe,
            },
        );
        Ok(Self {
            child,
            rpc,
            stderr,
            reader_handle: Some(reader_handle),
            fork_identity,
        })
    }

    fn shutdown(mut self) {
        {
            let mut shared = self
                .rpc
                .shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            shared.detaching = true;
            shared.queued_prompts.clear();
            shared.queued_turn_start_id = None;
            for (_, tx) in shared.pending_rpc.drain() {
                let _ = tx.send(Err("codex session detached".to_string()));
            }
        }
        self.rpc
            .stdin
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

enum AttachMode {
    New {
        work_dir: PathBuf,
    },
    Fork {
        parent_id: String,
        work_dir: PathBuf,
    },
    Resume {
        fork_id: String,
        work_dir: PathBuf,
        lock: ForkLock,
    },
}

impl AttachMode {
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

struct AttachSpec {
    mode: AttachMode,
    parent_id: Option<String>,
    parent_snapshot: Option<SessionSnapshot>,
    summary: String,
}

struct ActiveCodexSession {
    fork_id: String,
    parent_id: Option<String>,
    fork_path: Option<PathBuf>,
    cwd: PathBuf,
    summary: String,
    process: RunningCodexProcess,
    fork_lock: ForkLock,
}

pub(super) struct CodexAppServerHost {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    codex_home_override: Option<PathBuf>,
    active: Mutex<Option<ActiveCodexSession>>,
}

impl CodexAppServerHost {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        Some(Self {
            binary,
            permissions,
            ledger,
            codex_home_override: None,
            active: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
        codex_home_override: Option<PathBuf>,
    ) -> Self {
        Self {
            binary,
            permissions,
            ledger: ForkLedger::in_state_dir(state_dir),
            codex_home_override,
            active: Mutex::new(None),
        }
    }

    fn effective_codex_home(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.codex_home_override {
            return Some(dir.clone());
        }
        if let Some(env_dir) = std::env::var("CODEX_HOME").ok().filter(|v| !v.is_empty()) {
            return Some(expand_tilde(&env_dir));
        }
        dirs::home_dir().map(|home| home.join(".codex"))
    }

    fn scan_sessions(
        &self,
        scope: Option<&ReviewScope>,
        id_hint: Option<&str>,
    ) -> Vec<(Option<ScopeMatch>, CodexSessionMeta)> {
        let Some(codex_home) = self.effective_codex_home() else {
            return Vec::new();
        };
        let names = load_session_index_names(&codex_home.join("session_index.jsonl"));
        let mut files = Vec::new();
        collect_jsonl_files(&codex_home.join("sessions"), 0, &mut files);

        let mut sessions = Vec::new();
        let mut seen_ids = HashSet::new();
        for path in files {
            let Some((tier, meta)) = parse_codex_session_file(&path, &names, scope, id_hint) else {
                continue;
            };
            if seen_ids.insert(meta.id.clone()) {
                sessions.push((tier, meta));
            }
        }
        sessions
    }

    fn scan_sessions_for_scope(&self, scope: &ReviewScope) -> Vec<(ScopeMatch, CodexSessionMeta)> {
        self.scan_sessions(Some(scope), None)
            .into_iter()
            .filter_map(|(tier, meta)| Some((tier?, meta)))
            .collect()
    }

    fn find_session_meta(&self, hint: &str) -> Option<CodexSessionMeta> {
        let hint_path = Path::new(hint);
        if hint_path.is_file() {
            let names = self
                .effective_codex_home()
                .map(|home| load_session_index_names(&home.join("session_index.jsonl")))
                .unwrap_or_default();
            return parse_codex_session_file(hint_path, &names, None, None).map(|(_, meta)| meta);
        }

        let sessions: Vec<CodexSessionMeta> = self
            .scan_sessions(None, Some(hint))
            .into_iter()
            .map(|(_, meta)| meta)
            .collect();
        if let Some(exact) = sessions.iter().find(|meta| meta.id == hint) {
            return Some(exact.clone());
        }
        if hint.len() < 6 {
            return None;
        }
        let mut matches = sessions
            .into_iter()
            .filter(|meta| meta.id.starts_with(hint));
        let first = matches.next()?;
        if matches.next().is_some() {
            None
        } else {
            Some(first)
        }
    }

    fn plan_attach(&self, id: &str, scope: &ReviewScope) -> Result<AttachSpec, String> {
        let default_work_dir = scope
            .roots
            .first()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        if id == NEW_SESSION_ID {
            return Ok(AttachSpec {
                mode: AttachMode::New {
                    work_dir: default_work_dir,
                },
                parent_id: None,
                parent_snapshot: None,
                summary: "New codex session".to_string(),
            });
        }

        let meta = self
            .find_session_meta(id)
            .ok_or_else(|| format!("codex session not found: {id}"))?;
        let work_dir = if meta.cwd.is_dir() {
            meta.cwd.clone()
        } else {
            default_work_dir
        };

        match self
            .ledger
            .plan_attach_session(HARNESS, &meta.id, meta.snapshot)
        {
            AttachPlan::ResumeFork { record, lock } => {
                let has_parent = record.parent_id.is_some();
                Ok(AttachSpec {
                    mode: AttachMode::Resume {
                        fork_id: record.fork_id,
                        work_dir,
                        lock,
                    },
                    parent_id: record.parent_id,
                    parent_snapshot: has_parent.then_some(meta.snapshot).flatten(),
                    summary: meta.summary,
                })
            }
            AttachPlan::ForkParent => Ok(AttachSpec {
                mode: AttachMode::Fork {
                    parent_id: meta.id.clone(),
                    work_dir,
                },
                parent_id: Some(meta.id),
                parent_snapshot: meta.snapshot,
                summary: meta.summary,
            }),
        }
    }

    fn build_command(&self, work_dir: &Path) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["app-server", "--stdio"]);
        if let Some(codex_home) = &self.codex_home_override {
            cmd.env("CODEX_HOME", codex_home);
        }
        if std::env::var_os("LUMIERE_BIN").is_none() {
            if let Ok(exe) = std::env::current_exe() {
                cmd.env("LUMIERE_BIN", exe);
            }
        }
        if work_dir.is_dir() {
            cmd.current_dir(work_dir);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn writable_roots(&self, scope: &ReviewScope) -> Vec<String> {
        let mut roots = Vec::new();
        let mut seen = HashSet::new();
        let state_dir = self.ledger.state_dir();
        let _ = fs::create_dir_all(state_dir);
        push_writable_root(state_dir, &mut seen, &mut roots);
        for root in &scope.roots {
            if root.is_dir() {
                push_writable_root(root, &mut seen, &mut roots);
            }
        }
        roots
    }

    fn open_thread(
        &self,
        rpc: &RpcHandle,
        mode: &AttachMode,
        scope: &ReviewScope,
    ) -> Result<Value, String> {
        let work_dir = mode.work_dir().display().to_string();
        let (approval_policy, sandbox) = match self.permissions {
            HeadlessPermissions::Auto => ("never", "workspace-write"),
            HeadlessPermissions::ReadOnly => ("on-request", "read-only"),
        };

        let mut params = json!({
            "cwd": work_dir,
            "approvalPolicy": approval_policy,
            "sandbox": sandbox,
            "approvalsReviewer": "user",
        });
        if self.permissions == HeadlessPermissions::Auto {
            let writable_roots = self.writable_roots(scope);
            if !writable_roots.is_empty() {
                params["config"] = json!({
                    "sandbox_workspace_write.writable_roots": writable_roots,
                });
            }
        }

        let method = match mode {
            AttachMode::New { .. } => "thread/start",
            AttachMode::Fork { parent_id, .. } => {
                params["threadId"] = Value::String(parent_id.clone());
                "thread/fork"
            }
            AttachMode::Resume { fork_id, .. } => {
                params["threadId"] = Value::String(fork_id.clone());
                "thread/resume"
            }
        };
        rpc.call(method, &params, SESSION_OP_TIMEOUT)
            .map_err(|err| format!("codex {method} failed: {err}"))
    }

    fn spawn_and_attach(
        &self,
        spec: AttachSpec,
        scope: &ReviewScope,
    ) -> Result<ActiveCodexSession, String> {
        let work_dir = spec.mode.work_dir().to_path_buf();
        let mut cmd = self.build_command(&work_dir);
        let proc = RunningCodexProcess::spawn(&mut cmd, self.permissions, self.ledger.clone())?;
        if let Err(err) = initialize_app_server(&proc.rpc) {
            proc.shutdown();
            return Err(format!("codex failed to initialize: {err}"));
        }

        let response = match self.open_thread(&proc.rpc, &spec.mode, scope) {
            Ok(resp) => resp,
            Err(err) => {
                proc.shutdown();
                return Err(err);
            }
        };
        let (fork_id, fork_path, summary) = match extract_thread_info(&response, spec.summary) {
            Ok(info) => info,
            Err(err) => {
                proc.shutdown();
                return Err(err);
            }
        };

        let existing_lock = spec.mode.into_lock();
        let fork_lock = match existing_lock {
            Some(lock) => lock,
            None => match self.ledger.try_lock_fork(HARNESS, &fork_id) {
                Ok(Some(lock)) => lock,
                Ok(None) => {
                    proc.shutdown();
                    return Err(format!(
                        "codex session {fork_id} is locked by another Lumiere"
                    ));
                }
                Err(err) => {
                    proc.shutdown();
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
            proc.shutdown();
            drop(fork_lock);
            return Err(err);
        }

        Ok(ActiveCodexSession {
            fork_id,
            parent_id: spec.parent_id,
            fork_path,
            cwd: work_dir,
            summary,
            process: proc,
            fork_lock,
        })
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

    fn teardown_session(&self, session: ActiveCodexSession) {
        let interrupt_info = {
            let mut guard = session
                .process
                .rpc
                .shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.detaching = true;
            guard.queued_prompts.clear();
            guard.queued_turn_start_id = None;
            if !guard.exited {
                guard.active_turn_id.clone().map(|turn_id| {
                    let (tx, rx) = mpsc::channel();
                    guard.interrupt_waiter = Some(tx);
                    (turn_id, rx)
                })
            } else {
                None
            }
        };
        if let Some((turn_id, rx)) = interrupt_info {
            let _ = session.process.rpc.call(
                "turn/interrupt",
                &json!({
                    "threadId": session.fork_id,
                    "turnId": turn_id,
                }),
                INTERRUPT_TIMEOUT,
            );
            let _ = rx.recv_timeout(INTERRUPT_TIMEOUT);
        }

        session.process.shutdown();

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
}

impl Drop for CodexAppServerHost {
    fn drop(&mut self) {
        self.detach_active_session();
    }
}

impl AgentHost for CodexAppServerHost {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        HARNESS
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let scanned = self.scan_sessions_for_scope(scope);
        let ledger = self.ledger.snapshot();
        let visible_ids: HashSet<&str> = scanned.iter().map(|(_, m)| m.id.as_str()).collect();

        let ranked = rank_targets(scanned.iter().filter_map(|(tier, meta)| {
            if ledger.is_owned_child_fork(HARNESS, &meta.id, meta.snapshot, &visible_ids) {
                return None;
            }
            Some((
                (*tier, meta.updated_at),
                session_target_from_meta(meta, &ledger),
            ))
        }));

        let new_cwd = scope.roots.first().cloned().unwrap_or_default();
        let mut targets = Vec::with_capacity(ranked.len() + 1);
        targets.push(new_codex_session_target(new_cwd));
        targets.extend(ranked);
        targets
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if target_hint == NEW_SESSION_ID {
            let cwd = std::env::current_dir().unwrap_or_default();
            return Some(new_codex_session_target(cwd));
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

        let meta = self.find_session_meta(target_hint)?;
        let ledger = self.ledger.snapshot();
        Some(session_target_from_meta(&meta, &ledger))
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let session = active.as_ref()?;
        if session.fork_id != id {
            return None;
        }
        Some(AgentStatus::known(
            KnownAgent::Codex,
            session.process.rpc.current_state(),
        ))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let (rpc, thread_id, fork_identity) = {
            let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(session) = active.as_ref().filter(|s| s.fork_id == id) else {
                return Err("codex session is not attached".to_string());
            };
            (
                session.process.rpc.clone(),
                session.fork_id.clone(),
                Arc::clone(&session.process.fork_identity),
            )
        };

        {
            let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.exited {
                return Err(exit_error_message(HARNESS, &rpc.stderr));
            }
            if guard.turn_in_flight {
                guard.queued_prompts.push_back(message.to_string());
                guard.state = AgentState::Working;
                return Ok(());
            }
            guard.turn_in_flight = true;
            guard.active_turn_id = None;
            guard.completed_before_ack = None;
            guard.state = AgentState::Working;
        }

        let response = rpc.call(
            "turn/start",
            &turn_start_params(&thread_id, message),
            TURN_START_TIMEOUT,
        );
        match response {
            Ok(result) => {
                let turn_id = result
                    .get("turn")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let early_status = {
                    let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
                    if guard.turn_in_flight && guard.active_turn_id.is_none() {
                        guard.active_turn_id = turn_id;
                    }
                    guard.completed_before_ack.take()
                };
                if let Some(status) = early_status {
                    finalize_turn_completion(&rpc, &self.ledger, &fork_identity, &status);
                }
                Ok(())
            }
            Err(err) => {
                let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
                guard.turn_in_flight = false;
                guard.active_turn_id = None;
                guard.completed_before_ack = None;
                guard.state = if guard.exited {
                    AgentState::Error
                } else {
                    AgentState::Idle
                };
                Err(err)
            }
        }
    }

    fn attach_agent(&self, id: &str, scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        self.detach_active_session();
        let spec = self.plan_attach(id, scope)?;
        let session = self.spawn_and_attach(spec, scope)?;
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

fn initialize_app_server(rpc: &RpcHandle) -> Result<(), String> {
    rpc.call(
        "initialize",
        &json!({
            "clientInfo": {
                "name": "lumiere",
                "version": env!("CARGO_PKG_VERSION"),
            },
        }),
        INIT_TIMEOUT,
    )?;
    rpc.notify("initialized", &json!({}))
}

fn turn_start_params(thread_id: &str, message: &str) -> Value {
    json!({
        "threadId": thread_id,
        "input": [
            {
                "type": "text",
                "text": message,
            }
        ],
    })
}

fn extract_thread_info(
    response: &Value,
    fallback_summary: String,
) -> Result<(String, Option<PathBuf>, String), String> {
    let thread = response
        .get("thread")
        .ok_or_else(|| "codex thread response did not include thread object".to_string())?;
    let fork_id = thread
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| "codex thread response did not include thread.id".to_string())?;
    let fork_path = thread
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let summary = thread
        .get("name")
        .and_then(Value::as_str)
        .map(|s| collapse_whitespace(s, SUMMARY_MAX_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_summary);
    Ok((fork_id, fork_path, summary))
}

fn push_writable_root(path: &Path, seen: &mut HashSet<PathBuf>, out: &mut Vec<String>) {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if seen.insert(canonical.clone()) {
        out.push(canonical.display().to_string());
    }
}

fn new_codex_session_target(cwd: PathBuf) -> AgentTarget {
    AgentTarget {
        id: NEW_SESSION_ID.to_string(),
        location: "+ New codex session".to_string(),
        cwd,
        status: AgentStatus::known(KnownAgent::Codex, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "+ New codex session".to_string(),
            updated_at: None,
            is_new: true,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    }
}

fn session_target_from_meta(meta: &CodexSessionMeta, ledger: &LedgerSnapshot) -> AgentTarget {
    let (fork_status, _) = ledger.classify_parent(HARNESS, &meta.id, meta.snapshot);
    AgentTarget {
        id: meta.id.clone(),
        location: meta.summary.clone(),
        cwd: meta.cwd.clone(),
        status: AgentStatus::known(KnownAgent::Codex, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: meta.summary.clone(),
            updated_at: Some(meta.updated_at),
            is_new: false,
            fork_status,
            parent_id: None,
        }),
    }
}

fn active_session_target(session: &ActiveCodexSession) -> AgentTarget {
    AgentTarget {
        id: session.fork_id.clone(),
        location: session.summary.clone(),
        cwd: session.cwd.clone(),
        status: AgentStatus::known(KnownAgent::Codex, session.process.rpc.current_state()),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: session.summary.clone(),
            updated_at: None,
            is_new: false,
            fork_status: ForkStatus::ResumableFork,
            parent_id: session.parent_id.clone(),
        }),
    }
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

        {
            let mut guard = ctx
                .rpc
                .shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.exited = true;
            guard.turn_in_flight = false;
            guard.active_turn_id = None;
            guard.completed_before_ack = None;
            guard.queued_turn_start_id = None;
            guard.queued_prompts.clear();
            if let Some(tx) = guard.interrupt_waiter.take() {
                let _ = tx.send(());
            }
            if !guard.detaching {
                guard.state = AgentState::Error;
            }
        }
        let error_msg = exit_error_message(HARNESS, &ctx.rpc.stderr);
        let pending: Vec<_> = ctx
            .rpc
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_rpc
            .drain()
            .collect();
        for (_, tx) in pending {
            let _ = tx.send(Err(error_msg.clone()));
        }
    })
}

fn handle_stdout_record(ctx: &ReaderContext, record: &Value) {
    let method = record.get("method").and_then(Value::as_str);
    let has_id = record.get("id").is_some_and(|id| !id.is_null());

    match (method, has_id) {
        (Some(method), true) => handle_server_request(ctx, method, record),
        (Some(method), false) => handle_server_notification(ctx, method, record.get("params")),
        (None, true) => handle_rpc_response(ctx, record),
        (None, false) => {}
    }
}

fn handle_server_request(ctx: &ReaderContext, method: &str, record: &Value) {
    let Some(id) = record.get("id") else {
        return;
    };
    let params = record.get("params");
    let response = match build_server_request_result(
        method,
        params,
        ctx.permissions,
        ctx.lumiere_exe.as_deref(),
    ) {
        Some(result) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
        None => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("unsupported client method: {method}"),
            },
        }),
    };
    if let Ok(line) = serde_json::to_string(&response) {
        let _ = write_json_line(&ctx.rpc.stdin, &line, HARNESS, &ctx.rpc.stderr);
    }
}

fn build_server_request_result(
    method: &str,
    params: Option<&Value>,
    permissions: HeadlessPermissions,
    lumiere_exe: Option<&Path>,
) -> Option<Value> {
    match method {
        "item/commandExecution/requestApproval" => {
            let allow = match permissions {
                HeadlessPermissions::Auto => true,
                HeadlessPermissions::ReadOnly => params
                    .and_then(|p| p.get("command"))
                    .and_then(Value::as_str)
                    .is_some_and(|cmd| is_allowed_codex_command_str(cmd, lumiere_exe)),
            };
            Some(json!({ "decision": if allow { "accept" } else { "decline" } }))
        }
        "execCommandApproval" => {
            let allow = match permissions {
                HeadlessPermissions::Auto => true,
                HeadlessPermissions::ReadOnly => params
                    .and_then(|p| p.get("command"))
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter()
                            .map(|item| item.as_str().map(ToString::to_string))
                            .collect::<Option<Vec<_>>>()
                    })
                    .is_some_and(|argv| is_allowed_codex_command_argv(&argv, lumiere_exe)),
            };
            Some(json!({ "decision": if allow { "approved" } else { "denied" } }))
        }
        "item/fileChange/requestApproval" => {
            let decision = match permissions {
                HeadlessPermissions::Auto => "accept",
                HeadlessPermissions::ReadOnly => "decline",
            };
            Some(json!({ "decision": decision }))
        }
        "applyPatchApproval" => {
            let decision = match permissions {
                HeadlessPermissions::Auto => "approved",
                HeadlessPermissions::ReadOnly => "denied",
            };
            Some(json!({ "decision": decision }))
        }
        "item/permissions/requestApproval" => {
            let granted = match permissions {
                HeadlessPermissions::Auto => params
                    .and_then(|p| p.get("permissions"))
                    .cloned()
                    .unwrap_or_else(|| json!({})),
                HeadlessPermissions::ReadOnly => json!({}),
            };
            Some(json!({ "permissions": granted }))
        }
        "item/tool/requestUserInput" => Some(json!({ "answers": {} })),
        "mcpServer/elicitation/request" => Some(json!({ "action": "decline" })),
        _ => None,
    }
}

fn handle_server_notification(ctx: &ReaderContext, method: &str, params: Option<&Value>) {
    match method {
        "turn/started" => {
            let turn_id = params
                .and_then(|p| p.get("turn"))
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let mut guard = ctx
                .rpc
                .shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !guard.exited && !guard.detaching {
                guard.turn_in_flight = true;
                if turn_id.is_some() {
                    guard.active_turn_id = turn_id;
                }
                guard.state = AgentState::Working;
            }
        }
        "turn/completed" => {
            let status = params
                .and_then(|p| p.get("turn"))
                .and_then(|t| t.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let defer_to_ack = {
                let mut guard = ctx
                    .rpc
                    .shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !guard.detaching
                    && guard.turn_in_flight
                    && guard.active_turn_id.is_none()
                    && guard.queued_turn_start_id.is_none()
                {
                    guard.completed_before_ack = Some(status.to_string());
                    true
                } else {
                    false
                }
            };
            if !defer_to_ack {
                finalize_turn_completion(&ctx.rpc, &ctx.ledger, &ctx.fork_identity, status);
            }
        }
        "error" => {
            let will_retry = params
                .and_then(|p| p.get("willRetry"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !will_retry {
                let mut guard = ctx
                    .rpc
                    .shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !guard.exited && !guard.detaching && !guard.turn_in_flight {
                    guard.state = AgentState::Error;
                }
            }
        }
        "thread/status/changed" => {
            let status_type = params
                .and_then(|p| p.get("status"))
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str);
            if status_type == Some("systemError") {
                let mut guard = ctx
                    .rpc
                    .shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !guard.exited && !guard.detaching {
                    guard.state = AgentState::Error;
                }
            }
        }
        _ => {}
    }
}

fn handle_rpc_response(ctx: &ReaderContext, record: &Value) {
    let Some(req_id) = record.get("id").and_then(Value::as_u64) else {
        return;
    };

    let (rpc_sender, is_queued_turn_start) = {
        let mut guard = ctx
            .rpc
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let sender = guard.pending_rpc.remove(&req_id);
        let queued = guard.queued_turn_start_id == Some(req_id);
        if queued {
            guard.queued_turn_start_id = None;
        }
        (sender, queued)
    };

    if let Some(tx) = rpc_sender {
        let _ = tx.send(extract_rpc_result(record));
        return;
    }
    if is_queued_turn_start {
        match extract_rpc_result(record) {
            Ok(result) => {
                let turn_id = result
                    .get("turn")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let mut guard = ctx
                    .rpc
                    .shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if guard.turn_in_flight && guard.active_turn_id.is_none() {
                    guard.active_turn_id = turn_id;
                }
            }
            Err(_) => {
                let mut guard = ctx
                    .rpc
                    .shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard.turn_in_flight = false;
                guard.active_turn_id = None;
                guard.queued_prompts.clear();
                if !guard.detaching {
                    guard.state = AgentState::Error;
                }
            }
        }
    }
}

fn finalize_turn_completion(
    rpc: &RpcHandle,
    ledger: &ForkLedger,
    fork_identity: &Arc<Mutex<Option<ForkIdentity>>>,
    status: &str,
) {
    let identity = fork_identity
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();

    let next_dispatch = {
        let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.exited || guard.detaching {
            guard.turn_in_flight = false;
            guard.active_turn_id = None;
            guard.queued_prompts.clear();
            if !guard.exited {
                guard.state = AgentState::Idle;
            }
            if let Some(tx) = guard.interrupt_waiter.take() {
                let _ = tx.send(());
            }
            return;
        }
        if status == "failed" {
            guard.turn_in_flight = false;
            guard.active_turn_id = None;
            guard.queued_prompts.clear();
            guard.state = AgentState::Error;
            None
        } else if status != "completed" {
            guard.turn_in_flight = false;
            guard.active_turn_id = None;
            guard.queued_prompts.clear();
            guard.state = AgentState::Idle;
            None
        } else if let (Some(next_msg), Some(id_info)) =
            (guard.queued_prompts.pop_front(), &identity)
        {
            let next_id = rpc.next_req_id.fetch_add(1, Ordering::Relaxed);
            guard.turn_in_flight = true;
            guard.active_turn_id = None;
            guard.queued_turn_start_id = Some(next_id);
            guard.state = AgentState::Working;
            Some((next_id, id_info.fork_id.clone(), next_msg))
        } else {
            guard.turn_in_flight = false;
            guard.active_turn_id = None;
            guard.state = AgentState::Idle;
            None
        }
    };

    if let Some((next_id, thread_id, message)) = next_dispatch {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": next_id,
            "method": "turn/start",
            "params": turn_start_params(&thread_id, &message),
        });
        let sent = serde_json::to_string(&payload)
            .is_ok_and(|line| write_json_line(&rpc.stdin, &line, HARNESS, &rpc.stderr).is_ok());
        if !sent {
            let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.turn_in_flight = false;
            guard.active_turn_id = None;
            guard.queued_turn_start_id = None;
            guard.queued_prompts.clear();
            guard.state = AgentState::Error;
        }
    } else if let Some(ForkIdentity {
        fork_id,
        fork_path: Some(fork_path),
    }) = identity
    {
        if let Some(snapshot) = SessionSnapshot::from_path(&fork_path) {
            let _ = ledger.update_fork_snapshot(HARNESS, &fork_id, snapshot);
        }
    }
}

fn extract_rpc_result(record: &Value) -> Result<Value, String> {
    if let Some(error) = record.get("error").filter(|v| !v.is_null()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("codex RPC error")
            .to_string();
        return Err(message);
    }
    Ok(record.get("result").cloned().unwrap_or(Value::Null))
}

fn load_session_index_names(index_path: &Path) -> HashMap<String, String> {
    let Ok(file) = File::open(index_path) else {
        return HashMap::new();
    };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut names = HashMap::new();
    while let Ok(Some(line)) = read_lf_line(&mut reader, &mut buf) {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = entry
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(name) = entry
            .get("thread_name")
            .and_then(Value::as_str)
            .map(|raw| collapse_whitespace(raw, SUMMARY_MAX_CHARS))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        names.insert(id.to_string(), name);
    }
    names
}

fn collect_jsonl_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_jsonl_files(&path, depth + 1, out);
        } else if file_type.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
        {
            out.push(path);
        }
    }
}

fn parse_codex_session_file(
    path: &Path,
    index_names: &HashMap<String, String>,
    scope: Option<&ReviewScope>,
    id_hint: Option<&str>,
) -> Option<(Option<ScopeMatch>, CodexSessionMeta)> {
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let updated_at = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let snapshot = SessionSnapshot::from_path(path);

    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut scanned = 0usize;
    let mut id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut scope_match: Option<ScopeMatch> = None;
    let mut event_user_message: Option<String> = None;
    let mut response_user_message: Option<String> = None;

    while scanned < HEAD_SCAN_LIMIT {
        let Ok(Some(line)) = read_lf_line(&mut reader, &mut buf) else {
            break;
        };
        scanned += buf.len() + 1;
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(entry_type) = entry.get("type").and_then(Value::as_str) else {
            continue;
        };
        let payload = entry.get("payload");
        match entry_type {
            "session_meta" if id.is_none() => {
                let meta = payload?;
                if is_subagent_session_meta(meta) {
                    return None;
                }
                let parsed_id = meta
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())?
                    .to_string();
                if let Some(hint) = id_hint {
                    let matches_hint =
                        parsed_id == hint || (hint.len() >= 6 && parsed_id.starts_with(hint));
                    if !matches_hint {
                        return None;
                    }
                }
                let parsed_cwd = meta
                    .get("cwd")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)?;
                if let Some(review_scope) = scope {
                    scope_match = Some(review_scope.match_cwd(&parsed_cwd)?);
                }
                let indexed = index_names.contains_key(&parsed_id);
                id = Some(parsed_id);
                cwd = Some(parsed_cwd);
                if indexed {
                    break;
                }
            }
            "event_msg" if event_user_message.is_none() => {
                if let Some(text) = payload.and_then(extract_event_user_message) {
                    event_user_message = Some(collapse_whitespace(&text, SUMMARY_MAX_CHARS));
                    if id.is_some() {
                        break;
                    }
                }
            }
            "response_item" if response_user_message.is_none() => {
                if let Some(text) = payload.and_then(extract_response_user_message) {
                    response_user_message = Some(collapse_whitespace(&text, SUMMARY_MAX_CHARS));
                }
            }
            _ => {}
        }
    }

    let id = id?;
    let cwd = cwd?;
    let summary = index_names
        .get(&id)
        .cloned()
        .or(event_user_message)
        .or(response_user_message)
        .unwrap_or_else(|| "(empty session)".to_string());

    Some((
        scope_match,
        CodexSessionMeta {
            id,
            cwd,
            summary,
            updated_at,
            snapshot,
        },
    ))
}

fn is_allowed_codex_command_str(raw_command: &str, lumiere_exe: Option<&Path>) -> bool {
    if !has_no_shell_metacharacters(raw_command) {
        return false;
    }
    let Some(argv) = shlex::split(raw_command) else {
        return false;
    };
    is_allowed_codex_command_argv(&argv, lumiere_exe)
}

fn is_allowed_codex_command_argv(argv: &[String], lumiere_exe: Option<&Path>) -> bool {
    if is_allowed_lumiere_thread_argv(argv, lumiere_exe) {
        return true;
    }
    if argv.len() == 3
        && is_posix_shell_binary(&argv[0])
        && matches!(argv[1].as_str(), "-c" | "-lc")
    {
        return is_allowed_lumiere_thread_command(&argv[2], lumiere_exe);
    }
    false
}

fn is_posix_shell_binary(arg0: &str) -> bool {
    if !arg0.contains('/') {
        return matches!(arg0, "sh" | "bash" | "zsh" | "dash");
    }
    let path = Path::new(arg0);
    if !path.is_absolute() {
        return false;
    }
    let Some(base) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !matches!(base, "sh" | "bash" | "zsh" | "dash") {
        return false;
    }
    if path.parent().is_some_and(|dir| {
        matches!(
            dir.to_str(),
            Some(
                "/bin"
                    | "/usr/bin"
                    | "/usr/local/bin"
                    | "/opt/homebrew/bin"
                    | "/run/current-system/sw/bin"
            )
        )
    }) {
        return true;
    }
    let Some(resolved) = find_binary_on_path(base) else {
        return false;
    };
    matches!(
        (path.canonicalize(), resolved.canonicalize()),
        (Ok(left), Ok(right)) if left == right
    )
}

fn is_subagent_session_meta(meta: &Value) -> bool {
    let source_is_subagent = meta
        .get("source")
        .and_then(Value::as_object)
        .is_some_and(|obj| obj.contains_key("subAgent") || obj.contains_key("subagent"));
    let has_agent_role = meta
        .get("agent_role")
        .or_else(|| meta.get("agentRole"))
        .and_then(Value::as_str)
        .is_some_and(|role| !role.is_empty());
    source_is_subagent || has_agent_role
}

fn extract_event_user_message(payload: &Value) -> Option<String> {
    if payload.get("type").and_then(Value::as_str) != Some("user_message") {
        return None;
    }
    let text = payload.get("message").and_then(Value::as_str)?.trim();
    (!text.is_empty() && !is_injected_user_wrapper(text)).then(|| text.to_string())
}

fn extract_response_user_message(payload: &Value) -> Option<String> {
    if payload.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    if payload.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let content = payload.get("content")?;
    if let Some(text) = content.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty() && !is_injected_user_wrapper(trimmed))
            .then(|| trimmed.to_string());
    }
    let parts = content.as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter(|part| {
            matches!(
                part.get("type").and_then(Value::as_str),
                Some("input_text" | "text")
            )
        })
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty() && !is_injected_user_wrapper(text))
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join(" "))
    }
}

fn is_injected_user_wrapper(text: &str) -> bool {
    text.starts_with("<environment_context>")
        || text.starts_with("<permissions instructions>")
        || text.starts_with("<INSTRUCTIONS>")
        || text.starts_with("<AGENTS.md")
        || text.starts_with("# AGENTS.md instructions for ")
        || text.starts_with("<turn_aborted>")
}
