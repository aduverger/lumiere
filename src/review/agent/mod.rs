//! Host-agnostic coding agent integration: `AgentHost` abstraction, background
//! discovery/polling, and safe message delivery behind the `AgentLink` facade.

mod acp;
mod claude_stream;
mod cmux;
mod codex_app_server;
#[cfg(unix)]
mod codex_ws;
mod composite;
mod fork_ledger;
mod headless;
mod herdr;
mod herdr_core;
mod iterm2;
mod kitty;
mod pi_rpc;
mod process;
mod rex;
mod seance;
mod tmux;
mod zellij;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use clap::ValueEnum;
use serde::Deserialize;
use serde_json::Value;

pub(crate) use headless::find_binary_in_paths;
pub use process::{detect_calling_agent, KnownAgent};

pub(super) const CLI_TIMEOUT: Duration = Duration::from_secs(3);
const CLI_POLL_INTERVAL: Duration = Duration::from_millis(10);
const REFRESH_INTERVAL: Duration = Duration::from_secs(3);
const HEADLESS_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
const ERROR_NOTICE_MAX_CHARS: usize = 120;
pub(super) const TARGET_ID_SEP: char = '\x1f';

const PROGRAM_NAME: &str = "lumiere";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AgentState {
    Starting,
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
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "" | "unknown" => Self::Unknown,
            "starting" => Self::Starting,
            "idle" => Self::Idle,
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "error" => Self::Error,
            _ => Self::Other(normalized),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Starting => "starting",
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

    pub(super) fn urgency(&self) -> u8 {
        match self {
            Self::Blocked => 4,
            Self::Error => 3,
            Self::Done => 2,
            Self::Starting | Self::Working => 1,
            Self::Idle | Self::Other(_) | Self::Unknown => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentError {
    /// Latest turn failed, but the session is still alive and can accept retries.
    Recoverable(String),
    /// The underlying process or connection exited; re-attach is required.
    Fatal(String),
}

impl AgentError {
    pub fn detail(&self) -> &str {
        match self {
            Self::Recoverable(detail) | Self::Fatal(detail) => detail.as_str(),
        }
    }

    pub fn is_fatal(&self) -> bool {
        matches!(self, Self::Fatal(_))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentStatus {
    pub app: String,
    pub state: AgentState,
    pub error: Option<AgentError>,
}

impl AgentStatus {
    pub fn new(app: impl Into<String>, state: AgentState) -> Self {
        let raw = app.into();
        let app = KnownAgent::from_name(&raw).map_or(raw, |agent| agent.as_str().to_string());
        Self {
            app,
            state,
            error: None,
        }
    }

    pub fn known(agent: KnownAgent, state: AgentState) -> Self {
        Self {
            app: agent.as_str().to_string(),
            state,
            error: None,
        }
    }

    #[must_use]
    pub fn with_error(mut self, error: Option<AgentError>) -> Self {
        self.error = error;
        self
    }

    #[cfg(test)]
    pub fn error_detail(&self) -> Option<&str> {
        self.error
            .as_ref()
            .map(AgentError::detail)
            .filter(|detail| !detail.is_empty())
    }

    pub fn is_fatal_error(&self) -> bool {
        self.state == AgentState::Error && !matches!(self.error, Some(AgentError::Recoverable(_)))
    }

    pub(super) fn unknown_known(agent: KnownAgent) -> Self {
        Self::known(agent, AgentState::Unknown)
    }
}

fn format_error_detail(app: &str, raw_detail: &str, fatal: bool) -> String {
    let detail = headless::collapse_whitespace(raw_detail, ERROR_NOTICE_MAX_CHARS);
    if detail.is_empty() {
        return if fatal {
            format!("{app} stopped with an error")
        } else {
            format!("{app} turn failed")
        };
    }
    let already_prefixed = detail
        .get(..app.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(app))
        && detail
            .as_bytes()
            .get(app.len())
            .is_some_and(|b| matches!(b, b' ' | b':'));
    if already_prefixed {
        detail
    } else {
        format!("{app} error: {detail}")
    }
}

fn format_agent_error_notice(status: &AgentStatus) -> String {
    let app = status.app.as_str();
    let Some(error) = &status.error else {
        return format!("{app} stopped with an error");
    };
    format_error_detail(app, error.detail(), error.is_fatal())
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum OscOwnership {
    ConfirmedForegroundProcess,
    ForegroundAgent(KnownAgent),
    NonShellForeground,
}

pub(super) fn match_osc_record(
    app: &str,
    state_raw: &str,
    ownership: OscOwnership,
) -> Option<AgentStatus> {
    let app_trimmed = app.trim();
    let state = AgentState::parse(state_raw);
    match ownership {
        OscOwnership::ConfirmedForegroundProcess => {
            let agent = KnownAgent::parse_alias(app_trimmed)?;
            Some(AgentStatus::known(agent, state))
        }
        OscOwnership::ForegroundAgent(fg_agent) => {
            if app_trimmed.is_empty() || KnownAgent::parse_alias(app_trimmed) == Some(fg_agent) {
                Some(AgentStatus::known(fg_agent, state))
            } else {
                None
            }
        }
        OscOwnership::NonShellForeground => {
            if matches!(
                state,
                AgentState::Done | AgentState::Error | AgentState::Unknown
            ) {
                return None;
            }
            let agent = KnownAgent::parse_alias(app_trimmed)?;
            Some(AgentStatus::known(agent, state))
        }
    }
}

pub(super) fn rank_targets<K: Ord>(
    items: impl IntoIterator<Item = (K, AgentTarget)>,
) -> Vec<AgentTarget> {
    let mut ranked: Vec<(K, AgentTarget)> = items.into_iter().collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0));
    ranked.into_iter().map(|(_, target)| target).collect()
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ForkStatus {
    #[default]
    None,
    /// A Lumiere-owned review fork exists and the parent has not changed since.
    ResumableFork,
    /// The parent session moved ahead since Lumiere's last fork; attaching creates a fresh fork.
    ParentUpdated,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionTargetInfo {
    pub summary: String,
    pub updated_at: Option<u64>,
    pub is_new: bool,
    pub fork_status: ForkStatus,
    /// Candidate/parent ID that this forked session corresponds to in the picker, if any.
    pub parent_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AgentTargetKind {
    #[default]
    Live,
    Session(SessionTargetInfo),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTarget {
    /// Opaque host-owned identifier (for example, an encoded session+block in Rex).
    pub id: String,
    /// Human-readable location shown in the agent picker (session, tab, workspace, or machine).
    pub location: String,
    pub cwd: PathBuf,
    pub status: AgentStatus,
    pub kind: AgentTargetKind,
}

impl AgentTarget {
    pub fn live(id: String, location: String, cwd: PathBuf, status: AgentStatus) -> Self {
        Self {
            id,
            location,
            cwd,
            status,
            kind: AgentTargetKind::Live,
        }
    }

    pub fn is_live(&self) -> bool {
        matches!(self.kind, AgentTargetKind::Live)
    }

    pub fn is_session(&self) -> bool {
        matches!(self.kind, AgentTargetKind::Session(_))
    }

    pub fn session_info(&self) -> Option<&SessionTargetInfo> {
        match &self.kind {
            AgentTargetKind::Session(info) => Some(info),
            AgentTargetKind::Live => None,
        }
    }

    pub fn matches_attached(&self, attached: &Self) -> bool {
        self.id == attached.id
            || attached
                .session_info()
                .and_then(|info| info.parent_id.as_deref())
                == Some(self.id.as_str())
    }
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

/// How a live agent's working directory matches a review scope.
/// Ordered by priority so `Direct` outranks `ParentWorkspace`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ScopeMatch {
    ParentWorkspace,
    Direct,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewScope {
    /// Directories whose subtrees (`cwd.starts_with(root)`) directly belong to this review.
    pub roots: Vec<PathBuf>,
    /// Immediate enclosing workspace directory for single-repo reviews, matched by exact path
    /// (`cwd == parent`) and ranked after direct matches.
    pub parent_workspace: Option<PathBuf>,
}

impl ReviewScope {
    #[cfg(test)]
    pub fn direct(roots: Vec<PathBuf>) -> Self {
        Self {
            roots,
            parent_workspace: None,
        }
    }

    pub fn for_single_repo(
        repo_root: PathBuf,
        launch_dir: Option<PathBuf>,
        home_dir: Option<&Path>,
    ) -> Self {
        let parent_workspace = parent_workspace_for(&repo_root, home_dir);
        let mut roots = vec![repo_root];
        if let Some(dir) = launch_dir {
            if !roots.contains(&dir) {
                roots.push(dir);
            }
        }
        Self {
            roots,
            parent_workspace,
        }
    }

    pub fn for_workspace(mut repo_roots: Vec<PathBuf>, launch_dir: Option<PathBuf>) -> Self {
        if let Some(dir) = launch_dir {
            if !repo_roots.contains(&dir) {
                repo_roots.push(dir);
            }
        }
        Self {
            roots: repo_roots,
            parent_workspace: None,
        }
    }

    fn match_cwd(&self, cwd: &Path) -> Option<ScopeMatch> {
        if cwd.as_os_str().is_empty() {
            return None;
        }
        if let Some(matched) = self.match_path(cwd) {
            return Some(matched);
        }
        cwd.canonicalize()
            .ok()
            .and_then(|canonical| self.match_path(&canonical))
    }

    fn match_path(&self, path: &Path) -> Option<ScopeMatch> {
        if self.roots.iter().any(|root| path.starts_with(root)) {
            return Some(ScopeMatch::Direct);
        }
        if self
            .parent_workspace
            .as_deref()
            .is_some_and(|parent| path == parent)
        {
            return Some(ScopeMatch::ParentWorkspace);
        }
        None
    }
}

fn parent_workspace_for(repo_root: &Path, home_dir: Option<&Path>) -> Option<PathBuf> {
    let parent = repo_root.parent()?;
    parent.parent()?;
    if let Some(home) = home_dir {
        if parent == home
            || home
                .canonicalize()
                .is_ok_and(|canonical_home| parent == canonical_home)
        {
            return None;
        }
    }
    Some(parent.to_path_buf())
}

/// Control-plane interface implemented by a terminal or multiplexer host (e.g. Rex, Herdr).
///
/// Each implementation enforces its own liveness checks (such as matching OSC 7501 status
/// owner PID against foreground PID) and returns `None` from `inspect_agent` when the agent
/// is no longer running in that target.
pub trait AgentHost: Send + Sync {
    #[cfg(test)]
    fn name(&self) -> &'static str;

    /// Lists live agent targets matching `scope`, with direct matches ahead of any
    /// parent-workspace matches and each tier ordered most-recent or highest-priority first.
    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget>;

    /// Resolves an explicit CLI `--agent-target` hint into a live target.
    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget>;

    /// Re-queries a previously discovered target by opaque `id`; returns `None` if gone.
    fn inspect_agent(&self, id: &str) -> Option<AgentStatus>;

    /// Delivers a sanitized review prompt into the target and submits it.
    fn send_message(&self, id: &str, message: &str) -> Result<(), String>;

    /// Selects how review prompts are formatted for `id` (shell CLI vs native Pi tools).
    fn prompt_mode(&self, _id: &str) -> PromptMode {
        PromptMode::ShellCli
    }

    /// Attaches to (or spawns/forks) a target off the UI thread.
    /// Live multiplexer hosts need no spawn step and return `Ok(None)`.
    fn attach_agent(&self, _id: &str, _scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        Ok(None)
    }

    /// Detaches from a previously attached target (stopping any owned headless subprocess).
    fn detach_agent(&self, _id: &str) {}

    /// Detaches any active owned headless session and shuts down any warm harness processes.
    fn detach_active(&self) {}
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeadlessPermissions {
    /// Full tool access so headless agents can reply and apply approved edits
    #[default]
    Auto,
    /// Restrict headless agents to read/search tools plus review replies
    ReadOnly,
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
    /// Kitty terminal emulator (requires `listen_on` and `allow_remote_control`)
    Kitty,
    /// iTerm2 terminal emulator (macOS)
    Iterm2,
    /// Seance terminal multiplexer (Linux)
    Seance,
    /// Headless forked sessions only (skip multiplexer probing)
    Headless,
    /// Disable live and headless agent integration
    None,
}

struct NoopHost;

impl AgentHost for NoopHost {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        "none"
    }

    fn list_agents(&self, _scope: &ReviewScope) -> Vec<AgentTarget> {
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
    if is_set("SEANCE_SOCKET_PATH") || is_set("SEANCE_SURFACE_ID") || is_set("SEANCE_PANEL_ID") {
        return Some(AgentHostKind::Seance);
    }

    None
}

fn build_headless_harnesses(
    permissions: HeadlessPermissions,
    headless_agy: bool,
) -> Vec<Box<dyn headless::HeadlessHarness>> {
    let mut harnesses: Vec<Box<dyn headless::HeadlessHarness>> = Vec::new();
    if let Some(pi) = pi_rpc::PiHarness::detect(permissions) {
        harnesses.push(Box::new(pi));
    }
    if let Some(claude) = claude_stream::ClaudeHarness::detect(permissions) {
        harnesses.push(Box::new(claude));
    }
    if let Some(codex) = codex_app_server::CodexHarness::detect(permissions) {
        harnesses.push(Box::new(codex));
    }
    if let Some(opencode) = acp::AcpHarness::detect(acp::AcpBackend::OpenCode, permissions) {
        harnesses.push(Box::new(opencode));
    }
    if let Some(vibe) = acp::AcpHarness::detect(acp::AcpBackend::Vibe, permissions) {
        harnesses.push(Box::new(vibe));
    }
    if headless_agy {
        if let Some(agy) = acp::AcpHarness::detect(acp::AcpBackend::Agy, permissions) {
            harnesses.push(Box::new(agy));
        }
    }
    harnesses
}

pub fn resolve_host(
    kind: Option<AgentHostKind>,
    permissions: HeadlessPermissions,
    headless_agy: bool,
) -> Arc<dyn AgentHost> {
    let effective = match kind.unwrap_or(AgentHostKind::Auto) {
        AgentHostKind::Auto => {
            detect_host_kind_with(|key| std::env::var(key).ok()).unwrap_or(AgentHostKind::Headless)
        }
        explicit => explicit,
    };
    let live: Box<dyn AgentHost> = match effective {
        AgentHostKind::Rex => Box::new(rex::RexHost::new()),
        AgentHostKind::Herdr => Box::new(herdr::HerdrHost::new()),
        AgentHostKind::HerdrCore => Box::new(herdr_core::HerdrCoreHost::new()),
        AgentHostKind::Tmux => Box::new(tmux::TmuxHost::new()),
        AgentHostKind::Zellij => Box::new(zellij::ZellijHost::new()),
        AgentHostKind::Cmux => Box::new(cmux::CmuxHost::new()),
        AgentHostKind::Kitty => Box::new(kitty::KittyHost::new()),
        AgentHostKind::Iterm2 => Box::new(iterm2::Iterm2Host::new()),
        AgentHostKind::Seance => Box::new(seance::SeanceHost::new()),
        AgentHostKind::Headless => {
            return Arc::new(composite::CompositeHost::headless_only(
                build_headless_harnesses(permissions, headless_agy),
            ));
        }
        AgentHostKind::Auto | AgentHostKind::None => return Arc::new(NoopHost),
    };
    Arc::new(composite::CompositeHost::new(
        live,
        build_headless_harnesses(permissions, headless_agy),
    ))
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
    scope: &ReviewScope,
) -> Vec<AgentTarget> {
    match target_hint {
        Some(hint) => host.find_agent(hint).into_iter().collect(),
        None => host.list_agents(scope),
    }
}

fn lumiere_command() -> String {
    match std::env::current_exe() {
        Ok(executable) => command_for(&executable, std::env::var_os("PATH").as_deref()),
        Err(_) => PROGRAM_NAME.to_string(),
    }
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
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
        shell_single_quote(&executable.display().to_string())
    }
}

fn author_flag(author: Option<&str>) -> String {
    let Some(raw) = author.map(str::trim).filter(|value| !value.is_empty()) else {
        return String::new();
    };
    let name = KnownAgent::from_name(raw).map_or(raw, |agent| agent.as_str());
    let safe_bare = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if safe_bare {
        format!(" --author {name}")
    } else {
        format!(" --author {}", shell_single_quote(name))
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum PromptMode {
    #[default]
    ShellCli,
    PiTools,
}

fn message_for_agent(
    review_path: &Path,
    comments: &str,
    author: Option<&str>,
    has_earlier_comments: bool,
    prompt_mode: PromptMode,
) -> String {
    let review_path_str = review_path.display().to_string();
    let trailer = if author.map(str::trim).and_then(KnownAgent::from_name) == Some(KnownAgent::Pi) {
        let payload = serde_json::json!({ "repo": review_path_str });
        format!("\n\n<!-- lumiere:v1 {payload} -->")
    } else {
        String::new()
    };
    let message = match prompt_mode {
        PromptMode::PiTools => {
            let repo_arg = serde_json::to_string(&review_path_str)
                .unwrap_or_else(|_| format!("\"{review_path_str}\""));
            let earlier_comments = if has_earlier_comments {
                format!(
                    "\nEarlier comments of a thread: call `lumiere_thread_show` with `thread_id` and `repo` ({repo_arg})."
                )
            } else {
                String::new()
            };
            format!(
                "Lumiere review comments. Answer each thread below by calling the `lumiere_reply` tool \
                 with `thread_id`, `repo` ({repo_arg}), and `body` (your Markdown reply).\n\
                 Reply ONLY via that tool (whether you agree and what you would change). \
                 Do not answer or summarize in chat; at most write \"Replied.\" \
                 Edit code only after I approve in that thread.\
                 {earlier_comments}\n\n\
                 {comments}{trailer}"
            )
        }
        PromptMode::ShellCli => {
            let lumiere = lumiere_command();
            let quoted_path = shell_single_quote(&review_path_str);
            let author_arg = author_flag(author);
            let earlier_comments = if has_earlier_comments {
                format!(
                    "\nEarlier comments of a thread: {lumiere} thread show <thread-id> --repo {quoted_path}"
                )
            } else {
                String::new()
            };
            format!(
                "Lumiere review comments. Answer each thread below with:\n\
                 {lumiere} thread reply <thread-id> --repo {quoted_path}{author_arg} --body '<reply>'\n\
                 Reply ONLY via that command (whether you agree and what you would change). \
                 Do not answer or summarize in chat; at most write \"Replied.\" \
                 Edit code only after I approve in that thread.\
                 {earlier_comments}\n\n\
                 {comments}{trailer}"
            )
        }
    };
    // Strip control characters so none can terminate a bracketed paste sequence early.
    message
        .chars()
        .filter(|character| *character == '\n' || !character.is_control())
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentPollUpdate {
    pub status_changed: bool,
    pub candidates_changed: bool,
    pub notice: Option<String>,
    pub error: Option<String>,
}

pub struct AgentLink {
    host: Arc<dyn AgentHost>,
    scope: ReviewScope,
    worker: Option<AgentWorker>,
    target: Option<AgentTarget>,
    candidates: Vec<AgentTarget>,
    review_path: PathBuf,
    explicit_target_hint: bool,
    selection_generation: Arc<AtomicU64>,
    session_op_in_flight: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
    pending_attach_generation: Option<u64>,
    refresh_generation: u64,
    searched: bool,
    user_selected: bool,
    refreshed_at: Instant,
    refreshes_in_flight: usize,
}

impl Drop for AgentLink {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.selection_generation.fetch_add(1, Ordering::SeqCst);
        let wait_for_worker = self.pending_attach_generation.take().is_some()
            || self.session_op_in_flight.load(Ordering::SeqCst);
        if let Some(worker) = &mut self.worker {
            worker.shutdown(wait_for_worker);
        }
        self.host.detach_active();
    }
}

impl AgentLink {
    fn from_parts(
        host: Arc<dyn AgentHost>,
        scope: ReviewScope,
        review_path: PathBuf,
        spawn_worker: bool,
        explicit_target_hint: bool,
    ) -> Self {
        let selection_generation = Arc::new(AtomicU64::new(0));
        let session_op_in_flight = Arc::new(AtomicBool::new(false));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let worker = spawn_worker.then(|| {
            AgentWorker::spawn(
                Arc::clone(&host),
                WorkerControl {
                    selection_generation: Arc::clone(&selection_generation),
                    session_op_in_flight: Arc::clone(&session_op_in_flight),
                    shutting_down: Arc::clone(&shutting_down),
                },
            )
        });
        Self {
            host,
            scope,
            worker,
            target: None,
            candidates: Vec::new(),
            review_path,
            explicit_target_hint,
            selection_generation,
            session_op_in_flight,
            shutting_down,
            pending_attach_generation: None,
            refresh_generation: 0,
            searched: false,
            user_selected: false,
            refreshed_at: Instant::now(),
            refreshes_in_flight: 0,
        }
    }

    pub fn connect(
        host: Arc<dyn AgentHost>,
        scope: ReviewScope,
        review_path: PathBuf,
        target_hint: Option<String>,
    ) -> Self {
        let explicit_target_hint = target_hint.is_some();
        let link = Self::from_parts(host, scope.clone(), review_path, true, explicit_target_hint);
        if let Some(worker) = &link.worker {
            worker.request(AgentRequest::Attach {
                target: target_hint,
                scope,
            });
        }
        link
    }

    #[cfg(test)]
    pub(crate) fn new_with_worker(
        host: Arc<dyn AgentHost>,
        scope: ReviewScope,
        review_path: PathBuf,
    ) -> Self {
        Self::from_parts(host, scope, review_path, true, false)
    }

    #[cfg(test)]
    fn new(host: Arc<dyn AgentHost>, review_path: PathBuf) -> Self {
        Self::from_parts(host, ReviewScope::default(), review_path, false, false)
    }

    #[cfg(test)]
    pub fn host_name(&self) -> &'static str {
        self.host.name()
    }

    #[cfg(test)]
    fn has_searched(&self) -> bool {
        self.searched
    }

    #[cfg(test)]
    fn attach(&mut self, target_hint: Option<&str>, scope: &ReviewScope) {
        self.explicit_target_hint = target_hint.is_some();
        let candidates = discover_initial_candidates(self.host.as_ref(), target_hint, scope);
        self.apply_attached(candidates);
    }

    pub(crate) fn apply_attached(&mut self, candidates: Vec<AgentTarget>) {
        if !self.user_selected {
            let chosen = if self.explicit_target_hint {
                candidates.first().cloned()
            } else {
                candidates.iter().find(|target| target.is_live()).cloned()
            };
            match chosen {
                Some(target) if target.is_session() => {
                    self.begin_session_attach(target);
                }
                other => {
                    self.refresh_generation = self.refresh_generation.wrapping_add(1);
                    self.target = other;
                }
            }
        }
        self.candidates = candidates;
        self.searched = true;
    }

    pub fn is_attached(&self) -> bool {
        self.target.is_some()
    }

    pub fn is_attached_session(&self) -> bool {
        self.target.as_ref().is_some_and(AgentTarget::is_session)
    }

    pub fn is_working_headless(&self) -> bool {
        self.target.as_ref().is_some_and(|target| {
            target.is_session()
                && matches!(
                    target.status.state,
                    AgentState::Working | AgentState::Starting
                )
        })
    }

    pub fn attached_id(&self) -> Option<&str> {
        self.target.as_ref().map(|target| target.id.as_str())
    }

    pub fn attached_target(&self) -> Option<&AgentTarget> {
        self.target.as_ref()
    }

    pub fn attached_app(&self) -> Option<&str> {
        self.target
            .as_ref()
            .map(|target| target.status.app.as_str())
    }

    pub fn known_candidates(&self) -> &[AgentTarget] {
        &self.candidates
    }

    pub(crate) fn apply_candidates(&mut self, candidates: Vec<AgentTarget>) {
        self.candidates = candidates;
        self.searched = true;
    }

    pub fn select_target(&mut self, target: Option<AgentTarget>) {
        self.user_selected = true;
        if target
            .as_ref()
            .zip(self.target.as_ref())
            .is_some_and(|(next, cur)| {
                next.matches_attached(cur) && cur.status.state != AgentState::Error
            })
        {
            return;
        }
        let had_session = self.target.as_ref().is_some_and(AgentTarget::is_session)
            || self.pending_attach_generation.is_some();
        match target {
            Some(next) if next.is_session() => {
                if self.worker.is_none() && had_session {
                    if let Some(prev) = &self.target {
                        self.host.detach_agent(&prev.id);
                    }
                }
                self.begin_session_attach(next);
            }
            other => {
                self.selection_generation.fetch_add(1, Ordering::SeqCst);
                self.refresh_generation = self.refresh_generation.wrapping_add(1);
                self.pending_attach_generation = None;
                if had_session {
                    self.request_detach_active();
                }
                self.target = other;
            }
        }
    }

    #[cfg(test)]
    pub fn set_target(&mut self, target: Option<AgentTarget>) {
        self.select_target(target);
    }

    fn begin_session_attach(&mut self, mut target: AgentTarget) {
        let id = target.id.clone();
        let generation = self.selection_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        target.status.state = AgentState::Starting;
        target.status.error = None;
        self.pending_attach_generation = Some(generation);
        self.target = Some(target);
        if let Some(worker) = &self.worker {
            worker.request(AgentRequest::AttachSession {
                generation,
                id,
                scope: self.scope.clone(),
            });
        } else {
            let result = self.host.attach_agent(&id, &self.scope);
            let mut unused = AgentPollUpdate::default();
            self.apply_session_attached(generation, result, &mut unused);
        }
    }

    fn request_detach_active(&self) {
        if let Some(worker) = &self.worker {
            worker.request(AgentRequest::DetachActive);
        } else if let Some(prev) = &self.target {
            if prev.is_session() {
                self.host.detach_agent(&prev.id);
            }
        }
    }

    fn apply_session_attached(
        &mut self,
        generation: u64,
        result: Result<Option<AgentTarget>, String>,
        update: &mut AgentPollUpdate,
    ) {
        if self.pending_attach_generation != Some(generation) {
            return;
        }
        self.pending_attach_generation = None;
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        self.refreshed_at = Instant::now();
        update.status_changed = true;
        match result {
            Ok(Some(active)) => {
                let app = active.status.app.clone();
                self.target = Some(active);
                update.candidates_changed = true;
                update.notice = Some(format!("attached to {app} session"));
            }
            Ok(None) => {
                if let Some(target) = &mut self.target {
                    target.status.state = AgentState::Idle;
                    target.status.error = None;
                }
            }
            Err(error) => {
                self.target = None;
                update.error = Some(error);
            }
        }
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

    pub fn request_candidates(&self) {
        if let Some(worker) = &self.worker {
            worker.request(AgentRequest::FindCandidates {
                scope: self.scope.clone(),
            });
        }
    }

    pub fn poll(&mut self) -> AgentPollUpdate {
        let mut update = AgentPollUpdate::default();
        while let Some(response) = self.worker.as_ref().and_then(AgentWorker::try_recv) {
            match response {
                AgentResponse::Attached(candidates) => {
                    self.apply_attached(candidates);
                    self.refreshed_at = Instant::now();
                    update.status_changed = true;
                    update.candidates_changed = true;
                }
                AgentResponse::Refreshed {
                    id,
                    generation,
                    status,
                } => {
                    self.refreshes_in_flight = self.refreshes_in_flight.saturating_sub(1);
                    if generation == self.refresh_generation {
                        self.apply_refresh_update(&id, status, &mut update);
                    }
                }
                AgentResponse::Candidates(candidates) => {
                    self.apply_candidates(candidates);
                    update.candidates_changed = true;
                }
                AgentResponse::SessionAttached { generation, result } => {
                    self.apply_session_attached(generation, result, &mut update);
                }
            }
        }

        let refresh_interval = if self.is_attached_session() {
            HEADLESS_REFRESH_INTERVAL
        } else {
            REFRESH_INTERVAL
        };
        if self.target.is_some()
            && self.pending_attach_generation.is_none()
            && self.refreshes_in_flight == 0
            && self.refreshed_at.elapsed() > refresh_interval
        {
            self.schedule_refresh();
        }
        update
    }

    fn schedule_refresh(&mut self) {
        if self.pending_attach_generation.is_some() {
            return;
        }
        if let Some(id) = self.attached_id().map(str::to_string) {
            if let Some(worker) = &self.worker {
                worker.request(AgentRequest::Refresh {
                    id,
                    generation: self.refresh_generation,
                });
                self.refreshes_in_flight += 1;
            }
        }
        self.refreshed_at = Instant::now();
    }

    fn refresh(&mut self) {
        if self.pending_attach_generation.is_some() {
            return;
        }
        let Some(id) = self.target.as_ref().map(|target| target.id.clone()) else {
            return;
        };
        let status = self.host.inspect_agent(&id);
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        let _ = self.apply_refresh(&id, status);
    }

    fn apply_refresh_update(
        &mut self,
        id: &str,
        status: Option<AgentStatus>,
        update: &mut AgentPollUpdate,
    ) {
        if self.pending_attach_generation.is_some() {
            return;
        }
        let (changed, error_notice) = self.apply_refresh_inner(id, status);
        if changed {
            update.status_changed = true;
        }
        if let Some(notice) = error_notice {
            update.notice = Some(notice);
        }
    }

    /// Applies an asynchronous refresh only if the same target is still attached.
    /// Returns true if the visible state changed.
    fn apply_refresh(&mut self, id: &str, status: Option<AgentStatus>) -> bool {
        self.apply_refresh_inner(id, status).0
    }

    fn apply_refresh_inner(
        &mut self,
        id: &str,
        status: Option<AgentStatus>,
    ) -> (bool, Option<String>) {
        let Some(target) = &mut self.target else {
            return (false, None);
        };
        if target.id != id {
            return (false, None);
        }
        match status {
            Some(next) if next != target.status => {
                let error_notice = if target.is_session()
                    && next.state == AgentState::Error
                    && (target.status.state != AgentState::Error
                        || target.status.error != next.error)
                {
                    Some(format_agent_error_notice(&next))
                } else {
                    None
                };
                target.status = next;
                (true, error_notice)
            }
            Some(_) => (false, None),
            None => {
                self.target = None;
                (true, None)
            }
        }
    }

    /// Re-inspects the target live before pasting so we never type into a shell or blocked prompt.
    pub fn send_comments(
        &mut self,
        comments: &str,
        has_earlier_comments: bool,
    ) -> Result<(), String> {
        let Some((agent, was_session)) = self
            .target
            .as_ref()
            .map(|target| (target.status.app.clone(), target.is_session()))
        else {
            return Err("no agent attached".to_string());
        };
        if self.pending_attach_generation.is_some() {
            return Err(format!("{agent} is still starting"));
        }
        self.refresh();
        let Some(target) = &self.target else {
            return Err(if was_session {
                format!("{agent} session is no longer running")
            } else {
                format!("the pane no longer runs {agent}")
            });
        };
        if target.status.state == AgentState::Starting {
            return Err(format!("{agent} is still starting"));
        }
        if target.is_session() && target.status.is_fatal_error() {
            return Err(format_agent_error_notice(&target.status));
        }
        if target.status.state.is_blocked() {
            return Err(format!("{agent} is waiting for you"));
        }
        let prompt_mode = self.host.prompt_mode(&target.id);
        let message = message_for_agent(
            &self.review_path,
            comments,
            Some(target.status.app.as_str()),
            has_earlier_comments,
            prompt_mode,
        );
        let target_id = target.id.clone();
        if let Err(err) = self.host.send_message(&target_id, &message) {
            if was_session {
                self.refresh();
                let fatal = self
                    .target
                    .as_ref()
                    .is_some_and(|target| target.status.is_fatal_error());
                return Err(format_error_detail(&agent, &err, fatal));
            }
            return Err(err);
        }
        if was_session {
            self.refresh_generation = self.refresh_generation.wrapping_add(1);
            if let Some(target) = &mut self.target {
                target.status.state = AgentState::Working;
                target.status.error = None;
            }
        }
        self.schedule_refresh();
        Ok(())
    }
}

enum AgentRequest {
    Attach {
        target: Option<String>,
        scope: ReviewScope,
    },
    Refresh {
        id: String,
        generation: u64,
    },
    FindCandidates {
        scope: ReviewScope,
    },
    AttachSession {
        generation: u64,
        id: String,
        scope: ReviewScope,
    },
    DetachActive,
}

enum AgentResponse {
    Attached(Vec<AgentTarget>),
    Refreshed {
        id: String,
        generation: u64,
        status: Option<AgentStatus>,
    },
    Candidates(Vec<AgentTarget>),
    SessionAttached {
        generation: u64,
        result: Result<Option<AgentTarget>, String>,
    },
}

struct WorkerControl {
    selection_generation: Arc<AtomicU64>,
    session_op_in_flight: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
}

/// Runs host discovery and status polling off the UI thread so startup and periodic
/// refreshes never stall keyboard input.
struct AgentWorker {
    tx: Option<Sender<AgentRequest>>,
    rx: Receiver<AgentResponse>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AgentWorker {
    fn spawn(host: Arc<dyn AgentHost>, control: WorkerControl) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<AgentRequest>();
        let (res_tx, res_rx) = mpsc::channel::<AgentResponse>();

        let handle = thread::spawn(move || {
            let mut active_session: Option<String> = None;
            while let Ok(request) = req_rx.recv() {
                let Some(response) =
                    handle_worker_request(host.as_ref(), &control, &mut active_session, request)
                else {
                    continue;
                };
                if res_tx.send(response).is_err() {
                    break;
                }
            }
        });

        Self {
            tx: Some(req_tx),
            rx: res_rx,
            handle: Some(handle),
        }
    }

    fn request(&self, req: AgentRequest) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(req);
        }
    }

    fn try_recv(&self) -> Option<AgentResponse> {
        self.rx.try_recv().ok()
    }

    fn shutdown(&mut self, wait_for_exit: bool) {
        self.tx.take();
        if wait_for_exit {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

struct ClearFlagOnDrop<'a>(&'a AtomicBool);

impl Drop for ClearFlagOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn handle_worker_request(
    host: &dyn AgentHost,
    control: &WorkerControl,
    active_session: &mut Option<String>,
    request: AgentRequest,
) -> Option<AgentResponse> {
    match request {
        AgentRequest::Attach { target, scope } => Some(AgentResponse::Attached(
            discover_initial_candidates(host, target.as_deref(), &scope),
        )),
        AgentRequest::Refresh { id, generation } => {
            let status = host.inspect_agent(&id);
            Some(AgentResponse::Refreshed {
                id,
                generation,
                status,
            })
        }
        AgentRequest::FindCandidates { scope } => {
            Some(AgentResponse::Candidates(host.list_agents(&scope)))
        }
        AgentRequest::AttachSession {
            generation,
            id,
            scope,
        } => {
            control.session_op_in_flight.store(true, Ordering::SeqCst);
            let _guard = ClearFlagOnDrop(&control.session_op_in_flight);
            if control.selection_generation.load(Ordering::SeqCst) != generation {
                return None;
            }
            if let Some(prev_id) = active_session.take() {
                host.detach_agent(&prev_id);
            }
            if control.selection_generation.load(Ordering::SeqCst) != generation {
                return None;
            }
            let result = host.attach_agent(&id, &scope);
            if control.selection_generation.load(Ordering::SeqCst) != generation {
                if let Ok(Some(stale)) = result {
                    host.detach_agent(&stale.id);
                }
                return None;
            }
            if let Ok(Some(active)) = &result {
                *active_session = Some(active.id.clone());
            }
            Some(AgentResponse::SessionAttached { generation, result })
        }
        AgentRequest::DetachActive => {
            control.session_op_in_flight.store(true, Ordering::SeqCst);
            let _guard = ClearFlagOnDrop(&control.session_op_in_flight);
            if control.shutting_down.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(prev_id) = active_session.take() {
                host.detach_agent(&prev_id);
            }
            None
        }
    }
}

#[cfg(test)]
mod tests;
