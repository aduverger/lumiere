use std::collections::HashSet;

use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::diff::context::compute_context_lines;
use crate::diff::highlight::HighlightedFile;
use crate::diff::{hunk_comment_lines, ChangeType, DiffLine, DiffRows, DiffSide, InlineSegment};
use crate::review::AnnotationTarget;
use crate::ui::coordinates::{FrameHitMap, VisualColumnSpan, VisualRow};
use crate::ui::state::AppState;
use crate::ui::theme;
use crate::ui::views::diff_lines::{
    blank_diff_line, blend_with_selection, generate_stripe_pattern, get_selection_range_for_line,
    hidden_lines_label, make_indicator_span, pad_line_bg, render_context_lines, separator_line,
    top_line_position, DiffLineStyle,
};
use crate::ui::views::overlays::{
    compute_target_index_ranges, is_in_ann_range, OverlayCache, OverlaySlot,
};

use super::{
    build_diff_overlay_slots, focused_thread_line_span, is_in_focused_hunk, is_row_hunk_viewed,
    push_highlighted_diff_row, render_all_overlay_slots, DiffRenderInput, HighlightedRowParams,
    PanelFrameCtx,
};

struct PanelRowParams<'a> {
    show_indicator: bool,
    focus_bar: bool,
    in_annotation: bool,
    line_selected: bool,
    selection_range: Option<(usize, usize)>,
    line: Option<&'a (usize, String)>,
    segments: Option<&'a [InlineSegment]>,
    change_type: ChangeType,
    hunk_viewed: bool,
    line_bg: Option<Color>,
    gutter_bg: Option<Color>,
    gutter_fg: Option<Color>,
    word_bg: Color,
    side: DiffSide,
    line_idx: usize,
    highlighted: HighlightedFile<'a>,
    row_target_width: usize,
}

fn render_panel_row(
    out: &mut Vec<Line<'static>>,
    wrap_spans: Option<&mut Vec<VisualColumnSpan>>,
    params: &PanelRowParams<'_>,
    filename: &str,
    state: &AppState,
    t: &theme::Theme,
) {
    let bg = t.ui.bg;
    let focus_style = Style::default().fg(t.ui.accent);
    let annotation_style = Style::default().fg(t.ui.accent_muted);

    let mut prefix_spans: Vec<Span<'static>> = Vec::new();
    if params.show_indicator {
        prefix_spans.push(make_indicator_span(
            params.focus_bar,
            params.in_annotation,
            params.line_selected,
            bg,
            focus_style,
            annotation_style,
        ));
    }

    let Some((num, text)) = params.line else {
        let current_len: usize = prefix_spans.iter().map(|s| s.content.chars().count()).sum();
        let stripe_width = params.row_target_width.saturating_sub(current_len);
        prefix_spans.push(Span::styled(
            generate_stripe_pattern(stripe_width),
            Style::default().fg(t.diff.empty_placeholder_fg),
        ));
        let padded = pad_line_bg(
            prefix_spans,
            params.row_target_width,
            params.line_bg.unwrap_or(bg),
        );
        out.push(Line::from(padded));
        if let Some(spans_out) = wrap_spans {
            spans_out.push(VisualColumnSpan::PADDING);
        }
        return;
    };

    let raw_gutter_bg = params.gutter_bg.unwrap_or(Color::Reset);
    let gutter_bg = if params.line_selected {
        blend_with_selection(if raw_gutter_bg == Color::Reset {
            bg
        } else {
            raw_gutter_bg
        })
    } else {
        raw_gutter_bg
    };
    prefix_spans.push(Span::styled(
        format!("{num:4} "),
        Style::default()
            .fg(params.gutter_fg.unwrap_or(t.ui.line_number))
            .bg(gutter_bg),
    ));

    let segments = (matches!(params.change_type, ChangeType::Modified) && !params.hunk_viewed)
        .then_some(params.segments)
        .flatten();
    push_highlighted_diff_row(
        out,
        wrap_spans,
        prefix_spans,
        &HighlightedRowParams {
            text,
            line_num: *num,
            filename,
            line_bg: params.line_bg,
            base_bg: params.line_bg.unwrap_or(bg),
            word_bg: params.word_bg,
            segments,
            side: params.side,
            line_idx: params.line_idx,
            line_selected: params.line_selected,
            selection_range: params.selection_range,
            highlighted: params.highlighted,
            row_target_width: params.row_target_width,
        },
        state,
    );
}

struct DiffRowCtx<'a> {
    has_old: bool,
    has_new: bool,
    whole_file_single_panel: bool,
    old_row_target_width: usize,
    new_row_target_width: usize,
    focused_hunk: Option<usize>,
    commented_side: Option<DiffSide>,
    focused_thread_span: Option<(usize, usize, DiffSide)>,
    hunks: &'a [usize],
    viewed_hunks: &'a HashSet<usize>,
    ann_index_ranges: &'a [(usize, usize, DiffSide)],
    input: &'a DiffRenderInput<'a>,
    old_highlighted: HighlightedFile<'a>,
    new_highlighted: HighlightedFile<'a>,
    filename: &'a str,
}

struct DiffBuffers<'s, 'c, 'a, 'e> {
    old_lines: Vec<Line<'static>>,
    new_lines: Vec<Line<'static>>,
    slot_overlays: Vec<(usize, &'s OverlaySlot<'c, 'a, 'e>)>,
    visual_rows: Vec<VisualRow>,
    last_diff_row: Option<usize>,
    scratch_old_wrap: Vec<VisualColumnSpan>,
    scratch_new_wrap: Vec<VisualColumnSpan>,
    border_marker_rows: Vec<usize>,
    border_focus_rows: Vec<usize>,
}

#[derive(Clone, Copy)]
struct DiffRowFlags {
    hunk_viewed: bool,
    focus_on_old: bool,
    focus_on_new: bool,
    old_in_annotation: bool,
    new_in_annotation: bool,
}

fn resolve_row_focus_and_style(
    diff_line: &DiffLine,
    line_idx: usize,
    row_ctx: &DiffRowCtx<'_>,
    t: &theme::Theme,
) -> (DiffLineStyle, DiffRowFlags) {
    let bg = t.ui.bg;
    let in_focused = is_in_focused_hunk(
        row_ctx.hunks,
        row_ctx.focused_hunk,
        line_idx,
        diff_line.change_type,
    );
    let hunk_viewed = !row_ctx.whole_file_single_panel
        && is_row_hunk_viewed(
            row_ctx.hunks,
            row_ctx.viewed_hunks,
            line_idx,
            diff_line.change_type,
        );
    let mut style = DiffLineStyle::for_change_type(diff_line.change_type, bg, t);
    if hunk_viewed || row_ctx.whole_file_single_panel {
        if style.old_bg.is_some() {
            style.old_bg = Some(bg);
        }
        if style.new_bg.is_some() {
            style.new_bg = Some(bg);
        }
    }
    let thread_focus_on_old = row_ctx.focused_thread_span.is_some_and(|(s, e, side)| {
        line_idx >= s && line_idx <= e && side == DiffSide::Old && diff_line.old_line.is_some()
    });
    let thread_focus_on_new = row_ctx.focused_thread_span.is_some_and(|(s, e, side)| {
        line_idx >= s && line_idx <= e && side == DiffSide::New && diff_line.new_line.is_some()
    });
    let focus_on_old = thread_focus_on_old
        || (in_focused
            && match row_ctx.commented_side {
                Some(DiffSide::Old) => diff_line.old_line.is_some(),
                _ => !row_ctx.has_new,
            });
    let focus_on_new = thread_focus_on_new
        || (in_focused
            && match row_ctx.commented_side {
                Some(DiffSide::New) => diff_line.new_line.is_some(),
                _ => !row_ctx.has_old,
            });
    let flags = DiffRowFlags {
        hunk_viewed,
        focus_on_old,
        focus_on_new,
        old_in_annotation: is_in_ann_range(line_idx, Some(DiffSide::Old), row_ctx.ann_index_ranges),
        new_in_annotation: is_in_ann_range(line_idx, Some(DiffSide::New), row_ctx.ann_index_ranges),
    };
    (style, flags)
}

fn render_diff_panel_pair(
    buffers: &mut DiffBuffers<'_, '_, '_, '_>,
    diff_line: &DiffLine,
    line_idx: usize,
    style: &DiffLineStyle,
    flags: DiffRowFlags,
    row_ctx: &DiffRowCtx<'_>,
    t: &theme::Theme,
) {
    let state = row_ctx.input.state;
    let wrap = state.ui_settings.wrap;
    let old_selection_range =
        get_selection_range_for_line(line_idx, DiffSide::Old, &state.selection);
    let new_selection_range =
        get_selection_range_for_line(line_idx, DiffSide::New, &state.selection);

    if row_ctx.has_old {
        let wrap_out = wrap.then_some(&mut buffers.scratch_old_wrap);
        render_panel_row(
            &mut buffers.old_lines,
            wrap_out,
            &PanelRowParams {
                show_indicator: true,
                focus_bar: flags.focus_on_old,
                in_annotation: flags.old_in_annotation,
                line_selected: old_selection_range.is_some_and(|(s, e)| s == 0 && e == usize::MAX),
                selection_range: old_selection_range,
                line: diff_line.old_line.as_ref(),
                segments: diff_line.old_segments.as_deref(),
                change_type: diff_line.change_type,
                hunk_viewed: flags.hunk_viewed,
                line_bg: style.old_bg,
                gutter_bg: style.old_gutter_bg,
                gutter_fg: style.old_gutter_fg,
                word_bg: t.diff.deleted_word_bg,
                side: DiffSide::Old,
                line_idx,
                highlighted: row_ctx.old_highlighted,
                row_target_width: row_ctx.old_row_target_width,
            },
            row_ctx.filename,
            state,
            t,
        );
    }

    if row_ctx.has_new {
        let wrap_out = wrap.then_some(&mut buffers.scratch_new_wrap);
        render_panel_row(
            &mut buffers.new_lines,
            wrap_out,
            &PanelRowParams {
                show_indicator: !row_ctx.has_old,
                focus_bar: flags.focus_on_new,
                in_annotation: flags.new_in_annotation,
                line_selected: new_selection_range.is_some_and(|(s, e)| s == 0 && e == usize::MAX),
                selection_range: new_selection_range,
                line: diff_line.new_line.as_ref(),
                segments: diff_line.new_segments.as_deref(),
                change_type: diff_line.change_type,
                hunk_viewed: flags.hunk_viewed,
                line_bg: style.new_bg,
                gutter_bg: style.new_gutter_bg,
                gutter_fg: style.new_gutter_fg,
                word_bg: t.diff.added_word_bg,
                side: DiffSide::New,
                line_idx,
                highlighted: row_ctx.new_highlighted,
                row_target_width: row_ctx.new_row_target_width,
            },
            row_ctx.filename,
            state,
            t,
        );
    }
}

fn push_diff_row<'s, 'c, 'a, 'e>(
    buffers: &mut DiffBuffers<'s, 'c, 'a, 'e>,
    diff_line: &DiffLine,
    line_idx: usize,
    line_slots: &'s [OverlaySlot<'c, 'a, 'e>],
    row_ctx: &DiffRowCtx<'_>,
    t: &theme::Theme,
) {
    let bg = t.ui.bg;
    if diff_line.hidden_lines > 0 {
        let label = hidden_lines_label(diff_line.hidden_lines);
        if row_ctx.has_old {
            buffers
                .old_lines
                .push(separator_line(&label, row_ctx.old_row_target_width, t));
        }
        if row_ctx.has_new {
            let new_label = if row_ctx.has_old { "" } else { label.as_str() };
            buffers
                .new_lines
                .push(separator_line(new_label, row_ctx.new_row_target_width, t));
        }
        buffers.visual_rows.push(VisualRow::NonDiff {
            preceding_diff_row: buffers.last_diff_row,
        });
        return;
    }

    let (style, flags) = resolve_row_focus_and_style(diff_line, line_idx, row_ctx, t);

    let old_start_len = buffers.old_lines.len();
    let new_start_len = buffers.new_lines.len();
    if row_ctx.input.state.ui_settings.wrap {
        buffers.scratch_old_wrap.clear();
        buffers.scratch_new_wrap.clear();
    }

    render_diff_panel_pair(buffers, diff_line, line_idx, &style, flags, row_ctx, t);

    let row_count = (buffers.old_lines.len().saturating_sub(old_start_len))
        .max(buffers.new_lines.len().saturating_sub(new_start_len));
    pad_panel_lines(
        buffers,
        old_start_len,
        new_start_len,
        row_count,
        row_ctx,
        &style,
        bg,
    );

    if row_ctx.input.state.ui_settings.wrap {
        for r in 0..row_count {
            let old = buffers
                .scratch_old_wrap
                .get(r)
                .copied()
                .unwrap_or(VisualColumnSpan::PADDING);
            let new = buffers
                .scratch_new_wrap
                .get(r)
                .copied()
                .unwrap_or(VisualColumnSpan::PADDING);
            buffers
                .visual_rows
                .push(VisualRow::Diff { line_idx, old, new });
        }
    } else {
        buffers.visual_rows.push(VisualRow::Diff {
            line_idx,
            old: VisualColumnSpan::default(),
            new: VisualColumnSpan::default(),
        });
    }
    buffers.last_diff_row = Some(line_idx);

    if row_ctx.has_old && row_ctx.has_new {
        let screen_lines = old_start_len..old_start_len + row_count;
        if flags.new_in_annotation {
            buffers.border_marker_rows.extend(screen_lines.clone());
        }
        if flags.focus_on_new {
            buffers.border_focus_rows.extend(screen_lines);
        }
    }

    append_line_slots(
        buffers,
        diff_line,
        line_idx,
        line_slots,
        row_ctx.has_old,
        row_ctx.has_new,
    );
}

fn pad_panel_lines(
    buffers: &mut DiffBuffers<'_, '_, '_, '_>,
    old_start_len: usize,
    new_start_len: usize,
    row_count: usize,
    row_ctx: &DiffRowCtx<'_>,
    style: &DiffLineStyle,
    bg: Color,
) {
    if row_ctx.has_old {
        let old_row_count = buffers.old_lines.len().saturating_sub(old_start_len);
        for _ in old_row_count..row_count {
            buffers.old_lines.push(blank_diff_line(
                row_ctx.old_row_target_width,
                style.old_bg.unwrap_or(bg),
            ));
        }
    }
    if row_ctx.has_new {
        let new_row_count = buffers.new_lines.len().saturating_sub(new_start_len);
        for _ in new_row_count..row_count {
            buffers.new_lines.push(blank_diff_line(
                row_ctx.new_row_target_width,
                style.new_bg.unwrap_or(bg),
            ));
        }
    }
}

impl<'s, 'c, 'a, 'e> DiffBuffers<'s, 'c, 'a, 'e> {
    fn push_overlay_slot(
        &mut self,
        slot: &'s OverlaySlot<'c, 'a, 'e>,
        preceding_diff_row: Option<usize>,
        has_old: bool,
        has_new: bool,
    ) {
        let line_pos = self.visual_rows.len();
        let num_lines = slot.height();
        if has_old {
            let target = self.old_lines.len() + num_lines;
            self.old_lines
                .resize_with(target, || Line::from(vec![Span::raw("")]));
        }
        if has_new {
            let target = self.new_lines.len() + num_lines;
            self.new_lines
                .resize_with(target, || Line::from(vec![Span::raw("")]));
        }
        self.visual_rows.resize(
            line_pos + num_lines,
            VisualRow::NonDiff { preceding_diff_row },
        );
        self.slot_overlays.push((line_pos, slot));
    }
}

fn append_line_slots<'s, 'c, 'a, 'e>(
    buffers: &mut DiffBuffers<'s, 'c, 'a, 'e>,
    diff_line: &DiffLine,
    line_idx: usize,
    line_slots: &'s [OverlaySlot<'c, 'a, 'e>],
    has_old: bool,
    has_new: bool,
) {
    for slot in line_slots {
        let AnnotationTarget::LineRange { side, end_line, .. } = slot.target() else {
            continue;
        };
        if diff_line.line_number(*side) == Some(*end_line) {
            buffers.push_overlay_slot(slot, Some(line_idx), has_old, has_new);
        }
    }
}

fn paint_border_cell(buf: &mut Buffer, old_a: Rect, para_row: usize, color: Color) {
    let border_x = old_a.x + old_a.width - 1;
    let screen_row = (old_a.y + 1).saturating_add(para_row as u16);
    if screen_row < old_a.y + old_a.height - 1 {
        if let Some(cell) = buf.cell_mut(Position::new(border_x, screen_row)) {
            cell.set_fg(color);
            cell.set_char('▎');
        }
    }
}

fn paint_shared_border_markers(
    frame: &mut Frame,
    old_area: Option<Rect>,
    new_area: Option<Rect>,
    border_marker_rows: &[usize],
    border_focus_rows: &[usize],
    t: &theme::Theme,
) {
    let (Some(old_a), Some(_)) = (old_area, new_area) else {
        return;
    };
    if old_a.width < 2 || old_a.height < 2 {
        return;
    }
    let buf = frame.buffer_mut();
    for &row in border_marker_rows {
        paint_border_cell(buf, old_a, row, t.ui.accent_muted);
    }
    for &row in border_focus_rows {
        paint_border_cell(buf, old_a, row, t.ui.accent);
    }
}

fn paint_shared_border_overlays(
    frame: &mut Frame,
    old_area: Option<Rect>,
    new_area: Option<Rect>,
    slot_overlays: &[(usize, &OverlaySlot<'_, '_, '_>)],
    t: &theme::Theme,
) {
    let (Some(old_a), Some(_)) = (old_area, new_area) else {
        return;
    };
    if old_a.width < 2 || old_a.height < 2 {
        return;
    }
    let buf = frame.buffer_mut();
    for &(line_pos, slot) in slot_overlays {
        let AnnotationTarget::LineRange { side, .. } = slot.target() else {
            continue;
        };
        if *side != DiffSide::New {
            continue;
        }
        let color = if slot.is_focused() {
            t.ui.accent
        } else {
            t.ui.accent_muted
        };
        for row_offset in 0..slot.height() {
            paint_border_cell(buf, old_a, line_pos + row_offset, color);
        }
    }
}

fn prepare_header_rows<'s, 'c, 'a, 'e>(
    ctx: &PanelFrameCtx<'_>,
    scroll_usize: usize,
    file_slots: &'s [OverlaySlot<'c, 'a, 'e>],
    buffers: &mut DiffBuffers<'s, 'c, 'a, 'e>,
) {
    let state = ctx.input.state;
    let diff = ctx.diff;
    let side_by_side = state.session.side_by_side_ref();
    let (old_area, new_area) = (ctx.geometry.old, ctx.geometry.new);

    let old_context = if old_area.is_some() {
        compute_context_lines(
            &diff.old_content,
            &diff.filename,
            state
                .session
                .cached_trees
                .old_file_trees
                .get(&diff.filename),
            top_line_position(DiffRows::Split(side_by_side), scroll_usize, DiffSide::Old),
            &state.ui_settings.context,
            state.session.diff_settings.tab_width,
        )
    } else {
        Vec::new()
    };
    let new_context = if new_area.is_some() {
        compute_context_lines(
            &diff.new_content,
            &diff.filename,
            state
                .session
                .cached_trees
                .new_file_trees
                .get(&diff.filename),
            top_line_position(DiffRows::Split(side_by_side), scroll_usize, DiffSide::New),
            &state.ui_settings.context,
            state.session.diff_settings.tab_width,
        )
    } else {
        Vec::new()
    };
    let context_count = old_context.len().max(new_context.len());

    if state.ui_settings.context.enabled && context_count > 0 {
        if old_area.is_some() {
            render_context_lines(
                &old_context,
                context_count,
                &mut buffers.old_lines,
                &diff.filename,
                ctx.input.old_highlighter.for_source(&diff.old_content),
                state.session.diff_settings.tab_width,
            );
        }
        if new_area.is_some() {
            render_context_lines(
                &new_context,
                context_count,
                &mut buffers.new_lines,
                &diff.filename,
                ctx.input.new_highlighter.for_source(&diff.new_content),
                state.session.diff_settings.tab_width,
            );
        }
        buffers.visual_rows.resize(
            context_count,
            VisualRow::NonDiff {
                preceding_diff_row: None,
            },
        );
    }

    for slot in file_slots {
        buffers.push_overlay_slot(slot, None, old_area.is_some(), new_area.is_some());
    }
}

fn draw_diff_panes(
    frame: &mut Frame,
    ctx: &PanelFrameCtx<'_>,
    old_lines: Vec<Line<'static>>,
    new_lines: Vec<Line<'static>>,
    bg: Color,
) {
    let (old_area, new_area) = (ctx.geometry.old, ctx.geometry.new);
    let old_title = if ctx.diff.is_deleted_file() {
        " [2] Deleted File "
    } else {
        " [2] Old "
    };
    let new_title = if ctx.diff.is_new_file() {
        " [2] New File "
    } else {
        " New "
    };

    if let Some(area) = old_area {
        let old_para = Paragraph::new(old_lines)
            .style(Style::default().bg(bg))
            .scroll((0, ctx.h_scroll))
            .block(
                Block::default()
                    .title(Line::styled(old_title, ctx.title_style))
                    .borders(Borders::ALL)
                    .border_style(ctx.border_style),
            );
        frame.render_widget(old_para, area);
    }

    if let Some(area) = new_area {
        let new_borders = if old_area.is_some() {
            Borders::TOP | Borders::RIGHT | Borders::BOTTOM
        } else {
            Borders::ALL
        };
        let new_para = Paragraph::new(new_lines)
            .style(Style::default().bg(bg))
            .scroll((0, ctx.h_scroll))
            .block(
                Block::default()
                    .title(Line::styled(new_title, ctx.title_style))
                    .borders(new_borders)
                    .style(Style::default().bg(bg))
                    .border_style(ctx.border_style),
            );
        frame.render_widget(new_para, area);
    }
}

#[inline(never)]
pub(super) fn render_diff_panes(
    frame: &mut Frame,
    ctx: &PanelFrameCtx<'_>,
    viewed_hunks: &HashSet<usize>,
    overlay_cache: &mut OverlayCache,
) -> FrameHitMap {
    let state = ctx.input.state;
    let diff = ctx.diff;
    let t = theme::get();
    let side_by_side = state.session.side_by_side_ref();
    let hunks = state.session.hunks_ref();
    let (old_area, new_area) = (ctx.geometry.old, ctx.geometry.new);
    let whole_file_single_panel = diff.is_new_file() || diff.is_deleted_file();

    let scroll_usize = state.scroll as usize;
    let visible_height = ctx.geometry.viewport_height();
    let focused_thread_span = focused_thread_line_span(state, &diff.filename, false);
    let slots = build_diff_overlay_slots(
        overlay_cache,
        state,
        ctx.input.editor,
        &diff.filename,
        ctx.geometry,
        visible_height,
        t,
    );

    let mut buffers = DiffBuffers {
        old_lines: if old_area.is_some() {
            Vec::with_capacity(visible_height)
        } else {
            Vec::new()
        },
        new_lines: if new_area.is_some() {
            Vec::with_capacity(visible_height)
        } else {
            Vec::new()
        },
        slot_overlays: Vec::new(),
        visual_rows: Vec::with_capacity(visible_height),
        last_diff_row: None,
        scratch_old_wrap: Vec::new(),
        scratch_new_wrap: Vec::new(),
        border_marker_rows: Vec::new(),
        border_focus_rows: Vec::new(),
    };
    prepare_header_rows(ctx, scroll_usize, &slots.file_slots, &mut buffers);

    let split_rows = DiffRows::Split(side_by_side);
    let ann_index_ranges = compute_target_index_ranges(&slots.line_slots, split_rows);
    let focused_hunk = (!whole_file_single_panel)
        .then(|| state.focused_hunk())
        .flatten();
    let commented_side = focused_hunk
        .and_then(|hunk_idx| hunks.get(hunk_idx))
        .and_then(|&start| hunk_comment_lines(split_rows, start, state.diff_fullscreen))
        .map(|(panel, _, _)| panel);

    let row_ctx = DiffRowCtx {
        has_old: old_area.is_some(),
        has_new: new_area.is_some(),
        whole_file_single_panel,
        old_row_target_width: ctx.geometry.old_row_target_width() + ctx.h_scroll as usize,
        new_row_target_width: ctx.geometry.new_row_target_width() + ctx.h_scroll as usize,
        focused_hunk,
        commented_side,
        focused_thread_span,
        hunks,
        viewed_hunks,
        ann_index_ranges: &ann_index_ranges,
        input: ctx.input,
        old_highlighted: ctx.input.old_highlighter.for_source(&diff.old_content),
        new_highlighted: ctx.input.new_highlighter.for_source(&diff.new_content),
        filename: &diff.filename,
    };

    for (i, diff_line) in side_by_side.iter().skip(scroll_usize).enumerate() {
        if buffers.visual_rows.len() >= visible_height {
            break;
        }
        push_diff_row(
            &mut buffers,
            diff_line,
            scroll_usize + i,
            &slots.line_slots,
            &row_ctx,
            t,
        );
    }

    draw_diff_panes(frame, ctx, buffers.old_lines, buffers.new_lines, t.ui.bg);
    paint_shared_border_markers(
        frame,
        old_area,
        new_area,
        &buffers.border_marker_rows,
        &buffers.border_focus_rows,
        t,
    );
    let (annotation_rects, editor_rect) =
        render_all_overlay_slots(frame, ctx.geometry, &buffers.slot_overlays, t);
    paint_shared_border_overlays(frame, old_area, new_area, &buffers.slot_overlays, t);

    buffers.visual_rows.truncate(visible_height);
    FrameHitMap {
        diff_content_top_y: ctx.geometry.diff_content_top_y(),
        visual_rows: buffers.visual_rows,
        annotation_rects,
        editor_rect,
        footer_hits: Vec::new(),
    }
}
