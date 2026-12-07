use std::collections::HashSet;

use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::diff::context::compute_context_lines;
use crate::diff::highlight::FileHighlighter;
use crate::diff::{
    hunk_comment_lines, ChangeType, DiffFullscreen, DiffPanelFocus, FileDiff, InlineSegment, PrInfo,
};
use crate::review::AnnotationTarget;
use crate::search::MatchPanel;
use crate::ui::coordinates::ThreadHitRect;
use crate::ui::editor::AnnotationEditor;
use crate::ui::state::{thread_row_span, AppState, DiffFocus, FocusedPanel, LineSelectMode};
use crate::ui::theme;
use crate::ui::views::diff_lines::{
    apply_selection_to_spans, blank_diff_line, blend_with_selection, generate_stripe_pattern,
    get_selection_range_for_line, hidden_lines_label, highlight_diff_line, make_indicator_span,
    pad_line_bg, push_wrapped_diff_line, render_context_lines, segments_to_emphasis_ranges,
    separator_line, top_line_position, DiffLineStyle, LineHighlightParams,
};
use crate::ui::views::footer::{
    render_footer, FooterData, FooterFocus, ReviewStatus, SelectionFooter, StopKind,
};
use crate::ui::views::header::render_stacked_header;
use crate::ui::views::overlays::{
    build_slots, compute_target_index_ranges, file_slots_height, is_in_ann_range,
    render_overlay_slot, OverlaySlot, SlotBuildCtx,
};
use crate::ui::views::sidebar::render_sidebar;
use crate::ui::views::viewport::DiffPaneGeometry;

pub struct DiffRenderInput<'a> {
    pub state: &'a AppState,
    pub commit_ref: &'a str,
    pub pr_info: Option<&'a PrInfo>,
    pub old_highlighter: &'a FileHighlighter,
    pub new_highlighter: &'a FileHighlighter,
    pub editor: Option<&'a AnnotationEditor<'a>>,
    pub review: &'a ReviewStatus<'a>,
}

#[derive(Default)]
pub struct DiffRenderOutput {
    pub content_row_offset: usize,
    pub overlay_gaps: Vec<(usize, usize)>,
    pub annotation_rects: Vec<ThreadHitRect>,
    pub editor_rect: Option<Rect>,
}

pub fn render_empty_state(frame: &mut Frame, watching: bool, repository_name: Option<&str>) {
    let t = theme::get();
    let watch_hint = if watching {
        " (watching for changes...)"
    } else {
        ""
    };
    let title = match repository_name {
        Some(name) => format!(" Git Review · {name} "),
        None => " Git Review ".to_string(),
    };
    let msg = Paragraph::new(format!("No changes detected.{watch_hint}"))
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

fn active_highlighted_thread_id<'a>(state: &'a AppState, filename: &str) -> Option<&'a str> {
    if let Some(id) = state.focused_thread_id() {
        return state
            .thread_by_id(id)
            .filter(|t| t.filename == filename)
            .map(|t| t.id.as_str());
    }
    if !state
        .threads
        .iter()
        .any(|t| t.filename == filename && !t.resolved)
    {
        return None;
    }
    state
        .focused_hunk()
        .and_then(|hunk_idx| state.linked_thread_for_hunk(hunk_idx))
        .map(|t| t.id.as_str())
}

fn focused_thread_line_span(
    state: &AppState,
    filename: &str,
) -> Option<(usize, usize, DiffPanelFocus)> {
    let thread_id = state.focused_thread_id()?;
    let thread = state
        .thread_by_id(thread_id)
        .filter(|t| t.filename == filename)?;
    let AnnotationTarget::LineRange { panel, .. } = thread.target else {
        return None;
    };
    let (start_row, end_row) = thread_row_span(state.side_by_side_ref(), &thread.target)?;
    Some((start_row, end_row, panel))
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
        .and_then(|id| state.thread_by_id(id))
        .is_some_and(|thread| thread.resolved)
    {
        return FooterFocus::ResolvedThread;
    }
    if !state
        .threads
        .iter()
        .any(|t| t.filename == diff.filename && !t.resolved)
    {
        return FooterFocus::Hunks {
            focused: state.focused_hunk(),
            total: state.hunks_ref().len(),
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

pub fn render_diff(frame: &mut Frame, input: &DiffRenderInput<'_>) -> DiffRenderOutput {
    let state = input.state;
    let diff = &state.file_diffs[state.current_file];
    let area = frame.area();
    let t = theme::get();
    let h_scroll = if state.settings.wrap {
        0
    } else {
        state.h_scroll
    };

    let geometry = DiffPaneGeometry::calculate(
        area,
        state.stacked_mode,
        state.show_sidebar,
        diff.effective_fullscreen(state.diff_fullscreen),
    );
    if let Some(header_area) = geometry.header_area {
        render_stacked_header(
            frame,
            header_area,
            state.current_commit(),
            state.current_commit_index,
            state.stacked_commits.len(),
            state.vcs_name,
        );
    }
    if let Some(sidebar_area) = geometry.sidebar_area {
        render_sidebar(frame, sidebar_area, state);
    }
    let main_area = geometry.main_area;
    let footer_area = geometry.footer_area;

    let is_focused = state.focused_panel == FocusedPanel::DiffView;
    let border_style = Style::default().fg(if is_focused {
        t.ui.border_focused
    } else {
        t.ui.border
    });
    let title_style = if is_focused {
        Style::default().fg(t.ui.accent)
    } else {
        Style::default().fg(t.ui.text_muted)
    };

    let empty_viewed_hunks = HashSet::new();
    let viewed_hunks = state
        .viewed_hunks
        .get(&diff.filename)
        .unwrap_or(&empty_viewed_hunks);

    let output = if diff.is_binary {
        let message = Line::from(vec![Span::styled(
            "Binary file - not displayed",
            Style::default().fg(t.ui.text_muted),
        )]);
        let para = Paragraph::new(vec![message])
            .style(Style::default().bg(t.ui.bg))
            .alignment(Alignment::Center)
            .block(
                Block::default()
                    .title(Line::styled(format!(" {} ", diff.filename), title_style))
                    .borders(Borders::ALL)
                    .border_style(border_style)
                    .style(Style::default().bg(t.ui.bg)),
            );
        frame.render_widget(para, main_area);
        DiffRenderOutput::default()
    } else if diff.is_new_file() {
        render_single_panel(
            frame,
            &geometry,
            input,
            diff,
            SinglePanelKind::Added,
            h_scroll,
            title_style,
            border_style,
        )
    } else if diff.is_deleted_file() {
        render_single_panel(
            frame,
            &geometry,
            input,
            diff,
            SinglePanelKind::Deleted,
            h_scroll,
            title_style,
            border_style,
        )
    } else {
        render_side_by_side(
            frame,
            &geometry,
            input,
            diff,
            viewed_hunks,
            h_scroll,
            title_style,
            border_style,
        )
    };

    if state.show_sidebar {
        draw_sidebar_junctions(frame, main_area, t.ui.border_focused, !is_focused);
    }

    let line_stats = if diff.is_binary {
        crate::diff::LineStats::default()
    } else {
        state.line_stats()
    };
    let can_switch_side = diff.effective_fullscreen(state.diff_fullscreen) == DiffFullscreen::None;
    let selection = if input.editor.is_none() && state.selection.has_visible_selection() {
        match state.line_select {
            Some(LineSelectMode::Cursor) => SelectionFooter::KeyboardCursor { can_switch_side },
            Some(LineSelectMode::Range) => SelectionFooter::KeyboardRange { can_switch_side },
            None => SelectionFooter::Mouse,
        }
    } else {
        SelectionFooter::None
    };
    render_footer(
        frame,
        footer_area,
        FooterData {
            filename: &diff.filename,
            commit_ref: input.commit_ref,
            pr_info: input.pr_info,
            watching: state.watching,
            current_file: state.current_file,
            viewed_files: &state.viewed_files,
            line_stats_added: line_stats.added,
            line_stats_removed: line_stats.removed,
            focus: footer_focus_for(state, diff),
            search_state: &state.search_state,
            selection,
            area_width: area.width,
            review: input.review,
        },
    );

    output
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

#[derive(Clone, Copy)]
enum SinglePanelKind {
    Added,
    Deleted,
}

#[allow(clippy::too_many_arguments)]
fn render_single_panel(
    frame: &mut Frame,
    geometry: &DiffPaneGeometry,
    input: &DiffRenderInput<'_>,
    diff: &FileDiff,
    kind: SinglePanelKind,
    h_scroll: u16,
    title_style: Style,
    border_style: Style,
) -> DiffRenderOutput {
    let main_area = geometry.main_area;
    let state = input.state;
    let t = theme::get();
    let bg = t.ui.bg;
    let side_by_side = state.side_by_side_ref();

    let (title, panel_focus, match_panel, source, tree_map, highlighter, gutter_bg_base, gutter_fg) =
        match kind {
            SinglePanelKind::Added => (
                " [2] New File ",
                DiffPanelFocus::New,
                MatchPanel::New,
                &diff.new_content,
                &state.cached_trees.new_file_trees,
                input.new_highlighter,
                t.diff.added_gutter_bg,
                t.diff.added_gutter_fg,
            ),
            SinglePanelKind::Deleted => (
                " [2] Deleted File ",
                DiffPanelFocus::Old,
                MatchPanel::Old,
                &diff.old_content,
                &state.cached_trees.old_file_trees,
                input.old_highlighter,
                t.diff.deleted_gutter_bg,
                t.diff.deleted_gutter_fg,
            ),
        };

    let visible_height = geometry.viewport_height();
    let scroll_usize = state.scroll as usize;
    let context = compute_context_lines(
        source,
        &diff.filename,
        tree_map,
        top_line_position(side_by_side, scroll_usize, panel_focus),
        &state.settings.context,
        state.settings.tab_width,
    );
    let context_count = context.len();

    let highlighted_thread_id = active_highlighted_thread_id(state, &diff.filename);
    let focused_thread_span = focused_thread_line_span(state, &diff.filename);
    let slot_width = |target: &AnnotationTarget| geometry.slot_width(target);
    let file_ctx = SlotBuildCtx {
        filename: &diff.filename,
        file_level: true,
        visible_height,
        tab_width: state.settings.tab_width,
        focused_thread_id: highlighted_thread_id,
        theme: t,
    };
    let line_ctx = SlotBuildCtx {
        file_level: false,
        ..file_ctx
    };
    let file_slots = build_slots(&state.threads, input.editor, &file_ctx, &slot_width);
    let line_slots = build_slots(&state.threads, input.editor, &line_ctx, &slot_width);

    let annotation_height = file_slots_height(&file_slots);
    let content_row_offset = context_count + annotation_height;
    let content_height = visible_height
        .saturating_sub(context_count)
        .saturating_sub(annotation_height);

    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut slot_overlays: Vec<(usize, &OverlaySlot)> = Vec::new();
    let mut overlay_gaps: Vec<(usize, usize)> = Vec::new();

    if state.settings.context.enabled && context_count > 0 {
        render_context_lines(
            &context,
            context_count,
            &mut lines,
            &diff.filename,
            highlighter,
            state.settings.tab_width,
        );
    }

    for slot in &file_slots {
        let slot_start = lines.len();
        for _ in 0..slot.height() {
            lines.push(Line::from(vec![Span::raw("")]));
        }
        slot_overlays.push((slot_start, slot));
    }

    let ann_index_ranges = compute_target_index_ranges(&line_slots, side_by_side);
    let focus_style = Style::default().fg(t.ui.accent);
    let annotation_indicator_style = Style::default().fg(t.ui.accent_muted);
    let row_target_width = (main_area.width as usize).saturating_sub(2) + h_scroll as usize;

    for (i, diff_line) in side_by_side
        .iter()
        .skip(scroll_usize)
        .take(content_height)
        .enumerate()
    {
        let line_idx = scroll_usize + i;
        let selection_range = get_selection_range_for_line(line_idx, panel_focus, &state.selection);
        let in_annotation = is_in_ann_range(line_idx, None, &ann_index_ranges);
        let in_focused_thread =
            focused_thread_span.is_some_and(|(s, e, _)| line_idx >= s && line_idx <= e);
        let line_selected = selection_range.is_some_and(|(s, e)| s == 0 && e == usize::MAX);

        let side_line = match kind {
            SinglePanelKind::Added => diff_line.new_line.as_ref(),
            SinglePanelKind::Deleted => diff_line.old_line.as_ref(),
        };
        if let Some((num, text)) = side_line {
            let gutter_bg = if line_selected {
                blend_with_selection(gutter_bg_base)
            } else {
                gutter_bg_base
            };
            let prefix_spans = vec![
                make_indicator_span(
                    in_focused_thread,
                    in_annotation,
                    line_selected,
                    bg,
                    focus_style,
                    annotation_indicator_style,
                ),
                Span::styled(
                    format!("{num:4} "),
                    Style::default().fg(gutter_fg).bg(gutter_bg),
                ),
            ];
            let matches = state
                .search_state
                .get_matches_for_line(line_idx, match_panel);
            let content_spans = highlight_diff_line(&LineHighlightParams {
                text,
                filename: &diff.filename,
                line_bg: Some(bg),
                word_emphasis: None,
                search_ranges: &matches,
                highlighter: Some(highlighter),
                line_number: Some(*num),
                tab_width: state.settings.tab_width,
            });
            let content_spans = apply_selection_to_spans(content_spans, selection_range, bg);
            let row_bg = if line_selected {
                blend_with_selection(bg)
            } else {
                bg
            };
            push_wrapped_diff_line(
                &mut lines,
                prefix_spans,
                content_spans,
                row_target_width,
                row_bg,
                state.settings.wrap,
            );
        }

        for slot in &line_slots {
            if let AnnotationTarget::LineRange {
                panel, end_line, ..
            } = slot.target()
            {
                if diff_line.line_number(*panel) == Some(*end_line) {
                    let num_ann_lines = slot.height();
                    let line_pos = lines.len();
                    overlay_gaps.push((i, num_ann_lines));
                    for _ in 0..num_ann_lines {
                        lines.push(Line::from(vec![Span::raw("")]));
                    }
                    slot_overlays.push((line_pos, slot));
                }
            }
        }
    }

    let para = Paragraph::new(lines)
        .style(Style::default().bg(bg))
        .scroll((0, h_scroll))
        .block(
            Block::default()
                .title(Line::styled(title, title_style))
                .borders(Borders::ALL)
                .border_style(border_style),
        );
    frame.render_widget(para, main_area);

    let mut annotation_rects = Vec::new();
    let mut editor_rect = None;
    for &(line_pos, slot) in &slot_overlays {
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

    DiffRenderOutput {
        content_row_offset,
        overlay_gaps,
        annotation_rects,
        editor_rect,
    }
}

struct PanelRowParams<'a> {
    show_indicator: bool,
    focus_bar: bool,
    in_annotation: bool,
    line_selected: bool,
    selection_range: Option<(usize, usize)>,
    line: Option<&'a (usize, String)>,
    segments: Option<&'a Vec<InlineSegment>>,
    change_type: ChangeType,
    hunk_viewed: bool,
    line_bg: Option<Color>,
    gutter_bg: Option<Color>,
    gutter_fg: Option<Color>,
    word_bg: Color,
    match_panel: MatchPanel,
    line_idx: usize,
    highlighter: &'a FileHighlighter,
    row_target_width: usize,
}

fn render_panel_row(
    out: &mut Vec<Line<'static>>,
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

    let matches = state
        .search_state
        .get_matches_for_line(params.line_idx, params.match_panel);
    let emphasis_storage = (matches!(params.change_type, ChangeType::Modified)
        && !params.hunk_viewed)
        .then_some(params.segments)
        .flatten()
        .map(|segs| segments_to_emphasis_ranges(segs));
    let word_emphasis = emphasis_storage
        .as_deref()
        .map(|ranges| (params.word_bg, ranges));

    let content_spans = highlight_diff_line(&LineHighlightParams {
        text,
        filename,
        line_bg: params.line_bg,
        word_emphasis,
        search_ranges: &matches,
        highlighter: Some(params.highlighter),
        line_number: Some(*num),
        tab_width: state.settings.tab_width,
    });
    let base_bg = params.line_bg.unwrap_or(bg);
    let content_spans = apply_selection_to_spans(content_spans, params.selection_range, base_bg);
    let row_bg = if params.line_selected {
        blend_with_selection(base_bg)
    } else {
        base_bg
    };
    push_wrapped_diff_line(
        out,
        prefix_spans,
        content_spans,
        params.row_target_width,
        row_bg,
        state.settings.wrap,
    );
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn render_side_by_side(
    frame: &mut Frame,
    geometry: &DiffPaneGeometry,
    input: &DiffRenderInput<'_>,
    diff: &FileDiff,
    viewed_hunks: &HashSet<usize>,
    h_scroll: u16,
    title_style: Style,
    border_style: Style,
) -> DiffRenderOutput {
    let state = input.state;
    let t = theme::get();
    let bg = t.ui.bg;
    let side_by_side = state.side_by_side_ref();
    let hunks = state.hunks_ref();
    let (old_area, new_area) = (geometry.old_area, geometry.new_area);

    let scroll_usize = state.scroll as usize;
    let old_context = compute_context_lines(
        &diff.old_content,
        &diff.filename,
        &state.cached_trees.old_file_trees,
        top_line_position(side_by_side, scroll_usize, DiffPanelFocus::Old),
        &state.settings.context,
        state.settings.tab_width,
    );
    let new_context = compute_context_lines(
        &diff.new_content,
        &diff.filename,
        &state.cached_trees.new_file_trees,
        top_line_position(side_by_side, scroll_usize, DiffPanelFocus::New),
        &state.settings.context,
        state.settings.tab_width,
    );
    let context_count = old_context.len().max(new_context.len());

    let visible_height = geometry.viewport_height();
    let content_height = visible_height.saturating_sub(context_count);

    let highlighted_thread_id = active_highlighted_thread_id(state, &diff.filename);
    let focused_thread_span = focused_thread_line_span(state, &diff.filename);
    let slot_width = |target: &AnnotationTarget| geometry.slot_width(target);
    let file_ctx = SlotBuildCtx {
        filename: &diff.filename,
        file_level: true,
        visible_height,
        tab_width: state.settings.tab_width,
        focused_thread_id: highlighted_thread_id,
        theme: t,
    };
    let line_ctx = SlotBuildCtx {
        file_level: false,
        ..file_ctx
    };
    let file_slots = build_slots(&state.threads, input.editor, &file_ctx, &slot_width);
    let line_slots = build_slots(&state.threads, input.editor, &line_ctx, &slot_width);

    let content_row_offset = context_count + file_slots_height(&file_slots);
    let mut old_lines: Vec<Line<'static>> = Vec::new();
    let mut new_lines: Vec<Line<'static>> = Vec::new();
    let mut slot_overlays: Vec<(usize, &OverlaySlot)> = Vec::new();
    let mut overlay_gaps: Vec<(usize, usize)> = Vec::new();

    if state.settings.context.enabled && context_count > 0 {
        if old_area.is_some() {
            render_context_lines(
                &old_context,
                context_count,
                &mut old_lines,
                &diff.filename,
                input.old_highlighter,
                state.settings.tab_width,
            );
        }
        if new_area.is_some() {
            render_context_lines(
                &new_context,
                context_count,
                &mut new_lines,
                &diff.filename,
                input.new_highlighter,
                state.settings.tab_width,
            );
        }
    }

    for slot in &file_slots {
        let slot_start = old_lines.len().max(new_lines.len());
        for _ in 0..slot.height() {
            if old_area.is_some() {
                old_lines.push(Line::from(vec![Span::raw("")]));
            }
            if new_area.is_some() {
                new_lines.push(Line::from(vec![Span::raw("")]));
            }
        }
        slot_overlays.push((slot_start, slot));
    }

    let ann_index_ranges = compute_target_index_ranges(&line_slots, side_by_side);
    let focused_hunk = state.focused_hunk();
    let commented_side = focused_hunk
        .and_then(|hunk_idx| hunks.get(hunk_idx))
        .and_then(|&hunk_start| hunk_comment_lines(side_by_side, hunk_start, state.diff_fullscreen))
        .map(|(panel, _, _)| panel);

    let mut border_marker_rows: Vec<usize> = Vec::new();
    let mut border_focus_rows: Vec<usize> = Vec::new();

    let old_row_target_width = geometry.old_row_target_width() + h_scroll as usize;
    let new_row_target_width = geometry.new_row_target_width() + h_scroll as usize;

    let is_in_focused_hunk = |line_idx: usize, change_type: ChangeType| -> bool {
        if matches!(change_type, ChangeType::Equal) {
            return false;
        }
        if let Some(hunk_idx) = focused_hunk {
            if let Some(&hunk_start) = hunks.get(hunk_idx) {
                let hunk_end = hunks.get(hunk_idx + 1).copied().unwrap_or(usize::MAX);
                return line_idx >= hunk_start && line_idx < hunk_end;
            }
        }
        false
    };

    for (i, diff_line) in side_by_side
        .iter()
        .skip(scroll_usize)
        .take(content_height)
        .enumerate()
    {
        let line_idx = scroll_usize + i;
        if diff_line.hidden_lines > 0 {
            let label = hidden_lines_label(diff_line.hidden_lines);
            if old_area.is_some() {
                old_lines.push(separator_line(&label, old_row_target_width, t));
            }
            if new_area.is_some() {
                let label = if old_area.is_some() {
                    ""
                } else {
                    label.as_str()
                };
                new_lines.push(separator_line(label, new_row_target_width, t));
            }
            continue;
        }

        let in_focused = is_in_focused_hunk(line_idx, diff_line.change_type);
        let hunk_viewed = !matches!(diff_line.change_type, ChangeType::Equal)
            && hunks
                .iter()
                .rposition(|&h| h <= line_idx)
                .is_some_and(|idx| viewed_hunks.contains(&idx));
        let mut style = DiffLineStyle::for_change_type(diff_line.change_type, bg, t);
        if hunk_viewed {
            if style.old_bg.is_some() {
                style.old_bg = Some(bg);
            }
            if style.new_bg.is_some() {
                style.new_bg = Some(bg);
            }
        }

        let old_selection_range =
            get_selection_range_for_line(line_idx, DiffPanelFocus::Old, &state.selection);
        let new_selection_range =
            get_selection_range_for_line(line_idx, DiffPanelFocus::New, &state.selection);
        let old_in_annotation =
            is_in_ann_range(line_idx, Some(DiffPanelFocus::Old), &ann_index_ranges);
        let new_in_annotation =
            is_in_ann_range(line_idx, Some(DiffPanelFocus::New), &ann_index_ranges);

        let thread_focus_on_old = focused_thread_span.is_some_and(|(s, e, panel)| {
            line_idx >= s
                && line_idx <= e
                && panel == DiffPanelFocus::Old
                && diff_line.old_line.is_some()
        });
        let thread_focus_on_new = focused_thread_span.is_some_and(|(s, e, panel)| {
            line_idx >= s
                && line_idx <= e
                && panel != DiffPanelFocus::Old
                && diff_line.new_line.is_some()
        });
        let focus_on_old = thread_focus_on_old
            || (in_focused
                && match commented_side {
                    Some(DiffPanelFocus::Old) => diff_line.old_line.is_some(),
                    _ => new_area.is_none(),
                });
        let focus_on_new = thread_focus_on_new
            || (in_focused
                && match commented_side {
                    Some(DiffPanelFocus::New) => diff_line.new_line.is_some(),
                    _ => old_area.is_none(),
                });

        let old_start_len = old_lines.len();
        let new_start_len = new_lines.len();

        if old_area.is_some() {
            render_panel_row(
                &mut old_lines,
                &PanelRowParams {
                    show_indicator: true,
                    focus_bar: focus_on_old,
                    in_annotation: old_in_annotation,
                    line_selected: old_selection_range
                        .is_some_and(|(s, e)| s == 0 && e == usize::MAX),
                    selection_range: old_selection_range,
                    line: diff_line.old_line.as_ref(),
                    segments: diff_line.old_segments.as_ref(),
                    change_type: diff_line.change_type,
                    hunk_viewed,
                    line_bg: style.old_bg,
                    gutter_bg: style.old_gutter_bg,
                    gutter_fg: style.old_gutter_fg,
                    word_bg: t.diff.deleted_word_bg,
                    match_panel: MatchPanel::Old,
                    line_idx,
                    highlighter: input.old_highlighter,
                    row_target_width: old_row_target_width,
                },
                &diff.filename,
                state,
                t,
            );
        }

        if new_area.is_some() {
            render_panel_row(
                &mut new_lines,
                &PanelRowParams {
                    show_indicator: old_area.is_none(),
                    focus_bar: focus_on_new,
                    in_annotation: new_in_annotation,
                    line_selected: new_selection_range
                        .is_some_and(|(s, e)| s == 0 && e == usize::MAX),
                    selection_range: new_selection_range,
                    line: diff_line.new_line.as_ref(),
                    segments: diff_line.new_segments.as_ref(),
                    change_type: diff_line.change_type,
                    hunk_viewed,
                    line_bg: style.new_bg,
                    gutter_bg: style.new_gutter_bg,
                    gutter_fg: style.new_gutter_fg,
                    word_bg: t.diff.added_word_bg,
                    match_panel: MatchPanel::New,
                    line_idx,
                    highlighter: input.new_highlighter,
                    row_target_width: new_row_target_width,
                },
                &diff.filename,
                state,
                t,
            );
        }

        let old_row_count = old_lines.len().saturating_sub(old_start_len);
        let new_row_count = new_lines.len().saturating_sub(new_start_len);
        let row_count = old_row_count.max(new_row_count);
        if old_area.is_some() {
            for _ in old_row_count..row_count {
                old_lines.push(blank_diff_line(
                    old_row_target_width,
                    style.old_bg.unwrap_or(bg),
                ));
            }
        }
        if new_area.is_some() {
            for _ in new_row_count..row_count {
                new_lines.push(blank_diff_line(
                    new_row_target_width,
                    style.new_bg.unwrap_or(bg),
                ));
            }
        }

        let screen_lines = old_start_len..old_start_len + row_count;
        if new_in_annotation {
            border_marker_rows.extend(screen_lines.clone());
        }
        if focus_on_new {
            border_focus_rows.extend(screen_lines);
        }

        for slot in &line_slots {
            if let AnnotationTarget::LineRange {
                panel, end_line, ..
            } = slot.target()
            {
                if diff_line.line_number(*panel) == Some(*end_line) {
                    let num_lines = slot.height();
                    let line_pos = if old_area.is_some() {
                        old_lines.len()
                    } else {
                        new_lines.len()
                    };
                    overlay_gaps.push((i, num_lines));
                    for _ in 0..num_lines {
                        if old_area.is_some() {
                            old_lines.push(Line::from(vec![Span::raw("")]));
                        }
                        if new_area.is_some() {
                            new_lines.push(Line::from(vec![Span::raw("")]));
                        }
                    }
                    slot_overlays.push((line_pos, slot));
                }
            }
        }
    }

    if let Some(area) = old_area {
        let old_para = Paragraph::new(old_lines)
            .style(Style::default().bg(bg))
            .scroll((0, h_scroll))
            .block(
                Block::default()
                    .title(Line::styled(" [2] Old ", title_style))
                    .borders(Borders::ALL)
                    .border_style(border_style),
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
            .scroll((0, h_scroll))
            .block(
                Block::default()
                    .title(Line::styled(" New ", title_style))
                    .borders(new_borders)
                    .style(Style::default().bg(bg))
                    .border_style(border_style),
            );
        frame.render_widget(new_para, area);
    }

    // Paint new-panel markers and focus bar onto the shared border in side-by-side mode.
    if let (Some(old_a), Some(_)) = (old_area, new_area) {
        if old_a.width >= 2 && old_a.height >= 2 {
            let border_x = old_a.x + old_a.width - 1;
            let content_start = old_a.y + 1;
            let buf = frame.buffer_mut();

            let markers = border_marker_rows
                .iter()
                .map(|&row| (row, t.ui.accent_muted));
            let focus_bar = border_focus_rows.iter().map(|&row| (row, t.ui.accent));
            for (para_row, color) in markers.chain(focus_bar) {
                let screen_row = content_start.saturating_add(para_row as u16);
                if screen_row < old_a.y + old_a.height - 1 {
                    if let Some(cell) = buf.cell_mut(Position::new(border_x, screen_row)) {
                        cell.set_fg(color);
                        cell.set_char('▎');
                    }
                }
            }
        }
    }

    let mut annotation_rects = Vec::new();
    let mut editor_rect = None;
    for &(line_pos, slot) in &slot_overlays {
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

    if let (Some(old_a), Some(_)) = (old_area, new_area) {
        if old_a.width >= 2 && old_a.height >= 2 {
            let border_x = old_a.x + old_a.width - 1;
            let content_start = old_a.y + 1;
            let buf = frame.buffer_mut();

            for &(line_pos, slot) in &slot_overlays {
                if let AnnotationTarget::LineRange { panel, .. } = slot.target() {
                    if matches!(panel, DiffPanelFocus::New | DiffPanelFocus::None) {
                        let color = if slot.is_focused() {
                            t.ui.accent
                        } else {
                            t.ui.accent_muted
                        };
                        for row_offset in 0..slot.height() {
                            let screen_row = content_start
                                .saturating_add(line_pos as u16)
                                .saturating_add(row_offset as u16);
                            if screen_row < old_a.y + old_a.height - 1 {
                                if let Some(cell) =
                                    buf.cell_mut(Position::new(border_x, screen_row))
                                {
                                    cell.set_fg(color);
                                    cell.set_char('▎');
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    DiffRenderOutput {
        content_row_offset,
        overlay_gaps,
        annotation_rects,
        editor_rect,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::review::Comment;

    fn render_state(state: &mut AppState, width: u16, height: u16) -> (String, DiffRenderOutput) {
        state.update_search_matches();
        state.get_highlighters();
        let (old_hl, new_hl) = state.highlighters_ref().unwrap();
        let review = ReviewStatus {
            agent: "pi idle",
            queued_comments: state.queued_count(),
            draft_comments: state.draft_count(),
            notice: None,
        };
        let mut output = DiffRenderOutput::default();
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                output = render_diff(
                    frame,
                    &DiffRenderInput {
                        state,
                        commit_ref: "main",
                        pr_info: None,
                        old_highlighter: old_hl,
                        new_highlighter: new_hl,
                        editor: None,
                        review: &review,
                    },
                );
            })
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        (screen, output)
    }

    #[test]
    fn test_render_diff_side_by_side_hunks_only_and_inline_thread_hit_rect() {
        let old: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 15\n", "line 15 café updated\n");
        let mut state = AppState::new(
            vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
            None,
        );
        let (thread_id, _) = state.add_thread(
            "src/lib.rs".into(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::New,
                start_line: 15,
                end_line: 15,
            },
            "check unicode café handling".into(),
        );
        state.search_state.query = "café".to_string();
        state.mark_search_dirty();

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
            .draw(|frame| render_empty_state(frame, true, Some("api")))
            .unwrap();
        let empty_screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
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
            state.threads[0]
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
        state.ensure_cache();
        state.get_highlighters();
        let (old_hl, new_hl) = state.highlighters_ref().unwrap();
        let review = ReviewStatus {
            agent: "none",
            queued_comments: 0,
            draft_comments: 0,
            notice: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                render_diff(
                    frame,
                    &DiffRenderInput {
                        state,
                        commit_ref: "main",
                        pr_info: None,
                        old_highlighter: old_hl,
                        new_highlighter: new_hl,
                        editor: None,
                        review: &review,
                    },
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
                panel: DiffPanelFocus::New,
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
        state.start_selection(DiffPanelFocus::New, pos, SelectionMode::Character);
        state.end_drag();
        let (click_screen, _) = render_state(&mut state, 120, 12);
        assert!(!click_screen.contains("i comment · y copy · esc clear"));

        state.start_selection(DiffPanelFocus::New, pos, SelectionMode::Line);
        state.end_drag();
        let (line_screen, _) = render_state(&mut state, 120, 12);
        assert!(line_screen.contains("i comment · y copy · esc clear"));
        assert!(line_screen.contains("fn keep() {}"));
    }

    #[test]
    fn test_render_diff_highlights_focused_thread_and_updates_footer_label() {
        let t = theme::get();
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old.replace("line 2\n", "changed 2\n");
        let mut state = AppState::new(
            vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
            None,
        );
        state.show_sidebar = false;
        let (outdated_id, _) = state.add_thread(
            "src/lib.rs".into(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::New,
                start_line: 15,
                end_line: 15,
            },
            "outdated check".into(),
        );
        state.threads[0].outdated = true;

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
                panel: DiffPanelFocus::New,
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
