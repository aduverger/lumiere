//! Forked headless Claude Code agent host driven over `claude -p --input-format stream-json
//! --output-format stream-json --verbose` bidirectional NDJSON.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::fork_ledger::{AttachPlan, ForkLedger, ForkLock, ForkRecord, SessionSnapshot};
#[cfg(test)]
use super::headless::HeadlessHost;
use super::headless::{
    acquire_fork_lock, await_pending_response, collapse_whitespace, configure_headless_command,
    default_work_dir, exit_error_message, expand_tilde, extra_workspace_dirs, extract_text_content,
    fail_pending_waiters, finalize_file_fork_on_detach, find_binary_on_path,
    is_allowed_lumiere_thread_command, resolve_work_dir, resolve_write_error,
    scan_jsonl_head_and_tail, scan_matching_subdirs, spawn_ndjson_reader, write_json_line,
    ActiveSessionInfo, DiscoveredSession, EnqueueAction, HeadlessHarness, HeadlessSession,
    PendingRequests, PipedChild, SessionStatus, StderrBuffer, TurnFinishAction, TurnFinishOutcome,
    TurnQueue, NEW_SESSION_ID, SUMMARY_MAX_CHARS,
};
use super::{AgentState, ForkStatus, HeadlessPermissions, KnownAgent, ReviewScope};

const HARNESS: &str = "claude";
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(2);
const HEAD_SCAN_LIMIT: usize = 128 * 1024;
const TAIL_SCAN_LIMIT: usize = 32 * 1024;
const ENCODED_PREFIX_LIMIT: usize = 200;
const READ_ONLY_TOOLS: &str = "Read,Grep,Glob,Bash";
const READ_ONLY_ALLOWED_TOOLS: &str = "Read,Grep,Glob";
const READ_ONLY_SETTINGS_JSON: &str = r#"{"permissions":{"ask":["Bash"]}}"#;

static UUID_COUNTER: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
pub(super) type ClaudeStreamHost = HeadlessHost<ClaudeHarness>;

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
    turn: TurnQueue,
    last_result_error: Option<String>,
}

impl ClaudeSessionShared {
    fn new() -> Self {
        Self {
            turn: TurnQueue::new(),
            last_result_error: None,
        }
    }
}

struct RunningClaudeProcess {
    child: PipedChild,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stderr: StderrBuffer,
    shared: Arc<Mutex<ClaudeSessionShared>>,
    pending_control: Arc<Mutex<PendingRequests<String>>>,
    reader_handle: Option<thread::JoinHandle<()>>,
    next_req_id: Arc<AtomicU64>,
    fork_identity: Arc<Mutex<ForkIdentity>>,
}

#[derive(Clone)]
struct ReaderContext {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<ClaudeSessionShared>>,
    pending_control: Arc<Mutex<PendingRequests<String>>>,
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
        let (child, stdout) = PipedChild::spawn(cmd, HARNESS)?;
        let stdin = child.stdin();
        let stderr = child.stderr_buffer();
        let shared = Arc::new(Mutex::new(ClaudeSessionShared::new()));
        let pending_control = Arc::new(Mutex::new(PendingRequests::new()));
        let fork_identity = Arc::new(Mutex::new(identity));
        let lumiere_exe = std::env::current_exe().ok();

        let ctx = ReaderContext {
            stdin: Arc::clone(&stdin),
            shared: Arc::clone(&shared),
            pending_control: Arc::clone(&pending_control),
            stderr: stderr.clone(),
            permissions,
            ledger,
            projects_root,
            lumiere_exe,
            fork_identity: Arc::clone(&fork_identity),
        };
        let eof_ctx = ctx.clone();
        let reader_handle = spawn_ndjson_reader(
            stdout,
            move |record| handle_stdout_record(&ctx, record),
            move || handle_stdout_eof(&eof_ctx),
        );
        Ok(Self {
            child,
            stdin,
            stderr,
            shared,
            pending_control,
            reader_handle: Some(reader_handle),
            next_req_id: Arc::new(AtomicU64::new(1)),
            fork_identity,
        })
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

        let rx = {
            let mut guard = self
                .pending_control
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(rx) = guard.register(req_id.clone()) else {
                drop(guard);
                return Err(claude_exit_error(&self.shared, &self.stderr));
            };
            rx
        };

        if let Err(err) = write_json_line(&self.stdin, &line, HARNESS, &self.stderr) {
            return resolve_write_error(&self.pending_control, &req_id, &rx, err, || {
                claude_exit_error(&self.shared, &self.stderr)
            });
        }

        let timeout_msg = format!("claude did not respond to {subtype} in time");
        await_pending_response(
            &self.pending_control,
            &req_id,
            &rx,
            timeout,
            &timeout_msg,
            || claude_exit_error(&self.shared, &self.stderr),
        )
    }

    fn shutdown(mut self) -> ForkIdentity {
        let wait_interrupt = self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .turn
            .begin_detach();
        let waiters = self
            .pending_control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close_and_drain();
        fail_pending_waiters(waiters, "claude session detached");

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
                if write_json_line(&self.stdin, &line, HARNESS, &self.stderr).is_ok() {
                    let _ = rx.recv_timeout(INTERRUPT_TIMEOUT);
                }
            }
        }

        self.child.shutdown(self.reader_handle.take());
        self.fork_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct ClaudeOwnedResources {
    process: RunningClaudeProcess,
    fork_lock: ForkLock,
}

struct ActiveClaudeSession {
    info: ActiveSessionInfo,
    ledger: ForkLedger,
    projects_root: Option<PathBuf>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stderr: StderrBuffer,
    shared: Arc<Mutex<ClaudeSessionShared>>,
    owned: Mutex<Option<ClaudeOwnedResources>>,
}

impl Drop for ActiveClaudeSession {
    fn drop(&mut self) {
        self.detach();
    }
}

impl HeadlessSession for ActiveClaudeSession {
    fn info(&self) -> ActiveSessionInfo {
        self.info.clone()
    }

    fn current_status(&self) -> SessionStatus {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .turn
            .current_status()
    }

    fn send_message(&self, message: &str) -> Result<(), String> {
        let action = {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.turn.enqueue_or_start(message) {
                Ok(action) => {
                    guard.last_result_error = None;
                    action
                }
                Err(()) => {
                    drop(guard);
                    return Err(claude_exit_error(&self.shared, &self.stderr));
                }
            }
        };

        if action == EnqueueAction::Queued {
            return Ok(());
        }

        if let Err(err) = write_user_message(&self.stdin, &self.stderr, &self.info.id, message) {
            self.shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .turn
                .on_start_write_failed(true, &err);
            return Err(err);
        }
        Ok(())
    }

    fn detach(&self) {
        let owned = self
            .owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(ClaudeOwnedResources { process, fork_lock }) = owned else {
            return;
        };
        let identity = process.shutdown();
        let resolved_path = resolve_fork_path(self.projects_root.as_deref(), &identity);
        finalize_file_fork_on_detach(
            &self.ledger,
            HARNESS,
            &identity.fork_id,
            resolved_path.as_deref(),
        );
        drop(fork_lock);
    }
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

pub(super) struct ClaudeHarness {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    config_dir_override: Option<PathBuf>,
}

#[cfg(test)]
impl ClaudeStreamHost {
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
        config_dir_override: Option<PathBuf>,
    ) -> Self {
        Self::new(ClaudeHarness::with_test_paths(
            binary,
            permissions,
            state_dir,
            config_dir_override,
        ))
    }
}

impl ClaudeHarness {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        Some(Self {
            binary,
            permissions,
            ledger,
            config_dir_override: None,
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

    fn scan_sessions_for_scope(&self, scope: &ReviewScope) -> Vec<DiscoveredSession> {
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
                if scope.match_cwd(&meta.cwd).is_none() {
                    continue;
                }
                if seen_ids.insert(meta.id.clone()) {
                    found.push(meta);
                }
            }
        }
        found
    }

    fn find_session_meta(
        &self,
        hint: &str,
        scope: Option<&ReviewScope>,
    ) -> Option<DiscoveredSession> {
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

        let all_dirs = scan_matching_subdirs(&root, |_| true);
        find_session_in_dirs(&all_dirs, hint)
    }

    fn plan_attach(&self, id: &str, scope: &ReviewScope) -> Result<AttachSpec, String> {
        if id == NEW_SESSION_ID {
            let work_dir = default_work_dir(scope);
            let fork_id = generate_uuid_v4();
            let fork_lock = acquire_fork_lock(&self.ledger, HARNESS, &fork_id)?;
            let fork_path = self.expected_session_path(&work_dir, &fork_id);
            let extra_dirs = extra_workspace_dirs(scope, &work_dir);
            return Ok(AttachSpec {
                mode: SpawnMode::New,
                fork_id,
                work_dir,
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
        let work_dir = resolve_work_dir(&meta.cwd, scope);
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
                let fork_lock = acquire_fork_lock(&self.ledger, HARNESS, &fork_id)?;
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
        // Only disable nonessential traffic on Lumiere-owned standalone sessions (`parent_id: None`).
        // Setting this on a forked session alters Claude's tool/feature flags relative to the
        // interactive parent and invalidates the parent's prompt cache.
        if spec.parent_id.is_none()
            && std::env::var_os("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC").is_none()
        {
            cmd.env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
        }
        configure_headless_command(&mut cmd, Some(&spec.work_dir));
        cmd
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
        let projects_root = self.projects_root();

        let proc = RunningClaudeProcess::spawn(
            &mut cmd,
            self.permissions,
            self.ledger.clone(),
            projects_root.clone(),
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

        let stdin = Arc::clone(&proc.stdin);
        let stderr = proc.stderr.clone();
        let shared = Arc::clone(&proc.shared);
        Ok(ActiveClaudeSession {
            info: ActiveSessionInfo {
                id: fork_id,
                parent_id,
                cwd: work_dir,
                summary,
                fork_status: ForkStatus::ResumableFork,
            },
            ledger: self.ledger.clone(),
            projects_root,
            stdin,
            stderr,
            shared,
            owned: Mutex::new(Some(ClaudeOwnedResources {
                process: proc,
                fork_lock,
            })),
        })
    }
}

impl HeadlessHarness for ClaudeHarness {
    fn kind(&self) -> KnownAgent {
        KnownAgent::Claude
    }

    fn ledger(&self) -> Option<&ForkLedger> {
        Some(&self.ledger)
    }

    fn discover_sessions(&self, scope: &ReviewScope) -> Vec<DiscoveredSession> {
        self.scan_sessions_for_scope(scope)
    }

    fn find_session(&self, hint: &str) -> Option<DiscoveredSession> {
        self.find_session_meta(hint, None)
    }

    fn attach(&self, id: &str, scope: &ReviewScope) -> Result<Arc<dyn HeadlessSession>, String> {
        let spec = self.plan_attach(id, scope)?;
        let session = self.spawn_and_handshake(spec)?;
        Ok(Arc::new(session))
    }
}

fn claude_exit_error(shared: &Mutex<ClaudeSessionShared>, stderr: &StderrBuffer) -> String {
    let stderr_msg = exit_error_message(HARNESS, stderr);
    let last_result_error = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .last_result_error
        .clone();
    format_claude_exit_error(stderr_msg, last_result_error.as_deref())
}

fn format_claude_exit_error(stderr_msg: String, last_result_error: Option<&str>) -> String {
    if stderr_msg.starts_with("claude exited: ") {
        return stderr_msg;
    }
    if let Some(detail) = last_result_error {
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

fn handle_stdout_eof(ctx: &ReaderContext) {
    let stderr_msg = exit_error_message(HARNESS, &ctx.stderr);
    let (error_msg, interrupt_waiter) = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let msg = format_claude_exit_error(stderr_msg, guard.last_result_error.as_deref());
        let waiter = guard.turn.on_eof(msg.clone());
        (msg, waiter)
    };
    if let Some(waiter) = interrupt_waiter {
        let _ = waiter.send(());
    }
    let waiters = ctx
        .pending_control
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .close_and_drain();
    fail_pending_waiters(waiters, &error_msg);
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
            if !guard.turn.exited && guard.turn.in_flight {
                guard.turn.state = AgentState::Working;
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
        .pending_control
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take(&req_id.to_string());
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

    let (waiter, action) = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = if is_error {
            guard.last_result_error.clone_from(&error_detail);
            TurnFinishOutcome::Failed(
                error_detail.unwrap_or_else(|| "claude turn failed".to_string()),
            )
        } else {
            guard.last_result_error = None;
            TurnFinishOutcome::Succeeded
        };
        guard.turn.on_turn_finished(outcome)
    };
    if let Some(waiter) = waiter {
        let _ = waiter.send(());
    }

    if let TurnFinishAction::DispatchNext(prompt) = action {
        let fork_id = ctx
            .fork_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fork_id
            .clone();
        if let Err(err) = write_user_message(&ctx.stdin, &ctx.stderr, &fork_id, &prompt) {
            ctx.shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .turn
                .on_start_write_failed(true, &err);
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
    for dir in scan_matching_subdirs(projects_root, |name| {
        prefixes.iter().any(|prefix| name.starts_with(prefix))
    }) {
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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

    scan_matching_subdirs(projects_root, |name| {
        exact_names.contains(name)
            || root_prefixes
                .iter()
                .any(|prefix| name.starts_with(prefix.as_str()))
    })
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

fn find_session_in_dirs(dirs: &[PathBuf], hint: &str) -> Option<DiscoveredSession> {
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
) -> Option<DiscoveredSession> {
    let id = path.file_stem()?.to_str()?.to_string();
    if id.is_empty() || id.starts_with("agent-") {
        return None;
    }
    let indexed = index.get(&id);
    if indexed.is_some_and(|entry| entry.is_sidechain) {
        return None;
    }

    let metadata = fs::metadata(path).ok()?;
    let snapshot = SessionSnapshot::from_metadata(&metadata);
    let updated_at = snapshot.map(SessionSnapshot::updated_at_secs);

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

    Some(DiscoveredSession {
        id,
        cwd,
        summary,
        updated_at,
        snapshot,
        path: Some(path.to_path_buf()),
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
    extract_text_content(message.get("content")?, &["text"], |text| {
        !is_wrapper_prompt(text)
    })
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
