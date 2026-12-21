use std::collections::HashSet;

use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::diff::context::compute_context_lines;
use crate::diff::highlight::FileHighlighter;
use crate::diff::{
    hunk_comment_lines, ChangeType, DiffLine, DiffRowRef, DiffRows, DiffSide, FileDiff,
    InlineSegment, PrInfo,
};
use crate::review::AnnotationTarget;
use crate::ui::coordinates::{FrameHitMap, ThreadHitRect, VisualColumnSpan, VisualRow};
use crate::ui::editor::AnnotationEditor;
use crate::ui::state::{thread_row_span, AppState, DiffFocus, FocusedPanel, LineSelectMode};
use crate::ui::theme;
use crate::ui::views::diff_lines::{
    apply_selection_to_spans, blank_diff_line, blend_with_selection, generate_stripe_pattern,
    get_selection_range_for_line, hidden_lines_label, highlight_diff_line, make_indicator_span,
    pad_line_bg, push_wrapped_diff_line, render_context_lines, render_unified_context_lines,
    segments_to_emphasis_ranges, separator_line, top_line_position, DiffLineStyle,
    LineHighlightParams,
};
use crate::ui::views::footer::{
    render_footer, FooterData, FooterFocus, ReviewStatus, SelectionFooter, StopKind,
};
use crate::ui::views::header::render_stacked_header;
use crate::ui::views::overlays::{
    compute_target_index_ranges, is_in_ann_range, render_overlay_slot, FileOverlayCtx,
    FileOverlaySlots, OverlayCache, OverlaySlot,
};
use crate::ui::views::sidebar::render_sidebar;
use crate::ui::views::viewport::DiffPaneGeometry;

pub struct DiffRenderInput<'a> {
    pub state: &'a AppState,
    pub repo_name: Option<&'a str>,
    pub commit_ref: &'a str,
    pub pr_info: Option<&'a PrInfo>,
    pub old_highlighter: &'a FileHighlighter,
    pub new_highlighter: &'a FileHighlighter,
    pub editor: Option<&'a AnnotationEditor>,
    pub review: &'a ReviewStatus<'a>,
}

pub fn render_empty_state(
    frame: &mut Frame,
    watching: bool,
    repository_name: Option<&str>,
    diff_reference: Option<&str>,
    compare_key: Option<&str>,
) {
    let t = theme::get();
    let watch_hint = if watching {
        " (watching for changes...)"
    } else {
        ""
    };
    let title = match (repository_name, diff_reference) {
        (Some(name), Some(reference)) => format!(" Git Review · {name} · {reference} "),
        (Some(name), None) => format!(" Git Review · {name} "),
        (None, Some(reference)) => format!(" Git Review · {reference} "),
        (None, None) => " Git Review ".to_string(),
    };
    let mut lines = vec![Line::from(Span::styled(
        format!("No changes detected.{watch_hint}"),
        Style::default().fg(t.ui.text_secondary),
    ))];
    if let Some(key) = compare_key {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("Press ", Style::default().fg(t.ui.text_muted)),
            Span::styled(key.to_string(), Style::default().fg(t.ui.accent).bold()),
            Span::styled(
                " to compare branches or commits.",
                Style::default().fg(t.ui.text_muted),
            ),
        ]));
    }
    let msg = Paragraph::new(lines)
        .style(Style::default().fg(t.ui.text_secondary).bg(t.ui.bg))
        .block(
            Block::default()
                .title(Line::styled(title, Style::default().fg(t.ui.accent)))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.ui.border))
                .style(Style::default().bg(t.ui.bg)),
        );
    frame.render_widget(msg, frame.area());
}

fn focused_thread_line_span(
    state: &AppState,
    filename: &str,
    unified: bool,
) -> Option<(usize, usize, DiffSide)> {
    let thread_id = state.focused_thread_id()?;
    let thread = state
        .session
        .thread_by_id(thread_id)
        .filter(|t| t.filename == filename)?;
    let AnnotationTarget::LineRange { side, .. } = thread.target else {
        return None;
    };
    let (start_row, end_row) = thread_row_span(state.session.rows_for(unified), &thread.target)?;
    Some((start_row, end_row, side))
}

fn footer_focus_for(state: &AppState, diff: &FileDiff) -> FooterFocus {
    if diff.is_binary {
        return FooterFocus::Hunks {
            focused: None,
            total: 0,
        };
    }
    if state
        .focused_thread_id()
        .and_then(|id| state.session.thread_by_id(id))
        .is_some_and(|thread| thread.resolved)
    {
        return FooterFocus::ResolvedThread;
    }
    if !state
        .session
        .threads
        .iter()
        .any(|t| t.filename == diff.filename && !t.resolved)
    {
        return FooterFocus::Hunks {
            focused: state.focused_hunk(),
            total: state.session.hunks_ref().len(),
        };
    }

    let stops = state.nav_stops_ref();
    let hunks = stops
        .iter()
        .filter(|s| matches!(s.focus, DiffFocus::Hunk(_)))
        .count();
    let threads = stops.len() - hunks;
    let focused_idx = state
        .diff_focus
        .as_ref()
        .and_then(|focus| stops.iter().position(|stop| &stop.focus == focus));

    if threads == 0 {
        FooterFocus::Hunks {
            focused: focused_idx,
            total: hunks,
        }
    } else if hunks == 0 {
        FooterFocus::Threads {
            focused: focused_idx,
            total: threads,
        }
    } else {
        let focused = focused_idx.map(|idx| {
            let kind = match stops[idx].focus {
                DiffFocus::Hunk(_) => StopKind::Hunk,
                DiffFocus::Thread(_) => StopKind::Thread,
            };
            (idx, kind)
        });
        FooterFocus::Mixed {
            focused,
            hunks,
            threads,
        }
    }
}

struct PanelFrameCtx<'a> {
    geometry: &'a DiffPaneGeometry,
    input: &'a DiffRenderInput<'a>,
    diff: &'a FileDiff,
    h_scroll: u16,
    title_style: Style,
    border_style: Style,
}

fn render_binary_panel(
    frame: &mut Frame,
    main_area: Rect,
    filename: &str,
    title_style: Style,
    border_style: Style,
    t: &theme::Theme,
) {
    let message = Line::from(vec![Span::styled(
        "Binary file - not displayed",
        Style::default().fg(t.ui.text_muted),
    )]);
    let para = Paragraph::new(vec![message])
        .style(Style::default().bg(t.ui.bg))
        .alignment(Alignment::Center)
        .block(
            Block::default()
                .title(Line::styled(format!(" {filename} "), title_style))
                .borders(Borders::ALL)
                .border_style(border_style)
                .style(Style::default().bg(t.ui.bg)),
        );
    frame.render_widget(para, main_area);
}

fn build_diff_overlay_slots<'c, 'a>(
    overlay_cache: &'c mut OverlayCache,
    state: &'a AppState,
    editor: Option<&'a AnnotationEditor>,
    filename: &str,
    geometry: &DiffPaneGeometry,
    visible_height: usize,
    t: &theme::Theme,
) -> FileOverlaySlots<'c, 'a, 'a> {
    let slot_width = |target: &AnnotationTarget| geometry.slot_width(target);
    let ctx = FileOverlayCtx {
        filename,
        visible_height,
        tab_width: state.session.diff_settings.tab_width,
        max_inline_rows: state.ui_settings.max_inline_thread_rows,
        focused_thread_id: state.highlighted_thread_id(filename),
        theme: t,
    };
    overlay_cache.build_file_slots(&state.session.threads, editor, &ctx, &slot_width)
}

fn render_all_overlay_slots(
    frame: &mut Frame,
    geometry: &DiffPaneGeometry,
    slot_overlays: &[(usize, &OverlaySlot<'_, '_, '_>)],
    t: &theme::Theme,
) -> (Vec<ThreadHitRect>, Option<Rect>) {
    let mut annotation_rects = Vec::new();
    let mut editor_rect = None;
    for &(line_pos, slot) in slot_overlays {
        let target = geometry.overlay_target(slot.target());
        render_overlay_slot(
            frame,
            line_pos,
            slot,
            &target,
            t,
            &mut annotation_rects,
            &mut editor_rect,
        );
    }
    (annotation_rects, editor_rect)
}

fn selection_footer_for(
    state: &AppState,
    geometry: &DiffPaneGeometry,
    has_editor: bool,
) -> SelectionFooter {
    if has_editor || !state.selection.has_visible_selection() {
        return SelectionFooter::None;
    }
    let can_switch_side = geometry.is_side_by_side();
    match state.line_select {
        Some(LineSelectMode::Cursor) => SelectionFooter::KeyboardCursor { can_switch_side },
        Some(LineSelectMode::Range) => SelectionFooter::KeyboardRange { can_switch_side },
        None => SelectionFooter::Mouse,
    }
}

fn render_diff_content(
    frame: &mut Frame,
    ctx: &PanelFrameCtx<'_>,
    viewed_hunks: &HashSet<usize>,
    overlay_cache: &mut OverlayCache,
    t: &theme::Theme,
) -> FrameHitMap {
    if ctx.diff.is_binary {
        render_binary_panel(
            frame,
            ctx.geometry.main,
            &ctx.diff.filename,
            ctx.title_style,
            ctx.border_style,
            t,
        );
        FrameHitMap::default()
    } else if ctx.geometry.is_unified() {
        render_unified_diff_pane(frame, ctx, viewed_hunks, overlay_cache)
    } else {
        render_diff_panes(frame, ctx, viewed_hunks, overlay_cache)
    }
}

pub fn render_diff(
    frame: &mut Frame,
    input: &DiffRenderInput<'_>,
    overlay_cache: &mut OverlayCache,
) -> FrameHitMap {
    let state = input.state;
    let diff = &state.session.file_diffs[state.current_file];
    let area = frame.area();
    let t = theme::get();
    let h_scroll = if state.ui_settings.wrap {
        0
    } else {
        state.h_scroll
    };

    let geometry = DiffPaneGeometry::for_state(state, area);
    if let Some(header_area) = geometry.header {
        let stacked = state.session.stacked();
        render_stacked_header(
            frame,
            header_area,
            state.session.current_stacked_entry(),
            stacked.map_or(0, |s| s.index),
            stacked.map_or(0, crate::session::StackedState::len),
            state.session.vcs_name,
        );
    }
    if let Some(sidebar_area) = geometry.sidebar {
        render_sidebar(frame, sidebar_area, state);
    }

    let is_focused = state.focused_panel == FocusedPanel::DiffView;
    let border_style = Style::default().fg(if is_focused {
        t.ui.border_focused
    } else {
        t.ui.border
    });
    let title_style = Style::default().fg(if is_focused {
        t.ui.accent
    } else {
        t.ui.text_muted
    });

    let empty_viewed_hunks = HashSet::new();
    let viewed_hunks = state
        .session
        .viewed_hunks
        .get(&diff.filename)
        .unwrap_or(&empty_viewed_hunks);
    let panel_ctx = PanelFrameCtx {
        geometry: &geometry,
        input,
        diff,
        h_scroll,
        title_style,
        border_style,
    };

    let mut hit_map = render_diff_content(frame, &panel_ctx, viewed_hunks, overlay_cache, t);

    if state.show_sidebar {
        draw_sidebar_junctions(frame, geometry.main, t.ui.border_focused, !is_focused);
    }

    let line_stats = if diff.is_binary {
        crate::diff::LineStats::default()
    } else {
        state.session.line_stats()
    };
    let selection = selection_footer_for(state, &geometry, input.editor.is_some());
    hit_map.footer_hits = render_footer(
        frame,
        geometry.footer,
        &FooterData {
            filename: &diff.filename,
            repo_name: input.repo_name,
            commit_ref: input.commit_ref,
            pr_info: input.pr_info,
            watching: state.session.watching,
            current_file: state.current_file,
            viewed_files: &state.session.viewed_files,
            line_stats_added: line_stats.added,
            line_stats_removed: line_stats.removed,
            focus: footer_focus_for(state, diff),
            search_state: &state.session.search_state,
            selection,
            area_width: area.width,
            review: input.review,
        },
    );

    hit_map
}

fn draw_sidebar_junctions(
    frame: &mut Frame,
    main_area: Rect,
    border_color: Color,
    recolor_shared_edge: bool,
) {
    let junction_x = main_area.x;
    let top_y = main_area.y;
    let bottom_y = main_area.y + main_area.height.saturating_sub(1);
    let buf = frame.buffer_mut();
    if let Some(cell) = buf.cell_mut(Position::new(junction_x, top_y)) {
        cell.set_char('┬');
        cell.set_fg(border_color);
    }
    if recolor_shared_edge {
        for y in (top_y + 1)..bottom_y {
            if let Some(cell) = buf.cell_mut(Position::new(junction_x, y)) {
                cell.set_fg(border_color);
            }
        }
    }
    if bottom_y > top_y {
        if let Some(cell) = buf.cell_mut(Position::new(junction_x, bottom_y)) {
            cell.set_char('┴');
            cell.set_fg(border_color);
        }
    }
}

struct HighlightedRowParams<'a> {
    text: &'a str,
    line_num: usize,
    filename: &'a str,
    line_bg: Option<Color>,
    base_bg: Color,
    word_bg: Color,
    segments: Option<&'a [InlineSegment]>,
    side: DiffSide,
    line_idx: usize,
    line_selected: bool,
    selection_range: Option<(usize, usize)>,
    highlighter: &'a FileHighlighter,
    row_target_width: usize,
}

fn push_highlighted_diff_row(
    out: &mut Vec<Line<'static>>,
    wrap_spans: Option<&mut Vec<VisualColumnSpan>>,
    prefix_spans: Vec<Span<'static>>,
    params: &HighlightedRowParams<'_>,
    state: &AppState,
) {
    let search_matches = state
        .session
        .search_state
        .get_matches_for_line(params.line_idx, params.side);
    let emphasis_storage = params.segments.map(segments_to_emphasis_ranges);
    let word_emphasis = emphasis_storage
        .as_deref()
        .map(|ranges| (params.word_bg, ranges));

    let content_spans = highlight_diff_line(&LineHighlightParams {
        text: params.text,
        filename: params.filename,
        line_bg: params.line_bg,
        word_emphasis,
        search_matches,
        highlighter: Some(params.highlighter),
        line_number: Some(params.line_num),
        tab_width: state.session.diff_settings.tab_width,
    });
    let content_spans =
        apply_selection_to_spans(content_spans, params.selection_range, params.base_bg);
    let row_bg = if params.line_selected {
        blend_with_selection(params.base_bg)
    } else {
        params.base_bg
    };
    push_wrapped_diff_line(
        out,
        prefix_spans,
        content_spans,
        params.row_target_width,
        row_bg,
        state.ui_settings.wrap,
        wrap_spans,
    );
}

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
    highlighter: &'a FileHighlighter,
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
            highlighter: params.highlighter,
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

fn is_in_focused_hunk(
    hunks: &[usize],
    focused_hunk: Option<usize>,
    line_idx: usize,
    change_type: ChangeType,
) -> bool {
    if matches!(change_type, ChangeType::Equal) {
        return false;
    }
    let Some(hunk_start) = focused_hunk.and_then(|hunk_idx| hunks.get(hunk_idx).copied()) else {
        return false;
    };
    let hunk_end = focused_hunk
        .and_then(|hunk_idx| hunks.get(hunk_idx + 1).copied())
        .unwrap_or(usize::MAX);
    line_idx >= hunk_start && line_idx < hunk_end
}

fn is_row_hunk_viewed(
    hunks: &[usize],
    viewed_hunks: &HashSet<usize>,
    line_idx: usize,
    change_type: ChangeType,
) -> bool {
    !matches!(change_type, ChangeType::Equal)
        && hunks
            .iter()
            .rposition(|&h| h <= line_idx)
            .is_some_and(|idx| viewed_hunks.contains(&idx))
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
                highlighter: row_ctx.input.old_highlighter,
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
                highlighter: row_ctx.input.new_highlighter,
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
                ctx.input.old_highlighter,
                state.session.diff_settings.tab_width,
            );
        }
        if new_area.is_some() {
            render_context_lines(
                &new_context,
                context_count,
                &mut buffers.new_lines,
                &diff.filename,
                ctx.input.new_highlighter,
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
fn render_diff_panes(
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
            state
                .session
                .cached_trees
                .new_file_trees
                .get(&diff.filename),
            top_line_position(unified_rows, scroll_usize, DiffSide::New),
            &state.ui_settings.context,
            state.session.diff_settings.tab_width,
        );
        if !context.is_empty() {
            render_unified_context_lines(
                &context,
                &mut buffers.lines,
                &diff.filename,
                ctx.input.new_highlighter,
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
    highlighter: &'a FileHighlighter,
    line_ref: Option<&'a (usize, String)>,
}

fn resolve_unified_row_style<'a>(
    diff_line: DiffRowRef<'a>,
    hunk_viewed: bool,
    input: &'a DiffRenderInput<'a>,
    t: &theme::Theme,
) -> UnifiedRowStyle<'a> {
    let bg = t.ui.bg;
    match diff_line.change_type {
        ChangeType::Delete => UnifiedRowStyle {
            line_bg: if hunk_viewed { bg } else { t.diff.deleted_bg },
            raw_gutter_bg: t.diff.deleted_gutter_bg,
            gutter_fg: t.diff.deleted_gutter_fg,
            sign: "- ",
            word_bg: t.diff.deleted_word_bg,
            segments: diff_line.old_segments,
            highlighter: input.old_highlighter,
            line_ref: diff_line.old_line,
        },
        ChangeType::Insert => UnifiedRowStyle {
            line_bg: if hunk_viewed { bg } else { t.diff.added_bg },
            raw_gutter_bg: t.diff.added_gutter_bg,
            gutter_fg: t.diff.added_gutter_fg,
            sign: "+ ",
            word_bg: t.diff.added_word_bg,
            segments: diff_line.new_segments,
            highlighter: input.new_highlighter,
            line_ref: diff_line.new_line,
        },
        ChangeType::Equal | ChangeType::Modified => UnifiedRowStyle {
            line_bg: bg,
            raw_gutter_bg: bg,
            gutter_fg: t.ui.line_number,
            sign: "  ",
            word_bg: bg,
            segments: None,
            highlighter: input.new_highlighter,
            line_ref: diff_line.new_line.or(diff_line.old_line),
        },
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
    let hunk_viewed = is_row_hunk_viewed(
        row_ctx.hunks,
        row_ctx.viewed_hunks,
        line_idx,
        diff_line.change_type,
    );
    let focus_bar = match row_ctx.focused_thread_span {
        Some((s, e, side)) => {
            line_idx >= s && line_idx <= e && diff_line.line_number(side).is_some()
        }
        None => is_in_focused_hunk(
            row_ctx.hunks,
            row_ctx.focused_hunk,
            line_idx,
            diff_line.change_type,
        ),
    };
    let in_annotation = (diff_line.old_line.is_some()
        && is_in_ann_range(line_idx, Some(DiffSide::Old), row_ctx.ann_index_ranges))
        || (diff_line.new_line.is_some()
            && is_in_ann_range(line_idx, Some(DiffSide::New), row_ctx.ann_index_ranges));
    let selection_side = match diff_line.change_type {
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
    if diff_line.hidden_lines > 0 {
        let label = hidden_lines_label(diff_line.hidden_lines);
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
    let style = resolve_unified_row_style(diff_line, flags.hunk_viewed, row_ctx.input, t);
    let Some((num, text)) = style.line_ref else {
        return;
    };

    let gutter_bg = if flags.line_selected {
        blend_with_selection(style.raw_gutter_bg)
    } else {
        style.raw_gutter_bg
    };
    let gutter_text = format_unified_gutter(
        diff_line.old_line.map(|(n, _)| *n),
        diff_line.new_line.map(|(n, _)| *n),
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
            highlighter: style.highlighter,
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
fn render_unified_diff_pane(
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

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::review::Comment;

    fn render_state(state: &mut AppState, width: u16, height: u16) -> (String, FrameHitMap) {
        state.update_search_matches();
        state.get_highlighters();
        let (old_hl, new_hl) = state.session.highlighters_ref().unwrap();
        let review = ReviewStatus {
            agent: "pi idle",
            queued_comments: state.session.queued_count(),
            draft_comments: state.session.draft_count(),
            unread_threads: state.session.unread_thread_count(),
            notice: None,
        };
        let mut output = FrameHitMap::default();
        let mut overlay_cache = OverlayCache::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                output = render_diff(
                    frame,
                    &DiffRenderInput {
                        state,
                        repo_name: None,
                        commit_ref: "main",
                        pr_info: None,
                        old_highlighter: old_hl,
                        new_highlighter: new_hl,
                        editor: None,
                        review: &review,
                    },
                    &mut overlay_cache,
                );
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(buffer::Cell::symbol)
            .collect();
        (screen, output)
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
    fn test_render_diff_side_by_side_hunks_only_and_inline_thread_hit_rect() {
        let old = numbered_lines(30);
        let new = old.replace("line 15\n", "line 15 café updated\n");
        let mut state = AppState::new(
            vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
            None,
        );
        state.set_diff_layout(crate::diff::DiffLayout::Split);
        let (thread_id, _) = state.add_thread(
            "src/lib.rs".into(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 15,
                end_line: 15,
            },
            "check unicode café handling".into(),
        );
        state.session.search_state.set_query("café");

        let (screen, output) = render_state(&mut state, 120, 30);
        assert!(screen.contains("[1] Files"));
        assert!(screen.contains("[2] Old"));
        assert!(screen.contains("New"));
        assert!(screen.contains("unchanged lines"));
        assert!(screen.contains("line 15 café updated"));
        assert!(screen.contains("check unicode café handling"));
        assert!(screen.contains("1 queued"));
        assert_eq!(output.annotation_rects.len(), 1);
        assert_eq!(output.annotation_rects[0].thread_id, thread_id);

        state.set_hunks_only(false, 25);
        let (full_screen, _) = render_state(&mut state, 120, 30);
        assert!(!full_screen.contains("unchanged lines"));
    }

    #[test]
    fn test_render_diff_unified_gutter_threads_and_new_deleted_files() {
        let old = numbered_lines(20);
        let new = old.replace("line 10\n", "line 10 updated\n");
        let mut state = AppState::new(
            vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
            None,
        );
        state.set_diff_layout(crate::diff::DiffLayout::Unified);
        let (thread_id, _) = state.add_thread(
            "src/lib.rs".into(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 10,
                end_line: 10,
            },
            "unified inline thread".into(),
        );

        let (screen, output) = render_state(&mut state, 120, 30);
        assert!(screen.contains("[2] Diff"));
        assert!(!screen.contains("[2] Old"));
        assert!(screen.contains("10      - line 10"));
        assert!(screen.contains("     10 + line 10 updated"));
        assert!(screen.contains("unified inline thread"));
        assert_eq!(output.annotation_rects.len(), 1);
        assert_eq!(output.annotation_rects[0].thread_id, thread_id);

        // Wrapping emits multiple `VisualRow::UnifiedDiff` spans for a single long unified line.
        let long_new = format!("let long_value = \"{}\";\n", "word ".repeat(30));
        let mut wrapped = AppState::new(
            vec![FileDiff::from_contents(
                "src/wrap.rs".into(),
                "let long_value = \"short\";\n".into(),
                long_new,
            )],
            None,
        );
        wrapped.set_diff_layout(crate::diff::DiffLayout::Unified);
        wrapped.show_sidebar = false;
        wrapped.ui_settings.wrap = true;
        let (_, wrap_hit) = render_state(&mut wrapped, 50, 12);
        let insert_spans: Vec<usize> = wrap_hit
            .visual_rows
            .iter()
            .filter_map(|row| match row {
                VisualRow::UnifiedDiff {
                    line_idx: 1,
                    side: DiffSide::New,
                    col_span,
                } => Some(col_span.col_start),
                _ => None,
            })
            .collect();
        assert!(insert_spans.len() >= 2);
        assert_eq!(insert_spans[0], 0);
        assert!(insert_spans[1] > 0);

        // Brand-new files still use the clean single-column `[2] New File` view.
        let mut added = AppState::new(
            vec![FileDiff::from_contents(
                "new.rs".into(),
                String::new(),
                "fn hello() {}\n".into(),
            )],
            None,
        );
        added.set_diff_layout(crate::diff::DiffLayout::Unified);
        let (added_screen, _) = render_state(&mut added, 100, 18);
        assert!(added_screen.contains("[2] New File"));
        assert!(!added_screen.contains("[2] Diff"));
    }

    #[test]
    fn test_render_diff_unified_editor_gutter_matches_focused_hunk_bar() {
        let t = theme::get();
        let mut edited = AppState::new(
            vec![FileDiff::from_contents(
                "src/lib.rs".into(),
                "fn a() {}\nold();\n".into(),
                "fn a() {}\nnew();\n".into(),
            )],
            None,
        );
        edited.set_diff_layout(crate::diff::DiffLayout::Unified);
        edited.show_sidebar = false;
        let editor = AnnotationEditor::new(
            "src/lib.rs".into(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 2,
                end_line: 2,
            },
        );
        let buf = render_buffer_with_editor(&mut edited, Some(&editor), 80, 14);
        // Row 1 = equal line 1, row 2 = `- old()`, row 3 = `+ new()`, row 4 = editor top border.
        let hunk_bar = buf.cell((1, 3)).unwrap();
        let editor_bar = buf.cell((1, 4)).unwrap();
        assert_eq!(hunk_bar.symbol(), "▎");
        assert_eq!(hunk_bar.fg, t.ui.accent);
        assert_eq!(editor_bar.symbol(), "▎");
        assert_eq!(editor_bar.fg, t.ui.accent);
    }

    #[test]
    fn test_render_diff_added_deleted_binary_and_empty_states() {
        let mut added = AppState::new(
            vec![FileDiff::from_contents(
                "new.rs".into(),
                String::new(),
                "fn hello() {}\n".into(),
            )],
            None,
        );
        let (added_screen, _) = render_state(&mut added, 100, 18);
        assert!(added_screen.contains("[2] New File"));
        assert!(added_screen.contains("fn hello()"));

        let mut deleted = AppState::new(
            vec![FileDiff::from_contents(
                "old.rs".into(),
                "fn goodbye() {}\n".into(),
                String::new(),
            )],
            None,
        );
        let (deleted_screen, _) = render_state(&mut deleted, 100, 18);
        assert!(deleted_screen.contains("[2] Deleted File"));
        assert!(deleted_screen.contains("fn goodbye()"));

        let mut binary = AppState::new(
            vec![FileDiff::from_contents(
                "image.png".into(),
                "\0PNG".into(),
                "\0PNG2".into(),
            )],
            None,
        );
        let (binary_screen, _) = render_state(&mut binary, 100, 18);
        assert!(binary_screen.contains("Binary file - not displayed"));

        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal
            .draw(|frame| render_empty_state(frame, true, Some("api"), None, Some("C")))
            .unwrap();
        let empty_screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(buffer::Cell::symbol)
            .collect();
        assert!(empty_screen.contains("Git Review · api"));
        assert!(empty_screen.contains("No changes detected. (watching for changes...)"));
    }

    #[test]
    fn test_render_diff_long_inline_thread_records_hit_rect() {
        let mut state = AppState::new(
            vec![FileDiff::from_contents(
                "a.rs".into(),
                "a\n".into(),
                "b\n".into(),
            )],
            None,
        );
        let (id, _) = state.add_thread("a.rs".into(), AnnotationTarget::File, "one".into());
        for i in 0..8 {
            state.session.threads[0]
                .comments
                .push(Comment::agent(format!("reply {i}"), "pi".into()));
        }
        let (screen, output) = render_state(&mut state, 100, 22);
        assert!(screen.contains("earlier comment"));
        assert_eq!(output.annotation_rects.len(), 1);
        assert_eq!(output.annotation_rects[0].thread_id, id);
        assert!(output.annotation_rects[0].area.height >= 3);
    }

    fn render_buffer(state: &mut AppState, width: u16, height: u16) -> Buffer {
        render_buffer_with_editor(state, None, width, height)
    }

    fn render_buffer_with_editor(
        state: &mut AppState,
        editor: Option<&AnnotationEditor>,
        width: u16,
        height: u16,
    ) -> Buffer {
        state.ensure_cache();
        state.get_highlighters();
        let (old_hl, new_hl) = state.session.highlighters_ref().unwrap();
        let review = ReviewStatus {
            agent: "none",
            queued_comments: 0,
            draft_comments: 0,
            unread_threads: 0,
            notice: None,
        };
        let mut overlay_cache = OverlayCache::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                render_diff(
                    frame,
                    &DiffRenderInput {
                        state,
                        repo_name: None,
                        commit_ref: "main",
                        pr_info: None,
                        old_highlighter: old_hl,
                        new_highlighter: new_hl,
                        editor,
                        review: &review,
                    },
                    &mut overlay_cache,
                );
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn test_render_single_panel_uses_colored_gutter_and_neutral_background() {
        let t = theme::get();

        let mut added = AppState::new(
            vec![FileDiff::from_contents(
                "new.rs".into(),
                String::new(),
                "fn hello() {}\nlet x = 1;\n".into(),
            )],
            None,
        );
        added.show_sidebar = false;
        added.add_thread(
            "new.rs".into(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 2,
                end_line: 2,
            },
            "note".into(),
        );
        let buf = render_buffer(&mut added, 80, 10);
        assert_eq!(buf.cell((1, 1)).unwrap().symbol(), " ");
        let line_num = buf.cell((5, 1)).unwrap();
        assert_eq!(line_num.symbol(), "1");
        assert_eq!(line_num.fg, t.diff.added_gutter_fg);
        assert_eq!(line_num.bg, t.diff.added_gutter_bg);
        assert_eq!(buf.cell((7, 1)).unwrap().bg, t.ui.bg);
        let thread_bar = buf.cell((1, 2)).unwrap();
        assert_eq!(thread_bar.symbol(), "▍");
        assert_eq!(thread_bar.fg, t.ui.accent_muted);

        let mut deleted = AppState::new(
            vec![FileDiff::from_contents(
                "old.rs".into(),
                "fn goodbye() {}\n".into(),
                String::new(),
            )],
            None,
        );
        deleted.show_sidebar = false;
        let del_buf = render_buffer(&mut deleted, 80, 10);
        assert_eq!(del_buf.cell((1, 1)).unwrap().symbol(), " ");
        let del_num = del_buf.cell((5, 1)).unwrap();
        assert_eq!(del_num.symbol(), "1");
        assert_eq!(del_num.fg, t.diff.deleted_gutter_fg);
        assert_eq!(del_num.bg, t.diff.deleted_gutter_bg);
        assert_eq!(del_buf.cell((7, 1)).unwrap().bg, t.ui.bg);
    }

    #[test]
    fn test_focused_and_inactive_pane_borders_and_shared_divider() {
        let width = 100u16;
        let height = 12u16;
        let sidebar_w = (width / 4).clamp(20, 35);
        let right_x = width - 1;
        let bottom_y = height - 2;

        let render_with_focus = |focused: FocusedPanel| {
            let mut state = AppState::new(
                vec![FileDiff::from_contents(
                    "src/lib.rs".into(),
                    "fn old() {}\n".into(),
                    "fn new() {}\n".into(),
                )],
                None,
            );
            state.focused_panel = focused;
            state.show_sidebar = true;
            render_buffer(&mut state, width, height)
        };

        let t = theme::get();

        let diff_buf = render_with_focus(FocusedPanel::DiffView);
        assert_eq!(diff_buf.cell((0, 0)).unwrap().fg, t.ui.border);
        assert_eq!(diff_buf.cell((0, 5)).unwrap().fg, t.ui.border);
        assert_eq!(diff_buf.cell((sidebar_w, 0)).unwrap().symbol(), "┬");
        assert_eq!(
            diff_buf.cell((sidebar_w, 0)).unwrap().fg,
            t.ui.border_focused
        );
        assert_eq!(
            diff_buf.cell((sidebar_w, 5)).unwrap().fg,
            t.ui.border_focused
        );
        assert_eq!(diff_buf.cell((sidebar_w, bottom_y)).unwrap().symbol(), "┴");
        assert_eq!(
            diff_buf.cell((sidebar_w, bottom_y)).unwrap().fg,
            t.ui.border_focused
        );
        assert_eq!(diff_buf.cell((right_x, 5)).unwrap().fg, t.ui.border_focused);

        let sidebar_buf = render_with_focus(FocusedPanel::Sidebar);
        assert_eq!(sidebar_buf.cell((0, 0)).unwrap().fg, t.ui.border_focused);
        assert_eq!(sidebar_buf.cell((0, 5)).unwrap().fg, t.ui.border_focused);
        assert_eq!(sidebar_buf.cell((sidebar_w, 0)).unwrap().symbol(), "┬");
        assert_eq!(
            sidebar_buf.cell((sidebar_w, 0)).unwrap().fg,
            t.ui.border_focused
        );
        assert_eq!(
            sidebar_buf.cell((sidebar_w, 5)).unwrap().fg,
            t.ui.border_focused
        );
        assert_eq!(
            sidebar_buf.cell((sidebar_w, bottom_y)).unwrap().symbol(),
            "┴"
        );
        assert_eq!(
            sidebar_buf.cell((sidebar_w, bottom_y)).unwrap().fg,
            t.ui.border_focused
        );
        assert_eq!(sidebar_buf.cell((right_x, 5)).unwrap().fg, t.ui.border);
    }

    #[test]
    fn test_render_diff_shows_selection_hint_in_footer_only_for_visible_selection() {
        use crate::ui::coordinates::{CursorPosition, SelectionMode};

        let mut state = AppState::new(
            vec![FileDiff::from_contents(
                "src/lib.rs".into(),
                "fn old() {}\nfn keep() {}\n".into(),
                "fn new() {}\nfn keep() {}\n".into(),
            )],
            None,
        );

        let pos = CursorPosition { line: 0, column: 2 };
        state.start_selection(DiffSide::New, pos, SelectionMode::Character);
        state.end_drag();
        let (click_screen, _) = render_state(&mut state, 120, 12);
        assert!(!click_screen.contains("i comment · y copy · esc clear"));

        state.start_selection(DiffSide::New, pos, SelectionMode::Line);
        state.end_drag();
        let (line_screen, _) = render_state(&mut state, 120, 12);
        assert!(line_screen.contains("i comment · y copy · esc clear"));
        assert!(line_screen.contains("fn keep() {}"));
    }

    #[test]
    fn test_render_diff_highlights_focused_thread_and_updates_footer_label() {
        let t = theme::get();
        let old = numbered_lines(20);
        let new = old.replace("line 2\n", "changed 2\n");
        let mut state = AppState::new(
            vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
            None,
        );
        state.show_sidebar = false;
        let (outdated_id, _) = state.add_thread(
            "src/lib.rs".into(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 15,
                end_line: 15,
            },
            "outdated check".into(),
        );
        state.session.threads[0].outdated = true;

        // Focused on hunk in mixed file (1 hunk + 1 standalone thread): unified counter shows `(1/2 · hunk)`.
        let (hunk_screen, hunk_out) = render_state(&mut state, 100, 24);
        assert!(hunk_screen.contains("(1/2 · hunk)"));
        let box_rect = hunk_out.annotation_rects[0].area;
        let unfocused_buf = render_buffer(&mut state, 100, 24);
        assert_eq!(
            unfocused_buf.cell((box_rect.x + 1, box_rect.y)).unwrap().fg,
            t.ui.border
        );

        // Focused on outdated thread: unified counter advances to `(2/2 · thread)`, border highlights in accent.
        state.diff_focus = Some(DiffFocus::Thread(outdated_id.clone()));
        let (thread_screen, _) = render_state(&mut state, 100, 24);
        assert!(thread_screen.contains("(2/2 · thread)"));
        let focused_buf = render_buffer(&mut state, 100, 24);
        assert_eq!(
            focused_buf.cell((box_rect.x + 1, box_rect.y)).unwrap().fg,
            t.ui.accent
        );

        // Resolving while focused shows `(resolved thread)` and highlights the summary row.
        state.toggle_thread_resolved(&outdated_id);
        let (resolved_screen, resolved_out) = render_state(&mut state, 100, 24);
        assert!(resolved_screen.contains("(resolved thread)"));
        let res_rect = resolved_out.annotation_rects[0].area;
        let resolved_buf = render_buffer(&mut state, 100, 24);
        assert_eq!(
            resolved_buf.cell((res_rect.x + 2, res_rect.y)).unwrap().bg,
            t.ui.selection_bg
        );

        // Single-panel new file: focusing a thread switches its line indicator from muted to accent.
        let mut added = AppState::new(
            vec![FileDiff::from_contents(
                "new.rs".into(),
                String::new(),
                "fn hello() {}\nlet x = 1;\n".into(),
            )],
            None,
        );
        added.show_sidebar = false;
        let (new_tid, _) = added.add_thread(
            "new.rs".into(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 2,
                end_line: 2,
            },
            "note".into(),
        );
        added.diff_focus = Some(DiffFocus::Thread(new_tid));
        let added_buf = render_buffer(&mut added, 80, 12);
        let focused_bar = added_buf.cell((1, 2)).unwrap();
        assert_eq!(focused_bar.symbol(), "▎");
        assert_eq!(focused_bar.fg, t.ui.accent);
    }
}
