//! Forked headless Pi agent host driven over `pi --mode rpc` stdio JSONL.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use super::fork_ledger::{ForkLedger, ForkLock, ForkRecord, SessionSnapshot};
#[cfg(test)]
use super::headless::HeadlessHost;
use super::headless::{
    acquire_fork_lock, await_pending_response, collapse_whitespace, configure_headless_command,
    default_work_dir, exit_error_message, expand_tilde, extract_text_content, fail_pending_waiters,
    finalize_file_fork_on_detach, find_binary_on_path, find_session_in_jsonl_files,
    plan_file_session_attach, resolve_write_error, scan_jsonl_head_and_tail, scan_matching_subdirs,
    spawn_ndjson_reader, write_json_line, ActiveSessionInfo, DiscoveredSession, FileAttachAction,
    FileAttachPlan, HeadlessHarness, HeadlessSession, PendingRequests, PipedChild, SessionStatus,
    StderrBuffer, SUMMARY_MAX_CHARS,
};
use super::{
    AgentError, AgentState, ForkStatus, HeadlessPermissions, KnownAgent, PromptMode, ReviewScope,
};

const HARNESS: &str = "pi";
const DIRECT_SESSION_PREFIX: &str = "direct:";
const CALLER_PI_FLAGS_ENV: &str = "LUMIERE_PI_CALLER_FLAGS";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const PROMPT_ACK_TIMEOUT: Duration = Duration::from_secs(10);
const HEAD_SCAN_LIMIT: usize = 128 * 1024;
const TAIL_SCAN_LIMIT: usize = 32 * 1024;
const READ_ONLY_TOOLS: &str = "read,grep,find,ls,lumiere_reply,lumiere_thread_show";
const READ_ONLY_SHIM_FILE: &str = "pi-readonly-tools.js";
const PI_READONLY_SHIM_JS: &str = include_str!("pi_readonly_shim.mjs");

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CallerPiFlags {
    pub(super) tool_flags: Vec<String>,
    pub(super) exclude_tools: Vec<String>,
    pub(super) no_approve: bool,
    pub(super) no_extensions: bool,
    pub(super) no_context_files: bool,
    pub(super) no_skills: bool,
    pub(super) no_session: bool,
    pub(super) provider: Option<String>,
    pub(super) model: Option<String>,
}

pub(super) fn parse_caller_pi_flags(raw: &str) -> CallerPiFlags {
    let Ok(tokens) = serde_json::from_str::<Vec<String>>(raw) else {
        return CallerPiFlags::default();
    };
    let mut parsed = CallerPiFlags::default();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "--no-approve" | "-na" => {
                parsed.no_approve = true;
                i += 1;
            }
            "--no-extensions" | "-ne" => {
                parsed.no_extensions = true;
                i += 1;
            }
            "--no-context-files" | "-nc" => {
                parsed.no_context_files = true;
                i += 1;
            }
            "--no-skills" | "-ns" => {
                parsed.no_skills = true;
                i += 1;
            }
            "--no-session" => {
                parsed.no_session = true;
                i += 1;
            }
            "--provider" => {
                if let Some(value) = tokens.get(i + 1).filter(|v| !v.is_empty()) {
                    parsed.provider = Some(value.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--model" => {
                if let Some(value) = tokens.get(i + 1).filter(|v| !v.is_empty()) {
                    parsed.model = Some(value.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--no-tools" | "-nt" | "--no-builtin-tools" | "-nbt" | "--no-mcp" => {
                parsed.tool_flags.push(tokens[i].clone());
                i += 1;
            }
            "--tools" | "-t" => {
                // Preserve explicit empty allowlists (`--tools ""`) so Pi keeps all tools disabled.
                if let Some(value) = tokens.get(i + 1) {
                    parsed.tool_flags.push(tokens[i].clone());
                    parsed.tool_flags.push(value.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            "--exclude-tools" | "-xt" => {
                if let Some(value) = tokens.get(i + 1).filter(|v| !v.is_empty()) {
                    parsed.exclude_tools.push(tokens[i].clone());
                    parsed.exclude_tools.push(value.clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    parsed
}

#[cfg(test)]
pub(super) type PiRpcHost = HeadlessHost<PiHarness>;

struct PiSessionShared {
    state: AgentState,
    error: Option<AgentError>,
    exited: bool,
    detaching: bool,
    settled_seq: u64,
}

impl PiSessionShared {
    fn new() -> Self {
        Self {
            state: AgentState::Idle,
            error: None,
            exited: false,
            detaching: false,
            settled_seq: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct ForkIdentity {
    fork_id: String,
    fork_path: Option<PathBuf>,
}

struct RunningPiProcess {
    child: PipedChild,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stderr: StderrBuffer,
    shared: Arc<Mutex<PiSessionShared>>,
    pending: Arc<Mutex<PendingRequests<String>>>,
    reader_handle: Option<thread::JoinHandle<()>>,
    next_req_id: Arc<AtomicU64>,
    fork_identity: Arc<Mutex<Option<ForkIdentity>>>,
}

impl RunningPiProcess {
    fn spawn(cmd: &mut Command, ledger: ForkLedger) -> Result<Self, String> {
        let (child, stdout) = PipedChild::spawn(cmd, HARNESS)?;
        let stdin = child.stdin();
        let stderr = child.stderr_buffer();
        let shared = Arc::new(Mutex::new(PiSessionShared::new()));
        let pending = Arc::new(Mutex::new(PendingRequests::new()));
        let fork_identity = Arc::new(Mutex::new(None));

        let ctx = ReaderContext {
            stdin: Arc::clone(&stdin),
            shared: Arc::clone(&shared),
            pending: Arc::clone(&pending),
            stderr: stderr.clone(),
            ledger,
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
            pending,
            reader_handle: Some(reader_handle),
            next_req_id: Arc::new(AtomicU64::new(1)),
            fork_identity,
        })
    }

    fn shutdown(mut self) {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .detaching = true;
        let waiters = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close_and_drain();
        fail_pending_waiters(waiters, "pi session detached");
        self.child.shutdown(self.reader_handle.take());
    }
}

#[derive(Clone)]
struct ReaderContext {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<PiSessionShared>>,
    pending: Arc<Mutex<PendingRequests<String>>>,
    stderr: StderrBuffer,
    ledger: ForkLedger,
    fork_identity: Arc<Mutex<Option<ForkIdentity>>>,
}

struct PiOwnedResources {
    process: RunningPiProcess,
    fork_lock: Option<ForkLock>,
}

struct ActivePiSession {
    info: ActiveSessionInfo,
    fork_path: Option<PathBuf>,
    ledger: ForkLedger,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stderr: StderrBuffer,
    shared: Arc<Mutex<PiSessionShared>>,
    pending: Arc<Mutex<PendingRequests<String>>>,
    next_req_id: Arc<AtomicU64>,
    owned: Mutex<Option<PiOwnedResources>>,
}

impl Drop for ActivePiSession {
    fn drop(&mut self) {
        self.detach();
    }
}

impl HeadlessSession for ActivePiSession {
    fn info(&self) -> ActiveSessionInfo {
        self.info.clone()
    }

    fn current_status(&self) -> SessionStatus {
        let shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.exited {
            SessionStatus {
                state: AgentState::Error,
                error: shared.error.clone(),
            }
        } else {
            SessionStatus {
                state: shared.state.clone(),
                error: (shared.state == AgentState::Error)
                    .then(|| shared.error.clone())
                    .flatten(),
            }
        }
    }

    fn send_message(&self, message: &str) -> Result<(), String> {
        let seq_before = {
            let guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.exited {
                return Err(exit_error_message(HARNESS, &self.stderr));
            }
            guard.settled_seq
        };

        let response = send_rpc_command(
            &self.stdin,
            &self.shared,
            &self.pending,
            &self.stderr,
            &self.next_req_id,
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
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.exited && guard.settled_seq == seq_before {
                guard.state = AgentState::Working;
                guard.error = None;
            }
        }
        Ok(())
    }

    fn detach(&self) {
        let owned = self
            .owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(PiOwnedResources { process, fork_lock }) = owned else {
            return;
        };
        process.shutdown();
        if let Some(fork_lock) = fork_lock {
            finalize_file_fork_on_detach(
                &self.ledger,
                HARNESS,
                &self.info.id,
                self.fork_path.as_deref(),
            );
            drop(fork_lock);
        }
    }
}

pub(super) struct PiHarness {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    session_dir_override: Option<PathBuf>,
    agent_dir_override: Option<PathBuf>,
    caller_flags: CallerPiFlags,
}

#[cfg(test)]
impl PiRpcHost {
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
        session_dir_override: Option<PathBuf>,
        agent_dir_override: Option<PathBuf>,
    ) -> Self {
        Self::new(PiHarness::with_test_paths(
            binary,
            permissions,
            state_dir,
            session_dir_override,
            agent_dir_override,
        ))
    }
}

impl PiHarness {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        let caller_flags = std::env::var(CALLER_PI_FLAGS_ENV)
            .ok()
            .map(|raw| parse_caller_pi_flags(&raw))
            .unwrap_or_default();
        Some(Self {
            binary,
            permissions,
            ledger,
            session_dir_override: None,
            agent_dir_override: None,
            caller_flags,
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
            caller_flags: CallerPiFlags::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_caller_flags(mut self, flags: CallerPiFlags) -> Self {
        self.caller_flags = flags;
        self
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

    fn session_dirs_for_scope(&self, scope: &ReviewScope) -> Vec<PathBuf> {
        if let Some(custom_dir) = self.effective_session_dir() {
            vec![custom_dir]
        } else if let Some(root) = self.sessions_root() {
            matching_session_dirs(&root, scope)
        } else {
            Vec::new()
        }
    }

    fn scan_sessions_for_scope(&self, scope: &ReviewScope) -> Vec<DiscoveredSession> {
        let mut found = Vec::new();
        let mut seen_ids = HashSet::new();
        for dir in self.session_dirs_for_scope(scope) {
            for path in list_jsonl_files(&dir) {
                let Some(meta) = parse_pi_session_file(&path) else {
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
            return parse_pi_session_file(hint_path);
        }

        if let Some(scope) = scope {
            if let Some(meta) = find_session_in_dirs(self.session_dirs_for_scope(scope), hint) {
                return Some(meta);
            }
        }

        find_session_in_dirs(self.all_session_dirs(), hint)
    }

    fn all_session_dirs(&self) -> Vec<PathBuf> {
        if let Some(custom_dir) = self.effective_session_dir() {
            return vec![custom_dir];
        }
        let Some(root) = self.sessions_root() else {
            return Vec::new();
        };
        scan_matching_subdirs(&root, |_| true)
    }

    fn finish_command(&self, cmd: &mut Command, work_dir: &Path) -> Result<(), String> {
        if let Some(session_dir) = &self.session_dir_override {
            cmd.arg("--session-dir").arg(session_dir);
        }
        if let Some(agent_dir) = &self.agent_dir_override {
            cmd.env("PI_CODING_AGENT_DIR", agent_dir);
        }
        if self.caller_flags.no_approve {
            cmd.arg("--no-approve");
        }
        if self.caller_flags.no_extensions {
            cmd.arg("--no-extensions");
        }
        if self.caller_flags.no_context_files {
            cmd.arg("--no-context-files");
        }
        if self.caller_flags.no_skills {
            cmd.arg("--no-skills");
        }
        if let (Some(provider), Some(model)) =
            (&self.caller_flags.provider, &self.caller_flags.model)
        {
            cmd.args(["--provider", provider, "--model", model]);
        }
        if self.permissions == HeadlessPermissions::ReadOnly {
            let shim_path = ensure_readonly_shim(self.ledger.state_dir())?;
            cmd.args(["--tools", READ_ONLY_TOOLS, "--no-mcp", "-e"])
                .arg(&shim_path);
        }
        cmd.args(&self.caller_flags.exclude_tools);
        cmd.env_remove(CALLER_PI_FLAGS_ENV);
        configure_headless_command(cmd, Some(work_dir));
        Ok(())
    }

    fn build_command(&self, action: &FileAttachAction, work_dir: &Path) -> Result<Command, String> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["--mode", "rpc"]);

        match action {
            FileAttachAction::New => {
                if self.caller_flags.no_session {
                    cmd.arg("--no-session");
                }
                if self.permissions == HeadlessPermissions::Auto {
                    cmd.args(&self.caller_flags.tool_flags);
                }
            }
            FileAttachAction::Fork {
                parent_id,
                parent_path,
            } => {
                let parent_path = parent_path
                    .as_deref()
                    .ok_or_else(|| format!("pi session path unavailable: {parent_id}"))?;
                cmd.arg("--fork").arg(parent_path);
            }
            FileAttachAction::Resume { record, .. } => {
                match &record.fork_path {
                    Some(path) => cmd.arg("--session").arg(path),
                    None => cmd.arg("--session").arg(&record.fork_id),
                };
            }
        }

        self.finish_command(&mut cmd, work_dir)?;
        Ok(cmd)
    }

    fn make_active_session(
        &self,
        info: ActiveSessionInfo,
        fork_path: Option<PathBuf>,
        proc: RunningPiProcess,
        fork_lock: Option<ForkLock>,
    ) -> ActivePiSession {
        let stdin = Arc::clone(&proc.stdin);
        let stderr = proc.stderr.clone();
        let shared = Arc::clone(&proc.shared);
        let pending = Arc::clone(&proc.pending);
        let next_req_id = Arc::clone(&proc.next_req_id);
        ActivePiSession {
            info,
            fork_path,
            ledger: self.ledger.clone(),
            stdin,
            stderr,
            shared,
            pending,
            next_req_id,
            owned: Mutex::new(Some(PiOwnedResources {
                process: proc,
                fork_lock,
            })),
        }
    }

    fn spawn_direct_session(
        &self,
        path: &Path,
        scope: &ReviewScope,
        cached: Option<&DiscoveredSession>,
    ) -> Result<ActivePiSession, String> {
        if !path.is_file() {
            return Err(format!("pi session file not found: {}", path.display()));
        }
        let meta = cached.cloned().or_else(|| parse_pi_session_file(path));
        let work_dir = meta
            .as_ref()
            .map_or_else(|| default_work_dir(scope), |m| m.cwd.clone());
        let fallback_summary = meta.map_or_else(|| "(session)".to_string(), |m| m.summary);

        let mut cmd = Command::new(&self.binary);
        cmd.args(["--mode", "rpc", "--session"]).arg(path);
        cmd.args(&self.caller_flags.tool_flags);
        self.finish_command(&mut cmd, &work_dir)?;

        let proc = RunningPiProcess::spawn(&mut cmd, self.ledger.clone())?;
        let (session_id, session_path, summary) = match fetch_initial_state(&proc, fallback_summary)
        {
            Ok(info) => info,
            Err(err) => {
                proc.shutdown();
                return Err(err);
            }
        };

        Ok(self.make_active_session(
            ActiveSessionInfo {
                id: session_id,
                parent_id: None,
                cwd: work_dir,
                summary,
                fork_status: ForkStatus::None,
            },
            session_path,
            proc,
            None,
        ))
    }

    fn spawn_and_handshake(&self, plan: FileAttachPlan) -> Result<ActivePiSession, String> {
        let mut cmd = self.build_command(&plan.action, &plan.work_dir)?;

        let proc = RunningPiProcess::spawn(&mut cmd, self.ledger.clone())?;
        let (fork_id, fork_path, summary) = match fetch_initial_state(&proc, plan.summary) {
            Ok(info) => info,
            Err(err) => {
                proc.shutdown();
                return Err(err);
            }
        };

        let fork_lock = match plan.action {
            FileAttachAction::Resume { lock, .. } => lock,
            FileAttachAction::New | FileAttachAction::Fork { .. } => {
                match acquire_fork_lock(&self.ledger, HARNESS, &fork_id) {
                    Ok(lock) => lock,
                    Err(err) => {
                        proc.shutdown();
                        return Err(err);
                    }
                }
            }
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
            parent_id: plan.parent_id.clone(),
            parent_snapshot: plan.parent_snapshot,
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

        Ok(self.make_active_session(
            ActiveSessionInfo {
                id: fork_id,
                parent_id: plan.parent_id,
                cwd: plan.work_dir,
                summary,
                fork_status: ForkStatus::ResumableFork,
            },
            fork_path,
            proc,
            Some(fork_lock),
        ))
    }
}

impl HeadlessHarness for PiHarness {
    fn kind(&self) -> KnownAgent {
        KnownAgent::Pi
    }

    fn ledger(&self) -> Option<&ForkLedger> {
        Some(&self.ledger)
    }

    fn prompt_mode(&self) -> PromptMode {
        if self.permissions == HeadlessPermissions::ReadOnly {
            PromptMode::PiTools
        } else {
            PromptMode::ShellCli
        }
    }

    fn discover_sessions(&self, scope: &ReviewScope) -> Vec<DiscoveredSession> {
        self.scan_sessions_for_scope(scope)
    }

    fn find_session(&self, hint: &str) -> Option<DiscoveredSession> {
        if let Some(raw_path) = hint.strip_prefix(DIRECT_SESSION_PREFIX) {
            let path = Path::new(raw_path);
            if !path.is_file() {
                return None;
            }
            let mut meta = parse_pi_session_file(path)?;
            meta.id = hint.to_string();
            return Some(meta);
        }
        self.find_session_meta(hint, None)
    }

    fn attach(
        &self,
        id: &str,
        scope: &ReviewScope,
        cached: Option<&DiscoveredSession>,
    ) -> Result<Arc<dyn HeadlessSession>, String> {
        if let Some(raw_path) = id.strip_prefix(DIRECT_SESSION_PREFIX) {
            let path = Path::new(raw_path);
            if self.permissions == HeadlessPermissions::Auto {
                let session = self.spawn_direct_session(path, scope, cached)?;
                return Ok(Arc::new(session));
            }
            if !path.is_file() {
                return Err(format!("pi session file not found: {}", path.display()));
            }
            let meta = parse_pi_session_file(path)
                .ok_or_else(|| format!("cannot read pi session file: {}", path.display()))?;
            let work_dir = if meta.cwd.is_dir() {
                meta.cwd
            } else {
                default_work_dir(scope)
            };
            // Read-only direct launches always create a fresh fork rather than consulting
            // ForkLedger for resume eligibility, so a resumed standalone session file is never
            // reopened with `--session` and mutated with read-only tool removals.
            let plan = FileAttachPlan {
                action: FileAttachAction::Fork {
                    parent_id: meta.id.clone(),
                    parent_path: Some(path.to_path_buf()),
                },
                work_dir,
                parent_id: Some(meta.id),
                parent_snapshot: meta.snapshot,
                summary: meta.summary,
            };
            let session = self.spawn_and_handshake(plan)?;
            return Ok(Arc::new(session));
        }
        let plan = plan_file_session_attach(HARNESS, &self.ledger, id, scope, cached, || {
            self.find_session_meta(id, Some(scope))
        })?;
        let session = self.spawn_and_handshake(plan)?;
        Ok(Arc::new(session))
    }
}

fn fetch_initial_state(
    proc: &RunningPiProcess,
    fallback_summary: String,
) -> Result<(String, Option<PathBuf>, String), String> {
    let state_data = send_rpc_command(
        &proc.stdin,
        &proc.shared,
        &proc.pending,
        &proc.stderr,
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

fn ensure_readonly_shim(state_dir: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(state_dir)
        .map_err(|err| format!("cannot create {}: {err}", state_dir.display()))?;
    let path = state_dir.join(READ_ONLY_SHIM_FILE);
    if fs::read(&path).is_ok_and(|existing| existing == PI_READONLY_SHIM_JS.as_bytes()) {
        return Ok(path);
    }
    let tmp_path = state_dir.join(format!("{READ_ONLY_SHIM_FILE}.{}.tmp", std::process::id()));
    fs::write(&tmp_path, PI_READONLY_SHIM_JS)
        .map_err(|err| format!("cannot write {}: {err}", tmp_path.display()))?;
    fs::rename(&tmp_path, &path)
        .map_err(|err| format!("cannot replace {}: {err}", path.display()))?;
    Ok(path)
}

fn send_rpc_command(
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    shared: &Arc<Mutex<PiSessionShared>>,
    pending: &Arc<Mutex<PendingRequests<String>>>,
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

    let rx = {
        let mut guard = pending.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(rx) = guard.register(req_id.clone()) else {
            drop(guard);
            return Err(exit_error_message(HARNESS, stderr));
        };
        rx
    };

    if let Err(err) = write_json_line(stdin, &line, HARNESS, stderr) {
        let mut state_guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        state_guard.exited = true;
        if !state_guard.detaching {
            state_guard.state = AgentState::Error;
            state_guard.error = Some(AgentError::Fatal(err.clone()));
        }
        drop(state_guard);
        return resolve_write_error(pending, &req_id, &rx, err, || {
            exit_error_message(HARNESS, stderr)
        });
    }

    await_pending_response(
        pending,
        &req_id,
        &rx,
        timeout,
        "pi did not respond in time",
        || exit_error_message(HARNESS, stderr),
    )
}

fn handle_stdout_eof(ctx: &ReaderContext) {
    let error_msg = exit_error_message(HARNESS, &ctx.stderr);
    {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.exited = true;
        if !guard.detaching {
            guard.state = AgentState::Error;
            guard.error = Some(AgentError::Fatal(error_msg.clone()));
        }
    }
    let waiters = ctx
        .pending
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
        "response" => handle_rpc_response(ctx, record),
        "extension_ui_request" => handle_extension_ui_request(&ctx.stdin, &ctx.stderr, record),
        "agent_start" => {
            let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if !guard.exited {
                guard.state = AgentState::Working;
                guard.error = None;
            }
        }
        "agent_settled" => {
            {
                let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
                if !guard.exited {
                    guard.state = AgentState::Idle;
                    guard.error = None;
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
        .pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take(&req_id.to_string());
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

fn handle_extension_ui_request(
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    stderr: &StderrBuffer,
    record: &Value,
) {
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
        let _ = write_json_line(stdin, &line, HARNESS, stderr);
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

    scan_matching_subdirs(sessions_root, |name| {
        exact_names.contains(name)
            || (name.ends_with("--")
                && root_prefixes
                    .iter()
                    .any(|prefix| name.starts_with(prefix.as_str())))
    })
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

fn find_session_in_dirs(dirs: Vec<PathBuf>, hint: &str) -> Option<DiscoveredSession> {
    let files: Vec<PathBuf> = dirs
        .into_iter()
        .flat_map(|dir| list_jsonl_files(&dir))
        .collect();
    find_session_in_jsonl_files(files, hint, parse_pi_session_file)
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

fn parse_pi_session_file(path: &Path) -> Option<DiscoveredSession> {
    let metadata = fs::metadata(path).ok()?;
    let snapshot = SessionSnapshot::from_metadata(&metadata);
    let updated_at = snapshot.map(SessionSnapshot::updated_at_secs);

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

    Some(DiscoveredSession {
        id,
        cwd,
        summary,
        updated_at,
        snapshot,
        path: Some(path.to_path_buf()),
    })
}

fn extract_user_message_text(entry: &Value) -> Option<String> {
    let message = entry.get("message")?;
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    extract_text_content(message.get("content")?, &["text"], |_| true)
}
