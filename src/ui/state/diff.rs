use crate::diff::highlight::FileHighlighter;
use crate::diff::{hunk_lines_on, DiffFullscreen, DiffLine, DiffSide, LineStats};
use crate::review::{AnnotationTarget, Thread};
use crate::session::{find_thread_anchor_row, thread_row_span};
use crate::ui::coordinates::{CursorPosition, Selection, SelectionMode};

use super::{AppState, DiffFocus, LineSelectMode};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffNavStop {
    pub focus: DiffFocus,
    pub anchor_row: Option<usize>,
    order_key: (u8, usize, u8, usize),
}

impl DiffNavStop {
    pub fn order_key(&self) -> (u8, usize, u8, usize) {
        self.order_key
    }
}

pub enum HunkThreads<'a> {
    None,
    Linked(&'a Thread),
    Multiple,
}

fn thread_overlaps_hunk(
    rows: &[DiffLine],
    hunk_start: usize,
    filename: &str,
    thread: &Thread,
) -> bool {
    [DiffSide::New, DiffSide::Old].into_iter().any(|side| {
        hunk_lines_on(rows, hunk_start, side).is_some_and(|(start_line, end_line)| {
            thread.overlaps(
                filename,
                &AnnotationTarget::LineRange {
                    side,
                    start_line,
                    end_line,
                },
            )
        })
    })
}

impl AppState {
    pub fn focused_hunk(&self) -> Option<usize> {
        match self.diff_focus {
            Some(DiffFocus::Hunk(idx)) => Some(idx),
            _ => None,
        }
    }

    pub fn focused_thread_id(&self) -> Option<&str> {
        match self.diff_focus.as_ref() {
            Some(DiffFocus::Thread(id)) => Some(id.as_str()),
            _ => None,
        }
    }

    pub fn highlighted_thread_id(&self, filename: &str) -> Option<&str> {
        if let Some(id) = self.focused_thread_id() {
            return self
                .session
                .thread_by_id(id)
                .filter(|t| t.filename == filename)
                .map(|t| t.id.as_str());
        }
        if !self
            .session
            .threads
            .iter()
            .any(|t| t.filename == filename && !t.resolved)
        {
            return None;
        }
        self.focused_hunk()
            .and_then(|hunk_idx| self.linked_thread_for_hunk(hunk_idx))
            .map(|t| t.id.as_str())
    }

    pub fn get_hunks(&mut self) -> &[usize] {
        self.ensure_cache();
        self.hunks_ref()
    }

    pub fn get_nav_stops(&mut self) -> Vec<DiffNavStop> {
        self.ensure_cache();
        self.nav_stops_ref()
    }

    fn displayed_open_threads<'a>(
        &'a self,
        filename: &str,
    ) -> Vec<(usize, &'a Thread, Option<usize>)> {
        let rows = self.side_by_side_ref();
        self.session
            .threads
            .iter()
            .enumerate()
            .filter(|(_, thread)| thread.filename == filename && !thread.resolved)
            .filter_map(|(thread_idx, thread)| match &thread.target {
                AnnotationTarget::File => Some((thread_idx, thread, None)),
                AnnotationTarget::LineRange { .. } => thread_row_span(rows, &thread.target)
                    .map(|(start, _)| (thread_idx, thread, Some(start))),
            })
            .collect()
    }

    pub fn thread_order_key(&self, thread_id: &str) -> Option<(u8, usize, u8, usize)> {
        let filename = self
            .session
            .file_diffs
            .get(self.current_file)?
            .filename
            .as_str();
        let (thread_idx, thread) = self
            .session
            .threads
            .iter()
            .enumerate()
            .find(|(_, t)| t.id == thread_id && t.filename == filename)?;
        match &thread.target {
            AnnotationTarget::File => Some((0, 0, 0, thread_idx)),
            AnnotationTarget::LineRange { .. } => {
                let (start_row, _) = thread_row_span(self.side_by_side_ref(), &thread.target)?;
                Some((1, start_row, 1, thread_idx))
            }
        }
    }

    fn has_displayed_open_threads(&self, filename: &str) -> bool {
        let rows = self.side_by_side_ref();
        self.session.threads.iter().any(|thread| {
            thread.filename == filename
                && !thread.resolved
                && match &thread.target {
                    AnnotationTarget::File => true,
                    AnnotationTarget::LineRange { .. } => {
                        find_thread_anchor_row(rows, &thread.target).is_some()
                    }
                }
        })
    }

    pub fn nav_stops_ref(&self) -> Vec<DiffNavStop> {
        let Some(diff) = self
            .session
            .file_diffs
            .get(self.current_file)
            .filter(|d| !d.is_binary)
        else {
            return Vec::new();
        };
        let rows = self.side_by_side_ref();
        let hunks = self.hunks_ref();
        let open_threads = self.displayed_open_threads(&diff.filename);
        if open_threads.is_empty() {
            return hunks
                .iter()
                .enumerate()
                .map(|(idx, &start)| DiffNavStop {
                    focus: DiffFocus::Hunk(idx),
                    anchor_row: Some(start),
                    order_key: (1, start, 0, idx),
                })
                .collect();
        }

        let whole_file_single_hunk = diff.is_new_file() || diff.is_deleted_file();
        let hunk_thread_counts: Vec<usize> = if whole_file_single_hunk {
            Vec::new()
        } else {
            hunks
                .iter()
                .map(|&hunk_start| {
                    open_threads
                        .iter()
                        .filter(|(_, thread, _)| {
                            thread_overlaps_hunk(rows, hunk_start, &diff.filename, thread)
                        })
                        .count()
                })
                .collect()
        };

        let mut stops: Vec<DiffNavStop> = Vec::new();
        if !whole_file_single_hunk {
            for (h_idx, &hunk_start) in hunks.iter().enumerate() {
                stops.push(DiffNavStop {
                    focus: DiffFocus::Hunk(h_idx),
                    anchor_row: Some(hunk_start),
                    order_key: (1, hunk_start, 0, h_idx),
                });
            }
        }

        for (thread_idx, thread, start_row) in open_threads {
            let linked_to_hunk = !whole_file_single_hunk
                && hunks.iter().enumerate().any(|(h_idx, &hunk_start)| {
                    hunk_thread_counts[h_idx] == 1
                        && thread_overlaps_hunk(rows, hunk_start, &diff.filename, thread)
                });
            if linked_to_hunk {
                continue;
            }
            let order_key = match start_row {
                None => (0, 0, 0, thread_idx),
                Some(row) => (1, row, 1, thread_idx),
            };
            stops.push(DiffNavStop {
                focus: DiffFocus::Thread(thread.id.clone()),
                anchor_row: start_row,
                order_key,
            });
        }

        stops.sort_by_key(DiffNavStop::order_key);
        stops
    }

    pub fn hunk_threads(&self, hunk_idx: usize) -> HunkThreads<'_> {
        let Some(diff) = self
            .session
            .file_diffs
            .get(self.current_file)
            .filter(|d| !d.is_binary && !d.is_new_file() && !d.is_deleted_file())
        else {
            return HunkThreads::None;
        };
        let Some(&hunk_start) = self.hunks_ref().get(hunk_idx) else {
            return HunkThreads::None;
        };
        let rows = self.side_by_side_ref();
        let mut matches = self.session.threads.iter().filter(|thread| {
            thread.filename == diff.filename
                && !thread.resolved
                && matches!(thread.target, AnnotationTarget::LineRange { .. })
                && find_thread_anchor_row(rows, &thread.target).is_some()
                && thread_overlaps_hunk(rows, hunk_start, &diff.filename, thread)
        });
        let Some(first) = matches.next() else {
            return HunkThreads::None;
        };
        if matches.next().is_some() {
            HunkThreads::Multiple
        } else {
            HunkThreads::Linked(first)
        }
    }

    pub fn linked_thread_for_hunk(&self, hunk_idx: usize) -> Option<&Thread> {
        match self.hunk_threads(hunk_idx) {
            HunkThreads::Linked(thread) => Some(thread),
            HunkThreads::None | HunkThreads::Multiple => None,
        }
    }

    pub fn focus_for_thread(&self, thread_id: &str) -> Option<DiffFocus> {
        let diff = self
            .session
            .file_diffs
            .get(self.current_file)
            .filter(|d| !d.is_binary)?;
        let thread = self
            .session
            .thread_by_id(thread_id)
            .filter(|t| t.filename == diff.filename)?;
        let rows = self.side_by_side_ref();
        let displayed = match &thread.target {
            AnnotationTarget::File => true,
            AnnotationTarget::LineRange { .. } => {
                find_thread_anchor_row(rows, &thread.target).is_some()
            }
        };
        if !displayed {
            return None;
        }
        if !thread.resolved {
            if let Some(hunk_idx) = (0..self.hunks_ref().len()).find(|&h_idx| {
                self.linked_thread_for_hunk(h_idx)
                    .is_some_and(|t| t.id == thread.id)
            }) {
                return Some(DiffFocus::Hunk(hunk_idx));
            }
        }
        Some(DiffFocus::Thread(thread.id.clone()))
    }

    pub fn reconcile_diff_focus(&mut self) {
        let Some(diff) = self.session.file_diffs.get(self.current_file) else {
            self.diff_focus = None;
            return;
        };
        if !diff.loaded || diff.is_binary {
            self.diff_focus = None;
            return;
        }
        self.ensure_cache();
        let whole_file_single_hunk = self
            .session
            .file_diffs
            .get(self.current_file)
            .is_some_and(|d| d.is_new_file() || d.is_deleted_file());
        let has_open_threads = self
            .session
            .file_diffs
            .get(self.current_file)
            .is_some_and(|d| self.has_displayed_open_threads(&d.filename));

        match self.diff_focus.clone() {
            Some(DiffFocus::Thread(id)) => {
                if let Some(focus) = self.focus_for_thread(&id) {
                    self.diff_focus = Some(focus);
                } else {
                    let hunk_count = self.hunks_ref().len();
                    self.diff_focus = if whole_file_single_hunk && has_open_threads {
                        None
                    } else if hunk_count > 0 {
                        Some(DiffFocus::Hunk(0))
                    } else {
                        self.nav_stops_ref().into_iter().next().map(|s| s.focus)
                    };
                }
            }
            Some(DiffFocus::Hunk(idx)) => {
                let hunk_count = self.hunks_ref().len();
                self.diff_focus = if hunk_count == 0 || (whole_file_single_hunk && has_open_threads)
                {
                    None
                } else {
                    Some(DiffFocus::Hunk(idx.min(hunk_count - 1)))
                };
            }
            None => {}
        }
    }

    pub fn ensure_cache(&mut self) {
        if self.session.file_diffs.is_empty() {
            return;
        }
        if !self.session.cached_diff_for(self.current_file) {
            self.session.build_rows(self.current_file);
            self.session.parse_syntax_trees(self.current_file);
        } else if self.session.pinned_ranges_changed(self.current_file) {
            self.rebuild_rows_keeping_in_place(self.scroll as usize);
        }
    }

    fn rebuild_rows_keeping_in_place(&mut self, anchor_row: usize) {
        let line_of = |row: &DiffLine| {
            let line_on = |side: DiffSide| row.line_number(side).map(|line| (side, line));
            line_on(DiffSide::New).or_else(|| line_on(DiffSide::Old))
        };
        let scroll = self.scroll as usize;
        let previous_rows = self.side_by_side_ref();
        let previous_row_count = previous_rows.len();
        let anchor = previous_rows
            .iter()
            .enumerate()
            .skip(anchor_row)
            .find_map(|(row, shown)| Some((row.saturating_sub(scroll), line_of(shown)?)));

        self.session.build_rows(self.current_file);
        let rows = self.side_by_side_ref();
        if rows.len() == previous_row_count {
            return;
        }
        let scroll_keeping_anchor = anchor.map(|(rows_below_top, (side, line))| {
            rows.iter()
                .position(|row| row.line_number(side).is_some_and(|shown| shown >= line))
                .unwrap_or(rows.len().saturating_sub(1))
                .saturating_sub(rows_below_top)
        });
        if let Some(scroll) = scroll_keeping_anchor {
            self.scroll = scroll.min(u16::MAX as usize) as u16;
        }
        self.clear_selection();
    }

    pub fn set_hunks_only(&mut self, hunks_only: bool, visible_rows: usize) {
        if self.session.diff_settings.hunks_only == hunks_only {
            return;
        }
        self.session.diff_settings.hunks_only = hunks_only;
        if !self.session.has_cached_diff() {
            return;
        }
        let scroll = self.scroll as usize;
        let focused_row = match self.diff_focus.as_ref() {
            Some(DiffFocus::Hunk(hunk)) => self.hunks_ref().get(*hunk).copied(),
            Some(DiffFocus::Thread(id)) => self
                .session
                .thread_by_id(id)
                .and_then(|t| thread_row_span(self.side_by_side_ref(), &t.target))
                .map(|(start, _)| start),
            None => None,
        }
        .filter(|row| (scroll..scroll + visible_rows).contains(row));
        self.rebuild_rows_keeping_in_place(focused_row.unwrap_or(scroll));
    }

    pub fn side_by_side_ref(&self) -> &[DiffLine] {
        self.session.side_by_side_ref()
    }

    pub fn hunks_ref(&self) -> &[usize] {
        self.session.hunks_ref()
    }

    pub fn line_stats(&self) -> LineStats {
        self.session.line_stats()
    }

    pub fn max_line_widths(&self) -> (usize, usize) {
        self.session.max_line_widths()
    }

    pub fn update_search_matches(&mut self) {
        self.ensure_cache();
        self.session.update_search_matches(self.diff_fullscreen);
    }

    pub fn total_lines(&mut self) -> usize {
        self.ensure_cache();
        self.session.side_by_side_ref().len()
    }

    pub fn get_highlighters(&mut self) -> (&FileHighlighter, &FileHighlighter) {
        self.session.get_highlighters(self.current_file)
    }

    pub fn current_file_is_too_large_to_parse(&self) -> bool {
        self.session.file_is_too_large_to_parse(self.current_file)
    }

    pub fn highlighters_ref(&self) -> Option<(&FileHighlighter, &FileHighlighter)> {
        self.session.highlighters_ref()
    }

    pub fn invalidate_cache(&mut self) {
        self.session.invalidate_cache();
    }

    pub fn clear_selection(&mut self) {
        self.diff_panel_focus = None;
        self.selection = Selection::default();
        self.line_select = None;
        self.is_dragging = false;
    }

    pub fn start_selection(&mut self, side: DiffSide, pos: CursorPosition, mode: SelectionMode) {
        self.diff_panel_focus = Some(side);
        self.selection = Selection {
            side: Some(side),
            anchor: pos,
            head: pos,
            mode,
        };
        self.line_select = None;
        self.is_dragging = true;
    }

    pub fn start_keyboard_line_select(&mut self, side: DiffSide, line: usize) {
        self.diff_panel_focus = Some(side);
        let pos = CursorPosition { line, column: 0 };
        self.selection = Selection {
            side: Some(side),
            anchor: pos,
            head: pos,
            mode: SelectionMode::Line,
        };
        self.line_select = Some(LineSelectMode::Cursor);
        self.is_dragging = false;
    }

    pub fn extend_selection(&mut self, pos: CursorPosition) {
        if self.is_dragging {
            self.selection.head = pos;
        }
    }

    pub fn end_drag(&mut self) {
        self.is_dragging = false;
    }

    pub fn select_file(&mut self, file_index: usize) {
        self.current_file = file_index;
        self.diff_fullscreen = DiffFullscreen::None;
        self.clear_selection();
        self.invalidate_cache();

        self.ensure_cache();
        let hunks = self.hunks_ref().to_vec();
        let whole_file_single_hunk = self
            .session
            .file_diffs
            .get(file_index)
            .is_some_and(|d| d.is_new_file() || d.is_deleted_file());
        let has_open_threads = self
            .session
            .file_diffs
            .get(file_index)
            .is_some_and(|d| self.has_displayed_open_threads(&d.filename));

        self.h_scroll = 0;
        if whole_file_single_hunk && has_open_threads {
            self.scroll = 0;
            self.diff_focus = None;
        } else if let Some(&first_hunk) = hunks.first() {
            self.scroll = (first_hunk as u16).saturating_sub(5);
            self.diff_focus = Some(DiffFocus::Hunk(0));
        } else {
            self.scroll = 0;
            self.diff_focus = self.nav_stops_ref().into_iter().next().map(|s| s.focus);
        }
    }
}
