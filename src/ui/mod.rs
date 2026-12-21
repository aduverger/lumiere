mod coordinates;
mod editor;
mod input;
pub(crate) mod keybindings;
mod line_select;
mod markdown;
mod mouse;
mod program_status;
mod spinner;
pub(crate) mod state;
mod text;
pub(crate) mod theme;
pub(crate) mod views;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Once;
use std::time::{Duration, Instant};

use crossterm::{
    cursor,
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;

use crate::config::{
    CoreConfig, DEFAULT_MAX_ANCHOR_PREVIEW_LINES, DEFAULT_MAX_INLINE_THREAD_ROWS,
    DEFAULT_SCROLL_LINES,
};
use crate::diff::github::{
    detect_current_branch_pr, fetch_pr_info, is_pr_url, load_pr_file_diffs, parse_pr_input, PrInfo,
    PrLoadProgress,
};
use crate::diff::watcher::{setup_watcher, WatchEvent, WatchHandle};
use crate::diff::{
    load_lazy_file_diffs, load_lazy_stacked_entry_diffs, resolve_stacked_entries, spawn_stats_job,
    validate_reference, ContextConfig, DiffLayout, DiffQuery, DiffSettings, DiffSource, FileDiff,
    StatsUpdate,
};
use crate::error::LumiereError;
use crate::review::agent::{
    resolve_host, AgentHostKind, AgentLink, HeadlessPermissions, ReviewScope,
};
use crate::review::{resolve_review_target, AnnotationTarget, Workspace};
use crate::session::{ReloadOutcome, RepoSession, ReviewSource, StackedState, WorkspaceSession};
use crate::ui::coordinates::FrameHitMap;
use crate::ui::editor::AnnotationEditor;
use crate::ui::keybindings::{Action, KeyBindingSpec, KeyMap};
use crate::ui::program_status::{ProgramStatus, ProgramStatusTracker};
use crate::ui::spinner::Spinner;
use crate::ui::state::{AppState, DiffFocus};
use crate::ui::text::count_of;
use crate::ui::theme::ThemePreset;
use crate::ui::views::{
    render_diff, render_empty_state, DiffPaneGeometry, DiffRenderInput, Modal, ModalContent,
    OverlayCache, ReviewStatus,
};
use crate::vcs::{CommitReference, StackedEntry, VcsBackend};

const LARGE_FILE_NOTICE: &str = "large file: colours are approximate";
const ENABLE_MODIFY_OTHER_KEYS: &[u8] = b"\x1b[>4;1m";
const RESET_MODIFY_OTHER_KEYS: &[u8] = b"\x1b[>4;0m";

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
static MODIFY_OTHER_KEYS_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_INSTALLED: Once = Once::new();

fn open_tui_writer() -> Box<dyn Write + Send> {
    if io::stdout().is_terminal() {
        return Box::new(io::stdout());
    }
    #[cfg(unix)]
    if let Ok(f) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    {
        return Box::new(f);
    }
    Box::new(io::stdout())
}

fn reset_terminal_for_redraw<B: Backend>(terminal: &mut Terminal<B>) -> Result<(), B::Error> {
    // Ratatui 0.30's `Terminal::clear()` queries `Backend::get_cursor_position()`, which in
    // crossterm writes `ESC[6n` straight to `stdout` instead of the backend writer and times
    // out when `stdout` is redirected (e.g. under `/lumiere` in Pi). `resize()` clears the
    // fullscreen viewport through the backend writer and resets the back buffer without any
    // cursor-position round-trip.
    let area = terminal.size()?.into();
    terminal.resize(area)
}

#[cfg(unix)]
fn attach_child_stdio_to_tty(cmd: &mut std::process::Command) {
    let need_stdout = !io::stdout().is_terminal();
    let need_stderr = !io::stderr().is_terminal();
    if !need_stdout && !need_stderr {
        return;
    }
    let Ok(tty) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    else {
        return;
    };
    if need_stdout && need_stderr {
        if let Ok(stderr_tty) = tty.try_clone() {
            cmd.stderr(stderr_tty);
        }
        cmd.stdout(tty);
    } else if need_stdout {
        cmd.stdout(tty);
    } else {
        cmd.stderr(tty);
    }
}

fn should_use_modify_other_keys() -> bool {
    if !cfg!(unix) || std::env::var_os("TMUX").is_none_or(|v| v.is_empty()) {
        return false;
    }
    // crossterm 0.29 decodes CSI-u (CSI 13;2u) but drops tmux's default xterm format
    // (CSI 27;2;13~), which would also swallow Shift+Space and Shift+Backspace.
    std::process::Command::new("tmux")
        .args(["show-options", "-sv", "extended-keys-format"])
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.trim_ascii() == b"csi-u")
}

fn activate_terminal_modes<W: Write>(
    writer: &mut W,
    use_modify_other_keys: bool,
) -> io::Result<bool> {
    execute!(
        writer,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let _ = execute!(
        writer,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    // tmux activates CSI-u extended-keys reporting on modifyOtherKeys when extended-keys-format is csi-u.
    let modify_other_keys = use_modify_other_keys
        && writer
            .write_all(ENABLE_MODIFY_OTHER_KEYS)
            .and_then(|()| writer.flush())
            .is_ok();
    Ok(modify_other_keys)
}

fn restore_writer<W: Write>(writer: &mut W, reset_modify_other_keys: bool) {
    let _ = program_status::write_clear(writer);
    let _ = execute!(writer, PopKeyboardEnhancementFlags);
    if reset_modify_other_keys {
        let _ = writer
            .write_all(RESET_MODIFY_OTHER_KEYS)
            .and_then(|()| writer.flush());
    }
    let _ = execute!(
        writer,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::Show
    );
}

fn restore_terminal_best_effort() {
    let reset_modify_other_keys = MODIFY_OTHER_KEYS_ACTIVE.swap(false, Ordering::SeqCst);
    let mut writer = open_tui_writer();
    restore_writer(&mut writer, reset_modify_other_keys);
    let _ = disable_raw_mode();
}

/// Owns raw mode, alternate screen, mouse capture, bracketed paste, and keyboard enhancement
/// modes, restoring the terminal deterministically on drop or panic unwind.
pub struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Box<dyn Write + Send>>>,
}

impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        PANIC_HOOK_INSTALLED.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                    restore_terminal_best_effort();
                }
                prev(info);
            }));
        });

        let use_modify_other_keys = should_use_modify_other_keys();
        enable_raw_mode()?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        let mut tui_writer = open_tui_writer();
        let modify_other_keys =
            match activate_terminal_modes(&mut tui_writer, use_modify_other_keys) {
                Ok(enabled) => enabled,
                Err(e) => {
                    if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                        restore_writer(&mut tui_writer, false);
                        let _ = disable_raw_mode();
                    }
                    return Err(e);
                }
            };
        MODIFY_OTHER_KEYS_ACTIVE.store(modify_other_keys, Ordering::SeqCst);
        let terminal = match Terminal::new(CrosstermBackend::new(tui_writer)) {
            Ok(t) => t,
            Err(e) => {
                if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                    restore_terminal_best_effort();
                }
                return Err(e);
            }
        };
        Ok(Self { terminal })
    }

    pub fn suspend(&mut self) -> io::Result<()> {
        TERMINAL_ACTIVE.store(false, Ordering::SeqCst);
        let reset_modify_other_keys = MODIFY_OTHER_KEYS_ACTIVE.swap(false, Ordering::SeqCst);
        restore_writer(self.terminal.backend_mut(), reset_modify_other_keys);
        disable_raw_mode()
    }

    pub fn resume(&mut self) -> io::Result<()> {
        let use_modify_other_keys = should_use_modify_other_keys();
        enable_raw_mode()?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        let modify_other_keys =
            match activate_terminal_modes(self.terminal.backend_mut(), use_modify_other_keys) {
                Ok(enabled) => enabled,
                Err(e) => {
                    if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                        restore_writer(self.terminal.backend_mut(), false);
                        let _ = disable_raw_mode();
                    }
                    return Err(e);
                }
            };
        MODIFY_OTHER_KEYS_ACTIVE.store(modify_other_keys, Ordering::SeqCst);
        reset_terminal_for_redraw(&mut self.terminal)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
            let reset_modify_other_keys = MODIFY_OTHER_KEYS_ACTIVE.swap(false, Ordering::SeqCst);
            restore_writer(self.terminal.backend_mut(), reset_modify_other_keys);
            let _ = disable_raw_mode();
        }
    }
}

/// UI-specific display and input settings (decoupled from diff-engine settings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiSettings {
    pub context: ContextConfig,
    pub layout: DiffLayout,
    pub wrap: bool,
    pub scroll_lines: usize,
    pub max_inline_thread_rows: usize,
    pub max_anchor_preview_lines: usize,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            context: ContextConfig::default(),
            layout: DiffLayout::default(),
            wrap: false,
            scroll_lines: DEFAULT_SCROLL_LINES,
            max_inline_thread_rows: DEFAULT_MAX_INLINE_THREAD_ROWS,
            max_anchor_preview_lines: DEFAULT_MAX_ANCHOR_PREVIEW_LINES,
        }
    }
}

/// TUI-specific configuration derived from [`CoreConfig`] (validated theme preset,
/// parsed key bindings, and UI display settings).
pub struct TuiConfig {
    pub keymap: KeyMap,
    pub ui_settings: UiSettings,
}

impl TuiConfig {
    pub fn from_core(core: &CoreConfig, wrap_cli: bool) -> Result<Self, LumiereError> {
        if let Some(ref theme) = core.theme {
            theme
                .parse::<ThemePreset>()
                .map_err(LumiereError::InvalidConfiguration)?;
        }
        let raw_keys: BTreeMap<Action, KeyBindingSpec> = toml::Value::Table(core.raw_keys.clone())
            .try_into()
            .map_err(|error: toml::de::Error| {
                LumiereError::InvalidConfiguration(error.to_string())
            })?;
        let keymap =
            KeyMap::with_overrides(&raw_keys).map_err(LumiereError::InvalidConfiguration)?;
        let ui_settings = UiSettings {
            context: ContextConfig {
                enabled: core.diff.sticky_context,
                max_lines: core.diff.sticky_context_max_lines,
            },
            layout: core.diff_layout(None),
            wrap: wrap_cli || core.diff.wrap,
            scroll_lines: core.diff.scroll_lines,
            max_inline_thread_rows: core.annotations.max_inline_rows,
            max_anchor_preview_lines: core.annotations.max_anchor_preview_lines,
        };
        Ok(Self {
            keymap,
            ui_settings,
        })
    }
}

/// Startup options for launching the interactive diff TUI.
pub struct UiLaunchOptions {
    pub query: DiffQuery,
    pub stacked: bool,
    pub pr: Option<String>,
    pub detect_pr: bool,
    pub watch: bool,
    pub theme: Option<String>,
    pub focus: Option<String>,
    pub origin: Option<String>,
    pub show_sidebar: bool,
    pub diff_settings: DiffSettings,
    pub ui_settings: UiSettings,
    pub agent_host: Option<AgentHostKind>,
    pub agent_target: Option<String>,
    pub headless_permissions: HeadlessPermissions,
    pub headless_agy: bool,
}

impl Default for UiLaunchOptions {
    fn default() -> Self {
        Self {
            query: DiffQuery::default(),
            stacked: false,
            pr: None,
            detect_pr: false,
            watch: false,
            theme: None,
            focus: None,
            origin: None,
            show_sidebar: true,
            diff_settings: DiffSettings::default(),
            ui_settings: UiSettings::default(),
            agent_host: None,
            agent_target: None,
            headless_permissions: HeadlessPermissions::default(),
            headless_agy: false,
        }
    }
}

pub enum LoopAction {
    Continue,
    Quit,
    OpenExternalEditor,
}

pub(crate) fn editor_words(editor: &str) -> Vec<String> {
    shlex::split(editor)
        .filter(|words| !words.is_empty())
        .unwrap_or_else(|| vec![editor.to_string()])
}

pub(crate) fn inline_editor_for<'a>(
    active_modal: Option<&Modal>,
    annotation_editor: Option<&'a AnnotationEditor>,
) -> Option<&'a AnnotationEditor> {
    let thread_modal_open = active_modal.is_some_and(Modal::is_thread_view);
    (!thread_modal_open).then_some(annotation_editor).flatten()
}

pub(crate) fn agent_picker(agent: &AgentLink) -> Modal {
    Modal::agent_picker(agent.known_candidates(), agent.attached_target())
}

pub(crate) fn close_deleted_thread_modal(
    state: &AppState,
    active_modal: &mut Option<Modal>,
    annotation_editor: &mut Option<AnnotationEditor>,
) -> bool {
    let Some(Modal {
        content: ModalContent::ThreadView(view),
    }) = active_modal.as_ref()
    else {
        return false;
    };
    if state.session.thread_by_id(&view.thread_id).is_some() {
        return false;
    }
    let closed_id = view.thread_id.clone();
    let reopen_tab = view
        .return_to_tab
        .filter(|_| !state.session.threads.is_empty());
    *active_modal = reopen_tab.map(|tab| Modal::annotations(tab, None));
    if annotation_editor
        .as_ref()
        .and_then(|e| e.thread_id.as_deref())
        == Some(closed_id.as_str())
    {
        *annotation_editor = None;
    }
    true
}

pub(crate) struct App<'a> {
    pub(crate) state: AppState,
    pub(crate) keymap: KeyMap,
    pub(crate) backend: &'a dyn VcsBackend,
    pub(crate) workspace_session: Option<WorkspaceSession<'a>>,
    pub(crate) active_modal: Option<Modal>,
    pub(crate) annotation_editor: Option<AnnotationEditor>,
    pub(crate) pending_watch_event: Option<WatchEvent>,
    pub(crate) pending_events: VecDeque<Event>,
    pub(crate) send_annotations_on_exit: bool,
    pub(crate) watch_handle: Option<WatchHandle>,
    pub(crate) watch_rx: Option<Receiver<WatchEvent>>,
    pub(crate) stats_tx: Sender<StatsUpdate>,
    pub(crate) stats_rx: Receiver<StatsUpdate>,
    pub(crate) stats_generation: u64,
    pub(crate) agent: AgentLink,
    pub(crate) hit_map: FrameHitMap,
    pub(crate) overlay_cache: OverlayCache,
    pub(crate) notice: Option<(String, Instant)>,
    pub(crate) noticed_file: Option<String>,
    pub(crate) dirty: bool,
}

impl<'a> App<'a> {
    fn new(
        options: UiLaunchOptions,
        source: ReviewSource,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        backend: &'a dyn VcsBackend,
        workspace_session: Option<WorkspaceSession<'a>>,
    ) -> Self {
        let is_pr = source.is_pr();
        let review_target = resolve_review_target(source.query(), source.pr_info(), backend);
        let session = RepoSession::for_source(
            source,
            options.diff_settings,
            file_diffs,
            diff_source,
            backend,
        );

        let mut state = AppState::from_session_loaded(
            session,
            options.ui_settings,
            options.show_sidebar,
            options.focus.as_deref(),
            backend,
        );
        state.attach_review_store(review_target, backend);

        if is_pr {
            let mut spinner = Spinner::new(format!(
                "Syncing viewed status for {} files",
                state.session.file_diffs.len()
            ));
            if state.session.sync_viewed_files_from_github() && state.unviewed_only {
                state.rebuild_sidebar_visible();
            }
            let viewed_count = state.session.viewed_files.len();
            spinner.success(&format!("{viewed_count} files marked as viewed"));
        }

        state.session.watching = options.watch && !is_pr;
        let (watch_handle, watch_rx) = if state.session.watching {
            match setup_watcher(backend.watch_spec()) {
                Some((handle, rx)) => (Some(handle), Some(rx)),
                None => {
                    state.session.watching = false;
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        let (review_scope, review_path) = resolve_review_scope(workspace_session.as_ref(), backend);

        let host = resolve_host(
            options.agent_host,
            options.headless_permissions,
            options.headless_agy,
        );
        let agent = AgentLink::connect(host, review_scope, review_path, options.agent_target);

        let (stats_tx, stats_rx) = mpsc::channel();
        let mut app = Self {
            state,
            keymap: KeyMap::default(),
            backend,
            workspace_session,
            active_modal: None,
            annotation_editor: None,
            pending_watch_event: None,
            pending_events: VecDeque::new(),
            send_annotations_on_exit: false,
            watch_handle,
            watch_rx,
            stats_tx,
            stats_rx,
            stats_generation: 0,
            agent,
            hit_map: FrameHitMap::default(),
            overlay_cache: OverlayCache::default(),
            notice: None,
            noticed_file: None,
            dirty: true,
        };
        app.start_stats_job();
        app
    }

    #[must_use]
    pub fn with_keymap(mut self, keymap: KeyMap) -> Self {
        self.keymap = keymap;
        self
    }

    pub(in crate::ui) fn sync_layout(&mut self, term_size: Rect) -> bool {
        let main_width = DiffPaneGeometry::main_width_for(
            term_size.width,
            self.state.show_sidebar,
            self.state.sidebar_width,
        );
        let effective = self.state.diff_layout.resolve(main_width);
        self.state.set_active_layout(effective)
    }

    pub fn start_stats_job(&mut self) {
        self.stats_generation = self.stats_generation.wrapping_add(1);
        if self.state.session.stats_ready {
            return;
        }
        let file_filter = self
            .state
            .session
            .vcs_query()
            .and_then(|query| query.file_filter.clone());
        spawn_stats_job(
            self.stats_generation,
            &self.state.session.diff_source,
            file_filter,
            self.backend,
            self.stats_tx.clone(),
        );
    }

    pub fn draft_total(&self) -> usize {
        match &self.workspace_session {
            Some(session) => session.draft_count(&self.state.session),
            None => self.state.session.draft_count(),
        }
    }

    pub fn queued_total(&self) -> usize {
        match &self.workspace_session {
            Some(session) => session.queued_count(&self.state.session),
            None => self.state.session.queued_count(),
        }
    }

    fn program_status(&self) -> ProgramStatus {
        ProgramStatus::from_unread_count(self.state.session.unread_thread_count())
    }

    pub fn send_queued(&mut self, only: Option<(&str, &str)>) -> Result<String, String> {
        let (comments, has_earlier_comments) = match &self.workspace_session {
            Some(session) => session.queued_text_for_agent(&self.state.session, only),
            None => self.state.session.queued_text_for_agent(only),
        };
        self.agent
            .send_comments(&comments, has_earlier_comments)
            .map_err(|error| format!("{error}: still queued"))?;
        let sent = match only {
            Some(_) => self.state.session.mark_sent(only),
            None => {
                self.state.session.mark_sent(None)
                    + self
                        .workspace_session
                        .as_mut()
                        .map_or(0, WorkspaceSession::mark_parked_sent)
            }
        };
        Ok(format!("sent {} to the agent", count_of(sent, "comment")))
    }

    fn poll_agent_worker(&mut self) {
        let update = self.agent.poll();
        if update.candidates_changed || update.status_changed {
            if let Some(modal) = self.active_modal.as_mut() {
                if modal.update_agent_picker(
                    self.agent.known_candidates(),
                    self.agent.attached_target(),
                ) {
                    self.dirty = true;
                }
            }
        }
        if let Some(notice) = update.notice {
            self.set_notice(notice);
            self.dirty = true;
        }
        if let Some(error) = update.error {
            if self.active_modal.is_none() {
                self.active_modal = Some(Modal::info("Cannot attach agent", error));
            } else {
                self.set_notice(error);
            }
            self.dirty = true;
        }
        if update.status_changed {
            self.dirty = true;
        }
    }

    pub(crate) fn reload_diff(
        &mut self,
        changed_files: Option<&HashSet<String>>,
        save_stacked_before: bool,
    ) -> Result<ReloadOutcome, String> {
        let outcome =
            self.state
                .reload_from_source(self.backend, changed_files, save_stacked_before)?;
        if outcome.should_start_stats {
            self.start_stats_job();
        }
        if outcome.files_reloaded {
            if let Some(Modal {
                content: ModalContent::GlobalSearch { state, .. },
            }) = self.active_modal.as_mut()
            {
                self.state.ensure_all_loaded(self.backend);
                state.rebuild(
                    &self.state.session.file_diffs,
                    self.state.session.diff_settings.tab_width,
                );
            }
        }
        self.dirty = true;
        Ok(outcome)
    }

    fn reload_if_needed(&mut self) {
        if !self.state.session.needs_reload {
            return;
        }
        let changed_files = self.pending_watch_event.take().map(|e| e.changed_files);
        if let Err(error) = self.reload_diff(changed_files.as_ref(), true) {
            self.set_notice(format!("reload failed: {error}"));
            self.dirty = true;
        }
    }

    pub fn apply_compare_reference(
        &mut self,
        reference: Option<CommitReference>,
    ) -> Result<(), String> {
        self.backend.refresh();
        validate_reference(reference.as_ref(), self.backend)?;

        self.state.session.set_compare_reference(reference);
        self.pending_watch_event = None;
        let outcome = self.reload_diff(None, false)?;

        let notice = outcome.warning.unwrap_or_else(|| {
            match self
                .state
                .session
                .vcs_query()
                .and_then(|query| query.reference.as_ref())
            {
                Some(reference) => format!("comparing {reference}"),
                None => "comparing working tree".to_string(),
            }
        });
        self.set_notice(notice);
        Ok(())
    }

    pub fn apply_commit_selection(&mut self, commit_index: Option<usize>) -> Result<(), String> {
        self.backend.refresh();
        match commit_index {
            None => {
                if !self.state.session.is_stacked() {
                    return Ok(());
                }
                self.state.session.save_stacked_viewed_files();
                self.state.session.exit_stacked_mode();
                self.pending_watch_event = None;
                self.reload_diff(None, false)?;
                self.set_notice("all changes");
                Ok(())
            }
            Some(index) => {
                let (reference, file_filter) = self
                    .state
                    .session
                    .vcs_query()
                    .map(|query| (query.reference.clone(), query.file_filter.clone()))
                    .unwrap_or_default();
                let entries = resolve_stacked_entries(
                    reference.as_ref(),
                    file_filter.as_deref(),
                    self.backend,
                )?;
                let Some(entry) = entries.get(index).cloned() else {
                    return Err("commit is no longer in the active range".to_string());
                };
                let total = entries.len();
                self.state.session.save_stacked_viewed_files();
                self.state.session.enter_stacked_mode(entries, index);
                self.pending_watch_event = None;
                self.reload_diff(None, false)?;
                let label = match &entry {
                    StackedEntry::Commit(c) => {
                        format!("commit {}/{total} · {}", index + 1, c.short_id)
                    }
                    StackedEntry::WorkingTree => format!("working tree · {}/{total}", index + 1),
                };
                self.set_notice(label);
                Ok(())
            }
        }
    }

    fn poll_background_updates(&mut self) {
        if self
            .state
            .reload_review_if_changed(Some(self.backend), !self.state.session.is_pr())
        {
            if let Some(Modal {
                content: ModalContent::ThreadView(view),
            }) = self.active_modal.as_ref()
            {
                let open_id = view.thread_id.clone();
                self.state.session.mark_thread_read(&open_id);
            }
            self.dirty = true;
        }

        self.poll_agent_worker();

        if self
            .notice
            .as_ref()
            .is_some_and(|(_, shown_at)| shown_at.elapsed() > Duration::from_secs(6))
        {
            self.notice = None;
            self.dirty = true;
        }

        if self.active_modal.is_none() {
            if let Some(error) = self.state.session.review_store_error.take() {
                self.active_modal = Some(Modal::info(
                    "Review state is not saved",
                    format!(
                        "{error}\n\nComments and viewed marks from now on are lost when lumiere exits."
                    ),
                ));
                self.dirty = true;
            }
        }

        while let Ok(update) = self.stats_rx.try_recv() {
            if update.generation == self.stats_generation {
                self.state.session.total_added = update.added;
                self.state.session.total_removed = update.removed;
                self.state.session.stats_ready = true;
                self.dirty = true;
            }
        }

        if let Some(ref rx) = self.watch_rx {
            while let Ok(event) = rx.try_recv() {
                self.state.session.needs_reload = true;
                match &mut self.pending_watch_event {
                    Some(existing) => existing.changed_files.extend(event.changed_files),
                    None => self.pending_watch_event = Some(event),
                }
                self.dirty = true;
            }
        }

        self.reload_if_needed();

        if close_deleted_thread_modal(
            &self.state,
            &mut self.active_modal,
            &mut self.annotation_editor,
        ) {
            self.dirty = true;
        }

        if let Some(diff) = self.state.session.file_diffs.get(self.state.current_file) {
            if self.noticed_file.as_deref() != Some(diff.filename.as_str()) {
                self.noticed_file = Some(diff.filename.clone());
                if self
                    .state
                    .session
                    .file_is_too_large_to_parse(self.state.current_file)
                {
                    self.set_notice(LARGE_FILE_NOTICE);
                    self.dirty = true;
                }
            }
        }
    }

    fn draw<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> Result<(), B::Error> {
        if self.state.session.file_diffs.is_empty() {
            let repo_name = self
                .workspace_session
                .as_ref()
                .map(WorkspaceSession::active_name);
            let compare_key = (!self.state.session.is_pr())
                .then(|| self.keymap.primary_key(Action::Compare))
                .flatten();
            let diff_reference = self.state.session.diff_reference();
            terminal.draw(|frame| {
                render_empty_state(
                    frame,
                    self.state.session.watching,
                    repo_name,
                    diff_reference.as_deref(),
                    compare_key.as_deref(),
                );
                if let Some(ref mut modal) = self.active_modal {
                    modal.render(
                        frame,
                        &self.state.session.file_diffs,
                        &self.state.session.threads,
                        self.annotation_editor.as_ref(),
                    );
                }
            })?;
            self.hit_map = FrameHitMap {
                editor_rect: self.active_modal.as_ref().and_then(Modal::editor_rect),
                ..FrameHitMap::default()
            };
            return Ok(());
        }

        let term_size = Rect::from((Position::ORIGIN, terminal.size()?));
        if self.sync_layout(term_size) {
            self.sync_after_layout_change(term_size);
        }
        self.state.update_search_matches();
        self.state.get_highlighters();
        let Some((old_hl, new_hl)) = self.state.session.highlighters_ref() else {
            return Ok(());
        };

        let diff_reference = self.state.session.diff_reference();
        let commit_ref = diff_reference
            .as_deref()
            .unwrap_or(&self.state.session.current_branch);
        let repo_name = self
            .workspace_session
            .as_ref()
            .map(WorkspaceSession::active_name);

        let agent_label = self.agent.label();
        let review_status = ReviewStatus {
            agent: &agent_label,
            queued_comments: self.queued_total(),
            draft_comments: self.draft_total(),
            unread_threads: self.state.session.unread_thread_count(),
            notice: self.notice.as_ref().map(|(text, _)| text.as_str()),
        };

        let inline_editor =
            inline_editor_for(self.active_modal.as_ref(), self.annotation_editor.as_ref());

        let mut hit_map = FrameHitMap::default();
        let mut modal_editor_rect = None;

        terminal.draw(|frame| {
            hit_map = render_diff(
                frame,
                &DiffRenderInput {
                    state: &self.state,
                    repo_name,
                    commit_ref,
                    pr_info: self.state.session.pr_info(),
                    old_highlighter: old_hl,
                    new_highlighter: new_hl,
                    editor: inline_editor,
                    review: &review_status,
                },
                &mut self.overlay_cache,
            );

            if let Some(ref mut modal) = self.active_modal {
                modal.render(
                    frame,
                    &self.state.session.file_diffs,
                    &self.state.session.threads,
                    self.annotation_editor.as_ref(),
                );
                modal_editor_rect = modal.editor_rect();
            }
        })?;

        if let Some(modal_rect) = modal_editor_rect {
            hit_map.editor_rect = Some(modal_rect);
        }
        self.hit_map = hit_map;
        Ok(())
    }

    fn run_external_editor(&mut self) {
        let Some(diff) = self.state.session.file_diffs.get(self.state.current_file) else {
            return;
        };
        let filename = diff.filename.clone();
        let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vim".to_string());

        let line_arg = match self.state.diff_focus.as_ref() {
            Some(DiffFocus::Hunk(hunk_idx)) => {
                let hunk_idx = *hunk_idx;
                self.state.ensure_cache();
                self.state
                    .session
                    .hunks_ref()
                    .get(hunk_idx)
                    .and_then(|&hunk_start| self.state.session.side_by_side_ref().get(hunk_start))
                    .and_then(|dl| {
                        dl.new_line
                            .as_ref()
                            .map(|(n, _)| *n)
                            .or(dl.old_line.as_ref().map(|(n, _)| *n))
                    })
            }
            Some(DiffFocus::Thread(thread_id)) => self
                .state
                .session
                .thread_by_id(thread_id)
                .and_then(|thread| match thread.target {
                    AnnotationTarget::LineRange { start_line, .. } => Some(start_line),
                    AnnotationTarget::File => None,
                }),
            None => None,
        };

        let words = editor_words(&editor);
        let mut cmd = std::process::Command::new(&words[0]);
        cmd.args(&words[1..]);
        cmd.current_dir(self.backend.working_tree_root());
        #[cfg(unix)]
        attach_child_stdio_to_tty(&mut cmd);
        if let Some(line) = line_arg {
            cmd.arg(format!("+{line}"));
        }
        if let Err(error) = cmd.arg(filename).status() {
            self.set_notice(format!("cannot run {editor}: {error}"));
        }
    }

    fn export_queued_to_stdout(&mut self) -> io::Result<()> {
        let formatted = match &self.workspace_session {
            Some(session) => session.format_threads_for_export(&self.state.session, true),
            None => self.state.session.format_threads_for_export(true),
        };
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        handle.write_all(formatted.as_bytes())?;
        handle.write_all(b"\n")?;
        self.state.session.mark_sent(None);
        if let Some(session) = self.workspace_session.as_mut() {
            session.mark_parked_sent();
        }
        Ok(())
    }
}

fn resolve_review_scope(
    workspace_session: Option<&WorkspaceSession<'_>>,
    backend: &dyn VcsBackend,
) -> (ReviewScope, PathBuf) {
    let canonical = |path: PathBuf| path.canonicalize().unwrap_or(path);
    let launch_dir = std::env::current_dir().ok().map(canonical);
    match workspace_session {
        Some(session) => {
            let repo_roots: Vec<PathBuf> = session
                .repository_roots()
                .into_iter()
                .map(canonical)
                .collect();
            let review_path = launch_dir.clone().unwrap_or_else(|| repo_roots[0].clone());
            (
                ReviewScope::for_workspace(repo_roots, launch_dir),
                review_path,
            )
        }
        None => {
            let repo_root = canonical(backend.working_tree_root().to_path_buf());
            let home_dir = dirs::home_dir();
            let review_path = repo_root.clone();
            (
                ReviewScope::for_single_repo(repo_root, launch_dir, home_dir.as_deref()),
                review_path,
            )
        }
    }
}

fn run_loop(mut app: App<'_>) -> Result<(), LumiereError> {
    let mut guard = TerminalGuard::enter()?;
    let mut status_tracker = ProgramStatusTracker::new();

    'main: loop {
        app.poll_background_updates();

        if app.dirty {
            app.draw(&mut guard.terminal)?;
            app.dirty = false;
        }

        let _ = status_tracker.sync(guard.terminal.backend_mut(), app.program_status());

        if app.pending_events.is_empty() && event::poll(Duration::from_millis(50))? {
            app.pending_events.push_back(event::read()?);
            while event::poll(Duration::ZERO)? {
                app.pending_events.push_back(event::read()?);
            }
        }

        while let Some(ev) = app.pending_events.pop_front() {
            let size = guard.terminal.size()?;
            let rect = Rect::new(0, 0, size.width, size.height);
            match app.handle_event(ev, rect) {
                LoopAction::Continue => {}
                LoopAction::Quit => break 'main,
                LoopAction::OpenExternalEditor => {
                    guard.suspend()?;
                    status_tracker.reset();
                    app.run_external_editor();
                    guard.resume()?;
                    app.dirty = true;
                }
            }
        }
    }

    drop(guard);

    if app.send_annotations_on_exit {
        app.export_queued_to_stdout()?;
    }

    Ok(())
}

fn fetch_pr_with_spinner(
    pr_input: &str,
    origin: Option<&str>,
    origin_url: Option<&str>,
) -> Result<PrInfo, LumiereError> {
    let spinner_msg = match parse_pr_input(pr_input) {
        Some((Some(owner), Some(repo), number)) => format!("Fetching PR {owner}/{repo}#{number}"),
        Some((_, _, number)) => format!("Fetching PR #{number}"),
        None => "Fetching PR".to_string(),
    };
    let mut spinner = Spinner::new(spinner_msg);
    match fetch_pr_info(pr_input, origin, origin_url) {
        Ok(pr_info) => {
            spinner.success("Fetched PR metadata");
            Ok(pr_info)
        }
        Err(e) => {
            spinner.clear();
            Err(LumiereError::CommandError(e))
        }
    }
}

fn load_pr_diffs_with_spinner(pr_info: &PrInfo) -> Result<Vec<FileDiff>, LumiereError> {
    let mut spinner = Spinner::new(format!(
        "Fetching file list for {}/{}#{}",
        pr_info.repo_owner, pr_info.repo_name, pr_info.number
    ));
    let result = load_pr_file_diffs(pr_info, |progress| match progress {
        PrLoadProgress::FetchingFileList => {}
        PrLoadProgress::FetchingFiles {
            done,
            total,
            current,
        } => {
            let text = match current {
                Some(file) if !file.is_empty() => {
                    format!("Fetching files [{done}/{total}] · {file}")
                }
                _ => format!("Fetching files [{done}/{total}]"),
            };
            spinner.update_text(text);
        }
    });
    match result {
        Ok(diffs) => {
            if diffs.is_empty() {
                spinner.success("PR has no changed files");
            } else {
                spinner.success(&format!("Fetched {} files", diffs.len()));
            }
            Ok(diffs)
        }
        Err(e) => {
            spinner.clear();
            Err(LumiereError::CommandError(e))
        }
    }
}

pub fn run_workspace_diff_ui(
    options: UiLaunchOptions,
    keymap: KeyMap,
    workspace: &Workspace,
) -> Result<(), LumiereError> {
    if options.pr.is_some() || options.detect_pr || options.stacked {
        return Err(LumiereError::CommandError(
            "--pr, --detect-pr and --stacked need a single repository; this folder holds several"
                .to_string(),
        ));
    }

    let initial_repository = workspace
        .initial_repository(&options.query)
        .map_err(LumiereError::CommandError)?;
    let backend = workspace
        .backend(initial_repository)
        .map_err(LumiereError::CommandError)?;
    theme::init(options.theme.as_deref());
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
    let session = WorkspaceSession::new(workspace, initial_repository, options.query.clone());
    let source = ReviewSource::vcs(options.query.clone(), None);
    let app = App::new(
        options,
        source,
        file_diffs,
        diff_source,
        backend,
        Some(session),
    )
    .with_keymap(keymap);
    run_loop(app)
}

pub fn run_diff_ui(
    mut options: UiLaunchOptions,
    keymap: KeyMap,
    backend: &dyn VcsBackend,
) -> Result<(), LumiereError> {
    if options.detect_pr && options.pr.is_none() {
        let mut spinner = Spinner::new("Detecting PR for current branch");
        match detect_current_branch_pr() {
            Ok(number) => {
                spinner.success(&format!("Detected PR #{number}"));
                options.pr = Some(number);
            }
            Err(e) => {
                spinner.clear();
                return Err(LumiereError::CommandError(e));
            }
        }
    }

    let pr_input = options.pr.clone().or_else(|| {
        if let Some(CommitReference::Single(ref input)) = options.query.reference {
            if is_pr_url(input) {
                return Some(input.clone());
            }
        }
        None
    });

    if let Some(pr_input) = pr_input {
        let origin_url = backend.origin_remote_url();
        let pr_info =
            fetch_pr_with_spinner(&pr_input, options.origin.as_deref(), origin_url.as_deref())?;
        theme::init(options.theme.as_deref());
        let file_diffs = load_pr_diffs_with_spinner(&pr_info)?;
        let app = App::new(
            options,
            ReviewSource::GitHubPr(pr_info),
            file_diffs,
            DiffSource::Eager,
            backend,
            None,
        )
        .with_keymap(keymap);
        return run_loop(app);
    }

    if let Some(CommitReference::MergeBaseToWorkingTree { .. }) = options.query.reference {
        validate_reference(options.query.reference.as_ref(), backend)
            .map_err(LumiereError::CommandError)?;
    }

    if options.stacked {
        let Some(ref reference) = options.query.reference else {
            return Err(LumiereError::CommandError(
                "--stacked requires a range (e.g., main..feature or origin/main...-)".to_string(),
            ));
        };
        if matches!(reference, CommitReference::Single(_)) {
            return Err(LumiereError::CommandError(
                "--stacked requires a range (e.g., main..feature or origin/main...-)".to_string(),
            ));
        }

        let entries = resolve_stacked_entries(
            Some(reference),
            options.query.file_filter.as_deref(),
            backend,
        )
        .map_err(LumiereError::CommandError)?;
        if entries.is_empty() {
            return Err(LumiereError::CommandError(format!(
                "No commits found in range {reference}"
            )));
        }

        theme::init(options.theme.as_deref());
        let (file_diffs, diff_source) = load_lazy_stacked_entry_diffs(
            &entries[0],
            options.query.file_filter.as_deref(),
            backend,
        );
        let source = ReviewSource::vcs(options.query.clone(), StackedState::new(entries, 0));
        let app =
            App::new(options, source, file_diffs, diff_source, backend, None).with_keymap(keymap);
        return run_loop(app);
    }

    theme::init(options.theme.as_deref());
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
    let source = ReviewSource::vcs(options.query.clone(), None);
    let app = App::new(options, source, file_diffs, diff_source, backend, None).with_keymap(keymap);
    run_loop(app)
}

#[cfg(test)]
mod tests;
