use std::collections::HashMap;
use std::ops::RangeInclusive;

use tree_sitter::{Parser, Tree};

use crate::diff::context::get_language_context;
use crate::diff::highlight::{too_large_to_parse, FileHighlighter};
use crate::diff::{ComputedDiff, DiffFullscreen, DiffLine, DiffPanelFocus, LineStats};
use crate::review::AnnotationTarget;
use crate::ui::coordinates::{CursorPosition, Selection, SelectionMode};

use super::AppState;

#[derive(Debug, Default)]
pub struct TreeCache {
    pub old_file_trees: HashMap<String, Tree>,
    pub new_file_trees: HashMap<String, Tree>,
}

impl AppState {
    pub fn get_hunks(&mut self) -> &[usize] {
        self.ensure_cache();
        self.hunks_ref()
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
        let focused_hunk_row = self
            .focused_hunk
            .and_then(|hunk| self.hunks_ref().get(hunk).copied())
            .filter(|row| (scroll..scroll + visible_rows).contains(row));
        self.rebuild_rows_keeping_in_place(focused_hunk_row.unwrap_or(scroll));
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
        self.is_dragging = false;
        self.show_selection_tooltip = false;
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
        self.is_dragging = true;
    }

    pub fn extend_selection(&mut self, pos: CursorPosition) {
        if self.is_dragging {
            self.selection.head = pos;
        }
    }

    pub fn end_drag(&mut self) {
        self.is_dragging = false;
        if self.selection.is_active() && self.selection.anchor != self.selection.head {
            self.show_selection_tooltip = true;
        }
    }

    pub fn select_file(&mut self, file_index: usize) {
        self.current_file = file_index;
        self.diff_fullscreen = DiffFullscreen::None;
        self.clear_selection();
        self.invalidate_cache();

        let hunks = self.get_hunks().to_vec();
        self.scroll = hunks
            .first()
            .map(|&h| (h as u16).saturating_sub(5))
            .unwrap_or(0);
        self.h_scroll = 0;
        self.focused_hunk = (!hunks.is_empty()).then_some(0);
    }
}

pub fn adjust_scroll_to_line(
    line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    let margin = 10usize;
    let scroll_usize = scroll as usize;
    let content_height = visible_height.saturating_sub(2);
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;

    let new_scroll = if line < scroll_usize + margin {
        line.saturating_sub(margin).min(u16::MAX as usize) as u16
    } else if line >= scroll_usize + content_height.saturating_sub(margin) {
        line.saturating_sub(content_height.saturating_sub(margin).saturating_sub(1))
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
    let content_height = visible_height.saturating_sub(2);
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;

    if hunk_line < scroll_usize + top_margin {
        return (hunk_line.saturating_sub(top_margin).min(u16::MAX as usize) as u16)
            .min(max_scroll);
    }

    if hunk_line >= scroll_usize + content_height.saturating_sub(bottom_margin) {
        return (hunk_line
            .saturating_sub(
                content_height
                    .saturating_sub(bottom_margin)
                    .saturating_sub(1),
            )
            .min(u16::MAX as usize) as u16)
            .min(max_scroll);
    }

    scroll
}
