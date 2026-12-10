pub mod coordinates;
pub mod editor;
pub mod input;
pub mod keybindings;
mod line_select;
pub mod markdown;
mod mouse;
mod program_status;
pub mod spinner;
pub mod state;
pub mod text;
pub mod theme;
pub mod views;
pub mod workspace;

use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Once;
use std::time::{Duration, Instant};

use crossterm::{
    cursor,
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;

use crate::diff::github::{
    detect_current_branch_pr, fetch_pr_info, fetch_viewed_files, is_pr_url, load_pr_file_diffs,
    parse_pr_input, PrInfo, PrLoadProgress,
};
use crate::diff::watcher::{setup_watcher, WatchEvent, WatchHandle};
use crate::diff::{
    load_lazy_file_diffs, load_lazy_file_diffs_with_warning, load_lazy_stacked_entry_diffs,
    resolve_stacked_entries, spawn_stats_job, validate_reference, DiffQuery, DiffSource,
    DiffViewSettings, FileDiff, StatsUpdate,
};
use crate::error::LumiereError;
use crate::review::agent::{resolve_host, AgentHostKind, AgentLink, AgentTarget, ReviewScope};
use crate::review::{resolve_review_target, AnnotationTarget, Workspace};
use crate::ui::coordinates::FrameHitMap;
use crate::ui::editor::AnnotationEditor;
use crate::ui::keybindings::{Action, KeyMap};
use crate::ui::program_status::{ProgramStatus, ProgramStatusTracker};
use crate::ui::spinner::Spinner;
use crate::ui::state::{AppState, DiffFocus};
use crate::ui::text::count_of;
use crate::ui::views::{
    render_diff, render_empty_state, DiffRenderInput, Modal, ModalContent, OverlayCache,
    PickerKind, ReviewStatus,
};
use crate::ui::workspace::WorkspaceSession;
use crate::vcs::{CommitReference, StackedEntry, VcsBackend};

const LARGE_FILE_NOTICE: &str = "large file: colours are approximate";

enum HighlightedAgent {
    Auto,
    Target(String),
}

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

fn restore_writer<W: Write>(writer: &mut W) {
    let _ = program_status::write_clear(writer);
    let _ = execute!(writer, PopKeyboardEnhancementFlags);
    let _ = execute!(
        writer,
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::Show
    );
}

fn restore_terminal_best_effort() {
    let mut writer = open_tui_writer();
    restore_writer(&mut writer);
    let _ = disable_raw_mode();
}

/// Owns raw mode, alternate screen, mouse capture, and kitty keyboard enhancement flags,
/// restoring the terminal deterministically on drop or panic unwind.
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
        if let Err(e) = execute!(tui_writer, EnterAlternateScreen, EnableMouseCapture) {
            if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                restore_writer(&mut tui_writer);
                let _ = disable_raw_mode();
            }
            return Err(e);
        }
        let _ = execute!(
            tui_writer,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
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
        if let Err(e) = execute!(
            self.terminal.backend_mut(),
            EnterAlternateScreen,
            EnableMouseCapture
        ) {
            if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
                restore_writer(self.terminal.backend_mut());
                let _ = disable_raw_mode();
            }
            return Err(e);
        }
        let _ = execute!(
            self.terminal.backend_mut(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        );
        self.terminal.clear()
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

/// Startup options for launching the interactive diff TUI.
pub struct UiLaunchOptions {
    pub query: DiffQuery,
    pub pr: Option<String>,
    pub detect_pr: bool,
    pub watch: bool,
    pub theme: Option<String>,
    pub focus: Option<String>,
    pub origin: Option<String>,
    pub show_sidebar: bool,
    pub settings: DiffViewSettings,
    pub agent_host: Option<AgentHostKind>,
    pub agent_target: Option<String>,
}

impl Default for UiLaunchOptions {
    fn default() -> Self {
        Self {
            query: DiffQuery::default(),
            pr: None,
            detect_pr: false,
            watch: false,
            theme: None,
            focus: None,
            origin: None,
            show_sidebar: true,
            settings: DiffViewSettings::default(),
            agent_host: None,
            agent_target: None,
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
    agent_picker_with_selection(agent, None)
}

fn agent_picker_with_selection(agent: &AgentLink, highlighted: Option<&HighlightedAgent>) -> Modal {
    let targets = agent.known_candidates();
    let attached_selected = || {
        targets
            .iter()
            .position(|target| Some(target.id.as_str()) == agent.attached_id())
            .map_or(0, |index| index + 1)
    };
    let selected = match highlighted {
        Some(HighlightedAgent::Auto) => 0,
        Some(HighlightedAgent::Target(id)) => targets
            .iter()
            .position(|target| target.id == *id)
            .map_or_else(attached_selected, |index| index + 1),
        None => attached_selected(),
    };
    let mut items = vec!["none".to_string()];
    items.extend(targets.iter().map(AgentTarget::picker_label));
    Modal::select(PickerKind::Agent, "Agents", items, selected)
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
    if state.thread_by_id(&view.thread_id).is_some() {
        return false;
    }
    let closed_id = view.thread_id.clone();
    let reopen_tab = view.return_to_tab.filter(|_| !state.threads.is_empty());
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

pub struct App<'a> {
    pub state: AppState,
    pub options: UiLaunchOptions,
    pub keymap: KeyMap,
    pub pr_info: Option<PrInfo>,
    pub backend: &'a dyn VcsBackend,
    pub workspace_session: Option<WorkspaceSession<'a>>,
    pub active_modal: Option<Modal>,
    pub annotation_editor: Option<AnnotationEditor>,
    pub pending_watch_event: Option<WatchEvent>,
    pub pending_events: VecDeque<Event>,
    pub send_annotations_on_exit: bool,
    pub watch_handle: Option<WatchHandle>,
    pub watch_rx: Option<Receiver<WatchEvent>>,
    pub stats_tx: Sender<StatsUpdate>,
    pub stats_rx: Receiver<StatsUpdate>,
    pub stats_generation: u64,
    pub agent: AgentLink,
    pub hit_map: FrameHitMap,
    pub overlay_cache: OverlayCache,
    pub notice: Option<(String, Instant)>,
    pub noticed_file: Option<String>,
    pub dirty: bool,
}

impl<'a> App<'a> {
    fn new(
        options: UiLaunchOptions,
        pr_info: Option<PrInfo>,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        stacked_commits: Option<Vec<StackedEntry>>,
        backend: &'a dyn VcsBackend,
        workspace_session: Option<WorkspaceSession<'a>>,
    ) -> Self {
        let mut state = AppState::for_repo_lazy(
            &options.query,
            options.settings.clone(),
            options.show_sidebar,
            file_diffs,
            diff_source,
            backend,
            options.focus.as_deref(),
        );
        if let Some(pr) = &pr_info {
            state.set_diff_reference(Some(format!(
                "PR #{} ({}...{})",
                pr.number, pr.base_ref, pr.head_ref
            )));
        }
        if let Some(commits) = stacked_commits {
            state.init_stacked_mode(commits);
        }
        let review_target = resolve_review_target(Some(&options.query), pr_info.as_ref(), backend);
        state.attach_review_store(review_target, backend);

        if let Some(ref pr) = pr_info {
            let mut spinner = Spinner::new(format!(
                "Syncing viewed status for {} files",
                state.file_diffs.len()
            ));
            sync_viewed_files_from_github(pr, &mut state);
            let viewed_count = state.viewed_files.len();
            spinner.success(&format!("{viewed_count} files marked as viewed"));
        }

        state.watching = options.watch && pr_info.is_none();
        let (watch_handle, watch_rx) = if state.watching {
            match setup_watcher(backend.watch_spec()) {
                Some((handle, rx)) => (Some(handle), Some(rx)),
                None => {
                    state.watching = false;
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        let (review_scope, review_path) = resolve_review_scope(workspace_session.as_ref(), backend);

        let host = resolve_host(options.agent_host);
        let agent = AgentLink::connect(
            host,
            review_scope,
            review_path,
            options.agent_target.clone(),
        );

        let (stats_tx, stats_rx) = mpsc::channel();
        let mut app = Self {
            state,
            options,
            keymap: KeyMap::default(),
            pr_info,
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

    pub fn start_stats_job(&mut self) {
        self.stats_generation = self.stats_generation.wrapping_add(1);
        if self.state.stats_ready {
            return;
        }
        spawn_stats_job(
            self.stats_generation,
            &self.state.diff_source,
            self.options.query.file_filter.clone(),
            self.backend,
            self.stats_tx.clone(),
        );
    }

    pub fn draft_total(&self) -> usize {
        match &self.workspace_session {
            Some(session) => session.draft_count(&self.state),
            None => self.state.draft_count(),
        }
    }

    pub fn queued_total(&self) -> usize {
        match &self.workspace_session {
            Some(session) => session.queued_count(&self.state),
            None => self.state.queued_count(),
        }
    }

    fn program_status(&self) -> ProgramStatus {
        ProgramStatus::from_unread_count(self.state.unread_thread_count())
    }

    pub fn send_queued(&mut self, only: Option<(&str, &str)>) -> Result<String, String> {
        let (comments, has_earlier_comments) = match &self.workspace_session {
            Some(session) => session.queued_text_for_agent(&self.state, only),
            None => self.state.queued_text_for_agent(only),
        };
        self.agent
            .send_comments(&comments, has_earlier_comments)
            .map_err(|error| format!("{error}: still queued"))?;
        let sent = match only {
            Some(_) => self.state.mark_sent(only),
            None => {
                self.state.mark_sent(None)
                    + self
                        .workspace_session
                        .as_mut()
                        .map_or(0, WorkspaceSession::mark_parked_sent)
            }
        };
        Ok(format!("sent {} to the agent", count_of(sent, "comment")))
    }

    fn highlighted_agent_picker_target(&self) -> Option<HighlightedAgent> {
        let Some(Modal {
            content:
                ModalContent::Select {
                    kind: PickerKind::Agent,
                    selected,
                    ..
                },
        }) = &self.active_modal
        else {
            return None;
        };
        let candidates = self.agent.known_candidates();
        if candidates.is_empty() {
            return None;
        }
        if *selected == 0 {
            Some(HighlightedAgent::Auto)
        } else {
            candidates
                .get(selected - 1)
                .map(|target| HighlightedAgent::Target(target.id.clone()))
        }
    }

    fn refresh_open_agent_picker(&mut self, highlighted: Option<&HighlightedAgent>) {
        if matches!(
            &self.active_modal,
            Some(Modal {
                content: ModalContent::Select {
                    kind: PickerKind::Agent,
                    ..
                },
            })
        ) {
            self.active_modal = Some(agent_picker_with_selection(&self.agent, highlighted));
            self.dirty = true;
        }
    }

    fn poll_agent_worker(&mut self) {
        let highlighted = self.highlighted_agent_picker_target();
        let update = self.agent.poll();
        if update.candidates_changed {
            self.refresh_open_agent_picker(highlighted.as_ref());
        }
        if update.status_changed {
            self.dirty = true;
        }
    }

    fn reload_if_needed(&mut self) {
        if !self.state.needs_reload {
            return;
        }
        let changed_files = self.pending_watch_event.take().map(|e| e.changed_files);
        self.backend.refresh();
        if let Some(ref pr) = self.pr_info {
            match load_pr_file_diffs(pr, |_| {}) {
                Ok(file_diffs) => {
                    self.state.reload(file_diffs, changed_files.as_ref());
                    self.state.refresh_branch(self.backend);
                    sync_viewed_files_from_github(pr, &mut self.state);
                }
                Err(e) => {
                    self.state.needs_reload = false;
                    self.set_notice(format!("reload failed: {e}"));
                }
            }
        } else if self.state.stacked_mode {
            if let Some(entry) = self.state.current_stacked_entry().cloned() {
                self.state.save_stacked_viewed_files();
                let (file_diffs, diff_source) = load_lazy_stacked_entry_diffs(
                    &entry,
                    self.options.query.file_filter.as_deref(),
                    self.backend,
                );
                let watch_changes = entry.is_working_tree().then_some(changed_files).flatten();
                self.reload_with_review_target(file_diffs, diff_source, watch_changes.as_ref());
                self.state.refresh_branch(self.backend);
                self.state.load_stacked_viewed_files();
                self.start_stats_job();
            } else {
                self.state.needs_reload = false;
            }
        } else {
            let (file_diffs, diff_source) = load_lazy_file_diffs(&self.options.query, self.backend);
            self.reload_with_review_target(file_diffs, diff_source, changed_files.as_ref());
            self.state.refresh_branch(self.backend);
            self.start_stats_job();
        }
        if let Some(Modal {
            content: ModalContent::GlobalSearch { state, .. },
        }) = self.active_modal.as_mut()
        {
            self.state.ensure_all_loaded(self.backend);
            state.rebuild(&self.state.file_diffs, self.state.settings.tab_width);
        }
        self.dirty = true;
    }

    fn reload_with_review_target(
        &mut self,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        changed_files: Option<&std::collections::HashSet<String>>,
    ) {
        let next_target = resolve_review_target(Some(&self.options.query), None, self.backend);
        let target_changed = self
            .state
            .review_target()
            .is_some_and(|current| current != &next_target);
        if target_changed {
            self.state.detach_review_store();
            self.state
                .reload_lazy(file_diffs, diff_source, None, self.backend);
            self.state.attach_review_store(next_target, self.backend);
        } else {
            self.state
                .reload_lazy(file_diffs, diff_source, changed_files, self.backend);
        }
    }

    pub fn apply_compare_reference(
        &mut self,
        reference: Option<CommitReference>,
    ) -> Result<(), String> {
        self.backend.refresh();
        validate_reference(reference.as_ref(), self.backend)?;

        self.state.save_stacked_viewed_files();
        self.options.query.reference = reference;
        self.options.query.stacked = false;
        self.state.exit_stacked_mode();
        self.state.set_diff_reference(
            self.options
                .query
                .reference
                .as_ref()
                .map(ToString::to_string),
        );

        let (file_diffs, diff_source, warning) =
            load_lazy_file_diffs_with_warning(&self.options.query, self.backend);
        self.reload_with_review_target(file_diffs, diff_source, None);
        self.state.refresh_branch(self.backend);
        self.pending_watch_event = None;
        self.start_stats_job();

        let notice = warning.unwrap_or_else(|| match &self.options.query.reference {
            Some(reference) => format!("comparing {reference}"),
            None => "comparing working tree".to_string(),
        });
        self.set_notice(notice);
        Ok(())
    }

    pub fn apply_commit_selection(&mut self, commit_index: Option<usize>) -> Result<(), String> {
        self.backend.refresh();
        match commit_index {
            None => {
                if !self.state.stacked_mode {
                    return Ok(());
                }
                self.state.save_stacked_viewed_files();
                self.options.query.stacked = false;
                self.state.exit_stacked_mode();
                let (file_diffs, diff_source) =
                    load_lazy_file_diffs(&self.options.query, self.backend);
                self.state
                    .reload_lazy(file_diffs, diff_source, None, self.backend);
                self.state.refresh_branch(self.backend);
                self.pending_watch_event = None;
                self.start_stats_job();
                self.set_notice("all changes");
                Ok(())
            }
            Some(index) => {
                let entries = resolve_stacked_entries(
                    self.options.query.reference.as_ref(),
                    self.options.query.file_filter.as_deref(),
                    self.backend,
                )?;
                let Some(entry) = entries.get(index).cloned() else {
                    return Err("commit is no longer in the active range".to_string());
                };
                let total = entries.len();
                self.state.save_stacked_viewed_files();
                self.options.query.stacked = true;
                self.state.enter_stacked_mode(entries, index);
                let (file_diffs, diff_source) = load_lazy_stacked_entry_diffs(
                    &entry,
                    self.options.query.file_filter.as_deref(),
                    self.backend,
                );
                self.state
                    .reload_lazy(file_diffs, diff_source, None, self.backend);
                self.state.refresh_branch(self.backend);
                self.state.load_stacked_viewed_files();
                self.pending_watch_event = None;
                self.start_stats_job();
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
            .reload_review_if_changed(Some(self.backend), self.pr_info.is_none())
        {
            if let Some(Modal {
                content: ModalContent::ThreadView(view),
            }) = self.active_modal.as_ref()
            {
                let open_id = view.thread_id.clone();
                self.state.mark_thread_read(&open_id);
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
            if let Some(error) = self.state.review_store_error.take() {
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
                self.state.total_added = update.added;
                self.state.total_removed = update.removed;
                self.state.stats_ready = true;
                self.dirty = true;
            }
        }

        if let Some(ref rx) = self.watch_rx {
            while let Ok(event) = rx.try_recv() {
                self.state.needs_reload = true;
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

        if let Some(diff) = self.state.file_diffs.get(self.state.current_file) {
            if self.noticed_file.as_deref() != Some(diff.filename.as_str()) {
                self.noticed_file = Some(diff.filename.clone());
                if self.state.current_file_is_too_large_to_parse() {
                    self.set_notice(LARGE_FILE_NOTICE);
                    self.dirty = true;
                }
            }
        }
    }

    fn draw<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> Result<(), B::Error> {
        if self.state.file_diffs.is_empty() {
            let repo_name = self
                .workspace_session
                .as_ref()
                .map(WorkspaceSession::active_name);
            let compare_key = self
                .pr_info
                .is_none()
                .then(|| self.keymap.primary_key(Action::Compare))
                .flatten();
            terminal.draw(|frame| {
                render_empty_state(
                    frame,
                    self.state.watching,
                    repo_name,
                    self.state.diff_reference.as_deref(),
                    compare_key.as_deref(),
                );
                if let Some(ref mut modal) = self.active_modal {
                    modal.render(
                        frame,
                        &self.state.file_diffs,
                        &self.state.threads,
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

        self.state.update_search_matches();
        self.state.get_highlighters();
        let Some((old_hl, new_hl)) = self.state.highlighters_ref() else {
            return Ok(());
        };

        let base_ref = self
            .state
            .diff_reference
            .as_deref()
            .unwrap_or(&self.state.current_branch);
        let workspace_commit_ref = self
            .workspace_session
            .as_ref()
            .map(|session| format!("{} · {base_ref}", session.active_name()));
        let commit_ref = workspace_commit_ref.as_deref().unwrap_or(base_ref);

        let agent_label = self.agent.label();
        let review_status = ReviewStatus {
            agent: &agent_label,
            queued_comments: self.queued_total(),
            draft_comments: self.draft_total(),
            unread_threads: self.state.unread_thread_count(),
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
                    commit_ref,
                    pr_info: self.pr_info.as_ref(),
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
                    &self.state.file_diffs,
                    &self.state.threads,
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
        let Some(diff) = self.state.file_diffs.get(self.state.current_file) else {
            return;
        };
        let filename = diff.filename.clone();
        let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vim".to_string());

        let line_arg = match self.state.diff_focus.as_ref() {
            Some(DiffFocus::Hunk(hunk_idx)) => {
                let hunk_idx = *hunk_idx;
                self.state.ensure_cache();
                self.state
                    .hunks_ref()
                    .get(hunk_idx)
                    .and_then(|&hunk_start| self.state.side_by_side_ref().get(hunk_start))
                    .and_then(|dl| {
                        dl.new_line
                            .as_ref()
                            .map(|(n, _)| *n)
                            .or(dl.old_line.as_ref().map(|(n, _)| *n))
                    })
            }
            Some(DiffFocus::Thread(thread_id)) => {
                self.state
                    .thread_by_id(thread_id)
                    .and_then(|thread| match thread.target {
                        AnnotationTarget::LineRange { start_line, .. } => Some(start_line),
                        AnnotationTarget::File => None,
                    })
            }
            None => None,
        };

        let words = editor_words(&editor);
        let mut cmd = std::process::Command::new(&words[0]);
        cmd.args(&words[1..]);
        cmd.current_dir(self.backend.working_tree_root());
        #[cfg(unix)]
        if !io::stdout().is_terminal() {
            if let Ok(tty) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/tty")
            {
                cmd.stdout(tty);
            }
        }
        if let Some(line) = line_arg {
            cmd.arg(format!("+{line}"));
        }
        if let Err(error) = cmd.arg(filename).status() {
            self.set_notice(format!("cannot run {editor}: {error}"));
        }
    }

    fn export_queued_to_stdout(&mut self) -> io::Result<()> {
        let formatted = match &self.workspace_session {
            Some(session) => session.format_threads_for_export(&self.state, true),
            None => self.state.format_threads_for_export(true),
        };
        let stdout = io::stdout();
        let mut handle = stdout.lock();
        handle.write_all(formatted.as_bytes())?;
        handle.write_all(b"\n")?;
        self.state.mark_sent(None);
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

fn sync_viewed_files_from_github(pr_info: &PrInfo, state: &mut AppState) {
    if let Ok(viewed_paths) = fetch_viewed_files(pr_info) {
        state.viewed_files.clear();
        for (idx, diff) in state.file_diffs.iter().enumerate() {
            if viewed_paths.contains(&diff.filename) {
                state.viewed_files.insert(idx);
            }
        }
        if state.unviewed_only {
            state.rebuild_sidebar_visible();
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
    if options.pr.is_some() || options.detect_pr || options.query.stacked {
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
    let session = WorkspaceSession::new(
        workspace,
        initial_repository,
        options.query.reference.clone(),
    );
    let app = App::new(
        options,
        None,
        file_diffs,
        diff_source,
        None,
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
            Some(pr_info),
            file_diffs,
            DiffSource::Eager,
            None,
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

    if options.query.stacked {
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
        let app = App::new(
            options,
            None,
            file_diffs,
            diff_source,
            Some(entries),
            backend,
            None,
        )
        .with_keymap(keymap);
        return run_loop(app);
    }

    theme::init(options.theme.as_deref());
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
    let app =
        App::new(options, None, file_diffs, diff_source, None, backend, None).with_keymap(keymap);
    run_loop(app)
}

#[cfg(test)]
mod tests;
