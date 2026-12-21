use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    prelude::*,
    widgets::{Clear, Paragraph},
};
use ratatui_textarea::TextArea;

use super::text::normalize_multiline_paste;
use super::theme;
use crate::review::{AnnotationTarget, Comment, Thread};

pub enum AnnotationEditorResult {
    Continue,
    Send,
    Queue,
    Draft,
    Cancel,
    Delete,
}

const MIN_INNER_LINES: usize = 3;

/// Inline comment editor rendered either in the diff stream below the anchored lines
/// (or top of file for file-level threads) or docked at the bottom of `ThreadView`.
pub struct AnnotationEditor {
    textarea: TextArea<'static>,
    pub filename: String,
    pub target: AnnotationTarget,
    pub thread_id: Option<String>,
    pub comment_id: Option<String>,
    editing_queued: bool,
}

fn cursor_style_for_theme(t: &theme::Theme) -> Style {
    if t.ui.text_primary == Color::Reset {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().bg(t.ui.text_primary).fg(t.canvas_color())
    }
}

fn configure_textarea_theme(textarea: &mut TextArea<'_>) {
    let t = theme::get();
    textarea.set_style(Style::default().fg(t.ui.text_primary).bg(t.ui.bg));
    textarea.set_cursor_line_style(Style::default());
    textarea.set_cursor_style(cursor_style_for_theme(t));
    textarea.set_selection_style(Style::default().bg(t.ui.selection_bg));
}

impl AnnotationEditor {
    pub fn new(filename: String, target: AnnotationTarget) -> Self {
        let mut textarea = TextArea::default();
        configure_textarea_theme(&mut textarea);

        Self {
            textarea,
            filename,
            target,
            thread_id: None,
            comment_id: None,
            editing_queued: false,
        }
    }

    fn reply_to(thread: &Thread) -> Self {
        let mut editor = Self::new(thread.filename.clone(), thread.target.clone());
        editor.thread_id = Some(thread.id.clone());
        editor
    }

    pub fn for_thread(thread: &Thread) -> Self {
        match thread.editable_comment() {
            Some(comment) => Self::edit_comment(thread, comment),
            None => Self::reply_to(thread),
        }
    }

    fn edit_comment(thread: &Thread, comment: &Comment) -> Self {
        let mut editor = Self::reply_to(thread);
        editor.comment_id = Some(comment.id.clone());
        editor.editing_queued = comment.is_queued();
        editor.textarea = TextArea::new(comment.body.lines().map(String::from).collect());
        configure_textarea_theme(&mut editor.textarea);

        editor
            .textarea
            .move_cursor(ratatui_textarea::CursorMove::Bottom);
        editor
            .textarea
            .move_cursor(ratatui_textarea::CursorMove::End);

        editor
    }

    pub fn content(&self) -> String {
        self.textarea.lines().join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.content().trim().is_empty()
    }

    fn finish(&self, saved: AnnotationEditorResult) -> AnnotationEditorResult {
        if !self.is_empty() {
            saved
        } else if self.comment_id.is_some() {
            AnnotationEditorResult::Delete
        } else {
            AnnotationEditorResult::Cancel
        }
    }

    pub fn dismiss(&self) -> AnnotationEditorResult {
        if self.editing_queued {
            AnnotationEditorResult::Cancel
        } else {
            self.finish(AnnotationEditorResult::Draft)
        }
    }

    pub fn desired_height(&self) -> usize {
        let content_lines = self.textarea.lines().len().max(1);
        content_lines.max(MIN_INNER_LINES) + 2 + 1
    }

    pub fn insert_paste(&mut self, text: &str) -> bool {
        let normalized = normalize_multiline_paste(text);
        if normalized.is_empty() {
            return false;
        }
        let mut lines = normalized.split('\n');
        if let Some(first) = lines.next() {
            self.textarea.insert_str(first);
        }
        for line in lines {
            self.textarea.insert_newline();
            self.textarea.insert_str(line);
        }
        true
    }

    pub fn handle_input(&mut self, key: KeyEvent) -> AnnotationEditorResult {
        match key.code {
            KeyCode::Esc => self.dismiss(),

            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                AnnotationEditorResult::Cancel
            }

            // Ctrl+S queues too, for terminals that do not report Alt+Enter.
            KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.finish(AnnotationEditorResult::Queue)
            }

            KeyCode::Enter => {
                if key.modifiers.contains(KeyModifiers::ALT) {
                    self.finish(AnnotationEditorResult::Queue)
                } else if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.textarea.insert_char('\n');
                    AnnotationEditorResult::Continue
                } else if key.modifiers.contains(KeyModifiers::CONTROL) {
                    // Unbound so Ctrl+Enter cannot accidentally send a comment.
                    AnnotationEditorResult::Continue
                } else {
                    self.finish(AnnotationEditorResult::Send)
                }
            }

            KeyCode::Char('j') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.textarea.insert_char('\n');
                AnnotationEditorResult::Continue
            }

            KeyCode::Backspace if key.modifiers.contains(KeyModifiers::SUPER) => {
                self.textarea.delete_line_by_head();
                AnnotationEditorResult::Continue
            }

            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.textarea.delete_line_by_head();
                AnnotationEditorResult::Continue
            }

            _ => {
                self.textarea.input(key);
                AnnotationEditorResult::Continue
            }
        }
    }

    pub fn render_inline(
        &self,
        frame: &mut Frame,
        area: Rect,
        accent: Color,
        bg: Color,
        has_gutter: bool,
    ) {
        if area.height < 4 || area.width < 5 {
            return;
        }

        let t = theme::get();
        let border_style = Style::default().fg(accent);
        let gutter_style = Style::default().fg(t.ui.accent);
        let row_bg = Style::default().bg(bg);

        frame.render_widget(Clear, area);

        let box_height = area.height - 1;
        let border_width = area.width.saturating_sub(3) as usize;
        let gutter_bar = if has_gutter { "▎" } else { " " };

        let horizontal_rule = |left: char, right: char| {
            Line::from(vec![
                Span::styled(gutter_bar, gutter_style),
                Span::styled(
                    format!("{left}{}{right}", "─".repeat(border_width)),
                    border_style,
                ),
            ])
        };

        frame.render_widget(
            Paragraph::new(horizontal_rule('┌', '┐')).style(row_bg),
            Rect::new(area.x, area.y, area.width, 1),
        );

        let middle_rows = box_height.saturating_sub(2);
        for row in 0..middle_rows {
            let y = area.y + 1 + row;
            let prefix = Line::from(vec![
                Span::styled(gutter_bar, gutter_style),
                Span::styled("│ ", border_style),
            ]);
            frame.render_widget(
                Paragraph::new(prefix).style(row_bg),
                Rect::new(area.x, y, 3, 1),
            );
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled("│", border_style))).style(row_bg),
                Rect::new(area.x + area.width - 1, y, 1, 1),
            );
        }

        let inner_w = area.width.saturating_sub(4);
        if inner_w > 0 && middle_rows > 0 {
            let inner = Rect::new(area.x + 3, area.y + 1, inner_w, middle_rows);
            frame.render_widget(Clear, inner);
            frame.render_widget(Paragraph::new("").style(row_bg), inner);
            frame.render_widget(&self.textarea, inner);
        }

        frame.render_widget(
            Paragraph::new(horizontal_rule('└', '┘')).style(row_bg),
            Rect::new(area.x, area.y + box_height - 1, area.width, 1),
        );

        let key_style = Style::default().fg(t.ui.text_secondary);
        let label_style = Style::default().fg(t.ui.text_muted);
        let dismiss_result = self.dismiss();
        let esc_label = match dismiss_result {
            AnnotationEditorResult::Draft => " draft",
            AnnotationEditorResult::Delete => " delete",
            _ => " cancel",
        };
        let mut hint_spans = vec![
            Span::styled("Enter", key_style),
            Span::styled(" send", label_style),
            Span::styled(" · ", label_style),
            Span::styled("Alt+Enter", key_style),
            Span::styled(" queue", label_style),
            Span::styled(" · ", label_style),
            Span::styled("Esc", key_style),
            Span::styled(esc_label, label_style),
        ];
        if matches!(dismiss_result, AnnotationEditorResult::Draft) && area.width >= 56 {
            hint_spans.push(Span::styled(" · ", label_style));
            hint_spans.push(Span::styled("^C", key_style));
            hint_spans.push(Span::styled(" discard", label_style));
        }
        hint_spans.push(Span::styled(" ", row_bg));
        let hint = Line::from(hint_spans).alignment(Alignment::Right);
        frame.render_widget(
            Paragraph::new(hint).style(row_bg),
            Rect::new(area.x, area.y + area.height - 1, area.width, 1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor_with(text: &str) -> AnnotationEditor {
        let mut editor = AnnotationEditor::new("a.rs".to_string(), AnnotationTarget::File);
        for character in text.chars() {
            editor.handle_input(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        editor
    }

    fn press(
        editor: &mut AnnotationEditor,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> &'static str {
        match editor.handle_input(KeyEvent::new(code, modifiers)) {
            AnnotationEditorResult::Continue => "continue",
            AnnotationEditorResult::Send => "send",
            AnnotationEditorResult::Queue => "queue",
            AnnotationEditorResult::Draft => "draft",
            AnnotationEditorResult::Cancel => "cancel",
            AnnotationEditorResult::Delete => "delete",
        }
    }

    #[test]
    fn test_enter_sends_and_alt_enter_or_ctrl_s_queue_unless_the_comment_is_empty() {
        let mut editor = editor_with("note");

        assert_eq!(
            press(&mut editor, KeyCode::Enter, KeyModifiers::NONE),
            "send"
        );
        assert_eq!(
            press(&mut editor, KeyCode::Enter, KeyModifiers::ALT),
            "queue"
        );
        assert_eq!(
            press(&mut editor, KeyCode::Char('s'), KeyModifiers::CONTROL),
            "queue"
        );

        let mut empty_editor = editor_with("  ");

        assert_eq!(
            press(&mut empty_editor, KeyCode::Enter, KeyModifiers::NONE),
            "cancel"
        );
        assert_eq!(
            press(&mut empty_editor, KeyCode::Enter, KeyModifiers::ALT),
            "cancel"
        );
    }

    #[test]
    fn test_shift_enter_and_ctrl_j_insert_a_newline_and_ctrl_enter_does_nothing() {
        let mut editor = editor_with("a");

        assert_eq!(
            press(&mut editor, KeyCode::Enter, KeyModifiers::SHIFT),
            "continue"
        );
        assert_eq!(
            press(&mut editor, KeyCode::Char('j'), KeyModifiers::CONTROL),
            "continue"
        );
        assert_eq!(editor.content(), "a\n\n");

        assert_eq!(
            press(&mut editor, KeyCode::Enter, KeyModifiers::CONTROL),
            "continue"
        );
        assert_eq!(editor.content(), "a\n\n");
    }

    #[test]
    fn test_render_inline_uses_theme_foreground_background_and_selection_colors() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let t = theme::get();
        let mut editor = editor_with("abc");
        editor.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        editor.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));

        let mut terminal = Terminal::new(TestBackend::new(40, 6)).unwrap();
        terminal
            .draw(|frame| {
                editor.render_inline(frame, frame.area(), t.ui.border_focused, t.ui.bg, false);
            })
            .unwrap();
        let buf = terminal.backend().buffer();

        let cell_a = buf.cell((3, 1)).unwrap();
        assert_eq!(cell_a.symbol(), "a");
        assert_eq!(cell_a.fg, t.ui.text_primary);
        assert_eq!(cell_a.bg, t.ui.bg);

        let cell_c = buf.cell((5, 1)).unwrap();
        assert_eq!(cell_c.symbol(), "c");
        assert_eq!(cell_c.fg, t.ui.text_primary);
        assert_eq!(cell_c.bg, t.ui.selection_bg);
    }

    #[test]
    fn test_cursor_style_uses_reversed_for_reset_text_and_explicit_colors_otherwise() {
        for default_theme in [theme::Theme::dark(), theme::Theme::light()] {
            let cursor = cursor_style_for_theme(&default_theme);
            assert!(cursor.add_modifier.contains(Modifier::REVERSED));
            assert_eq!(cursor.bg, None);
        }

        for lumiere_theme in [theme::Theme::lumiere_dark(), theme::Theme::lumiere_light()] {
            let cursor = cursor_style_for_theme(&lumiere_theme);
            assert_eq!(cursor.bg, Some(lumiere_theme.ui.text_primary));
            assert_eq!(cursor.fg, Some(lumiere_theme.canvas_color()));
        }
    }

    #[test]
    fn test_esc_saves_draft_for_new_and_draft_comments_but_reverts_queued_edits() {
        use crate::review::CommentState;
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let mut new_empty = editor_with("   ");
        assert_eq!(
            press(&mut new_empty, KeyCode::Esc, KeyModifiers::NONE),
            "cancel"
        );

        let mut new_text = editor_with("half thought");
        assert_eq!(
            press(&mut new_text, KeyCode::Esc, KeyModifiers::NONE),
            "draft"
        );
        assert_eq!(
            press(&mut new_text, KeyCode::Char('c'), KeyModifiers::CONTROL),
            "cancel"
        );

        let draft_thread = Thread::new(
            "a.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::human("wip".to_string(), CommentState::Draft),
        );
        let mut editing_draft = AnnotationEditor::for_thread(&draft_thread);
        assert_eq!(
            press(&mut editing_draft, KeyCode::Esc, KeyModifiers::NONE),
            "draft"
        );
        assert_eq!(
            press(
                &mut editing_draft,
                KeyCode::Char('c'),
                KeyModifiers::CONTROL
            ),
            "cancel"
        );
        editing_draft.handle_input(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(
            press(&mut editing_draft, KeyCode::Esc, KeyModifiers::NONE),
            "delete"
        );

        let queued_thread = Thread::new(
            "a.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::human("queued body".to_string(), CommentState::Queued),
        );
        let mut editing_queued = AnnotationEditor::for_thread(&queued_thread);
        editing_queued.handle_input(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
        assert_eq!(
            press(&mut editing_queued, KeyCode::Esc, KeyModifiers::NONE),
            "cancel"
        );
        assert_eq!(
            press(&mut editing_queued, KeyCode::Enter, KeyModifiers::ALT),
            "queue"
        );

        let render_hint = |editor: &AnnotationEditor, width: u16| -> String {
            let t = theme::get();
            let mut terminal = Terminal::new(TestBackend::new(width, 6)).unwrap();
            terminal
                .draw(|frame| {
                    editor.render_inline(frame, frame.area(), t.ui.border_focused, t.ui.bg, false);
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
        assert!(render_hint(&new_text, 60).contains("Esc draft · ^C discard"));
        assert!(render_hint(&editing_draft, 60).contains("Esc delete"));
        assert!(render_hint(&editing_queued, 60).contains("Esc cancel"));
    }

    #[test]
    fn test_insert_paste_splits_existing_line_at_cursor_without_submitting() {
        let mut editor = editor_with("start end");
        for _ in 0..3 {
            editor.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        }
        assert!(editor.insert_paste("line 1\r\nline 2\r\t"));
        assert_eq!(editor.content(), "start line 1\nline 2\n\tend");
        assert!(!editor.insert_paste("\x1b\x00"));
        assert_eq!(editor.content(), "start line 1\nline 2\n\tend");
    }
}
