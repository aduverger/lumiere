use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{
        Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    },
};

use crate::review::{CommentState, Thread};
use crate::ui::coordinates::rect_contains;
use crate::ui::editor::AnnotationEditor;
use crate::ui::markdown::{render_code_snippet, render_comment_rows, truncate_with_ellipsis};
use crate::ui::theme;
use crate::ui::views::modal::{ModalResult, ThreadsTab};

const MAX_ANCHOR_PREVIEW_LINES: usize = 8;

pub struct ThreadViewState {
    pub thread_id: String,
    pub tab_width: usize,
    pub return_to_tab: Option<ThreadsTab>,
    pub unread_queue: Vec<String>,
    pub scroll: usize,
    pub pinned_to_bottom: bool,
    pub last_max_scroll: Cell<usize>,
    pub last_visible_height: Cell<usize>,
    pub last_editor_rect: Cell<Option<Rect>>,
    pub last_reply_box_rect: Cell<Option<Rect>>,
}

impl ThreadViewState {
    pub fn new(thread_id: String, tab_width: usize, return_to_tab: Option<ThreadsTab>) -> Self {
        Self {
            thread_id,
            tab_width,
            return_to_tab,
            unread_queue: Vec::new(),
            scroll: 0,
            pinned_to_bottom: true,
            last_max_scroll: Cell::new(0),
            last_visible_height: Cell::new(0),
            last_editor_rect: Cell::new(None),
            last_reply_box_rect: Cell::new(None),
        }
    }

    pub fn reply_box_contains(&self, column: u16, row: u16) -> bool {
        self.last_reply_box_rect
            .get()
            .is_some_and(|rect| rect_contains(rect, column, row))
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max_scroll = self.last_max_scroll.get();
        let current = if self.pinned_to_bottom {
            max_scroll
        } else {
            self.scroll.min(max_scroll)
        };
        let next = if delta < 0 {
            current.saturating_sub(delta.unsigned_abs())
        } else {
            current.saturating_add(delta as usize).min(max_scroll)
        };
        self.scroll = next;
        self.pinned_to_bottom = next >= max_scroll;
    }

    pub fn handle_input(&mut self, key: KeyEvent) -> Option<ModalResult> {
        let max_scroll = self.last_max_scroll.get();
        let visible_height = self.last_visible_height.get().max(1);
        let half_page = (visible_height / 2).max(1) as isize;
        let full_page = visible_height.saturating_sub(2).max(1) as isize;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        match key.code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.scroll_by(1);
                None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.scroll_by(-1);
                None
            }
            KeyCode::PageDown => {
                self.scroll_by(full_page);
                None
            }
            KeyCode::PageUp => {
                self.scroll_by(-full_page);
                None
            }
            KeyCode::Char('d') if ctrl => {
                self.scroll_by(half_page);
                None
            }
            KeyCode::Char('u') if ctrl => {
                self.scroll_by(-half_page);
                None
            }
            KeyCode::Home => {
                self.scroll = 0;
                self.pinned_to_bottom = max_scroll == 0;
                None
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.scroll = max_scroll;
                self.pinned_to_bottom = true;
                None
            }
            KeyCode::Char('[') => Some(ModalResult::ThreadSwitch {
                thread_id: self.thread_id.clone(),
                forward: false,
            }),
            KeyCode::Char(']') => Some(ModalResult::ThreadSwitch {
                thread_id: self.thread_id.clone(),
                forward: true,
            }),
            KeyCode::Char('i') | KeyCode::Enter => Some(ModalResult::ThreadReply {
                thread_id: self.thread_id.clone(),
            }),
            KeyCode::Char('x') => Some(ModalResult::ThreadToggleResolved {
                thread_id: self.thread_id.clone(),
            }),
            KeyCode::Char('g') => Some(ModalResult::AnnotationJump {
                annotation_id: self.thread_id.clone(),
            }),
            _ => None,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                self.scroll_by(3);
                true
            }
            MouseEventKind::ScrollUp => {
                self.scroll_by(-3);
                true
            }
            _ => false,
        }
    }

    fn render_bottom_chrome(
        &self,
        frame: &mut Frame,
        inner: Rect,
        thread: &Thread,
        docked_editor: Option<&AnnotationEditor>,
        t: &theme::Theme,
    ) -> (Rect, Option<Rect>) {
        if let Some(ed) = docked_editor {
            let max_editor_h = (inner.height / 2)
                .max(4)
                .min(inner.height.saturating_sub(1));
            let editor_h = (ed.desired_height() as u16).min(max_editor_h);
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(editor_h)])
                .split(inner);
            ed.render_inline(frame, chunks[1], t.ui.border_focused, t.ui.bg, false);
            self.last_editor_rect.set(Some(chunks[1]));
            self.last_reply_box_rect.set(None);
            return (chunks[0], None);
        }

        self.last_editor_rect.set(None);
        if inner.height >= 5 && inner.width >= 8 {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Min(1),
                    Constraint::Length(3),
                    Constraint::Length(1),
                ])
                .split(inner);
            render_reply_placeholder(
                frame,
                chunks[1],
                thread.editable_comment().map(|comment| comment.state),
            );
            self.last_reply_box_rect.set(Some(chunks[1]));
            (chunks[0], Some(chunks[2]))
        } else {
            self.last_reply_box_rect.set(None);
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(inner);
            (chunks[0], Some(chunks[1]))
        }
    }

    fn build_thread_lines(
        &self,
        thread: &Thread,
        edited_comment_id: Option<&str>,
        text_width: usize,
        t: &theme::Theme,
    ) -> Vec<Line<'static>> {
        let mut lines: Vec<Line<'static>> = Vec::new();
        let pad_row = |spans: Vec<Span<'static>>| {
            let mut row = Vec::with_capacity(spans.len() + 1);
            row.push(Span::raw("  "));
            row.extend(spans);
            Line::from(row)
        };

        if let Some(anchor) = thread.anchor_text.as_deref().filter(|a| !a.is_empty()) {
            let anchor_lines: Vec<&str> = anchor.split('\n').collect();
            let shown_count = anchor_lines.len().min(MAX_ANCHOR_PREVIEW_LINES);
            let preview = anchor_lines[..shown_count].join("\n");
            for code_row in
                render_code_snippet(&preview, &thread.filename, text_width, self.tab_width, t)
            {
                lines.push(pad_row(code_row));
            }
            if anchor_lines.len() > shown_count {
                let omitted = anchor_lines.len() - shown_count;
                let noun = if omitted == 1 { "line" } else { "lines" };
                lines.push(pad_row(vec![Span::styled(
                    format!("⋯ {omitted} more anchored {noun}"),
                    Style::default().fg(t.ui.text_muted).italic(),
                )]));
            }
            lines.push(pad_row(vec![Span::styled(
                "─".repeat(text_width),
                Style::default().fg(t.ui.border),
            )]));
            lines.push(Line::from(""));
        }

        let visible_comments = thread
            .comments
            .iter()
            .filter(|c| Some(c.id.as_str()) != edited_comment_id);
        for (idx, comment) in visible_comments.enumerate() {
            if idx > 0 {
                lines.push(pad_row(vec![Span::styled(
                    "─".repeat(text_width),
                    Style::default().fg(t.ui.border),
                )]));
            }
            for row in render_comment_rows(comment, &thread.filename, text_width, self.tab_width, t)
            {
                lines.push(pad_row(row));
            }
        }
        lines
    }

    pub fn render(
        &self,
        frame: &mut Frame,
        area: Rect,
        thread: &Thread,
        editor: Option<&AnnotationEditor>,
    ) {
        let t = theme::get();
        let title_line = build_title_line(thread, area.width.saturating_sub(4) as usize, t);

        let block = Block::default()
            .title(title_line)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(t.ui.border_focused))
            .style(Style::default().bg(t.ui.bg));

        let block_inner = block.inner(area);
        frame.render_widget(block, area);
        let inner = if block_inner.height >= 4 {
            Rect::new(
                block_inner.x,
                block_inner.y + 1,
                block_inner.width,
                block_inner.height - 1,
            )
        } else {
            block_inner
        };

        if inner.height == 0 || inner.width == 0 {
            self.last_max_scroll.set(0);
            self.last_visible_height.set(0);
            self.last_editor_rect.set(None);
            self.last_reply_box_rect.set(None);
            return;
        }

        let docked_editor = editor.filter(|e| e.thread_id.as_deref() == Some(thread.id.as_str()));
        let (comments_area, footer_area) =
            self.render_bottom_chrome(frame, inner, thread, docked_editor, t);

        let text_width = comments_area.width.saturating_sub(5).max(1) as usize;
        let edited_comment_id = docked_editor.and_then(|e| e.comment_id.as_deref());
        let lines = self.build_thread_lines(thread, edited_comment_id, text_width, t);

        let visible_height = comments_area.height as usize;
        let total_rows = lines.len();
        let max_scroll = total_rows.saturating_sub(visible_height);
        self.last_max_scroll.set(max_scroll);
        self.last_visible_height.set(visible_height);

        let effective_scroll = if self.pinned_to_bottom {
            max_scroll
        } else {
            self.scroll.min(max_scroll)
        };
        let end = (effective_scroll + visible_height).min(total_rows);
        let visible_slice = lines[effective_scroll..end].to_vec();

        let content_area = Rect::new(
            comments_area.x,
            comments_area.y,
            comments_area.width.saturating_sub(1),
            comments_area.height,
        );
        frame.render_widget(
            Paragraph::new(visible_slice).style(Style::default().bg(t.ui.bg)),
            content_area,
        );

        if total_rows > visible_height {
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_symbol(Some("│"))
                .track_style(Style::default().fg(t.ui.border))
                .thumb_symbol("█")
                .thumb_style(Style::default().fg(t.ui.text_muted));
            let mut scrollbar_state = ScrollbarState::new(max_scroll).position(effective_scroll);
            frame.render_stateful_widget(scrollbar, comments_area, &mut scrollbar_state);
        }

        if let Some(footer_area) = footer_area {
            render_thread_footer(frame, footer_area, thread.resolved, t);
        }
    }
}

fn render_thread_footer(frame: &mut Frame, footer_area: Rect, resolved: bool, t: &theme::Theme) {
    let sep = Span::styled("│  ", Style::default().fg(t.ui.border));
    let muted = Style::default().fg(t.ui.text_muted);
    let footer_text = Line::from(vec![
        Span::styled("j/k", muted),
        Span::styled(" scroll  ", muted),
        sep.clone(),
        Span::styled("[/]", muted),
        Span::styled(" switch  ", muted),
        sep.clone(),
        Span::styled("i/enter", muted),
        Span::styled(" reply  ", muted),
        sep.clone(),
        Span::styled("x", muted),
        Span::styled(if resolved { " reopen  " } else { " resolve  " }, muted),
        sep.clone(),
        Span::styled("g", muted),
        Span::styled(" jump  ", muted),
        sep,
        Span::styled("esc", muted),
        Span::styled(" close", muted),
    ]);
    frame.render_widget(
        Paragraph::new(footer_text).alignment(Alignment::Center),
        footer_area,
    );
}

fn build_title_line(thread: &Thread, max_width: usize, t: &theme::Theme) -> Line<'static> {
    let line_display = thread.line_range_display();
    let location = if line_display.is_empty() {
        thread.filename.clone()
    } else {
        format!("{}:{line_display}", thread.filename)
    };
    let comment_noun = if thread.comments.len() == 1 {
        "comment"
    } else {
        "comments"
    };
    let base = format!(
        "{location} [{}] · {} {comment_noun}",
        thread.target_label(),
        thread.comments.len(),
    );

    let mut badges: Vec<(&'static str, Color)> = Vec::new();
    if thread.outdated {
        badges.push(("outdated", t.ui.modified));
    }
    if thread.resolved {
        badges.push(("resolved", t.ui.added));
    }
    if thread.awaiting_agent() {
        badges.push(("awaiting agent", t.ui.modified));
    }

    let badge_width: usize = badges
        .iter()
        .map(|(label, _)| Span::raw(" · ").width() + Span::raw(*label).width())
        .sum();
    let base_style = Style::default().fg(t.ui.text_secondary).bold();
    let sep_style = Style::default().fg(t.ui.text_muted);

    let mut spans = vec![Span::raw(" ")];
    if max_width > badge_width + 4 {
        let base_budget = max_width - badge_width;
        spans.push(Span::styled(
            truncate_with_ellipsis(&base, base_budget),
            base_style,
        ));
        for (label, color) in badges {
            spans.push(Span::styled(" · ", sep_style));
            spans.push(Span::styled(label, Style::default().fg(color).bold()));
        }
    } else {
        let mut full = base;
        for (label, _) in badges {
            full.push_str(" · ");
            full.push_str(label);
        }
        spans.push(Span::styled(
            truncate_with_ellipsis(&full, max_width),
            base_style,
        ));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn render_reply_placeholder(frame: &mut Frame, area: Rect, editable_state: Option<CommentState>) {
    if area.height < 3 || area.width < 8 {
        return;
    }

    let t = theme::get();
    let border_style = Style::default().fg(t.ui.border);
    let row_bg = Style::default().bg(t.ui.bg);
    let border_width = area.width.saturating_sub(6) as usize;
    let inner_width = area.width.saturating_sub(7) as usize;

    let label = match editable_state {
        Some(CommentState::Draft) => "Continue draft... (i / enter)",
        Some(CommentState::Queued) => "Edit queued comment... (i / enter)",
        None | Some(CommentState::Sent) => "Reply... (i / enter)",
    };
    let placeholder = truncate_with_ellipsis(label, inner_width);
    let pad = inner_width.saturating_sub(Span::raw(&placeholder).width());

    let lines = vec![
        Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("┌{}┐", "─".repeat(border_width)), border_style),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("│ ", border_style),
            Span::styled(placeholder, Style::default().fg(t.ui.text_muted).italic()),
            Span::raw(" ".repeat(pad)),
            Span::styled("│", border_style),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("└{}┘", "─".repeat(border_width)), border_style),
        ]),
    ];

    frame.render_widget(Paragraph::new(lines).style(row_bg), area);
}
