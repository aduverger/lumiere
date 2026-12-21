pub(crate) mod config;
mod queries;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use tree_sitter_highlight::{HighlightEvent, Highlighter};

pub use config::HighlightKind;
use config::{
    config_for_extension, config_for_injection, config_for_language, highlight_kind, LanguageConfig,
};

/// Above 1 MB, whole-file parsing takes long enough to be felt (~0.15s/MB per side).
const WHOLE_FILE_PARSE_LIMIT: usize = 1024 * 1024;

pub fn too_large_to_parse(old_content: &str, new_content: &str) -> bool {
    old_content.len().max(new_content.len()) > WHOLE_FILE_PARSE_LIMIT
}

/// A single source text slice with its optional syntax category (`None` = unhighlighted).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    pub text: String,
    pub kind: Option<HighlightKind>,
}

fn get_config_for_file(filename: &str) -> Option<&'static LanguageConfig> {
    let ext = Path::new(filename).extension().and_then(|e| e.to_str())?;
    config_for_extension(ext)
}

thread_local! {
    static THREAD_HIGHLIGHTER: RefCell<Highlighter> = RefCell::new(Highlighter::new());
}

fn plain_line(line: &str) -> Vec<HighlightSpan> {
    if line.is_empty() {
        Vec::new()
    } else {
        vec![HighlightSpan {
            text: line.to_string(),
            kind: None,
        }]
    }
}

fn plain_lines(code: &str) -> Vec<HighlightSpan> {
    code.lines()
        .map(|l| HighlightSpan {
            text: l.to_string(),
            kind: None,
        })
        .collect()
}

/// Highlights a single line or short fragment using `filename` to select the grammar.
pub fn highlight_line(code: &str, filename: &str) -> Vec<HighlightSpan> {
    let Some(lang_config) = get_config_for_file(filename) else {
        return plain_lines(code);
    };

    THREAD_HIGHLIGHTER.with(|cell| {
        let mut highlighter = cell.borrow_mut();
        let Ok(highlights) =
            highlighter.highlight(&lang_config.config, code.as_bytes(), None, None, |lang| {
                config_for_injection(lang).map(|c| &c.config)
            })
        else {
            return plain_lines(code);
        };

        let mut result = Vec::new();
        let mut stack: Vec<HighlightKind> = Vec::new();

        for event in highlights.flatten() {
            match event {
                HighlightEvent::Source { start, end } => {
                    result.push(HighlightSpan {
                        text: code[start..end].to_string(),
                        kind: stack.last().copied(),
                    });
                }
                HighlightEvent::HighlightStart(h) => stack.push(highlight_kind(h.0)),
                HighlightEvent::HighlightEnd => {
                    stack.pop();
                }
            }
        }
        result
    })
}

/// Pre-computed syntax tokens for an entire file, organized by 1-based line number.
#[derive(Default)]
pub struct FileHighlighter {
    line_highlights: HashMap<usize, Vec<HighlightSpan>>,
}

impl FileHighlighter {
    pub fn new(content: &str, filename: &str) -> Self {
        let Some(lang_config) = get_config_for_file(filename) else {
            return Self::default();
        };

        THREAD_HIGHLIGHTER.with(|cell| {
            let mut highlighter = cell.borrow_mut();
            let Ok(highlights) = highlighter.highlight(
                &lang_config.config,
                content.as_bytes(),
                None,
                None,
                |lang| config_for_injection(lang).map(|c| &c.config),
            ) else {
                return Self::default();
            };

            let mut line_starts = vec![0usize];
            for (i, b) in content.bytes().enumerate() {
                if b == b'\n' {
                    line_starts.push(i + 1);
                }
            }

            let byte_to_line = |byte_offset: usize| -> usize {
                match line_starts.binary_search(&byte_offset) {
                    Ok(line) => line + 1,
                    Err(line) => line,
                }
            };

            let mut line_highlights: HashMap<usize, Vec<HighlightSpan>> = HashMap::new();
            let mut stack: Vec<HighlightKind> = Vec::new();

            for event in highlights.flatten() {
                match event {
                    HighlightEvent::Source { start, end } => {
                        append_file_source_spans(
                            &mut line_highlights,
                            &content[start..end],
                            stack.last().copied(),
                            byte_to_line(start),
                        );
                    }
                    HighlightEvent::HighlightStart(h) => stack.push(highlight_kind(h.0)),
                    HighlightEvent::HighlightEnd => {
                        stack.pop();
                    }
                }
            }

            Self { line_highlights }
        })
    }

    /// Borrow pre-computed syntax spans for 1-based `line_number`.
    pub fn line_tokens(&self, line_number: usize) -> &[HighlightSpan] {
        self.line_highlights
            .get(&line_number)
            .map_or(&[], Vec::as_slice)
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.line_highlights.is_empty()
    }
}

/// Highlights `code` line by line using `language` when provided, else `fallback_filename`.
pub fn highlight_code_lines(
    code: &str,
    language: Option<&str>,
    fallback_filename: &str,
) -> Vec<Vec<HighlightSpan>> {
    let lang_config = match language.map(str::trim).filter(|tag| !tag.is_empty()) {
        Some(tag) => config_for_language(tag),
        None => get_config_for_file(fallback_filename),
    };
    let Some(lang_config) = lang_config else {
        return code.split('\n').map(plain_line).collect();
    };

    THREAD_HIGHLIGHTER.with(|cell| {
        let mut highlighter = cell.borrow_mut();
        let Ok(highlights) =
            highlighter.highlight(&lang_config.config, code.as_bytes(), None, None, |lang| {
                config_for_injection(lang).map(|c| &c.config)
            })
        else {
            return code.split('\n').map(plain_line).collect();
        };

        let mut lines: Vec<Vec<HighlightSpan>> = vec![Vec::new()];
        let mut stack: Vec<HighlightKind> = Vec::new();

        for event in highlights.flatten() {
            match event {
                HighlightEvent::Source { start, end } => {
                    append_snippet_source_spans(
                        &mut lines,
                        &code[start..end],
                        stack.last().copied(),
                    );
                }
                HighlightEvent::HighlightStart(h) => stack.push(highlight_kind(h.0)),
                HighlightEvent::HighlightEnd => {
                    stack.pop();
                }
            }
        }
        lines
    })
}

fn append_file_source_spans(
    line_highlights: &mut HashMap<usize, Vec<HighlightSpan>>,
    text: &str,
    kind: Option<HighlightKind>,
    start_line: usize,
) {
    let mut current_line = start_line;
    for (part_idx, part) in text.split('\n').enumerate() {
        if part_idx > 0 {
            current_line += 1;
        }
        if !part.is_empty() {
            line_highlights
                .entry(current_line)
                .or_default()
                .push(HighlightSpan {
                    text: part.to_string(),
                    kind,
                });
        }
    }
}

fn append_snippet_source_spans(
    lines: &mut Vec<Vec<HighlightSpan>>,
    text: &str,
    kind: Option<HighlightKind>,
) {
    for (i, part) in text.split('\n').enumerate() {
        if i > 0 {
            lines.push(Vec::new());
        }
        if !part.is_empty() {
            if let Some(current) = lines.last_mut() {
                current.push(HighlightSpan {
                    text: part.to_string(),
                    kind,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rust_doc_comment_and_operator_highlighting() {
        let code =
            "/// Outer doc\n//! Inner doc\nfn main() {\n    let x = 1 / 2;\n    let y = !true;\n}";
        let result = highlight_line(code, "test.rs");

        assert_eq!(
            result.iter().find(|s| s.text == "/").map(|s| s.kind),
            Some(Some(HighlightKind::Comment))
        );
        assert!(result
            .iter()
            .any(|s| s.text.contains('/') && s.kind == Some(HighlightKind::Operator)));
        assert!(result
            .iter()
            .any(|s| s.text.contains('!') && s.kind == Some(HighlightKind::Operator)));
    }

    #[test]
    fn test_file_highlighter_multiline_jsdoc() {
        let code = "/**\n * Line 2\n * Line 3\n */\nfunction foo() {}";
        let highlighter = FileHighlighter::new(code, "test.ts");
        assert!(!highlighter.is_empty());

        for line_num in 1..=4 {
            let tokens = highlighter.line_tokens(line_num);
            assert!(!tokens.is_empty());
            assert!(tokens
                .iter()
                .all(|s| s.kind == Some(HighlightKind::Comment)));
        }
        let line5 = highlighter.line_tokens(5);
        assert!(line5.iter().any(|s| s.text.contains("function")));
    }

    #[test]
    fn test_zig_payload_binding_and_cpp_keywords() {
        let zig = "pub fn unwrap(maybe: ?u32) void {\n    if (maybe) |value| {}\n}\n";
        let raw = highlight_line(zig, "test.zig");
        let binding = raw
            .windows(3)
            .find(|w| w[0].text == "|" && w[1].text == "value" && w[2].text == "|")
            .expect("payload binding");
        assert_eq!(binding[1].kind, Some(HighlightKind::VariableParameter));

        let cpp = "namespace ns { template<typename T> T add(T a, T b) { return a + b; } }";
        let cpp_hl = highlight_line(cpp, "test.cpp");
        assert!(cpp_hl
            .iter()
            .any(|s| s.text == "template" && s.kind == Some(HighlightKind::Keyword)));
        assert!(cpp_hl
            .iter()
            .any(|s| s.text == "namespace" && s.kind == Some(HighlightKind::Keyword)));
    }

    #[test]
    fn test_highlight_code_lines_for_inline_fragments_and_fences() {
        let py_lines = highlight_code_lines("def xxx", None, "src/app.py");
        let def_span = py_lines[0].iter().find(|s| s.text == "def").unwrap();
        assert_eq!(def_span.kind, Some(HighlightKind::Keyword));

        let override_lines =
            highlight_code_lines("fn main() {}\n\nlet x = 1;", Some("rust"), "src/app.py");
        assert_eq!(override_lines.len(), 3);
        assert!(override_lines[0]
            .iter()
            .any(|s| s.text == "fn" && s.kind == Some(HighlightKind::Keyword)));
        assert!(override_lines[1].is_empty());

        let unknown_lines = highlight_code_lines("SELECT * FROM t", Some("sql"), "src/app.py");
        assert_eq!(unknown_lines[0][0].text, "SELECT * FROM t");
        assert_eq!(unknown_lines[0][0].kind, None);
    }

    fn assert_lines_reconstruct(hl: &FileHighlighter, code: &str, label: &str) {
        for (idx, expected) in code.split('\n').enumerate() {
            let reconstructed: String = hl
                .line_tokens(idx + 1)
                .iter()
                .map(|span| span.text.as_str())
                .collect();
            assert_eq!(reconstructed, expected, "line {} in {label}", idx + 1);
        }
    }

    #[test]
    fn test_file_highlighter_covers_every_supported_language() {
        let samples: &[(&str, &str)] = &[
            ("ts", "const x: number = 1;\n"),
            ("tsx", "const el = <div id=\"a\">{1}</div>;\n"),
            ("js", "function f(x) { return x + 1; }\n"),
            ("rs", "fn main() { let x = \"hi\"; }\n"),
            ("json", "{\"key\": 42}\n"),
            ("py", "def f(x):\n    return x + 1\n"),
            ("go", "package main\nfunc f() int { return 1 }\n"),
            ("css", "body { color: #fff; }\n"),
            ("html", "<div class=\"a\">hi</div>\n"),
            ("toml", "name = \"lumiere\"\n"),
            ("sh", "echo \"ok\"\n"),
            ("md", "# Title\n\n> quote\n"),
            ("cs", "class C { int M() { return 1; } }\n"),
            ("rb", "def f(x)\n  x + 1\nend\n"),
            ("ex", "defmodule M do\n  def f(x), do: x + 1\nend\n"),
            ("java", "class C { int m() { return 1; } }\n"),
            ("zig", "pub fn main() void { const x = 1; }\n"),
            ("c", "int main(void) { return 0; }\n"),
            ("cpp", "int main() { return 0; }\n"),
        ];

        let tested: Vec<&str> = samples.iter().map(|(ext, _)| *ext).collect();
        assert_eq!(tested, config::primary_extensions());

        for &(ext, code) in samples {
            let filename = format!("sample.{ext}");
            let hl = FileHighlighter::new(code, &filename);
            assert!(!hl.is_empty(), "empty highlights for {filename}");
            assert_lines_reconstruct(&hl, code, &filename);

            let has_colored_span = (1..=code.lines().count())
                .any(|line| hl.line_tokens(line).iter().any(|span| span.kind.is_some()));
            assert!(
                has_colored_span,
                "no syntax token highlighted for {filename}"
            );
        }
    }

    #[test]
    fn test_file_highlighter_recovers_from_malformed_syntax_and_unrecognized_chars() {
        let cases: &[(&str, &str, usize, &str, HighlightKind)] = &[
            (
                "broken.rs",
                "let bad = @@@ `unrecognized;\nfn ok() -> i32 {\n    42\n}\n",
                2,
                "fn",
                HighlightKind::Keyword,
            ),
            (
                "broken.py",
                "x = $$$ ???\ndef ok(v):\n    return v\n",
                2,
                "def",
                HighlightKind::Keyword,
            ),
            (
                "broken.json",
                "{\"ok\": true, @@@ \"next\": 123}\n",
                1,
                "true",
                HighlightKind::Number,
            ),
            (
                "broken.ts",
                "const bad = `unclosed\nfunction ok(): string { return \"hi\"; }\n",
                2,
                "function",
                HighlightKind::Keyword,
            ),
        ];

        for &(filename, code, good_line, token, expected_kind) in cases {
            let hl = FileHighlighter::new(code, filename);
            assert_lines_reconstruct(&hl, code, filename);
            assert!(
                hl.line_tokens(good_line)
                    .iter()
                    .any(|span| span.text == token && span.kind == Some(expected_kind)),
                "expected {token:?} as {expected_kind:?} on line {good_line} of {filename}: {:?}",
                hl.line_tokens(good_line)
            );
        }
    }

    #[test]
    fn test_markdown_inline_and_fenced_code_highlighting() {
        let md = concat!(
            "# Heading One\n",
            "## Heading Two\n",
            "### Heading Three\n",
            "Review **bold**, *italic*, ~~old~~, `code`, and [docs](https://lumiere.computer).\n",
            "- [x] Done item\n",
            "> Quote with `inline` and **strong**\n",
            "---\n",
            "```rust\n",
            "pub fn render(name: &str) -> String {\n",
            "    let x = name;\n",
            "    // comment\n",
            "    format!(\"hi {x}\")\n",
            "}\n",
            "```\n",
            "```\n",
            "plain fenced block\n",
            "```\n",
            "| Name | Value |\n",
            "| ---- | ----- |\n",
            "| **key** | `val` |\n",
        );
        let hl = FileHighlighter::new(md, "README.md");
        assert_lines_reconstruct(&hl, md, "README.md");

        let expected: &[(usize, &str, Option<HighlightKind>)] = &[
            (1, "#", Some(HighlightKind::MarkupDelimiter)),
            (1, "Heading One", Some(HighlightKind::MarkupHeading1)),
            (2, "Heading Two", Some(HighlightKind::MarkupHeading2)),
            (3, "Heading Three", Some(HighlightKind::MarkupHeading)),
            (4, "bold", Some(HighlightKind::MarkupStrong)),
            (4, "italic", Some(HighlightKind::MarkupEmphasis)),
            (4, "old", Some(HighlightKind::MarkupStrikethrough)),
            (4, "code", Some(HighlightKind::MarkupCode)),
            (4, "docs", Some(HighlightKind::MarkupLink)),
            (
                4,
                "https://lumiere.computer",
                Some(HighlightKind::MarkupLinkUrl),
            ),
            (5, "-", Some(HighlightKind::MarkupList)),
            (5, "[x]", Some(HighlightKind::MarkupList)),
            (6, ">", Some(HighlightKind::MarkupDelimiter)),
            (6, "Quote", Some(HighlightKind::MarkupQuote)),
            (6, "inline", Some(HighlightKind::MarkupCode)),
            (6, "strong", Some(HighlightKind::MarkupStrong)),
            (7, "---", Some(HighlightKind::MarkupDelimiter)),
            (8, "```", Some(HighlightKind::MarkupDelimiter)),
            (8, "rust", Some(HighlightKind::MarkupList)),
            (9, "pub", Some(HighlightKind::Keyword)),
            (9, "fn", Some(HighlightKind::Keyword)),
            (9, "render", Some(HighlightKind::Function)),
            (10, "let", Some(HighlightKind::Keyword)),
            (10, "x", None),
            (11, "// comment", Some(HighlightKind::Comment)),
            (12, "format", Some(HighlightKind::FunctionMacro)),
            (16, "plain fenced block", Some(HighlightKind::MarkupCode)),
            (18, "Name", Some(HighlightKind::MarkupHeading)),
            (20, "key", Some(HighlightKind::MarkupStrong)),
            (20, "val", Some(HighlightKind::MarkupCode)),
        ];

        for &(line, needle, kind) in expected {
            assert!(
                hl.line_tokens(line)
                    .iter()
                    .any(|s| s.text.contains(needle) && s.kind == kind),
                "expected {needle:?} as {kind:?} on line {line}: {:?}",
                hl.line_tokens(line)
            );
        }
    }
}
