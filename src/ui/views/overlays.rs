use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use ratatui::{
    prelude::*,
    widgets::{Clear, Paragraph},
};

use crate::diff::{DiffLine, DiffSide};
use crate::review::{AnnotationTarget, Author, Comment, CommentState, Thread};
use crate::ui::coordinates::ThreadHitRect;
use crate::ui::editor::AnnotationEditor;
use crate::ui::markdown::render_markdown;
use crate::ui::text::{str_width, truncate_spans, truncate_with_ellipsis};
use crate::ui::theme;

pub fn render_comment_rows(
    comment: &Comment,
    filename: &str,
    width: usize,
    tab_width: usize,
    t: &theme::Theme,
) -> Vec<Vec<Span<'static>>> {
    let width = width.max(1);
    let name_color = match comment.author {
        Author::Human => t.ui.accent,
        Author::Agent => t.agent_color(&comment.author_name),
    };
    let body_color = t.ui.text_primary;
    let muted = Style::default().fg(t.ui.text_muted);
    let time_suffix = format!(" · {}", comment.format_time());
    let state_suffix = match comment.state {
        CommentState::Draft => Some((" · draft", Style::default().fg(t.ui.text_muted).italic())),
        CommentState::Queued => Some((" · queued", Style::default().fg(t.ui.modified))),
        CommentState::Sent => None,
    };
    let suffix_width =
        str_width(&time_suffix) + state_suffix.map_or(0, |(label, _)| str_width(label));
    let name = truncate_with_ellipsis(&comment.author_name, width.saturating_sub(suffix_width));
    let mut header = vec![
        Span::styled(name, Style::default().fg(name_color).bold()),
        Span::styled(time_suffix, muted),
    ];
    if let Some((label, style)) = state_suffix {
        header.push(Span::styled(label, style));
    }

    let mut rows = vec![truncate_spans(&header, width)];
    rows.extend(render_markdown(
        &comment.body,
        width,
        body_color,
        filename,
        tab_width,
        t,
    ));
    rows
}

pub enum OverlaySlot<'c, 'a, 'e> {
    Saved {
        thread: &'a Thread,
        rows: &'c [Line<'static>],
        focused: bool,
    },
    Editor(&'e AnnotationEditor<'e>),
}

impl OverlaySlot<'_, '_, '_> {
    pub fn height(&self) -> usize {
        match self {
            Self::Saved { rows, .. } => rows.len(),
            Self::Editor(e) => e.desired_height(),
        }
    }

    pub fn target(&self) -> &AnnotationTarget {
        match self {
            Self::Saved { thread, .. } => &thread.target,
            Self::Editor(e) => &e.target,
        }
    }

    pub fn is_focused(&self) -> bool {
        match self {
            Self::Saved { focused, .. } => *focused,
            Self::Editor(_) => true,
        }
    }
}

pub struct FileOverlayCtx<'a> {
    pub filename: &'a str,
    pub visible_height: usize,
    pub tab_width: usize,
    pub max_inline_rows: usize,
    pub focused_thread_id: Option<&'a str>,
    pub theme: &'a theme::Theme,
}

#[derive(Default)]
pub struct FileOverlaySlots<'c, 'a, 'e> {
    pub file_slots: Vec<OverlaySlot<'c, 'a, 'e>>,
    pub line_slots: Vec<OverlaySlot<'c, 'a, 'e>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ThreadRenderKey {
    rows_width: usize,
    max_rows: usize,
    tab_width: usize,
    focused: bool,
    resolved: bool,
    outdated: bool,
    comments_len: usize,
    content_hash: u64,
}

impl ThreadRenderKey {
    fn for_thread(
        thread: &Thread,
        edited_comment: Option<&str>,
        rows_width: usize,
        max_rows: usize,
        tab_width: usize,
        focused: bool,
    ) -> Self {
        let mut hasher = DefaultHasher::new();
        edited_comment.hash(&mut hasher);
        for comment in &thread.comments {
            comment.id.hash(&mut hasher);
            std::mem::discriminant(&comment.author).hash(&mut hasher);
            comment.author_name.hash(&mut hasher);
            comment.body.hash(&mut hasher);
            comment.created_at.hash(&mut hasher);
            std::mem::discriminant(&comment.state).hash(&mut hasher);
        }
        Self {
            rows_width,
            max_rows,
            tab_width,
            focused,
            resolved: thread.resolved,
            outdated: thread.outdated,
            comments_len: thread.comments.len(),
            content_hash: hasher.finish(),
        }
    }
}

struct CachedThreadRows {
    key: ThreadRenderKey,
    rows: Vec<Line<'static>>,
}

/// Caches rendered inline thread boxes for the active file so `DiffViewport` and
/// `render_diff` share one Markdown/Tree-sitter pass across frames.
#[derive(Default)]
pub struct OverlayCache {
    filename: String,
    entries: HashMap<String, CachedThreadRows>,
    #[cfg(test)]
    render_count: usize,
}

impl OverlayCache {
    #[cfg(test)]
    pub fn render_count(&self) -> usize {
        self.render_count
    }

    pub fn build_file_slots<'c, 'a, 'e>(
        &'c mut self,
        threads: &'a [Thread],
        editor: Option<&'e AnnotationEditor<'e>>,
        ctx: &FileOverlayCtx<'_>,
        width_for: &dyn Fn(&AnnotationTarget) -> u16,
    ) -> FileOverlaySlots<'c, 'a, 'e> {
        let has_file_threads = threads.iter().any(|t| t.filename == ctx.filename);
        let has_file_editor = editor.is_some_and(|e| e.filename == ctx.filename);
        if !has_file_threads && !has_file_editor {
            if !self.entries.is_empty() {
                self.entries.clear();
            }
            return FileOverlaySlots::default();
        }

        if self.filename != ctx.filename {
            self.filename.clear();
            self.filename.push_str(ctx.filename);
            self.entries.clear();
        }

        let open_file_threads = threads
            .iter()
            .filter(|t| {
                t.filename == ctx.filename
                    && matches!(t.target, AnnotationTarget::File)
                    && !t.resolved
            })
            .count()
            .max(1);

        let file_thread_count =
            self.refresh_file_entries(threads, editor, ctx, open_file_threads, width_for);

        if self.entries.len() > file_thread_count {
            self.entries.retain(|id, _| {
                threads
                    .iter()
                    .any(|t| t.filename == ctx.filename && t.id == *id)
            });
        }

        FileOverlaySlots {
            file_slots: self.collect_level_slots(threads, editor, ctx, true),
            line_slots: self.collect_level_slots(threads, editor, ctx, false),
        }
    }

    fn refresh_file_entries(
        &mut self,
        threads: &[Thread],
        editor: Option<&AnnotationEditor<'_>>,
        ctx: &FileOverlayCtx<'_>,
        open_file_threads: usize,
        width_for: &dyn Fn(&AnnotationTarget) -> u16,
    ) -> usize {
        let mut file_thread_count = 0usize;
        for thread in threads.iter().filter(|t| t.filename == ctx.filename) {
            file_thread_count += 1;
            let file_level = matches!(thread.target, AnnotationTarget::File);
            let editor_in_thread = editor.filter(|e| {
                e.filename == ctx.filename
                    && matches!(e.target, AnnotationTarget::File) == file_level
                    && e.thread_id.as_deref() == Some(thread.id.as_str())
            });
            let edited_comment = editor_in_thread.and_then(|e| e.comment_id.as_deref());
            let rows_width = width_for(&thread.target).saturating_sub(1) as usize;
            let max_rows = inline_thread_max_rows(
                ctx.visible_height,
                file_level,
                open_file_threads,
                editor_in_thread.map(AnnotationEditor::desired_height),
                ctx.max_inline_rows,
            );
            let focused = ctx.focused_thread_id == Some(thread.id.as_str());
            let key = ThreadRenderKey::for_thread(
                thread,
                edited_comment,
                rows_width,
                max_rows,
                ctx.tab_width,
                focused,
            );
            let needs_rebuild = self
                .entries
                .get(&thread.id)
                .is_none_or(|cached| cached.key != key);
            if needs_rebuild {
                let rows = thread_rows(
                    thread,
                    edited_comment,
                    rows_width,
                    max_rows,
                    ctx.tab_width,
                    focused,
                    ctx.theme,
                );
                #[cfg(test)]
                {
                    self.render_count += 1;
                }
                self.entries
                    .insert(thread.id.clone(), CachedThreadRows { key, rows });
            }
        }
        file_thread_count
    }

    fn collect_level_slots<'c, 'a, 'e>(
        &'c self,
        threads: &'a [Thread],
        editor: Option<&'e AnnotationEditor<'e>>,
        ctx: &FileOverlayCtx<'_>,
        file_level: bool,
    ) -> Vec<OverlaySlot<'c, 'a, 'e>> {
        let is_wanted_level =
            |target: &AnnotationTarget| matches!(target, AnnotationTarget::File) == file_level;
        let mut editor =
            editor.filter(|e| e.filename == ctx.filename && is_wanted_level(&e.target));
        let mut slots = Vec::new();

        for thread in threads
            .iter()
            .filter(|thread| thread.filename == ctx.filename && is_wanted_level(&thread.target))
        {
            let editor_in_thread = editor.filter(|e| e.thread_id.as_deref() == Some(&thread.id));
            let focused = ctx.focused_thread_id == Some(thread.id.as_str());
            if let Some(cached) = self.entries.get(&thread.id) {
                if !cached.rows.is_empty() {
                    slots.push(OverlaySlot::Saved {
                        thread,
                        rows: &cached.rows,
                        focused,
                    });
                }
            }
            if let Some(e) = editor_in_thread {
                slots.push(OverlaySlot::Editor(e));
                editor = None;
            }
        }
        if let Some(e) = editor {
            slots.push(OverlaySlot::Editor(e));
        }
        slots
    }
}

fn inline_thread_max_rows(
    visible_height: usize,
    file_level: bool,
    open_file_threads: usize,
    editor_height: Option<usize>,
    max_inline_rows: usize,
) -> usize {
    let max_rows = max_inline_rows.max(3);
    let viewport_cap = if file_level {
        (visible_height * 40 / 100 / open_file_threads.max(1)).max(6)
    } else {
        (visible_height * 60 / 100).max(6)
    }
    .min(visible_height);

    match editor_height {
        Some(editor_h) => {
            let remaining_screen = visible_height.saturating_sub(editor_h);
            let floor = 4.min(max_rows);
            viewport_cap
                .saturating_sub(editor_h)
                .clamp(floor, max_rows)
                .min(remaining_screen)
                .max(3)
        }
        None => viewport_cap.clamp(3, max_rows),
    }
}

fn truncation_indicator_row(
    count: usize,
    singular_label: &str,
    text_width: usize,
    t: &theme::Theme,
) -> Vec<Span<'static>> {
    let suffix = if count == 1 { "" } else { "s" };
    let with_hint = format!("⋯ {count} {singular_label}{suffix} (enter to view)");
    let text = if Span::raw(&with_hint).width() <= text_width {
        with_hint
    } else {
        let short = format!("⋯ {count} {singular_label}{suffix}");
        truncate_with_ellipsis(&short, text_width)
    };
    vec![Span::styled(
        text,
        Style::default().fg(t.ui.text_muted).italic(),
    )]
}

fn append_truncated_comment_rows(
    rows: &mut Vec<Line<'static>>,
    rendered_comments: &[Vec<Vec<Span<'static>>>],
    max_inner: usize,
    text_width: usize,
    t: &theme::Theme,
    boxed: &impl Fn(Vec<Span<'static>>) -> Line<'static>,
) {
    let budget_for_whole = max_inner.saturating_sub(1);
    let mut kept_from_end = 0usize;
    let mut used = 0usize;
    for comment_rows in rendered_comments.iter().rev() {
        if used + comment_rows.len() <= budget_for_whole {
            used += comment_rows.len();
            kept_from_end += 1;
        } else {
            break;
        }
    }

    if kept_from_end > 0 {
        let hidden_comments = rendered_comments.len() - kept_from_end;
        rows.push(boxed(truncation_indicator_row(
            hidden_comments,
            "earlier comment",
            text_width,
            t,
        )));
        for comment_rows in &rendered_comments[hidden_comments..] {
            for row in comment_rows {
                rows.push(boxed(row.clone()));
            }
        }
    } else if let Some(last) = rendered_comments.last() {
        let hidden_comments = rendered_comments.len().saturating_sub(1);
        let mut remaining = max_inner;
        if hidden_comments > 0 && remaining > 0 {
            rows.push(boxed(truncation_indicator_row(
                hidden_comments,
                "earlier comment",
                text_width,
                t,
            )));
            remaining -= 1;
        }
        if remaining > 0 {
            let keep = remaining.saturating_sub(1).min(last.len());
            let hidden_lines = last.len().saturating_sub(keep);
            for row in &last[..keep] {
                rows.push(boxed(row.clone()));
            }
            if hidden_lines > 0 {
                rows.push(boxed(truncation_indicator_row(
                    hidden_lines,
                    "more line",
                    text_width,
                    t,
                )));
            }
        }
    }
}

fn thread_rows(
    thread: &Thread,
    edited_comment: Option<&str>,
    width: usize,
    max_rows: usize,
    tab_width: usize,
    focused: bool,
    t: &theme::Theme,
) -> Vec<Line<'static>> {
    let comments: Vec<_> = thread
        .comments
        .iter()
        .filter(|comment| Some(comment.id.as_str()) != edited_comment)
        .collect();
    let Some(first_comment) = comments.first() else {
        return Vec::new();
    };
    let resolved_style = if focused {
        Style::default()
            .fg(t.ui.text_secondary)
            .bg(t.ui.selection_bg)
    } else {
        Style::default().fg(t.ui.text_muted)
    };

    if thread.resolved {
        let summary = format!(
            " ✓ resolved · {}: {}",
            first_comment.author_name,
            first_comment.body.lines().next().unwrap_or_default()
        );
        let summary = truncate_with_ellipsis(&summary, width);
        let pad = width.saturating_sub(Span::raw(&summary).width());
        return vec![Line::from(Span::styled(
            format!("{summary}{}", " ".repeat(pad)),
            resolved_style,
        ))];
    }

    let border = Style::default().fg(if focused { t.ui.accent } else { t.ui.border });
    let inner_width = width.saturating_sub(2);
    let text_width = inner_width.saturating_sub(1);
    let mut rows = Vec::new();

    let mut badges = Vec::new();
    if thread.outdated {
        badges.push("outdated");
    }
    if thread.awaiting_agent() {
        badges.push("awaiting agent");
    }
    let badge = if badges.is_empty() {
        String::new()
    } else {
        truncate_with_ellipsis(
            &format!(" {} ", badges.join(" · ")),
            inner_width.saturating_sub(1),
        )
    };
    let leading_dashes = usize::from(!badge.is_empty());
    let trailing_dashes = inner_width.saturating_sub(leading_dashes + Span::raw(&badge).width());
    rows.push(Line::from(vec![
        Span::styled(format!("┌{}", "─".repeat(leading_dashes)), border),
        Span::styled(badge, Style::default().fg(t.ui.modified)),
        Span::styled(format!("{}┐", "─".repeat(trailing_dashes)), border),
    ]));

    let boxed = |spans: Vec<Span<'static>>| {
        let used: usize = spans.iter().map(Span::width).sum();
        let mut row = vec![Span::styled("│ ", border)];
        row.extend(spans);
        row.push(Span::raw(" ".repeat(text_width.saturating_sub(used))));
        row.push(Span::styled("│", border));
        Line::from(row)
    };

    let rendered_comments: Vec<Vec<Vec<Span<'static>>>> = comments
        .iter()
        .map(|comment| render_comment_rows(comment, &thread.filename, text_width, tab_width, t))
        .collect();
    let total_inner: usize = rendered_comments.iter().map(Vec::len).sum();
    let max_inner = max_rows.saturating_sub(2).max(1);

    if total_inner <= max_inner {
        for comment_rows in rendered_comments {
            for row in comment_rows {
                rows.push(boxed(row));
            }
        }
    } else {
        append_truncated_comment_rows(
            &mut rows,
            &rendered_comments,
            max_inner,
            text_width,
            t,
            &boxed,
        );
    }

    rows.push(Line::from(Span::styled(
        format!("└{}┘", "─".repeat(inner_width)),
        border,
    )));
    rows
}

pub fn compute_target_index_ranges(
    slots: &[OverlaySlot],
    side_by_side: &[DiffLine],
) -> Vec<(usize, usize, DiffSide)> {
    let mut ranges = Vec::new();
    for slot in slots {
        let AnnotationTarget::LineRange {
            side,
            start_line,
            end_line,
        } = slot.target()
        else {
            continue;
        };
        let mut first_idx = None;
        let mut last_idx = None;
        for (idx, dl) in side_by_side.iter().enumerate() {
            if dl
                .line_number(*side)
                .is_some_and(|n| n >= *start_line && n <= *end_line)
            {
                first_idx.get_or_insert(idx);
                last_idx = Some(idx);
            }
        }
        if let (Some(first), Some(last)) = (first_idx, last_idx) {
            ranges.push((first, last, *side));
        }
    }
    ranges
}

pub fn is_in_ann_range(
    sbs_idx: usize,
    side: Option<DiffSide>,
    ranges: &[(usize, usize, DiffSide)],
) -> bool {
    ranges.iter().any(|(first, last, ann_side)| {
        sbs_idx >= *first && sbs_idx <= *last && side.is_none_or(|s| *ann_side == s)
    })
}

pub fn file_slots_height(slots: &[OverlaySlot]) -> usize {
    slots.iter().map(OverlaySlot::height).sum()
}

pub struct OverlayRenderTarget {
    pub x: u16,
    pub start_y: u16,
    pub width: u16,
    pub max_area: Rect,
    pub suppress_gutter: bool,
}

pub fn render_overlay_slot(
    frame: &mut Frame,
    line_pos: usize,
    slot: &OverlaySlot,
    target: &OverlayRenderTarget,
    t: &theme::Theme,
    annotation_rects: &mut Vec<ThreadHitRect>,
    editor_rect: &mut Option<Rect>,
) {
    let inner_bottom = target.max_area.y + target.max_area.height.saturating_sub(1);
    let screen_y = target.start_y + line_pos as u16;
    if screen_y >= inner_bottom {
        return;
    }
    let available = inner_bottom.saturating_sub(screen_y) as usize;
    if available == 0 {
        return;
    }
    let height = slot.height().min(available) as u16;
    let area = Rect::new(target.x, screen_y, target.width, height);
    let has_gutter =
        !target.suppress_gutter && matches!(slot.target(), AnnotationTarget::LineRange { .. });

    match slot {
        OverlaySlot::Saved {
            thread,
            rows,
            focused,
        } => {
            frame.render_widget(Clear, area);
            let (gutter, gutter_color) = if *focused && !target.suppress_gutter {
                ("▎", t.ui.accent)
            } else if has_gutter {
                ("▍", t.ui.accent_muted)
            } else {
                (" ", t.ui.accent_muted)
            };
            let lines: Vec<Line> = rows
                .iter()
                .take(available)
                .map(|row| {
                    let mut spans = vec![Span::styled(gutter, Style::default().fg(gutter_color))];
                    spans.extend(row.spans.iter().cloned());
                    Line::from(spans)
                })
                .collect();
            frame.render_widget(
                Paragraph::new(lines).style(Style::default().bg(t.ui.bg)),
                area,
            );
            annotation_rects.push(ThreadHitRect {
                thread_id: thread.id.clone(),
                area,
            });
        }
        OverlaySlot::Editor(editor) => {
            editor.render_inline(frame, area, t.ui.border_focused, t.ui.bg, has_gutter);
            *editor_rect = Some(area);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::{Comment, CommentState};

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn test_comment_header_uses_harness_color_for_agent_replies() {
        let t = theme::Theme::lumiere_dark();
        let comment = Comment::agent("looks good".to_string(), "agy".to_string());
        let rows = render_comment_rows(&comment, "src/a.rs", 40, 4, &t);
        assert_eq!(rows[0][0].content, "agy");
        assert_eq!(rows[0][0].style.fg, Some(t.agent_color("agy")));
        assert_ne!(rows[0][0].style.fg, Some(t.ui.added));
    }

    #[test]
    fn test_thread_rows_aligns_box_borders_for_markdown_comments() {
        let t = theme::get();
        let mut thread = Thread::new(
            "src/app.py".to_string(),
            AnnotationTarget::File,
            None,
            Comment::agent(
                "⚠️ Use `def foo()` and **bold** text:\n<details>\n<summary>More</summary>\n</details>\n```\ndef foo():\n    return \"🧑‍💻\"\n```"
                    .to_string(),
                "pi".to_string(),
            ),
        );
        let width = 30;
        let rows = thread_rows(&thread, None, width, 40, 4, false, t);
        assert!(rows.len() >= 7);
        for (idx, row) in rows.iter().enumerate() {
            assert_eq!(row.width(), width, "row {idx} misaligned");
            for span in &row.spans {
                assert!(!span.content.contains('\n') && !span.content.contains('\r'));
            }
        }

        thread.resolved = true;
        let resolved = thread_rows(&thread, None, width, 40, 4, false, t);
        assert_eq!(resolved.len(), 1);
    }

    #[test]
    fn test_thread_rows_tail_keeps_latest_comments_and_hides_earlier_ones() {
        let t = theme::get();
        let mut thread = Thread::new(
            "src/app.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::human("first comment".to_string(), CommentState::Sent),
        );
        thread.comments.push(Comment::agent(
            "second comment".to_string(),
            "pi".to_string(),
        ));
        thread.comments.push(Comment::human(
            "third comment".to_string(),
            CommentState::Sent,
        ));
        thread.comments.push(Comment::agent(
            "fourth comment".to_string(),
            "pi".to_string(),
        ));

        let width = 46;
        let rows = thread_rows(&thread, None, width, 7, 4, false, t);
        assert_eq!(rows.len(), 7);
        for (idx, row) in rows.iter().enumerate() {
            assert_eq!(row.width(), width, "row {idx} misaligned");
        }

        let texts: Vec<String> = rows.iter().map(line_text).collect();
        assert!(texts[1].contains("⋯ 2 earlier comments (enter to view)"));
        let all = texts.join("\n");
        assert!(!all.contains("first comment"));
        assert!(!all.contains("second comment"));
        assert!(all.contains("third comment"));
        assert!(all.contains("fourth comment"));
        assert!(texts.last().unwrap().starts_with('└'));
    }

    #[test]
    fn test_thread_rows_single_long_comment_keeps_top_and_marks_more_lines() {
        let t = theme::get();
        let long_body: String = (1..=15)
            .map(|n| format!("line {n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut thread = Thread::new(
            "src/app.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::agent(long_body, "pi".to_string()),
        );

        let width = 46;
        let single = thread_rows(&thread, None, width, 8, 4, false, t);
        assert_eq!(single.len(), 8);
        let single_texts: Vec<String> = single.iter().map(line_text).collect();
        assert!(!single_texts.join("\n").contains("earlier comment"));
        assert!(single_texts[1].contains("pi"));
        assert!(single_texts[2].contains("line 01"));
        assert!(single_texts[5].contains("line 04"));
        assert!(single_texts[6].contains("⋯ 11 more lines (enter to view)"));

        thread.comments.insert(
            0,
            Comment::human("short opener".to_string(), CommentState::Sent),
        );
        let multi = thread_rows(&thread, None, width, 8, 4, false, t);
        assert_eq!(multi.len(), 8);
        let multi_texts: Vec<String> = multi.iter().map(line_text).collect();
        assert!(multi_texts[1].contains("⋯ 1 earlier comment (enter to view)"));
        assert!(multi_texts[6].contains("⋯ 12 more lines (enter to view)"));
    }

    #[test]
    fn test_build_slots_reserves_height_for_editor_and_caps_file_threads() {
        use crate::diff::DEFAULT_MAX_INLINE_THREAD_ROWS;

        let t = theme::get();
        let mut thread = Thread::new(
            "src/app.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::agent("line\n".repeat(40), "pi".to_string()),
        );
        thread
            .comments
            .push(Comment::human("follow up".to_string(), CommentState::Sent));

        let width_for = |_: &AnnotationTarget| 50u16;
        let visible_height = 30;
        let ctx = FileOverlayCtx {
            filename: "src/app.rs",
            visible_height,
            tab_width: 4,
            max_inline_rows: DEFAULT_MAX_INLINE_THREAD_ROWS,
            focused_thread_id: None,
            theme: t,
        };
        let mut cache = OverlayCache::default();

        let mut threads = [thread];
        let without_editor = cache.build_file_slots(&threads, None, &ctx, &width_for);
        assert_eq!(without_editor.file_slots.len(), 1);
        assert!(without_editor.file_slots[0].height() <= DEFAULT_MAX_INLINE_THREAD_ROWS);
        assert_eq!(cache.render_count(), 1);

        // Identical inputs hit the cache; focus change and comment edits invalidate it.
        let _ = cache.build_file_slots(&threads, None, &ctx, &width_for);
        assert_eq!(cache.render_count(), 1);

        let focused_ctx = FileOverlayCtx {
            focused_thread_id: Some(&threads[0].id),
            ..ctx
        };
        let _ = cache.build_file_slots(&threads, None, &focused_ctx, &width_for);
        assert_eq!(cache.render_count(), 2);

        threads[0].comments[1].body = "edited follow up".to_string();
        let edited = cache.build_file_slots(&threads, None, &ctx, &width_for);
        let OverlaySlot::Saved { rows, .. } = &edited.file_slots[0] else {
            panic!("expected saved thread slot");
        };
        assert!(rows
            .iter()
            .map(line_text)
            .any(|l| l.contains("edited follow up")));
        assert_eq!(cache.render_count(), 3);

        let editor = AnnotationEditor::for_thread(&threads[0]);
        let with_editor = cache.build_file_slots(&threads, Some(&editor), &ctx, &width_for);
        assert_eq!(with_editor.file_slots.len(), 2);
        let combined: usize = with_editor.file_slots.iter().map(OverlaySlot::height).sum();
        assert!(combined <= visible_height * 40 / 100);
        assert_eq!(cache.render_count(), 4);

        let line_threads = [Thread::new(
            "src/app.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 1,
                end_line: 1,
            },
            None,
            Comment::agent("line\n".repeat(40), "pi".to_string()),
        )];
        let tall_ctx = FileOverlayCtx {
            visible_height: 60,
            ..ctx
        };
        let tall = cache.build_file_slots(&line_threads, None, &tall_ctx, &width_for);
        assert_eq!(tall.line_slots.len(), 1);
        assert_eq!(tall.line_slots[0].height(), DEFAULT_MAX_INLINE_THREAD_ROWS);

        let custom_ctx = FileOverlayCtx {
            max_inline_rows: 16,
            ..tall_ctx
        };
        let custom = cache.build_file_slots(&line_threads, None, &custom_ctx, &width_for);
        assert_eq!(custom.line_slots[0].height(), 16);

        let small_ctx = FileOverlayCtx {
            visible_height: 8,
            ..tall_ctx
        };
        let small = cache.build_file_slots(&line_threads, None, &small_ctx, &width_for);
        assert!(small.line_slots[0].height() < DEFAULT_MAX_INLINE_THREAD_ROWS);
        assert!(small.line_slots[0].height() <= small_ctx.visible_height);
    }
}
