mod modals;
mod review;

use std::fmt::Write;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::layout::Rect;

use crate::diff::watcher::setup_watcher;
use crate::diff::{ActiveDiffLayout, DiffFullscreen, DiffLayout, DiffRows, DiffSide};
use crate::ui::coordinates::{extract_selected_text, SelectionMode};
use crate::ui::editor::AnnotationEditor;
use crate::ui::keybindings::{help_initial_tab, Action};
use crate::ui::state::{AppState, DiffFocus, FocusedPanel, SidebarItem};
use crate::ui::text::{append_single_line_paste, erase_word_backward};
use crate::ui::views::{
    DiffPaneGeometry, DiffViewport, GlobalSearchModalState, Modal, PickerKind, ThreadsTab,
};
use crate::ui::{agent_picker, inline_editor_for, App, LoopAction};

#[cfg(test)]
pub(super) use review::target_at_cursor;
use review::thread_id_at_cursor;

pub(super) fn lines_are_selected(state: &AppState) -> bool {
    state.selection.is_active() && !matches!(state.selection.mode, SelectionMode::None)
}

pub(in crate::ui) fn ensure_sidebar_visible(state: &mut AppState, visible_height: usize) {
    if visible_height == 0 || state.sidebar_visible.is_empty() {
        state.sidebar_scroll = 0;
        return;
    }
    let max_scroll = state.sidebar_visible_len().saturating_sub(visible_height);
    if state.sidebar_scroll > max_scroll {
        state.sidebar_scroll = max_scroll;
    }
    if state.sidebar_selected >= state.sidebar_scroll + visible_height {
        state.sidebar_scroll = state.sidebar_selected.saturating_sub(visible_height) + 1;
    } else if state.sidebar_selected < state.sidebar_scroll {
        state.sidebar_scroll = state.sidebar_selected;
    }
}

fn max_h_scroll(state: &mut AppState, term_width: u16) -> u16 {
    if state.ui_settings.wrap || state.session.file_diffs.is_empty() {
        return 0;
    }
    if state.session.file_diffs[state.current_file].is_binary {
        return 0;
    }

    let geometry = DiffPaneGeometry::for_state(state, Rect::new(0, 0, term_width, 10));

    state.ensure_cache();
    let (max_old, max_new) = state.session.max_line_widths();

    if geometry.is_unified() {
        let target_width = geometry.unified_row_target_width();
        let max_line = max_old.max(max_new);
        let overhead = DiffPaneGeometry::UNIFIED_PREFIX_WIDTH as usize;
        return (max_line + overhead)
            .saturating_sub(target_width)
            .min(u16::MAX as usize) as u16;
    }

    let old_width = geometry.old_row_target_width();
    let new_width = geometry.new_row_target_width();
    let old_overhead = geometry.panel_prefix_width(DiffSide::Old) as usize;
    let new_overhead = geometry.panel_prefix_width(DiffSide::New) as usize;

    let old_overflow = if old_width > 0 {
        (max_old + old_overhead).saturating_sub(old_width)
    } else {
        0
    };
    let new_overflow = if new_width > 0 {
        (max_new + new_overhead).saturating_sub(new_width)
    } else {
        0
    };

    old_overflow.max(new_overflow).min(u16::MAX as usize) as u16
}

pub(in crate::ui) fn clamp_h_scroll(state: &mut AppState, term_width: u16) {
    let max = max_h_scroll(state, term_width);
    if state.h_scroll > max {
        state.h_scroll = max;
    }
}

fn max_sidebar_h_scroll(state: &AppState, term_width: u16) -> u16 {
    if !state.show_sidebar {
        return 0;
    }
    let sidebar_width =
        DiffPaneGeometry::sidebar_width_for(term_width, true, state.sidebar_width) as usize;
    let inner_width = sidebar_width.saturating_sub(1);
    let max_label = state
        .sidebar_visible
        .iter()
        .map(|&idx| match &state.sidebar_items[idx] {
            SidebarItem::Directory { name, depth, .. } | SidebarItem::File { name, depth, .. } => {
                depth * 2 + 4 + name.chars().count()
            }
        })
        .max()
        .unwrap_or(0);
    max_label.saturating_sub(inner_width).min(u16::MAX as usize) as u16
}

pub(in crate::ui) fn clamp_sidebar_h_scroll(state: &mut AppState, term_width: u16) {
    let max = max_sidebar_h_scroll(state, term_width);
    if state.sidebar_h_scroll > max {
        state.sidebar_h_scroll = max;
    }
}

pub(super) fn find_row_index_for_line(
    rows: DiffRows<'_>,
    side: DiffSide,
    line_num: usize,
) -> Option<usize> {
    rows.iter()
        .position(|dl| dl.line_number(side) == Some(line_num))
}

impl App<'_> {
    fn inline_editor(&self) -> Option<&AnnotationEditor> {
        inline_editor_for(self.active_modal.as_ref(), self.annotation_editor.as_ref())
    }

    pub(super) fn sidebar_visible_height(&self, term_height: u16) -> usize {
        DiffPaneGeometry::sidebar_visible_height_for(term_height, self.state.session.is_stacked())
    }

    pub(in crate::ui) fn diff_viewport(&mut self, term_size: Rect) -> DiffViewport<'_> {
        self.state.ensure_cache();
        let editor = inline_editor_for(self.active_modal.as_ref(), self.annotation_editor.as_ref());
        DiffViewport::new(&self.state, editor, term_size, &mut self.overlay_cache)
    }

    fn max_scroll(&mut self, term_size: Rect) -> usize {
        self.diff_viewport(term_size).max_scroll()
    }

    pub(in crate::ui) fn clamp_scroll(&mut self, target: usize, term_size: Rect) -> u16 {
        let total_rows = self.state.total_lines();
        let viewport_height = DiffPaneGeometry::viewport_height_for(
            term_size.height,
            self.state.session.is_stacked(),
        );
        if target <= DiffViewport::base_max_scroll(total_rows, viewport_height) {
            return target.min(u16::MAX as usize) as u16;
        }
        target
            .min(self.max_scroll(term_size))
            .min(u16::MAX as usize) as u16
    }

    pub(in crate::ui) fn sync_after_layout_change(&mut self, term_size: Rect) {
        self.sync_layout(term_size);
        clamp_h_scroll(&mut self.state, term_size.width);
        self.state.scroll = self.clamp_scroll(self.state.scroll as usize, term_size);
    }

    pub(super) fn ensure_editor_visible(&mut self, term_size: Rect) {
        if self.inline_editor().is_none() {
            return;
        }
        let current = self.state.scroll as usize;
        if let Some(target) = self.diff_viewport(term_size).scroll_to_editor(current) {
            self.state.scroll = target.min(u16::MAX as usize) as u16;
        }
    }

    fn editor_captures_input(&self) -> bool {
        self.annotation_editor.is_some()
            && self.active_modal.as_ref().is_none_or(Modal::is_thread_view)
    }

    pub fn handle_event(&mut self, event: Event, term_size: Rect) -> LoopAction {
        match event {
            Event::Resize(width, height) => {
                let resized = Rect::new(0, 0, width, height);
                self.sync_after_layout_change(resized);
                self.ensure_editor_visible(resized);
                self.dirty = true;
                LoopAction::Continue
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                self.sync_layout(term_size);
                self.dirty = true;
                if self.state.session.search_state.is_active() {
                    self.handle_search_key(key, term_size);
                    LoopAction::Continue
                } else if self.editor_captures_input() {
                    self.handle_editor_key(key, term_size);
                    LoopAction::Continue
                } else if self.active_modal.is_some() {
                    self.handle_modal_key(key, term_size)
                } else {
                    self.handle_normal_key(key, term_size)
                }
            }
            Event::Paste(text) => {
                self.sync_layout(term_size);
                if self.handle_paste(&text, term_size) {
                    self.dirty = true;
                }
                LoopAction::Continue
            }
            Event::Mouse(mouse) => {
                if !matches!(mouse.kind, MouseEventKind::Moved) {
                    self.sync_layout(term_size);
                    self.dirty = true;
                    self.handle_mouse(mouse, term_size);
                }
                LoopAction::Continue
            }
            _ => LoopAction::Continue,
        }
    }

    fn handle_paste(&mut self, text: &str, term_size: Rect) -> bool {
        if self.state.session.search_state.is_active() {
            let mut pasted = String::new();
            if !append_single_line_paste(&mut pasted, text) {
                return false;
            }
            self.state
                .session
                .search_state
                .edit_query(|query| query.push_str(&pasted));
            true
        } else if self.editor_captures_input() {
            let inserted = self
                .annotation_editor
                .as_mut()
                .is_some_and(|editor| editor.insert_paste(text));
            if inserted {
                self.ensure_editor_visible(term_size);
            }
            inserted
        } else if let Some(modal) = self.active_modal.as_mut() {
            modal.handle_paste(text)
        } else {
            self.state.pending_key = None;
            false
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent, term_size: Rect) {
        match key.code {
            KeyCode::Esc => {
                self.state.session.search_state.cancel();
            }
            KeyCode::Enter => {
                self.state.session.search_state.confirm();
                if self.state.session.search_state.has_query() {
                    self.state.update_search_matches();
                    if let Some(line) = self
                        .state
                        .session
                        .search_state
                        .jump_to_first_match(self.state.scroll as usize)
                    {
                        self.scroll_to_search_row(line, term_size);
                    }
                }
            }
            KeyCode::Backspace if key.modifiers.contains(KeyModifiers::ALT) => {
                self.state
                    .session
                    .search_state
                    .edit_query(erase_word_backward);
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.state
                    .session
                    .search_state
                    .edit_query(erase_word_backward);
            }
            KeyCode::Backspace => {
                self.state.session.search_state.pop_char();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::ALT)
                    && !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.state.session.search_state.push_char(c);
            }
            _ => {}
        }
    }

    pub(in crate::ui) fn navigate_stacked_commit(&mut self, new_index: usize) -> bool {
        if !self.state.session.set_stacked_index(new_index) {
            return false;
        }
        self.pending_watch_event = None;
        self.reload_diff(None, false).is_ok()
    }

    pub(super) fn focus_file_in_sidebar(&mut self, file_index: usize, term_height: u16) {
        self.state.reveal_file(file_index);
        self.state.select_file_loaded(file_index, self.backend);
        if let Some(idx) = self
            .state
            .sidebar_visible_index_for_file(self.state.current_file)
        {
            self.state.sidebar_selected = idx;
            let visible_height = self.sidebar_visible_height(term_height);
            ensure_sidebar_visible(&mut self.state, visible_height);
        }
    }

    fn focus_sidebar_panel(&mut self, term_size: Rect) {
        let was_shown = self.state.show_sidebar;
        self.state.focused_panel = FocusedPanel::Sidebar;
        self.state.show_sidebar = true;
        if !was_shown {
            self.sync_after_layout_change(term_size);
        }
        let on_file = matches!(
            self.state
                .sidebar_item_at_visible(self.state.sidebar_selected),
            Some(SidebarItem::File { .. })
        );
        if !on_file {
            if let Some(idx) =
                self.state.sidebar_visible.iter().position(|idx| {
                    matches!(self.state.sidebar_items[*idx], SidebarItem::File { .. })
                })
            {
                self.state.sidebar_selected = idx;
            }
        }
    }

    fn toggle_diff_fullscreen(&mut self, target: DiffFullscreen, term_size: Rect) {
        let Some(diff) = self.state.session.file_diffs.get(self.state.current_file) else {
            return;
        };
        let (has_side, hidden_side) = match target {
            DiffFullscreen::NewOnly => (!diff.new_content.is_empty(), DiffSide::Old),
            DiffFullscreen::OldOnly => (!diff.old_content.is_empty(), DiffSide::New),
            DiffFullscreen::None => return,
        };
        if !has_side {
            return;
        }
        let next = if self.state.diff_fullscreen == target {
            DiffFullscreen::None
        } else {
            target
        };
        self.state.set_diff_fullscreen(next);
        if self.state.diff_fullscreen == target && self.state.selection.side == Some(hidden_side) {
            self.state.clear_selection();
        }
        self.sync_after_layout_change(term_size);
    }

    fn toggle_diff_layout(&mut self, term_size: Rect) {
        if self.state.diff_fullscreen != DiffFullscreen::None {
            self.state.set_diff_fullscreen(DiffFullscreen::None);
        } else {
            let next_active = match self.state.active_layout {
                ActiveDiffLayout::Split => ActiveDiffLayout::Unified,
                ActiveDiffLayout::Unified => ActiveDiffLayout::Split,
            };
            let main_width = DiffPaneGeometry::main_width_for(
                term_size.width,
                self.state.show_sidebar,
                self.state.sidebar_width,
            );
            let next_layout = if self.state.ui_settings.layout == DiffLayout::Auto
                && DiffLayout::Auto.resolve(main_width) == next_active
            {
                DiffLayout::Auto
            } else {
                match next_active {
                    ActiveDiffLayout::Split => DiffLayout::Split,
                    ActiveDiffLayout::Unified => DiffLayout::Unified,
                }
            };
            self.state.set_diff_layout(next_layout);
        }
        self.sync_after_layout_change(term_size);
        let notice = match (self.state.active_layout, self.state.diff_layout) {
            (ActiveDiffLayout::Split, DiffLayout::Auto) => "split view (auto)",
            (ActiveDiffLayout::Unified, DiffLayout::Auto) => "unified view (auto)",
            (ActiveDiffLayout::Split, _) => "split view",
            (ActiveDiffLayout::Unified, _) => "unified view",
        };
        self.set_notice(notice);
    }

    fn toggle_watching(&mut self) {
        if self.state.session.is_pr() {
            return;
        }
        self.state.session.watching = !self.state.session.watching;
        if !self.state.session.watching {
            self.watch_handle = None;
            self.watch_rx = None;
            return;
        }
        if let Some((handle, rx)) = setup_watcher(self.backend.watch_spec()) {
            self.watch_handle = Some(handle);
            self.watch_rx = Some(rx);
        } else {
            self.state.session.watching = false;
        }
    }

    fn handle_enter_key(&mut self, term_size: Rect) {
        if self.state.focused_panel == FocusedPanel::Sidebar {
            let Some(item) = self
                .state
                .sidebar_item_at_visible(self.state.sidebar_selected)
                .cloned()
            else {
                return;
            };
            match item {
                SidebarItem::File { file_index, .. } => {
                    self.state.select_file_loaded(file_index, self.backend);
                    self.state.focused_panel = FocusedPanel::DiffView;
                }
                SidebarItem::Directory { path, .. } => {
                    self.state.toggle_directory(&path);
                    let sidebar_height = self.sidebar_visible_height(term_size.height);
                    ensure_sidebar_visible(&mut self.state, sidebar_height);
                }
            }
            return;
        }
        let Some(thread_id) = thread_id_at_cursor(&mut self.state) else {
            return;
        };
        if let Some(thread) = self
            .state
            .session
            .thread_by_id(&thread_id)
            .filter(|thread| !thread.resolved && thread.is_draft_only())
        {
            self.annotation_editor = Some(AnnotationEditor::for_thread(thread));
            if lines_are_selected(&self.state) {
                self.state.clear_selection();
            }
            self.ensure_editor_visible(term_size);
        } else {
            self.open_thread_view(thread_id, None);
        }
    }

    fn handle_copy_key(&mut self) {
        if self.state.session.file_diffs.is_empty() {
            return;
        }
        if self.state.selection.is_active() {
            self.state.ensure_cache();
            if let Some(text) =
                extract_selected_text(&self.state.selection, self.state.active_rows())
            {
                if let Ok(mut clipboard) = arboard::Clipboard::new() {
                    let _ = clipboard.set_text(&text);
                }
            }
            self.state.clear_selection();
        } else if let Ok(mut clipboard) = arboard::Clipboard::new() {
            let _ = clipboard
                .set_text(&self.state.session.file_diffs[self.state.current_file].filename);
        }
    }

    fn open_current_file_in_pr(&self) {
        let (Some(pr), Some(diff)) = (
            self.state.session.pr_info(),
            self.state.session.file_diffs.get(self.state.current_file),
        ) else {
            return;
        };
        let file_url = format!(
            "https://github.com/{}/{}/pull/{}/files#diff-{}",
            pr.repo_owner,
            pr.repo_name,
            pr.number,
            generate_file_anchor(&diff.filename)
        );
        let _ = open_url(&file_url);
    }

    fn handle_horizontal_scroll_key(&mut self, forward: bool, term_width: u16) {
        if self.state.focused_panel == FocusedPanel::DiffView && !self.state.ui_settings.wrap {
            if forward {
                self.state.h_scroll = self.state.h_scroll.saturating_add(4);
                clamp_h_scroll(&mut self.state, term_width);
            } else {
                self.state.h_scroll = self.state.h_scroll.saturating_sub(4);
            }
        } else if self.state.focused_panel == FocusedPanel::Sidebar {
            if forward {
                self.state.sidebar_h_scroll = self.state.sidebar_h_scroll.saturating_add(4);
                clamp_sidebar_h_scroll(&mut self.state, term_width);
            } else {
                self.state.sidebar_h_scroll = self.state.sidebar_h_scroll.saturating_sub(4);
            }
        }
    }

    fn handle_vertical_step_key(&mut self, down: bool, term_size: Rect) {
        if self.state.focused_panel == FocusedPanel::Sidebar {
            if down {
                if self.state.sidebar_selected + 1 < self.state.sidebar_visible_len() {
                    self.state.sidebar_selected += 1;
                }
            } else {
                self.state.sidebar_selected = self.state.sidebar_selected.saturating_sub(1);
            }
            let sidebar_height = self.sidebar_visible_height(term_size.height);
            ensure_sidebar_visible(&mut self.state, sidebar_height);
        } else if down {
            let target = (self.state.scroll as usize).saturating_add(1);
            self.state.scroll = self.clamp_scroll(target, term_size);
        } else {
            self.state.scroll = self.state.scroll.saturating_sub(1);
        }
    }

    fn handle_navigation_action(
        &mut self,
        action: Action,
        visible_height: usize,
        term_size: Rect,
    ) -> bool {
        match action {
            Action::NextFile => self.select_adjacent_file(true, term_size.height),
            Action::PrevFile => self.select_adjacent_file(false, term_size.height),
            Action::NextCommit => {
                if let Some(stacked) = self.state.session.stacked() {
                    if stacked.index < stacked.len().saturating_sub(1) {
                        let next = stacked.index + 1;
                        self.navigate_stacked_commit(next);
                    }
                }
            }
            Action::PrevCommit => {
                if let Some(stacked) = self.state.session.stacked() {
                    if stacked.index > 0 {
                        let prev = stacked.index - 1;
                        self.navigate_stacked_commit(prev);
                    }
                }
            }
            Action::HalfPageDown => {
                let target =
                    (self.state.scroll as usize).saturating_add(visible_height.div_ceil(2));
                self.state.scroll = self.clamp_scroll(target, term_size);
            }
            Action::HalfPageUp => {
                let half_screen = visible_height.div_ceil(2) as u16;
                self.state.scroll = self.state.scroll.saturating_sub(half_screen);
            }
            Action::ScrollDown => self.handle_vertical_step_key(true, term_size),
            Action::ScrollUp => self.handle_vertical_step_key(false, term_size),
            Action::ScrollLeft => self.handle_horizontal_scroll_key(false, term_size.width),
            Action::ScrollRight => self.handle_horizontal_scroll_key(true, term_size.width),
            Action::PageDown => {
                let full_page = visible_height.saturating_sub(2).max(1);
                let target = (self.state.scroll as usize).saturating_add(full_page);
                self.state.scroll = self.clamp_scroll(target, term_size);
            }
            Action::PageUp => {
                let full_page = visible_height.saturating_sub(2).max(1) as u16;
                self.state.scroll = self.state.scroll.saturating_sub(full_page);
            }
            Action::JumpTop => self.jump_to_top(term_size.height),
            Action::JumpBottom => {
                if self.state.focused_panel == FocusedPanel::Sidebar {
                    self.state.sidebar_selected =
                        self.state.sidebar_visible_len().saturating_sub(1);
                    let sidebar_height = self.sidebar_visible_height(term_size.height);
                    ensure_sidebar_visible(&mut self.state, sidebar_height);
                } else {
                    self.state.scroll = self.max_scroll(term_size).min(u16::MAX as usize) as u16;
                }
            }
            Action::NextHunk => self.step_focus(true, term_size),
            Action::PrevHunk => self.step_focus(false, term_size),
            _ => return false,
        }
        true
    }

    fn handle_view_and_search_action(
        &mut self,
        action: Action,
        visible_height: usize,
        term_size: Rect,
    ) -> bool {
        match action {
            Action::FocusSidebar => self.focus_sidebar_panel(term_size),
            Action::FocusDiff => self.state.focused_panel = FocusedPanel::DiffView,
            Action::ToggleSidebar => {
                self.state.show_sidebar = !self.state.show_sidebar;
                if !self.state.show_sidebar {
                    self.state.focused_panel = FocusedPanel::DiffView;
                }
                self.sync_after_layout_change(term_size);
            }
            Action::FilePicker => self.open_file_picker(),
            Action::NewOnly => {
                self.toggle_diff_fullscreen(DiffFullscreen::NewOnly, term_size);
            }
            Action::OldOnly => {
                self.toggle_diff_fullscreen(DiffFullscreen::OldOnly, term_size);
            }
            Action::ToggleLayout => self.toggle_diff_layout(term_size),
            Action::ToggleHunksOnly => {
                let hunks_only = !self.state.session.diff_settings.hunks_only;
                self.state.set_hunks_only(hunks_only, visible_height);
                self.set_notice(if hunks_only {
                    "hunks only"
                } else {
                    "full file"
                });
            }
            Action::ToggleUnviewedOnly => {
                let unviewed_only = !self.state.unviewed_only;
                self.state.set_unviewed_only(unviewed_only);
                let sidebar_height = self.sidebar_visible_height(term_size.height);
                ensure_sidebar_visible(&mut self.state, sidebar_height);
                clamp_sidebar_h_scroll(&mut self.state, term_size.width);
                self.set_notice(if unviewed_only {
                    "unviewed files only"
                } else {
                    "all files"
                });
            }
            Action::ToggleWatch => self.toggle_watching(),
            Action::Search => {
                self.state.session.search_state.start_forward();
            }
            Action::GlobalSearch => {
                self.state.ensure_all_loaded(self.backend);
                let gs = GlobalSearchModalState::new(
                    &self.state.session.file_diffs,
                    self.state.session.diff_settings.tab_width,
                );
                self.active_modal = Some(Modal::global_search("Search", gs));
            }
            Action::NextMatch if self.state.session.search_state.has_query() => {
                self.state.update_search_matches();
                if let Some(line) = self.state.session.search_state.find_next() {
                    self.scroll_to_search_row(line, term_size);
                }
            }
            Action::PrevMatch if self.state.session.search_state.has_query() => {
                self.state.update_search_matches();
                if let Some(line) = self.state.session.search_state.find_prev() {
                    self.scroll_to_search_row(line, term_size);
                }
            }
            _ => return false,
        }
        true
    }

    pub(in crate::ui) fn open_modal_action(&mut self, action: Action) -> bool {
        match action {
            Action::Help => {
                self.active_modal = Some(Modal::keybindings(
                    "Keybindings",
                    self.keymap.help_sections(),
                    help_initial_tab(self.state.focused_panel),
                ));
            }
            Action::ThreadsInbox => {
                if !self.state.session.threads.is_empty() {
                    self.active_modal = Some(Modal::annotations(ThreadsTab::Open, None));
                }
            }
            Action::Compare => self.open_compare_modal(),
            Action::SwitchRepo => {
                if let Some(session) = &self.workspace_session {
                    self.active_modal = Some(Modal::select(
                        PickerKind::Repository,
                        "Repositories",
                        session.picker_items(&self.state.session),
                        session.active(),
                    ));
                }
            }
            Action::ChooseAgent => {
                self.active_modal = Some(agent_picker(&self.agent));
                self.agent.request_candidates();
            }
            _ => return false,
        }
        true
    }

    fn clear_active_transient_state(&mut self) -> bool {
        if self.state.selection.is_active() {
            self.state.clear_selection();
            true
        } else if self.state.session.search_state.has_query() {
            self.state.session.search_state.clear();
            true
        } else {
            false
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent, term_size: Rect) -> LoopAction {
        let visible_height = DiffPaneGeometry::viewport_height_for(
            term_size.height,
            self.state.session.is_stacked(),
        );
        let in_line_select =
            self.state.line_select.is_some() && self.state.focused_panel == FocusedPanel::DiffView;

        if in_line_select && self.handle_line_select_raw_key(key, term_size) {
            self.state.pending_key = None;
            return LoopAction::Continue;
        }

        let Some(action) = self.keymap.resolve(&mut self.state.pending_key, key) else {
            return LoopAction::Continue;
        };

        if in_line_select && self.handle_line_select_action(action, visible_height, term_size) {
            return LoopAction::Continue;
        }

        if self.handle_navigation_action(action, visible_height, term_size)
            || self.handle_view_and_search_action(action, visible_height, term_size)
        {
            return LoopAction::Continue;
        }

        self.dispatch_normal_action(action, key, term_size)
    }

    fn dispatch_normal_action(
        &mut self,
        action: Action,
        key: KeyEvent,
        term_size: Rect,
    ) -> LoopAction {
        if self.open_modal_action(action) {
            return LoopAction::Continue;
        }
        match action {
            Action::Clear => {
                self.clear_active_transient_state();
            }
            Action::Quit => {
                let is_ctrl_c =
                    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
                if !(is_ctrl_c && self.clear_active_transient_state()) {
                    return self.handle_quit_key();
                }
            }
            Action::Open => self.handle_enter_key(term_size),
            Action::ToggleViewed => self.handle_toggle_viewed(term_size),
            Action::LineSelect if self.state.focused_panel == FocusedPanel::DiffView => {
                self.enter_line_select(term_size);
            }
            Action::ToggleHunkViewed => self.toggle_hunk_viewed(term_size),
            Action::Comment => self.handle_comment_key(term_size),
            Action::DiscardDraft if self.state.focused_panel == FocusedPanel::DiffView => {
                self.handle_discard_draft_key();
            }
            Action::ResolveThread => match thread_id_at_cursor(&mut self.state) {
                Some(thread_id) => self.state.toggle_thread_resolved(&thread_id),
                None => self.set_notice("no thread here"),
            },
            Action::Refresh => self.state.session.needs_reload = true,
            Action::SendComments => self.handle_send_key(),
            Action::Copy => self.handle_copy_key(),
            Action::EditFile if !self.state.session.file_diffs.is_empty() => {
                return LoopAction::OpenExternalEditor;
            }
            Action::OpenInBrowser => self.open_current_file_in_pr(),
            _ => {}
        }

        LoopAction::Continue
    }

    pub(super) fn scroll_to_hunk_row(&mut self, row: usize, term_size: Rect) {
        let current = self.state.scroll as usize;
        if let Some(target) = self.diff_viewport(term_size).scroll_to_hunk(row, current) {
            self.state.scroll = target.min(u16::MAX as usize) as u16;
        }
    }

    pub(super) fn scroll_to_search_row(&mut self, row: usize, term_size: Rect) {
        let current = self.state.scroll as usize;
        if let Some(target) = self
            .diff_viewport(term_size)
            .scroll_to_search_match(row, current)
        {
            self.state.scroll = target.min(u16::MAX as usize) as u16;
        }
    }

    fn jump_to_top(&mut self, term_height: u16) {
        if self.state.focused_panel == FocusedPanel::Sidebar {
            self.state.sidebar_selected = 0;
            let sidebar_height = self.sidebar_visible_height(term_height);
            ensure_sidebar_visible(&mut self.state, sidebar_height);
        } else {
            self.state.scroll = 0;
        }
    }

    fn select_adjacent_file(&mut self, forward: bool, term_height: u16) {
        if self.state.session.file_diffs.is_empty() || self.state.sidebar_visible.is_empty() {
            return;
        }
        let anchor_item_idx = if self
            .state
            .sidebar_visible_index_for_file(self.state.current_file)
            .is_some()
        {
            self.state
                .sidebar_visible
                .get(self.state.sidebar_selected)
                .copied()
        } else {
            self.state
                .sidebar_item_index_for_file(self.state.current_file)
        };
        let Some(anchor_item_idx) = anchor_item_idx else {
            return;
        };
        let visible_files =
            self.state
                .sidebar_visible
                .iter()
                .enumerate()
                .filter_map(
                    |(vis_idx, &item_idx)| match &self.state.sidebar_items[item_idx] {
                        SidebarItem::File { file_index, .. } => {
                            Some((vis_idx, item_idx, *file_index))
                        }
                        SidebarItem::Directory { .. } => None,
                    },
                );
        let found = if forward {
            visible_files
                .filter(|&(_, item_idx, _)| item_idx > anchor_item_idx)
                .map(|(vis_idx, _, file_index)| (vis_idx, file_index))
                .next()
        } else {
            visible_files
                .filter(|&(_, item_idx, _)| item_idx < anchor_item_idx)
                .map(|(vis_idx, _, file_index)| (vis_idx, file_index))
                .next_back()
        };
        if let Some((visible_idx, file_index)) = found {
            self.state.sidebar_selected = visible_idx;
            self.state.select_file_loaded(file_index, self.backend);
            let sidebar_height = self.sidebar_visible_height(term_height);
            ensure_sidebar_visible(&mut self.state, sidebar_height);
        }
    }

    fn step_focus(&mut self, forward: bool, term_size: Rect) {
        if self.state.session.file_diffs.is_empty() {
            return;
        }
        self.state.clear_selection();
        let stops = self.state.get_nav_stops();
        if stops.is_empty() {
            return;
        }

        let target_idx = if let Some(cur) = self
            .state
            .diff_focus
            .as_ref()
            .and_then(|focus| stops.iter().position(|stop| &stop.focus == focus))
        {
            if forward {
                cur.saturating_add(1).min(stops.len() - 1)
            } else {
                cur.saturating_sub(1)
            }
        } else if let Some(pos) = self
            .state
            .focused_thread_id()
            .and_then(|id| self.state.thread_order_key(id))
        {
            if forward {
                stops
                    .iter()
                    .position(|stop| stop.order_key() > pos)
                    .unwrap_or(stops.len() - 1)
            } else {
                stops
                    .iter()
                    .rposition(|stop| stop.order_key() < pos)
                    .unwrap_or(0)
            }
        } else if forward {
            let scroll = self.state.scroll as usize;
            stops
                .iter()
                .position(|stop| stop.anchor_row.unwrap_or(0) >= scroll)
                .unwrap_or(0)
        } else {
            let scroll = self.state.scroll as usize;
            stops
                .iter()
                .rposition(|stop| {
                    stop.anchor_row
                        .map_or(scroll > 0, |row| row < scroll.saturating_sub(5))
                })
                .unwrap_or(stops.len() - 1)
        };

        let chosen = stops[target_idx].clone();
        self.state.diff_focus = Some(chosen.focus.clone());
        match chosen.focus {
            DiffFocus::Hunk(_) => {
                if let Some(hunk_row) = chosen.anchor_row {
                    self.scroll_to_hunk_row(hunk_row, term_size);
                }
            }
            DiffFocus::Thread(ref thread_id) => {
                let current = self.state.scroll as usize;
                if let Some(target) = self
                    .diff_viewport(term_size)
                    .scroll_to_thread(thread_id, current)
                {
                    self.state.scroll = target.min(u16::MAX as usize) as u16;
                }
            }
        }
    }

    pub fn set_notice(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), Instant::now()));
    }
}

fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    std::process::Command::new("open").arg(url).spawn()?;
    #[cfg(target_os = "linux")]
    std::process::Command::new("xdg-open").arg(url).spawn()?;
    #[cfg(target_os = "windows")]
    std::process::Command::new("cmd")
        .args(["/C", "start", url])
        .spawn()?;
    Ok(())
}

fn generate_file_anchor(filename: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(filename.as_bytes());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::editor_words;

    #[test]
    fn test_an_editor_value_is_split_into_its_program_and_arguments() {
        assert_eq!(editor_words("hx"), ["hx"]);
        assert_eq!(editor_words("code --wait"), ["code", "--wait"]);
        assert_eq!(
            editor_words("'/opt/My Editor/bin/edit' -w"),
            ["/opt/My Editor/bin/edit", "-w"]
        );
        assert_eq!(editor_words("it's"), ["it's"]);
    }

    #[test]
    fn test_generate_file_anchor_produces_lowercase_sha256_hex() {
        assert_eq!(
            generate_file_anchor(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
