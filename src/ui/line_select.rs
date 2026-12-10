use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::diff::{hunk_comment_lines, DiffFullscreen, DiffLine, DiffSide};
use crate::review::AnnotationTarget;
use crate::ui::coordinates::CursorPosition;
use crate::ui::keybindings::Action;
use crate::ui::state::{thread_row_span, DiffFocus, LineSelectMode};
use crate::ui::views::DiffViewport;
use crate::ui::{inline_editor_for, App};

fn is_selectable_row(row: &DiffLine, side: DiffSide) -> bool {
    row.hidden_lines == 0 && row.line_number(side).is_some()
}

fn nearest_selectable_row(rows: &[DiffLine], side: DiffSide, from: usize) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    let start = from.min(rows.len() - 1);
    if is_selectable_row(&rows[start], side) {
        return Some(start);
    }
    for offset in 1..rows.len() {
        if start + offset < rows.len() && is_selectable_row(&rows[start + offset], side) {
            return Some(start + offset);
        }
        if let Some(prev) = start.checked_sub(offset) {
            if is_selectable_row(&rows[prev], side) {
                return Some(prev);
            }
        }
    }
    None
}

fn step_selectable_row(
    rows: &[DiffLine],
    side: DiffSide,
    current: usize,
    delta: isize,
) -> Option<usize> {
    if rows.is_empty() || delta == 0 {
        return None;
    }
    let len = rows.len();
    if delta.abs() == 1 {
        if delta > 0 {
            ((current + 1)..len).find(|&i| is_selectable_row(&rows[i], side))
        } else {
            (0..current)
                .rev()
                .find(|&i| is_selectable_row(&rows[i], side))
        }
    } else if delta > 0 {
        let target = current.saturating_add(delta as usize).min(len - 1);
        (target..len)
            .find(|&i| is_selectable_row(&rows[i], side))
            .or_else(|| {
                ((current + 1)..=target)
                    .rev()
                    .find(|&i| is_selectable_row(&rows[i], side))
            })
    } else {
        let target = current.saturating_sub(delta.unsigned_abs());
        (0..=target)
            .rev()
            .find(|&i| is_selectable_row(&rows[i], side))
            .or_else(|| (target..current).find(|&i| is_selectable_row(&rows[i], side)))
    }
}

impl App<'_> {
    fn scroll_to_line_select_row(&mut self, row: usize, term_size: Rect) {
        let current = self.state.scroll as usize;
        if let Some(target) = self.diff_viewport(term_size).scroll_to_row(row, current) {
            self.state.scroll = target.min(u16::MAX as usize) as u16;
        }
    }

    pub(super) fn enter_line_select(&mut self, term_size: Rect) {
        let Some(diff) = self.state.file_diffs.get(self.state.current_file) else {
            return;
        };
        if diff.is_binary {
            return;
        }
        let effective_fullscreen = diff.effective_fullscreen(self.state.diff_fullscreen);
        self.state.ensure_cache();
        let rows = self.state.side_by_side_ref();
        if rows.is_empty() {
            return;
        }

        let scroll = self.state.scroll as usize;
        let editor = inline_editor_for(self.active_modal.as_ref(), self.annotation_editor.as_ref());
        let viewport = DiffViewport::new(&self.state, editor, term_size, &mut self.overlay_cache);

        let preferred = match self.state.diff_focus.as_ref() {
            Some(DiffFocus::Hunk(hunk_idx)) => self
                .state
                .hunks_ref()
                .get(*hunk_idx)
                .copied()
                .filter(|&row| viewport.is_row_visible(row, scroll))
                .map(|row| {
                    let side = hunk_comment_lines(rows, row, self.state.diff_fullscreen)
                        .map_or(DiffSide::New, |(s, _, _)| s);
                    (side, row)
                }),
            Some(DiffFocus::Thread(thread_id)) => {
                self.state
                    .thread_by_id(thread_id)
                    .and_then(|thread| match thread.target {
                        AnnotationTarget::LineRange { side, .. } => {
                            let (start_row, _) = thread_row_span(rows, &thread.target)?;
                            viewport
                                .is_row_visible(start_row, scroll)
                                .then_some((side, start_row))
                        }
                        AnnotationTarget::File => None,
                    })
            }
            None => None,
        };

        let default_side = match effective_fullscreen {
            DiffFullscreen::OldOnly => DiffSide::Old,
            DiffFullscreen::NewOnly => DiffSide::New,
            DiffFullscreen::None => preferred.map_or(DiffSide::New, |(side, _)| side),
        };
        let target_row = preferred.map_or_else(
            || {
                viewport
                    .middle_visible_row(scroll)
                    .unwrap_or_else(|| scroll.min(rows.len() - 1))
            },
            |(_, row)| row,
        );

        let picked = nearest_selectable_row(rows, default_side, target_row)
            .map(|row| (default_side, row))
            .or_else(|| {
                (effective_fullscreen == DiffFullscreen::None).then(|| {
                    let other = default_side.other();
                    nearest_selectable_row(rows, other, target_row).map(|row| (other, row))
                })?
            });

        if let Some((side, row)) = picked {
            self.state.start_keyboard_line_select(side, row);
            self.scroll_to_line_select_row(row, term_size);
        }
    }

    fn move_line_select(&mut self, target_row: usize, extend_range: bool, term_size: Rect) {
        if extend_range {
            self.state.line_select = Some(LineSelectMode::Range);
        }
        let pos = CursorPosition {
            line: target_row,
            column: 0,
        };
        match self.state.line_select {
            Some(LineSelectMode::Range) => self.state.selection.head = pos,
            Some(LineSelectMode::Cursor) => {
                self.state.selection.anchor = pos;
                self.state.selection.head = pos;
            }
            None => return,
        }
        self.scroll_to_line_select_row(target_row, term_size);
    }

    fn switch_line_select_panel(&mut self, target_side: DiffSide, term_size: Rect) -> bool {
        let Some(diff) = self.state.file_diffs.get(self.state.current_file) else {
            return false;
        };
        if diff.effective_fullscreen(self.state.diff_fullscreen) != DiffFullscreen::None {
            return false;
        }
        if self.state.selection.side == Some(target_side) {
            return false;
        }
        self.state.ensure_cache();
        let head_line = self.state.selection.head.line;
        let Some(row) =
            nearest_selectable_row(self.state.side_by_side_ref(), target_side, head_line)
        else {
            return false;
        };
        self.state.start_keyboard_line_select(target_side, row);
        self.scroll_to_line_select_row(row, term_size);
        true
    }

    fn step_line_select(&mut self, delta: isize, extend_range: bool, term_size: Rect) {
        let Some(side) = self.state.selection.side else {
            return;
        };
        let head = self.state.selection.head.line;
        self.state.ensure_cache();
        if let Some(target) = step_selectable_row(self.state.side_by_side_ref(), side, head, delta)
        {
            self.move_line_select(target, extend_range, term_size);
        }
    }

    fn jump_line_select_to_edge(&mut self, to_start: bool, term_size: Rect) {
        let Some(side) = self.state.selection.side else {
            return;
        };
        self.state.ensure_cache();
        let rows = self.state.side_by_side_ref();
        let target = if to_start {
            rows.iter().position(|row| is_selectable_row(row, side))
        } else {
            rows.iter().rposition(|row| is_selectable_row(row, side))
        };
        if let Some(row) = target {
            self.move_line_select(row, false, term_size);
        }
    }

    pub(super) fn handle_line_select_raw_key(&mut self, key: KeyEvent, term_size: Rect) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if ctrl || alt {
            return false;
        }
        match key.code {
            KeyCode::Down if shift => {
                self.step_line_select(1, true, term_size);
                true
            }
            KeyCode::Up if shift => {
                self.step_line_select(-1, true, term_size);
                true
            }
            KeyCode::Char('J') => {
                self.step_line_select(1, true, term_size);
                true
            }
            KeyCode::Char('K') => {
                self.step_line_select(-1, true, term_size);
                true
            }
            KeyCode::Tab => self
                .state
                .selection
                .side
                .is_some_and(|side| self.switch_line_select_panel(side.other(), term_size)),
            _ => false,
        }
    }

    pub(super) fn handle_line_select_action(
        &mut self,
        action: Action,
        visible_height: usize,
        term_size: Rect,
    ) -> bool {
        match action {
            Action::LineSelect => {
                match self.state.line_select {
                    Some(LineSelectMode::Cursor) => {
                        self.state.line_select = Some(LineSelectMode::Range);
                    }
                    Some(LineSelectMode::Range) => {
                        let pos = self.state.selection.head;
                        self.state.selection.anchor = pos;
                        self.state.line_select = Some(LineSelectMode::Cursor);
                    }
                    None => {}
                }
                true
            }
            Action::ScrollDown => {
                self.step_line_select(1, false, term_size);
                true
            }
            Action::ScrollUp => {
                self.step_line_select(-1, false, term_size);
                true
            }
            Action::HalfPageDown => {
                let step = visible_height.div_ceil(2) as isize;
                self.step_line_select(step, false, term_size);
                true
            }
            Action::HalfPageUp => {
                let step = -(visible_height.div_ceil(2) as isize);
                self.step_line_select(step, false, term_size);
                true
            }
            Action::PageDown => {
                let step = visible_height.saturating_sub(2).max(1) as isize;
                self.step_line_select(step, false, term_size);
                true
            }
            Action::PageUp => {
                let step = -(visible_height.saturating_sub(2).max(1) as isize);
                self.step_line_select(step, false, term_size);
                true
            }
            Action::JumpTop => {
                self.jump_line_select_to_edge(true, term_size);
                true
            }
            Action::JumpBottom => {
                self.jump_line_select_to_edge(false, term_size);
                true
            }
            Action::ScrollLeft => self.switch_line_select_panel(DiffSide::Old, term_size),
            Action::ScrollRight => self.switch_line_select_panel(DiffSide::New, term_size),
            _ => false,
        }
    }
}
