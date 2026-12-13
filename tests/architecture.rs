use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const TUI_CRATES: &[&str] = &[
    "ratatui",
    "ratatui_textarea",
    "crossterm",
    "terminal_light",
    "arboard",
];

const VCS_CRATES: &[&str] = &["git2", "jj_lib"];

const COMPOSITION_ROOTS: &[&str] = &["lib", "main"];

/// Declared top-level module DAG: `(module, allowed crate:: dependencies)`.
/// Every top-level module under `src/` (except `lib.rs` and `main.rs`) must appear here.
const MODULE_DAG: &[(&str, &[&str])] = &[
    ("vcs", &[]),
    ("error", &["vcs"]),
    ("diff", &["vcs"]),
    ("review", &["vcs", "diff"]),
    ("search", &["diff"]),
    ("session", &["vcs", "diff", "review", "search"]),
    ("cli", &["vcs", "review"]),
    ("config", &["cli", "diff", "error", "review"]),
    (
        "ui",
        &[
            "config", "diff", "error", "review", "search", "session", "vcs",
        ],
    ),
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    ColonColon,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Hash,
    Dot,
    Other,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokenKind,
    line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ModuleRef {
    segments: Vec<String>,
    line: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PubModDecl {
    name: String,
    line: usize,
    doc_hidden: bool,
    cfg_test: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PubItemKind {
    Mod(String),
    Use(Vec<String>),
    Other { kind: String, name: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PubItemDecl {
    item: PubItemKind,
    line: usize,
    doc_hidden: bool,
    cfg_test: bool,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    line: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            line: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        if byte == b'\n' {
            self.line += 1;
        }
        Some(byte)
    }

    fn skip_line_comment(&mut self) {
        while let Some(b) = self.advance() {
            if b == b'\n' {
                break;
            }
        }
    }

    fn skip_block_comment(&mut self) {
        let mut depth = 1usize;
        while depth > 0 && self.pos < self.bytes.len() {
            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
                self.advance();
                self.advance();
                depth += 1;
            } else if self.peek() == Some(b'*') && self.peek_at(1) == Some(b'/') {
                self.advance();
                self.advance();
                depth -= 1;
            } else {
                self.advance();
            }
        }
    }

    fn skip_quoted_string(&mut self) {
        self.advance();
        while let Some(b) = self.advance() {
            if b == b'\\' {
                self.advance();
            } else if b == b'"' {
                break;
            }
        }
    }

    fn try_skip_raw_string(&mut self) -> bool {
        let prefix_len = match (self.peek(), self.peek_at(1)) {
            (Some(b'r'), _) => 1,
            (Some(b'b' | b'c'), Some(b'r')) => 2,
            _ => return false,
        };
        let mut hashes = 0usize;
        while self.peek_at(prefix_len + hashes) == Some(b'#') {
            hashes += 1;
        }
        if self.peek_at(prefix_len + hashes) != Some(b'"') {
            return false;
        }
        for _ in 0..=(prefix_len + hashes) {
            self.advance();
        }
        while let Some(b) = self.advance() {
            if b == b'"' && self.matches_hashes(hashes) {
                for _ in 0..hashes {
                    self.advance();
                }
                return true;
            }
        }
        true
    }

    fn matches_hashes(&self, count: usize) -> bool {
        (0..count).all(|i| self.peek_at(i) == Some(b'#'))
    }

    fn skip_char_or_lifetime(&mut self) {
        self.advance();
        if self.peek() == Some(b'\\') {
            self.advance();
            self.advance();
            while let Some(b) = self.advance() {
                if b == b'\'' {
                    break;
                }
            }
            return;
        }
        let remaining = &self.src[self.pos..];
        let mut chars = remaining.chars();
        if let Some(first) = chars.next() {
            let next_pos = self.pos + first.len_utf8();
            if self.bytes.get(next_pos) == Some(&b'\'') {
                while self.pos <= next_pos {
                    self.advance();
                }
                return;
            }
        }
        while self.peek().is_some_and(is_ident_continue) {
            self.advance();
        }
    }

    fn read_ident(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(is_ident_continue) {
            self.advance();
        }
        self.src[start..self.pos].to_string()
    }

    fn tokenize(mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.advance();
            } else if b == b'/' && self.peek_at(1) == Some(b'/') {
                self.advance();
                self.advance();
                self.skip_line_comment();
            } else if b == b'/' && self.peek_at(1) == Some(b'*') {
                self.advance();
                self.advance();
                self.skip_block_comment();
            } else if b == b'"' {
                self.skip_quoted_string();
            } else if matches!(b, b'b' | b'c') && self.peek_at(1) == Some(b'"') {
                self.advance();
                self.skip_quoted_string();
            } else if b == b'b' && self.peek_at(1) == Some(b'\'') {
                self.advance();
                self.skip_char_or_lifetime();
            } else if self.try_skip_raw_string() {
            } else if b == b'\'' {
                self.skip_char_or_lifetime();
            } else {
                self.push_code_token(&mut tokens);
            }
        }
        tokens
    }

    fn push_code_token(&mut self, tokens: &mut Vec<Token>) {
        let line = self.line;
        let Some(b) = self.peek() else {
            return;
        };
        if b == b'r' && self.peek_at(1) == Some(b'#') && self.peek_at(2).is_some_and(is_ident_start)
        {
            self.advance();
            self.advance();
            let ident = self.read_ident();
            tokens.push(Token {
                kind: TokenKind::Ident(ident),
                line,
            });
            return;
        }
        if is_ident_start(b) {
            let ident = self.read_ident();
            tokens.push(Token {
                kind: TokenKind::Ident(ident),
                line,
            });
            return;
        }
        if b == b':' && self.peek_at(1) == Some(b':') {
            self.advance();
            self.advance();
            tokens.push(Token {
                kind: TokenKind::ColonColon,
                line,
            });
            return;
        }
        self.advance();
        let kind = match b {
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b';' => TokenKind::Semi,
            b',' => TokenKind::Comma,
            b'#' => TokenKind::Hash,
            b'.' => TokenKind::Dot,
            _ => TokenKind::Other,
        };
        tokens.push(Token { kind, line });
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn tokenize(src: &str) -> Vec<Token> {
    Lexer::new(src).tokenize()
}

fn find_matching_close(tokens: &[Token], open_idx: usize) -> usize {
    let (open, close) = match tokens[open_idx].kind {
        TokenKind::LBrace => (&TokenKind::LBrace, &TokenKind::RBrace),
        TokenKind::LParen => (&TokenKind::LParen, &TokenKind::RParen),
        TokenKind::LBracket => (&TokenKind::LBracket, &TokenKind::RBracket),
        _ => return open_idx + 1,
    };
    let mut depth = 0usize;
    let mut idx = open_idx;
    while idx < tokens.len() {
        if &tokens[idx].kind == open {
            depth += 1;
        } else if &tokens[idx].kind == close {
            depth -= 1;
            if depth == 0 {
                return idx + 1;
            }
        }
        idx += 1;
    }
    tokens.len()
}

fn attr_inner(tokens: &[Token], hash_idx: usize) -> Option<&[Token]> {
    if tokens.get(hash_idx + 1).map(|t| &t.kind) != Some(&TokenKind::LBracket) {
        return None;
    }
    let end = find_matching_close(tokens, hash_idx + 1);
    Some(&tokens[(hash_idx + 2)..end.saturating_sub(1)])
}

fn attr_is_cfg_test(tokens: &[Token], hash_idx: usize) -> bool {
    let Some(inner) = attr_inner(tokens, hash_idx) else {
        return false;
    };
    if !matches!(inner.first().map(|t| &t.kind), Some(TokenKind::Ident(s)) if s == "cfg") {
        return false;
    }
    if inner.get(1).map(|t| &t.kind) != Some(&TokenKind::LParen) {
        return false;
    }
    cfg_args_enable_test(&inner[2..inner.len().saturating_sub(1)])
}

fn cfg_args_enable_test(args: &[Token]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let next_is_lparen = args.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::LParen);
        match &args[i].kind {
            TokenKind::Ident(s) if s == "test" => return true,
            TokenKind::Ident(s) if s == "not" && next_is_lparen => {
                i = find_matching_close(args, i + 1);
                continue;
            }
            TokenKind::Ident(s) if s == "all" && next_is_lparen => {
                let end = find_matching_close(args, i + 1);
                if cfg_args_enable_test(&args[(i + 2)..end.saturating_sub(1)]) {
                    return true;
                }
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn attr_is_doc_hidden(tokens: &[Token], hash_idx: usize) -> bool {
    let Some(inner) = attr_inner(tokens, hash_idx) else {
        return false;
    };
    matches!(
        (
            inner.first().map(|t| &t.kind),
            inner.get(1).map(|t| &t.kind),
            inner.get(2).map(|t| &t.kind),
            inner.get(3).map(|t| &t.kind),
        ),
        (
            Some(TokenKind::Ident(doc)),
            Some(TokenKind::LParen),
            Some(TokenKind::Ident(hidden)),
            Some(TokenKind::RParen),
        ) if doc == "doc" && hidden == "hidden"
    )
}

fn starts_declaration_item(tokens: &[Token], mut idx: usize) -> bool {
    while let Some(TokenKind::Ident(word)) = tokens.get(idx).map(|t| &t.kind) {
        match word.as_str() {
            "pub" => {
                idx += 1;
                if tokens.get(idx).map(|t| &t.kind) == Some(&TokenKind::LParen) {
                    idx = find_matching_close(tokens, idx);
                }
            }
            "async" | "unsafe" | "default" => idx += 1,
            "fn" | "mod" | "struct" | "enum" | "trait" | "impl" | "use" | "const" | "static"
            | "type" | "extern" | "macro_rules" => return true,
            _ => return false,
        }
    }
    false
}

fn skip_annotated_item(tokens: &[Token], mut idx: usize) -> usize {
    while idx < tokens.len()
        && tokens[idx].kind == TokenKind::Hash
        && tokens.get(idx + 1).map(|t| &t.kind) == Some(&TokenKind::LBracket)
    {
        idx = find_matching_close(tokens, idx + 1);
    }
    let is_decl = starts_declaration_item(tokens, idx);
    while idx < tokens.len() {
        match tokens[idx].kind {
            TokenKind::Semi => return idx + 1,
            TokenKind::Comma if !is_decl => return idx + 1,
            TokenKind::RBrace if !is_decl => return idx,
            TokenKind::LBrace => {
                let end = find_matching_close(tokens, idx);
                if !is_decl && tokens.get(end).map(|t| &t.kind) == Some(&TokenKind::Comma) {
                    return end + 1;
                }
                return end;
            }
            TokenKind::LParen | TokenKind::LBracket => {
                idx = find_matching_close(tokens, idx);
            }
            _ => idx += 1,
        }
    }
    tokens.len()
}

fn strip_cfg_test_items(tokens: &[Token]) -> Vec<Token> {
    let mut kept = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].kind == TokenKind::Hash && attr_is_cfg_test(tokens, i) {
            i = skip_annotated_item(tokens, i);
            continue;
        }
        kept.push(tokens[i].clone());
        i += 1;
    }
    kept
}

fn parse_use_tree(
    tokens: &[Token],
    mut idx: usize,
    prefix: &[String],
    out: &mut Vec<ModuleRef>,
) -> usize {
    let mut path = prefix.to_vec();
    let mut start_line = tokens.get(idx).map_or(0, |t| t.line);

    if tokens.get(idx).map(|t| &t.kind) == Some(&TokenKind::ColonColon) {
        idx += 1;
    }

    loop {
        match tokens.get(idx).map(|t| &t.kind) {
            Some(TokenKind::Ident(seg)) => {
                if path.len() == prefix.len() {
                    start_line = tokens[idx].line;
                }
                if seg == "self" && !path.is_empty() {
                    idx += 1;
                    out.push(ModuleRef {
                        segments: path.clone(),
                        line: start_line,
                    });
                    return skip_optional_alias(tokens, idx);
                }
                path.push(seg.clone());
                idx += 1;
                if tokens.get(idx).map(|t| &t.kind) == Some(&TokenKind::ColonColon) {
                    idx += 1;
                } else {
                    if !path.is_empty() {
                        out.push(ModuleRef {
                            segments: path,
                            line: start_line,
                        });
                    }
                    return skip_optional_alias(tokens, idx);
                }
            }
            Some(TokenKind::LBrace) => {
                idx += 1;
                while idx < tokens.len() && tokens[idx].kind != TokenKind::RBrace {
                    if tokens[idx].kind == TokenKind::Comma {
                        idx += 1;
                        continue;
                    }
                    idx = parse_use_tree(tokens, idx, &path, out);
                }
                if tokens.get(idx).map(|t| &t.kind) == Some(&TokenKind::RBrace) {
                    idx += 1;
                }
                return idx;
            }
            Some(TokenKind::Other) => {
                // Glob import `*`.
                idx += 1;
                if !path.is_empty() {
                    out.push(ModuleRef {
                        segments: path,
                        line: start_line,
                    });
                }
                return idx;
            }
            _ => {
                if !path.is_empty() {
                    out.push(ModuleRef {
                        segments: path,
                        line: start_line,
                    });
                }
                return idx;
            }
        }
    }
}

fn skip_optional_alias(tokens: &[Token], idx: usize) -> usize {
    if matches!(
        tokens.get(idx).map(|t| &t.kind),
        Some(TokenKind::Ident(s)) if s == "as"
    ) {
        return (idx + 2).min(tokens.len());
    }
    idx
}

fn extract_references(tokens: &[Token]) -> Vec<ModuleRef> {
    let mut refs = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let prev = i.checked_sub(1).and_then(|p| tokens.get(p));
        let preceded_by_path_sep = matches!(
            prev.map(|t| &t.kind),
            Some(TokenKind::ColonColon | TokenKind::Dot)
        );
        match &tokens[i].kind {
            TokenKind::Ident(s) if s == "use" && !preceded_by_path_sep => {
                i = parse_use_tree(tokens, i + 1, &[], &mut refs);
                while i < tokens.len() && tokens[i].kind != TokenKind::Semi {
                    i += 1;
                }
                i += 1;
                continue;
            }
            TokenKind::Ident(s) if s == "extern" && !preceded_by_path_sep => {
                if let (
                    Some(Token {
                        kind: TokenKind::Ident(c),
                        ..
                    }),
                    Some(Token {
                        kind: TokenKind::Ident(name),
                        line,
                    }),
                ) = (tokens.get(i + 1), tokens.get(i + 2))
                {
                    if c == "crate" {
                        refs.push(ModuleRef {
                            segments: vec![name.clone()],
                            line: *line,
                        });
                        i += 3;
                        continue;
                    }
                }
            }
            TokenKind::Ident(_) if !preceded_by_path_sep => {
                if tokens.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::ColonColon) {
                    let (segments, next_i) = read_inline_path(tokens, i);
                    refs.push(ModuleRef {
                        segments,
                        line: tokens[i].line,
                    });
                    i = next_i;
                    continue;
                }
            }
            TokenKind::ColonColon => {
                // Global path such as `::git2::Repository` or `::ratatui::layout::Rect`.
                let is_leading = !matches!(prev.map(|t| &t.kind), Some(TokenKind::Ident(_)));
                if is_leading
                    && matches!(
                        tokens.get(i + 1).map(|t| &t.kind),
                        Some(TokenKind::Ident(_))
                    )
                    && tokens.get(i + 2).map(|t| &t.kind) == Some(&TokenKind::ColonColon)
                {
                    let (segments, next_i) = read_inline_path(tokens, i + 1);
                    refs.push(ModuleRef {
                        segments,
                        line: tokens[i + 1].line,
                    });
                    i = next_i;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    refs
}

fn read_inline_path(tokens: &[Token], start: usize) -> (Vec<String>, usize) {
    let mut segments = Vec::new();
    let mut i = start;
    while let Some(TokenKind::Ident(seg)) = tokens.get(i).map(|t| &t.kind) {
        segments.push(seg.clone());
        i += 1;
        if tokens.get(i).map(|t| &t.kind) == Some(&TokenKind::ColonColon) {
            i += 1;
        } else {
            break;
        }
    }
    (segments, i)
}

fn extract_top_level_pub_mods(tokens: &[Token]) -> Vec<PubModDecl> {
    let mut decls = Vec::new();
    let mut i = 0;
    let mut depth = 0usize;
    let mut doc_hidden = false;
    let mut cfg_test = false;

    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::LBrace => {
                depth += 1;
                doc_hidden = false;
                cfg_test = false;
                i += 1;
            }
            TokenKind::RBrace => {
                depth = depth.saturating_sub(1);
                doc_hidden = false;
                cfg_test = false;
                i += 1;
            }
            TokenKind::Hash
                if depth == 0
                    && tokens.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::LBracket) =>
            {
                if attr_is_doc_hidden(tokens, i) {
                    doc_hidden = true;
                }
                if attr_is_cfg_test(tokens, i) {
                    cfg_test = true;
                }
                i = find_matching_close(tokens, i + 1);
            }
            TokenKind::Ident(s) if depth == 0 && s == "pub" => {
                if let (
                    Some(Token {
                        kind: TokenKind::Ident(m),
                        ..
                    }),
                    Some(Token {
                        kind: TokenKind::Ident(name),
                        ..
                    }),
                ) = (tokens.get(i + 1), tokens.get(i + 2))
                {
                    if m == "mod" {
                        decls.push(PubModDecl {
                            name: name.clone(),
                            line: tokens[i].line,
                            doc_hidden,
                            cfg_test,
                        });
                        doc_hidden = false;
                        cfg_test = false;
                        i += 3;
                        continue;
                    }
                }
                doc_hidden = false;
                cfg_test = false;
                i += 1;
            }
            _ => {
                if depth == 0 {
                    doc_hidden = false;
                    cfg_test = false;
                }
                i += 1;
            }
        }
    }
    decls
}

fn parse_top_level_pub_item(
    tokens: &[Token],
    pub_idx: usize,
    doc_hidden: bool,
    cfg_test: bool,
    out: &mut Vec<PubItemDecl>,
) -> usize {
    let line = tokens[pub_idx].line;
    let mut idx = pub_idx + 1;
    // Skip restricted visibility such as `pub(crate)` or `pub(super)`.
    if tokens.get(idx).map(|t| &t.kind) == Some(&TokenKind::LParen) {
        return find_matching_close(tokens, idx);
    }
    while let Some(TokenKind::Ident(word)) = tokens.get(idx).map(|t| &t.kind) {
        if matches!(word.as_str(), "async" | "unsafe" | "default") {
            idx += 1;
        } else {
            break;
        }
    }
    if matches!(
        (
            tokens.get(idx).map(|t| &t.kind),
            tokens.get(idx + 1).map(|t| &t.kind),
        ),
        (Some(TokenKind::Ident(k)), Some(TokenKind::Ident(next)))
            if k == "const" && next == "fn"
    ) {
        idx += 1;
    }
    let Some(TokenKind::Ident(kind)) = tokens.get(idx).map(|t| &t.kind) else {
        return idx;
    };
    match kind.as_str() {
        "use" => {
            let mut refs = Vec::new();
            let next_i = parse_use_tree(tokens, idx + 1, &[], &mut refs);
            for reference in refs {
                out.push(PubItemDecl {
                    item: PubItemKind::Use(reference.segments),
                    line: reference.line,
                    doc_hidden,
                    cfg_test,
                });
            }
            next_i
        }
        "mod" => {
            if let Some(TokenKind::Ident(name)) = tokens.get(idx + 1).map(|t| &t.kind) {
                out.push(PubItemDecl {
                    item: PubItemKind::Mod(name.clone()),
                    line,
                    doc_hidden,
                    cfg_test,
                });
                return idx + 2;
            }
            idx + 1
        }
        "fn" | "struct" | "enum" | "trait" | "type" | "const" | "static" => {
            if let Some(TokenKind::Ident(name)) = tokens.get(idx + 1).map(|t| &t.kind) {
                out.push(PubItemDecl {
                    item: PubItemKind::Other {
                        kind: kind.clone(),
                        name: name.clone(),
                    },
                    line,
                    doc_hidden,
                    cfg_test,
                });
                return idx + 2;
            }
            idx + 1
        }
        _ => idx + 1,
    }
}

fn extract_top_level_pub_items(tokens: &[Token]) -> Vec<PubItemDecl> {
    let mut decls = Vec::new();
    let mut i = 0;
    let mut depth = 0usize;
    let mut doc_hidden = false;
    let mut cfg_test = false;

    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::LBrace => {
                depth += 1;
                doc_hidden = false;
                cfg_test = false;
                i += 1;
            }
            TokenKind::RBrace => {
                depth = depth.saturating_sub(1);
                doc_hidden = false;
                cfg_test = false;
                i += 1;
            }
            TokenKind::Hash
                if depth == 0
                    && tokens.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::LBracket) =>
            {
                doc_hidden |= attr_is_doc_hidden(tokens, i);
                cfg_test |= attr_is_cfg_test(tokens, i);
                i = find_matching_close(tokens, i + 1);
            }
            TokenKind::Ident(s) if depth == 0 && s == "pub" => {
                i = parse_top_level_pub_item(tokens, i, doc_hidden, cfg_test, &mut decls);
                doc_hidden = false;
                cfg_test = false;
            }
            _ => {
                if depth == 0 {
                    doc_hidden = false;
                    cfg_test = false;
                }
                i += 1;
            }
        }
    }
    decls
}

fn collect_rs_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_rs_files_inner(dir, &mut files);
    files.sort();
    files
}

fn collect_rs_files_inner(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read directory {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_rs_files_inner(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Converts a path under `src/` into its crate module path segments (e.g.
/// `src/diff/highlight/mod.rs` -> `["diff", "highlight"]`, `src/lib.rs` -> `[]`).
fn module_path_for_file(src_root: &Path, file: &Path) -> Vec<String> {
    let rel = file.strip_prefix(src_root).expect("file under src/");
    let mut parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let last = parts.pop().expect("non-empty path");
    let stem = last.strip_suffix(".rs").expect(".rs file");
    if stem != "mod" && stem != "lib" && stem != "main" {
        parts.push(stem.to_string());
    }
    parts
}

fn top_level_module(src_root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(src_root).expect("file under src/");
    let first = rel
        .components()
        .next()
        .expect("at least one component")
        .as_os_str()
        .to_string_lossy();
    first.strip_suffix(".rs").unwrap_or(&first).to_string()
}

fn is_test_only_file(file: &Path) -> bool {
    matches!(
        file.file_name().and_then(|n| n.to_str()),
        Some("tests.rs" | "test_utils.rs")
    )
}

/// Resolves a `crate::...`, `self::...`, or `super::...` reference into a crate-relative module path.
fn resolve_internal_path(file_module: &[String], segments: &[String]) -> Option<Vec<String>> {
    let first = segments.first()?.as_str();
    if first == "crate" {
        return Some(segments[1..].to_vec());
    }
    if first == "self" {
        let mut resolved = file_module.to_vec();
        resolved.extend_from_slice(&segments[1..]);
        return Some(resolved);
    }
    if first == "super" {
        let mut up = 0usize;
        while segments.get(up).map(String::as_str) == Some("super") {
            up += 1;
        }
        if up > file_module.len() {
            return None;
        }
        let mut resolved = file_module[..(file_module.len() - up)].to_vec();
        resolved.extend_from_slice(&segments[up..]);
        return Some(resolved);
    }
    None
}

fn path_starts_with(path: &[String], prefix: &[&str]) -> bool {
    path.len() >= prefix.len()
        && path
            .iter()
            .zip(prefix.iter())
            .all(|(a, b)| a.as_str() == *b)
}

fn matching_forbidden_prefix<'a>(
    file_module: &[String],
    segments: &[String],
    forbidden_prefixes: &[&'a [&'a str]],
) -> Option<&'a [&'a str]> {
    let resolved = resolve_internal_path(file_module, segments).unwrap_or_else(|| {
        let mut relative = file_module.to_vec();
        relative.extend_from_slice(segments);
        relative
    });
    forbidden_prefixes
        .iter()
        .copied()
        .find(|prefix| path_starts_with(&resolved, prefix))
}

fn rel_display(src_root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(src_root).unwrap_or(file);
    format!("src/{}", rel.display())
}

#[test]
fn module_dag_is_acyclic_and_enforced_in_production_code() {
    let dag: BTreeMap<&str, BTreeSet<&str>> = MODULE_DAG
        .iter()
        .map(|(m, deps)| (*m, deps.iter().copied().collect()))
        .collect();

    // 1. Verify the declared MODULE_DAG itself has no cycles (Kahn's algorithm).
    let mut in_degree: BTreeMap<&str, usize> = dag.keys().map(|&m| (m, 0)).collect();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (&module, deps) in &dag {
        for &dep in deps {
            assert!(
                dag.contains_key(dep),
                "MODULE_DAG entry `{module}` references unknown dependency `{dep}`"
            );
            *in_degree.get_mut(module).unwrap() += 1;
            dependents.entry(dep).or_default().push(module);
        }
    }
    let mut queue: Vec<&str> = in_degree
        .iter()
        .filter_map(|(&m, &deg)| (deg == 0).then_some(m))
        .collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop() {
        visited += 1;
        if let Some(nexts) = dependents.get(node) {
            for &next in nexts {
                let deg = in_degree.get_mut(next).unwrap();
                *deg -= 1;
                if *deg == 0 {
                    queue.push(next);
                }
            }
        }
    }
    assert_eq!(
        visited,
        dag.len(),
        "MODULE_DAG specification contains a dependency cycle"
    );

    // 2. Scan every production source file under src/ and check against MODULE_DAG.
    let src_root = src_dir();
    let mut violations = Vec::new();

    for file in collect_rs_files(&src_root) {
        let top = top_level_module(&src_root, &file);
        if COMPOSITION_ROOTS.contains(&top.as_str()) {
            continue;
        }
        let Some(allowed) = dag.get(top.as_str()) else {
            violations.push(format!(
                "{}: unregistered top-level module `{top}` — add it to MODULE_DAG in tests/architecture.rs",
                rel_display(&src_root, &file)
            ));
            continue;
        };
        if is_test_only_file(&file) {
            continue;
        }

        let content = fs::read_to_string(&file).expect("read source file");
        let prod_tokens = strip_cfg_test_items(&tokenize(&content));
        let file_module = module_path_for_file(&src_root, &file);

        for reference in extract_references(&prod_tokens) {
            let Some(resolved) = resolve_internal_path(&file_module, &reference.segments) else {
                continue;
            };
            let Some(target) = resolved.first().map(String::as_str) else {
                continue;
            };
            if target == top || !dag.contains_key(target) {
                continue;
            }
            if !allowed.contains(target) {
                violations.push(format!(
                    "{}:{}: `{top}` must not depend on `crate::{target}` (allowed: {allowed:?})",
                    rel_display(&src_root, &file),
                    reference.line,
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Architecture DAG violations:\n{}",
        violations.join("\n")
    );
}

fn check_forbidden_prefixes_for_file(
    src_root: &Path,
    file: &Path,
    forbidden_prefixes: &[&[&str]],
    violations: &mut Vec<String>,
) {
    let content = fs::read_to_string(file).expect("read ui file");
    let prod_tokens = strip_cfg_test_items(&tokenize(&content));
    let file_module = module_path_for_file(src_root, file);

    for reference in extract_references(&prod_tokens) {
        if let Some(prefix) =
            matching_forbidden_prefix(&file_module, &reference.segments, forbidden_prefixes)
        {
            violations.push(format!(
                "{}:{}: forbidden dependency on `crate::{}`",
                rel_display(src_root, file),
                reference.line,
                prefix.join("::")
            ));
        }
    }
}

#[test]
fn intra_ui_leaf_and_cycle_boundaries_hold() {
    let src_root = src_dir();
    let file_rules: &[(&str, &[&[&str]])] = &[
        (
            "ui/mod.rs",
            &[&["ui", "input"], &["ui", "mouse"], &["ui", "line_select"]],
        ),
        ("ui/markdown.rs", &[&["review"], &["session"], &["vcs"]]),
        (
            "ui/text.rs",
            &[&["review"], &["diff"], &["session"], &["vcs"]],
        ),
    ];
    let dir_rules: &[(&str, &[&[&str]])] = &[
        (
            "ui/state",
            &[
                &["ui", "views"],
                &["ui", "input"],
                &["ui", "mouse"],
                &["ui", "line_select"],
                &["ui", "editor"],
            ],
        ),
        (
            "ui/views",
            &[&["ui", "input"], &["ui", "mouse"], &["ui", "line_select"]],
        ),
    ];

    let mut violations = Vec::new();
    for &(rel_path, forbidden_prefixes) in file_rules {
        check_forbidden_prefixes_for_file(
            &src_root,
            &src_root.join(rel_path),
            forbidden_prefixes,
            &mut violations,
        );
    }
    for &(rel_dir, forbidden_prefixes) in dir_rules {
        for file in collect_rs_files(&src_root.join(rel_dir)) {
            if is_test_only_file(&file) {
                continue;
            }
            check_forbidden_prefixes_for_file(
                &src_root,
                &file,
                forbidden_prefixes,
                &mut violations,
            );
        }
    }

    assert!(
        violations.is_empty(),
        "Intra-UI architecture boundary violations:\n{}",
        violations.join("\n")
    );
}

fn check_non_ui_file_containment(
    src_root: &Path,
    file: &Path,
    top: &str,
    all_tokens: &[Token],
    violations: &mut Vec<String>,
) {
    let file_module = module_path_for_file(src_root, file);
    let is_core = !COMPOSITION_ROOTS.contains(&top);

    for reference in extract_references(all_tokens) {
        if let Some(first) = reference.segments.first().map(String::as_str) {
            if TUI_CRATES.contains(&first) {
                violations.push(format!(
                    "{}:{}: TUI crate `{first}` is only allowed inside `src/ui/`",
                    rel_display(src_root, file),
                    reference.line,
                ));
            }
        }
        if !is_core {
            continue;
        }
        if let Some(resolved) = resolve_internal_path(&file_module, &reference.segments) {
            if resolved.first().map(String::as_str) == Some("ui") {
                violations.push(format!(
                    "{}:{}: core module `{top}` must not reference `crate::ui` (even in tests)",
                    rel_display(src_root, file),
                    reference.line,
                ));
            }
        }
    }
}

fn check_non_vcs_file_containment(
    src_root: &Path,
    file: &Path,
    all_tokens: &[Token],
    violations: &mut Vec<String>,
) {
    let prod_tokens = strip_cfg_test_items(all_tokens);
    for reference in extract_references(&prod_tokens) {
        let Some(first) = reference.segments.first().map(String::as_str) else {
            continue;
        };
        if VCS_CRATES.contains(&first) {
            violations.push(format!(
                "{}:{}: VCS crate `{first}` is only allowed inside `src/vcs/`",
                rel_display(src_root, file),
                reference.line,
            ));
        }
    }
}

#[test]
fn external_crates_and_ui_are_contained_to_owning_modules() {
    let src_root = src_dir();
    let mut violations = Vec::new();

    for file in collect_rs_files(&src_root) {
        let top = top_level_module(&src_root, &file);
        let content = fs::read_to_string(&file).expect("read source file");
        let all_tokens = tokenize(&content);

        if top != "ui" {
            check_non_ui_file_containment(&src_root, &file, &top, &all_tokens, &mut violations);
        }
        if top != "vcs" && !is_test_only_file(&file) {
            check_non_vcs_file_containment(&src_root, &file, &all_tokens, &mut violations);
        }
    }

    assert!(
        violations.is_empty(),
        "External crate / UI containment violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn visibility_hygiene_prevents_accidental_pub_mod_leaks() {
    let src_root = src_dir();
    let mut violations = Vec::new();

    // 1. `src/lib.rs`: crate root public surface is strictly limited to
    //    `pub fn run`, `pub use crate::error::LumiereError`, and `#[doc(hidden)] pub mod bench_support`.
    let lib_src = fs::read_to_string(src_root.join("lib.rs")).expect("read src/lib.rs");
    for decl in extract_top_level_pub_items(&tokenize(&lib_src)) {
        if decl.cfg_test {
            continue;
        }
        let allowed = match &decl.item {
            PubItemKind::Mod(name) => name == "bench_support" && decl.doc_hidden,
            PubItemKind::Use(path) => {
                path.iter()
                    .map(String::as_str)
                    .eq(["crate", "error", "LumiereError"])
            }
            PubItemKind::Other { kind, name } => kind == "fn" && name == "run",
        };
        if !allowed {
            let desc = match &decl.item {
                PubItemKind::Mod(name) => format!("pub mod {name}"),
                PubItemKind::Use(path) => format!("pub use {}", path.join("::")),
                PubItemKind::Other { kind, name } => format!("pub {kind} {name}"),
            };
            violations.push(format!(
                "src/lib.rs:{}: unexpected crate-root public item `{desc}`",
                decl.line
            ));
        }
    }

    // 2. Internal module roots that must never expose bare `pub mod`.
    for rel_path in [
        "review/agent/mod.rs",
        "session/mod.rs",
        "ui/mod.rs",
        "ui/input/mod.rs",
    ] {
        let content = fs::read_to_string(src_root.join(rel_path)).expect("read module root");
        for decl in extract_top_level_pub_mods(&tokenize(&content)) {
            violations.push(format!(
                "src/{rel_path}:{}: internal submodule `{}` must not be `pub mod`",
                decl.line, decl.name
            ));
        }
    }

    // 3. `src/vcs/mod.rs`: no production `pub mod` (only `#[cfg(test)] pub mod test_utils`).
    let vcs_src = fs::read_to_string(src_root.join("vcs/mod.rs")).expect("read src/vcs/mod.rs");
    for decl in extract_top_level_pub_mods(&tokenize(&vcs_src)) {
        let allowed = decl.name == "test_utils" && decl.cfg_test;
        if !allowed {
            violations.push(format!(
                "src/vcs/mod.rs:{}: internal VCS submodule `{}` must not be `pub mod`",
                decl.line, decl.name
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "Visibility hygiene violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn scanner_handles_grouped_uses_inline_paths_literals_comments_and_cfg_test() {
    let sample = r##"
        // use crate::ui::Commented;
        /* nested /* use ratatui::prelude::*; */ git2::Repository::open(".") */
        const S1: &str = "crate::ui::InString";
        const S2: &str = r#"ratatui::layout::Rect"#;
        const C1: char = '"';
        const C2: char = '{';

        use crate::{
            diff::DiffLine,
            ui::{self, App as MyApp},
        };
        use super::review::Thread;
        use self::input::handle;
        use self::{mouse::X};
        extern crate crossterm;

        #[cfg(test)]
        fn helper_in_tests() {
            let _ = git2::Repository::open(".");
        }

        #[cfg(not(test))]
        fn prod_only_fn() {
            let _ = ::ratatui::layout::Rect::default();
            let _ = crate::session::RepoSession::default();
        }

        enum EnvMode {
            Live,
            #[cfg(test)]
            Fixed(Option<String>),
        }

        impl EnvMode {
            fn after_cfg_variant() {
                let _ = crate::error::LumiereError::default();
            }
        }

        #[cfg(test)]
        mod tests {
            use crate::vcs::GitBackend;
            use jj_lib::repo::Repo;
        }
    "##;

    let all_tokens = tokenize(sample);
    let prod_tokens = strip_cfg_test_items(&all_tokens);
    let paths: Vec<Vec<String>> = extract_references(&prod_tokens)
        .into_iter()
        .map(|r| r.segments)
        .collect();
    let has_path = |expected: &[&str]| {
        paths
            .iter()
            .any(|p| p.iter().map(String::as_str).eq(expected.iter().copied()))
    };

    for expected in [
        &["crate", "diff", "DiffLine"][..],
        &["crate", "ui"][..],
        &["crate", "ui", "App"][..],
        &["super", "review", "Thread"][..],
        &["crossterm"][..],
        &["ratatui", "layout", "Rect", "default"][..],
        &["crate", "session", "RepoSession", "default"][..],
        &["crate", "error", "LumiereError", "default"][..],
    ] {
        assert!(has_path(expected), "missing expected path {expected:?}");
    }

    // Commented, stringified, and #[cfg(test)]-only references must not appear in prod refs.
    for forbidden in ["git2", "jj_lib", "Commented", "InString", "GitBackend"] {
        assert!(
            !paths.iter().any(|p| p.iter().any(|seg| seg == forbidden)),
            "unexpected reference containing `{forbidden}`"
        );
    }

    // `super::review::Thread` inside `src/diff/mod.rs` resolves to `["review", "Thread"]`.
    let resolved = resolve_internal_path(
        &["diff".into()],
        &["super".into(), "review".into(), "Thread".into()],
    );
    assert_eq!(resolved, Some(vec!["review".into(), "Thread".into()]));

    // `use self::input::handle;`, `use self::{mouse::X};`, and bare `input::handle` match `ui::{input, mouse}`.
    let ui_forbidden: &[&[&str]] = &[&["ui", "input"], &["ui", "mouse"]];
    let ui_matches: Vec<&[&str]> = paths
        .iter()
        .filter_map(|segs| matching_forbidden_prefix(&["ui".into()], segs, ui_forbidden))
        .collect();
    assert!(ui_matches.contains(&&["ui", "input"][..]));
    assert!(ui_matches.contains(&&["ui", "mouse"][..]));
    assert_eq!(
        matching_forbidden_prefix(
            &["ui".into()],
            &["input".into(), "handle".into()],
            ui_forbidden,
        ),
        Some(&["ui", "input"][..])
    );
}

#[test]
fn pub_mod_scanner_classifies_visibility_attributes() {
    let sample = r"
        pub mod leaked;
        pub(crate) mod internal;
        #[doc(hidden)]
        pub mod bench_support {
            pub mod inner_ignored {}
        }
        #[cfg(test)]
        pub mod test_utils;
    ";
    let pub_mods: Vec<(String, bool, bool)> = extract_top_level_pub_mods(&tokenize(sample))
        .into_iter()
        .map(|d| (d.name, d.doc_hidden, d.cfg_test))
        .collect();
    assert_eq!(
        pub_mods,
        vec![
            ("leaked".into(), false, false),
            ("bench_support".into(), true, false),
            ("test_utils".into(), false, true),
        ]
    );
}

#[test]
fn pub_item_scanner_catches_top_level_pub_use_and_item_leaks_only() {
    let sample = r"
        pub use crate::error::LumiereError;
        pub use crate::session::{RepoSession, WorkspaceSession};
        pub(crate) use crate::ui::App;
        pub(super) fn internal_fn() {}
        pub struct LeakedStruct;
        pub async fn run_async() {}
        #[doc(hidden)]
        pub mod bench_support {
            pub use crate::diff::FileDiff;
            pub fn inner_ignored() {}
        }
        #[cfg(test)]
        pub use crate::vcs::test_utils;
    ";
    let items: Vec<(PubItemKind, bool, bool)> = extract_top_level_pub_items(&tokenize(sample))
        .into_iter()
        .map(|d| (d.item, d.doc_hidden, d.cfg_test))
        .collect();
    assert_eq!(
        items,
        vec![
            (
                PubItemKind::Use(vec!["crate".into(), "error".into(), "LumiereError".into()]),
                false,
                false,
            ),
            (
                PubItemKind::Use(vec!["crate".into(), "session".into(), "RepoSession".into()]),
                false,
                false,
            ),
            (
                PubItemKind::Use(vec![
                    "crate".into(),
                    "session".into(),
                    "WorkspaceSession".into(),
                ]),
                false,
                false,
            ),
            (
                PubItemKind::Other {
                    kind: "struct".into(),
                    name: "LeakedStruct".into(),
                },
                false,
                false,
            ),
            (
                PubItemKind::Other {
                    kind: "fn".into(),
                    name: "run_async".into(),
                },
                false,
                false,
            ),
            (PubItemKind::Mod("bench_support".into()), true, false),
            (
                PubItemKind::Use(vec!["crate".into(), "vcs".into(), "test_utils".into()]),
                false,
                true,
            ),
        ]
    );
}
