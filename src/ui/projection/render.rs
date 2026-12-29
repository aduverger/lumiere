use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::projection::{ChangeKind, ImpactModel, TierFileSlice};
use crate::ui::coordinates::FrameHitMap;
use crate::ui::state::FocusedPanel;
use crate::ui::theme::{self, Theme};
use crate::ui::views::diff::{draw_sidebar_junctions, render_diff_main_and_footer};
use crate::ui::views::footer::{render_footer, FooterData, FooterFocus, SelectionFooter};
use crate::ui::views::header::render_stacked_header;
use crate::ui::views::{DiffPaneGeometry, DiffRenderInput, OverlayCache};

use super::scene::{CardRole, ImpactCard, ImpactScene};
use super::ProjectionSession;

fn render_impact_header(frame: &mut Frame, area: Rect, state: &crate::ui::state::AppState) {
    let stacked = state.session.stacked();
    render_stacked_header(
        frame,
        area,
        state.session.current_stacked_entry(),
        stacked.map_or(0, |s| s.index),
        stacked.map_or(0, crate::session::StackedState::len),
        state.session.vcs_name,
    );
}

/// Renders the complete Impact view (either Pixel/Text Call Graph or Tier-Filtered Code Diff).
pub(crate) fn render_impact_frame(
    frame: &mut Frame,
    proj: &mut ProjectionSession,
    input: &DiffRenderInput<'_>,
    overlay_cache: &mut OverlayCache,
    suppress_graphics: bool,
) -> FrameHitMap {
    let state = input.state;
    let base_geom = DiffPaneGeometry::for_state(state, frame.area());

    if let Some(header_area) = base_geom.header {
        render_impact_header(frame, header_area, state);
    }

    if let Some(sidebar_area) = base_geom.sidebar {
        proj.navigator.render_sidebar(
            frame,
            sidebar_area,
            state.focused_panel,
            proj.model.as_ref(),
            proj.indexing,
        );
    }

    let footer_viewed = proj.navigator.is_active_viewed();
    let active_slice = proj.active_slice().cloned();
    let current_filename = state
        .session
        .file_diffs
        .get(state.current_file)
        .map(|f| f.filename.as_str());

    if proj.is_impact_code_diff_for_file(current_filename) {
        return render_diff_main_and_footer(frame, input, &base_geom, footer_viewed, overlay_cache);
    }

    render_visual_pane(
        frame,
        proj,
        &base_geom,
        state.focused_panel,
        suppress_graphics,
    );
    if base_geom.sidebar.is_some() {
        draw_sidebar_junctions(
            frame,
            base_geom.main,
            theme::get().ui.border_focused,
            state.focused_panel != FocusedPanel::DiffView,
            false,
        );
    }

    FrameHitMap {
        footer_hits: render_impact_footer(
            frame,
            base_geom.footer,
            input,
            footer_viewed,
            active_slice.as_ref(),
            proj.model.as_ref(),
        ),
        ..FrameHitMap::default()
    }
}

fn render_visual_pane(
    frame: &mut Frame,
    proj: &mut ProjectionSession,
    geom: &DiffPaneGeometry,
    focused_panel: FocusedPanel,
    suppress_graphics: bool,
) {
    let t = theme::get();
    let is_focused = focused_panel == FocusedPanel::DiffView;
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

    let block = Block::default()
        .title(Line::styled(" [2] Call Graph ", title_style))
        .borders(Borders::ALL)
        .border_style(border_style)
        .style(Style::default().bg(t.ui.bg));
    let inner = block.inner(geom.main);
    frame.render_widget(block, geom.main);

    if inner.is_empty() {
        return;
    }

    if proj.model.is_none() {
        render_visual_status_message(frame, inner, proj.indexing, proj.error.as_deref(), t);
        return;
    }

    let scene = proj.ensure_scene(inner.as_size()).cloned();
    let Some(scene) = scene else {
        render_visual_status_message(frame, inner, false, None, t);
        return;
    };
    if scene.cards.is_empty() {
        render_visual_status_message(frame, inner, false, None, t);
        return;
    }

    let focus_idx = proj.focused_card.min(scene.cards.len().saturating_sub(1));
    let model_generation = proj.model_generation();

    if !suppress_graphics && proj.graphics.canvas_mut().is_some() {
        let max_x = scene.size.width.saturating_sub(inner.width);
        let max_y = scene.size.height.saturating_sub(inner.height);
        proj.visual_max_scroll_y = max_y;
        if proj.visual_focus_dirty {
            proj.scroll_focused_card_into_view_graphics();
            proj.visual_focus_dirty = false;
        }
        proj.visual_scroll_x = proj.visual_scroll_x.min(max_x);
        proj.visual_scroll_y = proj.visual_scroll_y.min(max_y);
        let viewport = Position::new(proj.visual_scroll_x, proj.visual_scroll_y);
        if let Some(canvas) = proj.graphics.canvas_mut() {
            if canvas
                .draw_scene(frame, inner, &scene, viewport, focus_idx, model_generation)
                .is_ok()
            {
                return;
            }
        }
    }

    render_text_fallback(frame, inner, &scene, focus_idx, proj, t);
}

fn render_visual_status_message(
    frame: &mut Frame,
    inner: Rect,
    indexing: bool,
    error: Option<&str>,
    t: &Theme,
) {
    let mut lines = Vec::new();
    let top_pad = inner.height.saturating_sub(6) / 3;
    for _ in 0..top_pad {
        lines.push(Line::raw(""));
    }

    if indexing {
        lines.push(Line::from(Span::styled(
            "Indexing call graph…",
            Style::default().fg(t.ui.accent).bold(),
        )));
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "Press P to return to Code Diff while indexing finishes.",
            Style::default().fg(t.ui.text_muted),
        )));
    } else if let Some(err) = error {
        lines.push(Line::from(Span::styled(
            "Impact analysis unavailable",
            Style::default().fg(t.ui.deleted).bold(),
        )));
        lines.push(Line::raw(""));
        for err_line in err.lines() {
            lines.push(Line::from(Span::styled(
                err_line.to_owned(),
                Style::default().fg(t.ui.text_primary),
            )));
        }
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled("r", Style::default().fg(t.ui.accent).bold()),
            Span::styled(" retry  ·  ", Style::default().fg(t.ui.text_muted)),
            Span::styled("P", Style::default().fg(t.ui.accent).bold()),
            Span::styled(" switch to Code Diff", Style::default().fg(t.ui.text_muted)),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "No changed symbols detected in this diff.",
            Style::default().fg(t.ui.text_secondary),
        )));
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled("P", Style::default().fg(t.ui.accent).bold()),
            Span::styled(" switch to Code Diff", Style::default().fg(t.ui.text_muted)),
        ]));
    }

    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .style(Style::default().bg(t.ui.bg)),
        inner,
    );
}

/// Clean native text fallback for non-graphics terminals (tmux, Alacritty, SSH, `TestBackend`).
fn render_text_fallback(
    frame: &mut Frame,
    inner: Rect,
    scene: &ImpactScene,
    focus_idx: usize,
    proj: &mut ProjectionSession,
    t: &Theme,
) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut focused_span: Option<(u16, u16)> = None;

    lines.push(Line::from(Span::styled(
        "  CHANGED SYMBOLS",
        Style::default().fg(t.ui.accent).bold(),
    )));
    for (idx, card) in scene
        .cards
        .iter()
        .enumerate()
        .filter(|(_, c)| c.role == CardRole::Subject)
    {
        let start = lines.len() as u16;
        push_text_card_lines(&mut lines, card, idx == focus_idx, scene, t);
        if idx == focus_idx {
            focused_span = Some((start, lines.len() as u16));
        }
    }

    let has_neighbors = scene.cards.iter().any(|c| c.role == CardRole::Neighbor);
    if has_neighbors {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  1-HOP CALLERS & CALLEES",
            Style::default().fg(t.ui.text_muted).bold(),
        )));
        for (idx, card) in scene
            .cards
            .iter()
            .enumerate()
            .filter(|(_, c)| c.role == CardRole::Neighbor)
        {
            let start = lines.len() as u16;
            push_text_card_lines(&mut lines, card, idx == focus_idx, scene, t);
            if idx == focus_idx {
                focused_span = Some((start, lines.len() as u16));
            }
        }
    }

    if let Some(m) = proj.model.as_ref() {
        if m.after_erosion.cyclic_dependency_mass > 0.0
            || !m.after_erosion.duplicate_nodes.is_empty()
        {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(
                format!(
                    "  Graph health: {:.0}% in cycles · {} duplicate bodies · propagation {:.0}%",
                    m.after_erosion.cyclic_dependency_mass * 100.0,
                    m.after_erosion.duplicate_nodes.len(),
                    m.after_erosion.propagation_cost * 100.0,
                ),
                Style::default().fg(t.ui.text_muted),
            )));
        }
    }

    let max_scroll = (lines.len() as u16).saturating_sub(inner.height);
    proj.visual_max_scroll_y = max_scroll;
    if proj.visual_focus_dirty {
        if let Some((top, bottom)) = focused_span {
            if top < proj.visual_scroll_y {
                proj.visual_scroll_y = top;
            } else if bottom > proj.visual_scroll_y.saturating_add(inner.height) {
                proj.visual_scroll_y = bottom.saturating_sub(inner.height);
            }
        }
        proj.visual_focus_dirty = false;
    }
    proj.visual_scroll_y = proj.visual_scroll_y.min(max_scroll);

    frame.render_widget(
        Paragraph::new(lines)
            .scroll((proj.visual_scroll_y, 0))
            .style(Style::default().bg(t.ui.bg)),
        inner,
    );
}

fn push_text_card_lines(
    out: &mut Vec<Line<'static>>,
    card: &ImpactCard,
    active: bool,
    scene: &ImpactScene,
    t: &Theme,
) {
    let bg = if active { t.ui.selection_bg } else { t.ui.bg };
    let marker = if active { "▌ " } else { "  " };
    let mut header = vec![
        Span::styled(marker, Style::default().fg(t.ui.accent).bg(bg)),
        Span::styled(
            format!("{} ", card.kind.as_str()),
            Style::default().fg(t.ui.text_muted).bg(bg),
        ),
        Span::styled(
            card.label.clone(),
            Style::default().fg(t.ui.text_primary).bg(bg).bold(),
        ),
    ];
    if let Some(p) = card.priority {
        let color = if p >= 65 {
            t.ui.deleted
        } else if p >= 45 {
            t.ui.modified
        } else {
            t.ui.text_muted
        };
        header.push(Span::styled(
            format!("  P{p}"),
            Style::default().fg(color).bg(bg).bold(),
        ));
    }
    header.push(Span::styled(
        format!("  ×{} d{}", card.fan_in, card.depth),
        Style::default().fg(t.ui.text_muted).bg(bg),
    ));
    if card.added_lines > 0 || card.deleted_lines > 0 {
        header.push(Span::styled(
            format!("  +{}", card.added_lines),
            Style::default().fg(t.ui.added).bg(bg),
        ));
        header.push(Span::styled(
            format!(" -{}", card.deleted_lines),
            Style::default().fg(t.ui.deleted).bg(bg),
        ));
    }
    if !card.flags.is_empty() {
        header.push(Span::styled(
            format!("  [{}]", card.flags.join(" ")),
            Style::default().fg(t.ui.modified).bg(bg),
        ));
    }
    if let Some(ck) = card.change_kind {
        let (badge, color) = match ck {
            ChangeKind::Added => ("+added", t.ui.added),
            ChangeKind::Removed => ("-removed", t.ui.deleted),
            ChangeKind::Modified => ("~modified", t.ui.modified),
        };
        header.push(Span::styled(
            format!("  {badge}"),
            Style::default().fg(color).bg(bg),
        ));
    }
    out.push(Line::from(header));

    if !card.signature.is_empty() {
        out.push(Line::from(Span::styled(
            format!("    {} ({}:{})", card.signature, card.path, card.start_line),
            Style::default().fg(t.ui.text_secondary),
        )));
    }

    let outgoing: Vec<String> = scene
        .routes
        .iter()
        .filter(|r| r.from_id == card.symbol_id)
        .filter_map(|r| {
            scene
                .cards
                .iter()
                .find(|c| c.symbol_id == r.to_id)
                .map(|dst| format!("{} {}", r.kind.as_str(), dst.label))
        })
        .collect();
    if !outgoing.is_empty() {
        out.push(Line::from(Span::styled(
            format!("    → {}", outgoing.join(", ")),
            Style::default().fg(t.ui.text_muted),
        )));
    }
}

fn render_impact_footer(
    frame: &mut Frame,
    footer_area: Rect,
    input: &DiffRenderInput<'_>,
    viewed: bool,
    active_slice: Option<&TierFileSlice>,
    model: Option<&ImpactModel>,
) -> Vec<crate::ui::coordinates::FooterHit> {
    let state = input.state;
    let filename = active_slice.map_or("Impact", |s| s.path.as_str());
    let (added, removed) = match (active_slice, model) {
        (Some(slice), Some(model)) => slice.symbol_ids.iter().fold((0, 0), |(a, d), id| {
            model
                .symbols
                .get(id)
                .and_then(|s| s.change.as_ref())
                .map_or((a, d), |c| (a + c.added_lines, d + c.deleted_lines))
        }),
        _ => (0, 0),
    };
    render_footer(
        frame,
        footer_area,
        &FooterData {
            filename,
            repo_name: input.repo_name,
            commit_ref: input.commit_ref,
            watching: state.session.watching,
            viewed,
            line_stats_added: added,
            line_stats_removed: removed,
            focus: FooterFocus::Hunks {
                focused: None,
                total: active_slice.map_or(0, |s| s.symbol_ids.len()),
            },
            search_state: &state.session.search_state,
            selection: SelectionFooter::None,
            area_width: frame.area().width,
            review: input.review,
        },
    )
}
