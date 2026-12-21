use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::ui::coordinates::{rect_contains, CursorPosition, SelectionMode};
use crate::ui::editor::AnnotationEditor;
use crate::ui::input::{clamp_h_scroll, clamp_sidebar_h_scroll, ensure_sidebar_visible};
use crate::ui::state::{FocusedPanel, SidebarItem};
use crate::ui::views::DiffPaneGeometry;
use crate::ui::App;

impl App<'_> {
    fn geometry(&self, term_size: Rect) -> DiffPaneGeometry {
        let effective_fullscreen = self
            .state
            .session
            .file_diffs
            .get(self.state.current_file)
            .map_or(self.state.diff_fullscreen, |d| {
                d.effective_fullscreen(self.state.diff_fullscreen)
            });
        DiffPaneGeometry::calculate(
            term_size,
            self.state.session.is_stacked(),
            self.state.show_sidebar,
            self.state.sidebar_width,
            effective_fullscreen,
            self.state.diff_layout,
        )
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent, term_size: Rect) {
        if self.active_modal.is_some() {
            self.state.is_resizing_sidebar = false;
            self.handle_modal_mouse(mouse, term_size);
            return;
        }

        let geometry = self.geometry(term_size);

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.handle_left_click(mouse, term_size, &geometry);
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.handle_left_drag(mouse, term_size, &geometry);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.state.is_resizing_sidebar = false;
                self.state.end_drag();
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                self.handle_vertical_scroll(mouse, term_size, &geometry);
            }
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {
                self.handle_horizontal_scroll(mouse, term_size, &geometry);
            }
            _ => {}
        }
    }

    fn handle_modal_mouse(&mut self, mouse: MouseEvent, term_size: Rect) {
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            if self.annotation_editor.is_some() {
                self.dismiss_editor_on_outside_click(mouse.column, mouse.row, term_size);
                return;
            }
            let reply_thread = self
                .active_modal
                .as_ref()
                .and_then(|modal| modal.thread_reply_hit(mouse.column, mouse.row))
                .and_then(|thread_id| self.state.session.thread_by_id(thread_id));
            if let Some(thread) = reply_thread {
                self.annotation_editor = Some(AnnotationEditor::for_thread(thread));
                return;
            }
        }
        if let Some(ref mut modal) = self.active_modal {
            modal.handle_mouse(mouse, term_size.width, term_size.height);
        }
    }

    fn handle_sidebar_left_click(&mut self, row: u16, geometry: &DiffPaneGeometry) {
        let Some(inner) = geometry.sidebar_inner_rect() else {
            return;
        };
        if row < inner.y || row >= inner.y.saturating_add(inner.height) {
            return;
        }
        self.state.clear_selection();
        let clicked_row = (row - inner.y) as usize + self.state.sidebar_scroll;
        let Some(item) = self.state.sidebar_item_at_visible(clicked_row).cloned() else {
            return;
        };
        self.state.sidebar_selected = clicked_row;
        match item {
            SidebarItem::File { file_index, .. } => {
                self.state.focused_panel = FocusedPanel::DiffView;
                self.state.select_file_loaded(file_index, self.backend);
            }
            SidebarItem::Directory { path, .. } => {
                self.state.focused_panel = FocusedPanel::Sidebar;
                self.state.toggle_directory(&path);
                ensure_sidebar_visible(&mut self.state, inner.height as usize);
            }
        }
    }

    fn handle_diff_left_click(&mut self, mouse: MouseEvent, geometry: &DiffPaneGeometry) {
        self.state.focused_panel = FocusedPanel::DiffView;
        self.state.clear_selection();
        let h_scroll = if self.state.ui_settings.wrap {
            0
        } else {
            self.state.h_scroll
        };

        if geometry.is_unified() {
            let inner = geometry.unified_inner_rect();
            if inner.width == 0
                || mouse.column < inner.x
                || mouse.column >= inner.x.saturating_add(inner.width)
            {
                return;
            }
            let Some((side, hit)) = self.hit_map.unified_row_at(mouse.row) else {
                return;
            };
            if hit.line_idx >= self.state.active_rows().len() {
                return;
            }
            let column = geometry.unified_content_column_at(mouse.column, h_scroll, hit.col_span);
            let mode = if geometry.is_in_unified_gutter(mouse.column) {
                SelectionMode::Line
            } else {
                SelectionMode::Character
            };
            self.state.start_selection(
                side,
                CursorPosition {
                    line: hit.line_idx,
                    column,
                },
                mode,
            );
            return;
        }

        let Some(panel) = geometry.panel_at_x(mouse.column) else {
            return;
        };
        let Some(hit) = self.hit_map.diff_row_at(mouse.row, panel) else {
            return;
        };
        if hit.line_idx >= self.state.active_rows().len() {
            return;
        }
        let column = geometry.content_column_at(panel, mouse.column, h_scroll, hit.col_span);
        let mode = if geometry.is_in_gutter(mouse.column, panel) {
            SelectionMode::Line
        } else {
            SelectionMode::Character
        };
        self.state.start_selection(
            panel,
            CursorPosition {
                line: hit.line_idx,
                column,
            },
            mode,
        );
    }

    fn handle_left_click(
        &mut self,
        mouse: MouseEvent,
        term_size: Rect,
        geometry: &DiffPaneGeometry,
    ) {
        if self.annotation_editor.is_some() {
            self.dismiss_editor_on_outside_click(mouse.column, mouse.row, term_size);
            return;
        }

        if let Some(thread_id) = self
            .hit_map
            .thread_at(mouse.column, mouse.row)
            .map(str::to_owned)
        {
            self.open_thread_view(thread_id, None);
            return;
        }

        if rect_contains(geometry.footer, mouse.column, mouse.row) {
            if let Some(action) = self.hit_map.footer_action_at(mouse.column, mouse.row) {
                self.open_modal_action(action);
            }
            return;
        }

        if !self.state.session.file_diffs.is_empty()
            && geometry.is_sidebar_border(mouse.column, mouse.row)
        {
            self.state.is_resizing_sidebar = true;
            return;
        }

        if geometry
            .header
            .is_some_and(|a| rect_contains(a, mouse.column, mouse.row))
        {
            if let Some(stacked) = self.state.session.stacked() {
                if mouse.column < 4 && stacked.index > 0 {
                    let prev = stacked.index - 1;
                    self.navigate_stacked_commit(prev);
                } else if mouse.column >= term_size.width.saturating_sub(4)
                    && stacked.index < stacked.len().saturating_sub(1)
                {
                    let next = stacked.index + 1;
                    self.navigate_stacked_commit(next);
                }
            }
        } else if geometry
            .sidebar
            .is_some_and(|a| rect_contains(a, mouse.column, mouse.row))
        {
            self.handle_sidebar_left_click(mouse.row, geometry);
        } else if rect_contains(geometry.main, mouse.column, mouse.row)
            && !self.state.session.file_diffs.is_empty()
        {
            self.handle_diff_left_click(mouse, geometry);
        } else if mouse.column >= geometry.main.x {
            self.state.focused_panel = FocusedPanel::DiffView;
        }
    }

    fn handle_left_drag(
        &mut self,
        mouse: MouseEvent,
        term_size: Rect,
        geometry: &DiffPaneGeometry,
    ) {
        if self.state.is_resizing_sidebar {
            if !self.state.show_sidebar {
                self.state.is_resizing_sidebar = false;
                return;
            }
            self.state.sidebar_width = Some(DiffPaneGeometry::clamp_sidebar_width(
                mouse.column,
                term_size.width,
            ));
            self.sync_layout(term_size);
            clamp_sidebar_h_scroll(&mut self.state, term_size.width);
            clamp_h_scroll(&mut self.state, term_size.width);
            return;
        }
        if !self.state.is_dragging || self.state.session.file_diffs.is_empty() {
            return;
        }
        let Some(side) = self.state.selection.side else {
            return;
        };
        if mouse.row < self.hit_map.diff_content_top_y {
            return;
        }
        let row_count = self.state.active_rows().len();
        if row_count == 0 {
            return;
        }
        let h_scroll = if self.state.ui_settings.wrap {
            0
        } else {
            self.state.h_scroll
        };
        let (line, column) = if geometry.is_unified() {
            let Some(hit) = self.hit_map.unified_row_clamped(mouse.row) else {
                return;
            };
            let column = geometry.unified_content_column_at(mouse.column, h_scroll, hit.col_span);
            (hit.line_idx.min(row_count - 1), column)
        } else {
            let Some(hit) = self.hit_map.diff_row_clamped(mouse.row, side) else {
                return;
            };
            let column = geometry.content_column_at(side, mouse.column, h_scroll, hit.col_span);
            (hit.line_idx.min(row_count - 1), column)
        };
        self.state.extend_selection(CursorPosition { line, column });
    }

    fn coalesce_scroll_delta(
        &mut self,
        initial: MouseEventKind,
        step: i32,
        positive: MouseEventKind,
        negative: MouseEventKind,
    ) -> i32 {
        let delta_for = |kind| {
            if kind == positive {
                Some(step)
            } else if kind == negative {
                Some(-step)
            } else {
                None
            }
        };
        let mut total = delta_for(initial).unwrap_or(0);
        while let Some(Event::Mouse(next)) = self.pending_events.front() {
            let Some(delta) = delta_for(next.kind) else {
                break;
            };
            total += delta;
            self.pending_events.pop_front();
        }
        total
    }

    fn handle_vertical_scroll(
        &mut self,
        mouse: MouseEvent,
        term_size: Rect,
        geometry: &DiffPaneGeometry,
    ) {
        let step = self.state.ui_settings.scroll_lines.max(1) as i32;
        let scroll_delta = self.coalesce_scroll_delta(
            mouse.kind,
            step,
            MouseEventKind::ScrollDown,
            MouseEventKind::ScrollUp,
        );
        if rect_contains(geometry.footer, mouse.column, mouse.row) {
            return;
        }
        if geometry
            .sidebar
            .is_some_and(|a| rect_contains(a, mouse.column, mouse.row))
        {
            let max_sidebar_scroll = self.state.sidebar_visible_len().saturating_sub(1);
            if scroll_delta > 0 {
                self.state.sidebar_scroll =
                    (self.state.sidebar_scroll + scroll_delta as usize).min(max_sidebar_scroll);
            } else {
                self.state.sidebar_scroll = self
                    .state
                    .sidebar_scroll
                    .saturating_sub((-scroll_delta) as usize);
            }
        } else if rect_contains(geometry.main, mouse.column, mouse.row) {
            if scroll_delta > 0 {
                let target = (self.state.scroll as usize).saturating_add(scroll_delta as usize);
                self.state.scroll = self.clamp_scroll(target, term_size);
            } else {
                self.state.scroll = self.state.scroll.saturating_sub((-scroll_delta) as u16);
            }
        }
    }

    fn handle_horizontal_scroll(
        &mut self,
        mouse: MouseEvent,
        term_size: Rect,
        geometry: &DiffPaneGeometry,
    ) {
        let h_delta = self.coalesce_scroll_delta(
            mouse.kind,
            4,
            MouseEventKind::ScrollRight,
            MouseEventKind::ScrollLeft,
        );
        if rect_contains(geometry.footer, mouse.column, mouse.row) {
            return;
        }
        if geometry
            .sidebar
            .is_some_and(|a| rect_contains(a, mouse.column, mouse.row))
        {
            if h_delta > 0 {
                self.state.sidebar_h_scroll =
                    self.state.sidebar_h_scroll.saturating_add(h_delta as u16);
                clamp_sidebar_h_scroll(&mut self.state, term_size.width);
            } else {
                self.state.sidebar_h_scroll = self
                    .state
                    .sidebar_h_scroll
                    .saturating_sub((-h_delta) as u16);
            }
        } else if rect_contains(geometry.main, mouse.column, mouse.row) {
            if self.state.ui_settings.wrap {
                self.state.h_scroll = 0;
            } else if h_delta > 0 {
                self.state.h_scroll = self.state.h_scroll.saturating_add(h_delta as u16);
                clamp_h_scroll(&mut self.state, term_size.width);
            } else {
                self.state.h_scroll = self.state.h_scroll.saturating_sub((-h_delta) as u16);
            }
        }
    }
}
