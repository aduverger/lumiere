use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::projection::{ChangeKind, ImpactModel, TierFileSlice};
use crate::ui::coordinates::FrameHitMap;
use crate::ui::state::FocusedPanel;
use crate::ui::theme::{self, Theme};
use crate::ui::views::diff::render_diff_main_and_footer;
use crate::ui::views::footer::{render_footer, FooterData, FooterFocus, SelectionFooter};
use crate::ui::views::header::render_stacked_header;
use crate::ui::views::{DiffPaneGeometry, DiffRenderInput, OverlayCache};

use super::navigator::tier_accent;
use super::scene::{CardRole, ImpactCard, ImpactScene};
use super::{ActiveView, ImpactPaneMode, ProjectionSession};

/// Draws the compact `P <View> (i/N)` pill (and optional `indexing…` badge) on the bottom
/// border of `[2]` whenever projections are enabled.
pub(crate) fn render_projection_pill(
    frame: &mut Frame,
    main_area: Rect,
    active_view: ActiveView,
    indexing: bool,
) {
    if main_area.height == 0 || main_area.width < 16 {
        return;
    }
    let t = theme::get();
    let y = main_area.bottom().saturating_sub(1);
    let label = match active_view {
        ActiveView::CodeDiff => " P Code Diff (1/2) ",
        ActiveView::Impact => " P Impact (2/2) ",
    };
    let status = if indexing { " indexing… " } else { "" };
    let total_w = (label.chars().count() + status.chars().count()) as u16;
    if total_w + 2 >= main_area.width {
        return;
    }
    let start_x = main_area.right().saturating_sub(total_w + 2);
    let pill_rect = Rect::new(start_x, y, total_w, 1);

    let mut spans = Vec::with_capacity(2);
    if !status.is_empty() {
        spans.push(Span::styled(
            status,
            Style::default().fg(t.ui.modified).bg(t.ui.surface_raised),
        ));
    }
    spans.push(Span::styled(
        label,
        Style::default()
            .fg(t.ui.accent)
            .bg(t.ui.surface_raised)
            .bold(),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), pill_rect);
}

/// Renders the complete Impact view (either Pixel/Text Call Graph or Tier-Filtered Code Diff).
pub(crate) fn render_impact_frame(
    frame: &mut Frame,
    proj: &mut ProjectionSession,
    input: &DiffRenderInput<'_>,
    overlay_cache: &mut OverlayCache,
) -> FrameHitMap {
    let state = input.state;
    let base_geom = DiffPaneGeometry::for_state(state, frame.area());

    if let Some(header_area) = base_geom.header {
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

    match proj.pane_mode {
        ImpactPaneMode::CodeDiff if active_slice.is_some() => {
            let scope_bar = Rect::new(
                base_geom.main.x,
                base_geom.main.y,
                base_geom.main.width,
                1.min(base_geom.main.height),
            );
            let inset_geom = base_geom.with_main_top_inset(1);
            if let Some(ref slice) = active_slice {
                render_scope_bar(
                    frame,
                    scope_bar,
                    slice,
                    ImpactPaneMode::CodeDiff,
                    state.session.diff_settings.hunks_only,
                    None,
                );
            }
            let hit_map = render_diff_main_and_footer(
                frame,
                input,
                &inset_geom,
                footer_viewed,
                overlay_cache,
            );
            render_projection_pill(frame, inset_geom.main, ActiveView::Impact, proj.indexing);
            hit_map
        }
        _ => {
            let scope_bar = Rect::new(
                base_geom.main.x,
                base_geom.main.y,
                base_geom.main.width,
                1.min(base_geom.main.height),
            );
            let visual_geom = base_geom.with_main_top_inset(1);
            let counts = proj
                .ensure_scene(visual_geom.main.as_size())
                .map(|scene| (scene.subject_count, scene.neighbor_count));
            if let Some(ref slice) = active_slice {
                render_scope_bar(
                    frame,
                    scope_bar,
                    slice,
                    ImpactPaneMode::Visual,
                    true,
                    counts,
                );
            } else {
                render_empty_scope_bar(frame, scope_bar, proj.indexing, proj.error.is_some());
            }

            render_visual_pane(frame, proj, &visual_geom, state.focused_panel);
            if let Some(sidebar_area) = visual_geom.sidebar {
                draw_visual_sidebar_junctions(
                    frame,
                    visual_geom.main,
                    sidebar_area,
                    state.focused_panel == FocusedPanel::DiffView,
                );
            }
            render_projection_pill(frame, visual_geom.main, ActiveView::Impact, proj.indexing);

            FrameHitMap {
                footer_hits: render_impact_footer(
                    frame,
                    visual_geom.footer,
                    input,
                    footer_viewed,
                    active_slice.as_ref(),
                    proj.model.as_ref(),
                ),
                ..FrameHitMap::default()
            }
        }
    }
}

fn render_scope_bar(
    frame: &mut Frame,
    area: Rect,
    slice: &TierFileSlice,
    mode: ImpactPaneMode,
    hunks_only: bool,
    counts: Option<(usize, usize)>,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let t = theme::get();
    let bg = t.ui.surface_raised;
    let tier_color = tier_accent(slice.tier, t);
    let file_short = slice.path.rsplit('/').next().unwrap_or(&slice.path);

    let mut left = vec![
        Span::styled(" ", Style::default().bg(bg)),
        Span::styled(
            slice.tier.title(),
            Style::default().fg(tier_color).bg(bg).bold(),
        ),
        Span::styled(" › ", Style::default().fg(t.ui.text_muted).bg(bg)),
        Span::styled(
            file_short,
            Style::default().fg(t.ui.text_primary).bg(bg).bold(),
        ),
    ];
    match mode {
        ImpactPaneMode::CodeDiff => {
            if file_short != slice.path {
                left.push(Span::styled(
                    format!("   {}", slice.path),
                    Style::default().fg(t.ui.text_muted).bg(bg),
                ));
            }
        }
        ImpactPaneMode::Visual => {
            if let Some((subjects, neighbors)) = counts {
                let sym_noun = if subjects == 1 { "symbol" } else { "symbols" };
                let nb_noun = if neighbors == 1 {
                    "neighbor"
                } else {
                    "neighbors"
                };
                left.push(Span::styled(
                    format!("   {subjects} {sym_noun} · {neighbors} {nb_noun}"),
                    Style::default().fg(t.ui.text_muted).bg(bg),
                ));
            }
        }
    }

    let right = match mode {
        ImpactPaneMode::CodeDiff => {
            let scope_toggle = if hunks_only {
                "z full file"
            } else {
                "z tier hunks"
            };
            vec![
                Span::styled(
                    scope_toggle,
                    Style::default().fg(t.ui.text_secondary).bg(bg),
                ),
                Span::styled("  ·  ", Style::default().fg(t.ui.text_muted).bg(bg)),
                Span::styled("D", Style::default().fg(t.ui.accent).bg(bg).bold()),
                Span::styled(
                    " visual › ",
                    Style::default().fg(t.ui.text_secondary).bg(bg),
                ),
            ]
        }
        ImpactPaneMode::Visual => vec![
            Span::styled("[/]", Style::default().fg(t.ui.text_secondary).bg(bg)),
            Span::styled(" focus  ·  ", Style::default().fg(t.ui.text_muted).bg(bg)),
            Span::styled("D", Style::default().fg(t.ui.accent).bg(bg).bold()),
            Span::styled(
                " code diff › ",
                Style::default().fg(t.ui.text_secondary).bg(bg),
            ),
        ],
    };

    let left_w: usize = left.iter().map(Span::width).sum();
    let right_w: usize = right.iter().map(Span::width).sum();
    let pad = (area.width as usize).saturating_sub(left_w + right_w);
    let mut spans = left;
    if pad > 0 {
        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
    }
    spans.extend(right);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(bg)),
        area,
    );
}

fn render_empty_scope_bar(frame: &mut Frame, area: Rect, indexing: bool, has_error: bool) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let t = theme::get();
    let bg = t.ui.surface_raised;
    let status = if indexing {
        " Impact · Indexing call graph… "
    } else if has_error {
        " Impact · Indexer unavailable "
    } else {
        " Impact · No changed symbols "
    };
    let pad = (area.width as usize).saturating_sub(status.chars().count());
    let spans = vec![
        Span::styled(status, Style::default().fg(t.ui.text_secondary).bg(bg)),
        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
    ];
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_visual_pane(
    frame: &mut Frame,
    proj: &mut ProjectionSession,
    geom: &DiffPaneGeometry,
    focused_panel: FocusedPanel,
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
    let viewport = Position::new(proj.visual_scroll_x, proj.visual_scroll_y);

    if let Some(canvas) = proj.graphics.canvas_mut() {
        if canvas
            .draw_scene(frame, inner, &scene, viewport, focus_idx)
            .is_ok()
        {
            return;
        }
    }

    render_text_fallback(
        frame,
        inner,
        &scene,
        focus_idx,
        proj.visual_scroll_y,
        proj.model.as_ref(),
        t,
    );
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
    scroll_y: u16,
    model: Option<&ImpactModel>,
    t: &Theme,
) {
    let mut lines: Vec<Line<'static>> = Vec::new();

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
        push_text_card_lines(&mut lines, card, idx == focus_idx, scene, t);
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
            push_text_card_lines(&mut lines, card, idx == focus_idx, scene, t);
        }
    }

    if let Some(m) = model {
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

    frame.render_widget(
        Paragraph::new(lines)
            .scroll((scroll_y, 0))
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

fn draw_visual_sidebar_junctions(
    frame: &mut Frame,
    main_area: Rect,
    sidebar_area: Rect,
    main_focused: bool,
) {
    let t = theme::get();
    let border_color = t.ui.border_focused;
    let junction_x = main_area.x;
    let top_y = main_area.y;
    let bottom_y = main_area.bottom().saturating_sub(1);
    let buf = frame.buffer_mut();
    if let Some(cell) = buf.cell_mut(Position::new(junction_x, top_y)) {
        cell.set_char(if main_area.y > sidebar_area.y {
            '├'
        } else {
            '┬'
        });
        cell.set_fg(border_color);
    }
    if !main_focused {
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
