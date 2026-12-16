//! Forked headless Antigravity (`agy`) agent host driven over `agy acp` stdio JSON-RPC 2.0.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use super::fork_ledger::{
    AttachPlan, ForkLedger, ForkLock, ForkRecord, LedgerSnapshot, SessionSnapshot,
};
use super::headless::{
    collapse_whitespace, exit_error_message, find_binary_on_path,
    is_allowed_lumiere_thread_command, parse_rfc3339_millis, read_lf_line, shutdown_child,
    write_json_line, StderrBuffer, StderrCollector, SHUTDOWN_GRACE,
};
use super::{
    rank_targets, AgentHost, AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus,
    HeadlessPermissions, KnownAgent, ReviewScope, SessionTargetInfo,
};

const HARNESS: &str = "agy";
const NEW_SESSION_ID: &str = "new";
const ACP_PROTOCOL_VERSION: u64 = 1;
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_OP_TIMEOUT: Duration = Duration::from_secs(15);
const DETACH_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_LIST_PAGES: usize = 20;
const SUMMARY_MAX_CHARS: usize = 80;

#[derive(Clone, Debug)]
struct AgySessionMeta {
    id: String,
    cwd: PathBuf,
    summary: String,
    updated_at: Option<u64>,
    snapshot: Option<SessionSnapshot>,
}

struct AgySessionShared {
    state: AgentState,
    exited: bool,
    detaching: bool,
    in_flight_prompt_id: Option<u64>,
    queued_prompts: VecDeque<String>,
    pending_rpc: HashMap<u64, Sender<Result<Value, String>>>,
    pending_snapshot_refreshes: HashSet<u64>,
    cancel_waiter: Option<Sender<()>>,
}

impl AgySessionShared {
    fn new() -> Self {
        Self {
            state: AgentState::Idle,
            exited: false,
            detaching: false,
            in_flight_prompt_id: None,
            queued_prompts: VecDeque::new(),
            pending_rpc: HashMap::new(),
            pending_snapshot_refreshes: HashSet::new(),
            cancel_waiter: None,
        }
    }
}

#[derive(Clone)]
struct RpcHandle {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    shared: Arc<Mutex<AgySessionShared>>,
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
                Err(format!("agy did not respond to {method} in time"))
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

    fn is_exited(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .exited
    }
}

struct ReaderContext {
    rpc: RpcHandle,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    active_session_id: Arc<Mutex<Option<String>>>,
    lumiere_exe: Option<PathBuf>,
}

struct RunningAgyProcess {
    child: Child,
    rpc: RpcHandle,
    stderr: StderrCollector,
    reader_handle: Option<thread::JoinHandle<()>>,
    active_session_id: Arc<Mutex<Option<String>>>,
}

impl RunningAgyProcess {
    fn spawn(
        cmd: &mut Command,
        permissions: HeadlessPermissions,
        ledger: ForkLedger,
    ) -> Result<Self, String> {
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("cannot start agy: {err}"))?;
        let Some(stdin) = child.stdin.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("agy started without stdin pipe".to_string());
        };
        let Some(stdout) = child.stdout.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("agy started without stdout pipe".to_string());
        };
        let Some(stderr_pipe) = child.stderr.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err("agy started without stderr pipe".to_string());
        };

        let stderr = StderrCollector::spawn(stderr_pipe);
        let rpc = RpcHandle {
            stdin: Arc::new(Mutex::new(Some(stdin))),
            shared: Arc::new(Mutex::new(AgySessionShared::new())),
            stderr: stderr.buffer(),
            next_req_id: Arc::new(AtomicU64::new(1)),
        };
        let active_session_id = Arc::new(Mutex::new(None));
        let lumiere_exe = std::env::current_exe().ok();
        let reader_handle = spawn_stdout_reader(
            stdout,
            ReaderContext {
                rpc: rpc.clone(),
                permissions,
                ledger,
                active_session_id: Arc::clone(&active_session_id),
                lumiere_exe,
            },
        );
        Ok(Self {
            child,
            rpc,
            stderr,
            reader_handle: Some(reader_handle),
            active_session_id,
        })
    }

    fn is_exited(&self) -> bool {
        self.rpc.is_exited()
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
            shared.pending_snapshot_refreshes.clear();
            for (_, tx) in shared.pending_rpc.drain() {
                let _ = tx.send(Err("agy session detached".to_string()));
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

struct WarmProcess {
    rpc: RpcHandle,
    active_session_id: Arc<Mutex<Option<String>>>,
    reused: bool,
}

struct ActiveAgySession {
    fork_id: String,
    parent_id: Option<String>,
    cwd: PathBuf,
    summary: String,
    rpc: RpcHandle,
    active_session_id: Arc<Mutex<Option<String>>>,
    fork_lock: ForkLock,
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

pub(super) struct AgyAcpHost {
    binary: PathBuf,
    permissions: HeadlessPermissions,
    ledger: ForkLedger,
    shutting_down: AtomicBool,
    process: Mutex<Option<RunningAgyProcess>>,
    active: Mutex<Option<ActiveAgySession>>,
}

impl AgyAcpHost {
    pub(super) fn detect(permissions: HeadlessPermissions) -> Option<Self> {
        let binary = find_binary_on_path(HARNESS)?;
        let ledger = ForkLedger::default_ledger()?;
        Some(Self {
            binary,
            permissions,
            ledger,
            shutting_down: AtomicBool::new(false),
            process: Mutex::new(None),
            active: Mutex::new(None),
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
            process: Mutex::new(None),
            active: Mutex::new(None),
        }
    }

    fn build_command(&self, work_dir: &Path) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.arg("acp");
        if self.permissions == HeadlessPermissions::Auto {
            let state_dir = self.ledger.state_dir();
            let _ = std::fs::create_dir_all(state_dir);
            cmd.arg("--sandbox").arg("--add-dir").arg(state_dir);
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

    fn ensure_process(&self, work_dir: &Path) -> Result<WarmProcess, String> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("agy host is shutting down".to_string());
        }
        let dead = {
            let mut slot = self.process.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(proc) = slot.as_ref() {
                if !proc.is_exited() {
                    return Ok(WarmProcess {
                        rpc: proc.rpc.clone(),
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

        let mut cmd = self.build_command(work_dir);
        let proc = RunningAgyProcess::spawn(&mut cmd, self.permissions, self.ledger.clone())?;
        if let Err(err) = initialize_acp(&proc.rpc) {
            proc.shutdown();
            return Err(format!("agy failed to initialize: {err}"));
        }

        let (result, extra) = {
            let mut slot = self.process.lock().unwrap_or_else(PoisonError::into_inner);
            if self.shutting_down.load(Ordering::SeqCst) {
                (Err("agy host is shutting down".to_string()), Some(proc))
            } else if let Some(existing) = slot.as_ref().filter(|p| !p.is_exited()) {
                (
                    Ok(WarmProcess {
                        rpc: existing.rpc.clone(),
                        active_session_id: Arc::clone(&existing.active_session_id),
                        reused: true,
                    }),
                    Some(proc),
                )
            } else {
                let warm = WarmProcess {
                    rpc: proc.rpc.clone(),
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

    fn reset_process_if_same(&self, rpc: &RpcHandle) {
        let to_stop = {
            let mut slot = self.process.lock().unwrap_or_else(PoisonError::into_inner);
            if slot
                .as_ref()
                .is_some_and(|proc| Arc::ptr_eq(&proc.rpc.shared, &rpc.shared))
            {
                slot.take()
            } else {
                None
            }
        };
        if let Some(proc) = to_stop {
            proc.shutdown();
        }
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

    fn fetch_all_sessions(&self, work_dir: &Path) -> Result<Vec<AgySessionMeta>, String> {
        let warm = self.ensure_process(work_dir)?;
        match fetch_session_list(&warm.rpc, LIST_TIMEOUT) {
            Ok(sessions) => Ok(sessions),
            Err(_) if warm.reused && warm.rpc.is_exited() => {
                self.reset_process_if_same(&warm.rpc);
                let fresh = self.ensure_process(work_dir)?;
                let result = fetch_session_list(&fresh.rpc, LIST_TIMEOUT);
                if result.is_err() && fresh.rpc.is_exited() {
                    self.reset_process_if_same(&fresh.rpc);
                }
                result
            }
            Err(err) => {
                if warm.rpc.is_exited() {
                    self.reset_process_if_same(&warm.rpc);
                }
                Err(err)
            }
        }
    }

    fn open_new_session(
        &self,
        rpc: &RpcHandle,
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
        let fork_lock = self.acquire_fork_lock(&fork_id)?;
        let fork_snapshot = fetch_single_snapshot(rpc, &fork_id, DETACH_SNAPSHOT_TIMEOUT)
            .ok()
            .flatten();
        Ok(OpenedSession {
            fork_id,
            parent_id: None,
            parent_snapshot: None,
            fork_snapshot,
            work_dir,
            summary: "New agy session".to_string(),
            fork_lock,
        })
    }

    fn open_existing_session(
        &self,
        rpc: &RpcHandle,
        id: &str,
        default_work_dir: PathBuf,
    ) -> Result<OpenedSession, String> {
        let sessions = fetch_session_list(rpc, LIST_TIMEOUT)?;
        let meta = match_session_hint(&sessions, id)
            .cloned()
            .ok_or_else(|| format!("agy session not found: {id}"))?;
        let snapshots = snapshots_by_id(&sessions);
        let work_dir = if meta.cwd.is_dir() {
            meta.cwd.clone()
        } else {
            default_work_dir
        };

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
                let fork_lock = self.acquire_fork_lock(&fork_id)?;
                let fork_snapshot = fetch_single_snapshot(rpc, &fork_id, DETACH_SNAPSHOT_TIMEOUT)
                    .ok()
                    .flatten();
                Ok(OpenedSession {
                    fork_id,
                    parent_id: Some(meta.id),
                    parent_snapshot: meta.snapshot,
                    fork_snapshot,
                    work_dir,
                    summary: meta.summary,
                    fork_lock,
                })
            }
        }
    }

    fn acquire_fork_lock(&self, fork_id: &str) -> Result<ForkLock, String> {
        match self.ledger.try_lock_fork(HARNESS, fork_id)? {
            Some(lock) => Ok(lock),
            None => Err(format!(
                "agy session {fork_id} is locked by another Lumiere"
            )),
        }
    }

    fn open_session(
        &self,
        rpc: &RpcHandle,
        id: &str,
        default_work_dir: PathBuf,
    ) -> Result<OpenedSession, String> {
        if id == NEW_SESSION_ID {
            self.open_new_session(rpc, default_work_dir)
        } else {
            self.open_existing_session(rpc, id, default_work_dir)
        }
    }

    fn spawn_and_attach(&self, id: &str, scope: &ReviewScope) -> Result<ActiveAgySession, String> {
        let default_work_dir = scope
            .roots
            .first()
            .cloned()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));

        let mut warm = self.ensure_process(&default_work_dir)?;
        let opened = match self.open_session(&warm.rpc, id, default_work_dir.clone()) {
            Ok(opened) => opened,
            Err(_) if warm.reused && warm.rpc.is_exited() => {
                self.reset_process_if_same(&warm.rpc);
                warm = self.ensure_process(&default_work_dir)?;
                self.open_session(&warm.rpc, id, default_work_dir)?
            }
            Err(err) => {
                if warm.rpc.is_exited() {
                    self.reset_process_if_same(&warm.rpc);
                }
                return Err(err);
            }
        };

        let WarmProcess {
            rpc,
            active_session_id,
            ..
        } = warm;

        {
            let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.detaching = false;
            guard.queued_prompts.clear();
            guard.pending_snapshot_refreshes.clear();
            if !guard.exited {
                guard.state = AgentState::Idle;
            }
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

        Ok(ActiveAgySession {
            fork_id: opened.fork_id,
            parent_id: opened.parent_id,
            cwd: opened.work_dir,
            summary: opened.summary,
            rpc,
            active_session_id,
            fork_lock: opened.fork_lock,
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

    fn teardown_session(&self, session: ActiveAgySession) {
        *session
            .active_session_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;

        let cancel_rx = {
            let mut guard = session
                .rpc
                .shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.detaching = true;
            guard.queued_prompts.clear();
            guard.pending_snapshot_refreshes.clear();
            if !guard.exited && guard.in_flight_prompt_id.is_some() {
                let (tx, rx) = mpsc::channel();
                guard.cancel_waiter = Some(tx);
                Some(rx)
            } else {
                None
            }
        };
        if let Some(rx) = cancel_rx {
            let _ = session
                .rpc
                .notify("session/cancel", &json!({ "sessionId": session.fork_id }));
            let _ = rx.recv_timeout(DETACH_SNAPSHOT_TIMEOUT);
        }

        let stuck_or_exited = {
            let mut guard = session
                .rpc
                .shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.detaching = false;
            guard.cancel_waiter = None;
            let unhealthy = guard.exited || guard.in_flight_prompt_id.is_some();
            if !unhealthy {
                guard.state = AgentState::Idle;
            }
            unhealthy
        };

        if !stuck_or_exited {
            match fetch_single_snapshot(&session.rpc, &session.fork_id, DETACH_SNAPSHOT_TIMEOUT) {
                Ok(Some(snapshot)) => {
                    let _ = self
                        .ledger
                        .update_fork_snapshot(HARNESS, &session.fork_id, snapshot);
                }
                Ok(None) if session.parent_id.is_none() => {
                    let _ = self.ledger.remove_record(HARNESS, &session.fork_id);
                }
                Err(_) if session.rpc.is_exited() => {
                    self.reset_process_if_same(&session.rpc);
                }
                _ => {}
            }
        } else {
            self.reset_process_if_same(&session.rpc);
        }
        drop(session.fork_lock);
    }
    fn shutdown_host(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.detach_active_session();
        self.shutdown_process();
    }
}

impl Drop for AgyAcpHost {
    fn drop(&mut self) {
        self.shutdown_host();
    }
}

impl AgentHost for AgyAcpHost {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        HARNESS
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let new_cwd = scope.roots.first().cloned().unwrap_or_default();
        let sessions = self.fetch_all_sessions(&new_cwd).unwrap_or_default();
        let ledger = self.ledger.snapshot();
        let snapshots = snapshots_by_id(&sessions);
        let scoped: Vec<_> = sessions
            .iter()
            .filter_map(|meta| Some((scope.match_cwd(&meta.cwd)?, meta)))
            .collect();
        let visible_ids: HashSet<&str> = scoped.iter().map(|(_, m)| m.id.as_str()).collect();

        let ranked = rank_targets(scoped.iter().filter_map(|(tier, meta)| {
            if ledger.is_owned_child_fork(HARNESS, &meta.id, meta.snapshot, &visible_ids) {
                return None;
            }
            Some((
                (*tier, meta.updated_at.unwrap_or(0)),
                session_target_from_meta(meta, &ledger, &snapshots),
            ))
        }));

        let mut targets = Vec::with_capacity(ranked.len() + 1);
        targets.push(new_agy_session_target(new_cwd));
        targets.extend(ranked);
        targets
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if target_hint == NEW_SESSION_ID {
            let cwd = std::env::current_dir().unwrap_or_default();
            return Some(new_agy_session_target(cwd));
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

        let work_dir = std::env::current_dir().unwrap_or_default();
        let sessions = self.fetch_all_sessions(&work_dir).ok()?;
        let meta = match_session_hint(&sessions, target_hint)?;
        let snapshots = snapshots_by_id(&sessions);
        let ledger = self.ledger.snapshot();
        Some(session_target_from_meta(meta, &ledger, &snapshots))
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let session = active.as_ref()?;
        if session.fork_id != id {
            return None;
        }
        Some(AgentStatus::known(
            KnownAgent::Agy,
            session.rpc.current_state(),
        ))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let (rpc, session_id) = {
            let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(session) = active.as_ref().filter(|s| s.fork_id == id) else {
                return Err("agy session is not attached".to_string());
            };
            (session.rpc.clone(), session.fork_id.clone())
        };

        let prompt_req_id = {
            let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.exited {
                return Err(exit_error_message(HARNESS, &rpc.stderr));
            }
            if guard.in_flight_prompt_id.is_some() {
                guard.queued_prompts.push_back(message.to_string());
                guard.state = AgentState::Working;
                return Ok(());
            }
            let req_id = rpc.next_req_id.fetch_add(1, Ordering::Relaxed);
            guard.in_flight_prompt_id = Some(req_id);
            guard.state = AgentState::Working;
            req_id
        };

        if let Err(err) = write_prompt_request(&rpc, prompt_req_id, &session_id, message) {
            let mut guard = rpc.shared.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.in_flight_prompt_id == Some(prompt_req_id) {
                guard.in_flight_prompt_id = None;
                guard.state = if guard.exited {
                    AgentState::Error
                } else {
                    AgentState::Idle
                };
            }
            return Err(err);
        }
        Ok(())
    }

    fn attach_agent(&self, id: &str, scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        self.detach_active_session();
        let session = self.spawn_and_attach(id, scope)?;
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
        self.shutdown_host();
        true
    }
}

fn initialize_acp(rpc: &RpcHandle) -> Result<(), String> {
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

fn fetch_session_list(rpc: &RpcHandle, timeout: Duration) -> Result<Vec<AgySessionMeta>, String> {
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
    all: &mut Vec<AgySessionMeta>,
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
    rpc: &RpcHandle,
    session_id: &str,
    timeout: Duration,
) -> Result<Option<SessionSnapshot>, String> {
    let sessions = fetch_session_list(rpc, timeout)?;
    Ok(sessions
        .into_iter()
        .find(|s| s.id == session_id)
        .and_then(|s| s.snapshot))
}

fn parse_session_entry(entry: &Value) -> Option<AgySessionMeta> {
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
    Some(AgySessionMeta {
        id,
        cwd,
        summary: title,
        updated_at,
        snapshot,
    })
}

fn snapshots_by_id(sessions: &[AgySessionMeta]) -> HashMap<&str, SessionSnapshot> {
    sessions
        .iter()
        .filter_map(|session| Some((session.id.as_str(), session.snapshot?)))
        .collect()
}

fn match_session_hint<'a>(
    sessions: &'a [AgySessionMeta],
    hint: &str,
) -> Option<&'a AgySessionMeta> {
    if let Some(exact) = sessions.iter().find(|meta| meta.id == hint) {
        return Some(exact);
    }
    if hint.len() < 6 {
        return None;
    }
    let mut matches = sessions.iter().filter(|meta| meta.id.starts_with(hint));
    let first = matches.next()?;
    if matches.next().is_some() {
        None
    } else {
        Some(first)
    }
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
    rpc: &RpcHandle,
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
    rpc: &RpcHandle,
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
    let line = serde_json::to_string(&payload).map_err(|err| err.to_string())?;
    write_json_line(&rpc.stdin, &line, HARNESS, &rpc.stderr)
}

fn new_agy_session_target(cwd: PathBuf) -> AgentTarget {
    AgentTarget {
        id: NEW_SESSION_ID.to_string(),
        location: "+ New agy session".to_string(),
        cwd,
        status: AgentStatus::known(KnownAgent::Agy, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "+ New agy session".to_string(),
            updated_at: None,
            is_new: true,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    }
}

fn session_target_from_meta(
    meta: &AgySessionMeta,
    ledger: &LedgerSnapshot,
    snapshots_by_id: &HashMap<&str, SessionSnapshot>,
) -> AgentTarget {
    let (fork_status, _) =
        ledger.classify_parent_with(HARNESS, &meta.id, meta.snapshot, |record| {
            snapshots_by_id.get(record.fork_id.as_str()).copied()
        });
    AgentTarget {
        id: meta.id.clone(),
        location: meta.summary.clone(),
        cwd: meta.cwd.clone(),
        status: AgentStatus::known(KnownAgent::Agy, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: meta.summary.clone(),
            updated_at: meta.updated_at,
            is_new: false,
            fork_status,
            parent_id: None,
        }),
    }
}

fn active_session_target(session: &ActiveAgySession) -> AgentTarget {
    AgentTarget {
        id: session.fork_id.clone(),
        location: session.summary.clone(),
        cwd: session.cwd.clone(),
        status: AgentStatus::known(KnownAgent::Agy, session.rpc.current_state()),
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
            guard.in_flight_prompt_id = None;
            guard.queued_prompts.clear();
            guard.pending_snapshot_refreshes.clear();
            if let Some(tx) = guard.cancel_waiter.take() {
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
    let has_method = record.get("method").and_then(Value::as_str);
    let has_id = record.get("id").is_some_and(|id| !id.is_null());

    match (has_method, has_id) {
        (Some(method), true) => handle_agent_request(ctx, method, record),
        (Some(_method), false) => {}
        (None, true) => handle_rpc_response(ctx, record),
        (None, false) => {}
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
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "outcome": outcome },
        })
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("unsupported client method: {method}"),
            },
        })
    };
    if let Ok(line) = serde_json::to_string(&response) {
        let _ = write_json_line(&ctx.rpc.stdin, &line, HARNESS, &ctx.rpc.stderr);
    }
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

    let (rpc_sender, is_prompt, is_snapshot_refresh) = {
        let mut guard = ctx
            .rpc
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let sender = guard.pending_rpc.remove(&req_id);
        let prompt = guard.in_flight_prompt_id == Some(req_id);
        let snapshot = guard.pending_snapshot_refreshes.remove(&req_id);
        (sender, prompt, snapshot)
    };

    if let Some(tx) = rpc_sender {
        let _ = tx.send(extract_rpc_result(record));
        return;
    }
    if is_prompt {
        handle_prompt_response(ctx, req_id, &extract_rpc_result(record));
        return;
    }
    if is_snapshot_refresh {
        if let Ok(result) = extract_rpc_result(record) {
            apply_async_snapshot_refresh(ctx, &result);
        }
    }
}

fn extract_rpc_result(record: &Value) -> Result<Value, String> {
    if let Some(error) = record.get("error").filter(|v| !v.is_null()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("agy RPC error")
            .to_string();
        return Err(message);
    }
    Ok(record.get("result").cloned().unwrap_or(Value::Null))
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

    let next_action = {
        let mut guard = ctx
            .rpc
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.in_flight_prompt_id != Some(req_id) {
            return;
        }
        if guard.exited || guard.detaching {
            guard.in_flight_prompt_id = None;
            if !guard.exited {
                guard.state = AgentState::Idle;
            }
            if let Some(tx) = guard.cancel_waiter.take() {
                let _ = tx.send(());
            }
            return;
        }
        match outcome {
            Err(_) => {
                guard.in_flight_prompt_id = None;
                guard.queued_prompts.clear();
                guard.state = AgentState::Error;
                NextAction::None
            }
            Ok(_) => {
                if let (Some(next_msg), Some(sid)) = (guard.queued_prompts.pop_front(), session_id)
                {
                    let next_id = ctx.rpc.next_req_id.fetch_add(1, Ordering::Relaxed);
                    guard.in_flight_prompt_id = Some(next_id);
                    guard.state = AgentState::Working;
                    NextAction::Dispatch {
                        next_id,
                        session_id: sid,
                        message: next_msg,
                    }
                } else {
                    guard.in_flight_prompt_id = None;
                    guard.state = AgentState::Idle;
                    let refresh_id = ctx.rpc.next_req_id.fetch_add(1, Ordering::Relaxed);
                    guard.pending_snapshot_refreshes.insert(refresh_id);
                    NextAction::RefreshSnapshot { refresh_id }
                }
            }
        }
    };

    match next_action {
        NextAction::None => {}
        NextAction::Dispatch {
            next_id,
            session_id,
            message,
        } => {
            if write_prompt_request(&ctx.rpc, next_id, &session_id, &message).is_err() {
                let mut guard = ctx
                    .rpc
                    .shared
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if guard.in_flight_prompt_id == Some(next_id) {
                    guard.in_flight_prompt_id = None;
                    guard.state = AgentState::Error;
                }
            }
        }
        NextAction::RefreshSnapshot { refresh_id } => {
            request_async_snapshot_refresh(ctx, refresh_id);
        }
    }
}

fn request_async_snapshot_refresh(ctx: &ReaderContext, refresh_id: u64) {
    let payload = json!({
        "jsonrpc": "2.0",
        "id": refresh_id,
        "method": "session/list",
        "params": {},
    });
    let sent = serde_json::to_string(&payload)
        .is_ok_and(|line| write_json_line(&ctx.rpc.stdin, &line, HARNESS, &ctx.rpc.stderr).is_ok());
    if !sent {
        ctx.rpc
            .shared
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
