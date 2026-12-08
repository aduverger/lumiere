use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
};

use crate::diff::DiffPanelFocus;
use crate::review::{AnnotationTarget, Author, Thread};
use crate::ui::markdown::truncate_with_ellipsis;
use crate::ui::theme::{self, Theme};
use crate::ui::views::modal::{rounded_block, ModalResult};

const CARD_HEIGHT: usize = 2;
const CARD_STRIDE: usize = 3;
const CHROME_ROWS: u16 = 4;
const MAX_DEFAULT_CARDS: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadsTab {
    #[default]
    Open,
    Unread,
    Resolved,
}

impl ThreadsTab {
    pub const ALL: [Self; 3] = [Self::Open, Self::Unread, Self::Resolved];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Unread => "Unread",
            Self::Resolved => "Resolved",
        }
    }

    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Open),
            1 => Some(Self::Unread),
            2 => Some(Self::Resolved),
            _ => None,
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Open => Self::Unread,
            Self::Unread => Self::Resolved,
            Self::Resolved => Self::Open,
        }
    }

    #[must_use]
    pub const fn prev(self) -> Self {
        match self {
            Self::Open => Self::Resolved,
            Self::Unread => Self::Open,
            Self::Resolved => Self::Unread,
        }
    }

    pub fn matches(self, thread: &Thread) -> bool {
        match self {
            Self::Open => !thread.resolved,
            Self::Unread => thread.has_unread(),
            Self::Resolved => thread.resolved,
        }
    }

    pub fn empty_message(self) -> &'static str {
        match self {
            Self::Open => "  No open threads",
            Self::Unread => "  All caught up — no unread replies",
            Self::Resolved => "  No resolved threads",
        }
    }
}

pub fn ordered_threads_for_tab(threads: &[Thread], tab: ThreadsTab) -> Vec<&Thread> {
    let mut matching: Vec<(usize, &Thread)> = threads
        .iter()
        .enumerate()
        .filter(|(_, thread)| tab.matches(thread))
        .collect();
    matching.sort_by(|(idx_a, a), (idx_b, b)| {
        b.last_activity_at()
            .cmp(&a.last_activity_at())
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| idx_b.cmp(idx_a))
    });
    matching.into_iter().map(|(_, thread)| thread).collect()
}

pub struct ThreadsListState {
    pub active_tab: ThreadsTab,
    pub selected_id: Option<String>,
    pub fallback_index: usize,
    pub scroll: Cell<usize>,
    pub follow_selection: Cell<bool>,
    pub last_visible_cards: Cell<usize>,
    pub last_max_scroll: Cell<usize>,
}

impl ThreadsListState {
    pub fn new(active_tab: ThreadsTab, selected_id: Option<String>) -> Self {
        Self {
            active_tab,
            selected_id,
            fallback_index: 0,
            scroll: Cell::new(0),
            follow_selection: Cell::new(true),
            last_visible_cards: Cell::new(MAX_DEFAULT_CARDS),
            last_max_scroll: Cell::new(0),
        }
    }

    pub fn modal_dimensions(area: Rect, threads: &[Thread]) -> (u16, u16) {
        let width = 104.min(area.width.saturating_sub(4));
        let max_tab_count = ThreadsTab::ALL
            .iter()
            .map(|&tab| threads.iter().filter(|t| tab.matches(t)).count())
            .max()
            .unwrap_or(0);
        let cards = max_tab_count.clamp(1, MAX_DEFAULT_CARDS);
        let body_rows = (cards * CARD_STRIDE).saturating_sub(1).max(3) as u16;
        let height = (body_rows + CHROME_ROWS + 2)
            .min(area.height * 80 / 100)
            .max(10)
            .min(area.height);
        (width, height)
    }

    fn resolve_selected_index(&self, listed: &[&Thread]) -> Option<usize> {
        if listed.is_empty() {
            return None;
        }
        if let Some(id) = self.selected_id.as_deref() {
            if let Some(pos) = listed.iter().position(|thread| thread.id == id) {
                return Some(pos);
            }
        }
        Some(self.fallback_index.min(listed.len() - 1))
    }

    fn select_index(&mut self, listed: &[&Thread], index: usize) {
        if let Some(thread) = listed.get(index) {
            self.selected_id = Some(thread.id.clone());
            self.fallback_index = index;
            self.follow_selection.set(true);
        }
    }

    fn switch_tab(&mut self, tab: ThreadsTab) {
        self.active_tab = tab;
        self.selected_id = None;
        self.fallback_index = 0;
        self.scroll.set(0);
        self.follow_selection.set(true);
    }

    pub fn handle_input(&mut self, key: KeyEvent, threads: &[Thread]) -> Option<ModalResult> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let listed = ordered_threads_for_tab(threads, self.active_tab);
        let current = self.resolve_selected_index(&listed);
        let visible = self.last_visible_cards.get().max(1);
        let half_page = (visible / 2).max(1);

        match key.code {
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') if !ctrl && !alt => {
                self.switch_tab(self.active_tab.next());
                return None;
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') if !ctrl && !alt => {
                self.switch_tab(self.active_tab.prev());
                return None;
            }
            KeyCode::Char(c @ '1'..='3') if !ctrl && !alt => {
                let idx = (c as usize) - ('1' as usize);
                if let Some(tab) = ThreadsTab::from_index(idx) {
                    self.switch_tab(tab);
                }
                return None;
            }
            _ => {}
        }

        let current_idx = current?;
        let last_idx = listed.len() - 1;
        let selected_id = listed[current_idx].id.clone();

        match key.code {
            KeyCode::Down | KeyCode::Char('j') if !ctrl && !alt => {
                self.select_index(&listed, (current_idx + 1).min(last_idx));
                None
            }
            KeyCode::Up | KeyCode::Char('k') if !ctrl && !alt => {
                self.select_index(&listed, current_idx.saturating_sub(1));
                None
            }
            KeyCode::Char('d') if ctrl => {
                self.select_index(&listed, (current_idx + half_page).min(last_idx));
                None
            }
            KeyCode::Char('u') if ctrl => {
                self.select_index(&listed, current_idx.saturating_sub(half_page));
                None
            }
            KeyCode::PageDown => {
                self.select_index(&listed, (current_idx + visible).min(last_idx));
                None
            }
            KeyCode::PageUp => {
                self.select_index(&listed, current_idx.saturating_sub(visible));
                None
            }
            KeyCode::Home => {
                self.select_index(&listed, 0);
                None
            }
            KeyCode::End | KeyCode::Char('G') if !ctrl && !alt => {
                self.select_index(&listed, last_idx);
                None
            }
            KeyCode::Enter => {
                self.select_index(&listed, current_idx);
                Some(ModalResult::AnnotationOpen {
                    annotation_id: selected_id,
                    tab: self.active_tab,
                })
            }
            KeyCode::Char('g') if !ctrl && !alt => Some(ModalResult::AnnotationJump {
                annotation_id: selected_id,
            }),
            KeyCode::Char('e') if !ctrl && !alt => Some(ModalResult::AnnotationEdit {
                annotation_id: selected_id,
            }),
            KeyCode::Char('x') if !ctrl && !alt => {
                self.fallback_index = current_idx;
                Some(ModalResult::AnnotationToggleResolved {
                    annotation_id: selected_id,
                })
            }
            KeyCode::Char('m') if !ctrl && !alt => {
                self.fallback_index = current_idx;
                Some(ModalResult::AnnotationToggleRead {
                    annotation_id: selected_id,
                })
            }
            KeyCode::Char('d') if !ctrl && !alt => {
                self.fallback_index = current_idx;
                Some(ModalResult::AnnotationDelete {
                    annotation_id: selected_id,
                })
            }
            _ => None,
        }
    }

    pub fn handle_mouse(&self, mouse: MouseEvent) -> bool {
        let max_scroll = self.last_max_scroll.get();
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                self.scroll.set((self.scroll.get() + 1).min(max_scroll));
                self.follow_selection.set(false);
                true
            }
            MouseEventKind::ScrollUp => {
                self.scroll.set(self.scroll.get().saturating_sub(1));
                self.follow_selection.set(false);
                true
            }
            _ => false,
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, threads: &[Thread]) {
        let t = theme::get();
        let block = rounded_block("Threads", true);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.height < 5 || inner.width < 10 {
            self.last_visible_cards.set(1);
            self.last_max_scroll.set(0);
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .split(inner);
        let (tab_area, top_rule, body_area, bottom_rule, footer_area) =
            (chunks[0], chunks[1], chunks[2], chunks[3], chunks[4]);

        render_tab_bar(frame, tab_area, self.active_tab, threads, t);

        let rule = Paragraph::new(Span::styled(
            "─".repeat(inner.width as usize),
            Style::default().fg(t.ui.border),
        ));
        frame.render_widget(rule.clone(), top_rule);
        frame.render_widget(rule, bottom_rule);

        let listed = ordered_threads_for_tab(threads, self.active_tab);
        let selected_idx = self.resolve_selected_index(&listed);
        let selected_thread = selected_idx.and_then(|idx| listed.get(idx).copied());

        self.render_cards(frame, body_area, threads, &listed, selected_idx, t);
        render_footer_hints(frame, footer_area, selected_thread, t);
    }

    fn render_cards(
        &self,
        frame: &mut Frame,
        body_area: Rect,
        all_threads: &[Thread],
        listed: &[&Thread],
        selected_idx: Option<usize>,
        t: &Theme,
    ) {
        if listed.is_empty() {
            self.last_visible_cards.set(1);
            self.last_max_scroll.set(0);
            self.scroll.set(0);
            let msg = Line::from(Span::styled(
                self.active_tab.empty_message(),
                Style::default().fg(t.ui.text_muted),
            ));
            frame.render_widget(Paragraph::new(vec![Line::from(""), msg]), body_area);
            return;
        }

        let visible_cards = ((body_area.height as usize + 1) / CARD_STRIDE).max(1);
        let max_scroll = listed.len().saturating_sub(visible_cards);
        let mut scroll = self.scroll.get().min(max_scroll);
        if self.follow_selection.get() {
            if let Some(sel) = selected_idx {
                if sel < scroll {
                    scroll = sel;
                } else if sel >= scroll + visible_cards {
                    scroll = sel + 1 - visible_cards;
                }
            }
        }
        self.scroll.set(scroll);
        self.last_visible_cards.set(visible_cards);
        self.last_max_scroll.set(max_scroll);

        let has_scrollbar = listed.len() > visible_cards;
        let content_width = if has_scrollbar {
            body_area.width.saturating_sub(1)
        } else {
            body_area.width
        };
        let short_paths = disambiguated_paths(all_threads);

        let mut lines: Vec<Line<'static>> = Vec::with_capacity(visible_cards * CARD_STRIDE);
        let slice = &listed[scroll..(scroll + visible_cards).min(listed.len())];
        for (offset, thread) in slice.iter().enumerate() {
            let is_selected = selected_idx == Some(scroll + offset);
            if offset > 0 {
                lines.push(Line::from(""));
            }
            let short_file = short_paths
                .get(thread.filename.as_str())
                .map_or(thread.filename.as_str(), String::as_str);
            let [top, bottom] =
                build_card_lines(thread, short_file, content_width as usize, is_selected, t);
            lines.push(top);
            lines.push(bottom);
        }

        let content_area = Rect::new(body_area.x, body_area.y, content_width, body_area.height);
        frame.render_widget(Paragraph::new(lines), content_area);

        if has_scrollbar {
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(Style::default().fg(t.ui.border))
                .thumb_symbol("█")
                .thumb_style(Style::default().fg(t.ui.text_muted));
            let mut scrollbar_state = ScrollbarState::new(max_scroll).position(scroll);
            frame.render_stateful_widget(scrollbar, body_area, &mut scrollbar_state);
        }
    }
}

fn render_tab_bar(
    frame: &mut Frame,
    tab_area: Rect,
    active_tab: ThreadsTab,
    threads: &[Thread],
    t: &Theme,
) {
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    for (idx, tab) in ThreadsTab::ALL.iter().copied().enumerate() {
        if idx > 0 {
            spans.push(Span::raw(" "));
        }
        let count = threads.iter().filter(|thread| tab.matches(thread)).count();
        let label = format!(" {} ({count}) ", tab.label());
        let style = if tab == active_tab {
            Style::default()
                .fg(t.ui.accent)
                .bg(t.ui.selection_bg)
                .bold()
        } else if tab == ThreadsTab::Unread && count > 0 {
            Style::default().fg(t.ui.accent_muted)
        } else {
            Style::default().fg(t.ui.text_muted)
        };
        spans.push(Span::styled(label, style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), tab_area);
}

fn render_footer_hints(
    frame: &mut Frame,
    footer_area: Rect,
    selected_thread: Option<&Thread>,
    t: &Theme,
) {
    let muted = Style::default().fg(t.ui.text_muted);
    let sep = Span::styled("│  ", Style::default().fg(t.ui.border));
    let read_action = if selected_thread
        .is_some_and(|thread| !thread.has_unread() && !thread.resolved && thread.has_agent_reply())
    {
        " unread  "
    } else {
        " read  "
    };
    let footer_text = Line::from(vec![
        Span::styled("enter", muted),
        Span::styled(" open  ", muted),
        sep.clone(),
        Span::styled("g", muted),
        Span::styled(" jump  ", muted),
        sep.clone(),
        Span::styled("e", muted),
        Span::styled(" reply  ", muted),
        sep.clone(),
        Span::styled("x", muted),
        Span::styled(
            if selected_thread.is_some_and(|thread| thread.resolved) {
                " reopen  "
            } else {
                " resolve  "
            },
            muted,
        ),
        sep.clone(),
        Span::styled("m", muted),
        Span::styled(read_action, muted),
        sep,
        Span::styled("d", muted),
        Span::styled(" del", muted),
    ]);
    frame.render_widget(
        Paragraph::new(footer_text).alignment(Alignment::Center),
        footer_area,
    );
}

fn first_non_empty_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
}

fn suffix<'a>(parts: &'a [&'a str], take: usize) -> &'a [&'a str] {
    &parts[parts.len().saturating_sub(take)..]
}

fn disambiguated_paths(threads: &[Thread]) -> HashMap<String, String> {
    let unique: Vec<(&str, Vec<&str>)> = threads
        .iter()
        .map(|thread| thread.filename.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .map(|path| (path, path.split('/').collect()))
        .collect();
    let mut resolved = HashMap::with_capacity(unique.len());
    for (path, parts) in &unique {
        let mut chosen = (*path).to_string();
        for take in 1..=parts.len() {
            let candidate = suffix(parts, take);
            let collides = unique.iter().any(|(other, other_parts)| {
                other != path && suffix(other_parts, take) == candidate
            });
            if !collides {
                chosen = candidate.join("/");
                break;
            }
        }
        resolved.insert((*path).to_string(), chosen);
    }
    resolved
}

fn format_thread_location(thread: &Thread, short_file: &str) -> String {
    let line_display = thread.line_range_display();
    let mut loc = if line_display.is_empty() {
        short_file.to_string()
    } else {
        format!("{short_file}:{line_display}")
    };
    match &thread.target {
        AnnotationTarget::File => loc.push_str(" [file]"),
        AnnotationTarget::LineRange {
            panel: DiffPanelFocus::Old,
            ..
        } => loc.push_str(" [old]"),
        AnnotationTarget::LineRange { .. } => {}
    }
    loc
}

fn right_status_tags(thread: &Thread, t: &Theme) -> Vec<(&'static str, Style)> {
    let mut tags = Vec::new();
    if thread.outdated {
        tags.push(("outdated", Style::default().fg(t.ui.modified)));
    }
    if thread.draft_count() > 0 {
        tags.push(("draft", Style::default().fg(t.ui.text_muted).italic()));
    } else if thread.queued_count() > 0 {
        tags.push(("queued", Style::default().fg(t.ui.modified)));
    } else if thread.awaiting_agent() {
        tags.push(("waiting", Style::default().fg(t.ui.modified)));
    }
    tags
}

struct CardCtx<'a> {
    width: usize,
    is_selected: bool,
    theme: &'a Theme,
}

impl CardCtx<'_> {
    fn style(&self, base: Style) -> Style {
        if self.is_selected {
            base.bg(self.theme.ui.selection_bg)
        } else {
            base
        }
    }

    fn gutter(&self) -> Span<'static> {
        if self.is_selected {
            Span::styled("▌", self.style(Style::default().fg(self.theme.ui.accent)))
        } else {
            Span::raw(" ")
        }
    }
}

fn build_card_lines(
    thread: &Thread,
    short_file: &str,
    width: usize,
    is_selected: bool,
    t: &Theme,
) -> [Line<'static>; CARD_HEIGHT] {
    let ctx = CardCtx {
        width,
        is_selected,
        theme: t,
    };
    [
        build_top_line(thread, &ctx),
        build_bottom_line(thread, short_file, &ctx),
    ]
}

fn build_top_line(thread: &Thread, ctx: &CardCtx<'_>) -> Line<'static> {
    let t = ctx.theme;
    let gutter = ctx.gutter();
    let unread = thread.has_unread();
    let (glyph, glyph_style) = if unread {
        ("● ", ctx.style(Style::default().fg(t.ui.accent).bold()))
    } else if thread.resolved {
        ("✓ ", ctx.style(Style::default().fg(t.ui.added)))
    } else if thread.awaiting_agent() {
        ("◷ ", ctx.style(Style::default().fg(t.ui.modified)))
    } else {
        ("○ ", ctx.style(Style::default().fg(t.ui.text_muted)))
    };

    let subject_style = if unread || ctx.is_selected {
        ctx.style(Style::default().fg(t.ui.text_primary).bold())
    } else if thread.resolved {
        ctx.style(Style::default().fg(t.ui.text_muted))
    } else {
        ctx.style(Style::default().fg(t.ui.text_secondary))
    };

    let mut right_spans: Vec<Span<'static>> = Vec::new();
    for (label, style) in right_status_tags(thread, t) {
        right_spans.push(Span::styled(format!(" {label} "), ctx.style(style)));
    }
    if let Some(latest) = thread.latest_comment() {
        right_spans.push(Span::styled(
            format!(" {} ", latest.format_time()),
            ctx.style(Style::default().fg(t.ui.text_muted)),
        ));
    }
    let right_width: usize = right_spans.iter().map(Span::width).sum();

    let left_prefix_width = gutter.width() + Span::raw(glyph).width();
    let subject_budget = ctx
        .width
        .saturating_sub(left_prefix_width + right_width + 1);
    let raw_subject = thread
        .comments
        .first()
        .map_or("", |comment| first_non_empty_line(&comment.body));
    let subject = truncate_with_ellipsis(raw_subject, subject_budget);

    let used = left_prefix_width + Span::raw(&subject).width() + right_width;
    let pad = ctx.width.saturating_sub(used);

    let mut spans = vec![
        gutter,
        Span::styled(glyph, glyph_style),
        Span::styled(subject, subject_style),
        Span::styled(" ".repeat(pad), ctx.style(Style::default())),
    ];
    spans.extend(right_spans);
    Line::from(spans)
}

fn build_bottom_line(thread: &Thread, short_file: &str, ctx: &CardCtx<'_>) -> Line<'static> {
    let t = ctx.theme;
    let gutter = ctx.gutter();
    let muted = ctx.style(Style::default().fg(t.ui.text_muted));
    let loc_style = if ctx.is_selected {
        ctx.style(Style::default().fg(t.ui.text_secondary))
    } else {
        muted
    };

    let mut used = gutter.width() + 2;
    let mut spans: Vec<Span<'static>> = vec![gutter, Span::styled("  ", muted)];
    let remaining = |used: usize| ctx.width.saturating_sub(used + 1);

    let raw_loc = format_thread_location(thread, short_file);
    let loc_cap = (ctx.width * 45 / 100).max(16).min(remaining(used));
    let loc = truncate_with_ellipsis(&raw_loc, loc_cap);
    used += Span::raw(&loc).width();
    spans.push(Span::styled(loc, loc_style));

    if thread.comments.len() > 1 {
        let count_text = format!(" · {} msgs", thread.comments.len());
        let count_w = Span::raw(&count_text).width();
        if count_w <= remaining(used) {
            spans.push(Span::styled(count_text, muted));
            used += count_w;
        }
        if let Some(latest) = thread.latest_comment() {
            append_latest_reply(&mut spans, &mut used, latest, ctx);
        }
    } else if let Some(anchor) = thread
        .anchor_text
        .as_deref()
        .map(first_non_empty_line)
        .filter(|line| !line.is_empty())
    {
        let sep = " · ";
        let sep_w = Span::raw(sep).width();
        let avail = remaining(used).saturating_sub(sep_w);
        if avail >= 4 {
            spans.push(Span::styled(sep, muted));
            let snippet = truncate_with_ellipsis(anchor, avail);
            used += sep_w + Span::raw(&snippet).width();
            spans.push(Span::styled(snippet, muted.italic()));
        }
    }

    let pad = ctx.width.saturating_sub(used);
    if pad > 0 {
        spans.push(Span::styled(" ".repeat(pad), ctx.style(Style::default())));
    }
    Line::from(spans)
}

fn append_latest_reply(
    spans: &mut Vec<Span<'static>>,
    used: &mut usize,
    last: &crate::review::Comment,
    ctx: &CardCtx<'_>,
) {
    let t = ctx.theme;
    let muted = ctx.style(Style::default().fg(t.ui.text_muted));
    let avail = ctx.width.saturating_sub(*used + 1);
    let sep = " · ";
    let sep_w = Span::raw(sep).width();
    if avail <= sep_w + 3 {
        return;
    }

    let author_color = match last.author {
        Author::Human => t.ui.accent,
        Author::Agent => t.agent_color(&last.author_name),
    };
    let author_budget = avail.saturating_sub(sep_w).min(18);
    let author = truncate_with_ellipsis(&last.author_name, author_budget);
    let author_label = format!("{author}: ");
    let author_w = Span::raw(&author_label).width();
    if sep_w + author_w > avail {
        return;
    }

    spans.push(Span::styled(sep, muted));
    spans.push(Span::styled(
        author_label,
        ctx.style(Style::default().fg(author_color)),
    ));
    *used += sep_w + author_w;

    let body_avail = ctx.width.saturating_sub(*used + 1);
    if body_avail > 0 {
        let preview = truncate_with_ellipsis(first_non_empty_line(&last.body), body_avail);
        let preview_style = if ctx.is_selected {
            ctx.style(Style::default().fg(t.ui.text_secondary))
        } else {
            muted
        };
        *used += Span::raw(&preview).width();
        spans.push(Span::styled(preview, preview_style));
    }
}
