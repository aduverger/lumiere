//! Forked headless Claude Code agent host driven over `claude -p --input-format stream-json
//! --output-format stream-json --verbose` bidirectional NDJSON.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::hash::BuildHasher;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::fork_ledger::{
    AttachPlan, ForkLedger, ForkLock, ForkRecord, LedgerSnapshot, SessionSnapshot,
};
use super::headless::{
    collapse_whitespace, exit_error_message, expand_tilde, find_binary_on_path,
    is_allowed_lumiere_thread_command, read_lf_line, scan_jsonl_head_and_tail, shutdown_child,
    write_json_line, StderrBuffer, StderrCollector, SHUTDOWN_GRACE,
};
use super::{
    rank_targets, AgentHost, AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus,
    HeadlessPermissions, KnownAgent, ReviewScope, ScopeMatch, SessionTargetInfo,
};

const HARNESS: &str = "claude";
const NEW_SESSION_ID: &str = "new";
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(2);
const EXIT_READER_WAIT: Duration = Duration::from_millis(150);
const HEAD_SCAN_LIMIT: usize = 128 * 1024;
const TAIL_SCAN_LIMIT: usize = 32 * 1024;
const SUMMARY_MAX_CHARS: usize = 80;
const ENCODED_PREFIX_LIMIT: usize = 200;
const READ_ONLY_TOOLS: &str = "Read,Grep,Glob,Bash";
const READ_ONLY_ALLOWED_TOOLS: &str = "Read,Grep,Glob";
const READ_ONLY_SETTINGS_JSON: &str = r#"{"permissions":{"ask":["Bash"]}}"#;

static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct ClaudeSessionMeta {
    id: String,
    cwd: PathBuf,
    summary: String,
    updated_at: u64,
    snapshot: Option<SessionSnapshot>,
}

#[derive(Clone, Debug, Default)]
struct IndexEntry {
    custom_title: Option<String>,
    summary: Option<String>,
    first_prompt: Option<String>,
    project_path: Option<PathBuf>,
    is_sidechain: bool,
}

#[derive(Clone, Debug)]
struct ForkIdentity {
    fork_id: String,
    cwd: PathBuf,
    fork_path: Option<PathBuf>,
}

struct ClaudeSessionShared {
    state: AgentState,
    exited: bool,
    detaching: bool,
    turn_in_flight: bool,
    last_result_error: Option<String>,
    queued_prompts: VecDeque<String>,
    pending_control: HashMap<String, Sender<Result<Value, String>>>,
    interrupt_waiter: Option<Sender<()>>,
}

impl ClaudeSessionShared {
    fn new() -> Self {
        Self {
            state: AgentState::Idle,
            exited: false,
            detaching: false,
            turn_in_flight: false,
            last_result_error: None,
            queued_prompts: VecDeque::new(),
            pending_control: HashMap::new(),
            interrupt_waiter: None,
        }
    }
}

struct RunningClaudeProcess {
    child: Child,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<ClaudeSessionShared>>,
    stderr: StderrCollector,
    reader_handle: Option<thread::JoinHandle<()>>,
    next_req_id: Arc<AtomicU64>,
    fork_identity: Arc<Mutex<ForkIdentity>>,
}

struct ReaderContext {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<ClaudeSessionShared>>,
    stderr: StderrBuffer,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    projects_root: Option<PathBuf>,
    lumiere_exe: Option<PathBuf>,
    fork_identity: Arc<Mutex<ForkIdentity>>,
}

impl RunningClaudeProcess {
    fn spawn(
        cmd: &mut Command,
        permissions: HeadlessPermissions,
        ledger: ForkLedger,
        projects_root: Option<PathBuf>,
        identity: ForkIdentity,
    ) -> Result<Self, String> {
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("cannot start claude: {err}"))?;
        let Some(stdin) = child.stdin.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("claude started without stdin pipe".to_string());
        };
        let Some(stdout) = child.stdout.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("claude started without stdout pipe".to_string());
        };
        let Some(stderr_pipe) = child.stderr.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("claude started without stderr pipe".to_string());
        };

        let stderr = StderrCollector::spawn(stderr_pipe);
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let shared = Arc::new(Mutex::new(ClaudeSessionShared::new()));
        let fork_identity = Arc::new(Mutex::new(identity));
        let lumiere_exe = std::env::current_exe().ok();
        let reader_handle = spawn_stdout_reader(
            stdout,
            ReaderContext {
                stdin: Arc::clone(&stdin),
                shared: Arc::clone(&shared),
                stderr: stderr.buffer(),
                permissions,
                ledger,
                projects_root,
                lumiere_exe,
                fork_identity: Arc::clone(&fork_identity),
            },
        );
        Ok(Self {
            child,
            stdin,
            shared,
            stderr,
            reader_handle: Some(reader_handle),
            next_req_id: Arc::new(AtomicU64::new(1)),
            fork_identity,
        })
    }

    fn current_state(&self) -> AgentState {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.exited {
            AgentState::Error
        } else {
            shared.state.clone()
        }
    }

    fn send_control_request(&self, subtype: &str, timeout: Duration) -> Result<Value, String> {
        let req_id = format!(
            "lumiere-{}",
            self.next_req_id.fetch_add(1, Ordering::Relaxed)
        );
        let payload = json!({
            "type": "control_request",
            "request_id": req_id,
            "request": { "subtype": subtype },
        });
        let line = serde_json::to_string(&payload).map_err(|err| err.to_string())?;
        let stderr = self.stderr.buffer();

        let (tx, rx) = mpsc::channel();
        {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.exited {
                return Err(claude_exit_error(&guard, &stderr));
            }
            guard.pending_control.insert(req_id.clone(), tx);
        }

        if let Err(err) = write_json_line(&self.stdin, &line, HARNESS, &stderr) {
            let drained = rx.recv_timeout(EXIT_READER_WAIT);
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending_control.remove(&req_id);
            return match drained {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Err(claude_exit_error(&guard, &stderr))
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if guard.exited {
                        Err(claude_exit_error(&guard, &stderr))
                    } else {
                        Err(err)
                    }
                }
            };
        }

        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .pending_control
                    .remove(&req_id);
                Err(format!("claude did not respond to {subtype} in time"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
                Err(claude_exit_error(&guard, &stderr))
            }
        }
    }

    fn shutdown(mut self) -> ForkIdentity {
        let wait_interrupt = {
            let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            shared.detaching = true;
            shared.queued_prompts.clear();
            for (_, tx) in shared.pending_control.drain() {
                let _ = tx.send(Err("claude session detached".to_string()));
            }
            if shared.turn_in_flight && !shared.exited {
                let (tx, rx) = mpsc::channel();
                shared.interrupt_waiter = Some(tx);
                Some(rx)
            } else {
                None
            }
        };

        if let Some(rx) = wait_interrupt {
            let req_id = format!(
                "lumiere-{}",
                self.next_req_id.fetch_add(1, Ordering::Relaxed)
            );
            let interrupt = json!({
                "type": "control_request",
                "request_id": req_id,
                "request": { "subtype": "interrupt" },
            });
            if let Ok(line) = serde_json::to_string(&interrupt) {
                let stderr = self.stderr.buffer();
                if write_json_line(&self.stdin, &line, HARNESS, &stderr).is_ok() {
                    let _ = rx.recv_timeout(INTERRUPT_TIMEOUT);
                }
            }
        }

        self.stdin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        shutdown_child(&mut self.child, SHUTDOWN_GRACE);
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
        self.stderr.join();
        self.fork_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct ActiveClaudeSession {
    fork_id: String,
    parent_id: Option<String>,
    cwd: PathBuf,
    summary: String,
    process: RunningClaudeProcess,
    fork_lock: ForkLock,
}

enum SpawnMode {
    New,
    Fork { parent_id: String },
    Resume,
}

struct AttachSpec {
    mode: SpawnMode,
    fork_id: String,
    work_dir: PathBuf,
    fork_path: Option<PathBuf>,
    fork_lock: ForkLock,
    parent_id: Option<String>,
    parent_snapshot: Option<SessionSnapshot>,
    summary: String,
    extra_dirs: Vec<PathBuf>,
}

pub(super) struct ClaudeStreamHost {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    config_dir_override: Option<PathBuf>,
    active: Mutex<Option<ActiveClaudeSession>>,
}

impl ClaudeStreamHost {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        Some(Self {
            binary,
            permissions,
            ledger,
            config_dir_override: None,
            active: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
        config_dir_override: Option<PathBuf>,
    ) -> Self {
        Self {
            binary,
            permissions,
            ledger: ForkLedger::in_state_dir(state_dir),
            config_dir_override,
            active: Mutex::new(None),
        }
    }

    fn effective_config_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.config_dir_override {
            return Some(dir.clone());
        }
        if let Some(env_dir) = std::env::var("CLAUDE_CONFIG_DIR")
            .ok()
            .filter(|v| !v.is_empty())
        {
            return Some(expand_tilde(&env_dir));
        }
        dirs::home_dir().map(|home| home.join(".claude"))
    }

    fn projects_root(&self) -> Option<PathBuf> {
        self.effective_config_dir().map(|dir| dir.join("projects"))
    }

    fn expected_session_path(&self, work_dir: &Path, session_id: &str) -> Option<PathBuf> {
        let root = self.projects_root()?;
        Some(session_file_for_cwd(&root, work_dir, session_id))
    }

    fn scan_sessions_for_scope(&self, scope: &ReviewScope) -> Vec<(ScopeMatch, ClaudeSessionMeta)> {
        let Some(root) = self.projects_root() else {
            return Vec::new();
        };
        let dirs = matching_project_dirs(&root, scope);
        let mut found = Vec::new();
        let mut seen_ids = HashSet::new();

        for dir in dirs {
            let index = load_sessions_index(&dir);
            for path in list_session_jsonl_files(&dir) {
                let Some(meta) = parse_claude_session_file(&path, &index) else {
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

    fn find_session_meta(
        &self,
        hint: &str,
        scope: Option<&ReviewScope>,
    ) -> Option<ClaudeSessionMeta> {
        let hint_path = Path::new(hint);
        if hint_path.is_file() {
            let index = hint_path
                .parent()
                .map(load_sessions_index)
                .unwrap_or_default();
            return parse_claude_session_file(hint_path, &index);
        }

        let root = self.projects_root()?;
        if let Some(scope) = scope {
            let dirs = matching_project_dirs(&root, scope);
            if let Some(meta) = find_session_in_dirs(&dirs, hint) {
                return Some(meta);
            }
        }

        let all_dirs = all_project_dirs(&root);
        find_session_in_dirs(&all_dirs, hint)
    }

    fn plan_attach(&self, id: &str, scope: &ReviewScope) -> Result<AttachSpec, String> {
        let default_work_dir = scope
            .roots
            .first()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        if id == NEW_SESSION_ID {
            let fork_id = generate_uuid_v4();
            let fork_lock = self.acquire_new_fork_lock(&fork_id)?;
            let fork_path = self.expected_session_path(&default_work_dir, &fork_id);
            let extra_dirs = extra_workspace_dirs(scope, &default_work_dir);
            return Ok(AttachSpec {
                mode: SpawnMode::New,
                fork_id,
                work_dir: default_work_dir,
                fork_path,
                fork_lock,
                parent_id: None,
                parent_snapshot: None,
                summary: "New claude session".to_string(),
                extra_dirs,
            });
        }

        let meta = self
            .find_session_meta(id, Some(scope))
            .ok_or_else(|| format!("claude session not found: {id}"))?;
        let work_dir = if meta.cwd.is_dir() {
            meta.cwd.clone()
        } else {
            default_work_dir
        };
        let extra_dirs = extra_workspace_dirs(scope, &work_dir);

        match self
            .ledger
            .plan_attach_session(HARNESS, &meta.id, meta.snapshot)
        {
            AttachPlan::ResumeFork { record, lock } => {
                let has_parent = record.parent_id.is_some();
                let fork_path = record
                    .fork_path
                    .or_else(|| self.expected_session_path(&work_dir, &record.fork_id));
                Ok(AttachSpec {
                    mode: SpawnMode::Resume,
                    fork_id: record.fork_id,
                    work_dir,
                    fork_path,
                    fork_lock: lock,
                    parent_id: record.parent_id,
                    parent_snapshot: has_parent.then_some(meta.snapshot).flatten(),
                    summary: meta.summary,
                    extra_dirs,
                })
            }
            AttachPlan::ForkParent => {
                let fork_id = generate_uuid_v4();
                let fork_lock = self.acquire_new_fork_lock(&fork_id)?;
                let fork_path = self.expected_session_path(&work_dir, &fork_id);
                Ok(AttachSpec {
                    mode: SpawnMode::Fork {
                        parent_id: meta.id.clone(),
                    },
                    fork_id,
                    work_dir,
                    fork_path,
                    fork_lock,
                    parent_id: Some(meta.id),
                    parent_snapshot: meta.snapshot,
                    summary: meta.summary,
                    extra_dirs,
                })
            }
        }
    }

    fn acquire_new_fork_lock(&self, fork_id: &str) -> Result<ForkLock, String> {
        match self.ledger.try_lock_fork(HARNESS, fork_id)? {
            Some(lock) => Ok(lock),
            None => Err(format!(
                "claude session {fork_id} is locked by another Lumiere"
            )),
        }
    }

    fn build_command(&self, spec: &AttachSpec) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-prompt-tool",
            "stdio",
        ]);

        match &spec.mode {
            SpawnMode::New => {
                cmd.args(["--session-id", &spec.fork_id]);
            }
            SpawnMode::Fork { parent_id } => {
                cmd.args([
                    "--resume",
                    parent_id,
                    "--fork-session",
                    "--session-id",
                    &spec.fork_id,
                ]);
            }
            SpawnMode::Resume => {
                cmd.args(["--resume", &spec.fork_id]);
            }
        }

        match self.permissions {
            HeadlessPermissions::Auto => {
                cmd.args(["--permission-mode", "auto"]);
            }
            HeadlessPermissions::ReadOnly => {
                cmd.args([
                    "--permission-mode",
                    "default",
                    "--tools",
                    READ_ONLY_TOOLS,
                    "--strict-mcp-config",
                    "--settings",
                    READ_ONLY_SETTINGS_JSON,
                    "--allowedTools",
                    READ_ONLY_ALLOWED_TOOLS,
                ]);
            }
        }

        for extra_dir in &spec.extra_dirs {
            cmd.arg("--add-dir").arg(extra_dir);
        }

        if let Some(config_dir) = &self.config_dir_override {
            cmd.env("CLAUDE_CONFIG_DIR", config_dir);
        }
        if std::env::var_os("LUMIERE_BIN").is_none() {
            if let Ok(exe) = std::env::current_exe() {
                cmd.env("LUMIERE_BIN", exe);
            }
        }

        cmd.current_dir(&spec.work_dir)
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

    fn teardown_session(&self, session: ActiveClaudeSession) {
        let identity = session.process.shutdown();
        let resolved_path = resolve_fork_path(self.projects_root().as_deref(), &identity);

        if let Some(path) = resolved_path {
            if let Some(snapshot) = SessionSnapshot::from_path(&path) {
                let _ = self.ledger.update_fork_snapshot_with_path(
                    HARNESS,
                    &identity.fork_id,
                    Some(&path),
                    snapshot,
                );
            }
        } else {
            let _ = self.ledger.remove_record(HARNESS, &identity.fork_id);
        }
        drop(session.fork_lock);
    }

    fn spawn_and_handshake(&self, spec: AttachSpec) -> Result<ActiveClaudeSession, String> {
        let mut cmd = self.build_command(&spec);
        let AttachSpec {
            fork_id,
            work_dir,
            fork_path,
            fork_lock,
            parent_id,
            parent_snapshot,
            summary,
            ..
        } = spec;
        let identity = ForkIdentity {
            fork_id: fork_id.clone(),
            cwd: work_dir.clone(),
            fork_path: fork_path.clone(),
        };

        let proc = RunningClaudeProcess::spawn(
            &mut cmd,
            self.permissions,
            self.ledger.clone(),
            self.projects_root(),
            identity,
        )?;
        if let Err(err) = proc.send_control_request("initialize", INIT_TIMEOUT) {
            let _ = proc.shutdown();
            drop(fork_lock);
            return Err(format!("claude failed to initialize: {err}"));
        }

        let fork_snapshot = fork_path.as_deref().and_then(SessionSnapshot::from_path);
        let record = ForkRecord {
            harness: HARNESS.to_string(),
            parent_id: parent_id.clone(),
            parent_snapshot,
            fork_id: fork_id.clone(),
            fork_path,
            fork_snapshot,
            created_at: 0,
            updated_at: 0,
        };
        if let Err(err) = self.ledger.upsert_record(record) {
            let _ = proc.shutdown();
            drop(fork_lock);
            return Err(err);
        }

        Ok(ActiveClaudeSession {
            fork_id,
            parent_id,
            cwd: work_dir,
            summary,
            process: proc,
            fork_lock,
        })
    }
}

impl Drop for ClaudeStreamHost {
    fn drop(&mut self) {
        self.detach_active_session();
    }
}

impl AgentHost for ClaudeStreamHost {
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
        targets.push(new_claude_session_target(new_cwd));
        targets.extend(ranked);
        targets
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if target_hint == NEW_SESSION_ID {
            let cwd = std::env::current_dir().unwrap_or_default();
            return Some(new_claude_session_target(cwd));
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
        Some(session_target_from_meta(&meta, &ledger))
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let session = active.as_ref()?;
        if session.fork_id != id {
            return None;
        }
        Some(AgentStatus::known(
            KnownAgent::Claude,
            session.process.current_state(),
        ))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let (stdin, shared, stderr, fork_id) = {
            let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(session) = active.as_ref().filter(|s| s.fork_id == id) else {
                return Err("claude session is not attached".to_string());
            };
            (
                Arc::clone(&session.process.stdin),
                Arc::clone(&session.process.shared),
                session.process.stderr.buffer(),
                session.fork_id.clone(),
            )
        };

        let should_send_now = {
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.exited {
                return Err(claude_exit_error(&guard, &stderr));
            }
            if guard.turn_in_flight {
                guard.queued_prompts.push_back(message.to_string());
                guard.state = AgentState::Working;
                false
            } else {
                guard.turn_in_flight = true;
                guard.state = AgentState::Working;
                true
            }
        };

        if !should_send_now {
            return Ok(());
        }

        if let Err(err) = write_user_message(&stdin, &stderr, &fork_id, message) {
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.turn_in_flight = false;
            guard.exited = true;
            if !guard.detaching {
                guard.state = AgentState::Error;
            }
            return Err(err);
        }
        Ok(())
    }

    fn attach_agent(&self, id: &str, scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        self.detach_active_session();
        let spec = self.plan_attach(id, scope)?;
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

fn new_claude_session_target(cwd: PathBuf) -> AgentTarget {
    AgentTarget {
        id: NEW_SESSION_ID.to_string(),
        location: "+ New claude session".to_string(),
        cwd,
        status: AgentStatus::known(KnownAgent::Claude, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "+ New claude session".to_string(),
            updated_at: None,
            is_new: true,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    }
}

fn session_target_from_meta(meta: &ClaudeSessionMeta, ledger: &LedgerSnapshot) -> AgentTarget {
    let (fork_status, _) = ledger.classify_parent(HARNESS, &meta.id, meta.snapshot);
    AgentTarget {
        id: meta.id.clone(),
        location: meta.summary.clone(),
        cwd: meta.cwd.clone(),
        status: AgentStatus::known(KnownAgent::Claude, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: meta.summary.clone(),
            updated_at: Some(meta.updated_at),
            is_new: false,
            fork_status,
            parent_id: None,
        }),
    }
}

fn active_session_target(session: &ActiveClaudeSession) -> AgentTarget {
    AgentTarget {
        id: session.fork_id.clone(),
        location: session.summary.clone(),
        cwd: session.cwd.clone(),
        status: AgentStatus::known(KnownAgent::Claude, session.process.current_state()),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: session.summary.clone(),
            updated_at: None,
            is_new: false,
            fork_status: ForkStatus::ResumableFork,
            parent_id: session.parent_id.clone(),
        }),
    }
}

fn claude_exit_error(shared: &ClaudeSessionShared, stderr: &StderrBuffer) -> String {
    let stderr_msg = exit_error_message(HARNESS, stderr);
    if stderr_msg.starts_with("claude exited: ") {
        return stderr_msg;
    }
    if let Some(detail) = &shared.last_result_error {
        return format!("claude exited: {detail}");
    }
    stderr_msg
}

fn write_user_message(
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    stderr: &StderrBuffer,
    session_id: &str,
    message: &str,
) -> Result<(), String> {
    let payload = json!({
        "type": "user",
        "session_id": session_id,
        "message": {
            "role": "user",
            "content": message,
        },
    });
    let line = serde_json::to_string(&payload).map_err(|err| err.to_string())?;
    write_json_line(stdin, &line, HARNESS, stderr)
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

        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let error_msg = claude_exit_error(&guard, &ctx.stderr);
        guard.exited = true;
        guard.turn_in_flight = false;
        guard.queued_prompts.clear();
        if !guard.detaching {
            guard.state = AgentState::Error;
        }
        if let Some(waiter) = guard.interrupt_waiter.take() {
            let _ = waiter.send(());
        }
        for (_, tx) in guard.pending_control.drain() {
            let _ = tx.send(Err(error_msg.clone()));
        }
    })
}

fn handle_stdout_record(ctx: &ReaderContext, record: &Value) {
    let Some(record_type) = record.get("type").and_then(Value::as_str) else {
        return;
    };
    match record_type {
        "control_response" => handle_control_response(ctx, record),
        "control_request" => handle_control_request(ctx, record),
        "system" => handle_system_record(ctx, record),
        "assistant" | "stream_event" => {
            let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.exited && guard.turn_in_flight {
                guard.state = AgentState::Working;
            }
        }
        "result" => handle_result_record(ctx, record),
        _ => {}
    }
}

fn handle_control_response(ctx: &ReaderContext, record: &Value) {
    let Some(response) = record.get("response") else {
        return;
    };
    let Some(req_id) = response.get("request_id").and_then(Value::as_str) else {
        return;
    };
    let sender = ctx
        .shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pending_control
        .remove(req_id);
    let Some(tx) = sender else {
        return;
    };
    let subtype = response.get("subtype").and_then(Value::as_str);
    if subtype == Some("success") {
        let body = response.get("response").cloned().unwrap_or(Value::Null);
        let _ = tx.send(Ok(body));
    } else {
        let error = response
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("claude control request failed")
            .to_string();
        let _ = tx.send(Err(error));
    }
}

fn handle_control_request(ctx: &ReaderContext, record: &Value) {
    let Some(request_id) = record.get("request_id").and_then(Value::as_str) else {
        return;
    };
    let Some(request) = record.get("request") else {
        return;
    };
    let subtype = request
        .get("subtype")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let reply = if subtype == "can_use_tool" {
        let decision = evaluate_tool_permission(ctx, request);
        json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": decision,
            },
        })
    } else {
        json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": format!("unsupported control request in headless lumiere: {subtype}"),
            },
        })
    };

    if let Ok(line) = serde_json::to_string(&reply) {
        let _ = write_json_line(&ctx.stdin, &line, HARNESS, &ctx.stderr);
    }
}

fn evaluate_tool_permission(ctx: &ReaderContext, request: &Value) -> Value {
    let tool_name = request
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let input = request
        .get("input")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));

    match ctx.permissions {
        HeadlessPermissions::Auto => match tool_name {
            "Bash" if is_allowed_lumiere_bash(&input, ctx.lumiere_exe.as_deref()) => {
                allow_decision(&input)
            }
            "AskUserQuestion" | "ExitPlanMode" => deny_decision(
                "Headless session cannot prompt interactively; proceed directly and reply via lumiere thread reply.",
            ),
            _ => deny_decision(
                "Headless session cannot approve actions escalated by Claude Code auto mode.",
            ),
        },
        HeadlessPermissions::ReadOnly => match tool_name {
            "Read" | "Grep" | "Glob" => allow_decision(&input),
            "Bash" => {
                if is_allowed_lumiere_bash(&input, ctx.lumiere_exe.as_deref()) {
                    allow_decision(&input)
                } else {
                    deny_decision(
                        "Read-only headless session only permits Read, Grep, Glob, and lumiere thread reply/show.",
                    )
                }
            }
            _ => deny_decision("Tool is disabled in read-only headless mode."),
        },
    }
}

fn is_allowed_lumiere_bash(input: &Value, lumiere_exe: Option<&Path>) -> bool {
    let command = input
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    is_allowed_lumiere_thread_command(command, lumiere_exe)
}

fn allow_decision(updated_input: &Value) -> Value {
    json!({
        "behavior": "allow",
        "updatedInput": updated_input,
    })
}

fn deny_decision(message: &str) -> Value {
    json!({
        "behavior": "deny",
        "message": message,
    })
}

fn handle_system_record(ctx: &ReaderContext, record: &Value) {
    if record.get("subtype").and_then(Value::as_str) != Some("init") {
        return;
    }
    let Some(root) = &ctx.projects_root else {
        return;
    };
    let Some(cwd) = record
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let mut identity = ctx
        .fork_identity
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let init_cwd = Path::new(cwd);
    identity.cwd = init_cwd.to_path_buf();
    let sid = record
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(identity.fork_id.as_str());
    let candidate = find_existing_session_file(root, init_cwd, sid)
        .unwrap_or_else(|| session_file_for_cwd(root, init_cwd, sid));
    let keep_existing = identity
        .fork_path
        .as_deref()
        .is_some_and(|existing| existing.is_file() && !candidate.is_file());
    if !keep_existing {
        identity.fork_path = Some(candidate);
    }
}

fn handle_result_record(ctx: &ReaderContext, record: &Value) {
    let is_error = record
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || record
            .get("subtype")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("error"));
    let error_detail = is_error.then(|| extract_result_error(record)).flatten();

    refresh_fork_snapshot(ctx);

    let next_prompt = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(detail) = error_detail {
            guard.last_result_error = Some(detail);
        }
        if let Some(waiter) = guard.interrupt_waiter.take() {
            let _ = waiter.send(());
        }
        if guard.exited {
            None
        } else if guard.detaching {
            guard.turn_in_flight = false;
            None
        } else if is_error {
            guard.turn_in_flight = false;
            guard.queued_prompts.clear();
            guard.state = AgentState::Error;
            None
        } else if let Some(next) = guard.queued_prompts.pop_front() {
            guard.turn_in_flight = true;
            guard.state = AgentState::Working;
            Some(next)
        } else {
            guard.turn_in_flight = false;
            guard.state = AgentState::Idle;
            None
        }
    };

    if let Some(prompt) = next_prompt {
        let fork_id = ctx
            .fork_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fork_id
            .clone();
        if write_user_message(&ctx.stdin, &ctx.stderr, &fork_id, &prompt).is_err() {
            let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.turn_in_flight = false;
            guard.queued_prompts.clear();
            guard.exited = true;
            if !guard.detaching {
                guard.state = AgentState::Error;
            }
        }
    }
}

fn extract_result_error(record: &Value) -> Option<String> {
    if let Some(errors) = record.get("errors").and_then(Value::as_array) {
        let joined: Vec<&str> = errors
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return Some(joined.join("; "));
        }
    }
    record
        .get("result")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn resolve_fork_path(projects_root: Option<&Path>, identity: &ForkIdentity) -> Option<PathBuf> {
    identity
        .fork_path
        .as_deref()
        .filter(|path| path.is_file())
        .map(Path::to_path_buf)
        .or_else(|| {
            projects_root
                .and_then(|root| find_existing_session_file(root, &identity.cwd, &identity.fork_id))
        })
}

fn refresh_fork_snapshot(ctx: &ReaderContext) {
    let identity = ctx
        .fork_identity
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let Some(fork_path) = resolve_fork_path(ctx.projects_root.as_deref(), &identity) else {
        return;
    };
    if identity.fork_path.as_deref() != Some(fork_path.as_path()) {
        ctx.fork_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fork_path = Some(fork_path.clone());
    }
    if let Some(snapshot) = SessionSnapshot::from_path(&fork_path) {
        let _ = ctx.ledger.update_fork_snapshot_with_path(
            HARNESS,
            &identity.fork_id,
            Some(&fork_path),
            snapshot,
        );
    }
}

pub(super) fn encode_claude_cwd(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect()
}

fn session_file_for_cwd(projects_root: &Path, cwd: &Path, session_id: &str) -> PathBuf {
    let canonical = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    projects_root
        .join(encode_claude_cwd(&canonical))
        .join(format!("{session_id}.jsonl"))
}

fn find_existing_session_file(
    projects_root: &Path,
    cwd: &Path,
    session_id: &str,
) -> Option<PathBuf> {
    let canonical = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let file_name = format!("{session_id}.jsonl");
    let canonical_encoded = encode_claude_cwd(&canonical);
    let canonical_path = projects_root.join(&canonical_encoded).join(&file_name);
    if canonical_path.is_file() {
        return Some(canonical_path);
    }
    let raw_encoded = encode_claude_cwd(cwd);
    let raw_path = projects_root.join(&raw_encoded).join(&file_name);
    if raw_path.is_file() {
        return Some(raw_path);
    }
    let prefixes: Vec<&str> = [canonical_encoded.as_str(), raw_encoded.as_str()]
        .into_iter()
        .filter(|enc| enc.len() > ENCODED_PREFIX_LIMIT)
        .map(|enc| &enc[..ENCODED_PREFIX_LIMIT])
        .collect();
    if prefixes.is_empty() {
        return None;
    }
    for entry in fs::read_dir(projects_root).ok()?.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        if !prefixes.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn extra_workspace_dirs(scope: &ReviewScope, work_dir: &Path) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    seen.insert(
        work_dir
            .canonicalize()
            .unwrap_or_else(|_| work_dir.to_path_buf()),
    );
    let mut extras = Vec::new();
    for root in &scope.roots {
        if !root.is_dir() {
            continue;
        }
        let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
        if seen.insert(canonical) {
            extras.push(root.clone());
        }
    }
    extras
}

fn matching_project_dirs(projects_root: &Path, scope: &ReviewScope) -> Vec<PathBuf> {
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
        collect_exact_dir(parent, &mut exact_names, &mut root_prefixes);
        if let Ok(canonical) = parent.canonicalize() {
            collect_exact_dir(&canonical, &mut exact_names, &mut root_prefixes);
        }
    }

    let Ok(entries) = fs::read_dir(projects_root) else {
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
        let matches_prefix = root_prefixes
            .iter()
            .any(|prefix| name.starts_with(prefix.as_str()));
        if matches_exact || matches_prefix {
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
    let encoded = encode_claude_cwd(root);
    let prefix = if encoded.len() > ENCODED_PREFIX_LIMIT {
        encoded[..ENCODED_PREFIX_LIMIT].to_string()
    } else {
        format!("{encoded}-")
    };
    if !root_prefixes.contains(&prefix) {
        root_prefixes.push(prefix);
    }
    exact_names.insert(encoded);
}

fn collect_exact_dir(
    dir: &Path,
    exact_names: &mut HashSet<String>,
    root_prefixes: &mut Vec<String>,
) {
    let encoded = encode_claude_cwd(dir);
    if encoded.len() > ENCODED_PREFIX_LIMIT {
        let truncated = encoded[..ENCODED_PREFIX_LIMIT].to_string();
        if !root_prefixes.contains(&truncated) {
            root_prefixes.push(truncated);
        }
    }
    exact_names.insert(encoded);
}

fn all_project_dirs(projects_root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(projects_root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect()
}

fn list_session_jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_main_session_jsonl(path))
        .collect()
}

fn is_main_session_jsonl(path: &Path) -> bool {
    if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
        return false;
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    !stem.is_empty() && !stem.starts_with("agent-") && path.is_file()
}

fn find_session_in_dirs(dirs: &[PathBuf], hint: &str) -> Option<ClaudeSessionMeta> {
    let mut prefix_matches = Vec::new();
    for dir in dirs {
        let exact_path = dir.join(format!("{hint}.jsonl"));
        if is_main_session_jsonl(&exact_path) {
            let index = load_sessions_index(dir);
            if let Some(meta) = parse_claude_session_file(&exact_path, &index) {
                return Some(meta);
            }
        }
        if hint.len() < 6 {
            continue;
        }
        let matching_files: Vec<PathBuf> = list_session_jsonl_files(dir)
            .into_iter()
            .filter(|path| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| stem.starts_with(hint))
            })
            .collect();
        if matching_files.is_empty() {
            continue;
        }
        let index = load_sessions_index(dir);
        for path in matching_files {
            if let Some(meta) = parse_claude_session_file(&path, &index) {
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

fn load_sessions_index(project_dir: &Path) -> HashMap<String, IndexEntry> {
    let path = project_dir.join("sessions-index.json");
    let Ok(raw) = fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return HashMap::new();
    };
    let Some(entries) = parsed.get("entries").and_then(Value::as_array) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for entry in entries {
        let Some(session_id) = entry
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let custom_title = non_empty_collapsed(entry.get("customTitle"));
        let summary = non_empty_collapsed(entry.get("summary"));
        let first_prompt = entry
            .get("firstPrompt")
            .and_then(Value::as_str)
            .filter(|s| !is_wrapper_prompt(s))
            .map(|s| collapse_whitespace(s, SUMMARY_MAX_CHARS))
            .filter(|s| !s.is_empty());
        let project_path = entry
            .get("projectPath")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let is_sidechain = entry
            .get("isSidechain")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        map.insert(
            session_id.to_string(),
            IndexEntry {
                custom_title,
                summary,
                first_prompt,
                project_path,
                is_sidechain,
            },
        );
    }
    map
}

fn non_empty_collapsed(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(|s| collapse_whitespace(s, SUMMARY_MAX_CHARS))
        .filter(|s| !s.is_empty())
}

#[derive(Default)]
struct ScannedSessionFields {
    cwd: Option<PathBuf>,
    custom_title: Option<String>,
    summary: Option<String>,
    first_user_message: Option<String>,
    saw_non_sidechain_user: bool,
    saw_sidechain_user: bool,
}

fn parse_claude_session_file(
    path: &Path,
    index: &HashMap<String, IndexEntry>,
) -> Option<ClaudeSessionMeta> {
    let id = path.file_stem()?.to_str()?.to_string();
    if id.is_empty() || id.starts_with("agent-") {
        return None;
    }
    let indexed = index.get(&id);
    if indexed.is_some_and(|entry| entry.is_sidechain) {
        return None;
    }

    let metadata = fs::metadata(path).ok()?;
    let updated_at = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let snapshot = SessionSnapshot::from_path(path);

    let mut fields = ScannedSessionFields::default();
    scan_jsonl_head_and_tail(path, HEAD_SCAN_LIMIT, TAIL_SCAN_LIMIT, |line| {
        if let Ok(entry) = serde_json::from_str::<Value>(line) {
            ingest_jsonl_record(&mut fields, &entry);
        }
    })
    .ok()?;

    if fields.saw_sidechain_user && !fields.saw_non_sidechain_user {
        return None;
    }

    let cwd = fields
        .cwd
        .or_else(|| indexed.and_then(|entry| entry.project_path.clone()))?;
    let summary = fields
        .custom_title
        .or_else(|| indexed.and_then(|entry| entry.custom_title.clone()))
        .or(fields.summary)
        .or_else(|| indexed.and_then(|entry| entry.summary.clone()))
        .or(fields.first_user_message)
        .or_else(|| indexed.and_then(|entry| entry.first_prompt.clone()))
        .unwrap_or_else(|| "(empty session)".to_string());

    Some(ClaudeSessionMeta {
        id,
        cwd,
        summary,
        updated_at,
        snapshot,
    })
}

fn ingest_jsonl_record(fields: &mut ScannedSessionFields, entry: &Value) {
    if fields.cwd.is_none() {
        fields.cwd = extract_record_cwd(entry);
    }
    let Some(entry_type) = entry.get("type").and_then(Value::as_str) else {
        return;
    };
    match entry_type {
        "custom-title" => {
            if let Some(title) = non_empty_collapsed(entry.get("customTitle")) {
                fields.custom_title = Some(title);
            }
        }
        "summary" => {
            if let Some(summary) = non_empty_collapsed(entry.get("summary")) {
                fields.summary = Some(summary);
            }
        }
        "user" => {
            if entry
                .get("isSidechain")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                fields.saw_sidechain_user = true;
                return;
            }
            fields.saw_non_sidechain_user = true;
            if entry
                .get("isMeta")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return;
            }
            if fields.first_user_message.is_none() {
                if let Some(text) = extract_user_message_text(entry) {
                    fields.first_user_message = Some(collapse_whitespace(&text, SUMMARY_MAX_CHARS));
                }
            }
        }
        _ => {}
    }
}

fn extract_record_cwd(entry: &Value) -> Option<PathBuf> {
    if let Some(cwd) = entry
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(cwd));
    }
    entry
        .pointer("/attachment/snapshot/workingDirectory")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn extract_user_message_text(entry: &Value) -> Option<String> {
    let message = entry.get("message")?;
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let content = message.get("content")?;
    if let Some(text) = content.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty() && !is_wrapper_prompt(trimmed)).then(|| trimmed.to_string());
    }
    let parts = content.as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty() && !is_wrapper_prompt(text))
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join(" "))
    }
}

fn is_wrapper_prompt(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.is_empty()
        || trimmed.starts_with("<local-command-caveat>")
        || trimmed.starts_with("<command-name>")
        || trimmed.starts_with("<command-message>")
        || trimmed.starts_with("<local-command-stdout>")
        || trimmed.starts_with("<system-reminder>")
        || trimmed.starts_with("<task-notification>")
        || trimmed.starts_with("[Request interrupted by user")
        || trimmed == "No prompt"
}

fn generate_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    if !fill_os_random(&mut bytes) {
        let mut hasher = Sha256::new();
        let now_nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        hasher.update(now_nanos.to_le_bytes());
        hasher.update(std::process::id().to_le_bytes());
        hasher.update(UUID_COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        let random_seed = RandomState::new().hash_one(now_nanos);
        hasher.update(random_seed.to_le_bytes());
        let digest = hasher.finalize();
        bytes.copy_from_slice(&digest[..16]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

#[cfg(unix)]
fn fill_os_random(out: &mut [u8; 16]) -> bool {
    use std::io::Read;

    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(out))
        .is_ok()
}

#[cfg(not(unix))]
fn fill_os_random(_out: &mut [u8; 16]) -> bool {
    false
}
