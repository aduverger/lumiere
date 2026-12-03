//! Host-agnostic coding agent integration: `AgentHost` abstraction, non-blocking
//! background discovery/polling via `AgentWorker`, and safe message delivery.

pub mod cmux;
pub mod herdr;
pub mod herdr_core;
pub mod iterm2;
pub mod kitty;
mod process;
pub mod rex;
pub mod tmux;
pub mod zellij;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use serde::Deserialize;
use serde_json::Value;

use super::thread::EARLIER_COMMENTS_LABEL;

pub(super) const CLI_TIMEOUT: Duration = Duration::from_secs(3);
const CLI_POLL_INTERVAL: Duration = Duration::from_millis(10);
pub(super) const TARGET_ID_SEP: char = '\x1f';

const PROGRAM_NAME: &str = "lumiere";

pub fn is_known_agent(app: &str) -> bool {
    process::is_known_agent(app)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Other(String),
    #[default]
    Unknown,
}

impl AgentState {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "" => Self::Unknown,
            "idle" => Self::Idle,
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "error" => Self::Error,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Other(state) => state.as_str(),
            Self::Unknown => "",
        }
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentStatus {
    pub app: String,
    pub state: AgentState,
}

impl AgentStatus {
    pub fn new(app: impl Into<String>, state: AgentState) -> Self {
        Self {
            app: app.into(),
            state,
        }
    }

    pub fn unknown(app: impl Into<String>) -> Self {
        Self::new(app, AgentState::Unknown)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTarget {
    /// Opaque host-owned identifier (for example, an encoded session+block in Rex).
    pub id: String,
    /// Human-readable location shown in the agent picker (session, tab, workspace, or machine).
    pub location: String,
    pub cwd: PathBuf,
    pub status: AgentStatus,
}

impl AgentTarget {
    pub fn picker_label(&self) -> String {
        let cwd = self.cwd.display().to_string();
        let state = self.status.state.as_str();
        [
            self.status.app.as_str(),
            self.location.as_str(),
            state,
            cwd.as_str(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

/// Control-plane interface implemented by a terminal or multiplexer host (e.g. Rex, Herdr).
///
/// Each implementation enforces its own liveness checks (such as matching OSC 7501 status
/// owner PID against foreground PID) and returns `None` from `inspect_agent` when the agent
/// is no longer running in that target.
pub trait AgentHost: Send + Sync {
    fn name(&self) -> &'static str;

    /// Lists live agent targets whose working directory falls within `review_roots`,
    /// ordered most-recent or highest-priority first.
    fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget>;

    /// Resolves an explicit CLI `--agent-target` / `--agent-block` hint into a live target.
    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget>;

    /// Re-queries a previously discovered target by opaque `id`; returns `None` if gone.
    fn inspect_agent(&self, id: &str) -> Option<AgentStatus>;

    /// Delivers a sanitized review prompt into the target and submits it.
    fn send_message(&self, id: &str, message: &str) -> Result<(), String>;
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentHostKind {
    /// Detect the active multiplexer or terminal from environment variables
    #[default]
    Auto,
    /// Rex multiplexer
    Rex,
    /// Herdr TUI multiplexer (herdr.dev/tui)
    Herdr,
    /// Herdr Core runtime (herdr.dev / hc)
    #[value(alias = "hc")]
    #[serde(alias = "hc")]
    HerdrCore,
    /// tmux multiplexer
    Tmux,
    /// Zellij multiplexer
    Zellij,
    /// cmux multiplexer (macOS)
    Cmux,
    /// Kitty terminal emulator (requires listen_on and allow_remote_control)
    Kitty,
    /// iTerm2 terminal emulator (macOS)
    Iterm2,
    /// Disable live agent integration
    None,
}

pub struct NoopHost;

impl AgentHost for NoopHost {
    fn name(&self) -> &'static str {
        "none"
    }

    fn list_agents(&self, _review_roots: &[PathBuf]) -> Vec<AgentTarget> {
        Vec::new()
    }

    fn find_agent(&self, _target_hint: &str) -> Option<AgentTarget> {
        None
    }

    fn inspect_agent(&self, _id: &str) -> Option<AgentStatus> {
        None
    }

    fn send_message(&self, _id: &str, _message: &str) -> Result<(), String> {
        Err("no agent host available".to_string())
    }
}

fn detect_host_kind_with(mut get_env: impl FnMut(&str) -> Option<String>) -> Option<AgentHostKind> {
    let herdr_env = get_env("HERDR_ENV");
    let in_hc = get_env("HC_TERMINAL_ID").is_some_and(|value| !value.is_empty())
        || get_env("HC_TERMINAL_SOCKET").is_some_and(|value| !value.is_empty());
    // `hc` preserves the outer terminal's TERM_PROGRAM, so detect herdr-core first unless
    // running inside Herdr TUI (`HERDR_ENV=1`).
    if in_hc && herdr_env.as_deref() != Some("1") {
        return Some(AgentHostKind::HerdrCore);
    }

    let term_program = get_env("TERM_PROGRAM");
    match term_program.as_deref() {
        Some("herdr") => return Some(AgentHostKind::Herdr),
        Some("tmux") => return Some(AgentHostKind::Tmux),
        _ => {}
    }

    let mut is_set = |key: &str| get_env(key).is_some_and(|value| !value.is_empty());
    // Zellij preserves the outer terminal's TERM_PROGRAM (such as `rex`), so check
    // ZELLIJ / ZELLIJ_SESSION_NAME ahead of `TERM_PROGRAM == "rex"`.
    if is_set("ZELLIJ") || is_set("ZELLIJ_SESSION_NAME") {
        return Some(AgentHostKind::Zellij);
    }

    if term_program.as_deref() == Some("rex") {
        return Some(AgentHostKind::Rex);
    }

    if herdr_env.as_deref() == Some("1")
        || is_set("HERDR_PANE_ID")
        || is_set("HERDR_SOCKET_PATH")
        || is_set("HERDR_SESSION")
    {
        return Some(AgentHostKind::Herdr);
    }
    if is_set("TMUX") {
        return Some(AgentHostKind::Tmux);
    }
    if is_set("CMUX_SURFACE_ID") || is_set("CMUX_SOCKET_PATH") || is_set("CMUX_WORKSPACE_ID") {
        return Some(AgentHostKind::Cmux);
    }
    if is_set("REX_SESSION") || is_set("REX_BLOCK") {
        return Some(AgentHostKind::Rex);
    }
    // Only auto-detect Kitty when a remote-control socket is exported (`KITTY_LISTEN_ON`);
    // without a socket, `kitty @` communicates over `/dev/tty` and would collide with the TUI.
    if is_set("KITTY_LISTEN_ON") {
        return Some(AgentHostKind::Kitty);
    }
    if is_set("ITERM_SESSION_ID") || term_program.as_deref() == Some("iTerm.app") {
        return Some(AgentHostKind::Iterm2);
    }

    None
}

pub fn resolve_host(kind: Option<AgentHostKind>) -> Arc<dyn AgentHost> {
    let effective = match kind.unwrap_or(AgentHostKind::Auto) {
        AgentHostKind::Auto => {
            detect_host_kind_with(|key| std::env::var(key).ok()).unwrap_or(AgentHostKind::None)
        }
        explicit => explicit,
    };
    match effective {
        AgentHostKind::Rex => Arc::new(rex::RexHost::new()),
        AgentHostKind::Herdr => Arc::new(herdr::HerdrHost::new()),
        AgentHostKind::HerdrCore => Arc::new(herdr_core::HerdrCoreHost::new()),
        AgentHostKind::Tmux => Arc::new(tmux::TmuxHost::new()),
        AgentHostKind::Zellij => Arc::new(zellij::ZellijHost::new()),
        AgentHostKind::Cmux => Arc::new(cmux::CmuxHost::new()),
        AgentHostKind::Kitty => Arc::new(kitty::KittyHost::new()),
        AgentHostKind::Iterm2 => Arc::new(iterm2::Iterm2Host::new()),
        AgentHostKind::Auto | AgentHostKind::None => Arc::new(NoopHost),
    }
}

pub(super) enum EnvOverride {
    Env(&'static str),
    #[cfg(test)]
    Fixed(Option<String>),
}

impl EnvOverride {
    pub fn resolve(&self) -> Option<String> {
        match self {
            Self::Env(var) => std::env::var(var).ok().filter(|value| !value.is_empty()),
            #[cfg(test)]
            Self::Fixed(configured) => configured.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionScope {
    Current,
    Named(String),
}

impl SessionScope {
    pub fn encode(&self, target_id: &str) -> String {
        match self {
            Self::Current => target_id.to_string(),
            Self::Named(name) => format!("{name}{TARGET_ID_SEP}{target_id}"),
        }
    }

    pub fn decode(id: &str) -> (Self, &str) {
        match id.split_once(TARGET_ID_SEP) {
            Some((session, target_id)) if !session.is_empty() => {
                (Self::Named(session.to_string()), target_id)
            }
            _ => (Self::Current, id),
        }
    }

    pub fn as_named(&self) -> Option<&str> {
        match self {
            Self::Named(name) => Some(name.as_str()),
            Self::Current => None,
        }
    }
}

pub(super) fn any_env_set(keys: &[&str]) -> bool {
    keys.iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

pub(super) fn join_location(parts: &[&str], fallback: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for &part in parts {
        if !part.is_empty() && kept.last().copied() != Some(part) {
            kept.push(part);
        }
    }
    if kept.is_empty() {
        fallback.to_string()
    } else {
        kept.join(" / ")
    }
}

pub(super) fn bracketed_paste(message: &str) -> String {
    format!("\x1b[200~{message}\x1b[201~")
}

pub(super) fn cwd_in_review_roots(cwd: &Path, review_roots: &[PathBuf]) -> bool {
    if cwd.as_os_str().is_empty() {
        return false;
    }
    if review_roots.iter().any(|root| cwd.starts_with(root)) {
        return true;
    }
    cwd.canonicalize()
        .is_ok_and(|canonical| review_roots.iter().any(|root| canonical.starts_with(root)))
}

pub(super) fn json_str(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

pub(super) fn json_error_message(stderr: &[u8], fallback: &str) -> String {
    if let Ok(json) = serde_json::from_slice::<Value>(stderr) {
        let message = json_str(&json["error"], "message");
        if !message.is_empty() {
            return message;
        }
    }
    let raw = String::from_utf8_lossy(stderr).trim().to_string();
    if raw.is_empty() {
        fallback.to_string()
    } else {
        raw
    }
}

fn drain_pipe(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    })
}

pub(super) fn run_cli_output(
    command: &mut Command,
    program_label: &str,
    stdin_data: Option<&str>,
    timeout: Duration,
) -> Result<Output, String> {
    let cannot_run = |error: std::io::Error| format!("cannot run {program_label}: {error}");
    command
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command.spawn().map_err(cannot_run)?;
    let stdout_handle = drain_pipe(child.stdout.take());
    let stderr_handle = drain_pipe(child.stderr.take());
    let stdin_handle = match (stdin_data, child.stdin.take()) {
        (Some(input), Some(mut stdin)) => {
            let bytes = input.as_bytes().to_vec();
            Some(thread::spawn(move || stdin.write_all(&bytes)))
        }
        _ => None,
    };

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(cannot_run)? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(handle) = stdin_handle {
                    let _ = handle.join();
                }
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(format!("{program_label} timed out"));
            }
            None => thread::sleep(CLI_POLL_INTERVAL),
        }
    };

    let stdin_error = stdin_handle.and_then(|handle| handle.join().ok()?.err());
    if status.success() {
        if let Some(error) = stdin_error {
            return Err(cannot_run(error));
        }
    }
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub(super) fn run_cli_text(
    command: &mut Command,
    program_label: &str,
    stdin_data: Option<&str>,
    fallback_error: &str,
) -> Result<String, String> {
    let output = run_cli_output(command, program_label, stdin_data, CLI_TIMEOUT)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(json_error_message(&output.stderr, fallback_error))
    }
}

pub(super) fn run_cli_json(command: &mut Command, program_label: &str) -> Option<Value> {
    let output = run_cli_output(command, program_label, None, CLI_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

fn discover_initial_candidates(
    host: &dyn AgentHost,
    target_hint: Option<&str>,
    review_roots: &[PathBuf],
) -> Vec<AgentTarget> {
    match target_hint {
        Some(hint) => host.find_agent(hint).into_iter().collect(),
        None => host.list_agents(review_roots),
    }
}

fn lumiere_command() -> String {
    match std::env::current_exe() {
        Ok(executable) => command_for(&executable, std::env::var_os("PATH").as_deref()),
        Err(_) => PROGRAM_NAME.to_string(),
    }
}

fn command_for(executable: &Path, path_variable: Option<&std::ffi::OsStr>) -> String {
    let first_on_path = path_variable
        .into_iter()
        .flat_map(std::env::split_paths)
        .map(|directory| directory.join(PROGRAM_NAME))
        .find(|candidate| candidate.is_file());
    let is_the_executable = |candidate: &PathBuf| {
        matches!(
            (candidate.canonicalize(), executable.canonicalize()),
            (Ok(candidate), Ok(executable)) if candidate == executable
        )
    };
    if first_on_path.as_ref().is_some_and(is_the_executable) {
        PROGRAM_NAME.to_string()
    } else {
        format!("'{}'", executable.display())
    }
}

fn message_for_agent(review_path: &Path, comments: &str) -> String {
    let lumiere = lumiere_command();
    let path = review_path.display();
    let continues_a_thread = comments
        .lines()
        .any(|line| line.starts_with("## Thread ") && line.contains(EARLIER_COMMENTS_LABEL));
    let earlier_comments = if continues_a_thread {
        format!(" Earlier comments of a thread: {lumiere} thread show <thread-id> --repo '{path}'")
    } else {
        String::new()
    };
    let message = format!(
        "Lumiere review comments. Answer each thread below with:\n\
         {lumiere} thread reply <thread-id> --repo '{path}' --body '<reply>'\n\
         Reply in the thread first, saying whether you agree and what \
         you would change. That command is your whole answer: write nothing after it. \
         Edit code only after I approve in that thread.\
         {earlier_comments}\n\n\
         {comments}"
    );
    // Strip control characters so none can terminate a bracketed paste sequence early.
    message
        .chars()
        .filter(|character| *character == '\n' || !character.is_control())
        .collect()
}

pub struct AgentLink {
    host: Arc<dyn AgentHost>,
    target: Option<AgentTarget>,
    candidates: Vec<AgentTarget>,
    review_path: PathBuf,
    searched: bool,
    user_selected: bool,
}

impl AgentLink {
    pub fn new(host: Arc<dyn AgentHost>, review_path: PathBuf) -> Self {
        Self {
            host,
            target: None,
            candidates: Vec::new(),
            review_path,
            searched: false,
            user_selected: false,
        }
    }

    pub fn host_name(&self) -> &'static str {
        self.host.name()
    }

    pub fn has_searched(&self) -> bool {
        self.searched
    }

    #[cfg(test)]
    pub fn attach(&mut self, target_hint: Option<&str>, review_roots: &[PathBuf]) {
        let candidates = discover_initial_candidates(self.host.as_ref(), target_hint, review_roots);
        self.apply_attached(candidates);
    }

    pub fn apply_attached(&mut self, candidates: Vec<AgentTarget>) {
        if !self.user_selected {
            self.target = candidates.first().cloned();
        }
        self.candidates = candidates;
        self.searched = true;
    }

    pub fn is_attached(&self) -> bool {
        self.target.is_some()
    }

    pub fn attached_id(&self) -> Option<&str> {
        self.target.as_ref().map(|target| target.id.as_str())
    }

    pub fn known_candidates(&self) -> &[AgentTarget] {
        &self.candidates
    }

    pub fn apply_candidates(&mut self, candidates: Vec<AgentTarget>) {
        self.candidates = candidates;
        self.searched = true;
    }

    pub fn set_target(&mut self, target: Option<AgentTarget>) {
        self.target = target;
        self.user_selected = true;
    }

    pub fn label(&self) -> String {
        match &self.target {
            Some(target) => {
                let state = target.status.state.as_str();
                if state.is_empty() {
                    target.status.app.clone()
                } else {
                    format!("{} {state}", target.status.app)
                }
            }
            None if !self.searched => "finding agent".to_string(),
            None => "no agent".to_string(),
        }
    }

    pub fn refresh(&mut self) {
        let Some(id) = self.target.as_ref().map(|target| target.id.clone()) else {
            return;
        };
        let status = self.host.inspect_agent(&id);
        self.apply_refresh(&id, status);
    }

    /// Applies an asynchronous refresh only if the same target is still attached.
    /// Returns true if the visible state changed.
    pub fn apply_refresh(&mut self, id: &str, status: Option<AgentStatus>) -> bool {
        let Some(target) = &mut self.target else {
            return false;
        };
        if target.id != id {
            return false;
        }
        match status {
            Some(next) if next != target.status => {
                target.status = next;
                true
            }
            Some(_) => false,
            None => {
                self.target = None;
                true
            }
        }
    }

    /// Re-inspects the target live before pasting so we never type into a shell or blocked prompt.
    pub fn send_comments(&mut self, comments: &str) -> Result<(), String> {
        let Some(agent) = self.target.as_ref().map(|target| target.status.app.clone()) else {
            return Err("no agent attached".to_string());
        };
        self.refresh();
        let Some(target) = &self.target else {
            return Err(format!("the pane no longer runs {agent}"));
        };
        if target.status.state.is_blocked() {
            return Err(format!("{agent} is waiting for you"));
        }
        let message = message_for_agent(&self.review_path, comments);
        self.host.send_message(&target.id, &message)
    }
}

pub enum AgentRequest {
    Attach {
        target: Option<String>,
        review_roots: Vec<PathBuf>,
    },
    Refresh {
        id: String,
    },
    FindCandidates {
        review_roots: Vec<PathBuf>,
    },
}

pub enum AgentResponse {
    Attached(Vec<AgentTarget>),
    Refreshed {
        id: String,
        status: Option<AgentStatus>,
    },
    Candidates(Vec<AgentTarget>),
}

/// Runs host discovery and status polling off the UI thread so startup and periodic
/// refreshes never stall keyboard input.
pub struct AgentWorker {
    tx: Sender<AgentRequest>,
    rx: Receiver<AgentResponse>,
}

impl AgentWorker {
    pub fn spawn(host: Arc<dyn AgentHost>) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<AgentRequest>();
        let (res_tx, res_rx) = mpsc::channel::<AgentResponse>();

        thread::spawn(move || {
            while let Ok(request) = req_rx.recv() {
                let response = match request {
                    AgentRequest::Attach {
                        target,
                        review_roots,
                    } => AgentResponse::Attached(discover_initial_candidates(
                        host.as_ref(),
                        target.as_deref(),
                        &review_roots,
                    )),
                    AgentRequest::Refresh { id } => {
                        let status = host.inspect_agent(&id);
                        AgentResponse::Refreshed { id, status }
                    }
                    AgentRequest::FindCandidates { review_roots } => {
                        AgentResponse::Candidates(host.list_agents(&review_roots))
                    }
                };
                if res_tx.send(response).is_err() {
                    break;
                }
            }
        });

        Self {
            tx: req_tx,
            rx: res_rx,
        }
    }

    pub fn request(&self, req: AgentRequest) {
        let _ = self.tx.send(req);
    }

    pub fn try_recv(&self) -> Option<AgentResponse> {
        self.rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;

    struct FakeHost {
        targets: Mutex<Vec<AgentTarget>>,
        sent: Mutex<Vec<(String, String)>>,
    }

    impl FakeHost {
        fn with(targets: Vec<AgentTarget>) -> Arc<Self> {
            Arc::new(Self {
                targets: Mutex::new(targets),
                sent: Mutex::new(Vec::new()),
            })
        }
    }

    impl AgentHost for FakeHost {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget> {
            self.targets
                .lock()
                .unwrap()
                .iter()
                .filter(|target| review_roots.iter().any(|root| target.cwd.starts_with(root)))
                .cloned()
                .collect()
        }

        fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
            self.targets
                .lock()
                .unwrap()
                .iter()
                .find(|target| target.id == target_hint)
                .cloned()
        }

        fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
            self.targets
                .lock()
                .unwrap()
                .iter()
                .find(|target| target.id == id)
                .map(|target| target.status.clone())
        }

        fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
            self.sent
                .lock()
                .unwrap()
                .push((id.to_string(), message.to_string()));
            Ok(())
        }
    }

    fn make_target(id: &str, app: &str, state: AgentState, cwd: &str) -> AgentTarget {
        AgentTarget {
            id: id.to_string(),
            location: "work".to_string(),
            cwd: PathBuf::from(cwd),
            status: AgentStatus::new(app, state),
        }
    }

    #[test]
    fn test_agent_state_roundtrip_and_unknown_label_omission() {
        for (raw, expected) in [
            ("idle", AgentState::Idle),
            ("working", AgentState::Working),
            ("blocked", AgentState::Blocked),
            ("done", AgentState::Done),
            ("error", AgentState::Error),
            ("", AgentState::Unknown),
            ("custom", AgentState::Other("custom".to_string())),
        ] {
            let parsed = AgentState::parse(raw);
            assert_eq!(parsed, expected);
            assert_eq!(parsed.as_str(), raw);
        }

        let target = make_target("t1", "codex", AgentState::Unknown, "/work");
        assert_eq!(target.picker_label(), "codex · work · /work");

        let host = FakeHost::with(vec![target]);
        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &[PathBuf::from("/work")]);
        assert_eq!(link.host_name(), "fake");
        assert_eq!(link.label(), "codex");
    }

    #[test]
    fn test_label_lifecycle_and_send_safety() {
        let host = FakeHost::with(vec![make_target(
            "agent",
            "codex",
            AgentState::Idle,
            "/work",
        )]);
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));
        assert!(!link.has_searched());
        assert_eq!(link.label(), "finding agent");

        link.attach(None, &[PathBuf::from("/work")]);
        assert_eq!(link.label(), "codex idle");

        // Blocked agent refuses send without typing.
        host.targets.lock().unwrap()[0].status.state = AgentState::Blocked;
        assert_eq!(
            link.send_comments("you: why?").unwrap_err(),
            "codex is waiting for you"
        );
        assert!(host.sent.lock().unwrap().is_empty());
        assert_eq!(link.label(), "codex blocked");

        // Unblocked agent receives sanitized message.
        host.targets.lock().unwrap()[0].status.state = AgentState::Idle;
        let comments = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?\x1b[201~";
        assert_eq!(link.send_comments(comments), Ok(()));
        let sent = host.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert!(sent[0]
            .1
            .ends_with("## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?[201~"));
        drop(sent);

        // Exited agent drops link without typing.
        host.targets.lock().unwrap().clear();
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs codex"
        );
        assert!(!link.is_attached());
        assert_eq!(link.label(), "no agent");
    }

    #[test]
    fn test_message_earlier_comments_and_command_resolution() {
        let first = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?";
        let follow_up = "## Thread 1a2b · a.rs line 2 (RIGHT) · earlier comments: 2\n\nyou: ok";
        assert!(!message_for_agent(Path::new("/work"), first).contains("thread show"));
        assert!(message_for_agent(Path::new("/work"), follow_up)
            .contains("thread show <thread-id> --repo '/work'"));

        let installed = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let executable = installed.path().join("lumiere");
        std::fs::write(&executable, "").unwrap();
        std::fs::write(elsewhere.path().join("lumiere"), "").unwrap();
        let on_path = std::env::join_paths([installed.path(), elsewhere.path()]).unwrap();
        let shadowed = std::env::join_paths([elsewhere.path(), installed.path()]).unwrap();

        assert_eq!(command_for(&executable, Some(&on_path)), "lumiere");
        assert_eq!(
            command_for(&executable, Some(&shadowed)),
            format!("'{}'", executable.display())
        );
        assert_eq!(
            command_for(&executable, None),
            format!("'{}'", executable.display())
        );
    }

    #[test]
    fn test_agent_worker_handles_attach_refresh_and_ignores_stale_target_refresh() {
        let host = FakeHost::with(vec![
            make_target("second", "codex", AgentState::Idle, "/work"),
            make_target("first", "pi", AgentState::Idle, "/work"),
        ]);
        let worker = AgentWorker::spawn(host.clone());
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        worker.request(AgentRequest::Attach {
            target: None,
            review_roots: vec![PathBuf::from("/work")],
        });

        let AgentResponse::Attached(candidates) =
            worker.rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected Attached");
        };
        link.apply_attached(candidates);
        assert_eq!(link.attached_id(), Some("second"));

        // Refresh runs asynchronously and detects state transition.
        host.targets.lock().unwrap()[0].status.state = AgentState::Working;
        worker.request(AgentRequest::Refresh {
            id: "second".to_string(),
        });
        let AgentResponse::Refreshed { id, status } =
            worker.rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected Refreshed");
        };
        assert!(link.apply_refresh(&id, status));
        assert_eq!(link.label(), "codex working");

        // A stale refresh for a different target does not overwrite the attached target.
        assert!(!link.apply_refresh("first", None));
        assert_eq!(link.attached_id(), Some("second"));
    }

    #[test]
    fn test_host_detection_precedence_and_noop_host() {
        let detect = |pairs: &[(&str, &str)]| {
            detect_host_kind_with(|key| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_string())
            })
        };

        assert_eq!(detect(&[]), None);
        assert_eq!(detect(&[("REX_SESSION", ""), ("HERDR_ENV", "0")]), None);
        assert_eq!(detect(&[("REX_SESSION", "s1")]), Some(AgentHostKind::Rex));
        assert_eq!(detect(&[("REX_BLOCK", "b1")]), Some(AgentHostKind::Rex));
        assert_eq!(detect(&[("HERDR_ENV", "1")]), Some(AgentHostKind::Herdr));
        assert_eq!(
            detect(&[("HERDR_PANE_ID", "w1:p1")]),
            Some(AgentHostKind::Herdr)
        );
        assert_eq!(
            detect(&[("HERDR_SOCKET_PATH", "/tmp/herdr.sock")]),
            Some(AgentHostKind::Herdr)
        );
        // Nested mux: inner TERM_PROGRAM wins, and HERDR_* takes precedence if TERM_PROGRAM is unset.
        assert_eq!(
            detect(&[("REX_BLOCK", "b1"), ("TERM_PROGRAM", "herdr")]),
            Some(AgentHostKind::Herdr)
        );
        assert_eq!(
            detect(&[("REX_BLOCK", "b1"), ("HERDR_ENV", "1")]),
            Some(AgentHostKind::Herdr)
        );
        assert_eq!(
            detect(&[("HERDR_ENV", "1"), ("TERM_PROGRAM", "rex")]),
            Some(AgentHostKind::Rex)
        );
        // `hc` preserves the outer terminal's TERM_PROGRAM, so HC_* wins unless inside Herdr TUI.
        assert_eq!(
            detect(&[("HC_TERMINAL_ID", "t1")]),
            Some(AgentHostKind::HerdrCore)
        );
        assert_eq!(
            detect(&[
                ("HC_TERMINAL_ID", "t1"),
                ("REX_BLOCK", "b1"),
                ("TERM_PROGRAM", "rex")
            ]),
            Some(AgentHostKind::HerdrCore)
        );
        assert_eq!(
            detect(&[
                ("HC_TERMINAL_ID", "t1"),
                ("HERDR_ENV", "1"),
                ("TERM_PROGRAM", "herdr")
            ]),
            Some(AgentHostKind::Herdr)
        );

        assert_eq!(
            detect(&[("TMUX", "/tmp/tmux-1000/default,12,0")]),
            Some(AgentHostKind::Tmux)
        );
        assert_eq!(
            detect(&[
                ("REX_BLOCK", "b1"),
                ("TMUX", "/tmp/tmux-1000/default,12,0"),
                ("TERM_PROGRAM", "tmux")
            ]),
            Some(AgentHostKind::Tmux)
        );
        assert_eq!(
            detect(&[
                ("REX_BLOCK", "b1"),
                ("TMUX", "/tmp/tmux-1000/default,12,0"),
                ("TERM_PROGRAM", "rex")
            ]),
            Some(AgentHostKind::Rex)
        );
        assert_eq!(
            detect(&[
                ("HC_TERMINAL_ID", "t1"),
                ("TMUX", "/tmp/tmux-1000/default,12,0"),
                ("TERM_PROGRAM", "tmux")
            ]),
            Some(AgentHostKind::HerdrCore)
        );

        assert_eq!(detect(&[("ZELLIJ", "0")]), Some(AgentHostKind::Zellij));
        assert_eq!(
            detect(&[("ZELLIJ_SESSION_NAME", "work")]),
            Some(AgentHostKind::Zellij)
        );
        // Zellij preserves outer TERM_PROGRAM=rex, so ZELLIJ wins inside Rex.
        assert_eq!(
            detect(&[
                ("REX_BLOCK", "b1"),
                ("TERM_PROGRAM", "rex"),
                ("ZELLIJ", "0")
            ]),
            Some(AgentHostKind::Zellij)
        );
        // Inner tmux/herdr inside Zellij sets TERM_PROGRAM and wins over ZELLIJ.
        assert_eq!(
            detect(&[
                ("ZELLIJ", "0"),
                ("TMUX", "/tmp/tmux-1000/default,12,0"),
                ("TERM_PROGRAM", "tmux")
            ]),
            Some(AgentHostKind::Tmux)
        );
        assert_eq!(
            detect(&[
                ("ZELLIJ", "0"),
                ("HERDR_ENV", "1"),
                ("TERM_PROGRAM", "herdr")
            ]),
            Some(AgentHostKind::Herdr)
        );

        assert_eq!(
            detect(&[
                ("CMUX_SURFACE_ID", "surface:1"),
                ("TERM_PROGRAM", "ghostty")
            ]),
            Some(AgentHostKind::Cmux)
        );
        assert_eq!(
            detect(&[("CMUX_SOCKET_PATH", "/tmp/cmux.sock")]),
            Some(AgentHostKind::Cmux)
        );
        // Inner muxes nested inside cmux win over inherited CMUX_* variables.
        assert_eq!(
            detect(&[
                ("CMUX_SURFACE_ID", "surface:1"),
                ("TMUX", "/tmp/tmux-1000/default,12,0"),
                ("TERM_PROGRAM", "tmux")
            ]),
            Some(AgentHostKind::Tmux)
        );
        assert_eq!(
            detect(&[("CMUX_SURFACE_ID", "surface:1"), ("ZELLIJ", "0")]),
            Some(AgentHostKind::Zellij)
        );

        // Bare KITTY_WINDOW_ID without a remote-control socket does not auto-detect Kitty.
        assert_eq!(detect(&[("KITTY_WINDOW_ID", "1")]), None);
        assert_eq!(
            detect(&[
                ("KITTY_WINDOW_ID", "1"),
                ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123")
            ]),
            Some(AgentHostKind::Kitty)
        );
        // Inner muxes nested inside Kitty win over inherited KITTY_LISTEN_ON.
        assert_eq!(
            detect(&[
                ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123"),
                ("TMUX", "/tmp/tmux-1000/default,12,0"),
                ("TERM_PROGRAM", "tmux")
            ]),
            Some(AgentHostKind::Tmux)
        );
        assert_eq!(
            detect(&[("KITTY_LISTEN_ON", "unix:/tmp/kitty-123"), ("ZELLIJ", "0")]),
            Some(AgentHostKind::Zellij)
        );
        assert_eq!(
            detect(&[
                ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123"),
                ("REX_SESSION", "s1")
            ]),
            Some(AgentHostKind::Rex)
        );

        assert_eq!(
            detect(&[(
                "ITERM_SESSION_ID",
                "w0t0p0:11111111-2222-3333-4444-555555555555"
            )]),
            Some(AgentHostKind::Iterm2)
        );
        assert_eq!(
            detect(&[("TERM_PROGRAM", "iTerm.app")]),
            Some(AgentHostKind::Iterm2)
        );
        // Inner muxes nested inside iTerm2 win over inherited ITERM_SESSION_ID / TERM_PROGRAM.
        assert_eq!(
            detect(&[
                ("ITERM_SESSION_ID", "w0t0p0:uuid"),
                ("TERM_PROGRAM", "iTerm.app"),
                ("ZELLIJ", "0")
            ]),
            Some(AgentHostKind::Zellij)
        );
        assert_eq!(
            detect(&[
                ("ITERM_SESSION_ID", "w0t0p0:uuid"),
                ("TMUX", "/tmp/tmux-501/default,12,0"),
                ("TERM_PROGRAM", "tmux")
            ]),
            Some(AgentHostKind::Tmux)
        );
        assert_eq!(
            detect(&[
                ("ITERM_SESSION_ID", "w0t0p0:uuid"),
                ("TERM_PROGRAM", "iTerm.app"),
                ("HC_TERMINAL_ID", "t1")
            ]),
            Some(AgentHostKind::HerdrCore)
        );
        assert_eq!(
            detect(&[
                ("ITERM_SESSION_ID", "w0t0p0:uuid"),
                ("REX_SESSION", "s1"),
                ("TERM_PROGRAM", "rex")
            ]),
            Some(AgentHostKind::Rex)
        );
        assert_eq!(
            detect(&[
                ("ITERM_SESSION_ID", "w0t0p0:uuid"),
                ("CMUX_SURFACE_ID", "surface:1")
            ]),
            Some(AgentHostKind::Cmux)
        );
        assert_eq!(
            detect(&[
                ("ITERM_SESSION_ID", "w0t0p0:uuid"),
                ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123")
            ]),
            Some(AgentHostKind::Kitty)
        );

        assert_eq!(resolve_host(Some(AgentHostKind::Rex)).name(), "rex");
        assert_eq!(resolve_host(Some(AgentHostKind::Herdr)).name(), "herdr");
        assert_eq!(
            resolve_host(Some(AgentHostKind::HerdrCore)).name(),
            "herdr-core"
        );
        assert_eq!(resolve_host(Some(AgentHostKind::Tmux)).name(), "tmux");
        assert_eq!(resolve_host(Some(AgentHostKind::Zellij)).name(), "zellij");
        assert_eq!(resolve_host(Some(AgentHostKind::Cmux)).name(), "cmux");
        assert_eq!(resolve_host(Some(AgentHostKind::Kitty)).name(), "kitty");
        assert_eq!(resolve_host(Some(AgentHostKind::Iterm2)).name(), "iterm2");

        let noop = resolve_host(Some(AgentHostKind::None));
        assert_eq!(noop.name(), "none");
        assert!(noop.list_agents(&[PathBuf::from("/work")]).is_empty());
        assert!(noop.find_agent("w1:p1").is_none());
        assert!(noop.inspect_agent("w1:p1").is_none());
        assert!(noop.send_message("w1:p1", "hi").is_err());
    }

    #[test]
    fn test_cwd_in_review_roots_and_cli_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let canonical_root = dir.path().canonicalize().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let alias_dir = tempfile::tempdir().unwrap();
        let symlinked_sub = alias_dir.path().join("sub-link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sub, &symlinked_sub).unwrap();

        assert!(!cwd_in_review_roots(
            Path::new(""),
            std::slice::from_ref(&canonical_root)
        ));
        assert!(cwd_in_review_roots(
            &sub,
            std::slice::from_ref(&canonical_root)
        ));
        #[cfg(unix)]
        assert!(cwd_in_review_roots(
            &symlinked_sub,
            std::slice::from_ref(&canonical_root)
        ));
        assert!(!cwd_in_review_roots(
            Path::new("/elsewhere"),
            &[canonical_root]
        ));

        let mut ok_cmd = Command::new("cat");
        let output = run_cli_output(&mut ok_cmd, "cat", Some("hello"), Duration::from_secs(2))
            .expect("cat succeeds");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"hello");

        let mut slow_cmd = Command::new("sleep");
        slow_cmd.arg("5");
        let err = run_cli_output(&mut slow_cmd, "sleep", None, Duration::from_millis(60))
            .expect_err("slow command times out");
        assert_eq!(err, "sleep timed out");

        // Early child exit with large stdin preserves stderr instead of failing with EPIPE.
        let big_input = "x".repeat(128 * 1024);
        let mut early_exit = Command::new("sh");
        early_exit.args(["-c", "echo closed >&2; exit 1"]);
        let output = run_cli_output(
            &mut early_exit,
            "sh",
            Some(&big_input),
            Duration::from_secs(2),
        )
        .expect("early exit returns stderr output");
        assert!(!output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "closed");

        // Stalled child that ignores a large stdin payload still respects timeout.
        let mut stalled_stdin = Command::new("sleep");
        stalled_stdin.arg("5");
        let err = run_cli_output(
            &mut stalled_stdin,
            "sleep",
            Some(&big_input),
            Duration::from_millis(60),
        )
        .expect_err("stalled stdin times out");
        assert_eq!(err, "sleep timed out");

        // Shared target/location helpers.
        assert_eq!(SessionScope::Current.encode("p1"), "p1");
        assert_eq!(
            SessionScope::Named("work".to_string()).encode("p1"),
            "work\x1fp1"
        );
        assert_eq!(SessionScope::decode("p1"), (SessionScope::Current, "p1"));
        assert_eq!(
            SessionScope::decode("work\x1fp1"),
            (SessionScope::Named("work".to_string()), "p1")
        );
        assert_eq!(join_location(&["tab", "tab", "pane"], "fb"), "tab / pane");
        assert_eq!(join_location(&["", ""], "fb"), "fb");
    }
}
