//! Headless Codex agent host driven over `codex app-server` JSON-RPC 2.0.
//!
//! In `Auto` mode on Unix, connects directly to the shared local `codex app-server`
//! daemon socket (`app-server-control.sock`) over RFC 6455 WebSocket so threads resume
//! in place without forking and stay live-synced with Codex TUI/Desktop/IDE.
//! Falls back to isolated forked `codex app-server --stdio` subprocesses for `ReadOnly`
//! mode (so read-only overrides never mutate a shared live thread) or when the shared
//! daemon is unavailable.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
#[cfg(unix)]
use std::io;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(unix)]
use std::process::Stdio;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use serde_json::{json, Value};

#[cfg(unix)]
use super::codex_ws::{connect_unix_websocket, UnixWsReader, UnixWsWriter};
use super::fork_ledger::{AttachPlan, ForkLedger, ForkLock, ForkRecord, SessionSnapshot};
#[cfg(test)]
use super::headless::HeadlessHost;
#[cfg(unix)]
use super::headless::JsonLineSink;
use super::headless::{
    acquire_fork_lock, collapse_whitespace, configure_headless_command, default_work_dir,
    expand_tilde, extract_text_content, finalize_file_fork_on_detach, find_binary_on_path,
    is_allowed_shell_wrapped_lumiere_argv, is_allowed_shell_wrapped_lumiere_command,
    jsonrpc2_method_not_found, jsonrpc2_result_response, match_session_hint, read_lf_line,
    resolve_work_dir, spawn_ndjson_reader, ActiveSessionInfo, DiscoveredSession, EnqueueAction,
    HeadlessHarness, HeadlessSession, JsonRpc2Client, PipedChild, SessionStatus, StdioSink,
    TurnFinishAction, TurnFinishOutcome, TurnQueue, NEW_SESSION_ID, SUMMARY_MAX_CHARS,
};
use super::{AgentState, ForkStatus, HeadlessPermissions, KnownAgent, ReviewScope, ScopeMatch};

const HARNESS: &str = "codex";
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_OP_TIMEOUT: Duration = Duration::from_secs(15);
const TURN_START_TIMEOUT: Duration = Duration::from_secs(10);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const DAEMON_START_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const DAEMON_SOCKET_WAIT: Duration = Duration::from_millis(600);
#[cfg(unix)]
const DAEMON_SOCKET_POLL: Duration = Duration::from_millis(30);
const HEAD_SCAN_LIMIT: usize = 128 * 1024;
const MAX_SCAN_DEPTH: usize = 4;

#[cfg(test)]
pub(super) type CodexAppServerHost = HeadlessHost<CodexHarness>;

struct EarlyTurnCompletion {
    turn_id: Option<String>,
    status: String,
    error_detail: Option<String>,
}

struct CodexSessionShared {
    turn: TurnQueue,
    #[cfg(unix)]
    saw_turn_notification: bool,
    active_turn_id: Option<String>,
    lumiere_turn_ids: HashSet<String>,
    completed_before_ack: Option<EarlyTurnCompletion>,
    last_turn_error: Option<String>,
    direct_turn_start_id: Option<u64>,
    queued_turn_start_id: Option<u64>,
}

impl CodexSessionShared {
    fn new() -> Self {
        Self {
            turn: TurnQueue::new(),
            #[cfg(unix)]
            saw_turn_notification: false,
            active_turn_id: None,
            lumiere_turn_ids: HashSet::new(),
            completed_before_ack: None,
            last_turn_error: None,
            direct_turn_start_id: None,
            queued_turn_start_id: None,
        }
    }

    fn record_lumiere_turn_ack(&mut self, turn_id: Option<String>) {
        if !self.turn.in_flight {
            return;
        }
        if let Some(tid) = &turn_id {
            self.lumiere_turn_ids.insert(tid.clone());
        }
        if self.active_turn_id.is_none() {
            self.active_turn_id = turn_id;
        }
    }

    fn take_detach_interrupt(
        &mut self,
        shared_daemon: bool,
    ) -> Option<(String, mpsc::Receiver<()>)> {
        self.turn.detaching = true;
        self.turn.queued_prompts.clear();
        self.direct_turn_start_id = None;
        self.queued_turn_start_id = None;
        if self.turn.exited {
            return None;
        }
        let turn_id = self.active_turn_id.clone()?;
        if shared_daemon && !self.lumiere_turn_ids.contains(&turn_id) {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        self.turn.interrupt_waiter = Some(tx);
        Some((turn_id, rx))
    }
}

#[cfg(unix)]
struct CodexWsSink {
    writer: Mutex<Option<UnixWsWriter>>,
}

#[cfg(unix)]
impl CodexWsSink {
    fn new(writer: UnixWsWriter) -> Self {
        Self {
            writer: Mutex::new(Some(writer)),
        }
    }

    fn write_pong(&self, payload: &[u8]) {
        let mut guard = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ws) = guard.as_mut() {
            let _ = ws.write_pong(payload);
        }
    }
}

#[cfg(unix)]
impl JsonLineSink for CodexWsSink {
    fn write_line(&self, line: &str) -> Result<(), String> {
        let mut guard = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(ws) = guard.as_mut() else {
            return Err("codex connection is closed".to_string());
        };
        ws.write_text(line).map_err(|err| {
            if matches!(
                err.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            ) {
                self.disconnect_error()
            } else {
                format!("cannot write to {HARNESS}: {err}")
            }
        })
    }

    fn disconnect_error(&self) -> String {
        "codex daemon disconnected".to_string()
    }

    fn close(&self) {
        if let Some(mut ws) = self
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            ws.shutdown();
        }
    }
}

#[derive(Clone, Debug)]
struct SessionIdentity {
    thread_id: String,
    fork_path: Option<PathBuf>,
    turn_sandbox_policy: Option<Value>,
}

#[derive(Clone)]
struct ReaderContext {
    rpc: JsonRpc2Client,
    shared: Arc<Mutex<CodexSessionShared>>,
    is_shared_daemon: bool,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    identity: Arc<Mutex<Option<SessionIdentity>>>,
    lumiere_exe: Option<PathBuf>,
}

enum ConnectionOwner {
    Stdio(PipedChild),
    #[cfg(unix)]
    SharedDaemon,
}

struct RunningCodexConnection {
    owner: ConnectionOwner,
    rpc: JsonRpc2Client,
    shared: Arc<Mutex<CodexSessionShared>>,
    reader_handle: Option<thread::JoinHandle<()>>,
    identity: Arc<Mutex<Option<SessionIdentity>>>,
}

impl RunningCodexConnection {
    fn spawn_stdio(
        cmd: &mut Command,
        permissions: HeadlessPermissions,
        ledger: ForkLedger,
    ) -> Result<Self, String> {
        let (child, stdout) = PipedChild::spawn(cmd, HARNESS)?;
        let sink = Arc::new(StdioSink::new(
            HARNESS,
            child.stdin(),
            child.stderr_buffer(),
        ));
        let rpc = JsonRpc2Client::new(HARNESS, sink);
        let shared = Arc::new(Mutex::new(CodexSessionShared::new()));
        let identity = Arc::new(Mutex::new(None));
        let lumiere_exe = std::env::current_exe().ok();

        let ctx = ReaderContext {
            rpc: rpc.clone(),
            shared: Arc::clone(&shared),
            is_shared_daemon: false,
            permissions,
            ledger,
            identity: Arc::clone(&identity),
            lumiere_exe,
        };
        let eof_ctx = ctx.clone();
        let reader_handle = spawn_ndjson_reader(
            stdout,
            move |record| handle_incoming_record(&ctx, record),
            move || finish_reader(&eof_ctx),
        );
        Ok(Self {
            owner: ConnectionOwner::Stdio(child),
            rpc,
            shared,
            reader_handle: Some(reader_handle),
            identity,
        })
    }

    #[cfg(unix)]
    fn from_shared_websocket(
        ws_writer: UnixWsWriter,
        ws_reader: UnixWsReader,
        permissions: HeadlessPermissions,
        ledger: ForkLedger,
    ) -> Self {
        let ws_sink = Arc::new(CodexWsSink::new(ws_writer));
        let rpc = JsonRpc2Client::new(HARNESS, Arc::clone(&ws_sink) as Arc<dyn JsonLineSink>);
        let shared = Arc::new(Mutex::new(CodexSessionShared::new()));
        let identity = Arc::new(Mutex::new(None));
        let lumiere_exe = std::env::current_exe().ok();
        let reader_handle = spawn_ws_reader(
            ws_reader,
            ws_sink,
            ReaderContext {
                rpc: rpc.clone(),
                shared: Arc::clone(&shared),
                is_shared_daemon: true,
                permissions,
                ledger,
                identity: Arc::clone(&identity),
                lumiere_exe,
            },
        );
        Self {
            owner: ConnectionOwner::SharedDaemon,
            rpc,
            shared,
            reader_handle: Some(reader_handle),
            identity,
        }
    }

    fn shutdown(mut self) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.turn.detaching = true;
            guard.turn.queued_prompts.clear();
            guard.queued_turn_start_id = None;
        }
        self.rpc.close_with_error("codex session detached");
        self.rpc.close_sink();
        match self.owner {
            ConnectionOwner::Stdio(child) => child.shutdown(self.reader_handle.take()),
            #[cfg(unix)]
            ConnectionOwner::SharedDaemon => {
                if let Some(handle) = self.reader_handle.take() {
                    let _ = handle.join();
                }
            }
        }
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

struct CodexOwnedResources {
    connection: RunningCodexConnection,
    fork_lock: Option<ForkLock>,
}

struct ActiveCodexSession {
    info: ActiveSessionInfo,
    fork_path: Option<PathBuf>,
    shared_daemon: bool,
    ledger: ForkLedger,
    rpc: JsonRpc2Client,
    shared: Arc<Mutex<CodexSessionShared>>,
    identity: Arc<Mutex<Option<SessionIdentity>>>,
    owned: Mutex<Option<CodexOwnedResources>>,
}

impl Drop for ActiveCodexSession {
    fn drop(&mut self) {
        self.detach();
    }
}

impl HeadlessSession for ActiveCodexSession {
    fn info(&self) -> ActiveSessionInfo {
        self.info.clone()
    }

    fn current_status(&self) -> SessionStatus {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .turn
            .current_status_with_rpc(&self.rpc, HARNESS)
    }

    fn send_message(&self, message: &str) -> Result<(), String> {
        let sandbox_override = self
            .identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|id_info| id_info.turn_sandbox_policy.clone());

        let req_id = {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if self.rpc.is_closed() {
                drop(guard);
                return Err(self.rpc.disconnect_error());
            }
            match guard.turn.enqueue_or_start(message) {
                Ok(EnqueueAction::Queued) => return Ok(()),
                Ok(EnqueueAction::StartNow) => {
                    let req_id = self.rpc.next_id();
                    guard.active_turn_id = None;
                    guard.completed_before_ack = None;
                    guard.last_turn_error = None;
                    guard.direct_turn_start_id = Some(req_id);
                    req_id
                }
                Err(()) => {
                    drop(guard);
                    return Err(self.rpc.disconnect_error());
                }
            }
        };

        let response = self.rpc.call_with_id(
            req_id,
            "turn/start",
            &turn_start_params(&self.info.id, message, sandbox_override.as_ref()),
            TURN_START_TIMEOUT,
        );
        match response {
            Ok(_) => Ok(()),
            Err(err) => {
                let closed = self.rpc.is_closed();
                let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
                if guard.direct_turn_start_id == Some(req_id) {
                    guard.direct_turn_start_id = None;
                }
                guard.active_turn_id = None;
                guard.completed_before_ack = None;
                guard.turn.on_start_write_failed(closed, &err);
                Err(err)
            }
        }
    }

    fn detach(&self) {
        let owned = self
            .owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(CodexOwnedResources {
            connection,
            fork_lock,
        }) = owned
        else {
            return;
        };

        let interrupt_info = self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_detach_interrupt(self.shared_daemon);
        if let Some((turn_id, rx)) = interrupt_info {
            let _ = self.rpc.call(
                "turn/interrupt",
                &json!({
                    "threadId": self.info.id,
                    "turnId": turn_id,
                }),
                INTERRUPT_TIMEOUT,
            );
            let _ = rx.recv_timeout(INTERRUPT_TIMEOUT);
        }
        if self.shared_daemon {
            let _ = self.rpc.call(
                "thread/unsubscribe",
                &json!({ "threadId": self.info.id }),
                INTERRUPT_TIMEOUT,
            );
        }

        connection.shutdown();

        if !self.shared_daemon {
            finalize_file_fork_on_detach(
                &self.ledger,
                HARNESS,
                &self.info.id,
                self.fork_path.as_deref(),
            );
        }
        drop(fork_lock);
    }
}

pub(super) struct CodexHarness {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    codex_home_override: Option<PathBuf>,
}

#[cfg(test)]
impl CodexAppServerHost {
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
        codex_home_override: Option<PathBuf>,
    ) -> Self {
        Self::new(CodexHarness::with_test_paths(
            binary,
            permissions,
            state_dir,
            codex_home_override,
        ))
    }
}

impl CodexHarness {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        Some(Self {
            binary,
            permissions,
            ledger,
            codex_home_override: None,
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

    #[cfg(unix)]
    fn daemon_socket_path(&self) -> Option<PathBuf> {
        self.effective_codex_home().map(|home| {
            home.join("app-server-control")
                .join("app-server-control.sock")
        })
    }

    fn scan_sessions_for_scope(&self, scope: &ReviewScope) -> Vec<DiscoveredSession> {
        let Some(codex_home) = self.effective_codex_home() else {
            return Vec::new();
        };
        let names = load_session_index_names(&codex_home.join("session_index.jsonl"));
        let mut files = Vec::new();
        collect_jsonl_files(&codex_home.join("sessions"), 0, &mut files);

        let mut sessions = Vec::new();
        let mut seen_ids = HashSet::new();
        for path in files {
            let Some((Some(_), meta)) = parse_codex_session_file(&path, &names, Some(scope), None)
            else {
                continue;
            };
            if seen_ids.insert(meta.id.clone()) {
                sessions.push(meta);
            }
        }
        sessions
    }

    fn find_session_meta(&self, hint: &str) -> Option<DiscoveredSession> {
        let hint_path = Path::new(hint);
        if hint_path.is_file() {
            let names = self
                .effective_codex_home()
                .map(|home| load_session_index_names(&home.join("session_index.jsonl")))
                .unwrap_or_default();
            return parse_codex_session_file(hint_path, &names, None, None).map(|(_, meta)| meta);
        }

        let codex_home = self.effective_codex_home()?;
        let names = load_session_index_names(&codex_home.join("session_index.jsonl"));
        let mut files = Vec::new();
        collect_jsonl_files(&codex_home.join("sessions"), 0, &mut files);

        if let Some(matched) = find_exact_session_by_filename(&files, hint, &names) {
            return Some(matched);
        }

        let mut sessions = Vec::new();
        let mut seen_ids = HashSet::new();
        for path in files {
            if filename_matches_session_id(&path, hint) {
                continue;
            }
            let Some((_, meta)) = parse_codex_session_file(&path, &names, None, Some(hint)) else {
                continue;
            };
            if meta.id == hint {
                return Some(meta);
            }
            if seen_ids.insert(meta.id.clone()) {
                sessions.push(meta);
            }
        }
        match_session_hint(&sessions, hint).cloned()
    }

    fn plan_forked_attach(&self, id: &str, scope: &ReviewScope) -> Result<AttachSpec, String> {
        if id == NEW_SESSION_ID {
            return Ok(AttachSpec {
                mode: AttachMode::New {
                    work_dir: default_work_dir(scope),
                },
                parent_id: None,
                parent_snapshot: None,
                summary: "New codex session".to_string(),
            });
        }

        let meta = self
            .find_session_meta(id)
            .ok_or_else(|| format!("codex session not found: {id}"))?;
        let work_dir = resolve_work_dir(&meta.cwd, scope);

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

    fn build_stdio_command(&self, work_dir: &Path) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["app-server", "--stdio"]);
        if let Some(codex_home) = &self.codex_home_override {
            cmd.env("CODEX_HOME", codex_home);
        }
        configure_headless_command(&mut cmd, Some(work_dir));
        cmd
    }

    #[cfg(unix)]
    fn try_connect_shared_daemon(&self) -> Option<RunningCodexConnection> {
        let socket_path = self.daemon_socket_path()?;
        let pair = connect_unix_websocket(&socket_path, DAEMON_CONNECT_TIMEOUT)
            .ok()
            .or_else(|| self.start_and_connect_daemon(&socket_path))?;
        let conn = RunningCodexConnection::from_shared_websocket(
            pair.0,
            pair.1,
            self.permissions,
            self.ledger.clone(),
        );
        if initialize_app_server(&conn.rpc).is_err() {
            conn.shutdown();
            return None;
        }
        Some(conn)
    }

    #[cfg(unix)]
    fn start_and_connect_daemon(&self, socket_path: &Path) -> Option<(UnixWsWriter, UnixWsReader)> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["app-server", "daemon", "start"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(codex_home) = &self.codex_home_override {
            cmd.env("CODEX_HOME", codex_home);
        }
        let mut child = cmd.spawn().ok()?;
        let start_deadline = Instant::now() + DAEMON_START_TIMEOUT;
        let started = loop {
            match child.try_wait().ok()? {
                Some(status) => break status.success(),
                None if Instant::now() >= start_deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                None => thread::sleep(DAEMON_SOCKET_POLL),
            }
        };
        if !started {
            return None;
        }
        let deadline = Instant::now() + DAEMON_SOCKET_WAIT;
        loop {
            if let Ok(pair) = connect_unix_websocket(socket_path, DAEMON_CONNECT_TIMEOUT) {
                return Some(pair);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(DAEMON_SOCKET_POLL);
        }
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

    fn thread_open_params(
        &self,
        work_dir: &Path,
        writable_roots: &[String],
        thread_id: Option<&str>,
    ) -> Value {
        let (approval_policy, sandbox) = match self.permissions {
            HeadlessPermissions::Auto => ("never", "workspace-write"),
            HeadlessPermissions::ReadOnly => ("on-request", "read-only"),
        };
        let mut params = json!({
            "cwd": work_dir.display().to_string(),
            "approvalPolicy": approval_policy,
            "sandbox": sandbox,
            "approvalsReviewer": "user",
        });
        if self.permissions == HeadlessPermissions::Auto && !writable_roots.is_empty() {
            params["config"] = json!({
                "sandbox_workspace_write.writable_roots": writable_roots,
            });
        }
        if let Some(id) = thread_id {
            params["threadId"] = Value::String(id.to_string());
        }
        params
    }

    #[cfg(unix)]
    fn try_attach_shared_daemon(
        &self,
        id: &str,
        scope: &ReviewScope,
    ) -> Result<Option<ActiveCodexSession>, String> {
        let (method, target_thread_id, work_dir, fallback_summary) = if id == NEW_SESSION_ID {
            (
                "thread/start",
                None,
                default_work_dir(scope),
                "New codex session".to_string(),
            )
        } else {
            let meta = self
                .find_session_meta(id)
                .ok_or_else(|| format!("codex session not found: {id}"))?;
            let dir = resolve_work_dir(&meta.cwd, scope);
            ("thread/resume", Some(meta.id), dir, meta.summary)
        };

        let Some(conn) = self.try_connect_shared_daemon() else {
            return Ok(None);
        };

        let writable_roots = self.writable_roots(scope);
        // Pre-populate identity for `thread/resume` so immediate notifications sent behind
        // the resume response are never dropped before the caller thread wakes up.
        if let Some(resume_id) = &target_thread_id {
            *conn.identity.lock().unwrap_or_else(PoisonError::into_inner) = Some(SessionIdentity {
                thread_id: resume_id.clone(),
                fork_path: None,
                turn_sandbox_policy: None,
            });
        }
        let params = match &target_thread_id {
            Some(resume_id) => json!({ "threadId": resume_id }),
            None => self.thread_open_params(&work_dir, &writable_roots, None),
        };
        let response = match conn.rpc.call(method, &params, SESSION_OP_TIMEOUT) {
            Ok(resp) => resp,
            Err(err) => {
                conn.shutdown();
                return Err(format!("codex {method} failed: {err}"));
            }
        };
        let (thread_id, fork_path, summary) = match extract_thread_info(&response, fallback_summary)
        {
            Ok(info) => info,
            Err(err) => {
                conn.shutdown();
                return Err(err);
            }
        };

        let turn_sandbox_policy = merged_turn_sandbox_policy(&response, &writable_roots);
        {
            let mut guard = conn.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.saw_turn_notification && is_thread_active(&response) {
                guard.turn.in_flight = true;
                guard.turn.state = AgentState::Working;
            }
        }
        *conn.identity.lock().unwrap_or_else(PoisonError::into_inner) = Some(SessionIdentity {
            thread_id: thread_id.clone(),
            fork_path: fork_path.clone(),
            turn_sandbox_policy,
        });
        prewarm_models_cache(&conn.rpc);

        let rpc = conn.rpc.clone();
        let shared = Arc::clone(&conn.shared);
        let identity = Arc::clone(&conn.identity);
        Ok(Some(ActiveCodexSession {
            info: ActiveSessionInfo {
                id: thread_id,
                parent_id: None,
                cwd: work_dir,
                summary,
                fork_status: ForkStatus::None,
            },
            fork_path,
            shared_daemon: true,
            ledger: self.ledger.clone(),
            rpc,
            shared,
            identity,
            owned: Mutex::new(Some(CodexOwnedResources {
                connection: conn,
                fork_lock: None,
            })),
        }))
    }

    fn spawn_and_attach_forked(
        &self,
        spec: AttachSpec,
        scope: &ReviewScope,
    ) -> Result<ActiveCodexSession, String> {
        let work_dir = spec.mode.work_dir().to_path_buf();
        let mut cmd = self.build_stdio_command(&work_dir);
        let conn =
            RunningCodexConnection::spawn_stdio(&mut cmd, self.permissions, self.ledger.clone())?;
        if let Err(err) = initialize_app_server(&conn.rpc) {
            conn.shutdown();
            return Err(format!("codex failed to initialize: {err}"));
        }

        let writable_roots = self.writable_roots(scope);
        let (method, thread_id_param) = match &spec.mode {
            AttachMode::New { .. } => ("thread/start", None),
            AttachMode::Fork { parent_id, .. } => ("thread/fork", Some(parent_id.as_str())),
            AttachMode::Resume { fork_id, .. } => ("thread/resume", Some(fork_id.as_str())),
        };
        let params = self.thread_open_params(&work_dir, &writable_roots, thread_id_param);
        let response = match conn.rpc.call(method, &params, SESSION_OP_TIMEOUT) {
            Ok(resp) => resp,
            Err(err) => {
                conn.shutdown();
                return Err(format!("codex {method} failed: {err}"));
            }
        };
        let (fork_id, fork_path, summary) = match extract_thread_info(&response, spec.summary) {
            Ok(info) => info,
            Err(err) => {
                conn.shutdown();
                return Err(err);
            }
        };

        let existing_lock = spec.mode.into_lock();
        let fork_lock = match existing_lock {
            Some(lock) => lock,
            None => match acquire_fork_lock(&self.ledger, HARNESS, &fork_id) {
                Ok(lock) => lock,
                Err(err) => {
                    conn.shutdown();
                    return Err(err);
                }
            },
        };

        *conn.identity.lock().unwrap_or_else(PoisonError::into_inner) = Some(SessionIdentity {
            thread_id: fork_id.clone(),
            fork_path: fork_path.clone(),
            turn_sandbox_policy: None,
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
            conn.shutdown();
            drop(fork_lock);
            return Err(err);
        }
        prewarm_models_cache(&conn.rpc);

        let rpc = conn.rpc.clone();
        let shared = Arc::clone(&conn.shared);
        let identity = Arc::clone(&conn.identity);
        Ok(ActiveCodexSession {
            info: ActiveSessionInfo {
                id: fork_id,
                parent_id: spec.parent_id,
                cwd: work_dir,
                summary,
                fork_status: ForkStatus::ResumableFork,
            },
            fork_path,
            shared_daemon: false,
            ledger: self.ledger.clone(),
            rpc,
            shared,
            identity,
            owned: Mutex::new(Some(CodexOwnedResources {
                connection: conn,
                fork_lock: Some(fork_lock),
            })),
        })
    }
}

impl HeadlessHarness for CodexHarness {
    fn kind(&self) -> KnownAgent {
        KnownAgent::Codex
    }

    fn ledger(&self) -> Option<&ForkLedger> {
        Some(&self.ledger)
    }

    fn uses_fork_ledger_badges(&self) -> bool {
        #[cfg(unix)]
        {
            !(self.permissions == HeadlessPermissions::Auto
                && self.daemon_socket_path().is_some_and(|path| path.exists()))
        }
        #[cfg(not(unix))]
        {
            true
        }
    }

    fn discover_sessions(&self, scope: &ReviewScope) -> Vec<DiscoveredSession> {
        self.scan_sessions_for_scope(scope)
    }

    fn find_session(&self, hint: &str) -> Option<DiscoveredSession> {
        self.find_session_meta(hint)
    }

    fn attach(&self, id: &str, scope: &ReviewScope) -> Result<Arc<dyn HeadlessSession>, String> {
        #[cfg(unix)]
        if self.permissions == HeadlessPermissions::Auto {
            if let Some(session) = self.try_attach_shared_daemon(id, scope)? {
                return Ok(Arc::new(session));
            }
        }
        let spec = self.plan_forked_attach(id, scope)?;
        let session = self.spawn_and_attach_forked(spec, scope)?;
        Ok(Arc::new(session))
    }
}

fn initialize_app_server(rpc: &JsonRpc2Client) -> Result<(), String> {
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

fn prewarm_models_cache(rpc: &JsonRpc2Client) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": rpc.next_id(),
        "method": "model/list",
        "params": {},
    });
    let _ = rpc.write_value(&payload);
}

fn turn_start_params(thread_id: &str, message: &str, sandbox_policy: Option<&Value>) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "input": [
            {
                "type": "text",
                "text": message,
            }
        ],
    });
    if let Some(policy) = sandbox_policy {
        params["sandboxPolicy"] = policy.clone();
    }
    params
}

#[cfg(unix)]
fn merged_turn_sandbox_policy(response: &Value, required_roots: &[String]) -> Option<Value> {
    if required_roots.is_empty() {
        return None;
    }
    let sandbox = response.get("sandbox")?;
    if sandbox.get("type").and_then(Value::as_str) != Some("workspaceWrite") {
        return None;
    }
    let mut roots: Vec<String> = sandbox
        .get("writableRoots")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut changed = false;
    for req in required_roots {
        if !roots.iter().any(|existing| existing == req) {
            roots.push(req.clone());
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    let mut merged = sandbox.clone();
    merged["writableRoots"] = json!(roots);
    Some(merged)
}

#[cfg(unix)]
fn is_thread_active(response: &Value) -> bool {
    response
        .get("thread")
        .and_then(|t| t.get("status"))
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str)
        == Some("active")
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

#[cfg(unix)]
fn spawn_ws_reader(
    mut ws_reader: UnixWsReader,
    ws_sink: Arc<CodexWsSink>,
    ctx: ReaderContext,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut send_pong = |payload: &[u8]| ws_sink.write_pong(payload);
        while let Ok(Some(text)) = ws_reader.read_text_message(&mut send_pong) {
            if text.trim().is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<Value>(&text) {
                handle_incoming_record(&ctx, &record);
            }
        }
        finish_reader(&ctx);
    })
}

fn finish_reader(ctx: &ReaderContext) {
    let error_msg = ctx.rpc.disconnect_error();
    let waiter = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.active_turn_id = None;
        guard.lumiere_turn_ids.clear();
        guard.completed_before_ack = None;
        guard.last_turn_error = None;
        guard.direct_turn_start_id = None;
        guard.queued_turn_start_id = None;
        guard.turn.on_eof(error_msg.clone())
    };
    if let Some(tx) = waiter {
        let _ = tx.send(());
    }
    ctx.rpc.close_with_error(&error_msg);
}

fn handle_incoming_record(ctx: &ReaderContext, record: &Value) {
    let method = record.get("method").and_then(Value::as_str);
    let has_id = record.get("id").is_some_and(|id| !id.is_null());

    match (method, has_id) {
        (Some(method), true) => handle_server_request(ctx, method, record),
        (Some(method), false) => handle_server_notification(ctx, method, record.get("params")),
        (None, true) => handle_rpc_response(ctx, record),
        (None, false) => {}
    }
}

fn should_handle_shared_server_request(ctx: &ReaderContext, params: Option<&Value>) -> bool {
    if !ctx.is_shared_daemon {
        return true;
    }
    let active_thread = ctx
        .identity
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|id| id.thread_id.clone());
    let req_thread = params
        .and_then(|p| p.get("threadId").or_else(|| p.get("conversationId")))
        .and_then(Value::as_str);
    let (Some(active), Some(req)) = (active_thread.as_deref(), req_thread) else {
        return false;
    };
    if active != req {
        return false;
    }
    let guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(turn_id) = params.and_then(|p| p.get("turnId")).and_then(Value::as_str) {
        return guard.lumiere_turn_ids.contains(turn_id);
    }
    guard
        .active_turn_id
        .as_deref()
        .is_some_and(|tid| guard.lumiere_turn_ids.contains(tid))
}

fn handle_server_request(ctx: &ReaderContext, method: &str, record: &Value) {
    let Some(id) = record.get("id") else {
        return;
    };
    let params = record.get("params");
    if !should_handle_shared_server_request(ctx, params) {
        return;
    }
    let response = match build_server_request_result(
        method,
        params,
        ctx.permissions,
        ctx.lumiere_exe.as_deref(),
    ) {
        Some(result) => jsonrpc2_result_response(id, &result),
        None => jsonrpc2_method_not_found(id, method),
    };
    let _ = ctx.rpc.write_value(&response);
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
                    .is_some_and(|cmd| is_allowed_shell_wrapped_lumiere_command(cmd, lumiere_exe)),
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
                    .is_some_and(|argv| is_allowed_shell_wrapped_lumiere_argv(&argv, lumiere_exe)),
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

fn notification_matches_active_thread(ctx: &ReaderContext, params: Option<&Value>) -> bool {
    let Some(notif_thread) = params
        .and_then(|p| p.get("threadId"))
        .and_then(Value::as_str)
    else {
        return true;
    };
    let active_thread = ctx
        .identity
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(|id| id.thread_id.clone());
    active_thread.as_deref() == Some(notif_thread)
}

fn handle_server_notification(ctx: &ReaderContext, method: &str, params: Option<&Value>) {
    if !notification_matches_active_thread(ctx, params) {
        return;
    }
    match method {
        "turn/started" => {
            let turn_id = params.and_then(extract_turn_id);
            let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(unix)]
            {
                guard.saw_turn_notification = true;
            }
            if !guard.turn.exited && !guard.turn.detaching {
                guard.turn.in_flight = true;
                guard.turn.error = None;
                guard.last_turn_error = None;
                if let Some(tid) = turn_id {
                    guard.active_turn_id = Some(tid);
                }
                guard.turn.state = AgentState::Working;
            }
        }
        "turn/completed" => {
            let turn = params.and_then(|p| p.get("turn"));
            let turn_id = turn
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let status = turn
                .and_then(|t| t.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let error_detail = extract_codex_error(turn).or_else(|| extract_codex_error(params));
            let defer_to_ack = {
                let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
                #[cfg(unix)]
                {
                    guard.saw_turn_notification = true;
                }
                if !guard.turn.detaching && guard.direct_turn_start_id.is_some() {
                    guard.completed_before_ack = Some(EarlyTurnCompletion {
                        turn_id: turn_id.map(ToString::to_string),
                        status: status.to_string(),
                        error_detail: error_detail.clone(),
                    });
                    true
                } else {
                    false
                }
            };
            if !defer_to_ack {
                finalize_turn_completion(ctx, turn_id, status, error_detail);
            }
        }
        "error" => {
            let will_retry = params
                .and_then(|p| p.get("willRetry"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !will_retry {
                let detail =
                    extract_codex_error(params).unwrap_or_else(|| "codex turn failed".to_string());
                let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
                if !guard.turn.exited && !guard.turn.detaching {
                    if guard.turn.in_flight {
                        guard.last_turn_error = Some(detail);
                    } else {
                        guard.turn.set_recoverable_error(detail);
                    }
                }
            }
        }
        "thread/status/changed" => {
            let status_obj = params.and_then(|p| p.get("status"));
            let status_type = status_obj
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str);
            if status_type == Some("systemError") {
                handle_system_error_status(ctx, status_obj, params);
            }
        }
        _ => {}
    }
}

fn handle_system_error_status(
    ctx: &ReaderContext,
    status_obj: Option<&Value>,
    params: Option<&Value>,
) {
    let extracted = extract_codex_error(status_obj).or_else(|| extract_codex_error(params));
    let waiter = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.turn.exited || guard.turn.detaching {
            return;
        }
        if guard.turn.in_flight {
            if let Some(tid) = guard.active_turn_id.take() {
                guard.lumiere_turn_ids.remove(&tid);
            }
            let detail = extracted
                .or_else(|| guard.last_turn_error.take())
                .unwrap_or_else(|| "codex system error".to_string());
            guard
                .turn
                .on_turn_finished(TurnFinishOutcome::Failed(detail))
                .0
        } else if extracted.is_some()
            || guard.turn.state != AgentState::Error
            || guard.turn.error.is_none()
        {
            let detail = extracted.unwrap_or_else(|| "codex system error".to_string());
            guard.turn.set_recoverable_error(detail);
            None
        } else {
            None
        }
    };
    if let Some(tx) = waiter {
        let _ = tx.send(());
    }
}

fn extract_turn_id(value: &Value) -> Option<String> {
    value
        .get("turn")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_codex_error(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(err) = value.get("error") {
        if let Some(text) = err.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(text.to_string());
        }
        for key in ["message", "additionalDetails"] {
            if let Some(text) = err
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(text.to_string());
            }
        }
    }
    value
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn handle_rpc_response(ctx: &ReaderContext, record: &Value) {
    let Some(req_id) = record.get("id").and_then(Value::as_u64) else {
        return;
    };

    let rpc_sender = ctx.rpc.take_waiter(req_id);
    let (is_direct_turn_start, is_queued_turn_start) = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let direct = guard.direct_turn_start_id == Some(req_id);
        if direct {
            guard.direct_turn_start_id = None;
        }
        let queued = guard.queued_turn_start_id == Some(req_id);
        if queued {
            guard.queued_turn_start_id = None;
        }
        (direct, queued)
    };

    if is_direct_turn_start {
        let outcome = ctx.rpc.extract_result(record);
        let early_match = if let Ok(result) = &outcome {
            let turn_id = extract_turn_id(result);
            let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(tid) = &turn_id {
                guard.lumiere_turn_ids.insert(tid.clone());
                guard.active_turn_id = Some(tid.clone());
            }
            guard.completed_before_ack.take().and_then(|early| {
                let matches =
                    early.turn_id.is_none() || turn_id.is_none() || early.turn_id == turn_id;
                matches.then(|| EarlyTurnCompletion {
                    turn_id: early.turn_id.or(turn_id),
                    status: early.status,
                    error_detail: early.error_detail,
                })
            })
        } else {
            None
        };
        if let Some(early) = early_match {
            finalize_turn_completion(
                ctx,
                early.turn_id.as_deref(),
                &early.status,
                early.error_detail,
            );
        }
        if let Some(tx) = rpc_sender {
            let _ = tx.send(outcome);
        }
        return;
    }

    if let Some(tx) = rpc_sender {
        let _ = tx.send(ctx.rpc.extract_result(record));
        return;
    }
    if is_queued_turn_start {
        match ctx.rpc.extract_result(record) {
            Ok(result) => {
                ctx.shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .record_lumiere_turn_ack(extract_turn_id(&result));
            }
            Err(err) => {
                let closed = ctx.rpc.is_closed();
                let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
                guard.active_turn_id = None;
                if closed {
                    guard.turn.on_start_write_failed(true, &err);
                } else {
                    let _ = guard.turn.on_turn_finished(TurnFinishOutcome::Failed(err));
                }
            }
        }
    }
}

fn finalize_turn_completion(
    ctx: &ReaderContext,
    completed_turn_id: Option<&str>,
    status: &str,
    error_detail: Option<String>,
) {
    let identity = ctx
        .identity
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();

    let (waiter, next_dispatch) = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tid) = completed_turn_id {
            guard.lumiere_turn_ids.remove(tid);
        }
        guard.active_turn_id = None;
        let last_err = guard.last_turn_error.take();
        let outcome = match status {
            "failed" => {
                let detail = error_detail
                    .or(last_err)
                    .or_else(|| {
                        (guard.turn.state == AgentState::Error)
                            .then(|| guard.turn.error.as_ref().map(|e| e.detail().to_string()))
                            .flatten()
                    })
                    .unwrap_or_else(|| "codex turn failed".to_string());
                TurnFinishOutcome::Failed(detail)
            }
            "completed" => TurnFinishOutcome::Succeeded,
            _ => TurnFinishOutcome::Interrupted,
        };
        let (waiter, action) = guard.turn.on_turn_finished(outcome);
        let dispatch = match action {
            TurnFinishAction::DispatchNext(next_msg) => {
                if let Some(id_info) = &identity {
                    let next_id = ctx.rpc.next_id();
                    guard.queued_turn_start_id = Some(next_id);
                    Some((
                        next_id,
                        id_info.thread_id.clone(),
                        next_msg,
                        id_info.turn_sandbox_policy.clone(),
                    ))
                } else {
                    guard.turn.in_flight = false;
                    guard.turn.state = AgentState::Idle;
                    None
                }
            }
            TurnFinishAction::BecameIdle | TurnFinishAction::Stopped => None,
        };
        (waiter, dispatch)
    };

    if let Some(tx) = waiter {
        let _ = tx.send(());
    }

    if let Some((next_id, thread_id, message, sandbox_policy)) = next_dispatch {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": next_id,
            "method": "turn/start",
            "params": turn_start_params(&thread_id, &message, sandbox_policy.as_ref()),
        });
        if let Err(err) = ctx.rpc.write_value(&payload) {
            {
                let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
                guard.active_turn_id = None;
                guard.queued_turn_start_id = None;
                guard.turn.on_start_write_failed(true, &err);
            }
            ctx.rpc.close_with_error(&err);
        }
    } else if !ctx.is_shared_daemon {
        if let Some(SessionIdentity {
            thread_id,
            fork_path: Some(fork_path),
            ..
        }) = identity
        {
            if let Some(snapshot) = SessionSnapshot::from_path(&fork_path) {
                let _ = ctx
                    .ledger
                    .update_fork_snapshot(HARNESS, &thread_id, snapshot);
            }
        }
    }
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

fn filename_matches_session_id(path: &Path, id: &str) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    stem == id
        || stem
            .strip_suffix(id)
            .is_some_and(|prefix| prefix.ends_with('-'))
}

fn find_exact_session_by_filename(
    files: &[PathBuf],
    id: &str,
    names: &HashMap<String, String>,
) -> Option<DiscoveredSession> {
    for path in files {
        if !filename_matches_session_id(path, id) {
            continue;
        }
        if let Some((_, meta)) = parse_codex_session_file(path, names, None, Some(id)) {
            if meta.id == id {
                return Some(meta);
            }
        }
    }
    None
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
) -> Option<(Option<ScopeMatch>, DiscoveredSession)> {
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let snapshot = SessionSnapshot::from_metadata(&metadata);
    let updated_at = snapshot.map(SessionSnapshot::updated_at_secs);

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
        DiscoveredSession {
            id,
            cwd,
            summary,
            updated_at,
            snapshot,
            path: Some(path.to_path_buf()),
        },
    ))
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
    extract_text_content(payload.get("content")?, &["input_text", "text"], |text| {
        !is_injected_user_wrapper(text)
    })
}

fn is_injected_user_wrapper(text: &str) -> bool {
    text.starts_with("<environment_context>")
        || text.starts_with("<permissions instructions>")
        || text.starts_with("<INSTRUCTIONS>")
        || text.starts_with("<AGENTS.md")
        || text.starts_with("# AGENTS.md instructions for ")
        || text.starts_with("<turn_aborted>")
}
