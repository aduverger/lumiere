mod coordinates;
mod editor;
mod input;
pub(crate) mod keybindings;
mod line_select;
mod markdown;
mod mouse;
mod program_status;
mod projection;
mod spinner;
pub(crate) mod state;
mod text;
pub(crate) mod theme;
pub(crate) mod views;

pub use self::projection::ProjectionLaunchConfig;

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
    execute, queue,
    terminal::{
        disable_raw_mode, enable_raw_mode, BeginSynchronizedUpdate, EndSynchronizedUpdate,
        EnterAlternateScreen, LeaveAlternateScreen,
    },
};
use ratatui::prelude::*;

use crate::config::{
    CoreConfig, DEFAULT_MAX_ANCHOR_PREVIEW_LINES, DEFAULT_MAX_INLINE_THREAD_ROWS,
    DEFAULT_SCROLL_LINES,
};
use crate::diff::github::{
    detect_current_branch_pr, ensure_pr_commits_local, fetch_pr_info, is_pr_url, parse_pr_input,
    PrInfo,
};
use crate::diff::watcher::{setup_watcher, WatchEvent, WatchHandle};
use crate::diff::{
    load_lazy_file_diffs, load_lazy_stacked_entry_diffs, resolve_stacked_entries, spawn_stats_job,
    validate_reference, ChangeType, ContextConfig, DiffLayout, DiffQuery, DiffScope, DiffSettings,
    DiffSource, FileDiff, StatsUpdate,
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
use crate::ui::projection::{
    render_impact_frame, ActiveView, FocusedSymbolAnchor, ImpactPaneMode, ProjectionSession,
};
use crate::ui::spinner::Spinner;
use crate::ui::state::{AppState, DiffFocus};
use crate::ui::text::count_of;
use crate::ui::theme::ThemePreset;
use crate::ui::views::{
    render_diff, render_empty_state, DiffPaneGeometry, DiffRenderInput, Modal, ModalContent,
    OverlayCache, PickerKind, ReviewStatus,
};
use crate::vcs::{CommitReference, StackedEntry, VcsBackend};

const LARGE_FILE_NOTICE: &str = "large file: colours are approximate";

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);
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

fn activate_terminal_modes<W: Write>(writer: &mut W) -> io::Result<()> {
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
    Ok(())
}

fn restore_writer<W: Write>(writer: &mut W) {
    let _ = execute!(writer, EndSynchronizedUpdate);
    let _ = program_status::write_clear(writer);
    let _ = execute!(writer, PopKeyboardEnhancementFlags);
    let _ = execute!(
        writer,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::Show
    );
}

fn draw_synchronized<W, F>(
    terminal: &mut Terminal<CrosstermBackend<W>>,
    draw_fn: F,
) -> io::Result<()>
where
    W: Write,
    F: FnOnce(&mut Terminal<CrosstermBackend<W>>) -> io::Result<()>,
{
    queue!(terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let draw_result = draw_fn(terminal);
    let end_result = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    draw_result.and(end_result)
}

fn restore_terminal_best_effort() {
    let mut writer = open_tui_writer();
    restore_writer(&mut writer);
    let _ = disable_raw_mode();
}

/// Owns raw mode, alternate screen, mouse capture, bracketed paste, and kitty keyboard
/// enhancement flags, restoring the terminal deterministically on drop or panic unwind.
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

        enable_raw_mode()?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        let mut tui_writer = open_tui_writer();
        if let Err(e) = activate_terminal_modes(&mut tui_writer) {
            if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                restore_writer(&mut tui_writer);
                let _ = disable_raw_mode();
            }
            return Err(e);
        }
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
        restore_writer(self.terminal.backend_mut());
        disable_raw_mode()
    }

    pub fn resume(&mut self) -> io::Result<()> {
        enable_raw_mode()?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        if let Err(e) = activate_terminal_modes(self.terminal.backend_mut()) {
            if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                restore_writer(self.terminal.backend_mut());
                let _ = disable_raw_mode();
            }
            return Err(e);
        }
        reset_terminal_for_redraw(&mut self.terminal)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
            restore_writer(self.terminal.backend_mut());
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
    pub projections: ProjectionLaunchConfig,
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
            projections: ProjectionLaunchConfig::default(),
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
    pub(crate) projections: Option<ProjectionSession>,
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
        let review_target = resolve_review_target(Some(source.query()), source.pr_info(), backend);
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

        if is_pr && !state.session.is_stacked() {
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

        let projections = init_projections(options.projections, &mut state, backend);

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
            projections,
            notice: None,
            noticed_file: None,
            dirty: true,
        };
        app.start_stats_job();
        app
    }

    pub(in crate::ui) fn projections_enabled(&self) -> bool {
        self.projections.is_some()
    }

    pub(in crate::ui) fn is_impact_active(&self) -> bool {
        self.projections
            .as_ref()
            .is_some_and(ProjectionSession::is_impact_active)
    }

    pub(in crate::ui) fn is_impact_visual(&self) -> bool {
        let current_filename = self
            .state
            .session
            .file_diffs
            .get(self.state.current_file)
            .map(|f| f.filename.as_str());
        self.projections
            .as_ref()
            .is_some_and(|p| p.is_impact_visual_for_file(current_filename))
    }

    pub(in crate::ui) fn sync_impact_hunk_filter(&mut self) {
        let active_target = self
            .projections
            .as_ref()
            .filter(|proj| proj.is_impact_code_diff())
            .and_then(|proj| {
                let slice = proj.active_slice()?;
                let key = proj.navigator.active_slice.clone()?;
                let file_idx = self
                    .state
                    .session
                    .file_diffs
                    .iter()
                    .position(|f| f.filename == slice.path)?;
                Some((key, file_idx, slice.hunk_spans.clone()))
            });

        match active_target {
            Some((slice_key, file_idx, spans)) => {
                let slice_changed = self
                    .projections
                    .as_ref()
                    .is_none_or(|p| p.applied_diff_slice.as_ref() != Some(&slice_key));
                if let Some(ref mut proj) = self.projections {
                    proj.applied_diff_slice = Some(slice_key);
                }
                let file_changed = self.state.current_file != file_idx;
                if file_changed {
                    self.state.select_file_loaded(file_idx, self.backend);
                }
                let filter_changed = self
                    .state
                    .session
                    .set_diff_scope(Some((file_idx, DiffScope::Filtered(spans))));
                if file_changed || slice_changed {
                    self.state.scroll = 0;
                    self.state.h_scroll = 0;
                    self.state.clear_selection();
                    self.state.ensure_cache();
                    let hunks_len = self.state.active_hunks().len();
                    self.state.diff_focus = (hunks_len > 0).then_some(DiffFocus::Hunk(0));
                } else if filter_changed {
                    // Same slice re-applied after a `--watch` reload: preserve scroll & focus.
                    self.state.ensure_cache();
                    let max_scroll = self
                        .state
                        .active_rows()
                        .len()
                        .saturating_sub(1)
                        .min(usize::from(u16::MAX)) as u16;
                    self.state.scroll = self.state.scroll.min(max_scroll);
                    let hunks_len = self.state.active_hunks().len();
                    if let Some(DiffFocus::Hunk(idx)) = self.state.diff_focus {
                        self.state.diff_focus =
                            (hunks_len > 0).then(|| DiffFocus::Hunk(idx.min(hunks_len - 1)));
                    }
                }
            }
            None => {
                if let Some(ref mut proj) = self.projections {
                    proj.applied_diff_slice = None;
                }
                if self.state.session.set_diff_scope(None) {
                    self.state.clear_selection();
                    self.state.ensure_cache();
                    let hunks_len = self.state.active_hunks().len();
                    self.state.diff_focus = (hunks_len > 0).then_some(DiffFocus::Hunk(0));
                }
            }
        }
    }

    fn focused_diff_hunk_location(&mut self) -> Option<(String, crate::diff::DiffSide, usize)> {
        use crate::diff::DiffSide;
        let filename = self
            .state
            .session
            .file_diffs
            .get(self.state.current_file)?
            .filename
            .clone();
        self.state.ensure_cache();
        let hunk_idx = match self.state.diff_focus {
            Some(DiffFocus::Hunk(idx)) => idx,
            _ => 0,
        };
        let row_idx = *self.state.active_hunks().get(hunk_idx)?;
        let rows = self.state.active_rows();
        let row = rows.get(row_idx)?;
        let (side, line) = row
            .line_number(DiffSide::New)
            .map(|n| (DiffSide::New, n))
            .or_else(|| row.line_number(DiffSide::Old).map(|o| (DiffSide::Old, o)))?;
        Some((filename, side, line))
    }

    fn focus_hunk_for_anchor(&mut self, anchor: &FocusedSymbolAnchor) {
        use crate::diff::DiffSide;
        self.state.ensure_cache();
        let hunks = self.state.active_hunks();
        if hunks.is_empty() {
            return;
        }
        let rows = self.state.active_rows();
        let mut span_match = None;
        let mut nearest = (0usize, usize::MAX);

        for (hunk_idx, &start_row) in hunks.iter().enumerate() {
            let end_row = hunks.get(hunk_idx + 1).copied().unwrap_or(rows.len());
            if let Some(line) = rows.get(start_row).and_then(|r| {
                r.line_number(DiffSide::New)
                    .or_else(|| r.line_number(DiffSide::Old))
            }) {
                let dist = line.abs_diff(anchor.start_line);
                if dist < nearest.1 {
                    nearest = (hunk_idx, dist);
                }
            }
            if span_match.is_none()
                && hunk_overlaps_spans(rows, start_row..end_row, &anchor.hunk_spans)
            {
                span_match = Some(hunk_idx);
            }
        }

        let target_hunk = span_match.unwrap_or(nearest.0);
        let target_row = hunks[target_hunk];
        self.state.diff_focus = Some(DiffFocus::Hunk(target_hunk));
        self.state.scroll = target_row.saturating_sub(2).min(u16::MAX as usize) as u16;
    }

    fn focus_file_for_anchor(&mut self, anchor: &FocusedSymbolAnchor) {
        let Some(file_idx) = self
            .state
            .session
            .file_diffs
            .iter()
            .position(|f| f.filename == anchor.path)
        else {
            return;
        };
        if self.state.current_file != file_idx {
            self.state.select_file_loaded(file_idx, self.backend);
        }
        self.focus_hunk_for_anchor(anchor);
    }

    pub(in crate::ui) fn set_active_view(&mut self, view: ActiveView) {
        let Some(prev_view) = self.projections.as_ref().map(|p| p.active_view) else {
            return;
        };
        if prev_view == view {
            return;
        }
        let from_visual_anchor = (prev_view == ActiveView::Impact && self.is_impact_visual())
            .then(|| {
                self.projections
                    .as_ref()
                    .and_then(ProjectionSession::focused_symbol_anchor)
            })
            .flatten();
        let from_diff_loc = if from_visual_anchor.is_none() {
            self.focused_diff_hunk_location()
        } else {
            None
        };

        if let Some(ref mut proj) = self.projections {
            proj.active_view = view;
            self.state.clear_selection();
            if view == ActiveView::Impact
                && (!proj.has_requested_impact() || proj.has_pending_watch_refresh())
                && !self.state.session.file_diffs.is_empty()
            {
                proj.start_or_refresh_impact(&mut self.state, self.backend);
            }
        }
        self.sync_impact_hunk_filter();

        if view == ActiveView::CodeDiff {
            if let Some(anchor) = from_visual_anchor {
                self.focus_file_for_anchor(&anchor);
            } else if let Some((path, side, line)) = from_diff_loc {
                self.focus_hunk_for_anchor(&FocusedSymbolAnchor {
                    path,
                    start_line: line,
                    hunk_spans: vec![(side, line..=line)],
                });
            }
        } else if let Some((path, side, line)) = from_diff_loc {
            if let Some(ref mut proj) = self.projections {
                proj.focus_card_for_line(&path, side, line);
            }
        }
        self.dirty = true;
    }

    pub(in crate::ui) fn toggle_impact_diff_mode(&mut self) {
        let Some(next_mode) = self
            .projections
            .as_ref()
            .filter(|p| p.is_impact_active() && p.active_slice().is_some())
            .map(|p| match p.pane_mode {
                ImpactPaneMode::Visual => ImpactPaneMode::CodeDiff,
                ImpactPaneMode::CodeDiff => ImpactPaneMode::Visual,
            })
        else {
            return;
        };
        let from_visual_anchor = (next_mode == ImpactPaneMode::CodeDiff)
            .then(|| {
                self.projections
                    .as_ref()
                    .and_then(ProjectionSession::focused_symbol_anchor)
            })
            .flatten();
        let from_diff_loc = (next_mode == ImpactPaneMode::Visual)
            .then(|| self.focused_diff_hunk_location())
            .flatten();

        if let Some(ref mut proj) = self.projections {
            proj.pane_mode = next_mode;
        }
        self.state.clear_selection();
        self.sync_impact_hunk_filter();

        if let Some(anchor) = from_visual_anchor {
            let current_filename = self
                .state
                .session
                .file_diffs
                .get(self.state.current_file)
                .map(|f| f.filename.as_str());
            if current_filename == Some(anchor.path.as_str()) {
                self.focus_hunk_for_anchor(&anchor);
            }
        } else if let Some((path, side, line)) = from_diff_loc {
            if let Some(ref mut proj) = self.projections {
                proj.focus_card_for_line(&path, side, line);
            }
        }
        self.dirty = true;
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
        let file_filter = self.state.session.vcs_query().file_filter.clone();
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

    fn refresh_projections_after_reload(&mut self, from_watch: bool) {
        if let Some(ref mut proj) = self.projections {
            if self.state.session.file_diffs.is_empty() {
                proj.clear_for_empty_diff();
            } else if proj.is_impact_active() || proj.has_requested_impact() {
                if from_watch {
                    proj.schedule_watch_refresh(Instant::now());
                } else {
                    proj.start_or_refresh_impact(&mut self.state, self.backend);
                }
            }
        }
        self.sync_projection_picker_modal();
        self.sync_impact_hunk_filter();
    }

    fn sync_projection_picker_modal(&mut self) {
        let Some(ref proj) = self.projections else {
            return;
        };
        if let Some(Modal {
            content:
                ModalContent::Select {
                    kind: PickerKind::Projection,
                    items,
                    ..
                },
        }) = self.active_modal.as_mut()
        {
            *items = proj.view_picker_items();
        }
    }

    pub(in crate::ui) fn reload_diff_for_new_source(&mut self) -> ReloadOutcome {
        let outcome = self.reload_diff_internal(None, false, false);
        if let Some(ref mut proj) = self.projections {
            proj.reset_for_new_source(&mut self.state, self.backend);
        }
        self.sync_projection_picker_modal();
        self.sync_impact_hunk_filter();
        outcome
    }

    pub(crate) fn reload_diff(
        &mut self,
        changed_files: Option<&HashSet<String>>,
        save_stacked_before: bool,
    ) -> ReloadOutcome {
        self.reload_diff_internal(changed_files, save_stacked_before, true)
    }

    fn reload_diff_internal(
        &mut self,
        changed_files: Option<&HashSet<String>>,
        save_stacked_before: bool,
        refresh_projections: bool,
    ) -> ReloadOutcome {
        let outcome =
            self.state
                .reload_from_source(self.backend, changed_files, save_stacked_before);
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
            if refresh_projections {
                self.refresh_projections_after_reload(changed_files.is_some());
            }
        }
        self.dirty = true;
        outcome
    }

    fn sync_pr_viewed_if_unstacked(&mut self) {
        if !self.state.session.is_stacked()
            && self.state.session.sync_viewed_files_from_github()
            && self.state.unviewed_only
        {
            self.state.rebuild_sidebar_visible();
        }
    }

    fn reload_if_needed(&mut self) {
        if !self.state.session.needs_reload {
            return;
        }
        let changed_files = self.pending_watch_event.take().map(|e| e.changed_files);
        match self.state.session.refresh_pr(self.backend) {
            Ok(refreshed_pr) => {
                self.reload_diff(changed_files.as_ref(), true);
                if refreshed_pr {
                    self.sync_pr_viewed_if_unstacked();
                }
            }
            Err(error) => {
                self.state.session.needs_reload = false;
                self.set_notice(format!("reload failed: {error}"));
                self.dirty = true;
            }
        }
    }

    pub fn apply_compare_reference(
        &mut self,
        reference: Option<CommitReference>,
    ) -> Result<(), String> {
        if self.state.session.is_pr() && reference == self.state.session.vcs_query().reference {
            if self.state.session.is_stacked() {
                return self.apply_commit_selection(None);
            }
            return Ok(());
        }
        self.backend.refresh();
        validate_reference(reference.as_ref(), self.backend)?;

        self.state.session.set_compare_reference(reference);
        self.pending_watch_event = None;
        let outcome = self.reload_diff_for_new_source();

        let notice = outcome.warning.unwrap_or_else(|| {
            match self.state.session.vcs_query().reference.as_ref() {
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
                self.reload_diff_for_new_source();
                if self.state.session.is_pr() {
                    self.sync_pr_viewed_if_unstacked();
                }
                self.set_notice("all changes");
                Ok(())
            }
            Some(index) => {
                let query = self.state.session.vcs_query();
                let reference = query.reference.clone();
                let file_filter = query.file_filter.clone();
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
                self.reload_diff_for_new_source();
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

        let mut refresh_error_notice = None;
        let mut watch_flushed = false;
        let mut worker_updated = false;
        if let Some(ref mut proj) = self.projections {
            if proj.flush_due_watch_refresh(Instant::now(), &mut self.state, self.backend) {
                watch_flushed = true;
            }
            if proj.poll_worker() {
                if let Some(err) = proj.error.as_deref().filter(|_| proj.model.is_some()) {
                    let first_line = err.lines().next().unwrap_or(err);
                    refresh_error_notice = Some(format!("impact refresh failed: {first_line}"));
                }
                worker_updated = true;
            }
        }
        if watch_flushed || worker_updated {
            self.sync_projection_picker_modal();
            self.dirty = true;
        }
        if worker_updated {
            self.sync_impact_hunk_filter();
        }
        if let Some(notice) = refresh_error_notice {
            self.set_notice(notice);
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

    fn clear_direct_kitty_if_needed(&mut self, suppress_graphics: bool) {
        if self.state.session.file_diffs.is_empty() || !self.is_impact_visual() || suppress_graphics
        {
            if let Some(ref mut proj) = self.projections {
                proj.clear_direct_kitty_if_visible();
            }
        }
    }

    fn draw<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> Result<(), B::Error> {
        let suppress_graphics = self.active_modal.is_some();
        self.clear_direct_kitty_if_needed(suppress_graphics);

        if self.state.session.file_diffs.is_empty() {
            let repo_name = self
                .workspace_session
                .as_ref()
                .map(WorkspaceSession::active_name);
            let compare_key = self.keymap.primary_key(Action::Compare);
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

        let pr_label = self.state.session.pr_info().map(PrInfo::footer_label);
        let diff_reference = if pr_label.is_none() {
            self.state.session.diff_reference()
        } else {
            None
        };
        let commit_ref = pr_label
            .as_deref()
            .or(diff_reference.as_deref())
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
            let render_input = DiffRenderInput {
                state: &self.state,
                repo_name,
                commit_ref,
                old_highlighter: old_hl,
                new_highlighter: new_hl,
                editor: inline_editor,
                review: &review_status,
            };
            hit_map = render_main_view(
                frame,
                self.projections.as_mut(),
                &render_input,
                &mut self.overlay_cache,
                suppress_graphics,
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

    pub(in crate::ui) fn active_external_filename(&self) -> Option<&str> {
        if self.is_impact_visual() {
            return self
                .projections
                .as_ref()
                .and_then(|p| p.active_slice().map(|s| s.path.as_str()));
        }
        self.state
            .session
            .file_diffs
            .get(self.state.current_file)
            .map(|d| d.filename.as_str())
    }

    pub(in crate::ui) fn active_external_target(&mut self) -> Option<(String, Option<usize>)> {
        if self.is_impact_visual() {
            return self
                .projections
                .as_ref()
                .and_then(ProjectionSession::active_slice_target);
        }
        let filename = self
            .state
            .session
            .file_diffs
            .get(self.state.current_file)?
            .filename
            .clone();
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
        Some((filename, line_arg))
    }

    fn run_external_editor(&mut self) {
        let Some((filename, line_arg)) = self.active_external_target() else {
            return;
        };
        let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vim".to_string());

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

fn hunk_overlaps_spans(
    rows: crate::diff::DiffRows<'_>,
    row_range: std::ops::Range<usize>,
    spans: &[crate::diff::HunkLineSpan],
) -> bool {
    if spans.is_empty() {
        return false;
    }
    for row_idx in row_range {
        let Some(row) = rows.get(row_idx) else {
            break;
        };
        if row.change_type() == ChangeType::Equal {
            continue;
        }
        if spans
            .iter()
            .any(|(side, range)| row.line_number(*side).is_some_and(|n| range.contains(&n)))
        {
            return true;
        }
    }
    false
}

fn init_projections(
    config: ProjectionLaunchConfig,
    state: &mut AppState,
    backend: &dyn VcsBackend,
) -> Option<ProjectionSession> {
    if !config.enabled {
        return None;
    }
    let mut proj = ProjectionSession::new(config);
    if !state.session.file_diffs.is_empty() {
        proj.start_or_refresh_impact(state, backend);
    }
    Some(proj)
}

fn render_main_view(
    frame: &mut Frame,
    projections: Option<&mut ProjectionSession>,
    render_input: &DiffRenderInput<'_>,
    overlay_cache: &mut OverlayCache,
    suppress_graphics: bool,
) -> FrameHitMap {
    match projections {
        Some(proj) if proj.is_impact_active() => {
            render_impact_frame(frame, proj, render_input, overlay_cache, suppress_graphics)
        }
        _ => render_diff(frame, render_input, overlay_cache),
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
    if let Some(ref mut proj) = app.projections {
        proj.probe_graphics_once();
    }
    let mut status_tracker = ProgramStatusTracker::new();

    'main: loop {
        app.poll_background_updates();

        if app.dirty {
            draw_synchronized(&mut guard.terminal, |terminal| app.draw(terminal))?;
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
                    if let Some(ref mut proj) = app.projections {
                        proj.clear_direct_kitty_if_visible();
                    }
                    guard.suspend()?;
                    status_tracker.reset();
                    app.run_external_editor();
                    guard.resume()?;
                    app.dirty = true;
                }
            }
        }
    }

    if let Some(ref mut proj) = app.projections {
        proj.clear_direct_kitty_if_visible();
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

fn ensure_pr_commits_with_spinner(
    pr_info: &PrInfo,
    backend: &dyn VcsBackend,
) -> Result<(), LumiereError> {
    let mut spinner = Spinner::new(format!(
        "Fetching commits for {}/{}#{}",
        pr_info.repo_owner, pr_info.repo_name, pr_info.number
    ));
    match ensure_pr_commits_local(pr_info, backend) {
        Ok(()) => {
            spinner.success("PR commits ready");
            Ok(())
        }
        Err(e) => {
            spinner.clear();
            Err(LumiereError::CommandError(e))
        }
    }
}

fn extract_pr_input(options: &UiLaunchOptions) -> Option<String> {
    options.pr.clone().or_else(|| {
        if let Some(CommitReference::Single(ref input)) = options.query.reference {
            if is_pr_url(input) {
                return Some(input.clone());
            }
        }
        None
    })
}

pub fn run_workspace_diff_ui(
    mut options: UiLaunchOptions,
    keymap: KeyMap,
    workspace: &Workspace,
) -> Result<(), LumiereError> {
    if options.detect_pr {
        return Err(LumiereError::CommandError(
            "--detect-pr needs a single repository; this folder holds several".to_string(),
        ));
    }
    if let Some(pr_input) = extract_pr_input(&options) {
        let (index, origin_override) = workspace
            .resolve_pr_repository(&pr_input, options.origin.as_deref())
            .map_err(LumiereError::CommandError)?;
        let backend = workspace
            .backend(index)
            .map_err(LumiereError::CommandError)?;
        options.origin = origin_override;
        return run_diff_ui(options, keymap, backend);
    }
    if options.stacked {
        return Err(LumiereError::CommandError(
            "--stacked needs a single repository; this folder holds several".to_string(),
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

    let pr_input = extract_pr_input(&options);
    let pr_info = if let Some(pr_input) = pr_input {
        let origin_url = backend.origin_remote_url();
        let pr_info =
            fetch_pr_with_spinner(&pr_input, options.origin.as_deref(), origin_url.as_deref())?;
        ensure_pr_commits_with_spinner(&pr_info, backend)?;
        options.query.reference = Some(pr_info.commit_reference());
        Some(pr_info)
    } else {
        None
    };

    if let Some(CommitReference::MergeBaseToWorkingTree { .. }) = options.query.reference {
        validate_reference(options.query.reference.as_ref(), backend)
            .map_err(LumiereError::CommandError)?;
    }

    let (file_diffs, diff_source, stacked) = if options.stacked {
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

        let (file_diffs, diff_source) = load_lazy_stacked_entry_diffs(
            &entries[0],
            options.query.file_filter.as_deref(),
            backend,
        );
        (file_diffs, diff_source, StackedState::new(entries, 0))
    } else {
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
        (file_diffs, diff_source, None)
    };

    theme::init(options.theme.as_deref());
    let source = ReviewSource {
        query: options.query.clone(),
        stacked,
        pr: pr_info,
    };
    let app = App::new(options, source, file_diffs, diff_source, backend, None).with_keymap(keymap);
    run_loop(app)
}

#[cfg(test)]
mod tests;
