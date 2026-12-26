use ratatui::prelude::*;

use crate::diff::context::ContextLine;
use crate::diff::highlight::{highlight_line, HighlightedFile};
use crate::diff::{expand_tabs, ChangeType, DiffRows, DiffSide, HiddenLinesKind, InlineSegment};
use crate::search::LineSearchMatches;
use crate::ui::coordinates::{Selection, SelectionMode, VisualColumnSpan};
use crate::ui::text::expand_tabs_in_spans;
use crate::ui::theme;

const SELECTION_ALPHA: f32 = 0.32;

pub struct DiffLineStyle {
    pub old_bg: Option<Color>,
    pub old_gutter_bg: Option<Color>,
    pub old_gutter_fg: Option<Color>,
    pub new_bg: Option<Color>,
    pub new_gutter_bg: Option<Color>,
    pub new_gutter_fg: Option<Color>,
}

impl DiffLineStyle {
    pub fn for_change_type(change_type: ChangeType, bg: Color, t: &theme::Theme) -> Self {
        match change_type {
            ChangeType::Equal => Self {
                old_bg: Some(bg),
                old_gutter_bg: Some(bg),
                old_gutter_fg: Some(t.ui.line_number),
                new_bg: Some(bg),
                new_gutter_bg: Some(bg),
                new_gutter_fg: Some(t.ui.line_number),
            },
            ChangeType::Delete => Self {
                old_bg: Some(t.diff.deleted_bg),
                old_gutter_bg: Some(t.diff.deleted_gutter_bg),
                old_gutter_fg: Some(t.diff.deleted_gutter_fg),
                new_bg: None,
                new_gutter_bg: None,
                new_gutter_fg: None,
            },
            ChangeType::Insert => Self {
                old_bg: None,
                old_gutter_bg: None,
                old_gutter_fg: None,
                new_bg: Some(t.diff.added_bg),
                new_gutter_bg: Some(t.diff.added_gutter_bg),
                new_gutter_fg: Some(t.diff.added_gutter_fg),
            },
            ChangeType::Modified => Self {
                old_bg: Some(t.diff.deleted_bg),
                old_gutter_bg: Some(t.diff.deleted_gutter_bg),
                old_gutter_fg: Some(t.diff.deleted_gutter_fg),
                new_bg: Some(t.diff.added_bg),
                new_gutter_bg: Some(t.diff.added_gutter_bg),
                new_gutter_fg: Some(t.diff.added_gutter_fg),
            },
        }
    }
}

pub fn generate_stripe_pattern(width: usize) -> String {
    "╱".repeat(width)
}

pub fn pad_line_bg(mut spans: Vec<Span<'_>>, target_width: usize, bg: Color) -> Vec<Span<'_>> {
    let current: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    if current < target_width {
        spans.push(Span::styled(
            " ".repeat(target_width - current),
            Style::default().bg(bg),
        ));
    }
    spans
}

pub fn separator_line(label: &str, width: usize, t: &theme::Theme) -> Line<'static> {
    let text = format!("      {label}");
    let padding = width.saturating_sub(text.chars().count());
    Line::from(Span::styled(
        format!("{text}{}", " ".repeat(padding)),
        Style::default().fg(t.ui.text_muted).bg(t.diff.context_bg),
    ))
}

pub fn hidden_lines_label(hidden_lines: usize, kind: HiddenLinesKind) -> String {
    match kind {
        HiddenLinesKind::Unchanged => format!("⋯ {hidden_lines} unchanged lines"),
        HiddenLinesKind::Filtered if hidden_lines == 1 => {
            "⋯ 1 line hidden · z full file".to_string()
        }
        HiddenLinesKind::Filtered => format!("⋯ {hidden_lines} lines hidden · z full file"),
    }
}

pub fn top_line_position(rows: DiffRows<'_>, scroll: usize, side: DiffSide) -> usize {
    rows.iter()
        .skip(scroll)
        .find_map(|row| row.line_number(side))
        .map_or(0, |line| line - 1)
}

pub fn blank_diff_line(width: usize, bg: Color) -> Line<'static> {
    Line::from(vec![Span::styled(
        " ".repeat(width),
        Style::default().bg(bg),
    )])
}

pub fn render_context_lines(
    context: &[ContextLine],
    total_count: usize,
    lines: &mut Vec<Line<'static>>,
    filename: &str,
    highlighted: HighlightedFile<'_>,
    tab_width: usize,
) {
    render_context_lines_padded(
        context,
        total_count,
        "",
        lines,
        filename,
        highlighted,
        tab_width,
    );
}

pub fn render_unified_context_lines(
    context: &[ContextLine],
    lines: &mut Vec<Line<'static>>,
    filename: &str,
    highlighted: HighlightedFile<'_>,
    tab_width: usize,
) {
    render_context_lines_padded(
        context,
        context.len(),
        "      ",
        lines,
        filename,
        highlighted,
        tab_width,
    );
}

fn render_context_lines_padded(
    context: &[ContextLine],
    total_count: usize,
    leading_pad: &str,
    lines: &mut Vec<Line<'static>>,
    filename: &str,
    highlighted: HighlightedFile<'_>,
    tab_width: usize,
) {
    let t = theme::get();
    let context_bg = t.diff.context_bg;

    for i in 0..total_count {
        if let Some(cl) = context.get(i) {
            let prefix = format!("{leading_pad}{:4} ~ ", cl.line_number);
            let mut spans: Vec<Span<'static>> = vec![Span::styled(
                prefix,
                Style::default().fg(t.ui.line_number).bg(context_bg),
            )];
            let tokens = highlighted.line_tokens(cl.line_number);
            if tokens.is_empty() {
                let fallback = highlight_line(&cl.content, filename);
                spans.extend(t.render_line_spans(&fallback, Some(context_bg)));
            } else {
                spans.extend(expand_tabs_in_spans(
                    t.render_tokens(tokens, Some(context_bg)),
                    tab_width,
                ));
            }
            lines.push(Line::from(spans));
        } else {
            lines.push(Line::from(vec![Span::styled(
                format!("{leading_pad}     ~"),
                Style::default().fg(t.ui.line_number).bg(context_bg),
            )]));
        }
    }
}

pub fn segments_to_emphasis_ranges(segments: &[InlineSegment]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut pos = 0;
    for segment in segments {
        let len = segment.text.len();
        if segment.emphasized {
            ranges.push((pos, pos + len));
        }
        pos += len;
    }
    ranges
}

fn is_muted_color(color: Color) -> bool {
    match color {
        Color::Rgb(r, g, b) => {
            let luminance = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let saturation = if max == 0 {
                0
            } else {
                u32::from(max - min) * 100 / u32::from(max)
            };
            luminance < 140 || (luminance < 180 && saturation < 30)
        }
        Color::DarkGray | Color::Gray => true,
        _ => false,
    }
}

fn boost_muted_fg(fg: Color, default_text: Color) -> Color {
    if is_muted_color(fg) {
        default_text
    } else {
        fg
    }
}

pub struct LineHighlightParams<'a> {
    pub text: &'a str,
    pub filename: &'a str,
    pub line_bg: Option<Color>,
    pub word_emphasis: Option<(Color, &'a [(usize, usize)])>,
    pub search_matches: LineSearchMatches<'a>,
    pub highlighted: Option<HighlightedFile<'a>>,
    pub line_number: Option<usize>,
    pub tab_width: usize,
}

/// Applies syntax highlighting plus optional search matches and word-level diff emphasis
/// using UTF-8 char-boundary iteration.
pub fn highlight_diff_line(params: &LineHighlightParams<'_>) -> Vec<Span<'static>> {
    let t = theme::get();
    let cached_tokens = params
        .highlighted
        .zip(params.line_number)
        .map(|(hl, line_num)| hl.line_tokens(line_num))
        .filter(|tokens| !tokens.is_empty());
    let base_spans = match cached_tokens {
        Some(tokens) => t.render_tokens(tokens, params.line_bg),
        None => {
            let fallback = highlight_line(params.text, params.filename);
            t.render_line_spans(&fallback, params.line_bg)
        }
    };
    let base_spans = expand_tabs_in_spans(base_spans, params.tab_width);

    let emphasis = params
        .word_emphasis
        .filter(|(_, ranges)| !ranges.is_empty());
    if emphasis.is_none() && params.search_matches.is_empty() {
        return base_spans;
    }

    let mut result: Vec<Span<'static>> = Vec::new();
    let mut byte_pos = 0usize;

    for span in base_spans {
        let span_text = span.content.to_string();
        let span_byte_len = span_text.len();
        let char_indices: Vec<(usize, char)> = span_text.char_indices().collect();
        if char_indices.is_empty() {
            byte_pos += span_byte_len;
            continue;
        }

        let style_at = |global_pos: usize| -> Style {
            if let Some(is_current) = params.search_matches.match_at(global_pos) {
                let (fg, bg) = if is_current {
                    (t.ui.search_current_fg, t.ui.search_current_bg)
                } else {
                    (t.ui.search_match_fg, t.ui.search_match_bg)
                };
                return Style::default().fg(fg).bg(bg).bold();
            }
            if let Some((word_bg, ranges)) = emphasis {
                if ranges
                    .iter()
                    .any(|&(s, e)| global_pos >= s && global_pos < e)
                {
                    let original_fg = span.style.fg.unwrap_or(t.syntax.default_text);
                    let boosted_fg = boost_muted_fg(original_fg, t.syntax.default_text);
                    return span.style.fg(boosted_fg).bg(word_bg);
                }
            }
            span.style
        };

        let mut idx = 0;
        while idx < char_indices.len() {
            let run_start_byte = char_indices[idx].0;
            let run_style = style_at(byte_pos + run_start_byte);
            let mut run_end_idx = idx + 1;
            while run_end_idx < char_indices.len() {
                let next_style = style_at(byte_pos + char_indices[run_end_idx].0);
                if next_style != run_style {
                    break;
                }
                run_end_idx += 1;
            }
            let run_end_byte = if run_end_idx < char_indices.len() {
                char_indices[run_end_idx].0
            } else {
                span_byte_len
            };
            result.push(Span::styled(
                span_text[run_start_byte..run_end_byte].to_string(),
                run_style,
            ));
            idx = run_end_idx;
        }

        byte_pos += span_byte_len;
    }

    result
}

#[inline]
pub fn blend_with_selection(base: Color) -> Color {
    let t = theme::get();
    let base = if base == Color::Reset {
        t.canvas_color()
    } else {
        base
    };
    let tint = t.diff.selection_tint;
    match (base, tint) {
        (Color::Rgb(br, bg, bb), Color::Rgb(sr, sg, sb)) => {
            let r =
                (f32::from(br) * (1.0 - SELECTION_ALPHA) + f32::from(sr) * SELECTION_ALPHA) as u8;
            let g =
                (f32::from(bg) * (1.0 - SELECTION_ALPHA) + f32::from(sg) * SELECTION_ALPHA) as u8;
            let b =
                (f32::from(bb) * (1.0 - SELECTION_ALPHA) + f32::from(sb) * SELECTION_ALPHA) as u8;
            Color::Rgb(r, g, b)
        }
        _ => tint,
    }
}

#[inline]
pub fn get_selection_range_for_line(
    line_idx: usize,
    side: DiffSide,
    selection: &Selection,
) -> Option<(usize, usize)> {
    if !selection.is_active() || selection.side != Some(side) {
        return None;
    }
    let (start, end) = selection.normalized_range();
    if line_idx < start.line || line_idx > end.line {
        return None;
    }
    match selection.mode {
        SelectionMode::Line => Some((0, usize::MAX)),
        SelectionMode::Character => {
            if start.line == end.line {
                Some((start.column, end.column))
            } else if line_idx == start.line {
                Some((start.column, usize::MAX))
            } else if line_idx == end.line {
                Some((0, end.column))
            } else {
                Some((0, usize::MAX))
            }
        }
        SelectionMode::None => None,
    }
}

#[inline]
pub fn apply_selection_to_spans(
    spans: Vec<Span<'_>>,
    selection_range: Option<(usize, usize)>,
    default_bg: Color,
) -> Vec<Span<'_>> {
    let Some((sel_start, sel_end)) = selection_range else {
        return spans;
    };

    if sel_start == 0 && sel_end == usize::MAX {
        return spans
            .into_iter()
            .map(|span| {
                let bg = span.style.bg.unwrap_or(default_bg);
                Span::styled(span.content, span.style.bg(blend_with_selection(bg)))
            })
            .collect();
    }

    let mut result = Vec::with_capacity(spans.len() * 2);
    let mut col = 0usize;

    for span in spans {
        let text = span.content.to_string();
        let span_len = text.chars().count();
        let span_end = col + span_len;

        if span_end <= sel_start || col >= sel_end {
            result.push(Span::styled(text, span.style));
            col = span_end;
            continue;
        }

        let bg = span.style.bg.unwrap_or(default_bg);
        let selected_bg = blend_with_selection(bg);
        let chars: Vec<char> = text.chars().collect();

        if col < sel_start {
            let before: String = chars[..(sel_start - col)].iter().collect();
            result.push(Span::styled(before, span.style));
        }
        let sel_start_in_span = sel_start.saturating_sub(col);
        let sel_end_in_span = (sel_end - col).min(span_len);
        if sel_start_in_span < sel_end_in_span {
            let selected: String = chars[sel_start_in_span..sel_end_in_span].iter().collect();
            result.push(Span::styled(selected, span.style.bg(selected_bg)));
        }
        if sel_end < span_end {
            let after: String = chars[(sel_end - col)..].iter().collect();
            result.push(Span::styled(after, span.style));
        }

        col = span_end;
    }

    result
}

pub fn make_indicator_span(
    in_focused: bool,
    in_annotation: bool,
    line_selected: bool,
    bg: Color,
    focus_style: Style,
    annotation_style: Style,
) -> Span<'static> {
    let indicator = if in_focused {
        Span::styled("▎", focus_style)
    } else if in_annotation {
        Span::styled("▍", annotation_style)
    } else {
        Span::styled(" ", Style::default())
    };
    if line_selected {
        let ind_bg = indicator.style.bg.unwrap_or(bg);
        Span::styled(
            indicator.content,
            indicator.style.bg(blend_with_selection(ind_bg)),
        )
    } else {
        indicator
    }
}

fn diff_spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

fn styled_chars(spans: Vec<Span<'_>>) -> Vec<(char, Style)> {
    spans
        .into_iter()
        .flat_map(|span| {
            let style = span.style;
            span.content
                .to_string()
                .chars()
                .map(move |ch| (ch, style))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn chars_to_spans(chars: &[(char, Style)]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut iter = chars.iter();
    let Some(&(first_ch, first_style)) = iter.next() else {
        return spans;
    };

    let mut current_style = first_style;
    let mut buffer = String::from(first_ch);
    for &(ch, style) in iter {
        if style == current_style {
            buffer.push(ch);
        } else {
            spans.push(Span::styled(std::mem::take(&mut buffer), current_style));
            buffer.push(ch);
            current_style = style;
        }
    }
    spans.push(Span::styled(buffer, current_style));
    spans
}

fn wrap_break_step(
    len: usize,
    is_whitespace: impl Fn(usize) -> bool,
    max_width: usize,
) -> (usize, usize) {
    if len <= max_width {
        return (len, len);
    }

    let mut break_at = max_width;
    for idx in 1..=max_width.min(len.saturating_sub(1)) {
        if is_whitespace(idx) {
            break_at = idx;
        }
    }

    if break_at <= max_width && break_at < len && is_whitespace(break_at) {
        let mut next_start = break_at;
        while next_start < len && is_whitespace(next_start) {
            next_start += 1;
        }
        (break_at, next_start)
    } else {
        (max_width, max_width)
    }
}

fn wrap_break_len(chars: &[(char, Style)], max_width: usize) -> (usize, usize) {
    wrap_break_step(chars.len(), |idx| chars[idx].0.is_whitespace(), max_width)
}

pub fn wrapped_line_row_count(
    text: &str,
    tab_width: usize,
    prefix_width: usize,
    target_width: usize,
) -> usize {
    let content_width = target_width
        .saturating_sub(prefix_width)
        .saturating_sub(1)
        .max(1);
    let expanded = expand_tabs(text, tab_width);
    let chars: Vec<char> = expanded.chars().collect();
    if chars.len() <= content_width {
        return 1;
    }

    let indent = chars
        .iter()
        .take_while(|&&ch| ch == ' ')
        .count()
        .min(content_width.saturating_sub(1));
    let mut start = 0;
    let mut rows = 0;
    let mut first = true;
    while start < chars.len() {
        let available = if first {
            content_width
        } else {
            content_width.saturating_sub(indent).max(1)
        };
        let remaining = &chars[start..];
        let (_, next_start_delta) = wrap_break_step(
            remaining.len(),
            |idx| remaining[idx].is_whitespace(),
            available,
        );
        rows += 1;
        if next_start_delta == 0 {
            break;
        }
        start += next_start_delta;
        first = false;
    }
    rows.max(1)
}

pub fn push_wrapped_diff_line(
    lines: &mut Vec<Line<'static>>,
    prefix_spans: Vec<Span<'static>>,
    content_spans: Vec<Span<'static>>,
    target_width: usize,
    bg: Color,
    wrap: bool,
    mut wrap_spans: Option<&mut Vec<VisualColumnSpan>>,
) {
    if !wrap {
        let mut spans = prefix_spans;
        spans.extend(content_spans);
        lines.push(Line::from(pad_line_bg(spans, target_width, bg)));
        if let Some(spans_out) = wrap_spans {
            spans_out.push(VisualColumnSpan::default());
        }
        return;
    }

    let prefix_width = diff_spans_width(&prefix_spans);
    let content_width = target_width
        .saturating_sub(prefix_width)
        .saturating_sub(1)
        .max(1);
    let chars = styled_chars(content_spans);
    let blank_prefix: Vec<Span<'static>> = prefix_spans
        .iter()
        .filter_map(|span| {
            let width = span.content.chars().count();
            (width > 0).then(|| Span::styled(" ".repeat(width), span.style))
        })
        .collect();

    if chars.is_empty() {
        lines.push(Line::from(pad_line_bg(prefix_spans, target_width, bg)));
        if let Some(spans_out) = wrap_spans {
            spans_out.push(VisualColumnSpan {
                col_start: 0,
                continuation_indent: 0,
                char_len: 0,
            });
        }
        return;
    }

    let indent = chars
        .iter()
        .take_while(|(ch, _)| *ch == ' ')
        .count()
        .min(content_width.saturating_sub(1));
    let indent_span =
        (indent > 0).then(|| Span::styled(" ".repeat(indent), Style::default().bg(bg)));

    let mut start = 0;
    let mut first = true;
    while start < chars.len() {
        let available = if first {
            content_width
        } else {
            content_width.saturating_sub(indent).max(1)
        };
        let remaining = &chars[start..];
        let (take, next_start_delta) = wrap_break_len(remaining, available);
        let mut line_spans = if first {
            prefix_spans.clone()
        } else {
            let mut spans = blank_prefix.clone();
            if let Some(indent_span) = &indent_span {
                spans.push(indent_span.clone());
            }
            spans
        };
        line_spans.extend(chars_to_spans(&remaining[..take]));
        lines.push(Line::from(pad_line_bg(line_spans, target_width, bg)));
        if let Some(spans_out) = wrap_spans.as_deref_mut() {
            spans_out.push(VisualColumnSpan {
                col_start: start,
                continuation_indent: if first { 0 } else { indent as u16 },
                char_len: take.min(u16::MAX as usize) as u16,
            });
        }

        if next_start_delta == 0 {
            break;
        }
        start += next_start_delta;
        first = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::highlight::FileHighlighter;

    #[test]
    fn test_highlight_diff_line_matches_fallback_with_tabs_and_word_emphasis() {
        theme::init(Some("default-dark"));
        let t = theme::get();
        let source = "fn main() {\n\tlet value = 42;\n}\n";
        let expanded_line = expand_tabs("\tlet value = 42;", 4);
        let hl = FileHighlighter::new(source, "src/main.rs");
        let emphasis = [(16usize, 18usize)];

        let from_file = highlight_diff_line(&LineHighlightParams {
            text: &expanded_line,
            filename: "src/main.rs",
            line_bg: Some(t.diff.added_bg),
            word_emphasis: Some((t.diff.added_word_bg, &emphasis)),
            search_matches: LineSearchMatches::default(),
            highlighted: Some(hl.for_source(source)),
            line_number: Some(2),
            tab_width: 4,
        });
        let from_fallback = highlight_diff_line(&LineHighlightParams {
            text: &expanded_line,
            filename: "src/main.rs",
            line_bg: Some(t.diff.added_bg),
            word_emphasis: Some((t.diff.added_word_bg, &emphasis)),
            search_matches: LineSearchMatches::default(),
            highlighted: None,
            line_number: None,
            tab_width: 4,
        });

        assert_eq!(from_file, from_fallback);
        assert!(from_file
            .iter()
            .any(|s| s.content == "let" && s.style.fg == Some(t.syntax.keyword)));
        assert!(from_file
            .iter()
            .any(|s| s.content == "42" && s.style.bg == Some(t.diff.added_word_bg)));
    }

    #[test]
    fn test_render_context_lines_uses_precomputed_and_fallback_highlighting() {
        theme::init(Some("default-dark"));
        let t = theme::get();
        let source = "fn outer() {\n\tlet x = 1;\n}\n";
        let context = vec![ContextLine {
            line_number: 1,
            content: "fn outer() {".to_string(),
        }];

        let precomputed = FileHighlighter::new(source, "src/lib.rs");
        let mut precomputed_lines = Vec::new();
        render_context_lines(
            &context,
            1,
            &mut precomputed_lines,
            "src/lib.rs",
            precomputed.for_source(source),
            4,
        );
        // Whole-file highlighting resolves `outer` as a function because it sees the closing `}`.
        assert!(precomputed_lines[0]
            .spans
            .iter()
            .any(|s| s.content == "outer" && s.style.fg == Some(t.syntax.function)));

        let empty = FileHighlighter::default();
        let mut fallback_lines = Vec::new();
        render_context_lines(
            &context,
            1,
            &mut fallback_lines,
            "src/lib.rs",
            empty.for_source(source),
            4,
        );
        let precomputed_text: String = precomputed_lines[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        let fallback_text: String = fallback_lines[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(precomputed_text, fallback_text);
        assert!(fallback_lines[0]
            .spans
            .iter()
            .any(|s| s.content == "fn" && s.style.fg == Some(t.syntax.keyword)));
    }
}
