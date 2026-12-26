use std::collections::HashSet;

use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::diff::context::compute_context_lines;
use crate::diff::highlight::HighlightedFile;
use crate::diff::{ChangeType, DiffRowRef, DiffRows, DiffSide, InlineSegment};
use crate::review::AnnotationTarget;
use crate::ui::coordinates::{FrameHitMap, VisualColumnSpan, VisualRow};
use crate::ui::theme;
use crate::ui::views::diff_lines::{
    blend_with_selection, get_selection_range_for_line, hidden_lines_label, make_indicator_span,
    render_unified_context_lines, separator_line, top_line_position,
};
use crate::ui::views::overlays::{
    compute_target_index_ranges, is_in_ann_range, OverlayCache, OverlaySlot,
};

use super::{
    build_diff_overlay_slots, focused_thread_line_span, is_in_focused_hunk, is_row_hunk_viewed,
    push_highlighted_diff_row, render_all_overlay_slots, DiffRenderInput, HighlightedRowParams,
    PanelFrameCtx,
};

struct UnifiedBuffers<'s, 'c, 'a, 'e> {
    lines: Vec<Line<'static>>,
    slot_overlays: Vec<(usize, &'s OverlaySlot<'c, 'a, 'e>)>,
    visual_rows: Vec<VisualRow>,
    last_diff_row: Option<usize>,
    scratch_wrap: Vec<VisualColumnSpan>,
}

impl<'s, 'c, 'a, 'e> UnifiedBuffers<'s, 'c, 'a, 'e> {
    fn push_overlay_slot(
        &mut self,
        slot: &'s OverlaySlot<'c, 'a, 'e>,
        preceding_diff_row: Option<usize>,
    ) {
        let line_pos = self.visual_rows.len();
        let num_lines = slot.height();
        let target = self.lines.len() + num_lines;
        self.lines
            .resize_with(target, || Line::from(vec![Span::raw("")]));
        self.visual_rows.resize(
            line_pos + num_lines,
            VisualRow::NonDiff { preceding_diff_row },
        );
        self.slot_overlays.push((line_pos, slot));
    }
}

struct UnifiedRowCtx<'a> {
    row_target_width: usize,
    focused_hunk: Option<usize>,
    focused_thread_span: Option<(usize, usize, DiffSide)>,
    hunks: &'a [usize],
    viewed_hunks: &'a HashSet<usize>,
    ann_index_ranges: &'a [(usize, usize, DiffSide)],
    input: &'a DiffRenderInput<'a>,
    old_highlighted: HighlightedFile<'a>,
    new_highlighted: HighlightedFile<'a>,
    filename: &'a str,
}

fn prepare_unified_header_rows<'s, 'c, 'a, 'e>(
    ctx: &PanelFrameCtx<'_>,
    unified_rows: DiffRows<'_>,
    scroll_usize: usize,
    file_slots: &'s [OverlaySlot<'c, 'a, 'e>],
    buffers: &mut UnifiedBuffers<'s, 'c, 'a, 'e>,
) {
    let state = ctx.input.state;
    let diff = ctx.diff;
    if state.ui_settings.context.enabled {
        let context = compute_context_lines(
            &diff.new_content,
            &diff.filename,
            state.session.syntax_tree(state.current_file, DiffSide::New),
            top_line_position(unified_rows, scroll_usize, DiffSide::New),
            &state.ui_settings.context,
            state.session.diff_settings.tab_width,
        );
        if !context.is_empty() {
            render_unified_context_lines(
                &context,
                &mut buffers.lines,
                &diff.filename,
                ctx.input.new_highlighter.for_source(&diff.new_content),
                state.session.diff_settings.tab_width,
            );
            buffers.visual_rows.resize(
                context.len(),
                VisualRow::NonDiff {
                    preceding_diff_row: None,
                },
            );
        }
    }

    for slot in file_slots {
        buffers.push_overlay_slot(slot, None);
    }
}

fn format_unified_gutter(old_num: Option<usize>, new_num: Option<usize>, sign: &str) -> String {
    match (old_num, new_num) {
        (Some(o), Some(n)) => format!("{o:4} {n:4} {sign}"),
        (Some(o), None) => format!("{o:4}      {sign}"),
        (None, Some(n)) => format!("     {n:4} {sign}"),
        (None, None) => format!("          {sign}"),
    }
}

struct UnifiedRowStyle<'a> {
    line_bg: Color,
    raw_gutter_bg: Color,
    gutter_fg: Color,
    sign: &'static str,
    word_bg: Color,
    segments: Option<&'a [InlineSegment]>,
    highlighted: HighlightedFile<'a>,
    line_ref: Option<&'a (usize, String)>,
}

fn resolve_unified_row_style<'a>(
    diff_line: DiffRowRef<'a>,
    hunk_viewed: bool,
    row_ctx: &UnifiedRowCtx<'a>,
    t: &theme::Theme,
) -> UnifiedRowStyle<'a> {
    let bg = t.ui.bg;
    match diff_line.change_type() {
        ChangeType::Delete => UnifiedRowStyle {
            line_bg: if hunk_viewed { bg } else { t.diff.deleted_bg },
            raw_gutter_bg: t.diff.deleted_gutter_bg,
            gutter_fg: t.diff.deleted_gutter_fg,
            sign: "- ",
            word_bg: t.diff.deleted_word_bg,
            segments: diff_line.old_segments(),
            highlighted: row_ctx.old_highlighted,
            line_ref: diff_line.old_line(),
        },
        ChangeType::Insert => UnifiedRowStyle {
            line_bg: if hunk_viewed { bg } else { t.diff.added_bg },
            raw_gutter_bg: t.diff.added_gutter_bg,
            gutter_fg: t.diff.added_gutter_fg,
            sign: "+ ",
            word_bg: t.diff.added_word_bg,
            segments: diff_line.new_segments(),
            highlighted: row_ctx.new_highlighted,
            line_ref: diff_line.new_line(),
        },
        ChangeType::Equal | ChangeType::Modified => {
            let (highlighted, line_ref) = match diff_line.new_line() {
                Some(line) => (row_ctx.new_highlighted, Some(line)),
                None => (row_ctx.old_highlighted, diff_line.old_line()),
            };
            UnifiedRowStyle {
                line_bg: bg,
                raw_gutter_bg: bg,
                gutter_fg: t.ui.line_number,
                sign: "  ",
                word_bg: bg,
                segments: None,
                highlighted,
                line_ref,
            }
        }
    }
}

fn append_unified_line_slots<'s, 'c, 'a, 'e>(
    buffers: &mut UnifiedBuffers<'s, 'c, 'a, 'e>,
    diff_line: DiffRowRef<'_>,
    line_idx: usize,
    line_slots: &'s [OverlaySlot<'c, 'a, 'e>],
) {
    for slot in line_slots {
        let AnnotationTarget::LineRange { side, end_line, .. } = slot.target() else {
            continue;
        };
        if diff_line.line_number(*side) == Some(*end_line) {
            buffers.push_overlay_slot(slot, Some(line_idx));
        }
    }
}

#[derive(Clone, Copy)]
struct UnifiedRowFlags {
    row_side: DiffSide,
    hunk_viewed: bool,
    focus_bar: bool,
    in_annotation: bool,
    selection_range: Option<(usize, usize)>,
    line_selected: bool,
}

fn resolve_unified_row_flags(
    diff_line: DiffRowRef<'_>,
    line_idx: usize,
    row_ctx: &UnifiedRowCtx<'_>,
) -> UnifiedRowFlags {
    let state = row_ctx.input.state;
    let row_side = diff_line.unified_side();
    let change_type = diff_line.change_type();
    let hunk_viewed = is_row_hunk_viewed(
        state,
        row_ctx.hunks,
        row_ctx.viewed_hunks,
        line_idx,
        change_type,
    );
    let focus_bar = match row_ctx.focused_thread_span {
        Some((s, e, side)) => {
            line_idx >= s && line_idx <= e && diff_line.line_number(side).is_some()
        }
        None => is_in_focused_hunk(row_ctx.hunks, row_ctx.focused_hunk, line_idx, change_type),
    };
    let in_annotation = (diff_line.old_line().is_some()
        && is_in_ann_range(line_idx, Some(DiffSide::Old), row_ctx.ann_index_ranges))
        || (diff_line.new_line().is_some()
            && is_in_ann_range(line_idx, Some(DiffSide::New), row_ctx.ann_index_ranges));
    let selection_side = match change_type {
        ChangeType::Delete => DiffSide::Old,
        ChangeType::Insert => DiffSide::New,
        ChangeType::Equal | ChangeType::Modified => state.selection.side.unwrap_or(DiffSide::New),
    };
    let selection_range = get_selection_range_for_line(line_idx, selection_side, &state.selection);
    let line_selected = selection_range.is_some_and(|(s, e)| s == 0 && e == usize::MAX);
    UnifiedRowFlags {
        row_side,
        hunk_viewed,
        focus_bar,
        in_annotation,
        selection_range,
        line_selected,
    }
}

fn push_unified_diff_row<'s, 'c, 'a, 'e>(
    buffers: &mut UnifiedBuffers<'s, 'c, 'a, 'e>,
    diff_line: DiffRowRef<'_>,
    line_idx: usize,
    line_slots: &'s [OverlaySlot<'c, 'a, 'e>],
    row_ctx: &UnifiedRowCtx<'_>,
    t: &theme::Theme,
) {
    let bg = t.ui.bg;
    let hidden_lines = diff_line.hidden_lines();
    if hidden_lines > 0 {
        let label = hidden_lines_label(hidden_lines, diff_line.hidden_kind());
        buffers
            .lines
            .push(separator_line(&label, row_ctx.row_target_width, t));
        buffers.visual_rows.push(VisualRow::NonDiff {
            preceding_diff_row: buffers.last_diff_row,
        });
        return;
    }

    let state = row_ctx.input.state;
    let flags = resolve_unified_row_flags(diff_line, line_idx, row_ctx);
    let style = resolve_unified_row_style(diff_line, flags.hunk_viewed, row_ctx, t);
    let Some((num, text)) = style.line_ref else {
        return;
    };

    let gutter_bg = if flags.line_selected {
        blend_with_selection(style.raw_gutter_bg)
    } else {
        style.raw_gutter_bg
    };
    let gutter_text = format_unified_gutter(
        diff_line.old_line().map(|(n, _)| *n),
        diff_line.new_line().map(|(n, _)| *n),
        style.sign,
    );
    let prefix_spans = vec![
        make_indicator_span(
            flags.focus_bar,
            flags.in_annotation,
            flags.line_selected,
            bg,
            Style::default().fg(t.ui.accent),
            Style::default().fg(t.ui.accent_muted),
        ),
        Span::styled(
            gutter_text,
            Style::default().fg(style.gutter_fg).bg(gutter_bg),
        ),
    ];

    let wrap = state.ui_settings.wrap;
    if wrap {
        buffers.scratch_wrap.clear();
    }
    push_highlighted_diff_row(
        &mut buffers.lines,
        wrap.then_some(&mut buffers.scratch_wrap),
        prefix_spans,
        &HighlightedRowParams {
            text,
            line_num: *num,
            filename: row_ctx.filename,
            line_bg: Some(style.line_bg),
            base_bg: style.line_bg,
            word_bg: style.word_bg,
            segments: (!flags.hunk_viewed).then_some(style.segments).flatten(),
            side: flags.row_side,
            line_idx,
            line_selected: flags.line_selected,
            selection_range: flags.selection_range,
            highlighted: style.highlighted,
            row_target_width: row_ctx.row_target_width,
        },
        state,
    );

    if wrap {
        for &col_span in &buffers.scratch_wrap {
            buffers.visual_rows.push(VisualRow::UnifiedDiff {
                line_idx,
                side: flags.row_side,
                col_span,
            });
        }
    } else {
        buffers.visual_rows.push(VisualRow::UnifiedDiff {
            line_idx,
            side: flags.row_side,
            col_span: VisualColumnSpan::default(),
        });
    }
    buffers.last_diff_row = Some(line_idx);

    append_unified_line_slots(buffers, diff_line, line_idx, line_slots);
}

#[inline(never)]
pub(super) fn render_unified_diff_pane(
    frame: &mut Frame,
    ctx: &PanelFrameCtx<'_>,
    viewed_hunks: &HashSet<usize>,
    overlay_cache: &mut OverlayCache,
) -> FrameHitMap {
    let state = ctx.input.state;
    let diff = ctx.diff;
    let t = theme::get();
    let unified_rows = state.session.rows_for(true);
    let hunks = state.session.hunks_for(true);
    let scroll_usize = state.scroll as usize;
    let visible_height = ctx.geometry.viewport_height();
    let focused_thread_span = focused_thread_line_span(state, &diff.filename, true);
    let slots = build_diff_overlay_slots(
        overlay_cache,
        state,
        ctx.input.editor,
        &diff.filename,
        ctx.geometry,
        visible_height,
        t,
    );

    let mut buffers = UnifiedBuffers {
        lines: Vec::with_capacity(visible_height),
        slot_overlays: Vec::new(),
        visual_rows: Vec::with_capacity(visible_height),
        last_diff_row: None,
        scratch_wrap: Vec::new(),
    };
    prepare_unified_header_rows(
        ctx,
        unified_rows,
        scroll_usize,
        &slots.file_slots,
        &mut buffers,
    );

    let ann_index_ranges = compute_target_index_ranges(&slots.line_slots, unified_rows);
    let row_ctx = UnifiedRowCtx {
        row_target_width: ctx.geometry.unified_row_target_width() + ctx.h_scroll as usize,
        focused_hunk: state.focused_hunk(),
        focused_thread_span,
        hunks,
        viewed_hunks,
        ann_index_ranges: &ann_index_ranges,
        input: ctx.input,
        old_highlighted: ctx.input.old_highlighter.for_source(&diff.old_content),
        new_highlighted: ctx.input.new_highlighter.for_source(&diff.new_content),
        filename: &diff.filename,
    };

    for (i, diff_line) in unified_rows.iter().skip(scroll_usize).enumerate() {
        if buffers.visual_rows.len() >= visible_height {
            break;
        }
        push_unified_diff_row(
            &mut buffers,
            diff_line,
            scroll_usize + i,
            &slots.line_slots,
            &row_ctx,
            t,
        );
    }

    let para = Paragraph::new(buffers.lines)
        .style(Style::default().bg(t.ui.bg))
        .scroll((0, ctx.h_scroll))
        .block(
            Block::default()
                .title(Line::styled(" [2] Diff ", ctx.title_style))
                .borders(Borders::ALL)
                .border_style(ctx.border_style)
                .style(Style::default().bg(t.ui.bg)),
        );
    frame.render_widget(para, ctx.geometry.main);

    let (annotation_rects, editor_rect) =
        render_all_overlay_slots(frame, ctx.geometry, &buffers.slot_overlays, t);

    buffers.visual_rows.truncate(visible_height);
    FrameHitMap {
        diff_content_top_y: ctx.geometry.diff_content_top_y(),
        visual_rows: buffers.visual_rows,
        annotation_rects,
        editor_rect,
        footer_hits: Vec::new(),
    }
}
