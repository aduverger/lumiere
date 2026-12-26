use crossterm::event::KeyEvent;
use ratatui::layout::Rect;

use crate::diff::github::set_files_viewed_async;
use crate::diff::{hunk_comment_lines, hunk_lines_on, DiffSide};
use crate::review::{AnnotationTarget, CommentState, Thread};
use crate::ui::editor::{AnnotationEditor, AnnotationEditorResult};
use crate::ui::state::{
    is_child_path, AppState, DiffFocus, FocusedPanel, HunkThreads, SidebarItem,
};
use crate::ui::text::count_of;
use crate::ui::views::{ordered_threads_for_tab, ConfirmAction, Modal, ModalContent, ThreadsTab};
use crate::ui::App;

use super::{
    clamp_sidebar_h_scroll, ensure_sidebar_visible, find_row_index_for_line, lines_are_selected,
};

pub(in crate::ui) fn target_at_cursor(state: &mut AppState) -> Option<(String, AnnotationTarget)> {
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
        let rows = state.active_rows();
        let mut line_numbers = (sel_start..=sel_end)
            .filter_map(|idx| rows.get(idx).and_then(|dl| dl.line_number(side)));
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
    let hunk_start = state.active_hunks().get(hunk_index).copied().unwrap_or(0);
    let (side, start_line, end_line) = hunk_comment_lines(
        state.active_rows(),
        hunk_start,
        state.diff_fullscreen,
    )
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

pub(super) fn thread_at_cursor<'a>(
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
                let hunk_start = *state.active_hunks().get(*hunk_idx)?;
                let other_side = side.other();
                let (start_line, end_line) =
                    hunk_lines_on(state.active_rows(), hunk_start, other_side)?;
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

pub(super) fn thread_id_at_cursor(state: &mut AppState) -> Option<String> {
    target_at_cursor(state).and_then(|(filename, target)| {
        thread_at_cursor(state, &filename, &target, true).map(|thread| thread.id.clone())
    })
}

pub(super) fn show_thread(state: &mut AppState, thread_id: &str) -> bool {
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
            if let Some(first_row) = find_row_index_for_line(state.active_rows(), side, start_line)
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

impl App<'_> {
    pub(in crate::ui) fn dismiss_editor_on_outside_click(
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
                self.refresh_impact_threads();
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
                    self.refresh_impact_threads();
                }
            }
            AnnotationEditorResult::Cancel => {
                self.annotation_editor = None;
            }
        }
    }

    pub(super) fn handle_editor_key(&mut self, key: KeyEvent, term_size: Rect) {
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

    pub(in crate::ui) fn open_thread_view(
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

    pub(super) fn switch_thread_view(&mut self, current_id: &str, forward: bool) {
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

    pub(super) fn handle_comment_key(&mut self, term_size: Rect) {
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

    pub(super) fn handle_discard_draft_key(&mut self) {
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

    pub(super) fn handle_send_key(&mut self) {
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

    pub(super) fn handle_toggle_viewed(&mut self, term_size: Rect) {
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
                    self.sync_pr_files_viewed(vec![filename], now_viewed);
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
                    let filenames: Vec<String> = child_indices
                        .iter()
                        .map(|&idx| self.state.session.file_diffs[idx].filename.clone())
                        .collect();
                    self.sync_pr_files_viewed(filenames, now_viewed);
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
            self.sync_pr_files_viewed(vec![filename], now_viewed);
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

    fn sync_pr_files_viewed(&self, filenames: Vec<String>, viewed: bool) {
        if self.state.session.is_stacked() {
            return;
        }
        if let Some(pr) = self.state.session.pr_info() {
            set_files_viewed_async(pr, filenames, viewed);
        }
    }

    pub(super) fn toggle_hunk_viewed(&mut self, term_size: Rect) {
        if self.state.focused_panel != FocusedPanel::DiffView
            || self.state.session.file_diffs.is_empty()
        {
            return;
        }
        let hunks = self.state.get_hunks().to_vec();
        let Some(hunk_idx) = self.state.focused_hunk().filter(|&i| i < hunks.len()) else {
            return;
        };
        let Some(fingerprint) = self.state.session.hunk_fingerprint(hunk_idx).cloned() else {
            return;
        };
        let now_viewed = self.state.session.toggle_hunk_viewed(
            self.state.current_file,
            fingerprint,
            Some(self.backend),
        );
        if now_viewed && hunk_idx + 1 < hunks.len() {
            let next = hunk_idx + 1;
            self.state.diff_focus = Some(DiffFocus::Hunk(next));
            self.scroll_to_hunk_row(hunks[next], term_size);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;
    use crate::diff::{DiffFullscreen, FileDiff};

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
        let top_row = &state.session.side_by_side_ref()[state.scroll as usize];
        assert_eq!(top_row.line_number(DiffSide::New), Some(30));
        assert_eq!(state.diff_focus, Some(DiffFocus::Thread(thread_id)));
    }
}
