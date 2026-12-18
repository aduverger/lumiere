//! Forked headless Antigravity (`agy`) agent host driven over `agy acp` stdio JSON-RPC 2.0.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use super::fork_ledger::{AttachPlan, ForkLedger, ForkLock, ForkRecord, SessionSnapshot};
#[cfg(test)]
use super::headless::HeadlessHost;
use super::headless::{
    acquire_fork_lock, collapse_whitespace, configure_headless_command, default_work_dir,
    extra_workspace_dirs, find_binary_on_path, is_allowed_lumiere_thread_command,
    jsonrpc2_method_not_found, jsonrpc2_result_response, match_session_hint, parse_rfc3339_millis,
    resolve_work_dir, spawn_ndjson_reader, ActiveSessionInfo, DiscoveredSession, EnqueueAction,
    HeadlessHarness, HeadlessSession, JsonRpc2Client, PipedChild, SessionStatus, StdioSink,
    TurnFinishAction, TurnFinishOutcome, TurnQueue, NEW_SESSION_ID, SUMMARY_MAX_CHARS,
};
use super::{AgentState, ForkStatus, HeadlessPermissions, KnownAgent, ReviewScope};

const HARNESS: &str = "agy";
const ACP_PROTOCOL_VERSION: u64 = 1;
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_OP_TIMEOUT: Duration = Duration::from_secs(15);
const DETACH_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LIST_PAGES: usize = 20;

#[cfg(test)]
pub(super) type AgyAcpHost = HeadlessHost<AgyHarness>;

struct AgySessionShared {
    turn: TurnQueue,
    in_flight_prompt_id: Option<u64>,
    pending_snapshot_refreshes: HashSet<u64>,
}

impl AgySessionShared {
    fn new() -> Self {
        Self {
            turn: TurnQueue::new(),
            in_flight_prompt_id: None,
            pending_snapshot_refreshes: HashSet::new(),
        }
    }
}

#[derive(Clone)]
struct ReaderContext {
    rpc: JsonRpc2Client,
    shared: Arc<Mutex<AgySessionShared>>,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    active_session_id: Arc<Mutex<Option<String>>>,
    lumiere_exe: Option<PathBuf>,
}

struct RunningAgyProcess {
    child: PipedChild,
    rpc: JsonRpc2Client,
    shared: Arc<Mutex<AgySessionShared>>,
    reader_handle: Option<thread::JoinHandle<()>>,
    active_session_id: Arc<Mutex<Option<String>>>,
    sandbox_dirs: HashSet<PathBuf>,
}

impl RunningAgyProcess {
    fn spawn(
        cmd: &mut Command,
        permissions: HeadlessPermissions,
        ledger: ForkLedger,
        sandbox_dirs: HashSet<PathBuf>,
    ) -> Result<Self, String> {
        let (child, stdout) = PipedChild::spawn(cmd, HARNESS)?;
        let sink = Arc::new(StdioSink::new(
            HARNESS,
            child.stdin(),
            child.stderr_buffer(),
        ));
        let rpc = JsonRpc2Client::new(HARNESS, sink);
        let shared = Arc::new(Mutex::new(AgySessionShared::new()));
        let active_session_id = Arc::new(Mutex::new(None));
        let lumiere_exe = std::env::current_exe().ok();

        let ctx = ReaderContext {
            rpc: rpc.clone(),
            shared: Arc::clone(&shared),
            permissions,
            ledger,
            active_session_id: Arc::clone(&active_session_id),
            lumiere_exe,
        };
        let eof_ctx = ctx.clone();
        let reader_handle = spawn_ndjson_reader(
            stdout,
            move |record| handle_stdout_record(&ctx, record),
            move || handle_stdout_eof(&eof_ctx),
        );
        Ok(Self {
            child,
            rpc,
            shared,
            reader_handle: Some(reader_handle),
            active_session_id,
            sandbox_dirs,
        })
    }

    fn is_exited(&self) -> bool {
        is_agy_disconnected(&self.rpc, &self.shared)
    }

    fn covers_dirs(&self, work_dir: &Path, extra_dirs: &[PathBuf]) -> bool {
        let work_ok =
            !work_dir.is_dir() || self.sandbox_dirs.contains(&canonical_or_self(work_dir));
        work_ok
            && extra_dirs
                .iter()
                .filter(|dir| dir.is_dir())
                .all(|dir| self.sandbox_dirs.contains(&canonical_or_self(dir)))
    }

    fn shutdown(mut self) {
        {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.turn.detaching = true;
            guard.turn.queued_prompts.clear();
            guard.pending_snapshot_refreshes.clear();
        }
        self.rpc.close_with_error("agy session detached");
        self.child.shutdown(self.reader_handle.take());
    }
}

struct WarmProcess {
    rpc: JsonRpc2Client,
    shared: Arc<Mutex<AgySessionShared>>,
    active_session_id: Arc<Mutex<Option<String>>>,
    reused: bool,
}

impl WarmProcess {
    fn is_exited(&self) -> bool {
        is_agy_disconnected(&self.rpc, &self.shared)
    }
}

struct ActiveAgySession {
    info: ActiveSessionInfo,
    ledger: ForkLedger,
    rpc: JsonRpc2Client,
    shared: Arc<Mutex<AgySessionShared>>,
    active_session_id: Arc<Mutex<Option<String>>>,
    process_slot: Arc<Mutex<Option<RunningAgyProcess>>>,
    fork_lock: Mutex<Option<ForkLock>>,
}

impl Drop for ActiveAgySession {
    fn drop(&mut self) {
        self.detach();
    }
}

impl HeadlessSession for ActiveAgySession {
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
        let prompt_req_id = {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if self.rpc.is_closed() {
                drop(guard);
                return Err(self.rpc.disconnect_error());
            }
            match guard.turn.enqueue_or_start(message) {
                Ok(EnqueueAction::Queued) => return Ok(()),
                Ok(EnqueueAction::StartNow) => {
                    let req_id = self.rpc.next_id();
                    guard.in_flight_prompt_id = Some(req_id);
                    req_id
                }
                Err(()) => {
                    drop(guard);
                    return Err(self.rpc.disconnect_error());
                }
            }
        };

        if let Err(err) = write_prompt_request(&self.rpc, prompt_req_id, &self.info.id, message) {
            {
                let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
                if guard.in_flight_prompt_id == Some(prompt_req_id) {
                    guard.in_flight_prompt_id = None;
                }
                guard.turn.on_start_write_failed(true, &err);
            }
            self.rpc.close_with_error(&err);
            return Err(err);
        }
        Ok(())
    }

    fn detach(&self) {
        let fork_lock = self
            .fork_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(fork_lock) = fork_lock else {
            return;
        };

        *self
            .active_session_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;

        let cancel_rx = {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending_snapshot_refreshes.clear();
            guard.turn.begin_detach()
        };
        if let Some(rx) = cancel_rx {
            let _ = self
                .rpc
                .notify("session/cancel", &json!({ "sessionId": self.info.id }));
            let _ = rx.recv_timeout(DETACH_SNAPSHOT_TIMEOUT);
        }

        let stuck_or_exited = {
            let mut guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.turn.detaching = false;
            guard.turn.interrupt_waiter = None;
            let unhealthy =
                guard.turn.exited || self.rpc.is_closed() || guard.in_flight_prompt_id.is_some();
            if !unhealthy {
                guard.turn.state = AgentState::Idle;
                guard.turn.error = None;
            }
            unhealthy
        };

        if !stuck_or_exited {
            match fetch_single_snapshot(&self.rpc, &self.info.id, DETACH_SNAPSHOT_TIMEOUT) {
                Ok(Some(snapshot)) => {
                    let _ = self
                        .ledger
                        .update_fork_snapshot(HARNESS, &self.info.id, snapshot);
                }
                Ok(None) if self.info.parent_id.is_none() => {
                    let _ = self.ledger.remove_record(HARNESS, &self.info.id);
                }
                Err(_) if self.rpc.is_closed() => {
                    reset_process_if_same(&self.process_slot, &self.rpc);
                }
                _ => {}
            }
        } else {
            reset_process_if_same(&self.process_slot, &self.rpc);
        }
        drop(fork_lock);
    }
}

struct OpenedSession {
    fork_id: String,
    parent_id: Option<String>,
    parent_snapshot: Option<SessionSnapshot>,
    fork_snapshot: Option<SessionSnapshot>,
    work_dir: PathBuf,
    summary: String,
    fork_lock: ForkLock,
}

pub(super) struct AgyHarness {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    shutting_down: AtomicBool,
    process: Arc<Mutex<Option<RunningAgyProcess>>>,
}

#[cfg(test)]
impl AgyAcpHost {
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
    ) -> Self {
        Self::new(AgyHarness::with_test_paths(binary, permissions, state_dir))
    }
}

impl AgyHarness {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        Some(Self {
            binary,
            permissions,
            ledger,
            shutting_down: AtomicBool::new(false),
            process: Arc::new(Mutex::new(None)),
        })
    }

    #[cfg(test)]
    pub(super) fn with_test_paths(
        binary: PathBuf,
        permissions: HeadlessPermissions,
        state_dir: PathBuf,
    ) -> Self {
        Self {
            binary,
            permissions,
            ledger: ForkLedger::in_state_dir(state_dir),
            shutting_down: AtomicBool::new(false),
            process: Arc::new(Mutex::new(None)),
        }
    }

    fn build_command(
        &self,
        work_dir: &Path,
        extra_dirs: &[PathBuf],
    ) -> (Command, HashSet<PathBuf>) {
        let mut cmd = Command::new(&self.binary);
        cmd.arg("acp");
        let mut sandbox_dirs = HashSet::new();
        if self.permissions == HeadlessPermissions::Auto {
            let state_dir = self.ledger.state_dir();
            let _ = std::fs::create_dir_all(state_dir);
            cmd.arg("--sandbox").arg("--add-dir").arg(state_dir);
            if work_dir.is_dir() {
                sandbox_dirs.insert(canonical_or_self(work_dir));
            }
            for extra in extra_dirs {
                if extra.is_dir() && sandbox_dirs.insert(canonical_or_self(extra)) {
                    cmd.arg("--add-dir").arg(extra);
                }
            }
        }
        configure_headless_command(&mut cmd, Some(work_dir));
        (cmd, sandbox_dirs)
    }

    fn ensure_process(
        &self,
        work_dir: &Path,
        extra_dirs: &[PathBuf],
    ) -> Result<WarmProcess, String> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("agy host is shutting down".to_string());
        }
        let need_sandbox_dirs = self.permissions == HeadlessPermissions::Auto;
        let dead = {
            let mut slot = self.process.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(proc) = slot.as_ref() {
                let dirs_ok = !need_sandbox_dirs || proc.covers_dirs(work_dir, extra_dirs);
                if !proc.is_exited() && dirs_ok {
                    return Ok(WarmProcess {
                        rpc: proc.rpc.clone(),
                        shared: Arc::clone(&proc.shared),
                        active_session_id: Arc::clone(&proc.active_session_id),
                        reused: true,
                    });
                }
            }
            slot.take()
        };
        if let Some(dead) = dead {
            dead.shutdown();
        }

        let (mut cmd, sandbox_dirs) = self.build_command(work_dir, extra_dirs);
        let proc = RunningAgyProcess::spawn(
            &mut cmd,
            self.permissions,
            self.ledger.clone(),
            sandbox_dirs,
        )?;
        if let Err(err) = initialize_acp(&proc.rpc) {
            proc.shutdown();
            return Err(format!("agy failed to initialize: {err}"));
        }

        let (result, extra) = {
            let mut slot = self.process.lock().unwrap_or_else(PoisonError::into_inner);
            if self.shutting_down.load(Ordering::SeqCst) {
                (Err("agy host is shutting down".to_string()), Some(proc))
            } else if let Some(existing) = slot.as_ref().filter(|p| {
                !p.is_exited() && (!need_sandbox_dirs || p.covers_dirs(work_dir, extra_dirs))
            }) {
                (
                    Ok(WarmProcess {
                        rpc: existing.rpc.clone(),
                        shared: Arc::clone(&existing.shared),
                        active_session_id: Arc::clone(&existing.active_session_id),
                        reused: true,
                    }),
                    Some(proc),
                )
            } else {
                let warm = WarmProcess {
                    rpc: proc.rpc.clone(),
                    shared: Arc::clone(&proc.shared),
                    active_session_id: Arc::clone(&proc.active_session_id),
                    reused: false,
                };
                let prev = slot.replace(proc);
                (Ok(warm), prev)
            }
        };
        if let Some(extra) = extra {
            extra.shutdown();
        }
        result
    }

    fn shutdown_process(&self) {
        let to_stop = self
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(proc) = to_stop {
            proc.shutdown();
        }
    }

    fn fetch_all_sessions(
        &self,
        work_dir: &Path,
        extra_dirs: &[PathBuf],
    ) -> Result<Vec<DiscoveredSession>, String> {
        let warm = self.ensure_process(work_dir, extra_dirs)?;
        match fetch_session_list(&warm.rpc, LIST_TIMEOUT) {
            Ok(sessions) => Ok(sessions),
            Err(_) if warm.reused && warm.is_exited() => {
                reset_process_if_same(&self.process, &warm.rpc);
                let fresh = self.ensure_process(work_dir, extra_dirs)?;
                let result = fetch_session_list(&fresh.rpc, LIST_TIMEOUT);
                if result.is_err() && fresh.is_exited() {
                    reset_process_if_same(&self.process, &fresh.rpc);
                }
                result
            }
            Err(err) => {
                if warm.is_exited() {
                    reset_process_if_same(&self.process, &warm.rpc);
                }
                Err(err)
            }
        }
    }

    fn open_new_session(
        &self,
        rpc: &JsonRpc2Client,
        work_dir: PathBuf,
    ) -> Result<OpenedSession, String> {
        let response = rpc
            .call(
                "session/new",
                &json!({
                    "cwd": work_dir.display().to_string(),
                    "mcpServers": [],
                }),
                SESSION_OP_TIMEOUT,
            )
            .map_err(|err| format!("agy session/new failed: {err}"))?;
        let fork_id = extract_session_id(&response, "session/new")?;
        maybe_set_session_mode(rpc, self.permissions, &fork_id, &response)?;
        let fork_lock = acquire_fork_lock(&self.ledger, HARNESS, &fork_id)?;
        Ok(OpenedSession {
            fork_id,
            parent_id: None,
            parent_snapshot: None,
            fork_snapshot: None,
            work_dir,
            summary: "New agy session".to_string(),
            fork_lock,
        })
    }

    fn open_existing_session(
        &self,
        rpc: &JsonRpc2Client,
        id: &str,
        scope: &ReviewScope,
    ) -> Result<OpenedSession, String> {
        let sessions = fetch_session_list(rpc, LIST_TIMEOUT)?;
        let meta = match_session_hint(&sessions, id)
            .cloned()
            .ok_or_else(|| format!("agy session not found: {id}"))?;
        let snapshots = snapshots_by_id(&sessions);
        let work_dir = resolve_work_dir(&meta.cwd, scope);

        match self
            .ledger
            .plan_attach_session_with(HARNESS, &meta.id, meta.snapshot, |record| {
                snapshots.get(record.fork_id.as_str()).copied()
            }) {
            AttachPlan::ResumeFork { record, lock } => {
                let response = rpc
                    .call(
                        "session/resume",
                        &json!({
                            "sessionId": record.fork_id,
                            "cwd": work_dir.display().to_string(),
                            "mcpServers": [],
                        }),
                        SESSION_OP_TIMEOUT,
                    )
                    .map_err(|err| format!("agy session/resume failed: {err}"))?;
                maybe_set_session_mode(rpc, self.permissions, &record.fork_id, &response)?;
                let has_parent = record.parent_id.is_some();
                let fork_snapshot = snapshots
                    .get(record.fork_id.as_str())
                    .copied()
                    .or(record.fork_snapshot);
                Ok(OpenedSession {
                    fork_id: record.fork_id,
                    parent_id: record.parent_id,
                    parent_snapshot: has_parent.then_some(meta.snapshot).flatten(),
                    fork_snapshot,
                    work_dir,
                    summary: meta.summary,
                    fork_lock: lock,
                })
            }
            AttachPlan::ForkParent => {
                let response = rpc
                    .call(
                        "session/fork",
                        &json!({
                            "sessionId": meta.id,
                            "cwd": work_dir.display().to_string(),
                            "mcpServers": [],
                        }),
                        SESSION_OP_TIMEOUT,
                    )
                    .map_err(|err| format!("agy session/fork failed: {err}"))?;
                let fork_id = extract_session_id(&response, "session/fork")?;
                maybe_set_session_mode(rpc, self.permissions, &fork_id, &response)?;
                let fork_lock = acquire_fork_lock(&self.ledger, HARNESS, &fork_id)?;
                Ok(OpenedSession {
                    fork_id,
                    parent_id: Some(meta.id),
                    parent_snapshot: meta.snapshot,
                    fork_snapshot: None,
                    work_dir,
                    summary: meta.summary,
                    fork_lock,
                })
            }
        }
    }

    fn open_session(
        &self,
        rpc: &JsonRpc2Client,
        id: &str,
        scope: &ReviewScope,
        default_dir: PathBuf,
    ) -> Result<OpenedSession, String> {
        if id == NEW_SESSION_ID {
            self.open_new_session(rpc, default_dir)
        } else {
            self.open_existing_session(rpc, id, scope)
        }
    }

    fn spawn_and_attach(&self, id: &str, scope: &ReviewScope) -> Result<ActiveAgySession, String> {
        let default_dir = default_work_dir(scope);
        let extra_dirs = extra_workspace_dirs(scope, &default_dir);

        let mut warm = self.ensure_process(&default_dir, &extra_dirs)?;
        let opened = match self.open_session(&warm.rpc, id, scope, default_dir.clone()) {
            Ok(opened) => opened,
            Err(_) if warm.reused && warm.is_exited() => {
                reset_process_if_same(&self.process, &warm.rpc);
                warm = self.ensure_process(&default_dir, &extra_dirs)?;
                self.open_session(&warm.rpc, id, scope, default_dir)?
            }
            Err(err) => {
                if warm.is_exited() {
                    reset_process_if_same(&self.process, &warm.rpc);
                }
                return Err(err);
            }
        };

        let WarmProcess {
            rpc,
            shared,
            active_session_id,
            ..
        } = warm;

        {
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.turn.reset_for_reuse();
            guard.pending_snapshot_refreshes.clear();
        }
        *active_session_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(opened.fork_id.clone());

        let record = ForkRecord {
            harness: HARNESS.to_string(),
            parent_id: opened.parent_id.clone(),
            parent_snapshot: opened.parent_snapshot,
            fork_id: opened.fork_id.clone(),
            fork_path: None,
            fork_snapshot: opened.fork_snapshot,
            created_at: 0,
            updated_at: 0,
        };
        if let Err(err) = self.ledger.upsert_record(record) {
            *active_session_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
            drop(opened.fork_lock);
            return Err(err);
        }
        if opened.fork_snapshot.is_none() {
            let refresh_id = rpc.next_id();
            shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pending_snapshot_refreshes
                .insert(refresh_id);
            request_async_snapshot_refresh(&rpc, &shared, refresh_id);
        }

        Ok(ActiveAgySession {
            info: ActiveSessionInfo {
                id: opened.fork_id,
                parent_id: opened.parent_id,
                cwd: opened.work_dir,
                summary: opened.summary,
                fork_status: ForkStatus::ResumableFork,
            },
            ledger: self.ledger.clone(),
            rpc,
            shared,
            active_session_id,
            process_slot: Arc::clone(&self.process),
            fork_lock: Mutex::new(Some(opened.fork_lock)),
        })
    }
}

impl Drop for AgyHarness {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl HeadlessHarness for AgyHarness {
    fn kind(&self) -> KnownAgent {
        KnownAgent::Agy
    }

    fn ledger(&self) -> Option<&ForkLedger> {
        Some(&self.ledger)
    }

    fn discover_sessions(&self, scope: &ReviewScope) -> Vec<DiscoveredSession> {
        let work_dir = default_work_dir(scope);
        let extra_dirs = extra_workspace_dirs(scope, &work_dir);
        self.fetch_all_sessions(&work_dir, &extra_dirs)
            .unwrap_or_default()
    }

    fn find_session(&self, hint: &str) -> Option<DiscoveredSession> {
        let sessions = self.fetch_all_sessions(Path::new(""), &[]).ok()?;
        match_session_hint(&sessions, hint).cloned()
    }

    fn attach(
        &self,
        id: &str,
        scope: &ReviewScope,
        _cached: Option<&DiscoveredSession>,
    ) -> Result<Arc<dyn HeadlessSession>, String> {
        let session = self.spawn_and_attach(id, scope)?;
        Ok(Arc::new(session))
    }

    fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.shutdown_process();
    }
}

fn is_agy_disconnected(rpc: &JsonRpc2Client, shared: &Mutex<AgySessionShared>) -> bool {
    rpc.is_closed()
        || shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .turn
            .exited
}

fn canonical_or_self(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn reset_process_if_same(slot: &Mutex<Option<RunningAgyProcess>>, rpc: &JsonRpc2Client) {
    let to_stop = {
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if guard
            .as_ref()
            .is_some_and(|proc| proc.rpc.same_connection(rpc))
        {
            guard.take()
        } else {
            None
        }
    };
    if let Some(proc) = to_stop {
        proc.shutdown();
    }
}

fn initialize_acp(rpc: &JsonRpc2Client) -> Result<(), String> {
    rpc.call(
        "initialize",
        &json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {},
            "clientInfo": {
                "name": "lumiere",
                "version": env!("CARGO_PKG_VERSION"),
            },
        }),
        INIT_TIMEOUT,
    )?;
    Ok(())
}

fn fetch_session_list(
    rpc: &JsonRpc2Client,
    timeout: Duration,
) -> Result<Vec<DiscoveredSession>, String> {
    let mut all = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_cursors = HashSet::new();
    let mut cursor: Option<String> = None;

    for _ in 0..MAX_LIST_PAGES {
        let params = match &cursor {
            Some(token) => json!({ "cursor": token }),
            None => json!({}),
        };
        let result = rpc.call("session/list", &params, timeout)?;
        append_session_page(&result, &mut seen_ids, &mut all);
        let next = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        match next {
            Some(token) if seen_cursors.insert(token.clone()) => cursor = Some(token),
            _ => break,
        }
    }
    Ok(all)
}

fn append_session_page(
    result: &Value,
    seen_ids: &mut HashSet<String>,
    all: &mut Vec<DiscoveredSession>,
) {
    let Some(items) = result.get("sessions").and_then(Value::as_array) else {
        return;
    };
    for meta in items.iter().filter_map(parse_session_entry) {
        if seen_ids.insert(meta.id.clone()) {
            all.push(meta);
        }
    }
}

fn fetch_single_snapshot(
    rpc: &JsonRpc2Client,
    session_id: &str,
    timeout: Duration,
) -> Result<Option<SessionSnapshot>, String> {
    let sessions = fetch_session_list(rpc, timeout)?;
    Ok(sessions
        .into_iter()
        .find(|s| s.id == session_id)
        .and_then(|s| s.snapshot))
}

fn parse_session_entry(entry: &Value) -> Option<DiscoveredSession> {
    let id = entry
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let cwd = entry
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_default();
    let title = entry
        .get("title")
        .and_then(Value::as_str)
        .map(|raw| collapse_whitespace(raw, SUMMARY_MAX_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(untitled session)".to_string());
    let updated_ms = entry
        .get("updatedAt")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_millis);
    let updated_at = updated_ms.map(|ms| ms / 1_000);
    let snapshot = updated_ms.map(SessionSnapshot::from_millis);
    Some(DiscoveredSession {
        id,
        cwd,
        summary: title,
        updated_at,
        snapshot,
        path: None,
    })
}

fn snapshots_by_id(sessions: &[DiscoveredSession]) -> HashMap<&str, SessionSnapshot> {
    sessions
        .iter()
        .filter_map(|session| Some((session.id.as_str(), session.snapshot?)))
        .collect()
}

fn extract_session_id(result: &Value, method: &str) -> Result<String, String> {
    result
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| format!("agy {method} response did not include sessionId"))
}

fn maybe_set_session_mode(
    rpc: &JsonRpc2Client,
    permissions: HeadlessPermissions,
    session_id: &str,
    session_response: &Value,
) -> Result<(), String> {
    let target_mode = match permissions {
        HeadlessPermissions::Auto => "auto",
        HeadlessPermissions::ReadOnly => "default",
    };
    let Some(modes) = session_response.get("modes") else {
        return Ok(());
    };
    if modes.get("currentModeId").and_then(Value::as_str) == Some(target_mode) {
        return Ok(());
    }
    let has_target = modes
        .get("availableModes")
        .and_then(Value::as_array)
        .is_some_and(|list| {
            list.iter()
                .any(|mode| mode.get("id").and_then(Value::as_str) == Some(target_mode))
        });
    if !has_target {
        return Ok(());
    }
    rpc.call(
        "session/set_mode",
        &json!({
            "sessionId": session_id,
            "modeId": target_mode,
        }),
        SESSION_OP_TIMEOUT,
    )
    .map(|_| ())
    .map_err(|err| format!("agy session/set_mode failed: {err}"))
}

fn write_prompt_request(
    rpc: &JsonRpc2Client,
    req_id: u64,
    session_id: &str,
    message: &str,
) -> Result<(), String> {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [
                {
                    "type": "text",
                    "text": message,
                }
            ],
        },
    });
    rpc.write_value(&payload)
}

fn handle_stdout_eof(ctx: &ReaderContext) {
    let error_msg = ctx.rpc.disconnect_error();
    let waiter = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.in_flight_prompt_id = None;
        guard.pending_snapshot_refreshes.clear();
        guard.turn.on_eof(error_msg.clone())
    };
    if let Some(tx) = waiter {
        let _ = tx.send(());
    }
    ctx.rpc.close_with_error(&error_msg);
}

fn handle_stdout_record(ctx: &ReaderContext, record: &Value) {
    let has_method = record.get("method").and_then(Value::as_str);
    let has_id = record.get("id").is_some_and(|id| !id.is_null());

    match (has_method, has_id) {
        (Some(method), true) => handle_agent_request(ctx, method, record),
        (None, true) => handle_rpc_response(ctx, record),
        _ => {}
    }
}

fn handle_agent_request(ctx: &ReaderContext, method: &str, record: &Value) {
    let Some(id) = record.get("id") else {
        return;
    };
    let response = if method == "session/request_permission" {
        let outcome = decide_permission_outcome(
            ctx.permissions,
            record.get("params"),
            ctx.lumiere_exe.as_deref(),
        );
        jsonrpc2_result_response(id, &json!({ "outcome": outcome }))
    } else {
        jsonrpc2_method_not_found(id, method)
    };
    let _ = ctx.rpc.write_value(&response);
}

fn decide_permission_outcome(
    permissions: HeadlessPermissions,
    params: Option<&Value>,
    lumiere_exe: Option<&Path>,
) -> Value {
    let options = params
        .and_then(|p| p.get("options"))
        .and_then(Value::as_array);
    let allow = match permissions {
        HeadlessPermissions::Auto => params
            .and_then(|p| p.get("toolCall"))
            .is_none_or(|tool_call| is_auto_sandbox_tool_call(tool_call, lumiere_exe)),
        HeadlessPermissions::ReadOnly => params
            .and_then(|p| p.get("toolCall"))
            .is_some_and(|tool_call| is_readonly_tool_call(tool_call, lumiere_exe)),
    };

    let selected = if allow {
        pick_option_id(options, &["allow_once", "allow_always"])
            .or_else(|| first_option_id(options))
    } else {
        pick_option_id(options, &["reject_once", "reject_always"])
    };
    match selected {
        Some(option_id) => json!({
            "outcome": "selected",
            "optionId": option_id,
        }),
        None => json!({ "outcome": "cancelled" }),
    }
}

fn pick_option_id<'a>(
    options: Option<&'a Vec<Value>>,
    preferred_kinds: &[&str],
) -> Option<&'a str> {
    let options = options?;
    for wanted in preferred_kinds {
        if let Some(id) = options.iter().find_map(|opt| {
            let kind = opt.get("kind").and_then(Value::as_str)?;
            (*wanted == kind)
                .then(|| opt.get("optionId").and_then(Value::as_str))
                .flatten()
        }) {
            return Some(id);
        }
    }
    None
}

fn first_option_id(options: Option<&Vec<Value>>) -> Option<&str> {
    options?
        .first()
        .and_then(|opt| opt.get("optionId"))
        .and_then(Value::as_str)
}

fn is_auto_sandbox_tool_call(tool_call: &Value, lumiere_exe: Option<&Path>) -> bool {
    if !requests_sandbox_bypass(tool_call) {
        return true;
    }
    extract_command_line(tool_call)
        .is_some_and(|cmd| is_allowed_lumiere_thread_command(cmd, lumiere_exe))
}

fn requests_sandbox_bypass(tool_call: &Value) -> bool {
    let Some(raw_input) = tool_call.get("rawInput") else {
        return false;
    };
    ["BypassSandbox", "bypassSandbox", "bypass_sandbox"]
        .iter()
        .any(|key| raw_input.get(key).and_then(Value::as_bool) == Some(true))
}

fn is_readonly_tool_call(tool_call: &Value, lumiere_exe: Option<&Path>) -> bool {
    let kind = tool_call
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "read" | "search" | "think" | "fetch" => true,
        "execute" => extract_command_line(tool_call)
            .is_some_and(|cmd| is_allowed_lumiere_thread_command(cmd, lumiere_exe)),
        _ => false,
    }
}

fn extract_command_line(tool_call: &Value) -> Option<&str> {
    let raw_input = tool_call.get("rawInput")?;
    if let Some(cmd) = raw_input.as_str() {
        return Some(cmd);
    }
    for key in ["CommandLine", "commandLine", "command", "cmd"] {
        if let Some(cmd) = raw_input.get(key).and_then(Value::as_str) {
            return Some(cmd);
        }
    }
    None
}

fn handle_rpc_response(ctx: &ReaderContext, record: &Value) {
    let Some(req_id) = record.get("id").and_then(Value::as_u64) else {
        return;
    };

    if let Some(tx) = ctx.rpc.take_waiter(req_id) {
        let _ = tx.send(ctx.rpc.extract_result(record));
        return;
    }

    let (is_prompt, is_snapshot_refresh) = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        let prompt = guard.in_flight_prompt_id == Some(req_id);
        let snapshot = guard.pending_snapshot_refreshes.remove(&req_id);
        (prompt, snapshot)
    };

    if is_prompt {
        handle_prompt_response(ctx, req_id, &ctx.rpc.extract_result(record));
        return;
    }
    if is_snapshot_refresh {
        if let Ok(result) = ctx.rpc.extract_result(record) {
            apply_async_snapshot_refresh(ctx, &result);
        }
    }
}

fn handle_prompt_response(ctx: &ReaderContext, req_id: u64, outcome: &Result<Value, String>) {
    enum NextAction {
        None,
        Dispatch {
            next_id: u64,
            session_id: String,
            message: String,
        },
        RefreshSnapshot {
            refresh_id: u64,
        },
    }

    let session_id = ctx
        .active_session_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();

    let (waiter, next_action) = {
        let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.in_flight_prompt_id != Some(req_id) {
            return;
        }
        let turn_outcome = match outcome {
            Ok(_) => TurnFinishOutcome::Succeeded,
            Err(err) => TurnFinishOutcome::Failed(err.clone()),
        };
        let (waiter, action) = guard.turn.on_turn_finished(turn_outcome);
        let next = match action {
            TurnFinishAction::DispatchNext(next_msg) => {
                if let Some(sid) = session_id {
                    let next_id = ctx.rpc.next_id();
                    guard.in_flight_prompt_id = Some(next_id);
                    NextAction::Dispatch {
                        next_id,
                        session_id: sid,
                        message: next_msg,
                    }
                } else {
                    guard.in_flight_prompt_id = None;
                    guard.turn.in_flight = false;
                    guard.turn.state = AgentState::Idle;
                    NextAction::None
                }
            }
            TurnFinishAction::BecameIdle => {
                guard.in_flight_prompt_id = None;
                let refresh_id = ctx.rpc.next_id();
                guard.pending_snapshot_refreshes.insert(refresh_id);
                NextAction::RefreshSnapshot { refresh_id }
            }
            TurnFinishAction::Stopped => {
                guard.in_flight_prompt_id = None;
                NextAction::None
            }
        };
        (waiter, next)
    };

    if let Some(tx) = waiter {
        let _ = tx.send(());
    }

    match next_action {
        NextAction::None => {}
        NextAction::Dispatch {
            next_id,
            session_id,
            message,
        } => {
            if let Err(err) = write_prompt_request(&ctx.rpc, next_id, &session_id, &message) {
                {
                    let mut guard = ctx.shared.lock().unwrap_or_else(PoisonError::into_inner);
                    if guard.in_flight_prompt_id == Some(next_id) {
                        guard.in_flight_prompt_id = None;
                    }
                    guard.turn.on_start_write_failed(true, &err);
                }
                ctx.rpc.close_with_error(&err);
            }
        }
        NextAction::RefreshSnapshot { refresh_id } => {
            request_async_snapshot_refresh(&ctx.rpc, &ctx.shared, refresh_id);
        }
    }
}

fn request_async_snapshot_refresh(
    rpc: &JsonRpc2Client,
    shared: &Mutex<AgySessionShared>,
    refresh_id: u64,
) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": refresh_id,
        "method": "session/list",
        "params": {},
    });
    if rpc.write_value(&payload).is_err() {
        shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_snapshot_refreshes
            .remove(&refresh_id);
    }
}

fn apply_async_snapshot_refresh(ctx: &ReaderContext, result: &Value) {
    let Some(fork_id) = ctx
        .active_session_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    let Some(items) = result.get("sessions").and_then(Value::as_array) else {
        return;
    };
    let Some(snapshot) = items
        .iter()
        .filter_map(parse_session_entry)
        .find(|entry| entry.id == fork_id)
        .and_then(|entry| entry.snapshot)
    else {
        return;
    };
    let _ = ctx.ledger.update_fork_snapshot(HARNESS, &fork_id, snapshot);
}
