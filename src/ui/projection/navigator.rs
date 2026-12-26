use std::collections::{HashMap, HashSet};

use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::projection::{ImpactModel, ImpactTier, TierFileSlice};
use crate::review::Thread;
use crate::ui::state::FocusedPanel;
use crate::ui::theme;

pub(crate) type SliceKey = (ImpactTier, String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImpactSidebarRow {
    Tier {
        tier: ImpactTier,
        slice_count: usize,
        all_viewed: bool,
        collapsed: bool,
    },
    Slice {
        tier: ImpactTier,
        path: String,
        display_name: String,
        symbol_count: usize,
        viewed: bool,
        has_open_thread: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImpactPickerEntry {
    pub(crate) tier: ImpactTier,
    pub(crate) path: String,
    pub(crate) label: String,
    pub(crate) search_text: String,
    pub(crate) viewed: bool,
}

#[derive(Default)]
pub(crate) struct ImpactNavigator {
    pub(crate) rows: Vec<ImpactSidebarRow>,
    pub(crate) selected: usize,
    pub(crate) scroll: usize,
    pub(crate) h_scroll: u16,
    pub(crate) active_slice: Option<SliceKey>,
    pub(crate) collapsed_tiers: HashSet<ImpactTier>,
    pub(crate) viewed_slices: HashSet<SliceKey>,
    pub(crate) unviewed_only: bool,
}

impl ImpactNavigator {
    pub(crate) fn rebuild(&mut self, model: &ImpactModel, threads: &[Thread]) {
        let open_thread_files: HashSet<&str> = threads
            .iter()
            .filter(|t| !t.resolved)
            .map(|t| t.filename.as_str())
            .collect();

        let all_slices: Vec<&TierFileSlice> = model
            .tiers
            .iter()
            .flat_map(|group| group.files.iter())
            .collect();
        let display_names = disambiguate_paths(&all_slices);

        // Preserve active slice across refreshes if it still exists; otherwise pick the top slice.
        if let Some((tier, ref path)) = self.active_slice {
            if model.slice(tier, path).is_none() {
                self.active_slice = all_slices.first().map(|s| (s.tier, s.path.clone()));
            }
        } else {
            self.active_slice = all_slices.first().map(|s| (s.tier, s.path.clone()));
        }

        self.rows.clear();
        for group in &model.tiers {
            let visible_files: Vec<&TierFileSlice> = group
                .files
                .iter()
                .filter(|slice| {
                    !self.unviewed_only
                        || !self
                            .viewed_slices
                            .contains(&(slice.tier, slice.path.clone()))
                })
                .collect();
            if visible_files.is_empty() {
                continue;
            }
            let all_viewed = group
                .files
                .iter()
                .all(|s| self.viewed_slices.contains(&(s.tier, s.path.clone())));
            let collapsed = self.collapsed_tiers.contains(&group.tier);
            self.rows.push(ImpactSidebarRow::Tier {
                tier: group.tier,
                slice_count: visible_files.len(),
                all_viewed,
                collapsed,
            });
            if !collapsed {
                for slice in visible_files {
                    let key = (slice.tier, slice.path.clone());
                    let display_name = display_names
                        .get(&slice.path)
                        .cloned()
                        .unwrap_or_else(|| basename(&slice.path).to_owned());
                    self.rows.push(ImpactSidebarRow::Slice {
                        tier: slice.tier,
                        path: slice.path.clone(),
                        display_name,
                        symbol_count: slice.symbol_ids.len(),
                        viewed: self.viewed_slices.contains(&key),
                        has_open_thread: open_thread_files.contains(slice.path.as_str()),
                    });
                }
            }
        }

        self.clamp_cursor_and_sync();
    }

    fn clamp_cursor_and_sync(&mut self) {
        if self.rows.is_empty() {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        if let Some(active_idx) = self.active_row_index() {
            if self.selected >= self.rows.len() {
                self.selected = active_idx;
            }
        } else {
            self.selected = self.selected.min(self.rows.len() - 1);
        }
    }

    pub(crate) fn active_row_index(&self) -> Option<usize> {
        let (tier, path) = self.active_slice.as_ref()?;
        self.rows.iter().position(|row| {
            matches!(
                row,
                ImpactSidebarRow::Slice {
                    tier: row_tier,
                    path: row_path,
                    ..
                } if row_tier == tier && row_path == path
            )
        })
    }

    pub(crate) fn sync_cursor_to_active(&mut self, visible_height: usize) {
        if let Some(idx) = self.active_row_index() {
            self.selected = idx;
            self.ensure_visible(visible_height);
        }
    }

    pub(crate) fn ensure_visible(&mut self, visible_height: usize) {
        if visible_height == 0 || self.rows.is_empty() {
            self.scroll = 0;
            return;
        }
        let max_scroll = self.rows.len().saturating_sub(visible_height);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
        if self.selected >= self.scroll + visible_height {
            self.scroll = self.selected.saturating_sub(visible_height) + 1;
        } else if self.selected < self.scroll {
            self.scroll = self.selected;
        }
    }

    pub(crate) fn step_cursor(&mut self, down: bool, visible_height: usize) {
        if down {
            if self.selected + 1 < self.rows.len() {
                self.selected += 1;
            }
        } else {
            self.selected = self.selected.saturating_sub(1);
        }
        self.ensure_visible(visible_height);
    }

    pub(crate) fn jump_edge(&mut self, top: bool, visible_height: usize) {
        self.selected = if top {
            0
        } else {
            self.rows.len().saturating_sub(1)
        };
        self.ensure_visible(visible_height);
    }

    pub(crate) fn scroll_y(&mut self, delta: i32) {
        let max_scroll = self.rows.len().saturating_sub(1);
        if delta > 0 {
            self.scroll = (self.scroll + delta as usize).min(max_scroll);
        } else {
            self.scroll = self.scroll.saturating_sub((-delta) as usize);
        }
    }

    pub(crate) fn scroll_x(&mut self, delta: i32, sidebar_inner_width: usize) {
        if delta > 0 {
            self.h_scroll = self.h_scroll.saturating_add(delta as u16);
            self.clamp_h_scroll(sidebar_inner_width);
        } else {
            self.h_scroll = self.h_scroll.saturating_sub((-delta) as u16);
        }
    }

    pub(crate) fn clamp_h_scroll(&mut self, sidebar_inner_width: usize) {
        let max_label = self
            .rows
            .iter()
            .map(|row| match row {
                ImpactSidebarRow::Tier { tier, .. } => 10 + tier.title().chars().count(),
                ImpactSidebarRow::Slice { display_name, .. } => 12 + display_name.chars().count(),
            })
            .max()
            .unwrap_or(0);
        let max = max_label
            .saturating_sub(sidebar_inner_width)
            .min(u16::MAX as usize) as u16;
        if self.h_scroll > max {
            self.h_scroll = max;
        }
    }

    pub(crate) fn focus_on_slice_if_needed(&mut self) {
        let on_slice = matches!(
            self.rows.get(self.selected),
            Some(ImpactSidebarRow::Slice { .. })
        );
        if !on_slice {
            if let Some(idx) = self.active_row_index().or_else(|| {
                self.rows
                    .iter()
                    .position(|r| matches!(r, ImpactSidebarRow::Slice { .. }))
            }) {
                self.selected = idx;
            }
        }
    }

    /// Activates the row at `row_idx`. Returns `Some(SliceKey)` when a slice was selected,
    /// or `None` when a tier folder was toggled.
    pub(crate) fn activate_row(
        &mut self,
        row_idx: usize,
        model: &ImpactModel,
        threads: &[Thread],
        visible_height: usize,
    ) -> Option<SliceKey> {
        let row = self.rows.get(row_idx)?.clone();
        self.selected = row_idx;
        match row {
            ImpactSidebarRow::Tier { tier, .. } => {
                if !self.collapsed_tiers.remove(&tier) {
                    self.collapsed_tiers.insert(tier);
                }
                self.rebuild(model, threads);
                self.selected = self
                    .rows
                    .iter()
                    .position(|r| matches!(r, ImpactSidebarRow::Tier { tier: t, .. } if *t == tier))
                    .unwrap_or(0);
                self.ensure_visible(visible_height);
                None
            }
            ImpactSidebarRow::Slice { tier, path, .. } => {
                let key = (tier, path);
                self.active_slice = Some(key.clone());
                self.ensure_visible(visible_height);
                Some(key)
            }
        }
    }

    pub(crate) fn select_slice(
        &mut self,
        key: SliceKey,
        model: &ImpactModel,
        threads: &[Thread],
        visible_height: usize,
    ) {
        self.collapsed_tiers.remove(&key.0);
        self.active_slice = Some(key);
        self.rebuild(model, threads);
        self.sync_cursor_to_active(visible_height);
    }

    pub(crate) fn select_adjacent_slice(
        &mut self,
        forward: bool,
        visible_height: usize,
    ) -> Option<SliceKey> {
        let slice_indices: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| matches!(row, ImpactSidebarRow::Slice { .. }).then_some(idx))
            .collect();
        if slice_indices.is_empty() {
            return None;
        }
        let anchor = self.active_row_index().unwrap_or(self.selected);
        let next_idx = if forward {
            slice_indices.iter().copied().find(|&idx| idx > anchor)
        } else {
            slice_indices
                .iter()
                .copied()
                .rev()
                .find(|&idx| idx < anchor)
        }?;
        self.selected = next_idx;
        self.ensure_visible(visible_height);
        if let Some(ImpactSidebarRow::Slice { tier, path, .. }) = self.rows.get(next_idx) {
            let key = (*tier, path.clone());
            self.active_slice = Some(key.clone());
            return Some(key);
        }
        None
    }

    /// Toggles viewed state for the selected sidebar row (or active slice when focused in `[2]`).
    /// When marking the active slice viewed from `[2]`, advances to the next unviewed slice.
    pub(crate) fn toggle_viewed(
        &mut self,
        focused_panel: FocusedPanel,
        model: &ImpactModel,
        threads: &[Thread],
        visible_height: usize,
    ) -> Option<SliceKey> {
        if focused_panel == FocusedPanel::Sidebar {
            let row = self.rows.get(self.selected)?.clone();
            match row {
                ImpactSidebarRow::Tier { tier, .. } => self.toggle_tier_viewed(tier, model),
                ImpactSidebarRow::Slice { tier, path, .. } => {
                    let key = (tier, path);
                    if !self.viewed_slices.remove(&key) {
                        self.viewed_slices.insert(key);
                    }
                }
            }
            let prev_selected = self.selected;
            self.rebuild(model, threads);
            if !self.rows.is_empty() {
                self.selected = prev_selected.min(self.rows.len() - 1);
                self.ensure_visible(visible_height);
            }
            return None;
        }

        let current = self.active_slice.clone()?;
        let now_viewed = !self.viewed_slices.contains(&current);
        let next_unviewed = if now_viewed {
            self.next_unviewed_slice(&current, model)
        } else {
            None
        };
        if now_viewed {
            self.viewed_slices.insert(current);
        } else {
            self.viewed_slices.remove(&current);
        }
        if let Some(next_key) = next_unviewed.clone() {
            self.collapsed_tiers.remove(&next_key.0);
            self.active_slice = Some(next_key);
        }
        self.rebuild(model, threads);
        self.sync_cursor_to_active(visible_height);
        next_unviewed
    }

    fn toggle_tier_viewed(&mut self, tier: ImpactTier, model: &ImpactModel) {
        let slices: Vec<SliceKey> = model
            .tiers
            .iter()
            .find(|g| g.tier == tier)
            .map(|g| g.files.iter().map(|s| (s.tier, s.path.clone())).collect())
            .unwrap_or_default();
        let all_viewed = slices.iter().all(|k| self.viewed_slices.contains(k));
        for key in slices {
            if all_viewed {
                self.viewed_slices.remove(&key);
            } else {
                self.viewed_slices.insert(key);
            }
        }
    }

    fn next_unviewed_slice(&self, current: &SliceKey, model: &ImpactModel) -> Option<SliceKey> {
        let ordered: Vec<SliceKey> = model
            .tiers
            .iter()
            .flat_map(|g| g.files.iter().map(|s| (s.tier, s.path.clone())))
            .collect();
        let cur_idx = ordered.iter().position(|k| k == current)?;
        ((cur_idx + 1)..ordered.len())
            .chain(0..cur_idx)
            .find_map(|idx| {
                let key = &ordered[idx];
                (!self.viewed_slices.contains(key)).then(|| key.clone())
            })
    }

    pub(crate) fn is_active_viewed(&self) -> bool {
        self.active_slice
            .as_ref()
            .is_some_and(|key| self.viewed_slices.contains(key))
    }

    pub(crate) fn total_slice_count(model: &ImpactModel) -> usize {
        model.tiers.iter().map(|g| g.files.len()).sum()
    }

    pub(crate) fn unviewed_slice_count(&self, model: &ImpactModel) -> usize {
        model
            .tiers
            .iter()
            .flat_map(|g| g.files.iter())
            .filter(|s| !self.viewed_slices.contains(&(s.tier, s.path.clone())))
            .count()
    }

    pub(crate) fn picker_entries(&self, model: &ImpactModel) -> Vec<ImpactPickerEntry> {
        let mut out = Vec::new();
        for group in &model.tiers {
            for slice in &group.files {
                let sym_names: Vec<&str> = slice
                    .symbol_ids
                    .iter()
                    .filter_map(|id| model.symbols.get(id).map(|s| s.label.as_str()))
                    .collect();
                let preview = if sym_names.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", sym_names.join(", "))
                };
                let label = format!("{} › {}{}", group.tier.title(), slice.path, preview);
                let search_text = format!(
                    "{} {} {}",
                    group.tier.title(),
                    slice.path,
                    sym_names.join(" ")
                );
                out.push(ImpactPickerEntry {
                    tier: slice.tier,
                    path: slice.path.clone(),
                    label,
                    search_text,
                    viewed: self
                        .viewed_slices
                        .contains(&(slice.tier, slice.path.clone())),
                });
            }
        }
        out
    }

    pub(crate) fn render_sidebar(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused_panel: FocusedPanel,
        model: Option<&ImpactModel>,
        indexing: bool,
    ) {
        let t = theme::get();
        let bg = t.ui.bg;
        let is_focused = focused_panel == FocusedPanel::Sidebar;
        let visible_height = area.height.saturating_sub(2) as usize;
        let muted_style = Style::default().fg(t.ui.text_muted);

        let lines = self.sidebar_lines(area.width, visible_height, is_focused, model, indexing, t);

        let title_style = if is_focused {
            Style::default().fg(t.ui.accent)
        } else {
            muted_style
        };
        let border_style = Style::default().fg(if is_focused {
            t.ui.border_focused
        } else {
            t.ui.border
        });

        let mut title_spans = vec![Span::styled(" [1] Impact ", title_style)];
        if let Some(model) = model {
            let total = Self::total_slice_count(model);
            if self.unviewed_only {
                let remaining = self.unviewed_slice_count(model);
                title_spans.push(Span::styled(
                    format!("· {remaining}/{total} "),
                    Style::default().fg(t.ui.accent),
                ));
            } else {
                title_spans.push(Span::styled(format!("· {total} "), muted_style));
            }
        }
        if indexing {
            title_spans.push(Span::styled(
                "· indexing… ",
                Style::default().fg(t.ui.accent),
            ));
        }

        let para = Paragraph::new(lines)
            .style(Style::default().bg(bg))
            .scroll((0, self.h_scroll))
            .block(
                Block::default()
                    .title(Line::from(title_spans))
                    .borders(Borders::TOP | Borders::LEFT | Borders::BOTTOM)
                    .border_style(border_style)
                    .style(Style::default().bg(bg)),
            );
        frame.render_widget(para, area);
    }

    fn sidebar_lines(
        &self,
        area_width: u16,
        visible_height: usize,
        is_focused: bool,
        model: Option<&ImpactModel>,
        indexing: bool,
        t: &theme::Theme,
    ) -> Vec<Line<'static>> {
        let muted_style = Style::default().fg(t.ui.text_muted);
        if model.is_none() {
            return if indexing {
                vec![Line::from(Span::styled("  Indexing…", muted_style))]
            } else {
                vec![Line::from(Span::styled("  No impact data", muted_style))]
            };
        }
        if self.rows.is_empty() {
            return if self.unviewed_only {
                vec![
                    Line::from(Span::styled("  All slices viewed", muted_style)),
                    Line::from(Span::styled("  u to show all", muted_style)),
                ]
            } else {
                vec![Line::from(Span::styled(
                    "  No changed symbols",
                    muted_style,
                ))]
            };
        }

        self.rows
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(visible_height)
            .map(|(i, row)| self.render_row(row, i == self.selected, is_focused, area_width, t))
            .collect()
    }

    fn render_row(
        &self,
        row: &ImpactSidebarRow,
        is_selected: bool,
        is_focused: bool,
        area_width: u16,
        t: &theme::Theme,
    ) -> Line<'static> {
        let selected_bg = is_selected.then_some(if is_focused {
            t.ui.selection_bg
        } else {
            t.ui.selection_inactive_bg
        });
        let space_style =
            selected_bg.map_or_else(Style::default, |sel_bg| Style::default().bg(sel_bg));

        let mut spans = match row {
            ImpactSidebarRow::Tier {
                tier,
                slice_count,
                all_viewed,
                collapsed,
            } => render_tier_row_spans(
                *tier,
                *slice_count,
                *all_viewed,
                *collapsed,
                is_selected,
                selected_bg,
                t,
            ),
            ImpactSidebarRow::Slice {
                tier,
                path,
                display_name,
                symbol_count,
                viewed,
                has_open_thread,
            } => {
                let is_active = self
                    .active_slice
                    .as_ref()
                    .is_some_and(|(t_active, p_active)| t_active == tier && p_active == path);
                render_slice_row_spans(
                    &SliceRowView {
                        display_name,
                        symbol_count: *symbol_count,
                        viewed: *viewed,
                        has_open_thread: *has_open_thread,
                        is_active,
                        is_selected,
                        is_focused,
                        selected_bg,
                    },
                    t,
                )
            }
        };

        if selected_bg.is_some() {
            let content_w: usize = spans.iter().map(Span::width).sum();
            let target_w = area_width.saturating_sub(1) as usize + self.h_scroll as usize;
            let pad = target_w.saturating_sub(content_w);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), space_style));
            }
        }
        Line::from(spans)
    }
}

fn render_tier_row_spans(
    tier: ImpactTier,
    slice_count: usize,
    all_viewed: bool,
    collapsed: bool,
    is_selected: bool,
    selected_bg: Option<Color>,
    t: &theme::Theme,
) -> Vec<Span<'static>> {
    let space_style = selected_bg.map_or_else(Style::default, |sel_bg| Style::default().bg(sel_bg));
    let with_bg = |s: Style| selected_bg.map_or(s, |bg| s.bg(bg));
    let marker = if all_viewed { "✓ " } else { "  " };
    let chevron = if collapsed { "▶" } else { "▼" };
    let tier_color = tier_accent(tier, t);
    let name_style = if is_selected {
        with_bg(Style::default().fg(t.ui.text_primary).bold())
    } else if all_viewed {
        Style::default().fg(t.ui.added)
    } else {
        Style::default().fg(tier_color).bold()
    };
    vec![
        Span::styled(
            marker,
            if all_viewed {
                with_bg(Style::default().fg(t.ui.added))
            } else {
                space_style
            },
        ),
        Span::styled(chevron, with_bg(Style::default().fg(tier_color))),
        Span::styled(" ", space_style),
        Span::styled(tier.title(), name_style),
        Span::styled(
            format!(" ({slice_count})"),
            with_bg(Style::default().fg(t.ui.text_muted)),
        ),
    ]
}

struct SliceRowView<'a> {
    display_name: &'a str,
    symbol_count: usize,
    viewed: bool,
    has_open_thread: bool,
    is_active: bool,
    is_selected: bool,
    is_focused: bool,
    selected_bg: Option<Color>,
}

fn render_slice_row_spans(view: &SliceRowView<'_>, t: &theme::Theme) -> Vec<Span<'static>> {
    let space_style = view
        .selected_bg
        .map_or_else(Style::default, |sel_bg| Style::default().bg(sel_bg));
    let with_bg = |s: Style| view.selected_bg.map_or(s, |bg| s.bg(bg));
    let marker = if view.viewed { "  ✓ " } else { "    " };
    let base_style = if view.is_selected {
        let s = with_bg(Style::default().fg(t.ui.text_primary));
        if view.is_focused {
            s.bold()
        } else {
            s
        }
    } else if view.is_active {
        Style::default().fg(t.ui.accent)
    } else if view.viewed {
        Style::default().fg(t.ui.added)
    } else {
        Style::default().fg(t.ui.text_primary)
    };
    let mut row_spans = vec![
        Span::styled(
            marker,
            if view.viewed {
                with_bg(Style::default().fg(t.ui.added))
            } else {
                space_style
            },
        ),
        Span::styled(view.display_name.to_owned(), base_style),
        Span::styled(
            format!(" ({})", view.symbol_count),
            with_bg(Style::default().fg(t.ui.text_muted)),
        ),
    ];
    if view.has_open_thread {
        row_spans.push(Span::styled(
            " ●",
            with_bg(Style::default().fg(t.ui.accent)),
        ));
    }
    row_spans
}

pub(crate) fn tier_accent(tier: ImpactTier, t: &theme::Theme) -> Color {
    match tier {
        ImpactTier::HighBlastRadius => t.ui.deleted,
        ImpactTier::Entrypoint => t.ui.accent,
        ImpactTier::Core => t.ui.modified,
        ImpactTier::DeepHelper => t.ui.text_secondary,
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Keeps unique basenames concise (`schema.rs`) while disambiguating collisions with the shortest
/// unique trailing path suffix (`payments/mod.rs` vs `orders/mod.rs`).
fn disambiguate_paths(slices: &[&TierFileSlice]) -> HashMap<String, String> {
    let mut unique_paths: Vec<&str> = slices.iter().map(|s| s.path.as_str()).collect();
    unique_paths.sort_unstable();
    unique_paths.dedup();

    let mut by_base: HashMap<&str, Vec<&str>> = HashMap::new();
    for path in &unique_paths {
        by_base.entry(basename(path)).or_default().push(path);
    }

    let mut result = HashMap::with_capacity(unique_paths.len());
    for (base, group) in by_base {
        if group.len() == 1 {
            result.insert(group[0].to_owned(), base.to_owned());
            continue;
        }
        for &path in &group {
            let segments: Vec<&str> = path.split('/').collect();
            let mut chosen = path.to_owned();
            for depth in 2..=segments.len() {
                let candidate = segments[segments.len() - depth..].join("/");
                let collides = group.iter().any(|&other| {
                    other != path
                        && (other == candidate || other.ends_with(&format!("/{candidate}")))
                });
                if !collides {
                    chosen = candidate;
                    break;
                }
            }
            result.insert(path.to_owned(), chosen);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disambiguate_paths_separates_nested_matching_suffixes() {
        let s1 = TierFileSlice {
            tier: ImpactTier::Core,
            path: "a/mod.rs".to_owned(),
            max_priority: 20,
            symbol_ids: Vec::new(),
            hunk_spans: Vec::new(),
        };
        let s2 = TierFileSlice {
            tier: ImpactTier::Core,
            path: "x/a/mod.rs".to_owned(),
            max_priority: 10,
            symbol_ids: Vec::new(),
            hunk_spans: Vec::new(),
        };
        let names = disambiguate_paths(&[&s1, &s2]);
        assert_eq!(names["a/mod.rs"], "a/mod.rs");
        assert_eq!(names["x/a/mod.rs"], "x/a/mod.rs");
    }
}
