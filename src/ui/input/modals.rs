use crossterm::event::KeyEvent;
use ratatui::layout::Rect;

use crate::diff::watcher::setup_watcher;
use crate::diff::{resolve_stacked_entries, DiffSide};
use crate::ui::editor::AnnotationEditor;
use crate::ui::projection::ActiveView;
use crate::ui::state::AppState;
use crate::ui::text::count_of;
use crate::ui::views::{
    CompareModalInput, ConfirmAction, FilePickerItem, Modal, ModalContent, ModalResult, PickerKind,
    QuitPickerMode,
};
use crate::ui::{App, LoopAction};

use super::review::show_thread;
use super::{clamp_sidebar_h_scroll, ensure_sidebar_visible, find_row_index_for_line};

pub(super) fn dismiss_modal(state: &AppState, active_modal: &mut Option<Modal>) {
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
            PickerKind::Projection => {
                let target = if selected_index == 1 {
                    ActiveView::Impact
                } else {
                    ActiveView::CodeDiff
                };
                self.set_active_view(target);
            }
            PickerKind::Quit(mode) => match (mode, selected_index) {
                (QuitPickerMode::KeepOnly, 0) => return LoopAction::Quit,
                (QuitPickerMode::SendToAgent, 0) => match self.send_queued(None) {
                    Ok(_) => return LoopAction::Quit,
                    Err(error) => {
                        self.active_modal = Some(Modal::info("Not sent", error));
                    }
                },
                (QuitPickerMode::ExportStdout, 0) => {
                    self.send_annotations_on_exit = true;
                    return LoopAction::Quit;
                }
                (QuitPickerMode::SendToAgent | QuitPickerMode::ExportStdout, 1) => {
                    return LoopAction::Quit;
                }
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
        let repository_backend = match session.switch_to(selected_index, &mut self.state.session) {
            Ok(backend) => backend,
            Err(error) => {
                self.active_modal = Some(Modal::info("Cannot open repository", error));
                return;
            }
        };
        self.backend = repository_backend;
        self.pending_watch_event = None;
        let watcher = self
            .state
            .session
            .watching
            .then(|| setup_watcher(self.backend.watch_spec()))
            .flatten();
        self.state.session.watching = watcher.is_some();
        (self.watch_handle, self.watch_rx) = watcher.unzip();
        if self.state.session.needs_reload {
            let outcome = self
                .state
                .session
                .reload_from_source(self.backend, None, 0, false);
            if let Some(warning) = outcome.warning {
                self.set_notice(warning);
            }
        }
        self.state.sync_after_session_swap(self.backend);
        if let Some(ref mut proj) = self.projections {
            proj.reset_for_new_source(&mut self.state, self.backend);
        }
        self.sync_impact_hunk_filter();
        let sidebar_height = self.sidebar_visible_height(term_size.height);
        ensure_sidebar_visible(&mut self.state, sidebar_height);
        clamp_sidebar_h_scroll(&mut self.state, term_size.width);
        self.start_stats_job();
    }

    fn leave_impact_if_jumping_outside_slice(&mut self, target_filename: Option<&str>) {
        if !self.is_impact_active() {
            return;
        }
        let stays_in_active_diff = !self.is_impact_visual()
            && self
                .projections
                .as_ref()
                .and_then(|p| p.active_slice())
                .is_some_and(|slice| target_filename == Some(slice.path.as_str()));
        if !stays_in_active_diff {
            self.set_active_view(ActiveView::CodeDiff);
        }
    }

    fn jump_to_search_line(
        &mut self,
        file_index: usize,
        line_no: usize,
        side: DiffSide,
        term_size: Rect,
    ) {
        let target_filename = self
            .state
            .session
            .file_diffs
            .get(file_index)
            .map(|f| f.filename.clone());
        self.leave_impact_if_jumping_outside_slice(target_filename.as_deref());
        self.focus_file_in_sidebar(file_index, term_size.height);
        self.state.ensure_cache();
        let mut row = find_row_index_for_line(self.state.active_rows(), side, line_no);
        if row.is_none() && self.state.session.diff_settings.hunks_only {
            self.state.set_hunks_only(false, 0);
            row = find_row_index_for_line(self.state.active_rows(), side, line_no);
            self.set_notice("full file: the match is outside the hunks");
        }
        if let Some(target_row) = row {
            self.scroll_to_search_row(target_row, term_size);
        } else {
            self.state.scroll = 0;
        }
        self.active_modal = None;
    }

    fn jump_to_annotation(&mut self, annotation_id: &str) {
        let target_filename = self
            .state
            .session
            .thread_by_id(annotation_id)
            .map(|t| t.filename.clone());
        self.leave_impact_if_jumping_outside_slice(target_filename.as_deref());
        self.state
            .ensure_thread_file_loaded(annotation_id, self.backend);
        show_thread(&mut self.state, annotation_id);
        self.active_modal = None;
    }

    pub(super) fn handle_modal_key(&mut self, key: KeyEvent, term_size: Rect) -> LoopAction {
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
            ModalResult::ImpactSliceSelected(slice_key) => {
                let visible_height = self.sidebar_visible_height(term_height);
                if let Some(ref mut proj) = self.projections {
                    if let Some(ref model) = proj.model {
                        proj.navigator.select_slice(
                            slice_key,
                            model,
                            &self.state.session.threads,
                            visible_height,
                        );
                        proj.reset_visual_focus();
                    }
                }
                self.sync_impact_hunk_filter();
                self.active_modal = None;
            }
            ModalResult::AnnotationOpen { annotation_id, tab } => {
                self.open_thread_view(annotation_id, Some(tab));
            }
            ModalResult::AnnotationJump { annotation_id } => {
                self.jump_to_annotation(&annotation_id);
            }
            ModalResult::AnnotationDelete { annotation_id } => {
                self.state.remove_thread(&annotation_id);
                self.refresh_impact_threads();
                if self.state.session.threads.is_empty() {
                    self.active_modal = None;
                }
            }
            ModalResult::AnnotationToggleResolved { annotation_id } => {
                self.state.toggle_thread_resolved(&annotation_id);
                self.refresh_impact_threads();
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
                self.refresh_impact_threads();
            }
            ModalResult::ThreadSwitch { thread_id, forward } => {
                self.switch_thread_view(&thread_id, forward);
            }
            ModalResult::Confirmed(ConfirmAction::ExportQueuedOnExit) => {
                self.send_annotations_on_exit = true;
                return LoopAction::Quit;
            }
            ModalResult::Confirmed(ConfirmAction::QuitWhileHeadlessWorking) => {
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
            ModalResult::AgentSelect { target } => {
                self.active_modal = None;
                self.agent.select_target(target);
            }
            ModalResult::Dismissed => {
                dismiss_modal(&self.state, &mut self.active_modal);
            }
        }
        LoopAction::Continue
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

    pub(super) fn open_compare_modal(&mut self) {
        self.backend.refresh();
        let branches = self.backend.list_branches().unwrap_or_default();
        let default_base = self.backend.default_base_branch();
        let query = self.state.session.vcs_query();
        let reference = query.reference.as_ref();
        let file_filter = query.file_filter.as_deref();
        let commits =
            resolve_stacked_entries(reference, file_filter, self.backend).unwrap_or_default();
        let stacked = self.state.session.stacked();
        self.active_modal = Some(Modal::compare(CompareModalInput {
            current_reference: reference,
            active_label: self
                .state
                .session
                .pr_info()
                .map(crate::diff::PrInfo::footer_label),
            stacked_mode: stacked.is_some(),
            current_commit_index: stacked.map_or(0, |s| s.index),
            working_copy_spec_label: self.backend.working_copy_spec_label(),
            branches,
            default_base,
            commits,
        }));
    }

    pub(super) fn handle_quit_key(&mut self) -> LoopAction {
        let queued = self.queued_total();
        if queued == 0 {
            if self.agent.is_working_headless() {
                let agent = self.agent.attached_app().unwrap_or("agent");
                self.active_modal = Some(Modal::confirm(
                    ConfirmAction::QuitWhileHeadlessWorking,
                    "Agent still working",
                    format!("Headless {agent} is still replying. Exit and stop it?"),
                ));
                return LoopAction::Continue;
            }
            return LoopAction::Quit;
        }
        let queued_comments = count_of(queued, "queued comment");
        let (mode, items) = if self.agent.is_attached_session() {
            (
                QuitPickerMode::KeepOnly,
                vec![
                    format!("Exit and keep {queued_comments}"),
                    "Cancel".to_string(),
                ],
            )
        } else if self.agent.is_attached() {
            (
                QuitPickerMode::SendToAgent,
                vec![
                    format!("Send {queued_comments} to the agent and exit"),
                    "Exit and keep them queued".to_string(),
                    "Cancel".to_string(),
                ],
            )
        } else {
            (
                QuitPickerMode::ExportStdout,
                vec![
                    format!("Write {queued_comments} to stdout and exit"),
                    "Exit and keep them queued".to_string(),
                    "Cancel".to_string(),
                ],
            )
        };
        self.active_modal = Some(Modal::select(
            PickerKind::Quit(mode),
            "Queued comments",
            items,
            0,
        ));
        LoopAction::Continue
    }

    pub(super) fn open_file_picker(&mut self) {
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
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::diff::FileDiff;
    use crate::review::AnnotationTarget;
    use crate::ui::close_deleted_thread_modal;
    use crate::ui::views::{ordered_threads_for_tab, ThreadsTab};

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

        let open = ordered_threads_for_tab(&state.session.threads, ThreadsTab::Open);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, first_id);
        let resolved = ordered_threads_for_tab(&state.session.threads, ThreadsTab::Resolved);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].id, second_id);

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
