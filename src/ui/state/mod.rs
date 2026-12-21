mod diff;
mod sidebar;
#[cfg(test)]
mod tests;

use std::collections::HashSet;

use crate::diff::{
    ActiveDiffLayout, DiffFullscreen, DiffLayout, DiffSettings, DiffSide, DiffSource, FileDiff,
};
use crate::review::{AnnotationTarget, CommentState, ReviewStore, ReviewTarget};
use crate::session::{ReloadOutcome, RepoSession, ReviewSource};
use crate::ui::coordinates::Selection;
use crate::ui::keybindings::KeyChord;
use crate::ui::UiSettings;
use crate::vcs::VcsBackend;

pub use crate::session::{find_thread_anchor_row, thread_row_span};
pub use diff::HunkThreads;
pub use sidebar::{build_file_tree, is_child_path, SidebarItem};

use sidebar::build_sidebar_visible_indices;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum FocusedPanel {
    Sidebar,
    #[default]
    DiffView,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffFocus {
    Hunk(usize),
    Thread(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineSelectMode {
    Cursor,
    Range,
}

/// Interactive TUI state composed over a headless [`RepoSession`].
///
/// The sidebar is a pure navigation projection over `session.file_diffs` and
/// `session.viewed_files`, keeping diff and review state independent of sidebar layout.
pub struct AppState {
    pub session: RepoSession,
    pub ui_settings: UiSettings,
    pub sidebar_items: Vec<SidebarItem>,
    pub sidebar_visible: Vec<usize>,
    pub collapsed_dirs: HashSet<String>,
    pub unviewed_only: bool,
    pub show_sidebar: bool,
    pub sidebar_width: Option<u16>,
    pub current_file: usize,
    pub sidebar_selected: usize,
    pub sidebar_scroll: usize,
    pub sidebar_h_scroll: u16,
    pub scroll: u16,
    pub h_scroll: u16,
    pub focused_panel: FocusedPanel,
    pub diff_layout: DiffLayout,
    pub active_layout: ActiveDiffLayout,
    pub diff_fullscreen: DiffFullscreen,
    pub diff_focus: Option<DiffFocus>,
    pub diff_panel_focus: Option<DiffSide>,
    pub selection: Selection,
    pub line_select: Option<LineSelectMode>,
    pub is_dragging: bool,
    pub is_resizing_sidebar: bool,
    pub pending_key: Option<KeyChord>,
}

impl AppState {
    pub fn new(file_diffs: Vec<FileDiff>, focus_file: Option<&str>) -> Self {
        Self::new_with_settings(
            file_diffs,
            focus_file,
            DiffSettings::default(),
            UiSettings::default(),
        )
    }

    pub fn new_with_settings(
        file_diffs: Vec<FileDiff>,
        focus_file: Option<&str>,
        diff_settings: DiffSettings,
        ui_settings: UiSettings,
    ) -> Self {
        let session = RepoSession::build(
            file_diffs,
            diff_settings,
            DiffSource::Eager,
            ReviewSource::default(),
        );
        Self::from_session(session, ui_settings, true, focus_file)
    }

    pub fn from_session(
        session: RepoSession,
        ui_settings: UiSettings,
        show_sidebar: bool,
        focus_file: Option<&str>,
    ) -> Self {
        let sidebar_items = build_file_tree(&session.file_diffs);
        let collapsed_dirs = HashSet::new();
        let sidebar_visible = build_sidebar_visible_indices(
            &sidebar_items,
            &collapsed_dirs,
            &session.viewed_files,
            false,
        );
        let (sidebar_selected, current_file) = if let Some(focus_path) = focus_file {
            if let Some(file_idx) = session
                .file_diffs
                .iter()
                .position(|f| f.filename == focus_path)
            {
                let sidebar_idx = sidebar_visible
                    .iter()
                    .position(|&idx| {
                        matches!(sidebar_items[idx], SidebarItem::File { file_index, .. } if file_index == file_idx)
                    })
                    .unwrap_or(0);
                (sidebar_idx, file_idx)
            } else {
                #[expect(
                    clippy::print_stderr,
                    reason = "startup CLI warning before TUI enters raw mode"
                )]
                {
                    eprintln!(
                        "\x1b[93mwarning:\x1b[0m --focus file '{focus_path}' not found in diff, using first file"
                    );
                }
                Self::find_first_file(&sidebar_items, &sidebar_visible)
            }
        } else {
            Self::find_first_file(&sidebar_items, &sidebar_visible)
        };

        let diff_layout = ui_settings.layout;
        let active_layout = match diff_layout {
            DiffLayout::Unified => ActiveDiffLayout::Unified,
            DiffLayout::Auto | DiffLayout::Split => ActiveDiffLayout::Split,
        };

        let mut state = Self {
            session,
            ui_settings,
            sidebar_items,
            sidebar_visible,
            collapsed_dirs,
            unviewed_only: false,
            show_sidebar,
            sidebar_width: None,
            current_file,
            sidebar_selected,
            sidebar_scroll: 0,
            sidebar_h_scroll: 0,
            scroll: 0,
            h_scroll: 0,
            focused_panel: FocusedPanel::default(),
            diff_layout,
            active_layout,
            diff_fullscreen: DiffFullscreen::default(),
            diff_focus: None,
            diff_panel_focus: None,
            selection: Selection::default(),
            line_select: None,
            is_dragging: false,
            is_resizing_sidebar: false,
            pending_key: None,
        };
        if current_file < state.session.file_diffs.len()
            && state.session.file_diffs[current_file].loaded
        {
            state.select_file(current_file);
        }
        state
    }

    pub fn from_session_loaded(
        session: RepoSession,
        ui_settings: UiSettings,
        show_sidebar: bool,
        focus_file: Option<&str>,
        backend: &dyn VcsBackend,
    ) -> Self {
        let mut state = Self::from_session(session, ui_settings, show_sidebar, focus_file);
        if state.current_file < state.session.file_diffs.len()
            && !state.session.file_diffs[state.current_file].loaded
        {
            let current = state.current_file;
            state.select_file_loaded(current, backend);
        }
        state
    }

    pub fn ensure_file_loaded(&mut self, file_index: usize, backend: &dyn VcsBackend) {
        if self.session.ensure_file_loaded(file_index, backend) {
            self.sync_sidebar_statuses();
        }
    }

    pub fn ensure_all_loaded(&mut self, backend: &dyn VcsBackend) {
        self.session.ensure_all_loaded(backend);
        self.sync_sidebar_statuses();
    }

    pub fn select_file_loaded(&mut self, file_index: usize, backend: &dyn VcsBackend) {
        self.ensure_file_loaded(file_index, backend);
        self.select_file(file_index);
    }

    pub fn ensure_thread_file_loaded(&mut self, thread_id: &str, backend: &dyn VcsBackend) {
        if self.session.ensure_thread_file_loaded(thread_id, backend) {
            self.sync_sidebar_statuses();
        }
    }

    fn sync_after_review_open(&mut self) {
        self.sync_sidebar_statuses();
        if self.unviewed_only {
            self.rebuild_sidebar_visible();
        }
        self.reconcile_diff_focus();
    }

    pub fn attach_review_store(&mut self, target: ReviewTarget, backend: &dyn VcsBackend) {
        self.session.attach_review_store(target, backend);
        self.sync_after_review_open();
    }

    pub fn open_review_store(&mut self, store: ReviewStore, backend: Option<&dyn VcsBackend>) {
        self.session.open_review_store(store, backend);
        self.sync_after_review_open();
    }

    pub fn set_files_viewed(
        &mut self,
        file_indices: &[usize],
        viewed: bool,
        backend: Option<&dyn VcsBackend>,
    ) {
        self.session.set_files_viewed(file_indices, viewed, backend);
        if backend.is_some() {
            self.sync_sidebar_statuses();
        }
        if self.unviewed_only {
            self.rebuild_sidebar_visible();
        }
    }

    pub fn reload_review_if_changed(
        &mut self,
        backend: Option<&dyn VcsBackend>,
        sync_viewed_files: bool,
    ) -> bool {
        if !self
            .session
            .reload_review_if_changed(backend, sync_viewed_files)
        {
            return false;
        }
        self.sync_sidebar_statuses();
        if sync_viewed_files && self.unviewed_only {
            self.rebuild_sidebar_visible();
        }
        self.reconcile_diff_focus();
        true
    }

    pub fn add_thread(
        &mut self,
        filename: String,
        target: AnnotationTarget,
        body: String,
    ) -> (String, String) {
        let ids = self.session.add_thread(filename, target, body);
        self.reconcile_diff_focus();
        ids
    }

    pub fn add_thread_with_state(
        &mut self,
        filename: String,
        target: AnnotationTarget,
        body: String,
        state: CommentState,
    ) -> (String, String) {
        let ids = self
            .session
            .add_thread_with_state(filename, target, body, state);
        self.reconcile_diff_focus();
        ids
    }

    pub fn add_reply(&mut self, thread_id: &str, body: String) -> Option<String> {
        let id = self.session.add_reply(thread_id, body)?;
        self.reconcile_diff_focus();
        Some(id)
    }

    pub fn add_reply_with_state(
        &mut self,
        thread_id: &str,
        body: String,
        state: CommentState,
    ) -> Option<String> {
        let id = self.session.add_reply_with_state(thread_id, body, state)?;
        self.reconcile_diff_focus();
        Some(id)
    }

    pub fn remove_comment(&mut self, thread_id: &str, comment_id: &str) {
        self.session.remove_comment(thread_id, comment_id);
        self.reconcile_diff_focus();
    }

    pub fn remove_thread(&mut self, thread_id: &str) {
        self.session.remove_thread(thread_id);
        self.reconcile_diff_focus();
    }

    pub fn toggle_thread_resolved(&mut self, thread_id: &str) {
        self.session.toggle_thread_resolved(thread_id);
        self.reconcile_diff_focus();
    }

    pub fn reload(&mut self, file_diffs: Vec<FileDiff>, changed_files: Option<&HashSet<String>>) {
        let old_scroll = self.scroll;
        let old_h_scroll = self.h_scroll;
        let next_file = self
            .session
            .reload_eager(file_diffs, changed_files, self.current_file);
        self.finish_reload(next_file, old_scroll, old_h_scroll);
    }

    pub fn reload_from_source(
        &mut self,
        backend: &dyn VcsBackend,
        changed_files: Option<&HashSet<String>>,
        save_stacked_before: bool,
    ) -> Result<ReloadOutcome, String> {
        let old_scroll = self.scroll;
        let old_h_scroll = self.h_scroll;
        let outcome = self.session.reload_from_source(
            backend,
            changed_files,
            self.current_file,
            save_stacked_before,
        )?;
        if outcome.files_reloaded {
            self.finish_reload(outcome.active_file, old_scroll, old_h_scroll);
        }
        Ok(outcome)
    }

    fn finish_reload(&mut self, next_file: usize, old_scroll: u16, old_h_scroll: u16) {
        let selected_item = self.sidebar_item_at_visible(self.sidebar_selected).cloned();
        let old_sidebar_selected = self.sidebar_selected;
        let old_sidebar_scroll = self.sidebar_scroll;
        self.current_file = next_file;
        self.sidebar_items = build_file_tree(&self.session.file_diffs);
        self.rebuild_sidebar_visible();
        if selected_item.is_some_and(|item| self.select_sidebar_item(&item)) {
            // Scroll by as many rows as the cursor moved, so the same rows stay on screen.
            self.sidebar_scroll = (old_sidebar_scroll + self.sidebar_selected)
                .saturating_sub(old_sidebar_selected)
                .min(self.sidebar_visible_len().saturating_sub(1));
        }
        if self.line_select.is_some() {
            self.clear_selection();
        }
        if !self.session.file_diffs.is_empty() {
            let total = self.total_lines();
            let max_scroll = total.saturating_sub(10).min(u16::MAX as usize) as u16;
            self.scroll = old_scroll.min(max_scroll);
            self.h_scroll = old_h_scroll;
            self.reconcile_diff_focus();
        } else {
            self.diff_focus = None;
        }
    }

    pub fn sync_after_session_swap(&mut self, backend: &dyn VcsBackend) {
        self.collapsed_dirs.clear();
        self.sidebar_items = build_file_tree(&self.session.file_diffs);
        self.sidebar_visible = build_sidebar_visible_indices(
            &self.sidebar_items,
            &self.collapsed_dirs,
            &self.session.viewed_files,
            self.unviewed_only,
        );
        let (sidebar_selected, first_file) =
            Self::find_first_file(&self.sidebar_items, &self.sidebar_visible);
        self.sidebar_selected = sidebar_selected;
        self.sidebar_scroll = 0;
        self.sidebar_h_scroll = 0;
        self.scroll = 0;
        self.h_scroll = 0;
        self.diff_fullscreen = DiffFullscreen::None;
        self.diff_focus = None;
        self.is_resizing_sidebar = false;
        self.clear_selection();

        if first_file < self.session.file_diffs.len() {
            self.select_file_loaded(first_file, backend);
        } else {
            self.current_file = 0;
        }
    }
}
