use ratatui::{
    prelude::*,
    widgets::{Block, Borders, Paragraph},
};

use crate::diff::FileStatus;
use crate::ui::state::{is_child_path, AppState, FocusedPanel, SidebarItem};
use crate::ui::theme;

pub fn render_sidebar(frame: &mut Frame, area: Rect, state: &AppState) {
    let t = theme::get();
    let bg = t.ui.bg;
    let is_focused = state.focused_panel == FocusedPanel::Sidebar;
    let visible_height = area.height.saturating_sub(2) as usize;
    let muted_style = Style::default().fg(t.ui.text_muted);

    let lines: Vec<Line> = if state.unviewed_only && state.sidebar_visible.is_empty() {
        vec![
            Line::from(Span::styled("  All files viewed", muted_style)),
            Line::from(Span::styled("  u to show all", muted_style)),
        ]
    } else {
        state
            .sidebar_visible
            .iter()
            .enumerate()
            .skip(state.sidebar_scroll)
            .take(visible_height)
            .map(|(i, item_idx)| {
                let item = &state.sidebar_items[*item_idx];
                let (prefix, status_symbol, status_color, name, is_current_file, is_viewed) =
                    match item {
                        SidebarItem::Directory { name, path, depth } => {
                            let indent = "  ".repeat(*depth);
                            let mut has_children = false;
                            let mut all_children_viewed = true;
                            for child in &state.sidebar_items {
                                if let SidebarItem::File {
                                    path: file_path,
                                    file_index,
                                    ..
                                } = child
                                {
                                    if is_child_path(file_path, path) {
                                        has_children = true;
                                        if !state.viewed_files.contains(file_index) {
                                            all_children_viewed = false;
                                        }
                                    }
                                }
                            }
                            let marker = if has_children && all_children_viewed {
                                "✓ "
                            } else {
                                "  "
                            };
                            let status_symbol = if has_children {
                                if state.collapsed_dirs.contains(path) {
                                    "▶"
                                } else {
                                    "▼"
                                }
                            } else {
                                " "
                            };
                            (
                                format!("{indent}{marker}"),
                                status_symbol,
                                None,
                                name.as_str(),
                                false,
                                has_children && all_children_viewed,
                            )
                        }
                        SidebarItem::File {
                            name,
                            file_index,
                            depth,
                            status,
                            ..
                        } => {
                            let indent = "  ".repeat(*depth);
                            let viewed = state.viewed_files.contains(file_index);
                            let marker = if viewed { "✓ " } else { "  " };
                            let status_color = match status {
                                FileStatus::Modified => Some(t.ui.modified),
                                FileStatus::Added => Some(t.ui.added),
                                FileStatus::Deleted => Some(t.ui.deleted),
                            };
                            (
                                format!("{indent}{marker}"),
                                status.symbol(),
                                status_color,
                                name.as_str(),
                                *file_index == state.current_file,
                                viewed,
                            )
                        }
                    };

                let selected_bg = (i == state.sidebar_selected).then_some(if is_focused {
                    t.ui.selection_bg
                } else {
                    t.ui.selection_inactive_bg
                });
                let base_style = if let Some(sel_bg) = selected_bg {
                    let style = Style::default().fg(t.ui.text_primary).bg(sel_bg);
                    if is_focused {
                        style.bold()
                    } else {
                        style
                    }
                } else if is_current_file {
                    Style::default().fg(t.ui.accent)
                } else if is_viewed {
                    Style::default().fg(t.ui.added)
                } else {
                    Style::default().fg(t.ui.text_primary)
                };

                let status_style = match (status_color, selected_bg) {
                    (Some(color), Some(sel_bg)) => Style::default().fg(color).bg(sel_bg),
                    (Some(color), None) => Style::default().fg(color),
                    (None, _) => base_style,
                };

                let space_style =
                    selected_bg.map_or_else(Style::default, |sel_bg| Style::default().bg(sel_bg));
                let prefix_style = if is_viewed { base_style } else { space_style };

                let mut spans = vec![
                    Span::styled(prefix, prefix_style),
                    Span::styled(status_symbol, status_style),
                    Span::styled(" ", space_style),
                    Span::styled(name, base_style),
                ];
                if selected_bg.is_some() {
                    let row_content_w: usize = spans.iter().map(Span::width).sum();
                    let target_w =
                        area.width.saturating_sub(1) as usize + state.sidebar_h_scroll as usize;
                    let pad = target_w.saturating_sub(row_content_w);
                    if pad > 0 {
                        spans.push(Span::styled(" ".repeat(pad), space_style));
                    }
                }
                Line::from(spans)
            })
            .collect()
    };

    let title_style = if is_focused {
        Style::default().fg(t.ui.accent)
    } else {
        Style::default().fg(t.ui.text_muted)
    };
    let border_style = Style::default().fg(if is_focused {
        t.ui.border_focused
    } else {
        t.ui.border
    });

    let mut title_spans = vec![Span::styled(" [1] Files ", title_style)];
    if state.unviewed_only {
        title_spans.push(Span::styled(
            format!(
                "· {}/{} unviewed ",
                state.unviewed_file_count(),
                state.file_diffs.len()
            ),
            Style::default().fg(t.ui.accent),
        ));
    } else {
        title_spans.push(Span::styled(
            format!("· {} ", state.file_diffs.len()),
            muted_style,
        ));
    }
    if state.stats_ready {
        title_spans.push(Span::styled(
            format!("+{}", state.total_added),
            Style::default().fg(t.ui.added),
        ));
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            format!("-{}", state.total_removed),
            Style::default().fg(t.ui.deleted),
        ));
        title_spans.push(Span::raw(" "));
    }
    let title = Line::from(title_spans);

    let para = Paragraph::new(lines)
        .style(Style::default().bg(bg))
        .scroll((0, state.sidebar_h_scroll))
        .block(
            Block::default()
                .title(title)
                .borders(Borders::TOP | Borders::LEFT | Borders::BOTTOM)
                .border_style(border_style)
                .style(Style::default().bg(bg)),
        );

    frame.render_widget(para, area);
}
