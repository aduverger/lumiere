use ratatui::prelude::*;

use crate::diff::context::count_context_lines;
use crate::diff::{ActiveDiffLayout, DiffFullscreen, DiffLayout, DiffSide};
use crate::review::AnnotationTarget;
use crate::ui::coordinates::VisualColumnSpan;
use crate::ui::editor::AnnotationEditor;
use crate::ui::state::{find_thread_anchor_row, thread_row_span, AppState};
use crate::ui::theme;
use crate::ui::views::diff_lines::{top_line_position, wrapped_line_row_count};
use crate::ui::views::overlays::{
    file_slots_height, FileOverlayCtx, OverlayCache, OverlayRenderTarget, OverlaySlot,
};

pub const BOTTOM_OVERSCROLL: usize = 5;
pub const EDITOR_BOTTOM_PADDING: usize = 4;
pub const EDITOR_TOP_CONTEXT: usize = 5;

fn shift_rect_down(rect: Rect, rows: u16) -> Rect {
    let inset = rows.min(rect.height);
    Rect::new(
        rect.x,
        rect.y.saturating_add(inset),
        rect.width,
        rect.height.saturating_sub(inset),
    )
}

#[derive(Clone, Copy, Debug)]
pub struct DiffPaneGeometry {
    pub header: Option<Rect>,
    pub sidebar: Option<Rect>,
    pub main: Rect,
    pub footer: Rect,
    pub old: Option<Rect>,
    pub new: Option<Rect>,
    pub unified: bool,
}

impl DiffPaneGeometry {
    pub const GUTTER_WIDTH: u16 = 5;
    pub const INDICATOR_WIDTH: u16 = 1;
    /// `indicator (1) + old (4) + space (1) + new (4) + space (1) + sign (1) + space (1)`.
    pub const UNIFIED_PREFIX_WIDTH: u16 = 13;
    pub const MIN_SIDEBAR_WIDTH: u16 = 12;

    pub fn clamp_sidebar_width(width: u16, term_width: u16) -> u16 {
        let max_width = term_width / 2;
        let min_width = Self::MIN_SIDEBAR_WIDTH.min(max_width);
        width.clamp(min_width, max_width)
    }

    pub fn sidebar_width_for(
        term_width: u16,
        show_sidebar: bool,
        custom_width: Option<u16>,
    ) -> u16 {
        if !show_sidebar {
            return 0;
        }
        match custom_width {
            Some(width) => Self::clamp_sidebar_width(width, term_width),
            None => (term_width / 4).clamp(20, 35),
        }
    }

    pub fn main_width_for(
        term_width: u16,
        show_sidebar: bool,
        custom_sidebar_width: Option<u16>,
    ) -> u16 {
        term_width.saturating_sub(Self::sidebar_width_for(
            term_width,
            show_sidebar,
            custom_sidebar_width,
        ))
    }

    pub fn for_state(state: &AppState, area: Rect) -> Self {
        Self::calculate(
            area,
            state.session.is_stacked(),
            state.show_sidebar,
            state.sidebar_width,
            state.effective_fullscreen(),
            state.diff_layout,
        )
    }

    pub fn calculate(
        area: Rect,
        stacked_mode: bool,
        show_sidebar: bool,
        custom_sidebar_width: Option<u16>,
        diff_fullscreen: DiffFullscreen,
        diff_layout: DiffLayout,
    ) -> Self {
        let (header_area, content_area, footer_area) = if stacked_mode {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Min(0),
                    Constraint::Length(1),
                ])
                .split(area);
            (Some(chunks[0]), chunks[1], chunks[2])
        } else {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(0), Constraint::Length(1)])
                .split(area);
            (None, chunks[0], chunks[1])
        };

        let (sidebar_area, main_area) = if show_sidebar {
            let sidebar_width = Self::sidebar_width_for(area.width, true, custom_sidebar_width);
            let main_chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(sidebar_width), Constraint::Min(0)])
                .split(content_area);
            (Some(main_chunks[0]), main_chunks[1])
        } else {
            (None, content_area)
        };

        let unified = diff_fullscreen == DiffFullscreen::None
            && diff_layout.resolve(main_area.width) == ActiveDiffLayout::Unified;

        let (old_area, new_area) = if unified {
            (None, None)
        } else {
            match diff_fullscreen {
                DiffFullscreen::OldOnly => (Some(main_area), None),
                DiffFullscreen::NewOnly => (None, Some(main_area)),
                DiffFullscreen::None => {
                    let content_chunks = Layout::default()
                        .direction(Direction::Horizontal)
                        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
                        .split(main_area);
                    (Some(content_chunks[0]), Some(content_chunks[1]))
                }
            }
        };

        Self {
            header: header_area,
            sidebar: sidebar_area,
            main: main_area,
            footer: footer_area,
            old: old_area,
            new: new_area,
            unified,
        }
    }

    /// Shifts the main diff pane(s) downward by `rows`, leaving `header`, `sidebar`, and `footer`
    /// untouched so a top scope bar can sit directly above `[2]`.
    #[must_use]
    pub fn with_main_top_inset(mut self, rows: u16) -> Self {
        self.main = shift_rect_down(self.main, rows);
        self.old = self.old.map(|r| shift_rect_down(r, rows));
        self.new = self.new.map(|r| shift_rect_down(r, rows));
        self
    }

    pub fn viewport_height_for(term_height: u16, stacked_mode: bool) -> usize {
        term_height.saturating_sub(3 + u16::from(stacked_mode)) as usize
    }

    pub fn sidebar_visible_height_for(term_height: u16, stacked_mode: bool) -> usize {
        Self::viewport_height_for(term_height, stacked_mode)
    }

    pub fn sidebar_inner_rect(&self) -> Option<Rect> {
        self.sidebar.map(|a| {
            Rect::new(
                a.x.saturating_add(1),
                a.y.saturating_add(1),
                a.width.saturating_sub(1),
                a.height.saturating_sub(2),
            )
        })
    }

    pub fn is_sidebar_border(&self, column: u16, row: u16) -> bool {
        self.sidebar.is_some_and(|sidebar| {
            column == self.main.x
                && row >= sidebar.y
                && row < sidebar.y.saturating_add(sidebar.height)
        })
    }

    pub fn viewport_height(&self) -> usize {
        self.main.height.saturating_sub(2) as usize
    }

    pub fn diff_content_top_y(&self) -> u16 {
        self.main.y.saturating_add(1)
    }

    pub fn is_unified(&self) -> bool {
        self.unified
    }

    pub fn is_side_by_side(&self) -> bool {
        !self.unified && self.old.is_some() && self.new.is_some()
    }

    pub fn unified_inner_rect(&self) -> Rect {
        Rect::new(
            self.main.x.saturating_add(1),
            self.main.y.saturating_add(1),
            self.main.width.saturating_sub(2),
            self.main.height.saturating_sub(2),
        )
    }

    pub fn is_in_unified_gutter(&self, x: u16) -> bool {
        let inner = self.unified_inner_rect();
        inner.width > 0 && x >= inner.x && x < inner.x.saturating_add(Self::UNIFIED_PREFIX_WIDTH)
    }

    pub fn unified_row_target_width(&self) -> usize {
        self.unified_inner_rect().width as usize
    }

    pub fn panel_inner_rect(&self, side: DiffSide) -> Option<Rect> {
        match side {
            DiffSide::Old => self.old.map(|a| {
                Rect::new(
                    a.x.saturating_add(1),
                    a.y.saturating_add(1),
                    a.width.saturating_sub(2),
                    a.height.saturating_sub(2),
                )
            }),
            DiffSide::New => self.new.map(|a| {
                let left_border = u16::from(self.old.is_none());
                Rect::new(
                    a.x.saturating_add(left_border),
                    a.y.saturating_add(1),
                    a.width.saturating_sub(left_border + 1),
                    a.height.saturating_sub(2),
                )
            }),
        }
    }

    pub fn panel_prefix_width(&self, side: DiffSide) -> u16 {
        match side {
            DiffSide::Old => Self::INDICATOR_WIDTH + Self::GUTTER_WIDTH,
            DiffSide::New if self.old.is_none() => Self::INDICATOR_WIDTH + Self::GUTTER_WIDTH,
            DiffSide::New => Self::GUTTER_WIDTH,
        }
    }

    pub fn panel_at_x(&self, x: u16) -> Option<DiffSide> {
        for side in [DiffSide::Old, DiffSide::New] {
            if let Some(inner) = self.panel_inner_rect(side) {
                if inner.width > 0 && x >= inner.x && x < inner.x.saturating_add(inner.width) {
                    return Some(side);
                }
            }
        }
        None
    }

    pub fn is_in_gutter(&self, x: u16, side: DiffSide) -> bool {
        let Some(inner) = self.panel_inner_rect(side) else {
            return false;
        };
        inner.width > 0 && x >= inner.x && x < inner.x.saturating_add(self.panel_prefix_width(side))
    }

    fn column_in_rect(
        inner: Rect,
        prefix: u16,
        x: u16,
        h_scroll: u16,
        col_span: VisualColumnSpan,
    ) -> usize {
        let rel_x = x.saturating_sub(inner.x);
        if rel_x < prefix {
            return col_span.col_start;
        }
        if col_span.col_start == usize::MAX {
            return usize::MAX;
        }
        let code_x = (rel_x - prefix) as usize;
        let offset = code_x
            .saturating_sub(col_span.continuation_indent as usize)
            .min(col_span.char_len as usize);
        col_span
            .col_start
            .saturating_add(offset)
            .saturating_add(h_scroll as usize)
    }

    pub fn content_column_at(
        &self,
        side: DiffSide,
        x: u16,
        h_scroll: u16,
        col_span: VisualColumnSpan,
    ) -> usize {
        let Some(inner) = self.panel_inner_rect(side) else {
            return 0;
        };
        Self::column_in_rect(inner, self.panel_prefix_width(side), x, h_scroll, col_span)
    }

    pub fn unified_content_column_at(
        &self,
        x: u16,
        h_scroll: u16,
        col_span: VisualColumnSpan,
    ) -> usize {
        Self::column_in_rect(
            self.unified_inner_rect(),
            Self::UNIFIED_PREFIX_WIDTH,
            x,
            h_scroll,
            col_span,
        )
    }

    pub fn overlay_target(&self, target: &AnnotationTarget) -> OverlayRenderTarget {
        let is_side_by_side = self.is_side_by_side();
        match target {
            AnnotationTarget::File => {
                let render_area = self.old.or(self.new).unwrap_or(self.main);
                let width = match (self.old, self.new) {
                    (Some(old), Some(new)) => old.width.saturating_add(new.width).saturating_sub(2),
                    _ => render_area.width.saturating_sub(2),
                };
                OverlayRenderTarget {
                    x: render_area.x + 1,
                    start_y: render_area.y + 1,
                    width,
                    max_area: self.main,
                    suppress_gutter: false,
                }
            }
            AnnotationTarget::LineRange { side, .. } => {
                let is_new_panel = matches!(side, DiffSide::New);
                let panel_area = match side {
                    DiffSide::Old => self.old.unwrap_or(self.main),
                    DiffSide::New => self.new.unwrap_or(self.main),
                };
                OverlayRenderTarget {
                    x: panel_area.x + 1,
                    start_y: panel_area.y + 1,
                    width: panel_area.width.saturating_sub(2),
                    max_area: self.main,
                    suppress_gutter: is_new_panel && is_side_by_side,
                }
            }
        }
    }

    pub fn slot_width(&self, target: &AnnotationTarget) -> u16 {
        self.overlay_target(target).width
    }

    pub fn old_row_target_width(&self) -> usize {
        self.panel_inner_rect(DiffSide::Old)
            .map_or(0, |r| r.width as usize)
    }

    pub fn new_row_target_width(&self) -> usize {
        self.panel_inner_rect(DiffSide::New)
            .map_or(0, |r| r.width as usize)
    }
}

#[derive(Clone, Copy)]
struct EditorAnchor {
    end_row: usize,
    slots_before_editor: usize,
    editor_height: usize,
}

fn collect_viewport_overlays(
    state: &AppState,
    editor: Option<&AnnotationEditor>,
    diff: Option<&crate::diff::FileDiff>,
    geometry: &DiffPaneGeometry,
    viewport_height: usize,
    overlay_cache: &mut OverlayCache,
) -> (usize, Vec<(usize, usize)>, Option<EditorAnchor>) {
    let Some(diff) = diff.filter(|d| !d.is_binary) else {
        return (0, Vec::new(), None);
    };
    let rows = state.session.rows_for(geometry.unified);
    let has_overlays = editor.is_some_and(|e| e.filename == diff.filename)
        || state
            .session
            .threads
            .iter()
            .any(|t| t.filename == diff.filename);
    if !has_overlays || rows.is_empty() {
        return (0, Vec::new(), None);
    }

    let t = theme::get();
    let slot_width = |target: &AnnotationTarget| geometry.slot_width(target);
    let ctx = FileOverlayCtx {
        filename: &diff.filename,
        visible_height: viewport_height,
        tab_width: state.session.diff_settings.tab_width,
        max_inline_rows: state.ui_settings.max_inline_thread_rows,
        focused_thread_id: state.highlighted_thread_id(&diff.filename),
        theme: t,
    };
    let slots = overlay_cache.build_file_slots(&state.session.threads, editor, &ctx, &slot_width);
    let file_slots_height_total = file_slots_height(&slots.file_slots);

    let mut row_overlay_heights: Vec<(usize, usize)> = Vec::new();
    let mut editor_anchor = None;
    for slot in &slots.line_slots {
        let Some(row_idx) = find_thread_anchor_row(rows, slot.target()) else {
            continue;
        };
        let slot_h = slot.height();
        let entry_pos = row_overlay_heights
            .iter()
            .position(|(r, _)| *r == row_idx)
            .unwrap_or_else(|| {
                row_overlay_heights.push((row_idx, 0));
                row_overlay_heights.len() - 1
            });
        if matches!(slot, OverlaySlot::Editor(_)) {
            editor_anchor = Some(EditorAnchor {
                end_row: row_idx,
                slots_before_editor: row_overlay_heights[entry_pos].1,
                editor_height: slot_h,
            });
        }
        row_overlay_heights[entry_pos].1 += slot_h;
    }

    (file_slots_height_total, row_overlay_heights, editor_anchor)
}

pub struct DiffViewport<'a> {
    state: &'a AppState,
    geometry: DiffPaneGeometry,
    viewport_height: usize,
    file_slots_height: usize,
    row_overlay_heights: Vec<(usize, usize)>,
    editor_anchor: Option<EditorAnchor>,
}

impl<'a> DiffViewport<'a> {
    pub fn new(
        state: &'a AppState,
        editor: Option<&AnnotationEditor>,
        term_size: Rect,
        overlay_cache: &mut OverlayCache,
    ) -> Self {
        Self::with_main_top_inset(state, editor, term_size, overlay_cache, 0)
    }

    pub fn with_main_top_inset(
        state: &'a AppState,
        editor: Option<&AnnotationEditor>,
        term_size: Rect,
        overlay_cache: &mut OverlayCache,
        main_top_inset: u16,
    ) -> Self {
        let diff = state.session.file_diffs.get(state.current_file);
        let geometry =
            DiffPaneGeometry::for_state(state, term_size).with_main_top_inset(main_top_inset);
        let viewport_height = geometry.viewport_height();

        let (file_slots_height_total, row_overlay_heights, editor_anchor) =
            collect_viewport_overlays(
                state,
                editor,
                diff,
                &geometry,
                viewport_height,
                overlay_cache,
            );

        Self {
            state,
            geometry,
            viewport_height,
            file_slots_height: file_slots_height_total,
            row_overlay_heights,
            editor_anchor,
        }
    }

    pub fn base_max_scroll(total_rows: usize, viewport_height: usize) -> usize {
        if total_rows == 0 || viewport_height == 0 {
            return 0;
        }
        total_rows
            .saturating_sub(viewport_height.saturating_sub(BOTTOM_OVERSCROLL))
            .min(total_rows - 1)
    }

    #[cfg(test)]
    pub fn height(&self) -> usize {
        self.viewport_height
    }

    fn rows(&self) -> crate::diff::DiffRows<'_> {
        self.state.session.rows_for(self.geometry.unified)
    }

    pub fn max_scroll(&self) -> usize {
        let total_rows = self.rows().len();
        if total_rows == 0 || self.viewport_height == 0 {
            return 0;
        }
        let last_row = total_rows - 1;
        let budget = self.viewport_height.saturating_sub(BOTTOM_OVERSCROLL);
        self.fit_scroll_before(last_row, self.row_total_height(last_row), 0, budget)
    }

    pub fn is_row_visible(&self, row: usize, current_scroll: usize) -> bool {
        self.viewport_height > 0
            && self.range_fits_at(
                current_scroll,
                row,
                self.row_base_height(row),
                self.viewport_height,
            )
    }

    pub fn middle_visible_row(&self, current_scroll: usize) -> Option<usize> {
        let total_rows = self.rows().len();
        if total_rows == 0 || self.viewport_height == 0 {
            return None;
        }
        let start = current_scroll.min(total_rows - 1);
        let header = self.context_count_at(start) + self.file_slots_height;
        let content_rows = self.viewport_height.saturating_sub(header);
        let target_offset = content_rows / 2;
        let mut used = 0usize;
        let mut chosen = start;
        for row in start..total_rows {
            let row_h = self.row_base_height(row);
            if used + row_h > content_rows && row > start {
                break;
            }
            chosen = row;
            let total_h = row_h + self.overlay_height_after(row);
            if used + total_h > target_offset {
                break;
            }
            used += total_h;
        }
        Some(chosen)
    }

    pub fn scroll_to_row(&self, row: usize, current_scroll: usize) -> Option<usize> {
        let usable = self.usable_content_height(row);
        let margin = 3usize.min(usable / 4);
        self.scroll_to_row_with_margins(row, current_scroll, margin, margin)
    }

    pub fn scroll_to_search_match(&self, row: usize, current_scroll: usize) -> Option<usize> {
        let usable = self.usable_content_height(row);
        let top_margin = 5usize.min(usable / 4);
        let bottom_margin = 10usize.min(usable / 3);
        self.scroll_to_row_with_margins(row, current_scroll, top_margin, bottom_margin)
    }

    pub fn scroll_to_hunk(&self, row: usize, current_scroll: usize) -> Option<usize> {
        let usable = self.usable_content_height(row);
        let top_margin = 5usize.min(usable / 4);
        let bottom_margin = 25usize.min(usable * 2 / 3);
        self.scroll_to_row_with_margins(row, current_scroll, top_margin, bottom_margin)
    }

    fn usable_content_height(&self, row: usize) -> usize {
        let reserved =
            self.file_slots_height + self.row_base_height(row) + self.context_count_at(row);
        self.viewport_height.saturating_sub(reserved)
    }

    fn scroll_to_row_with_margins(
        &self,
        row: usize,
        current_scroll: usize,
        top_margin: usize,
        bottom_margin: usize,
    ) -> Option<usize> {
        if self.viewport_height == 0 {
            return None;
        }
        let row_height = self.row_base_height(row);
        let budget = self.viewport_height.saturating_sub(bottom_margin);

        let target = match self.visual_offset_from(current_scroll, row) {
            Some(offset) if current_scroll == 0 || offset >= top_margin => {
                let visual_bottom = self
                    .file_slots_height
                    .saturating_add(offset)
                    .saturating_add(row_height)
                    .saturating_add(self.context_count_at(current_scroll));
                if visual_bottom <= budget {
                    return None;
                }
                self.fit_scroll_before(row, row_height, current_scroll, budget)
            }
            _ => self.fit_scroll_with_top_margin(row, row_height, top_margin, budget),
        }
        .min(self.max_scroll());
        (target != current_scroll).then_some(target)
    }

    pub fn scroll_to_editor(&self, current_scroll: usize) -> Option<usize> {
        let anchor = self.editor_anchor?;
        if self.viewport_height == 0 {
            return None;
        }

        let anchor_height = self.row_base_height(anchor.end_row)
            + anchor.slots_before_editor
            + anchor.editor_height;
        let bottom_padding = EDITOR_BOTTOM_PADDING.min(
            self.viewport_height
                .saturating_sub(self.file_slots_height + anchor_height),
        );
        let budget = self.viewport_height.saturating_sub(bottom_padding);

        let min_scroll = if current_scroll <= anchor.end_row {
            if self.range_fits_at(current_scroll, anchor.end_row, anchor_height, budget) {
                return None;
            }
            current_scroll
        } else {
            anchor.end_row.saturating_sub(EDITOR_TOP_CONTEXT)
        };

        let target = self
            .fit_scroll_before(anchor.end_row, anchor_height, min_scroll, budget)
            .min(self.max_scroll());
        (target != current_scroll).then_some(target)
    }

    pub fn scroll_to_thread(&self, thread_id: &str, current_scroll: usize) -> Option<usize> {
        if self.viewport_height == 0 {
            return None;
        }
        let diff = self.state.session.file_diffs.get(self.state.current_file)?;
        let thread = self
            .state
            .session
            .thread_by_id(thread_id)
            .filter(|t| t.filename == diff.filename)?;

        if matches!(thread.target, AnnotationTarget::File) {
            return (current_scroll != 0).then_some(0);
        }

        let (start_row, end_row) = thread_row_span(self.rows(), &thread.target)?;
        let anchor_height = self.row_total_height(end_row);
        if current_scroll <= start_row
            && self.range_fits_at(current_scroll, end_row, anchor_height, self.viewport_height)
        {
            return None;
        }

        let bottom_padding = 2usize.min(
            self.viewport_height
                .saturating_sub(self.file_slots_height + anchor_height),
        );
        let budget = self.viewport_height.saturating_sub(bottom_padding);
        let desired = start_row.saturating_sub(EDITOR_TOP_CONTEXT);
        let target = self
            .fit_scroll_before(end_row, anchor_height, desired, budget)
            .min(self.max_scroll());
        (target != current_scroll).then_some(target)
    }

    fn overlay_height_after(&self, row_idx: usize) -> usize {
        self.row_overlay_heights
            .iter()
            .find(|&&(r, _)| r == row_idx)
            .map_or(0, |&(_, h)| h)
    }

    fn row_base_height(&self, row_idx: usize) -> usize {
        if !self.state.ui_settings.wrap {
            return 1;
        }
        let Some(diff_line) = self.rows().get(row_idx) else {
            return 1;
        };
        if diff_line.hidden_lines() > 0 {
            return 1;
        }

        let tab_width = self.state.session.diff_settings.tab_width;
        if self.geometry.unified {
            let text = diff_line
                .new_line()
                .or(diff_line.old_line())
                .map_or("", |(_, s)| s.as_str());
            return wrapped_line_row_count(
                text,
                tab_width,
                DiffPaneGeometry::UNIFIED_PREFIX_WIDTH as usize,
                self.geometry.unified_row_target_width(),
            );
        }

        let old_rows = self
            .geometry
            .old
            .and(diff_line.old_line())
            .map_or(1, |(_, text)| {
                wrapped_line_row_count(
                    text,
                    tab_width,
                    self.geometry.panel_prefix_width(DiffSide::Old) as usize,
                    self.geometry.old_row_target_width(),
                )
            });
        let new_rows = self
            .geometry
            .new
            .and(diff_line.new_line())
            .map_or(1, |(_, text)| {
                wrapped_line_row_count(
                    text,
                    tab_width,
                    self.geometry.panel_prefix_width(DiffSide::New) as usize,
                    self.geometry.new_row_target_width(),
                )
            });
        old_rows.max(new_rows)
    }

    fn row_total_height(&self, row_idx: usize) -> usize {
        self.row_base_height(row_idx) + self.overlay_height_after(row_idx)
    }

    fn context_count_at(&self, scroll: usize) -> usize {
        if !self.state.ui_settings.context.enabled {
            return 0;
        }
        let Some(diff) = self.state.session.file_diffs.get(self.state.current_file) else {
            return 0;
        };
        if diff.is_binary {
            return 0;
        }
        let rows = self.rows();
        let ctx_cfg = &self.state.ui_settings.context;
        let panel_context = |side, source, tree| {
            count_context_lines(
                source,
                &diff.filename,
                tree,
                top_line_position(rows, scroll, side),
                ctx_cfg,
            )
        };

        if self.geometry.unified {
            return panel_context(
                DiffSide::New,
                &diff.new_content,
                self.state
                    .session
                    .syntax_tree(self.state.current_file, DiffSide::New),
            );
        }

        let old_len = if self.geometry.old.is_some() {
            panel_context(
                DiffSide::Old,
                &diff.old_content,
                self.state
                    .session
                    .syntax_tree(self.state.current_file, DiffSide::Old),
            )
        } else {
            0
        };
        let new_len = if self.geometry.new.is_some() {
            panel_context(
                DiffSide::New,
                &diff.new_content,
                self.state
                    .session
                    .syntax_tree(self.state.current_file, DiffSide::New),
            )
        } else {
            0
        };
        old_len.max(new_len)
    }

    fn visual_offset_from(&self, scroll: usize, row: usize) -> Option<usize> {
        if row < scroll {
            return None;
        }
        let mut offset = 0usize;
        for r in scroll..row {
            offset = offset.saturating_add(self.row_total_height(r));
            if offset >= self.viewport_height {
                return Some(offset);
            }
        }
        Some(offset)
    }

    fn fit_scroll_with_top_margin(
        &self,
        anchor_row: usize,
        anchor_height: usize,
        top_margin: usize,
        budget: usize,
    ) -> usize {
        let mut scroll = anchor_row;
        let mut used_above = 0usize;
        let base_used = self.file_slots_height + anchor_height;

        while scroll > 0 {
            let prev_height = self.row_total_height(scroll - 1);
            if used_above + prev_height > top_margin
                || base_used + used_above + prev_height > budget
            {
                break;
            }
            used_above += prev_height;
            scroll -= 1;
        }

        while scroll < anchor_row && base_used + used_above + self.context_count_at(scroll) > budget
        {
            used_above = used_above.saturating_sub(self.row_total_height(scroll));
            scroll += 1;
        }

        scroll
    }

    fn range_fits_at(
        &self,
        scroll: usize,
        end_row: usize,
        anchor_height: usize,
        budget: usize,
    ) -> bool {
        let Some(offset) = self.visual_offset_from(scroll, end_row) else {
            return false;
        };
        self.file_slots_height
            .saturating_add(offset)
            .saturating_add(anchor_height)
            .saturating_add(self.context_count_at(scroll))
            <= budget
    }

    fn fit_scroll_before(
        &self,
        anchor_row: usize,
        anchor_height: usize,
        min_scroll: usize,
        budget: usize,
    ) -> usize {
        let min_scroll = min_scroll.min(anchor_row);
        let mut scroll = anchor_row;
        let mut used = self.file_slots_height + anchor_height;

        while scroll > min_scroll {
            let prev_height = self.row_total_height(scroll - 1);
            if used + prev_height > budget {
                break;
            }
            used += prev_height;
            scroll -= 1;
        }

        while scroll < anchor_row && used + self.context_count_at(scroll) > budget {
            used -= self.row_total_height(scroll);
            scroll += 1;
        }

        scroll
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::FileDiff;
    use crate::review::Comment;

    fn state_with_lines(old: &str, new: &str) -> AppState {
        let mut state = AppState::new(
            vec![FileDiff::from_contents(
                "src/lib.rs".to_string(),
                old.to_string(),
                new.to_string(),
            )],
            None,
        );
        state.set_diff_layout(DiffLayout::Split);
        state.session.diff_settings.hunks_only = false;
        state.session.invalidate_cache();
        state.ensure_cache();
        state
    }

    fn numbered_lines(count: usize) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        for n in 1..=count {
            let _ = writeln!(out, "line {n}");
        }
        out
    }

    #[test]
    fn test_max_scroll_accounts_for_viewport_overlays_near_eof_wrapping_and_stacked_mode() {
        // 10-line file fits completely in a 30-row terminal (viewport height 27).
        let short_text = numbered_lines(10);
        let short_state = state_with_lines(&short_text, &short_text);
        let screen = Rect::new(0, 0, 120, 30);
        let short_vp = DiffViewport::new(&short_state, None, screen, &mut OverlayCache::default());
        assert_eq!(short_vp.height(), 27);
        assert_eq!(short_vp.max_scroll(), 0);

        // 100-line file without overlays leaves BOTTOM_OVERSCROLL (5) rows at EOF.
        let long_text = numbered_lines(100);
        let mut state = state_with_lines(&long_text, &long_text);
        let mut cache = OverlayCache::default();
        let base_max = DiffViewport::new(&state, None, screen, &mut cache).max_scroll();
        assert_eq!(base_max, 100 - (27 - BOTTOM_OVERSCROLL));

        // Stacked mode consumes 1 row for the header -> viewport height drops by 1 -> max_scroll rises by 1.
        state
            .session
            .enter_stacked_mode(vec![crate::vcs::StackedEntry::WorkingTree], 0);
        let stacked_vp = DiffViewport::new(&state, None, screen, &mut cache);
        assert_eq!(stacked_vp.height(), 26);
        assert_eq!(stacked_vp.max_scroll(), base_max + 1);
        state.session.exit_stacked_mode();

        // A thread near the top of the file does not artificially inflate max_scroll at EOF.
        state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 3,
                end_line: 3,
            },
            "top comment".to_string(),
        );
        assert_eq!(
            DiffViewport::new(&state, None, screen, &mut cache).max_scroll(),
            base_max
        );

        // Opening an inline editor on the last line (even with no EOF saved thread) grows max_scroll
        // by exactly editor.desired_height().
        let editor = AnnotationEditor::new(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 100,
                end_line: 100,
            },
        );
        let with_eof_editor =
            DiffViewport::new(&state, Some(&editor), screen, &mut cache).max_scroll();
        assert_eq!(with_eof_editor, base_max + editor.desired_height());

        // Wrapped long lines near EOF expand max_scroll by their exact wrapped row count.
        let long_wrapped = format!("\t{}", "word ".repeat(40));
        let mut wrapped_lines: Vec<String> = (1..=99).map(|n| format!("line {n}")).collect();
        wrapped_lines.push(long_wrapped.clone());
        let wrapped_text = format!("{}\n", wrapped_lines.join("\n"));
        let mut wrapped_state = state_with_lines(&wrapped_text, &wrapped_text);
        let unwrapped_max =
            DiffViewport::new(&wrapped_state, None, screen, &mut cache).max_scroll();
        wrapped_state.ui_settings.wrap = true;
        let wrapped_vp = DiffViewport::new(&wrapped_state, None, screen, &mut cache);
        let expected_rows = {
            let mut rendered = Vec::new();
            let expanded = crate::diff::expand_tabs(
                &long_wrapped,
                wrapped_state.session.diff_settings.tab_width,
            );
            crate::ui::views::diff_lines::push_wrapped_diff_line(
                &mut rendered,
                vec![Span::raw(" "), Span::raw(" 100 ")],
                vec![Span::raw(expanded)],
                wrapped_vp.geometry.old_row_target_width(),
                Color::Reset,
                true,
                None,
            );
            rendered.len()
        };
        assert!(expected_rows > 1);
        assert_eq!(wrapped_vp.max_scroll(), unwrapped_max + expected_rows - 1);
    }

    #[test]
    fn test_scroll_to_editor_handles_below_above_visible_reply_sticky_context_and_tiny_screen() {
        let mut lines = vec!["fn big() {".to_string()];
        for n in 2..=80 {
            lines.push(format!("    let v{n} = {n};"));
        }
        lines.push("}".to_string());
        let old_src = format!("{}\n", lines.join("\n"));
        let mut new_lines = lines.clone();
        for n in 2..=60 {
            new_lines[n - 1] = format!("    let v{n} = {};", n * 2);
        }
        let new_src = format!("{}\n", new_lines.join("\n"));
        let mut state = state_with_lines(&old_src, &new_src);
        let screen = Rect::new(0, 0, 120, 26); // viewport_height = 23

        // 1. Large hunk extending past viewport -> scrolls so editor + padding + sticky context fit.
        let editor = AnnotationEditor::new(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 2,
                end_line: 60,
            },
        );
        let mut cache = OverlayCache::default();
        let vp = DiffViewport::new(&state, Some(&editor), screen, &mut cache);
        let target = vp
            .scroll_to_editor(0)
            .expect("should scroll down to editor");
        // end_row = 59, viewport_height = 23, budget = 23 - 4 = 19,
        // context_count at target = 1 (`fn big() {`), editor = 6, end_row = 1 -> 11 rows before end_row.
        assert_eq!(target, 59 - 11);
        // Once at target, calling again is a no-op.
        assert_eq!(vp.scroll_to_editor(target), None);

        // 2. Editor already comfortably visible -> no scroll jump.
        let near_top = AnnotationEditor::new(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 3,
                end_line: 5,
            },
        );
        assert_eq!(
            DiffViewport::new(&state, Some(&near_top), screen, &mut cache).scroll_to_editor(0),
            None
        );

        // 3. end_row above current scroll -> scrolls back up showing EDITOR_TOP_CONTEXT lines above it.
        let scrolled_up = DiffViewport::new(&state, Some(&near_top), screen, &mut cache)
            .scroll_to_editor(40)
            .expect("should scroll up to editor");
        assert_eq!(scrolled_up, 0);

        // 4. File-level editor sits at top of panel -> never scrolls.
        let file_editor = AnnotationEditor::new("src/lib.rs".to_string(), AnnotationTarget::File);
        assert_eq!(
            DiffViewport::new(&state, Some(&file_editor), screen, &mut cache).scroll_to_editor(30),
            None
        );

        // 5. Replying to an existing saved thread accounts for saved thread height above the editor.
        let (thread_id, _) = state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 20,
                end_line: 20,
            },
            "line 1\nline 2\nline 3\nline 4".to_string(),
        );
        state.session.threads[0]
            .comments
            .push(Comment::agent("agent reply".to_string(), "pi".to_string()));
        state.session.threads[0].comments[0].state = crate::review::CommentState::Sent;
        let reply_editor =
            AnnotationEditor::for_thread(state.session.thread_by_id(&thread_id).unwrap());
        let reply_vp = DiffViewport::new(&state, Some(&reply_editor), screen, &mut cache);
        // At scroll = 12, row 19 + tall saved thread + 6-row editor overflows budget=19 -> scrolls down.
        let reply_target = reply_vp
            .scroll_to_editor(12)
            .expect("reply below saved thread should scroll into view");
        assert!(reply_target > 12);
        assert!(reply_target <= 19);

        // 6. Tiny terminal still returns a valid scroll <= end_row without underflowing.
        let tiny = Rect::new(0, 0, 80, 10); // viewport_height = 7
        let tiny_target = DiffViewport::new(&state, Some(&editor), tiny, &mut cache)
            .scroll_to_editor(0)
            .expect("tiny screen scrolls");
        assert_eq!(tiny_target, 59);

        // 7. In default hunks_only mode, scroll == 0 can start with a folded separator followed by
        // lines nested inside AST scopes; context_count_at(0) must include those sticky context rows.
        let mut hunks_state = AppState::new(
            vec![FileDiff::from_contents(
                "src/lib.rs".to_string(),
                old_src.clone(),
                old_src.replace("    let v50 = 50;", "    let v50 = 500;"),
            )],
            None,
        );
        hunks_state.set_diff_layout(DiffLayout::Split);
        hunks_state.ensure_cache();
        assert!(hunks_state.session.side_by_side_ref()[0].hidden_lines > 0);
        let nested_editor = AnnotationEditor::new(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 50,
                end_line: 50,
            },
        );
        // rows: [sep, L47, L48, L49, L50, L51, L52, L53] -> end_row = 4 (5 rows through L50).
        // Editor height = 6 -> 11 rows without context; with 1 sticky context row (`fn big() {`),
        // total = 12 rows. With viewport_height = 15 (term height 18), budget = 15 - 4 = 11,
        // so scroll == 0 overflows by the 1 sticky context line and must scroll to 1.
        let tight_screen = Rect::new(0, 0, 120, 18);
        let hunks_vp =
            DiffViewport::new(&hunks_state, Some(&nested_editor), tight_screen, &mut cache);
        assert_eq!(hunks_vp.context_count_at(0), 1);
        assert_eq!(hunks_vp.scroll_to_editor(0), Some(1));
    }

    #[test]
    fn test_scroll_to_thread_frames_anchored_lines_and_box_or_stays_put_when_visible() {
        let text = numbered_lines(80);
        let mut state = state_with_lines(&text, &text);
        let screen = Rect::new(0, 0, 120, 26); // viewport_height = 23

        let (file_id, _) = state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::File,
            "file note".to_string(),
        );
        let (top_id, _) = state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 3,
                end_line: 3,
            },
            "near top".to_string(),
        );
        let (far_id, _) = state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 60,
                end_line: 60,
            },
            "far below\nsecond line".to_string(),
        );

        let mut cache = OverlayCache::default();
        let vp = DiffViewport::new(&state, None, screen, &mut cache);
        // File-level thread scrolls to 0 only when scrolled away.
        assert_eq!(vp.scroll_to_thread(&file_id, 0), None);
        assert_eq!(vp.scroll_to_thread(&file_id, 20), Some(0));

        // Near-top thread already fits at scroll 0 -> no jump.
        assert_eq!(vp.scroll_to_thread(&top_id, 0), None);

        // Far-below thread scrolls so anchored line has context and box fits inside viewport.
        let far_target = vp
            .scroll_to_thread(&far_id, 0)
            .expect("offscreen thread should scroll into view");
        assert!(far_target <= 59);
        assert_eq!(vp.scroll_to_thread(&far_id, far_target), None);
    }

    #[test]
    fn test_scroll_to_hunk_and_search_account_for_annotations_and_stay_idempotent() {
        let text = numbered_lines(60);
        let mut state = state_with_lines(&text, &text);
        let screen = Rect::new(0, 0, 120, 43); // viewport_height = 40

        // Without annotations, row 12 fits comfortably at scroll 0 for both hunk and search navigation.
        let mut cache = OverlayCache::default();
        let plain_vp = DiffViewport::new(&state, None, screen, &mut cache);
        assert!(plain_vp.is_row_visible(12, 0));
        assert_eq!(plain_vp.scroll_to_hunk(12, 0), None);
        assert_eq!(plain_vp.scroll_to_search_match(12, 0), None);

        // Adding a 10-row file annotation and two 10-row inline annotations above row 12 pushes
        // row 12 past visual row 30 (and row 15 completely off-screen at visual row 45).
        let tall_body = "note\n".repeat(12);
        state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::File,
            tall_body.clone(),
        );
        state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 4,
                end_line: 4,
            },
            tall_body.clone(),
        );
        state.add_thread(
            "src/lib.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 9,
                end_line: 9,
            },
            tall_body,
        );

        let vp = DiffViewport::new(&state, None, screen, &mut cache);
        assert!(!vp.is_row_visible(15, 0));
        let mid = vp.middle_visible_row(0).unwrap();
        assert!(vp.is_row_visible(mid, 0));

        // Hunk navigation scrolls down so row 12 is comfortably visible, and stays idempotent.
        let hunk_target = vp
            .scroll_to_hunk(12, 0)
            .expect("annotations above hunk should trigger scroll");
        assert!(hunk_target > 0);
        assert!(vp.is_row_visible(12, hunk_target));
        assert_eq!(vp.scroll_to_hunk(12, hunk_target), None);

        // Search navigation scrolls down so row 15 is visible, and stays idempotent.
        let search_target = vp
            .scroll_to_search_match(15, 0)
            .expect("annotations above search match should trigger scroll");
        assert!(search_target > 0);
        assert!(vp.is_row_visible(15, search_target));
        assert_eq!(vp.scroll_to_search_match(15, search_target), None);

        // Scrolling UP to row 12 from below stops before the 10-row annotation at row 9 (line 9).
        let up_target = vp
            .scroll_to_hunk(12, 30)
            .expect("scrolling up to row 12 should move viewport");
        assert!(vp.is_row_visible(12, up_target));
        assert_eq!(vp.scroll_to_hunk(12, up_target), None);
    }

    #[test]
    fn test_diff_pane_geometry_excludes_shared_border_and_matches_sidebar_height() {
        let screen = Rect::new(0, 0, 121, 30);
        let geom = DiffPaneGeometry::calculate(
            screen,
            false,
            true,
            None,
            DiffFullscreen::None,
            DiffLayout::Split,
        );

        let sidebar_inner = geom.sidebar_inner_rect().expect("sidebar inner rect");
        assert_eq!(
            sidebar_inner.height as usize,
            DiffPaneGeometry::sidebar_visible_height_for(screen.height, false)
        );
        assert_eq!(sidebar_inner.height as usize, geom.viewport_height());

        let stacked = DiffPaneGeometry::calculate(
            screen,
            true,
            true,
            None,
            DiffFullscreen::None,
            DiffLayout::Split,
        );
        assert_eq!(
            stacked.sidebar_inner_rect().unwrap().height as usize,
            DiffPaneGeometry::sidebar_visible_height_for(screen.height, true)
        );
        assert_eq!(
            DiffPaneGeometry::sidebar_visible_height_for(screen.height, true),
            DiffPaneGeometry::sidebar_visible_height_for(screen.height, false) - 1
        );

        let old_area = geom.old.unwrap();
        let new_area = geom.new.unwrap();
        let shared_border_x = old_area.x + old_area.width - 1;
        assert_eq!(geom.panel_at_x(old_area.x), None);
        assert_eq!(geom.panel_at_x(old_area.x + 1), Some(DiffSide::Old));
        assert_eq!(geom.panel_at_x(shared_border_x - 1), Some(DiffSide::Old));
        assert_eq!(geom.panel_at_x(shared_border_x), None);
        assert_eq!(geom.panel_at_x(new_area.x), Some(DiffSide::New));
        assert_eq!(geom.panel_at_x(new_area.x + new_area.width - 1), None);

        assert!(geom.is_in_gutter(old_area.x + 1, DiffSide::Old));
        assert!(geom.is_in_gutter(old_area.x + 6, DiffSide::Old));
        assert!(!geom.is_in_gutter(old_area.x + 7, DiffSide::Old));
        assert!(geom.is_in_gutter(new_area.x, DiffSide::New));
        assert!(geom.is_in_gutter(new_area.x + 4, DiffSide::New));
        assert!(!geom.is_in_gutter(new_area.x + 5, DiffSide::New));
    }

    #[test]
    fn test_auto_layout_switches_at_diff_pane_width_threshold_and_respects_fullscreen() {
        // Without sidebar: 159 -> unified, 160 -> split.
        let narrow = DiffPaneGeometry::calculate(
            Rect::new(0, 0, 159, 30),
            false,
            false,
            None,
            DiffFullscreen::None,
            DiffLayout::Auto,
        );
        assert!(narrow.is_unified());
        assert!(!narrow.is_side_by_side());
        assert!(narrow.old.is_none());
        assert!(narrow.new.is_none());

        let wide = DiffPaneGeometry::calculate(
            Rect::new(0, 0, 160, 30),
            false,
            false,
            None,
            DiffFullscreen::None,
            DiffLayout::Auto,
        );
        assert!(!wide.is_unified());
        assert!(wide.is_side_by_side());

        // With 35-col sidebar on 190-col terminal: main width = 155 -> unified;
        // narrowing sidebar to 30 cols -> main width = 160 -> split.
        let with_default_sidebar = DiffPaneGeometry::calculate(
            Rect::new(0, 0, 190, 30),
            false,
            true,
            None,
            DiffFullscreen::None,
            DiffLayout::Auto,
        );
        assert!(with_default_sidebar.is_unified());
        let with_narrow_sidebar = DiffPaneGeometry::calculate(
            Rect::new(0, 0, 190, 30),
            false,
            true,
            Some(30),
            DiffFullscreen::None,
            DiffLayout::Auto,
        );
        assert!(with_narrow_sidebar.is_side_by_side());

        // Fullscreen (NewOnly/OldOnly) takes precedence over unified mode.
        let new_only = DiffPaneGeometry::calculate(
            Rect::new(0, 0, 100, 30),
            false,
            false,
            None,
            DiffFullscreen::NewOnly,
            DiffLayout::Unified,
        );
        assert!(!new_only.is_unified());
        assert!(new_only.new.is_some());

        // Unified gutter spans 13 columns inside the left border.
        let inner = narrow.unified_inner_rect();
        assert!(narrow.is_in_unified_gutter(inner.x));
        assert!(narrow.is_in_unified_gutter(inner.x + DiffPaneGeometry::UNIFIED_PREFIX_WIDTH - 1));
        assert!(!narrow.is_in_unified_gutter(inner.x + DiffPaneGeometry::UNIFIED_PREFIX_WIDTH));
        assert_eq!(
            narrow.unified_content_column_at(
                inner.x + DiffPaneGeometry::UNIFIED_PREFIX_WIDTH + 4,
                0,
                VisualColumnSpan::default()
            ),
            4
        );
    }

    #[test]
    fn test_with_main_top_inset_shifts_diff_panes_and_preserves_sidebar_edge() {
        let split_base = DiffPaneGeometry::calculate(
            Rect::new(0, 0, 180, 30),
            false,
            true,
            Some(30),
            DiffFullscreen::None,
            DiffLayout::Split,
        );
        let split_inset = split_base.with_main_top_inset(1);
        assert_eq!(split_inset.sidebar, split_base.sidebar);
        assert_eq!(split_inset.footer, split_base.footer);
        assert_eq!(split_inset.main.y, split_base.main.y + 1);
        assert_eq!(split_inset.main.height, split_base.main.height - 1);
        assert_eq!(split_inset.old.unwrap().y, split_base.old.unwrap().y + 1);
        assert_eq!(split_inset.new.unwrap().y, split_base.new.unwrap().y + 1);
        assert_eq!(
            split_inset.viewport_height(),
            split_base.viewport_height() - 1
        );
        assert_eq!(
            split_inset.diff_content_top_y(),
            split_base.diff_content_top_y() + 1
        );
        // Sidebar divider stays draggable even on the top inset row.
        assert!(split_inset.is_sidebar_border(split_inset.main.x, split_base.main.y));

        let unified_base = DiffPaneGeometry::calculate(
            Rect::new(0, 0, 120, 30),
            false,
            true,
            Some(25),
            DiffFullscreen::None,
            DiffLayout::Unified,
        );
        let unified_inset = unified_base.with_main_top_inset(2);
        assert!(unified_inset.is_unified());
        assert_eq!(unified_inset.main.y, unified_base.main.y + 2);
        assert_eq!(
            unified_inset.unified_inner_rect().y,
            unified_base.unified_inner_rect().y + 2
        );
        assert_eq!(
            unified_inset.viewport_height(),
            unified_base.viewport_height() - 2
        );

        let state = AppState::new(
            vec![FileDiff::from_contents(
                "a.rs".into(),
                "a\n".into(),
                "b\n".into(),
            )],
            None,
        );
        let mut cache = OverlayCache::default();
        let term = Rect::new(0, 0, 120, 30);
        let base_vp = DiffViewport::new(&state, None, term, &mut cache);
        let inset_vp = DiffViewport::with_main_top_inset(&state, None, term, &mut cache, 1);
        assert_eq!(inset_vp.height(), base_vp.height() - 1);
    }
}
