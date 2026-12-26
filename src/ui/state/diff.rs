use crate::diff::highlight::FileHighlighter;
use crate::diff::{
    hunk_lines_on, ActiveDiffLayout, DiffFullscreen, DiffLayout, DiffRowRef, DiffRows, DiffSide,
};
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
    rows: DiffRows<'_>,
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

fn row_anchor_line(row: DiffRowRef<'_>) -> Option<(DiffSide, usize)> {
    row.line_number(DiffSide::New)
        .map(|line| (DiffSide::New, line))
        .or_else(|| {
            row.line_number(DiffSide::Old)
                .map(|line| (DiffSide::Old, line))
        })
}

fn anchor_at(
    rows: DiffRows<'_>,
    from_row: usize,
    scroll: usize,
) -> Option<(usize, (DiffSide, usize))> {
    rows.iter()
        .enumerate()
        .skip(from_row)
        .find_map(|(row, shown)| Some((row.saturating_sub(scroll), row_anchor_line(shown)?)))
}

fn find_scroll_for_anchor(rows: DiffRows<'_>, anchor: (usize, (DiffSide, usize))) -> usize {
    let (rows_below_top, (side, line)) = anchor;
    rows.iter()
        .position(|row| row.line_number(side).is_some_and(|shown| shown >= line))
        .unwrap_or(rows.len().saturating_sub(1))
        .saturating_sub(rows_below_top)
}

impl AppState {
    pub fn effective_fullscreen(&self) -> DiffFullscreen {
        self.session
            .file_diffs
            .get(self.current_file)
            .map_or(self.diff_fullscreen, |d| {
                d.effective_fullscreen(self.diff_fullscreen)
            })
    }

    pub fn is_unified_view(&self) -> bool {
        self.active_layout == ActiveDiffLayout::Unified
            && self.effective_fullscreen() == DiffFullscreen::None
    }

    pub fn is_side_by_side_view(&self) -> bool {
        self.active_layout == ActiveDiffLayout::Split
            && self.effective_fullscreen() == DiffFullscreen::None
    }

    pub fn active_rows(&self) -> DiffRows<'_> {
        self.session.rows_for(self.is_unified_view())
    }

    pub fn active_hunks(&self) -> &[usize] {
        self.session.hunks_for(self.is_unified_view())
    }

    pub fn set_diff_layout(&mut self, layout: DiffLayout) {
        self.diff_layout = layout;
        match layout {
            DiffLayout::Split => {
                self.set_active_layout(ActiveDiffLayout::Split);
            }
            DiffLayout::Unified => {
                self.set_active_layout(ActiveDiffLayout::Unified);
            }
            DiffLayout::Auto => {}
        }
    }

    pub fn set_active_layout(&mut self, next: ActiveDiffLayout) -> bool {
        if self.active_layout == next {
            return false;
        }
        let was_unified = self.is_unified_view();
        self.active_layout = next;
        let now_unified = self.is_unified_view();
        if was_unified != now_unified {
            self.reanchor_scroll_across_views(was_unified, now_unified);
        }
        true
    }

    pub fn set_diff_fullscreen(&mut self, next: DiffFullscreen) {
        if self.diff_fullscreen == next {
            return;
        }
        let was_unified = self.is_unified_view();
        self.diff_fullscreen = next;
        let now_unified = self.is_unified_view();
        if was_unified != now_unified {
            self.reanchor_scroll_across_views(was_unified, now_unified);
        }
    }

    fn reanchor_scroll_across_views(&mut self, was_unified: bool, now_unified: bool) {
        self.clear_selection();
        if !self.session.has_cached_diff() {
            return;
        }
        let scroll = self.scroll as usize;
        if scroll > 0 {
            let anchor = anchor_at(self.session.rows_for(was_unified), scroll, scroll);
            let new_rows = self.session.rows_for(now_unified);
            let next_scroll = match anchor {
                Some(anchor) if !new_rows.is_empty() => find_scroll_for_anchor(new_rows, anchor),
                _ => scroll.min(new_rows.len().saturating_sub(1)),
            };
            self.scroll = next_scroll.min(u16::MAX as usize) as u16;
        }
    }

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
        self.active_hunks()
    }

    pub fn get_nav_stops(&mut self) -> Vec<DiffNavStop> {
        self.ensure_cache();
        self.nav_stops_ref()
    }

    fn displayed_open_threads<'a>(
        &'a self,
        filename: &str,
    ) -> Vec<(usize, &'a Thread, Option<usize>)> {
        let rows = self.active_rows();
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
                let (start_row, _) = thread_row_span(self.active_rows(), &thread.target)?;
                Some((1, start_row, 1, thread_idx))
            }
        }
    }

    fn has_displayed_open_threads(&self, filename: &str) -> bool {
        let rows = self.active_rows();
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
        let rows = self.active_rows();
        let hunks = self.active_hunks();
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
        let Some(&hunk_start) = self.active_hunks().get(hunk_idx) else {
            return HunkThreads::None;
        };
        let rows = self.active_rows();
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
        let rows = self.active_rows();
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
            if let Some(hunk_idx) = (0..self.active_hunks().len()).find(|&h_idx| {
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
                    let hunk_count = self.active_hunks().len();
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
                let hunk_count = self.active_hunks().len();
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
        self.session.activate_file_cache(self.current_file);
        if !self.session.cached_diff_for(self.current_file) {
            self.session.build_rows(self.current_file);
        } else if self.session.pinned_ranges_changed(self.current_file) {
            self.rebuild_rows_keeping_in_place(self.scroll as usize);
        }
        self.session.ensure_syntax_trees(self.current_file);
    }

    fn rebuild_rows_keeping_in_place(&mut self, anchor_row: usize) {
        let scroll = self.scroll as usize;
        let previous_rows = self.active_rows();
        let previous_row_count = previous_rows.len();
        let anchor = anchor_at(previous_rows, anchor_row, scroll);

        self.session.build_rows(self.current_file);
        let rows = self.active_rows();
        if rows.len() == previous_row_count {
            return;
        }
        let scroll_keeping_anchor = anchor.map(|anchor| find_scroll_for_anchor(rows, anchor));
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
        let focused_canonical_hunk = self
            .focused_hunk()
            .map(|hunk| self.session.canonical_hunk_index(hunk));
        let focused_row = match self.diff_focus.as_ref() {
            Some(DiffFocus::Hunk(hunk)) => self.active_hunks().get(*hunk).copied(),
            Some(DiffFocus::Thread(id)) => self
                .session
                .thread_by_id(id)
                .and_then(|t| thread_row_span(self.active_rows(), &t.target))
                .map(|(start, _)| start),
            None => None,
        }
        .filter(|row| (scroll..scroll + visible_rows).contains(row));
        self.rebuild_rows_keeping_in_place(focused_row.unwrap_or(scroll));
        if let Some(canonical) = focused_canonical_hunk {
            let hunk_count = self.active_hunks().len();
            self.diff_focus = (0..hunk_count)
                .find(|&idx| self.session.canonical_hunk_index(idx) == canonical)
                .map(DiffFocus::Hunk);
        }
    }

    pub fn update_search_matches(&mut self) {
        self.ensure_cache();
        let fullscreen = self.effective_fullscreen();
        let unified = self.is_unified_view();
        self.session.update_search_matches(fullscreen, unified);
    }

    pub fn total_lines(&mut self) -> usize {
        self.ensure_cache();
        self.active_rows().len()
    }

    pub fn get_highlighters(&mut self) -> (&FileHighlighter, &FileHighlighter) {
        self.session.get_highlighters(self.current_file)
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
        self.session.activate_file_cache(file_index);

        self.ensure_cache();
        let first_hunk = self.active_hunks().first().copied();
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
        } else if let Some(first_hunk) = first_hunk {
            self.scroll = (first_hunk as u16).saturating_sub(5);
            self.diff_focus = Some(DiffFocus::Hunk(0));
        } else {
            self.scroll = 0;
            self.diff_focus = self.nav_stops_ref().into_iter().next().map(|s| s.focus);
        }
    }
}
