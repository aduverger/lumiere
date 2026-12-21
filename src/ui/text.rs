use ratatui::prelude::*;

#[derive(PartialEq, Eq, Clone, Copy)]
enum CharKind {
    Space,
    Punct,
    Other,
}

impl CharKind {
    fn classify(c: char) -> Self {
        if c.is_whitespace() {
            Self::Space
        } else if c.is_ascii_punctuation() {
            Self::Punct
        } else {
            Self::Other
        }
    }
}

/// Erases the trailing word using `tui-textarea` / macOS `Opt+Backspace` word boundaries.
pub fn erase_word_backward(s: &mut String) {
    let mut iter = s.char_indices().rev();
    let Some((_, last)) = iter.next() else {
        return;
    };
    let mut cur = CharKind::classify(last);
    for (byte_idx, c) in iter {
        let next = CharKind::classify(c);
        if cur != CharKind::Space && next != cur {
            s.truncate(byte_idx + c.len_utf8());
            return;
        }
        cur = next;
    }
    s.clear();
}

pub fn normalize_multiline_paste(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn append_single_line_paste(target: &mut String, text: &str) -> bool {
    let before = target.len();
    target.extend(text.chars().filter(|c| !c.is_control()));
    target.len() > before
}

pub fn count_of(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

pub fn str_width(text: &str) -> usize {
    Span::raw(text).width()
}

pub fn spans_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

pub fn expand_tabs_in_spans<'a>(spans: Vec<Span<'a>>, tab_width: usize) -> Vec<Span<'a>> {
    let mut col = 0;
    let mut out: Vec<Span<'a>> = Vec::with_capacity(spans.len());
    for span in spans {
        if !span.content.contains('\t') {
            col += span.content.chars().count();
            out.push(span);
            continue;
        }
        let mut buf = String::with_capacity(span.content.len());
        for ch in span.content.chars() {
            if ch != '\t' {
                buf.push(ch);
                col += 1;
            } else if tab_width > 0 {
                let spaces = tab_width - (col % tab_width);
                buf.extend(std::iter::repeat_n(' ', spaces));
                col += spaces;
            }
        }
        out.push(Span::styled(buf, span.style));
    }
    out
}

pub fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    if str_width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let keep_budget = max_width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for g in Span::raw(text).styled_graphemes(Style::default()) {
        let w = str_width(g.symbol);
        if used + w > keep_budget {
            break;
        }
        out.push_str(g.symbol);
        used += w;
    }
    out.push('…');
    out
}

pub fn truncate_spans(spans: &[Span<'static>], max_width: usize) -> Vec<Span<'static>> {
    if spans_width(spans) <= max_width {
        return spans.to_vec();
    }
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    let mut current_style: Option<Style> = None;
    let mut buf = String::new();

    for span in spans {
        for g in span.styled_graphemes(Style::default()) {
            let w = str_width(g.symbol);
            if used + w > max_width {
                if let Some(style) = current_style {
                    out.push(Span::styled(buf, style));
                }
                return out;
            }
            if current_style == Some(g.style) {
                buf.push_str(g.symbol);
            } else {
                if let Some(style) = current_style {
                    out.push(Span::styled(std::mem::take(&mut buf), style));
                }
                buf.push_str(g.symbol);
                current_style = Some(g.style);
            }
            used += w;
        }
    }
    if let Some(style) = current_style {
        out.push(Span::styled(buf, style));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_erase_word_backward() {
        let erase = |s: &str| {
            let mut buf = s.to_string();
            erase_word_backward(&mut buf);
            buf
        };
        assert_eq!(erase("something/another"), "something/");
        assert_eq!(erase("something/"), "something");
        assert_eq!(erase("abc.."), "abc");
        assert_eq!(erase("foo bar"), "foo ");
        assert_eq!(erase("foo   "), "");
        assert_eq!(erase("naïve/résumé"), "naïve/");
        assert_eq!(erase(""), "");
    }

    #[test]
    fn test_expand_tabs_across_spans_and_truncate_spans_preserves_styles() {
        let spans = vec![Span::raw("a\tb"), Span::raw("\tc")];
        let expanded = expand_tabs_in_spans(spans, 4);
        let text: String = expanded.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "a   b   c");

        let styled = vec![
            Span::styled("ab", Style::default().bold()),
            Span::styled("cdef", Style::default().italic()),
        ];
        let truncated = truncate_spans(&styled, 4);
        let joined: String = truncated.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(joined, "abcd");
        assert_eq!(truncated.len(), 2);
        assert!(truncated[0].style.add_modifier.contains(Modifier::BOLD));
        assert!(truncated[1].style.add_modifier.contains(Modifier::ITALIC));
    }

    #[test]
    fn test_paste_sanitization_normalizes_line_endings_and_strips_control_chars() {
        assert_eq!(
            normalize_multiline_paste("a\r\nb\rc\n\td\x1b[31m\x00e"),
            "a\nb\nc\n\td[31me"
        );
        assert_eq!(normalize_multiline_paste("\x1b\x07\x00"), "");

        let mut query = String::from("src/");
        assert!(append_single_line_paste(&mut query, "ui/\r\nmod.rs\x00\n"));
        assert_eq!(query, "src/ui/mod.rs");
        assert!(!append_single_line_paste(&mut query, "\r\n\x1b\t"));
        assert_eq!(query, "src/ui/mod.rs");
    }
}
