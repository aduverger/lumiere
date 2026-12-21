use std::borrow::Cow;
use std::collections::HashSet;

use ratatui::{prelude::*, widgets::Paragraph};

use crate::diff::PrInfo;
use crate::search::SearchState;
use crate::ui::coordinates::FooterHit;
use crate::ui::keybindings::Action;
use crate::ui::text::truncate_with_ellipsis;
use crate::ui::theme;

type TaggedSpan<'a> = (Span<'a>, Option<Action>);

pub struct ReviewStatus<'a> {
    pub agent: &'a str,
    pub queued_comments: usize,
    pub draft_comments: usize,
    pub unread_threads: usize,
    pub notice: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopKind {
    Hunk,
    Thread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FooterFocus {
    Hunks {
        focused: Option<usize>,
        total: usize,
    },
    Threads {
        focused: Option<usize>,
        total: usize,
    },
    Mixed {
        focused: Option<(usize, StopKind)>,
        hunks: usize,
        threads: usize,
    },
    ResolvedThread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SelectionFooter {
    #[default]
    None,
    Mouse,
    KeyboardCursor {
        can_switch_side: bool,
    },
    KeyboardRange {
        can_switch_side: bool,
    },
}

impl SelectionFooter {
    pub fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }
}

pub struct FooterData<'a> {
    pub filename: &'a str,
    pub repo_name: Option<&'a str>,
    pub commit_ref: &'a str,
    pub pr_info: Option<&'a PrInfo>,
    pub watching: bool,
    pub current_file: usize,
    pub viewed_files: &'a HashSet<usize>,
    pub line_stats_added: usize,
    pub line_stats_removed: usize,
    pub focus: FooterFocus,
    pub search_state: &'a SearchState,
    pub selection: SelectionFooter,
    pub area_width: u16,
    pub review: &'a ReviewStatus<'a>,
}

/// Abbreviates leading directory names to their first character so the filename remains
/// legible in narrow footers (e.g. `alpha/beta/gamma/config.rs` -> `a/b/gamma/config.rs`).
pub fn truncate_path(path: &str, max_width: usize) -> String {
    if Span::raw(path).width() <= max_width {
        return path.to_string();
    }

    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= 1 {
        return truncate_with_ellipsis(path, max_width);
    }

    let filename = parts[parts.len() - 1];
    let dirs = &parts[..parts.len() - 1];

    for abbrev_count in 0..=dirs.len() {
        let mut result_parts: Vec<String> = Vec::with_capacity(parts.len());
        for (i, dir) in dirs.iter().enumerate() {
            if i < abbrev_count {
                if let Some(first_char) = dir.chars().next() {
                    result_parts.push(first_char.to_string());
                }
            } else {
                result_parts.push((*dir).to_string());
            }
        }
        result_parts.push(filename.to_string());

        let candidate = result_parts.join("/");
        if Span::raw(&candidate).width() <= max_width {
            return candidate;
        }
    }

    let abbreviated_dirs: Vec<String> = dirs
        .iter()
        .filter_map(|d| d.chars().next().map(|c| c.to_string()))
        .collect();
    let prefix = if abbreviated_dirs.is_empty() {
        String::new()
    } else {
        format!("{}/", abbreviated_dirs.join("/"))
    };

    let prefix_width = Span::raw(&prefix).width();
    let remaining = max_width.saturating_sub(prefix_width);
    if remaining > 0 {
        format!("{prefix}{}", truncate_with_ellipsis(filename, remaining))
    } else {
        truncate_with_ellipsis(&format!("{prefix}{filename}"), max_width)
    }
}

#[cold]
fn selection_hint_spans(
    selection: SelectionFooter,
    t: &theme::Theme,
    bg: Color,
) -> Vec<Span<'static>> {
    let key_style = Style::default().fg(t.ui.accent).bg(bg).bold();
    let primary_style = Style::default().fg(t.ui.text_secondary).bg(bg);
    let muted_style = Style::default().fg(t.ui.text_muted).bg(bg);
    let mut spans = Vec::new();
    if matches!(selection, SelectionFooter::None) {
        return spans;
    }
    if let Some((toggle_label, can_switch_side)) = match selection {
        SelectionFooter::KeyboardCursor { can_switch_side } => Some((" range", can_switch_side)),
        SelectionFooter::KeyboardRange { can_switch_side } => Some((" single", can_switch_side)),
        SelectionFooter::None | SelectionFooter::Mouse => None,
    } {
        spans.push(Span::styled("v", key_style));
        spans.push(Span::styled(toggle_label, muted_style));
        spans.push(Span::styled(" · ", muted_style));
        if can_switch_side {
            spans.push(Span::styled("tab", key_style));
            spans.push(Span::styled(" side", muted_style));
            spans.push(Span::styled(" · ", muted_style));
        }
    }
    spans.extend([
        Span::styled("i", key_style),
        Span::styled(" comment", primary_style),
        Span::styled(" · ", muted_style),
        Span::styled("y", key_style),
        Span::styled(" copy", muted_style),
        Span::styled(" · ", muted_style),
        Span::styled("esc", key_style),
        Span::styled(" clear ", muted_style),
    ]);
    spans
}

fn render_search_input_footer(
    frame: &mut Frame,
    footer_area: Rect,
    search_state: &SearchState,
    t: &theme::Theme,
) {
    let bg = t.ui.bg;
    let prefix = if search_state.is_active() { "/" } else { "" };
    let mut spans = vec![
        Span::styled(prefix, Style::default().fg(t.ui.accent).bg(bg)),
        Span::styled(
            search_state.query(),
            Style::default().fg(t.ui.text_primary).bg(bg),
        ),
        Span::styled("_", Style::default().fg(t.ui.text_muted).bg(bg)),
    ];
    let used_width: usize = spans.iter().map(Span::width).sum();
    let remaining_width = (footer_area.width as usize).saturating_sub(used_width);
    if remaining_width > 0 {
        spans.push(Span::styled(
            " ".repeat(remaining_width),
            Style::default().bg(bg),
        ));
    }
    let footer = Paragraph::new(Line::from(spans)).style(Style::default().bg(bg));
    frame.render_widget(footer, footer_area);
}

fn footer_focus_label(focus: FooterFocus) -> String {
    match focus {
        FooterFocus::Hunks { focused, total } => {
            let noun = if total == 1 { "hunk" } else { "hunks" };
            match focused {
                Some(idx) => format!("({}/{total} {noun}) ", idx + 1),
                None => format!("({total} {noun}) "),
            }
        }
        FooterFocus::Threads { focused, total } => {
            let noun = if total == 1 { "thread" } else { "threads" };
            match focused {
                Some(idx) => format!("({}/{total} {noun}) ", idx + 1),
                None => format!("({total} {noun}) "),
            }
        }
        FooterFocus::Mixed {
            focused,
            hunks,
            threads,
        } => match focused {
            Some((idx, kind)) => {
                let total = hunks + threads;
                let kind_label = match kind {
                    StopKind::Hunk => "hunk",
                    StopKind::Thread => "thread",
                };
                format!("({}/{total} · {kind_label}) ", idx + 1)
            }
            None => {
                let h_noun = if hunks == 1 { "hunk" } else { "hunks" };
                let t_noun = if threads == 1 { "thread" } else { "threads" };
                format!("({hunks} {h_noun} · {threads} {t_noun}) ")
            }
        },
        FooterFocus::ResolvedThread => "(resolved thread) ".to_string(),
    }
}

fn footer_right_spans<'a>(
    data: &'a FooterData<'a>,
    has_selection: bool,
    show_search_footer: bool,
    t: &theme::Theme,
) -> Vec<TaggedSpan<'a>> {
    let bg = t.ui.bg;
    if has_selection {
        selection_hint_spans(data.selection, t, bg)
            .into_iter()
            .map(|span| (span, None))
            .collect()
    } else if show_search_footer {
        let match_count = data.search_state.match_count();
        let current_idx = data.search_state.current_match_index().map_or(0, |i| i + 1);
        let search_info = if match_count > 0 {
            format!(
                "[{current_idx}/{match_count}] /{} ",
                data.search_state.query()
            )
        } else {
            format!("[0/0] /{} ", data.search_state.query())
        };
        vec![
            (
                Span::styled(search_info, Style::default().fg(t.ui.accent).bg(bg)),
                None,
            ),
            (
                Span::styled(
                    " n/N navigate ",
                    Style::default().fg(t.ui.text_muted).bg(bg),
                ),
                None,
            ),
        ]
    } else if let Some(notice) = data.review.notice {
        vec![(
            Span::styled(
                format!("{notice} "),
                Style::default().fg(t.ui.accent).bg(bg),
            ),
            None,
        )]
    } else {
        vec![
            (
                Span::styled(
                    footer_focus_label(data.focus),
                    Style::default().fg(t.ui.text_muted).bg(bg),
                ),
                None,
            ),
            (
                Span::styled(" ? help ", Style::default().fg(t.ui.text_muted).bg(bg)),
                Some(Action::Help),
            ),
        ]
    }
}

fn push_dot_action<'a>(
    suffix: &mut Vec<TaggedSpan<'a>>,
    label: impl Into<Cow<'a, str>>,
    fg: Color,
    bg: Color,
    action: Action,
) {
    let style = Style::default().fg(fg).bg(bg);
    suffix.push((Span::styled(" · ", style), None));
    suffix.push((Span::styled(label, style), Some(action)));
}

fn push_review_status_spans<'a>(
    suffix: &mut Vec<TaggedSpan<'a>>,
    review: &'a ReviewStatus<'a>,
    t: &theme::Theme,
) {
    let bg = t.ui.bg;
    push_dot_action(
        suffix,
        review.agent,
        t.ui.text_muted,
        bg,
        Action::ChooseAgent,
    );
    if review.queued_comments > 0 {
        push_dot_action(
            suffix,
            format!("{} queued", review.queued_comments),
            t.ui.modified,
            bg,
            Action::ThreadsInbox,
        );
    }
    if review.draft_comments > 0 {
        let noun = if review.draft_comments == 1 {
            "draft"
        } else {
            "drafts"
        };
        push_dot_action(
            suffix,
            format!("{} {noun}", review.draft_comments),
            t.ui.text_secondary,
            bg,
            Action::ThreadsInbox,
        );
    }
    if review.unread_threads > 0 {
        push_dot_action(
            suffix,
            format!("{} unread", review.unread_threads),
            t.ui.accent,
            bg,
            Action::ThreadsInbox,
        );
    }
}

fn footer_left_chrome<'a>(
    data: &'a FooterData<'a>,
    stats_spans: Vec<Span<'a>>,
    t: &theme::Theme,
) -> (Vec<TaggedSpan<'a>>, Vec<TaggedSpan<'a>>) {
    let bg = t.ui.bg;
    let badge_style = Style::default()
        .fg(t.ui.text_secondary)
        .bg(t.ui.surface_raised);
    let viewed_indicator = if data.viewed_files.contains(&data.current_file) {
        " ✓"
    } else {
        ""
    };
    if let Some(pr) = data.pr_info {
        let is_fork = pr.head_repo_owner.as_ref() != Some(&pr.base_repo_owner);
        let base_label = if is_fork {
            format!(" {}:{} ", pr.base_repo_owner, pr.base_ref)
        } else {
            format!(" {} ", pr.base_ref)
        };
        let head_label = if is_fork {
            match &pr.head_repo_owner {
                Some(owner) => format!(" {owner}:{} ", pr.head_ref),
                None => format!(" {} ", pr.head_ref),
            }
        } else {
            format!(" {} ", pr.head_ref)
        };

        let prefix = vec![
            (Span::styled(" ", Style::default().bg(bg)), None),
            (Span::styled(base_label, badge_style), None),
            (
                Span::styled(" <- ", Style::default().fg(t.ui.text_muted).bg(bg)),
                None,
            ),
            (Span::styled(head_label, badge_style), None),
            (Span::styled(" ", Style::default().bg(bg)), None),
        ];
        let mut suffix = vec![(
            Span::styled(viewed_indicator, Style::default().fg(t.ui.added).bg(bg)),
            None,
        )];
        suffix.extend(stats_spans.into_iter().map(|span| (span, None)));
        return (prefix, suffix);
    }

    let watch_indicator = if data.watching { " watching" } else { "" };
    let mut prefix = Vec::with_capacity(5);
    prefix.push((Span::styled(" ", Style::default().bg(bg)), None));
    if let Some(repo) = data.repo_name {
        prefix.push((
            Span::styled(format!(" {repo}"), badge_style),
            Some(Action::SwitchRepo),
        ));
        prefix.push((Span::styled(" · ", badge_style), None));
        prefix.push((
            Span::styled(format!("{} ", data.commit_ref), badge_style),
            Some(Action::Compare),
        ));
    } else {
        prefix.push((
            Span::styled(format!(" {} ", data.commit_ref), badge_style),
            Some(Action::Compare),
        ));
    }
    prefix.push((Span::styled(" ", Style::default().bg(bg)), None));

    let mut suffix = vec![(
        Span::styled(viewed_indicator, Style::default().fg(t.ui.added).bg(bg)),
        None,
    )];
    suffix.extend(stats_spans.into_iter().map(|span| (span, None)));
    suffix.push((
        Span::styled(watch_indicator, Style::default().fg(t.ui.modified).bg(bg)),
        None,
    ));
    push_review_status_spans(&mut suffix, data.review, t);
    (prefix, suffix)
}

pub fn render_footer(frame: &mut Frame, footer_area: Rect, data: &FooterData) -> Vec<FooterHit> {
    let t = theme::get();
    let bg = t.ui.bg;

    if data.search_state.is_active() {
        render_search_input_footer(frame, footer_area, data.search_state, t);
        return Vec::new();
    }

    let has_selection = data.selection.is_active();
    let show_search_footer = !has_selection && data.search_state.has_query();

    let stats_spans: Vec<Span> = if show_search_footer {
        vec![]
    } else {
        vec![
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                format!("+{}", data.line_stats_added),
                Style::default().fg(t.ui.added).bg(bg),
            ),
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                format!("-{}", data.line_stats_removed),
                Style::default().fg(t.ui.deleted).bg(bg),
            ),
        ]
    };

    let right_spans = footer_right_spans(data, has_selection, show_search_footer, t);
    let (left_prefix, left_suffix) = footer_left_chrome(data, stats_spans, t);

    let right_width: usize = right_spans.iter().map(|(s, _)| s.width()).sum();
    let footer_width = footer_area.width as usize;
    let max_filename_len = if has_selection {
        let chrome_width: usize = left_prefix
            .iter()
            .chain(left_suffix.iter())
            .map(|(s, _)| s.width())
            .sum();
        footer_width
            .saturating_sub(chrome_width + right_width + 1)
            .min(45)
    } else if show_search_footer {
        (data.area_width as usize).saturating_sub(80).min(40)
    } else {
        (data.area_width as usize).saturating_sub(60).min(50)
    };
    let truncated_filename = truncate_path(data.filename, max_filename_len);

    let mut left_spans = left_prefix;
    left_spans.push((
        Span::styled(
            truncated_filename,
            Style::default().fg(t.ui.text_secondary).bg(bg),
        ),
        None,
    ));
    left_spans.extend(left_suffix);

    let left_width: usize = left_spans.iter().map(|(s, _)| s.width()).sum();
    let padding = footer_width.saturating_sub(left_width + right_width).max(1);

    let mut hits = Vec::with_capacity(6);
    let mut final_spans = Vec::with_capacity(left_spans.len() + 1 + right_spans.len());
    let mut x = footer_area.x;
    let right_edge = footer_area.right();
    let all_spans = left_spans
        .into_iter()
        .chain(std::iter::once((
            Span::styled(" ".repeat(padding), Style::default().bg(bg)),
            None,
        )))
        .chain(right_spans);
    for (span, action) in all_spans {
        let w = span.width() as u16;
        if let Some(action) = action {
            if w > 0 && x < right_edge {
                hits.push(FooterHit {
                    area: Rect::new(x, footer_area.y, w.min(right_edge - x), 1),
                    action,
                });
            }
        }
        x = x.saturating_add(w);
        final_spans.push(span);
    }

    let footer = Paragraph::new(Line::from(final_spans)).style(Style::default().bg(bg));
    frame.render_widget(footer, footer_area);
    hits
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    #[test]
    fn test_truncate_path_abbreviates_dirs_and_handles_multibyte_utf8() {
        assert_eq!(truncate_path("src/main.rs", 30), "src/main.rs");
        assert_eq!(
            truncate_path("alpha/beta/gamma/config.rs", 20),
            "a/b/gamma/config.rs"
        );
        let wide = truncate_path("données/résumé_très_long_fichier.rs", 14);
        assert!(Span::raw(&wide).width() <= 14, "got {wide:?}");
        assert!(truncate_path("日本語ファイル名.rs", 6).ends_with('…'));
        assert_eq!(truncate_path("a/b/c.rs", 0), "");
    }

    #[test]
    fn test_active_search_footer_does_not_underflow_on_long_query() {
        let mut search = SearchState::default();
        search.start_forward();
        search.set_query("a_very_long_search_query_exceeding_terminal_width_日本語");

        let viewed = HashSet::new();
        let review = ReviewStatus {
            agent: "no agent",
            queued_comments: 0,
            draft_comments: 0,
            unread_threads: 0,
            notice: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(20, 1)).unwrap();
        let mut active_hits = Vec::new();
        terminal
            .draw(|frame| {
                active_hits = render_footer(
                    frame,
                    frame.area(),
                    &FooterData {
                        filename: "src/lib.rs",
                        repo_name: None,
                        commit_ref: "main",
                        pr_info: None,
                        watching: false,
                        current_file: 0,
                        viewed_files: &viewed,
                        line_stats_added: 0,
                        line_stats_removed: 0,
                        focus: FooterFocus::Hunks {
                            focused: None,
                            total: 0,
                        },
                        search_state: &search,
                        selection: SelectionFooter::None,
                        area_width: 20,
                        review: &review,
                    },
                );
            })
            .unwrap();
        assert!(active_hits.is_empty());

        let pr_info = PrInfo {
            number: 42,
            repo_owner: "org".to_string(),
            repo_name: "repo".to_string(),
            base_repo_owner: "org".to_string(),
            head_repo_owner: Some("org".to_string()),
            base_ref: "main".to_string(),
            head_ref: "feat".to_string(),
            node_id: "PR_1".to_string(),
        };
        let empty_search = SearchState::default();
        let mut pr_terminal = Terminal::new(TestBackend::new(100, 1)).unwrap();
        let mut pr_hits = Vec::new();
        pr_terminal
            .draw(|frame| {
                pr_hits = render_footer(
                    frame,
                    frame.area(),
                    &FooterData {
                        filename: "src/lib.rs",
                        repo_name: None,
                        commit_ref: "main",
                        pr_info: Some(&pr_info),
                        watching: false,
                        current_file: 0,
                        viewed_files: &viewed,
                        line_stats_added: 1,
                        line_stats_removed: 0,
                        focus: FooterFocus::Hunks {
                            focused: None,
                            total: 1,
                        },
                        search_state: &empty_search,
                        selection: SelectionFooter::None,
                        area_width: 100,
                        review: &review,
                    },
                );
            })
            .unwrap();
        let pr_actions: Vec<Action> = pr_hits.iter().map(|h| h.action).collect();
        assert_eq!(pr_actions, vec![Action::Help]);
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "renders and asserts multiple footer selection layouts"
    )]
    fn test_footer_shows_selection_actions_while_selection_is_active() {
        let mut active_search = SearchState::default();
        active_search.set_query("needle");
        let empty_search = SearchState::default();
        let viewed = HashSet::new();
        let review = ReviewStatus {
            agent: "pi idle",
            queued_comments: 0,
            draft_comments: 0,
            unread_threads: 0,
            notice: Some("saved"),
        };

        let render_text = |selection: SelectionFooter,
                           search_state: &SearchState,
                           commit_ref: &str,
                           filename: &str,
                           width: u16|
         -> String {
            let mut terminal = Terminal::new(TestBackend::new(width, 1)).unwrap();
            terminal
                .draw(|frame| {
                    render_footer(
                        frame,
                        frame.area(),
                        &FooterData {
                            filename,
                            repo_name: None,
                            commit_ref,
                            pr_info: None,
                            watching: false,
                            current_file: 0,
                            viewed_files: &viewed,
                            line_stats_added: 3,
                            line_stats_removed: 1,
                            focus: FooterFocus::Hunks {
                                focused: Some(0),
                                total: 2,
                            },
                            search_state,
                            selection,
                            area_width: width,
                            review: &review,
                        },
                    );
                })
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(buffer::Cell::symbol)
                .collect()
        };

        let selected = render_text(
            SelectionFooter::Mouse,
            &active_search,
            "main",
            "src/lib.rs",
            100,
        );
        assert!(selected.contains("i comment · y copy · esc clear"));
        assert!(selected.contains("src/lib.rs"));
        assert!(selected.contains("+3 -1"));
        assert!(!selected.contains("n/N navigate"));

        let narrow_selected = render_text(
            SelectionFooter::Mouse,
            &empty_search,
            "origin/main",
            "alpha/beta/gamma/very_long_filename.rs",
            80,
        );
        assert!(narrow_selected.contains("i comment · y copy · esc clear"));
        assert!(narrow_selected.contains("a/b/g/"));
        assert!(narrow_selected.contains("+3 -1"));

        let kb_cursor = render_text(
            SelectionFooter::KeyboardCursor {
                can_switch_side: true,
            },
            &empty_search,
            "main",
            "src/lib.rs",
            120,
        );
        assert!(kb_cursor.contains("v range · tab side · i comment · y copy · esc clear"));

        let kb_range_narrow = render_text(
            SelectionFooter::KeyboardRange {
                can_switch_side: true,
            },
            &empty_search,
            "origin/main",
            "alpha/beta/gamma/very_long_filename.rs",
            100,
        );
        assert!(kb_range_narrow.contains("v single · tab side · i comment · y copy · esc clear"));

        let kb_range = render_text(
            SelectionFooter::KeyboardRange {
                can_switch_side: false,
            },
            &empty_search,
            "main",
            "src/lib.rs",
            120,
        );
        assert!(kb_range.contains("v single · i comment · y copy · esc clear"));
        assert!(!kb_range.contains("tab side"));

        let unselected = render_text(
            SelectionFooter::None,
            &active_search,
            "main",
            "src/lib.rs",
            100,
        );
        assert!(!unselected.contains("i comment · y copy · esc clear"));
        assert!(!unselected.contains("unread"));
        assert!(unselected.contains("n/N navigate"));
    }
}
