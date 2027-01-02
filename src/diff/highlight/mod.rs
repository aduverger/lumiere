pub(crate) mod config;
mod queries;

use std::cell::RefCell;
use std::mem::size_of;

use tree_sitter_highlight::{HighlightEvent, Highlighter};

pub use config::HighlightKind;
use config::{config_for_file, config_for_language, highlight_kind};

/// Above 1 MB, whole-file parsing takes long enough to be felt (~0.15s/MB per side).
const WHOLE_FILE_PARSE_LIMIT: usize = 1024 * 1024;

pub fn too_large_to_parse(old_content: &str, new_content: &str) -> bool {
    old_content.len().max(new_content.len()) > WHOLE_FILE_PARSE_LIMIT
}

/// A single owned source text slice with its optional syntax category (`None` = unhighlighted).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    pub text: String,
    pub kind: Option<HighlightKind>,
}

impl HighlightSpan {
    pub fn as_token(&self) -> HighlightToken<'_> {
        HighlightToken {
            text: &self.text,
            kind: self.kind,
        }
    }
}

/// A borrowed source text slice with its optional syntax category (`None` = unhighlighted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HighlightToken<'a> {
    pub text: &'a str,
    pub kind: Option<HighlightKind>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ByteSpan {
    start: u32,
    end: u32,
    kind: Option<HighlightKind>,
}

/// Borrowed iterator over the pre-computed syntax tokens of a single line.
#[derive(Clone)]
pub struct LineTokens<'a> {
    source: &'a str,
    spans: std::slice::Iter<'a, ByteSpan>,
}

impl LineTokens<'_> {
    pub fn is_empty(&self) -> bool {
        self.spans.as_slice().is_empty()
    }
}

impl<'a> Iterator for LineTokens<'a> {
    type Item = HighlightToken<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        for span in self.spans.by_ref() {
            if let Some(text) = self.source.get(span.start as usize..span.end as usize) {
                return Some(HighlightToken {
                    text,
                    kind: span.kind,
                });
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.spans.len()))
    }
}

/// Pairs a pre-computed `FileHighlighter` with the source text its byte ranges slice into.
#[derive(Clone, Copy)]
pub struct HighlightedFile<'a> {
    highlighter: &'a FileHighlighter,
    source: &'a str,
}

impl<'a> HighlightedFile<'a> {
    pub const fn new(highlighter: &'a FileHighlighter, source: &'a str) -> Self {
        Self {
            highlighter,
            source,
        }
    }

    pub fn line_tokens(self, line_number: usize) -> LineTokens<'a> {
        self.highlighter.line_tokens(self.source, line_number)
    }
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
    let Some(lang_config) = config_for_file(filename) else {
        return plain_lines(code);
    };

    THREAD_HIGHLIGHTER.with(|cell| {
        let mut highlighter = cell.borrow_mut();
        let Ok(highlights) =
            highlighter.highlight(&lang_config.config, code.as_bytes(), None, None, |lang| {
                config_for_language(lang).map(|c| &c.config)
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

/// Pre-computed syntax tokens for an entire file, stored as compact byte ranges
/// into the original file text and indexed by 1-based line number.
#[derive(Default)]
pub struct FileHighlighter {
    spans: Vec<ByteSpan>,
    line_offsets: Vec<u32>,
}

impl FileHighlighter {
    pub fn new(content: &str, filename: &str) -> Self {
        if content.is_empty() || u32::try_from(content.len()).is_err() {
            return Self::default();
        }
        let Some(lang_config) = config_for_file(filename) else {
            return Self::default();
        };

        THREAD_HIGHLIGHTER.with(|cell| {
            let mut highlighter = cell.borrow_mut();
            let Ok(highlights) = highlighter.highlight(
                &lang_config.config,
                content.as_bytes(),
                None,
                None,
                |lang| config_for_language(lang).map(|c| &c.config),
            ) else {
                return Self::default();
            };

            let bytes = content.as_bytes();
            let mut builder = FileSpanBuilder::new();
            let mut stack: Vec<HighlightKind> = Vec::new();

            for event in highlights.flatten() {
                match event {
                    HighlightEvent::Source { start, end } => {
                        builder.push_range(bytes, start, end, stack.last().copied());
                    }
                    HighlightEvent::HighlightStart(h) => stack.push(highlight_kind(h.0)),
                    HighlightEvent::HighlightEnd => {
                        stack.pop();
                    }
                }
            }

            builder.finish()
        })
    }

    pub const fn for_source<'a>(&'a self, source: &'a str) -> HighlightedFile<'a> {
        HighlightedFile::new(self, source)
    }

    /// Borrow pre-computed syntax tokens for 1-based `line_number`.
    pub fn line_tokens<'a>(&'a self, source: &'a str, line_number: usize) -> LineTokens<'a> {
        LineTokens {
            source,
            spans: self.line_spans(line_number).iter(),
        }
    }

    fn line_spans(&self, line_number: usize) -> &[ByteSpan] {
        let Some(idx) = line_number.checked_sub(1) else {
            return &[];
        };
        let (Some(&start), Some(&end)) =
            (self.line_offsets.get(idx), self.line_offsets.get(idx + 1))
        else {
            return &[];
        };
        self.spans.get(start as usize..end as usize).unwrap_or(&[])
    }

    pub fn estimated_bytes(&self) -> usize {
        self.spans.capacity() * size_of::<ByteSpan>()
            + self.line_offsets.capacity() * size_of::<u32>()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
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
        None => config_for_file(fallback_filename),
    };
    let Some(lang_config) = lang_config else {
        return code.split('\n').map(plain_line).collect();
    };

    THREAD_HIGHLIGHTER.with(|cell| {
        let mut highlighter = cell.borrow_mut();
        let Ok(highlights) =
            highlighter.highlight(&lang_config.config, code.as_bytes(), None, None, |lang| {
                config_for_language(lang).map(|c| &c.config)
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

struct FileSpanBuilder {
    spans: Vec<ByteSpan>,
    line_offsets: Vec<u32>,
    cursor: usize,
}

impl FileSpanBuilder {
    fn new() -> Self {
        Self {
            spans: Vec::new(),
            line_offsets: vec![0u32],
            cursor: 0,
        }
    }

    fn push_range(&mut self, bytes: &[u8], start: usize, end: usize, kind: Option<HighlightKind>) {
        if start < self.cursor || end < start || end > bytes.len() {
            return;
        }
        for &byte in &bytes[self.cursor..start] {
            if byte == b'\n' {
                self.line_offsets.push(self.spans.len() as u32);
            }
        }
        let mut seg_start = start;
        for (rel, &byte) in bytes[start..end].iter().enumerate() {
            if byte == b'\n' {
                let nl_pos = start + rel;
                self.push_non_empty(seg_start, nl_pos, kind);
                self.line_offsets.push(self.spans.len() as u32);
                seg_start = nl_pos + 1;
            }
        }
        self.push_non_empty(seg_start, end, kind);
        self.cursor = end;
    }

    fn push_non_empty(&mut self, start: usize, end: usize, kind: Option<HighlightKind>) {
        if end > start {
            self.spans.push(ByteSpan {
                start: start as u32,
                end: end as u32,
                kind,
            });
        }
    }

    fn finish(mut self) -> FileHighlighter {
        self.line_offsets.push(self.spans.len() as u32);
        FileHighlighter {
            spans: self.spans,
            line_offsets: self.line_offsets,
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
        let file = highlighter.for_source(code);

        for line_num in 1..=4 {
            let tokens: Vec<_> = file.line_tokens(line_num).collect();
            assert!(!tokens.is_empty());
            assert!(tokens
                .iter()
                .all(|s| s.kind == Some(HighlightKind::Comment)));
        }
        assert!(file
            .line_tokens(5)
            .any(|s| s.text.contains("function") && s.kind == Some(HighlightKind::Keyword)));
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
        let file = hl.for_source(code);
        for (idx, expected) in code.split('\n').enumerate() {
            let reconstructed: String = file.line_tokens(idx + 1).map(|span| span.text).collect();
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
            ("kt", "fun main() { val x = 1 }\n"),
            ("swift", "func main() { let x = 1 }\n"),
        ];

        let tested: Vec<&str> = samples.iter().map(|(ext, _)| *ext).collect();
        assert_eq!(tested, config::primary_extensions());

        for &(ext, code) in samples {
            let filename = format!("sample.{ext}");
            let hl = FileHighlighter::new(code, &filename);
            assert!(!hl.is_empty(), "empty highlights for {filename}");
            assert_lines_reconstruct(&hl, code, &filename);

            let has_colored_span = (1..=code.lines().count())
                .any(|line| hl.line_tokens(code, line).any(|span| span.kind.is_some()));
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
            (
                "broken.kt",
                "val bad = ;\nfun ok(x: Int): Int { return x }\n",
                2,
                "fun",
                HighlightKind::Keyword,
            ),
            (
                "broken.swift",
                "let bad = @@@ ???\nfunc ok(x: Int) -> Int { return x }\n",
                2,
                "func",
                HighlightKind::Keyword,
            ),
        ];

        for &(filename, code, good_line, token, expected_kind) in cases {
            let hl = FileHighlighter::new(code, filename);
            assert_lines_reconstruct(&hl, code, filename);
            let tokens: Vec<_> = hl.line_tokens(code, good_line).collect();
            assert!(
                tokens
                    .iter()
                    .any(|span| span.text == token && span.kind == Some(expected_kind)),
                "expected {token:?} as {expected_kind:?} on line {good_line} of {filename}: {tokens:?}",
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
            let tokens: Vec<_> = hl.line_tokens(md, line).collect();
            assert!(
                tokens
                    .iter()
                    .any(|s| s.text.contains(needle) && s.kind == kind),
                "expected {needle:?} as {kind:?} on line {line}: {tokens:?}",
            );
        }
    }

    #[test]
    fn test_file_highlighter_blank_lines_multibyte_utf8_tabs_and_crlf() {
        let code = "\n\n// café 🚀 日本語\n\tlet greeting = \"héllo\\n🌍\";\n\n\nfn last() -> usize { 42 }";
        let hl = FileHighlighter::new(code, "utf8.rs");
        assert_lines_reconstruct(&hl, code, "utf8.rs");
        assert!(hl.line_tokens(code, 1).is_empty());
        assert!(hl.line_tokens(code, 2).is_empty());
        assert!(hl
            .line_tokens(code, 3)
            .any(|t| t.text.contains("🚀") && t.kind == Some(HighlightKind::Comment)));
        assert!(hl
            .line_tokens(code, 4)
            .any(|t| t.text == "let" && t.kind == Some(HighlightKind::Keyword)));
        assert!(hl.line_tokens(code, 5).is_empty());
        assert!(hl.line_tokens(code, 6).is_empty());
        assert!(hl
            .line_tokens(code, 7)
            .any(|t| t.text == "42" && t.kind == Some(HighlightKind::Number)));

        let crlf = "fn a() {\r\n    let x = 1;\r\n}\r\n";
        let crlf_hl = FileHighlighter::new(crlf, "crlf.rs");
        assert_lines_reconstruct(&crlf_hl, crlf, "crlf.rs");
        assert!(crlf_hl
            .line_tokens(crlf, 2)
            .any(|t| t.text == "let" && t.kind == Some(HighlightKind::Keyword)));
    }

    #[test]
    fn test_file_highlighter_edge_inputs_and_mismatched_source_are_safe() {
        for empty in ["", "\n\n\n"] {
            let hl = FileHighlighter::new(empty, "empty.rs");
            assert!(hl.is_empty());
            assert!(hl.line_tokens(empty, 0).is_empty());
            assert!(hl.line_tokens(empty, 1).is_empty());
        }

        let code = "fn main() {\n    let x = \"🚀\";\n}\n";
        let hl = FileHighlighter::new(code, "main.rs");
        assert!(hl.line_tokens(code, 0).is_empty());
        assert!(hl.line_tokens(code, 4).is_empty());
        assert!(hl.line_tokens(code, 999).is_empty());
        assert!(hl.line_tokens(code, usize::MAX).is_empty());

        // Passing a shorter or differently-aligned UTF-8 buffer never panics.
        let mismatched = "🚀";
        let _tokens: Vec<_> = hl.line_tokens(mismatched, 2).collect();
    }

    #[test]
    fn test_file_highlighter_matches_exact_filenames_and_module_extensions() {
        let cases: &[(&str, &str, &str, HighlightKind)] = &[
            (
                ".bashrc",
                "export PATH=\"/usr/bin\"\n",
                "\"/usr/bin\"",
                HighlightKind::String,
            ),
            (
                "dotfiles/.zshrc",
                "if [ -f a ]; then echo ok; fi\n",
                "echo",
                HighlightKind::Function,
            ),
            (
                "Gemfile",
                "def helper\n  1\nend\n",
                "def",
                HighlightKind::Keyword,
            ),
            (
                "nested/Cargo.lock",
                "name = \"lumiere\"\nversion = \"0.4.7\"\n",
                "\"lumiere\"",
                HighlightKind::String,
            ),
            (
                "poetry.lock",
                "name = \"pytest\"\nversion = \"8.0.0\"\n",
                "\"pytest\"",
                HighlightKind::String,
            ),
            (
                "nix/flake.lock",
                "{\"version\": 7}\n",
                "7",
                HighlightKind::Number,
            ),
            (
                "config/.prettierrc",
                "{\"semi\": true}\n",
                "true",
                HighlightKind::Number,
            ),
            (
                "src/mod.mts",
                "const x: number = 1;\n",
                "const",
                HighlightKind::Keyword,
            ),
            (
                "src/mod.mjs",
                "export function f() { return 1; }\n",
                "export",
                HighlightKind::Keyword,
            ),
            (
                "scripts/init.zsh",
                "echo \"hello\"\n",
                "\"hello\"",
                HighlightKind::String,
            ),
        ];

        for &(filename, code, token, expected_kind) in cases {
            let hl = FileHighlighter::new(code, filename);
            assert!(!hl.is_empty(), "expected highlights for {filename}");
            assert_lines_reconstruct(&hl, code, filename);
            assert!(
                hl.line_tokens(code, 1)
                    .any(|t| t.text == token && t.kind == Some(expected_kind)),
                "expected {token:?} as {expected_kind:?} in {filename}: {:?}",
                hl.line_tokens(code, 1).collect::<Vec<_>>()
            );
        }

        assert!(FileHighlighter::new("all:\n\techo hi\n", "Makefile").is_empty());
        assert!(FileHighlighter::new("plain text\n", "README").is_empty());
    }

    #[test]
    fn test_csharp_doc_comments_modern_syntax_and_injections() {
        let code = concat!(
            "namespace App;\n",
            "/// <summary>Pet union.</summary>\n",
            "public union Pet(Cat, Dog);\n",
            "public record Order(Address Address, Address Shipping);\n",
            "public class Service {\n",
            "    int Compute(int count) {\n",
            "        var where = count + 1;\n",
            "        // lang=json\n",
            "        var payload = \"\"\"{\"ok\": 42}\"\"\";\n",
            "#if DEBUG\n",
            "        return where;\n",
            "#else\n",
            "        return 0;\n",
            "#endif\n",
            "    }\n",
            "}\n",
        );
        let hl = FileHighlighter::new(code, "Service.cs");
        assert_lines_reconstruct(&hl, code, "Service.cs");

        let expected: &[(usize, &str, HighlightKind)] = &[
            (1, "App", HighlightKind::Module),
            (2, "///", HighlightKind::Comment),
            (2, "Pet union", HighlightKind::Comment),
            (3, "union", HighlightKind::Keyword),
            (3, "Pet", HighlightKind::Type),
            (3, "Cat", HighlightKind::Type),
            (6, "count", HighlightKind::VariableParameter),
            (9, "\"ok\"", HighlightKind::VariableMember),
            (9, "42", HighlightKind::Number),
            (10, "DEBUG", HighlightKind::Number),
            (13, "return 0;", HighlightKind::Comment),
        ];

        for &(line, needle, kind) in expected {
            let tokens: Vec<_> = hl.line_tokens(code, line).collect();
            assert!(
                tokens
                    .iter()
                    .any(|s| s.text.contains(needle) && s.kind == Some(kind)),
                "expected {needle:?} as {kind:?} on line {line}: {tokens:?}",
            );
        }

        let record_type_count = hl
            .line_tokens(code, 4)
            .filter(|s| s.text == "Address" && s.kind == Some(HighlightKind::Type))
            .count();
        assert_eq!(
            record_type_count, 2,
            "positional record type annotations must stay Type even when a parameter shares the name"
        );

        assert!(
            !hl.line_tokens(code, 7)
                .any(|s| s.text == "where" && s.kind == Some(HighlightKind::Keyword)),
            "contextual `where` identifier should not be highlighted as a keyword"
        );
    }

    #[test]
    fn test_kotlin_highlighting_syntax_and_kts() {
        let code = concat!(
            "package com.example.app\n",
            "import kotlinx.coroutines.delay\n",
            "/** Formats a greeting. */\n",
            "@Deprecated(\"use greetV2\")\n",
            "data class User(val id: Int, val enabled: Boolean = false, name: String = defaultName) {\n",
            "    suspend fun greet(count: Int): String {\n",
            "        val active = \"ok\" to true\n",
            "        val label = \"Hi $name (${this.id + count})\"\n",
            "        val range = 0 until count\n",
            "        return when {\n",
            "            active.second -> this.format(label)\n",
            "            else -> Status.None.toString()\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        let hl = FileHighlighter::new(code, "User.kt");
        assert_lines_reconstruct(&hl, code, "User.kt");

        let expected: &[(usize, &str, HighlightKind)] = &[
            (1, "package", HighlightKind::Keyword),
            (1, "example", HighlightKind::Module),
            (2, "import", HighlightKind::Keyword),
            (3, "Formats a greeting", HighlightKind::Comment),
            (4, "Deprecated", HighlightKind::Attribute),
            (4, "use greetV2", HighlightKind::String),
            (5, "data", HighlightKind::Keyword),
            (5, "class", HighlightKind::Keyword),
            (5, "User", HighlightKind::Type),
            (5, "id", HighlightKind::VariableMember),
            (5, "Int", HighlightKind::Type),
            (5, "enabled", HighlightKind::VariableMember),
            (5, "false", HighlightKind::Number),
            (5, "name", HighlightKind::VariableParameter),
            (6, "suspend", HighlightKind::Keyword),
            (6, "fun", HighlightKind::Keyword),
            (6, "greet", HighlightKind::Function),
            (6, "count", HighlightKind::VariableParameter),
            (7, "to", HighlightKind::Function),
            (7, "true", HighlightKind::Number),
            (8, "Hi ", HighlightKind::String),
            (8, "id", HighlightKind::VariableMember),
            (9, "until", HighlightKind::Function),
            (10, "when", HighlightKind::Keyword),
            (11, "this", HighlightKind::VariableBuiltin),
            (11, "format", HighlightKind::Function),
            (12, "Status", HighlightKind::Type),
            (12, "toString", HighlightKind::Function),
        ];

        for &(line, needle, kind) in expected {
            let tokens: Vec<_> = hl.line_tokens(code, line).collect();
            assert!(
                tokens
                    .iter()
                    .any(|s| s.text.contains(needle) && s.kind == Some(kind)),
                "expected {needle:?} as {kind:?} on line {line}: {tokens:?}",
            );
        }

        assert!(
            !hl.line_tokens(code, 5).any(|s| s.text == "defaultName"
                && matches!(
                    s.kind,
                    Some(HighlightKind::VariableParameter | HighlightKind::VariableMember)
                )),
            "primary constructor default value identifier should not be styled as parameter/member"
        );
        assert!(
            !hl.line_tokens(code, 8)
                .any(|s| s.text == "name" && s.kind == Some(HighlightKind::String)),
            "interpolated identifier `$name` should not be styled as plain string text"
        );
        assert!(
            !hl.line_tokens(code, 9)
                .any(|s| s.text == "count" && s.kind == Some(HighlightKind::Function)),
            "infix RHS operand identifier should not be styled as a function"
        );

        let kts = "plugins {\n    kotlin(\"jvm\") version \"2.1.0\"\n}\n";
        let kts_hl = FileHighlighter::new(kts, "build.gradle.kts");
        assert_lines_reconstruct(&kts_hl, kts, "build.gradle.kts");
        assert!(kts_hl
            .line_tokens(kts, 2)
            .any(|s| s.text == "kotlin" && s.kind == Some(HighlightKind::Function)));

        let md = "```kotlin\nval ready = false\n```\n";
        let md_hl = FileHighlighter::new(md, "README.md");
        assert!(md_hl
            .line_tokens(md, 2)
            .any(|s| s.text == "val" && s.kind == Some(HighlightKind::Keyword)));
        assert!(md_hl
            .line_tokens(md, 2)
            .any(|s| s.text == "false" && s.kind == Some(HighlightKind::Number)));
    }

    #[test]
    fn test_swift_highlighting_syntax() {
        let code = concat!(
            "import Foundation\n",
            "/// Greets a user asynchronously.\n",
            "@MainActor\n",
            "struct Greeter {\n",
            "    let greeting: String\n",
            "    func greet(name: String = defaultName, loud: Bool = true) async throws -> String {\n",
            "        guard !name.isEmpty else { return \"none\" }\n",
            "        let msg = \"\\(self.greeting): \\(name)\"\n",
            "        return loud ? msg.uppercased() : msg\n",
            "    }\n",
            "}\n",
        );
        let hl = FileHighlighter::new(code, "Greeter.swift");
        assert_lines_reconstruct(&hl, code, "Greeter.swift");

        let expected: &[(usize, &str, HighlightKind)] = &[
            (1, "import", HighlightKind::Keyword),
            (2, "Greets a user", HighlightKind::Comment),
            (3, "MainActor", HighlightKind::Attribute),
            (4, "struct", HighlightKind::Keyword),
            (4, "Greeter", HighlightKind::Type),
            (5, "greeting", HighlightKind::VariableMember),
            (5, "String", HighlightKind::Type),
            (6, "func", HighlightKind::Keyword),
            (6, "greet", HighlightKind::Function),
            (6, "name", HighlightKind::VariableParameter),
            (6, "true", HighlightKind::Number),
            (6, "async", HighlightKind::Keyword),
            (6, "throws", HighlightKind::Keyword),
            (7, "guard", HighlightKind::Keyword),
            (7, "isEmpty", HighlightKind::VariableMember),
            (7, "none", HighlightKind::String),
            (8, "self", HighlightKind::VariableBuiltin),
            (8, "greeting", HighlightKind::VariableMember),
            (9, "uppercased", HighlightKind::Function),
        ];

        for &(line, needle, kind) in expected {
            let tokens: Vec<_> = hl.line_tokens(code, line).collect();
            assert!(
                tokens
                    .iter()
                    .any(|s| s.text.contains(needle) && s.kind == Some(kind)),
                "expected {needle:?} as {kind:?} on line {line}: {tokens:?}",
            );
        }

        assert!(
            !hl.line_tokens(code, 6)
                .any(|s| s.text == "defaultName" && s.kind == Some(HighlightKind::Function)),
            "default parameter value identifier should not be styled as a function"
        );

        let md = "```swift\nlet ok = false\n```\n";
        let md_hl = FileHighlighter::new(md, "README.md");
        assert!(md_hl
            .line_tokens(md, 2)
            .any(|s| s.text == "let" && s.kind == Some(HighlightKind::Keyword)));
        assert!(md_hl
            .line_tokens(md, 2)
            .any(|s| s.text == "false" && s.kind == Some(HighlightKind::Number)));
    }
}
