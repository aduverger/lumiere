use std::collections::HashMap;
use std::ops::RangeInclusive;

use tree_sitter::{Parser, Tree};

use crate::diff::context::get_language_context;
use crate::diff::highlight::{too_large_to_parse, FileHighlighter};
use crate::diff::{
    hunk_lines_on, ComputedDiff, DiffFullscreen, DiffLine, DiffPanelFocus, LineStats,
};
use crate::review::{AnnotationTarget, Thread};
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

pub fn find_thread_anchor_row(rows: &[DiffLine], target: &AnnotationTarget) -> Option<usize> {
    let AnnotationTarget::LineRange {
        panel, end_line, ..
    } = target
    else {
        return None;
    };
    rows.iter()
        .position(|dl| dl.line_number(*panel) == Some(*end_line))
}

pub fn thread_row_span(rows: &[DiffLine], target: &AnnotationTarget) -> Option<(usize, usize)> {
    let AnnotationTarget::LineRange {
        panel,
        start_line,
        end_line,
    } = target
    else {
        return None;
    };
    let end_row = find_thread_anchor_row(rows, target)?;
    let start_row = rows[..=end_row]
        .iter()
        .position(|dl| {
            dl.line_number(*panel)
                .is_some_and(|n| n >= *start_line && n <= *end_line)
        })
        .unwrap_or(end_row);
    Some((start_row, end_row))
}

fn thread_overlaps_hunk(
    rows: &[DiffLine],
    hunk_start: usize,
    filename: &str,
    thread: &Thread,
) -> bool {
    [DiffPanelFocus::New, DiffPanelFocus::Old]
        .into_iter()
        .any(|panel| {
            hunk_lines_on(rows, hunk_start, panel).is_some_and(|(start_line, end_line)| {
                thread.overlaps(
                    filename,
                    &AnnotationTarget::LineRange {
                        panel,
                        start_line,
                        end_line,
                    },
                )
            })
        })
}

#[derive(Debug, Default)]
pub struct TreeCache {
    pub old_file_trees: HashMap<String, Tree>,
    pub new_file_trees: HashMap<String, Tree>,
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
        self.threads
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
        let filename = self.file_diffs.get(self.current_file)?.filename.as_str();
        let (thread_idx, thread) = self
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
        self.threads.iter().any(|thread| {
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
        let mut matches = self.threads.iter().filter(|thread| {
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
            .file_diffs
            .get(self.current_file)
            .filter(|d| !d.is_binary)?;
        let thread = self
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
        let Some(diff) = self.file_diffs.get(self.current_file) else {
            self.diff_focus = None;
            return;
        };
        if !diff.loaded || diff.is_binary {
            self.diff_focus = None;
            return;
        }
        self.ensure_cache();
        let whole_file_single_hunk = self
            .file_diffs
            .get(self.current_file)
            .is_some_and(|d| d.is_new_file() || d.is_deleted_file());
        let has_open_threads = self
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
        if self.file_diffs.is_empty() {
            return;
        }
        let cached_for_current = self
            .cached_diff
            .as_ref()
            .is_some_and(|c| c.file_index == self.current_file);
        if !cached_for_current {
            self.build_rows();
            self.parse_syntax_trees();
        } else if self
            .cached_diff
            .as_ref()
            .is_some_and(|c| c.pinned_ranges != self.thread_line_ranges())
        {
            self.rebuild_rows_keeping_in_place(self.scroll as usize);
        }
    }

    fn build_rows(&mut self) {
        let current = self.current_file;
        let diff = &self.file_diffs[current];
        let pinned_ranges = self.thread_line_ranges();
        self.cached_diff = Some(ComputedDiff::build(
            current,
            diff,
            &self.settings,
            pinned_ranges,
        ));
    }

    fn thread_line_ranges(&self) -> Vec<(DiffPanelFocus, RangeInclusive<usize>)> {
        let Some(diff) = self.file_diffs.get(self.current_file) else {
            return Vec::new();
        };
        if !self.settings.hunks_only {
            return Vec::new();
        }
        self.threads
            .iter()
            .filter(|thread| thread.filename == diff.filename)
            .filter_map(|thread| match &thread.target {
                AnnotationTarget::LineRange {
                    panel,
                    start_line,
                    end_line,
                } => Some((*panel, *start_line..=*end_line)),
                AnnotationTarget::File => None,
            })
            .collect()
    }

    fn rebuild_rows_keeping_in_place(&mut self, anchor_row: usize) {
        let line_of = |row: &DiffLine| {
            let line_on = |panel: DiffPanelFocus| row.line_number(panel).map(|line| (panel, line));
            line_on(DiffPanelFocus::New).or_else(|| line_on(DiffPanelFocus::Old))
        };
        let scroll = self.scroll as usize;
        let previous_rows = self.side_by_side_ref();
        let previous_row_count = previous_rows.len();
        let anchor = previous_rows
            .iter()
            .enumerate()
            .skip(anchor_row)
            .find_map(|(row, shown)| Some((row.saturating_sub(scroll), line_of(shown)?)));

        self.build_rows();
        self.search_dirty = true;
        let rows = self.side_by_side_ref();
        if rows.len() == previous_row_count {
            return;
        }
        let scroll_keeping_anchor = anchor.map(|(rows_below_top, (panel, line))| {
            rows.iter()
                .position(|row| row.line_number(panel).is_some_and(|shown| shown >= line))
                .unwrap_or(rows.len().saturating_sub(1))
                .saturating_sub(rows_below_top)
        });
        if let Some(scroll) = scroll_keeping_anchor {
            self.scroll = scroll.min(u16::MAX as usize) as u16;
        }
        self.clear_selection();
    }

    pub fn set_hunks_only(&mut self, hunks_only: bool, visible_rows: usize) {
        if self.settings.hunks_only == hunks_only {
            return;
        }
        self.settings.hunks_only = hunks_only;
        if self.cached_diff.is_none() {
            return;
        }
        let scroll = self.scroll as usize;
        let focused_row = match self.diff_focus.as_ref() {
            Some(DiffFocus::Hunk(hunk)) => self.hunks_ref().get(*hunk).copied(),
            Some(DiffFocus::Thread(id)) => self
                .thread_by_id(id)
                .and_then(|t| thread_row_span(self.side_by_side_ref(), &t.target))
                .map(|(start, _)| start),
            None => None,
        }
        .filter(|row| (scroll..scroll + visible_rows).contains(row));
        self.rebuild_rows_keeping_in_place(focused_row.unwrap_or(scroll));
    }

    fn parse_syntax_trees(&mut self) {
        let diff = &self.file_diffs[self.current_file];
        if self.current_file_is_too_large_to_parse() {
            self.cached_trees.old_file_trees.remove(&diff.filename);
            self.cached_trees.new_file_trees.remove(&diff.filename);
            return;
        }
        let Some(lang_ctx) = get_language_context(&diff.filename) else {
            return;
        };
        let mut parser = Parser::new();
        if parser.set_language(&lang_ctx.language).is_err() {
            return;
        }
        let filename = diff.filename.clone();
        if let Some(tree) = parser.parse(&diff.old_content, None) {
            self.cached_trees
                .old_file_trees
                .insert(filename.clone(), tree);
        }
        if let Some(tree) = parser.parse(&diff.new_content, None) {
            self.cached_trees.new_file_trees.insert(filename, tree);
        }
    }

    pub fn side_by_side_ref(&self) -> &[DiffLine] {
        self.cached_diff.as_ref().map_or(&[], |c| c.rows.as_slice())
    }

    pub fn hunks_ref(&self) -> &[usize] {
        self.cached_diff
            .as_ref()
            .map_or(&[], |c| c.hunks.as_slice())
    }

    pub fn line_stats(&self) -> LineStats {
        self.cached_diff
            .as_ref()
            .map_or_else(LineStats::default, |c| c.stats)
    }

    pub fn max_line_widths(&self) -> (usize, usize) {
        self.cached_diff
            .as_ref()
            .map_or((0, 0), |c| (c.max_old_width, c.max_new_width))
    }

    pub fn update_search_matches(&mut self) {
        self.ensure_cache();
        if self.search_dirty {
            let sbs = self
                .cached_diff
                .as_ref()
                .map_or(&[][..], |c| c.rows.as_slice());
            self.search_state.update_matches(sbs, self.diff_fullscreen);
            self.search_dirty = false;
        }
    }

    pub fn mark_search_dirty(&mut self) {
        self.search_dirty = true;
    }

    pub fn total_lines(&mut self) -> usize {
        self.ensure_cache();
        self.cached_diff.as_ref().map_or(0, |c| c.rows.len())
    }

    pub fn get_highlighters(&mut self) -> (&FileHighlighter, &FileHighlighter) {
        let current = self.current_file;
        let needs_recompute =
            !matches!(&self.cached_highlighters, Some((f, _, _)) if *f == current);
        if needs_recompute {
            let diff = &self.file_diffs[current];
            let (old_hl, new_hl) = if self.current_file_is_too_large_to_parse() {
                (FileHighlighter::default(), FileHighlighter::default())
            } else {
                (
                    FileHighlighter::new(&diff.old_content, &diff.filename),
                    FileHighlighter::new(&diff.new_content, &diff.filename),
                )
            };
            self.cached_highlighters = Some((current, old_hl, new_hl));
        }
        let (_, old_hl, new_hl) = self.cached_highlighters.as_ref().unwrap();
        (old_hl, new_hl)
    }

    pub fn current_file_is_too_large_to_parse(&self) -> bool {
        self.file_diffs
            .get(self.current_file)
            .is_some_and(|diff| too_large_to_parse(&diff.old_content, &diff.new_content))
    }

    pub fn highlighters_ref(&self) -> Option<(&FileHighlighter, &FileHighlighter)> {
        self.cached_highlighters
            .as_ref()
            .map(|(_, old_hl, new_hl)| (old_hl, new_hl))
    }

    pub fn invalidate_cache(&mut self) {
        self.cached_diff = None;
        self.cached_highlighters = None;
        self.search_dirty = true;
        self.content_row_offset = 0;
        self.annotation_overlay_gaps.clear();
        self.annotation_rects.clear();
        self.editor_rect = None;
    }

    pub fn adjust_for_overlay_gaps(&self, content_y: usize) -> Option<usize> {
        let mut cumulative = 0;
        for &(after_line, gap_height) in &self.annotation_overlay_gaps {
            let gap_screen_start = after_line + 1 + cumulative;
            let gap_screen_end = gap_screen_start + gap_height;
            if content_y < gap_screen_start {
                break;
            }
            if content_y < gap_screen_end {
                return None;
            }
            cumulative += gap_height;
        }
        Some(content_y - cumulative)
    }

    pub fn adjust_for_overlay_gaps_clamped(&self, content_y: usize) -> usize {
        let mut cumulative = 0;
        for &(after_line, gap_height) in &self.annotation_overlay_gaps {
            let gap_screen_start = after_line + 1 + cumulative;
            let gap_screen_end = gap_screen_start + gap_height;
            if content_y < gap_screen_start {
                break;
            }
            if content_y < gap_screen_end {
                return after_line;
            }
            cumulative += gap_height;
        }
        content_y - cumulative
    }

    pub fn clear_selection(&mut self) {
        self.diff_panel_focus = DiffPanelFocus::None;
        self.selection = Selection::default();
        self.line_select = None;
        self.is_dragging = false;
    }

    pub fn start_selection(
        &mut self,
        panel: DiffPanelFocus,
        pos: CursorPosition,
        mode: SelectionMode,
    ) {
        self.diff_panel_focus = panel;
        self.selection = Selection {
            panel,
            anchor: pos,
            head: pos,
            mode,
        };
        self.line_select = None;
        self.is_dragging = true;
    }

    pub fn start_keyboard_line_select(&mut self, panel: DiffPanelFocus, line: usize) {
        self.diff_panel_focus = panel;
        let pos = CursorPosition { line, column: 0 };
        self.selection = Selection {
            panel,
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
            .file_diffs
            .get(file_index)
            .is_some_and(|d| d.is_new_file() || d.is_deleted_file());
        let has_open_threads = self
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

pub fn adjust_scroll_for_cursor(
    line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    if visible_height == 0 {
        return scroll;
    }
    let margin = 3usize.min(visible_height / 4);
    let scroll_usize = scroll as usize;
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;
    let new_scroll = if line < scroll_usize + margin {
        line.saturating_sub(margin)
    } else if line >= scroll_usize + visible_height.saturating_sub(margin) {
        line.saturating_sub(visible_height.saturating_sub(margin).saturating_sub(1))
    } else {
        scroll_usize
    };
    (new_scroll.min(u16::MAX as usize) as u16).min(max_scroll)
}

pub fn adjust_scroll_to_line(
    line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    let margin = 10usize;
    let scroll_usize = scroll as usize;
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;

    let new_scroll = if line < scroll_usize + margin {
        line.saturating_sub(margin).min(u16::MAX as usize) as u16
    } else if line >= scroll_usize + visible_height.saturating_sub(margin) {
        line.saturating_sub(visible_height.saturating_sub(margin).saturating_sub(1))
            .min(u16::MAX as usize) as u16
    } else {
        scroll
    };
    new_scroll.min(max_scroll)
}

pub fn adjust_scroll_for_hunk(
    hunk_line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    let top_margin = 5usize;
    let bottom_margin = 25usize;
    let scroll_usize = scroll as usize;
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;

    if hunk_line < scroll_usize + top_margin {
        return (hunk_line.saturating_sub(top_margin).min(u16::MAX as usize) as u16)
            .min(max_scroll);
    }

    if hunk_line >= scroll_usize + visible_height.saturating_sub(bottom_margin) {
        return (hunk_line
            .saturating_sub(
                visible_height
                    .saturating_sub(bottom_margin)
                    .saturating_sub(1),
            )
            .min(u16::MAX as usize) as u16)
            .min(max_scroll);
    }

    scroll
}
