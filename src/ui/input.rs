use std::fmt::Write;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::layout::Rect;

use crate::diff::github::{mark_file_as_viewed_async, unmark_file_as_viewed_async};
use crate::diff::watcher::setup_watcher;
use crate::diff::{
    hunk_comment_lines, hunk_lines_on, resolve_stacked_entries, DiffFullscreen, DiffLine, DiffSide,
};
use crate::review::{AnnotationTarget, CommentState, Thread};
use crate::ui::coordinates::{extract_selected_text, SelectionMode};
use crate::ui::editor::{AnnotationEditor, AnnotationEditorResult};
use crate::ui::keybindings::{help_initial_tab, Action};
use crate::ui::state::{
    is_child_path, AppState, DiffFocus, FocusedPanel, HunkThreads, SidebarItem,
};
use crate::ui::text::{count_of, erase_word_backward};
use crate::ui::views::{
    ordered_threads_for_tab, CompareModalInput, ConfirmAction, DiffPaneGeometry, DiffViewport,
    FilePickerItem, GlobalSearchModalState, Modal, ModalContent, ModalResult, PickerKind,
    ThreadsTab,
};
use crate::ui::{agent_picker, inline_editor_for, App, LoopAction};

fn lines_are_selected(state: &AppState) -> bool {
    state.selection.is_active() && !matches!(state.selection.mode, SelectionMode::None)
}

pub(super) fn ensure_sidebar_visible(state: &mut AppState, visible_height: usize) {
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
    let diff = &state.session.file_diffs[state.current_file];
    if diff.is_binary {
        return 0;
    }

    let effective_fullscreen = diff.effective_fullscreen(state.diff_fullscreen);
    let geometry = DiffPaneGeometry::calculate(
        Rect::new(0, 0, term_width, 10),
        state.session.is_stacked(),
        state.show_sidebar,
        effective_fullscreen,
    );

    state.ensure_cache();
    let (max_old, max_new) = state.max_line_widths();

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

pub(super) fn clamp_h_scroll(state: &mut AppState, term_width: u16) {
    let max = max_h_scroll(state, term_width);
    if state.h_scroll > max {
        state.h_scroll = max;
    }
}

fn max_sidebar_h_scroll(state: &AppState, term_width: u16) -> u16 {
    if !state.show_sidebar {
        return 0;
    }
    let sidebar_width = DiffPaneGeometry::sidebar_width_for(term_width, true) as usize;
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

pub(super) fn clamp_sidebar_h_scroll(state: &mut AppState, term_width: u16) {
    let max = max_sidebar_h_scroll(state, term_width);
    if state.sidebar_h_scroll > max {
        state.sidebar_h_scroll = max;
    }
}

fn find_sbs_index_for_line(
    side_by_side: &[DiffLine],
    side: DiffSide,
    line_num: usize,
) -> Option<usize> {
    side_by_side
        .iter()
        .position(|dl| dl.line_number(side) == Some(line_num))
}

pub fn target_at_cursor(state: &mut AppState) -> Option<(String, AnnotationTarget)> {
    let filename = state
        .session
        .file_diffs
        .get(state.current_file)?
        .filename
        .clone();

    if lines_are_selected(state) {
        let side = state.selection.side?;
        let sel_start = state.selection.anchor.line.min(state.selection.head.line);
        let sel_end = state.selection.anchor.line.max(state.selection.head.line);

        state.ensure_cache();
        let sbs = state.side_by_side_ref();
        let mut line_numbers = (sel_start..=sel_end)
            .filter_map(|idx| sbs.get(idx).and_then(|dl| dl.line_number(side)));
        let start_line = line_numbers.next()?;
        let end_line = line_numbers.next_back().unwrap_or(start_line);
        return Some((
            filename,
            AnnotationTarget::LineRange {
                side,
                start_line,
                end_line,
            },
        ));
    }

    if let Some(thread_id) = state.focused_thread_id() {
        if let Some(thread) = state.session.thread_by_id(thread_id) {
            if thread.filename == filename {
                return Some((filename, thread.target.clone()));
            }
        }
    }

    let Some(hunk_index) = state.focused_hunk() else {
        return Some((filename, AnnotationTarget::File));
    };

    state.ensure_cache();
    let hunk_start = state.hunks_ref().get(hunk_index).copied().unwrap_or(0);
    let (side, start_line, end_line) =
        hunk_comment_lines(state.side_by_side_ref(), hunk_start, state.diff_fullscreen)
            .unwrap_or((DiffSide::New, 1, 1));
    Some((
        filename,
        AnnotationTarget::LineRange {
            side,
            start_line,
            end_line,
        },
    ))
}

pub fn thread_at_cursor<'a>(
    state: &'a AppState,
    filename: &str,
    target: &AnnotationTarget,
    or_resolved: bool,
) -> Option<&'a Thread> {
    if lines_are_selected(state) {
        return state.session.thread_at(filename, target, or_resolved);
    }

    match state.diff_focus.as_ref() {
        Some(DiffFocus::Thread(thread_id)) => state
            .session
            .thread_by_id(thread_id)
            .filter(|t| t.filename == filename),
        Some(DiffFocus::Hunk(hunk_idx)) => match state.hunk_threads(*hunk_idx) {
            HunkThreads::Linked(thread) => Some(thread),
            HunkThreads::Multiple => None,
            HunkThreads::None => {
                if !or_resolved {
                    return None;
                }
                if let Some(thread) = state.session.thread_at(filename, target, true) {
                    return Some(thread);
                }
                let AnnotationTarget::LineRange { side, .. } = target else {
                    return None;
                };
                let hunk_start = *state.hunks_ref().get(*hunk_idx)?;
                let other_side = side.other();
                let (start_line, end_line) =
                    hunk_lines_on(state.side_by_side_ref(), hunk_start, other_side)?;
                let other_side_of_hunk = AnnotationTarget::LineRange {
                    side: other_side,
                    start_line,
                    end_line,
                };
                state.session.thread_at(filename, &other_side_of_hunk, true)
            }
        },
        None => None,
    }
}

pub fn thread_id_at_cursor(state: &mut AppState) -> Option<String> {
    target_at_cursor(state).and_then(|(filename, target)| {
        thread_at_cursor(state, &filename, &target, true).map(|thread| thread.id.clone())
    })
}

pub fn show_thread(state: &mut AppState, thread_id: &str) -> bool {
    let Some(thread) = state.session.thread_by_id(thread_id) else {
        return false;
    };
    let filename = thread.filename.clone();
    let target = thread.target.clone();
    let Some(file_index) = state
        .session
        .file_diffs
        .iter()
        .position(|f| f.filename == filename)
    else {
        return false;
    };
    state.select_file(file_index);
    state.ensure_cache();

    match target {
        AnnotationTarget::File => {
            state.scroll = 0;
        }
        AnnotationTarget::LineRange {
            side, start_line, ..
        } => {
            if let Some(first_row) =
                find_sbs_index_for_line(state.side_by_side_ref(), side, start_line)
            {
                state.scroll = first_row as u16;
            }
        }
    }
    if let Some(focus) = state.focus_for_thread(thread_id) {
        state.diff_focus = Some(focus);
    }
    true
}

fn save_comment(
    state: &mut AppState,
    editor: &AnnotationEditor,
    comment_state: CommentState,
) -> Option<(String, String)> {
    let body = editor.content();
    match (&editor.thread_id, &editor.comment_id) {
        (Some(thread_id), Some(comment_id)) => {
            state
                .session
                .update_comment(thread_id, comment_id, &body, comment_state);
            Some((thread_id.clone(), comment_id.clone()))
        }
        (Some(thread_id), None) => state
            .add_reply_with_state(thread_id, body, comment_state)
            .map(|comment_id| (thread_id.clone(), comment_id)),
        (None, _) => Some(state.add_thread_with_state(
            editor.filename.clone(),
            editor.target.clone(),
            body,
            comment_state,
        )),
    }
}

fn remove_edited_comment(state: &mut AppState, editor: &AnnotationEditor) {
    if let (Some(thread_id), Some(comment_id)) = (&editor.thread_id, &editor.comment_id) {
        state.remove_comment(thread_id, comment_id);
    }
}

pub fn dismiss_modal(state: &AppState, active_modal: &mut Option<Modal>) {
    let reopen = match active_modal.as_ref() {
        Some(Modal {
            content: ModalContent::ThreadView(view),
        }) if !state.session.threads.is_empty() => {
            view.return_to_tab.map(|tab| (tab, view.thread_id.clone()))
        }
        _ => None,
    };
    *active_modal = reopen.map(|(tab, id)| Modal::annotations(tab, Some(id)));
}

impl App<'_> {
    pub(super) fn dismiss_editor_on_outside_click(
        &mut self,
        column: u16,
        row: u16,
        term_size: Rect,
    ) {
        if !self.hit_map.is_in_editor(column, row) {
            if let Some(result) = self
                .annotation_editor
                .as_ref()
                .map(AnnotationEditor::dismiss)
            {
                self.apply_editor_result(result, term_size);
            }
        }
    }

    fn apply_editor_result(&mut self, result: AnnotationEditorResult, term_size: Rect) {
        match result {
            AnnotationEditorResult::Continue => {
                self.ensure_editor_visible(term_size);
            }
            result @ (AnnotationEditorResult::Send
            | AnnotationEditorResult::Queue
            | AnnotationEditorResult::Draft) => {
                let Some(editor) = self.annotation_editor.take() else {
                    return;
                };
                let comment_state = if matches!(result, AnnotationEditorResult::Draft) {
                    CommentState::Draft
                } else {
                    CommentState::Queued
                };
                let is_new_thread = editor.thread_id.is_none();
                let saved = save_comment(&mut self.state, &editor, comment_state);
                if let Some(ref mut modal) = self.active_modal {
                    modal.pin_thread_to_bottom();
                } else if is_new_thread {
                    if let Some((ref thread_id, _)) = saved {
                        self.focus_saved_thread(thread_id);
                    }
                }
                let message = match saved {
                    None => "the thread no longer exists".to_string(),
                    Some(_) if matches!(result, AnnotationEditorResult::Draft) => {
                        "draft saved".to_string()
                    }
                    Some(_) if matches!(result, AnnotationEditorResult::Queue) => {
                        "comment queued".to_string()
                    }
                    Some(_) if !self.agent.is_attached() => {
                        "no agent attached: comment queued".to_string()
                    }
                    Some((thread_id, comment_id)) => self
                        .send_queued(Some((&thread_id, &comment_id)))
                        .unwrap_or_else(|error| error),
                };
                self.set_notice(message);
            }
            AnnotationEditorResult::Delete => {
                if let Some(editor) = self.annotation_editor.take() {
                    remove_edited_comment(&mut self.state, &editor);
                }
            }
            AnnotationEditorResult::Cancel => {
                self.annotation_editor = None;
            }
        }
    }
    fn inline_editor(&self) -> Option<&AnnotationEditor> {
        inline_editor_for(self.active_modal.as_ref(), self.annotation_editor.as_ref())
    }

    fn sidebar_visible_height(&self, term_height: u16) -> usize {
        DiffPaneGeometry::sidebar_visible_height_for(term_height, self.state.session.is_stacked())
    }

    pub(super) fn diff_viewport(&mut self, term_size: Rect) -> DiffViewport<'_> {
        self.state.ensure_cache();
        let editor = inline_editor_for(self.active_modal.as_ref(), self.annotation_editor.as_ref());
        DiffViewport::new(&self.state, editor, term_size, &mut self.overlay_cache)
    }

    fn max_scroll(&mut self, term_size: Rect) -> usize {
        self.diff_viewport(term_size).max_scroll()
    }

    pub(super) fn clamp_scroll(&mut self, target: usize, term_size: Rect) -> u16 {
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

    fn ensure_editor_visible(&mut self, term_size: Rect) {
        if self.inline_editor().is_none() {
            return;
        }
        let current = self.state.scroll as usize;
        if let Some(target) = self.diff_viewport(term_size).scroll_to_editor(current) {
            self.state.scroll = target.min(u16::MAX as usize) as u16;
        }
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers pass owned crossterm::event::Event dequeued from the event loop"
    )]
    pub fn handle_event(&mut self, event: Event, term_size: Rect) -> LoopAction {
        match event {
            Event::Resize(width, height) => {
                self.ensure_editor_visible(Rect::new(0, 0, width, height));
                self.dirty = true;
                LoopAction::Continue
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                self.dirty = true;
                if self.state.session.search_state.is_active() {
                    self.handle_search_key(key, term_size);
                    LoopAction::Continue
                } else if self.annotation_editor.is_some()
                    && self.active_modal.as_ref().is_none_or(Modal::is_thread_view)
                {
                    self.handle_editor_key(key, term_size);
                    LoopAction::Continue
                } else if self.active_modal.is_some() {
                    self.handle_modal_key(key, term_size)
                } else {
                    self.handle_normal_key(key, term_size)
                }
            }
            Event::Mouse(mouse) => {
                if !matches!(mouse.kind, MouseEventKind::Moved) {
                    self.dirty = true;
                    self.handle_mouse(mouse, term_size);
                }
                LoopAction::Continue
            }
            _ => LoopAction::Continue,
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

    fn handle_editor_key(&mut self, key: KeyEvent, term_size: Rect) {
        let Some(result) = self
            .annotation_editor
            .as_mut()
            .map(|editor| editor.handle_input(key))
        else {
            return;
        };
        self.apply_editor_result(result, term_size);
    }

    fn focus_saved_thread(&mut self, thread_id: &str) {
        self.state.ensure_cache();
        if let Some(focus) = self.state.focus_for_thread(thread_id) {
            self.state.diff_focus = Some(focus);
        }
    }

    fn handle_picker_selection(
        &mut self,
        kind: PickerKind,
        selected_index: usize,
        term_size: Rect,
    ) -> LoopAction {
        match kind {
            PickerKind::Repository => {
                self.switch_workspace_repository(selected_index, term_size);
            }
            PickerKind::Agent => {
                let target = selected_index
                    .checked_sub(1)
                    .and_then(|idx| self.agent.known_candidates().get(idx).cloned());
                self.agent.set_target(target);
            }
            PickerKind::Quit => match selected_index {
                0 if self.agent.is_attached() => match self.send_queued(None) {
                    Ok(_) => return LoopAction::Quit,
                    Err(error) => {
                        self.active_modal = Some(Modal::info("Not sent", error));
                    }
                },
                0 => {
                    self.send_annotations_on_exit = true;
                    return LoopAction::Quit;
                }
                1 => return LoopAction::Quit,
                _ => {}
            },
        }
        LoopAction::Continue
    }

    fn switch_workspace_repository(&mut self, selected_index: usize, term_size: Rect) {
        let Some(session) = self.workspace_session.as_mut() else {
            return;
        };
        if selected_index == session.active() {
            return;
        }
        match session.switch_to(selected_index, &mut self.state.session) {
            Ok(repository_backend) => {
                self.backend = repository_backend;
                self.state.sync_after_session_swap(self.backend);
                self.pending_watch_event = None;
                let watcher = self
                    .state
                    .session
                    .watching
                    .then(|| setup_watcher(self.backend.watch_spec()))
                    .flatten();
                self.state.session.watching = watcher.is_some();
                (self.watch_handle, self.watch_rx) = watcher.unzip();
                let sidebar_height = self.sidebar_visible_height(term_size.height);
                ensure_sidebar_visible(&mut self.state, sidebar_height);
                clamp_sidebar_h_scroll(&mut self.state, term_size.width);
                self.start_stats_job();
            }
            Err(error) => {
                self.active_modal = Some(Modal::info("Cannot open repository", error));
            }
        }
    }

    fn jump_to_search_line(
        &mut self,
        file_index: usize,
        line_no: usize,
        side: DiffSide,
        term_size: Rect,
    ) {
        self.focus_file_in_sidebar(file_index, term_size.height);
        self.state.ensure_cache();
        let mut row = find_sbs_index_for_line(self.state.side_by_side_ref(), side, line_no);
        if row.is_none() && self.state.session.diff_settings.hunks_only {
            self.state.set_hunks_only(false, 0);
            row = find_sbs_index_for_line(self.state.side_by_side_ref(), side, line_no);
            self.set_notice("full file: the match is outside the hunks");
        }
        if let Some(target_row) = row {
            self.scroll_to_search_row(target_row, term_size);
        } else {
            self.state.scroll = 0;
        }
        self.active_modal = None;
    }

    pub(super) fn open_thread_view(
        &mut self,
        thread_id: String,
        return_to_tab: Option<ThreadsTab>,
    ) {
        let unread_queue = if return_to_tab == Some(ThreadsTab::Unread) {
            ordered_threads_for_tab(&self.state.session.threads, ThreadsTab::Unread)
                .into_iter()
                .map(|thread| thread.id.clone())
                .collect()
        } else {
            Vec::new()
        };
        self.open_thread_view_with_queue(thread_id, return_to_tab, unread_queue);
    }

    fn open_thread_view_with_queue(
        &mut self,
        thread_id: String,
        return_to_tab: Option<ThreadsTab>,
        unread_queue: Vec<String>,
    ) {
        if self.state.session.thread_by_id(&thread_id).is_none() {
            return;
        }
        self.state.session.mark_thread_read(&thread_id);
        self.active_modal = Some(
            Modal::thread_view(
                thread_id,
                self.state.session.diff_settings.tab_width,
                &self.state.ui_settings,
                return_to_tab,
            )
            .with_unread_queue(unread_queue),
        );
    }

    fn switch_thread_view(&mut self, current_id: &str, forward: bool) {
        let (return_to_tab, prior_queue) = match self.active_modal.as_ref() {
            Some(Modal {
                content: ModalContent::ThreadView(view),
            }) => (view.return_to_tab, view.unread_queue.clone()),
            _ => (None, Vec::new()),
        };
        let (listed, next_queue) = if return_to_tab == Some(ThreadsTab::Unread) {
            let ids: Vec<String> =
                ordered_threads_for_tab(&self.state.session.threads, ThreadsTab::Open)
                    .into_iter()
                    .filter(|thread| {
                        thread.has_unread() || prior_queue.iter().any(|id| id == &thread.id)
                    })
                    .map(|thread| thread.id.clone())
                    .collect();
            (ids.clone(), ids)
        } else {
            let list_tab = match return_to_tab {
                Some(ThreadsTab::Resolved) => ThreadsTab::Resolved,
                _ => ThreadsTab::Open,
            };
            let ids = ordered_threads_for_tab(&self.state.session.threads, list_tab)
                .into_iter()
                .map(|thread| thread.id.clone())
                .collect();
            (ids, Vec::new())
        };
        if listed.is_empty() || (listed.len() == 1 && listed[0] == current_id) {
            return;
        }
        let next_idx = match listed.iter().position(|id| id == current_id) {
            Some(idx) if forward => (idx + 1) % listed.len(),
            Some(idx) => (idx + listed.len() - 1) % listed.len(),
            None => 0,
        };
        self.open_thread_view_with_queue(listed[next_idx].clone(), return_to_tab, next_queue);
    }

    fn handle_modal_key(&mut self, key: KeyEvent, term_size: Rect) -> LoopAction {
        let term_height = term_size.height;
        let Some(result) = self
            .active_modal
            .as_mut()
            .and_then(|modal| modal.handle_input(key, term_height, &self.state.session.threads))
        else {
            return LoopAction::Continue;
        };

        match result {
            ModalResult::FileSelected(file_index) => {
                self.focus_file_in_sidebar(file_index, term_height);
                self.active_modal = None;
            }
            ModalResult::AnnotationOpen { annotation_id, tab } => {
                self.open_thread_view(annotation_id, Some(tab));
            }
            ModalResult::AnnotationJump { annotation_id } => {
                self.state
                    .ensure_thread_file_loaded(&annotation_id, self.backend);
                show_thread(&mut self.state, &annotation_id);
                self.active_modal = None;
            }
            ModalResult::AnnotationDelete { annotation_id } => {
                self.state.remove_thread(&annotation_id);
                if self.state.session.threads.is_empty() {
                    self.active_modal = None;
                }
            }
            ModalResult::AnnotationToggleResolved { annotation_id } => {
                self.state.toggle_thread_resolved(&annotation_id);
            }
            ModalResult::AnnotationToggleRead { annotation_id } => {
                self.state.session.toggle_thread_read(&annotation_id);
            }
            ModalResult::ThreadReply { thread_id } => {
                if let Some(thread) = self.state.session.thread_by_id(&thread_id) {
                    self.annotation_editor = Some(AnnotationEditor::for_thread(thread));
                }
            }
            ModalResult::ThreadToggleResolved { thread_id } => {
                self.state.toggle_thread_resolved(&thread_id);
            }
            ModalResult::ThreadSwitch { thread_id, forward } => {
                self.switch_thread_view(&thread_id, forward);
            }
            ModalResult::Confirmed(ConfirmAction::ExportQueuedOnExit) => {
                self.send_annotations_on_exit = true;
                return LoopAction::Quit;
            }
            ModalResult::JumpToLine {
                file_index,
                line_no,
                side,
            } => {
                self.jump_to_search_line(file_index, line_no, side, term_size);
            }
            ModalResult::Selected { kind, index } => {
                self.active_modal = None;
                return self.handle_picker_selection(kind, index, term_size);
            }
            ModalResult::CompareSelect { reference } => {
                let result = self.apply_compare_reference(reference);
                self.finish_compare_modal_action(result, term_size);
            }
            ModalResult::CompareCommit { index } => {
                let result = self.apply_commit_selection(index);
                self.finish_compare_modal_action(result, term_size);
            }
            ModalResult::Dismissed => {
                dismiss_modal(&self.state, &mut self.active_modal);
            }
        }
        LoopAction::Continue
    }

    pub(super) fn navigate_stacked_commit(&mut self, new_index: usize) -> bool {
        if !self.state.session.set_stacked_index(new_index) {
            return false;
        }
        self.pending_watch_event = None;
        self.reload_diff(None, false).is_ok()
    }

    fn finish_compare_modal_action(&mut self, result: Result<(), String>, term_size: Rect) {
        match result {
            Ok(()) => {
                self.active_modal = None;
                let sidebar_height = self.sidebar_visible_height(term_size.height);
                ensure_sidebar_visible(&mut self.state, sidebar_height);
                clamp_sidebar_h_scroll(&mut self.state, term_size.width);
            }
            Err(error) => {
                if let Some(modal) = self.active_modal.as_mut() {
                    modal.set_compare_error(error);
                }
            }
        }
    }

    fn open_compare_modal(&mut self) {
        if self.state.session.is_pr() {
            self.set_notice("compare is unavailable in PR mode");
            return;
        }
        self.backend.refresh();
        let branches = self.backend.list_branches().unwrap_or_default();
        let default_base = self.backend.default_base_branch();
        let (reference, file_filter) = self
            .state
            .session
            .vcs_query()
            .map(|query| (query.reference.as_ref(), query.file_filter.as_deref()))
            .unwrap_or_default();
        let commits =
            resolve_stacked_entries(reference, file_filter, self.backend).unwrap_or_default();
        let stacked = self.state.session.stacked();
        self.active_modal = Some(Modal::compare(CompareModalInput {
            current_reference: reference,
            stacked_mode: stacked.is_some(),
            current_commit_index: stacked.map_or(0, |s| s.index),
            working_copy_spec_label: self.backend.working_copy_spec_label(),
            branches,
            default_base,
            commits,
        }));
    }

    fn focus_file_in_sidebar(&mut self, file_index: usize, term_height: u16) {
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

    fn handle_quit_key(&mut self) -> LoopAction {
        let queued = self.queued_total();
        if queued == 0 {
            return LoopAction::Quit;
        }
        let queued_comments = count_of(queued, "queued comment");
        let send_and_exit = if self.agent.is_attached() {
            format!("Send {queued_comments} to the agent and exit")
        } else {
            format!("Write {queued_comments} to stdout and exit")
        };
        self.active_modal = Some(Modal::select(
            PickerKind::Quit,
            "Queued comments",
            vec![
                send_and_exit,
                "Exit and keep them queued".to_string(),
                "Cancel".to_string(),
            ],
            0,
        ));
        LoopAction::Continue
    }

    fn focus_sidebar_panel(&mut self) {
        self.state.focused_panel = FocusedPanel::Sidebar;
        self.state.show_sidebar = true;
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

    fn open_file_picker(&mut self) {
        if self.state.session.file_diffs.is_empty() {
            return;
        }
        let items: Vec<FilePickerItem> = self
            .state
            .session
            .file_diffs
            .iter()
            .enumerate()
            .map(|(i, diff)| FilePickerItem {
                name: diff.filename.clone(),
                file_index: i,
                status: diff.status,
                viewed: self.state.session.viewed_files.contains(&i),
            })
            .collect();
        self.active_modal = Some(Modal::file_picker("Find File", items));
    }

    fn toggle_diff_fullscreen(&mut self, target: DiffFullscreen) {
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
        self.state.diff_fullscreen = if self.state.diff_fullscreen == target {
            DiffFullscreen::None
        } else {
            target
        };
        if self.state.diff_fullscreen == target && self.state.selection.side == Some(hidden_side) {
            self.state.clear_selection();
        }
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

    fn handle_comment_key(&mut self, term_size: Rect) {
        let had_selection = lines_are_selected(&self.state);
        if let Some((filename, target)) = target_at_cursor(&mut self.state) {
            self.annotation_editor = Some(
                match thread_at_cursor(&self.state, &filename, &target, false) {
                    Some(thread) => AnnotationEditor::for_thread(thread),
                    None => AnnotationEditor::new(filename, target),
                },
            );
        }
        if had_selection {
            self.state.clear_selection();
        }
        self.ensure_editor_visible(term_size);
    }

    fn handle_discard_draft_key(&mut self) {
        let draft_target = thread_id_at_cursor(&mut self.state).and_then(|thread_id| {
            let thread = self.state.session.thread_by_id(&thread_id)?;
            (!thread.resolved)
                .then(|| thread.draft_comment().map(|c| (thread_id, c.id.clone())))
                .flatten()
        });
        match draft_target {
            Some((thread_id, comment_id)) => {
                self.state.remove_comment(&thread_id, &comment_id);
                self.set_notice("draft discarded");
            }
            None => self.set_notice("no draft here"),
        }
    }

    fn handle_send_key(&mut self) {
        let queued = self.queued_total();
        if queued == 0 {
            let drafts = self.draft_total();
            if drafts > 0 {
                self.set_notice(format!(
                    "no queued comments ({})",
                    count_of(drafts, "draft")
                ));
            } else {
                self.set_notice("no queued comments");
            }
        } else if self.agent.is_attached() {
            let message = self.send_queued(None).unwrap_or_else(|error| error);
            self.set_notice(message);
        } else {
            let msg = format!(
                "No agent is attached. Exit lumiere and write {} to stdout?\n\n\
                 Use this to pipe feedback back to a coding agent.",
                count_of(queued, "queued comment"),
            );
            self.active_modal = Some(Modal::confirm(
                ConfirmAction::ExportQueuedOnExit,
                "Send comments",
                msg,
            ));
        }
    }

    fn handle_copy_key(&mut self) {
        if self.state.session.file_diffs.is_empty() {
            return;
        }
        if self.state.selection.is_active() {
            self.state.ensure_cache();
            if let Some(text) =
                extract_selected_text(&self.state.selection, self.state.side_by_side_ref())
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
            Action::FocusSidebar => self.focus_sidebar_panel(),
            Action::FocusDiff => self.state.focused_panel = FocusedPanel::DiffView,
            Action::ToggleSidebar => {
                self.state.show_sidebar = !self.state.show_sidebar;
                if !self.state.show_sidebar {
                    self.state.focused_panel = FocusedPanel::DiffView;
                }
            }
            Action::FilePicker => self.open_file_picker(),
            Action::NewOnly => self.toggle_diff_fullscreen(DiffFullscreen::NewOnly),
            Action::OldOnly => self.toggle_diff_fullscreen(DiffFullscreen::OldOnly),
            Action::SideBySide => {
                self.state.diff_fullscreen = DiffFullscreen::None;
            }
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
            Action::Help => {
                self.active_modal = Some(Modal::keybindings(
                    "Keybindings",
                    self.keymap.help_sections(),
                    help_initial_tab(self.state.focused_panel),
                ));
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
            Action::ThreadsInbox if !self.state.session.threads.is_empty() => {
                self.active_modal = Some(Modal::annotations(ThreadsTab::Open, None));
            }
            Action::Refresh => self.state.session.needs_reload = true,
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

    fn scroll_to_hunk_row(&mut self, row: usize, term_size: Rect) {
        let current = self.state.scroll as usize;
        if let Some(target) = self.diff_viewport(term_size).scroll_to_hunk(row, current) {
            self.state.scroll = target.min(u16::MAX as usize) as u16;
        }
    }

    fn scroll_to_search_row(&mut self, row: usize, term_size: Rect) {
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

    fn handle_toggle_viewed(&mut self, term_size: Rect) {
        if self.state.session.file_diffs.is_empty() {
            return;
        }
        let sidebar_visible_height = self.sidebar_visible_height(term_size.height);
        if self.state.focused_panel == FocusedPanel::Sidebar {
            let prev_selected = self.state.sidebar_selected;
            let Some(&prev_item_idx) = self.state.sidebar_visible.get(prev_selected) else {
                return;
            };
            let selected = self.state.sidebar_items[prev_item_idx].clone();
            match selected {
                SidebarItem::File { file_index, .. } => {
                    let filename = self.state.session.file_diffs[file_index].filename.clone();
                    let now_viewed = !self.state.session.viewed_files.contains(&file_index);
                    self.state
                        .set_files_viewed(&[file_index], now_viewed, Some(self.backend));
                    self.sync_pr_file_viewed(&filename, now_viewed);
                }
                SidebarItem::Directory { path, .. } => {
                    let child_indices: Vec<usize> = self
                        .state
                        .sidebar_items
                        .iter()
                        .filter_map(|item| match item {
                            SidebarItem::File {
                                path: file_path,
                                file_index,
                                ..
                            } if is_child_path(file_path, &path) => Some(*file_index),
                            _ => None,
                        })
                        .collect();
                    let all_viewed = child_indices
                        .iter()
                        .all(|i| self.state.session.viewed_files.contains(i));
                    let now_viewed = !all_viewed;
                    self.state
                        .set_files_viewed(&child_indices, now_viewed, Some(self.backend));
                    for &idx in &child_indices {
                        let filename = self.state.session.file_diffs[idx].filename.clone();
                        self.sync_pr_file_viewed(&filename, now_viewed);
                    }
                }
            }
            if self.state.unviewed_only && !self.state.sidebar_visible.is_empty() {
                self.state.sidebar_selected = self
                    .state
                    .sidebar_visible
                    .iter()
                    .position(|&idx| idx >= prev_item_idx)
                    .unwrap_or(self.state.sidebar_visible.len() - 1);
                ensure_sidebar_visible(&mut self.state, sidebar_visible_height);
            }
        } else {
            let current_file = self.state.current_file;
            let filename = self.state.session.file_diffs[current_file].filename.clone();
            let now_viewed = !self.state.session.viewed_files.contains(&current_file);
            let next_unviewed = if now_viewed {
                self.next_unviewed_file(current_file)
            } else {
                None
            };
            self.state
                .set_files_viewed(&[current_file], now_viewed, Some(self.backend));
            if let Some(file_idx) = next_unviewed {
                self.state.select_file_loaded(file_idx, self.backend);
                if let Some(idx) = self.state.sidebar_visible_index_for_file(file_idx) {
                    self.state.sidebar_selected = idx;
                    ensure_sidebar_visible(&mut self.state, sidebar_visible_height);
                }
            } else if !now_viewed {
                if let Some(idx) = self.state.sidebar_visible_index_for_file(current_file) {
                    self.state.sidebar_selected = idx;
                    ensure_sidebar_visible(&mut self.state, sidebar_visible_height);
                }
            }
            self.sync_pr_file_viewed(&filename, now_viewed);
        }
        if self.state.unviewed_only {
            clamp_sidebar_h_scroll(&mut self.state, term_size.width);
        }
    }

    fn next_unviewed_file(&self, current_file: usize) -> Option<usize> {
        if self.state.sidebar_visible.is_empty() {
            return None;
        }
        ((self.state.sidebar_selected + 1)..self.state.sidebar_visible_len())
            .chain(0..=self.state.sidebar_selected)
            .find_map(|visible_idx| {
                let item_idx = self.state.sidebar_visible[visible_idx];
                match &self.state.sidebar_items[item_idx] {
                    SidebarItem::File { file_index, .. }
                        if *file_index != current_file
                            && !self.state.session.viewed_files.contains(file_index) =>
                    {
                        Some(*file_index)
                    }
                    _ => None,
                }
            })
    }

    fn sync_pr_file_viewed(&self, filename: &str, viewed: bool) {
        if let Some(pr) = self.state.session.pr_info() {
            if viewed {
                mark_file_as_viewed_async(pr, filename);
            } else {
                unmark_file_as_viewed_async(pr, filename);
            }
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

    fn toggle_hunk_viewed(&mut self, term_size: Rect) {
        if self.state.focused_panel != FocusedPanel::DiffView
            || self.state.session.file_diffs.is_empty()
        {
            return;
        }
        let hunks = self.state.get_hunks().to_vec();
        let Some(hunk_idx) = self.state.focused_hunk().filter(|&i| i < hunks.len()) else {
            return;
        };
        let now_viewed = self.state.session.toggle_hunk_viewed(
            self.state.current_file,
            hunk_idx,
            Some(self.backend),
        );
        if now_viewed && hunk_idx + 1 < hunks.len() {
            let next = hunk_idx + 1;
            self.state.diff_focus = Some(DiffFocus::Hunk(next));
            self.scroll_to_hunk_row(hunks[next], term_size);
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
    use crate::diff::FileDiff;
    use crate::ui::{close_deleted_thread_modal, editor_words};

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

    fn state_with_file(old_content: &str, new_content: &str) -> AppState {
        AppState::new(
            vec![FileDiff::from_contents(
                "a.rs".to_string(),
                old_content.to_string(),
                new_content.to_string(),
            )],
            None,
        )
    }

    #[test]
    fn test_a_comment_on_the_focused_hunk_covers_the_lines_of_that_hunk() {
        let hunk_target = |old_content: &str, new_content: &str| {
            let mut state = state_with_file(old_content, new_content);
            assert_eq!(state.focused_hunk(), Some(0));
            target_at_cursor(&mut state).expect("target").1
        };
        let lines = |side, start_line, end_line| AnnotationTarget::LineRange {
            side,
            start_line,
            end_line,
        };

        assert_eq!(
            hunk_target("keep\nkeep\na\nb\nc\nd\nend\n", "keep\nkeep\nA\nB\nend\n"),
            lines(DiffSide::New, 3, 4)
        );
        assert_eq!(
            hunk_target("keep\nend\n", "keep\nnew 1\nnew 2\nend\n"),
            lines(DiffSide::New, 2, 3)
        );
        assert_eq!(
            hunk_target("keep\ngone 1\ngone 2\nend\n", "keep\nend\n"),
            lines(DiffSide::Old, 2, 3)
        );
        assert_eq!(
            hunk_target("gone 1\ngone 2\n", ""),
            lines(DiffSide::Old, 1, 2)
        );

        let old_panel_target = |old_content: &str, new_content: &str| {
            let mut state = state_with_file(old_content, new_content);
            state.diff_fullscreen = DiffFullscreen::OldOnly;
            target_at_cursor(&mut state).expect("target").1
        };
        assert_eq!(
            old_panel_target("keep\nkeep\na\nb\nc\nd\nend\n", "keep\nkeep\nA\nB\nend\n"),
            lines(DiffSide::Old, 3, 6)
        );
        assert_eq!(
            old_panel_target("keep\nend\n", "keep\nnew 1\nnew 2\nend\n"),
            lines(DiffSide::New, 2, 3)
        );
    }

    #[test]
    fn test_a_hunk_thread_started_from_the_old_panel_is_found_with_both_panels_shown() {
        let mut state = state_with_file("keep\na\nb\nc\nend\n", "keep\nA\nB\nend\n");
        state.diff_fullscreen = DiffFullscreen::OldOnly;
        let (filename, old_lines) = target_at_cursor(&mut state).expect("target");
        let (thread_id, _) = state.add_thread(filename, old_lines, "why?".to_string());

        state.diff_fullscreen = DiffFullscreen::None;
        let (filename, target) = target_at_cursor(&mut state).expect("target");

        assert!(matches!(
            target,
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                ..
            }
        ));
        let found = thread_at_cursor(&state, &filename, &target, false).map(|thread| &thread.id);
        assert_eq!(found, Some(&thread_id));
    }

    #[test]
    fn test_threads_list_resolving_filtering_and_modal_navigation() {
        let mut state = state_with_file("a\n", "b\n");
        let (first_id, _) = state.add_thread(
            "a.rs".to_string(),
            AnnotationTarget::File,
            "first".to_string(),
        );
        let (second_id, _) = state.add_thread(
            "a.rs".to_string(),
            AnnotationTarget::File,
            "second".to_string(),
        );
        let mut list = Modal::annotations(ThreadsTab::Open, Some(second_id.clone()));

        let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        let Some(ModalResult::AnnotationToggleResolved { annotation_id }) =
            list.handle_input(x, 40, &state.session.threads)
        else {
            panic!("x resolves selected thread");
        };
        assert_eq!(annotation_id, second_id);
        state.toggle_thread_resolved(&annotation_id);

        // Open tab now lists only `first_id`, while Resolved tab lists `second_id`.
        let open = ordered_threads_for_tab(&state.session.threads, ThreadsTab::Open);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, first_id);
        let resolved = ordered_threads_for_tab(&state.session.threads, ThreadsTab::Resolved);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, second_id);

        // Enter opens thread view with current tab, g jumps, m toggles read, y/o are unbound.
        let mut open_modal = Modal::annotations(ThreadsTab::Open, None);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(
            open_modal.handle_input(enter, 40, &state.session.threads),
            Some(ModalResult::AnnotationOpen {
                ref annotation_id,
                tab: ThreadsTab::Open,
            }) if annotation_id == &first_id
        ));
        let g = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE);
        assert!(matches!(
            open_modal.handle_input(g, 40, &state.session.threads),
            Some(ModalResult::AnnotationJump { ref annotation_id }) if annotation_id == &first_id
        ));
        let m = KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE);
        assert!(matches!(
            open_modal.handle_input(m, 40, &state.session.threads),
            Some(ModalResult::AnnotationToggleRead { ref annotation_id }) if annotation_id == &first_id
        ));
        assert!(open_modal
            .handle_input(
                KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
                40,
                &state.session.threads
            )
            .is_none());
        assert!(open_modal
            .handle_input(
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE),
                40,
                &state.session.threads
            )
            .is_none());
    }

    #[test]
    fn test_showing_a_thread_puts_its_first_line_on_the_top_row() {
        let mut numbered_lines = String::new();
        for line in 1..=80 {
            let _ = writeln!(numbered_lines, "line {line}");
        }
        let mut state = AppState::new(
            vec![FileDiff::from_contents(
                "a.rs".to_string(),
                String::new(),
                numbered_lines,
            )],
            None,
        );
        let on_line = |line: usize| AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: line,
            end_line: line,
        };
        state.add_thread("a.rs".to_string(), on_line(6), "long\n".repeat(60));
        let (thread_id, _) = state.add_thread("a.rs".to_string(), on_line(30), "here".to_string());

        assert!(show_thread(&mut state, &thread_id));
        let top_row = &state.side_by_side_ref()[state.scroll as usize];
        assert_eq!(top_row.line_number(DiffSide::New), Some(30));
        assert_eq!(state.diff_focus, Some(DiffFocus::Thread(thread_id)));
    }

    #[test]
    fn test_thread_modal_dismiss_and_delete_cleanup() {
        let mut state = state_with_file("a\n", "b\n");
        let (first_id, _) = state.add_thread(
            "a.rs".to_string(),
            AnnotationTarget::File,
            "first".to_string(),
        );
        let (second_id, _) = state.add_thread(
            "a.rs".to_string(),
            AnnotationTarget::File,
            "second".to_string(),
        );

        let ui_settings = crate::ui::UiSettings::default();
        let tab_width = crate::diff::DEFAULT_TAB_WIDTH;
        let mut from_diff = Some(Modal::thread_view(
            second_id.clone(),
            tab_width,
            &ui_settings,
            None,
        ));
        dismiss_modal(&state, &mut from_diff);
        assert!(from_diff.is_none());

        let mut from_list = Some(Modal::thread_view(
            second_id.clone(),
            tab_width,
            &ui_settings,
            Some(ThreadsTab::Unread),
        ));
        dismiss_modal(&state, &mut from_list);
        assert!(matches!(
            from_list,
            Some(Modal {
                content: ModalContent::Annotations(ref list)
            }) if list.active_tab == ThreadsTab::Unread
                && list.selected_id.as_deref() == Some(second_id.as_str())
        ));

        let mut active_modal = Some(Modal::thread_view(
            second_id.clone(),
            tab_width,
            &ui_settings,
            Some(ThreadsTab::Open),
        ));
        let mut editor = Some(AnnotationEditor::for_thread(
            state.session.thread_by_id(&second_id).unwrap(),
        ));
        state.remove_thread(&second_id);
        assert!(close_deleted_thread_modal(
            &state,
            &mut active_modal,
            &mut editor,
        ));
        assert!(editor.is_none());
        assert!(matches!(
            active_modal,
            Some(Modal {
                content: ModalContent::Annotations(ref list)
            }) if list.active_tab == ThreadsTab::Open && list.selected_id.is_none()
        ));

        let mut last_modal = Some(Modal::thread_view(
            first_id.clone(),
            tab_width,
            &ui_settings,
            Some(ThreadsTab::Open),
        ));
        state.remove_thread(&first_id);
        close_deleted_thread_modal(&state, &mut last_modal, &mut editor);
        assert!(last_modal.is_none());
    }
}
