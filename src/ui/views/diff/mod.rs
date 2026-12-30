mod split;
#[cfg(test)]
mod tests;
mod unified;

use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::diff::highlight::{FileHighlighter, HighlightedFile};
use crate::diff::{ChangeType, DiffSide, FileDiff, InlineSegment};
use crate::review::AnnotationTarget;
use crate::ui::coordinates::{FrameHitMap, ThreadHitRect, VisualColumnSpan};
use crate::ui::editor::AnnotationEditor;
use crate::ui::state::{thread_row_span, AppState, DiffFocus, FocusedPanel, LineSelectMode};
use crate::ui::theme;
use crate::ui::views::diff_lines::{
    apply_selection_to_spans, blend_with_selection, highlight_diff_line, push_wrapped_diff_line,
    segments_to_emphasis_ranges, LineHighlightParams,
};
use crate::ui::views::footer::{
    render_footer, FooterData, FooterFocus, ReviewStatus, SelectionFooter, StopKind,
};
use crate::ui::views::header::render_stacked_header;
use crate::ui::views::overlays::{
    render_overlay_slot, FileOverlayCtx, FileOverlaySlots, OverlayCache, OverlaySlot,
};
use crate::ui::views::sidebar::render_sidebar;
use crate::ui::views::viewport::DiffPaneGeometry;

pub struct DiffRenderInput<'a> {
    pub state: &'a AppState,
    pub repo_name: Option<&'a str>,
    pub commit_ref: &'a str,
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
    viewed_hunks: &[bool],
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
        unified::render_unified_diff_pane(frame, ctx, viewed_hunks, overlay_cache)
    } else {
        split::render_diff_panes(frame, ctx, viewed_hunks, overlay_cache)
    }
}

pub fn render_diff(
    frame: &mut Frame,
    input: &DiffRenderInput<'_>,
    overlay_cache: &mut OverlayCache,
) -> FrameHitMap {
    let state = input.state;
    let geometry = DiffPaneGeometry::for_state(state, frame.area());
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
    let footer_viewed = state.session.viewed_files.contains(&state.current_file);
    render_diff_main_and_footer(frame, input, &geometry, footer_viewed, overlay_cache)
}

/// Renders the diff pane(s) and footer for a caller-supplied [`DiffPaneGeometry`],
/// allowing alternate `[1]` navigators or top scope bars above `[2]` to reuse the exact
/// same split/unified diff renderer and hit-testing.
pub fn render_diff_main_and_footer(
    frame: &mut Frame,
    input: &DiffRenderInput<'_>,
    geometry: &DiffPaneGeometry,
    footer_viewed: bool,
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

    let viewed_hunks: Vec<bool> = state
        .session
        .viewed_hunks
        .get(&diff.filename)
        .filter(|set| !set.is_empty())
        .map(|set| {
            state
                .session
                .hunk_fingerprints_ref()
                .iter()
                .map(|fp| set.contains(fp))
                .collect()
        })
        .unwrap_or_default();
    let panel_ctx = PanelFrameCtx {
        geometry,
        input,
        diff,
        h_scroll,
        title_style,
        border_style,
    };

    let mut hit_map = render_diff_content(frame, &panel_ctx, &viewed_hunks, overlay_cache, t);

    if let Some(sidebar_area) = geometry.sidebar {
        let top_inset = geometry.main.y > sidebar_area.y;
        draw_sidebar_junctions(
            frame,
            geometry.main,
            t.ui.border_focused,
            !is_focused,
            top_inset,
        );
    }

    let line_stats = if diff.is_binary {
        crate::diff::LineStats::default()
    } else {
        state.session.line_stats()
    };
    let selection = selection_footer_for(state, geometry, input.editor.is_some());
    hit_map.footer_hits = render_footer(
        frame,
        geometry.footer,
        &FooterData {
            filename: &diff.filename,
            repo_name: input.repo_name,
            commit_ref: input.commit_ref,
            watching: state.session.watching,
            viewed: footer_viewed,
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

pub(in crate::ui) fn draw_sidebar_junctions(
    frame: &mut Frame,
    main_area: Rect,
    border_color: Color,
    recolor_shared_edge: bool,
    top_inset: bool,
) {
    let junction_x = main_area.x;
    let top_y = main_area.y;
    let bottom_y = main_area.y + main_area.height.saturating_sub(1);
    let buf = frame.buffer_mut();
    if let Some(cell) = buf.cell_mut(Position::new(junction_x, top_y)) {
        cell.set_char(if top_inset { '├' } else { '┬' });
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
    highlighted: HighlightedFile<'a>,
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
        highlighted: Some(params.highlighted),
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
    viewed_hunks: &[bool],
    line_idx: usize,
    change_type: ChangeType,
) -> bool {
    !viewed_hunks.is_empty()
        && !matches!(change_type, ChangeType::Equal)
        && hunks
            .iter()
            .rposition(|&h| h <= line_idx)
            .is_some_and(|idx| viewed_hunks.get(idx).copied().unwrap_or(false))
}
