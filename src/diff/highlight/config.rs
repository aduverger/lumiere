use std::path::Path;
use std::sync::OnceLock;
use tree_sitter_highlight::HighlightConfiguration;

use super::queries::{
    BASH_HIGHLIGHTS, CPP_HIGHLIGHTS, CSS_HIGHLIGHTS, C_HIGHLIGHTS, GO_HIGHLIGHTS, HTML_HIGHLIGHTS,
    JSON_HIGHLIGHTS, JS_HIGHLIGHTS, KOTLIN_HIGHLIGHTS, MD_HIGHLIGHTS, MD_INJECTIONS,
    MD_INLINE_HIGHLIGHTS, PYTHON_HIGHLIGHTS, RUBY_HIGHLIGHTS, RUST_HIGHLIGHTS, TOML_HIGHLIGHTS,
    TSX_HIGHLIGHTS, TS_HIGHLIGHTS, ZIG_HIGHLIGHTS,
};

const CSHARP_HIGHLIGHTS: &str = tree_sitter_c_sharp::HIGHLIGHTS_QUERY;
const CSHARP_INJECTIONS: &str = tree_sitter_c_sharp::INJECTIONS_QUERY;
const ELIXIR_HIGHLIGHTS: &str = tree_sitter_elixir::HIGHLIGHTS_QUERY;
const JAVA_HIGHLIGHTS: &str = tree_sitter_java::HIGHLIGHTS_QUERY;
const SWIFT_HIGHLIGHTS: &str = tree_sitter_swift::HIGHLIGHTS_QUERY;

pub const HIGHLIGHT_NAMES: &[&str] = &[
    "attribute",
    "boolean",
    "comment",
    "constant",
    "constant.builtin",
    "constructor",
    "function",
    "function.builtin",
    "function.method",
    "function.macro",
    "keyword",
    "keyword.function",
    "label",
    "markup.code",
    "markup.delimiter",
    "markup.emphasis",
    "markup.heading",
    "markup.heading.1",
    "markup.heading.2",
    "markup.link",
    "markup.link.url",
    "markup.list",
    "markup.quote",
    "markup.strikethrough",
    "markup.strong",
    "module",
    "number",
    "operator",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "string",
    "string.special",
    "tag",
    "type",
    "type.builtin",
    "variable",
    "variable.builtin",
    "variable.parameter",
    "variable.member",
];

/// Theme-agnostic syntax token category produced by Tree-sitter highlighting.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightKind {
    Default,
    Comment,
    Keyword,
    String,
    Number,
    Function,
    FunctionMacro,
    Type,
    VariableBuiltin,
    VariableParameter,
    VariableMember,
    Module,
    Operator,
    Tag,
    Attribute,
    Label,
    Punctuation,
    MarkupHeading1,
    MarkupHeading2,
    MarkupHeading,
    MarkupStrong,
    MarkupEmphasis,
    MarkupStrikethrough,
    MarkupCode,
    MarkupLink,
    MarkupLinkUrl,
    MarkupQuote,
    MarkupList,
    MarkupDelimiter,
}

pub fn highlight_kind(index: usize) -> HighlightKind {
    match HIGHLIGHT_NAMES.get(index) {
        Some(&"comment") => HighlightKind::Comment,
        Some(&"keyword" | &"keyword.function") => HighlightKind::Keyword,
        Some(&"string" | &"string.special") => HighlightKind::String,
        Some(&"number" | &"boolean" | &"constant" | &"constant.builtin") => HighlightKind::Number,
        Some(&"function" | &"function.builtin" | &"function.method") => HighlightKind::Function,
        Some(&"function.macro") => HighlightKind::FunctionMacro,
        Some(&"type" | &"type.builtin" | &"constructor") => HighlightKind::Type,
        Some(&"variable.builtin") => HighlightKind::VariableBuiltin,
        Some(&"variable.parameter") => HighlightKind::VariableParameter,
        Some(&"variable.member" | &"property") => HighlightKind::VariableMember,
        Some(&"module") => HighlightKind::Module,
        Some(&"operator") => HighlightKind::Operator,
        Some(&"tag") => HighlightKind::Tag,
        Some(&"attribute") => HighlightKind::Attribute,
        Some(&"label") => HighlightKind::Label,
        Some(&"punctuation" | &"punctuation.bracket" | &"punctuation.delimiter") => {
            HighlightKind::Punctuation
        }
        Some(&"markup.heading.1") => HighlightKind::MarkupHeading1,
        Some(&"markup.heading.2") => HighlightKind::MarkupHeading2,
        Some(&"markup.heading") => HighlightKind::MarkupHeading,
        Some(&"markup.strong") => HighlightKind::MarkupStrong,
        Some(&"markup.emphasis") => HighlightKind::MarkupEmphasis,
        Some(&"markup.strikethrough") => HighlightKind::MarkupStrikethrough,
        Some(&"markup.code") => HighlightKind::MarkupCode,
        Some(&"markup.link") => HighlightKind::MarkupLink,
        Some(&"markup.link.url") => HighlightKind::MarkupLinkUrl,
        Some(&"markup.quote") => HighlightKind::MarkupQuote,
        Some(&"markup.list") => HighlightKind::MarkupList,
        Some(&"markup.delimiter") => HighlightKind::MarkupDelimiter,
        _ => HighlightKind::Default,
    }
}

const RUST_CONTEXT_KINDS: &[&str] = &[
    "function_item",
    "impl_item",
    "struct_item",
    "enum_item",
    "trait_item",
    "mod_item",
    "match_expression",
    "for_expression",
    "while_expression",
    "loop_expression",
    "if_expression",
    "closure_expression",
];

const TYPESCRIPT_CONTEXT_KINDS: &[&str] = &[
    "function_declaration",
    "method_definition",
    "class_declaration",
    "interface_declaration",
    "for_statement",
    "for_in_statement",
    "while_statement",
    "do_statement",
    "if_statement",
    "switch_statement",
    "try_statement",
    "arrow_function",
    "function_expression",
];

const JAVASCRIPT_CONTEXT_KINDS: &[&str] = &[
    "function_declaration",
    "method_definition",
    "class_declaration",
    "for_statement",
    "for_in_statement",
    "while_statement",
    "do_statement",
    "if_statement",
    "switch_statement",
    "try_statement",
    "arrow_function",
    "function_expression",
];

const PYTHON_CONTEXT_KINDS: &[&str] = &[
    "function_definition",
    "class_definition",
    "for_statement",
    "while_statement",
    "if_statement",
    "try_statement",
    "with_statement",
    "match_statement",
];

const GO_CONTEXT_KINDS: &[&str] = &[
    "function_declaration",
    "method_declaration",
    "type_declaration",
    "for_statement",
    "if_statement",
    "expression_switch_statement",
    "type_switch_statement",
    "select_statement",
];

const CSHARP_CONTEXT_KINDS: &[&str] = &[
    "namespace_declaration",
    "file_scoped_namespace_declaration",
    "class_declaration",
    "struct_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
    "union_declaration",
    "extension_declaration",
    "method_declaration",
    "constructor_declaration",
    "property_declaration",
    "for_statement",
    "foreach_statement",
    "while_statement",
    "do_statement",
    "if_statement",
    "switch_statement",
    "try_statement",
    "using_statement",
    "lock_statement",
];

const KOTLIN_CONTEXT_KINDS: &[&str] = &[
    "class_declaration",
    "object_declaration",
    "companion_object",
    "object_literal",
    "function_declaration",
    "secondary_constructor",
    "anonymous_initializer",
    "property_declaration",
    "getter",
    "setter",
    "for_statement",
    "while_statement",
    "do_while_statement",
    "if_expression",
    "when_expression",
    "try_expression",
    "lambda_literal",
    "anonymous_function",
];

const SWIFT_CONTEXT_KINDS: &[&str] = &[
    "class_declaration",
    "protocol_declaration",
    "function_declaration",
    "init_declaration",
    "deinit_declaration",
    "subscript_declaration",
    "property_declaration",
    "computed_getter",
    "computed_setter",
    "willset_clause",
    "didset_clause",
    "for_statement",
    "while_statement",
    "repeat_while_statement",
    "if_statement",
    "guard_statement",
    "switch_statement",
    "do_statement",
    "lambda_literal",
];

pub struct LanguageConfig {
    pub config: HighlightConfiguration,
}

pub struct LanguageContext {
    pub language: tree_sitter::Language,
    context_kind_ids: Vec<u16>,
}

impl LanguageContext {
    pub fn is_context_kind(&self, kind_id: u16) -> bool {
        self.context_kind_ids.contains(&kind_id)
    }
}

struct LanguageSpec {
    extensions: &'static [&'static str],
    filenames: &'static [&'static str],
    name: &'static str,
    grammar: fn() -> tree_sitter::Language,
    highlights: &'static str,
    injections: &'static str,
    context_kinds: &'static [&'static str],
    config: OnceLock<Option<LanguageConfig>>,
    context: OnceLock<Option<LanguageContext>>,
}

impl LanguageSpec {
    const fn new(
        extensions: &'static [&'static str],
        name: &'static str,
        grammar: fn() -> tree_sitter::Language,
        highlights: &'static str,
        context_kinds: &'static [&'static str],
    ) -> Self {
        Self {
            extensions,
            filenames: &[],
            name,
            grammar,
            highlights,
            injections: "",
            context_kinds,
            config: OnceLock::new(),
            context: OnceLock::new(),
        }
    }

    const fn with_filenames(mut self, filenames: &'static [&'static str]) -> Self {
        self.filenames = filenames;
        self
    }

    const fn with_injections(mut self, injections: &'static str) -> Self {
        self.injections = injections;
        self
    }

    fn config(&self) -> Option<&LanguageConfig> {
        self.config
            .get_or_init(|| {
                HighlightConfiguration::new(
                    (self.grammar)(),
                    self.name,
                    self.highlights,
                    self.injections,
                    "",
                )
                .ok()
                .map(|mut config| {
                    config.configure(HIGHLIGHT_NAMES);
                    LanguageConfig { config }
                })
            })
            .as_ref()
    }

    fn context(&self) -> Option<&LanguageContext> {
        if self.context_kinds.is_empty() {
            return None;
        }
        self.context
            .get_or_init(|| {
                let language = (self.grammar)();
                let context_kind_ids = self
                    .context_kinds
                    .iter()
                    .filter_map(|name| {
                        let id = language.id_for_node_kind(name, true);
                        (id != 0).then_some(id)
                    })
                    .collect();
                Some(LanguageContext {
                    language,
                    context_kind_ids,
                })
            })
            .as_ref()
    }
}

/// Unified Tree-sitter language registry initialized lazily per language so opening
/// one file only compiles the grammar it needs.
static LANGUAGES: [LanguageSpec; 22] = [
    LanguageSpec::new(
        &["ts", "mts", "cts"],
        "typescript",
        || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        TS_HIGHLIGHTS,
        TYPESCRIPT_CONTEXT_KINDS,
    ),
    LanguageSpec::new(
        &["tsx"],
        "tsx",
        || tree_sitter_typescript::LANGUAGE_TSX.into(),
        TSX_HIGHLIGHTS,
        TYPESCRIPT_CONTEXT_KINDS,
    ),
    LanguageSpec::new(
        &["js", "jsx", "mjs", "cjs"],
        "javascript",
        || tree_sitter_javascript::LANGUAGE.into(),
        JS_HIGHLIGHTS,
        JAVASCRIPT_CONTEXT_KINDS,
    ),
    LanguageSpec::new(
        &["rs"],
        "rust",
        || tree_sitter_rust::LANGUAGE.into(),
        RUST_HIGHLIGHTS,
        RUST_CONTEXT_KINDS,
    ),
    LanguageSpec::new(
        &["json"],
        "json",
        || tree_sitter_json::LANGUAGE.into(),
        JSON_HIGHLIGHTS,
        &[],
    )
    .with_filenames(&[
        ".eslintrc",
        ".prettierrc",
        ".babelrc",
        ".swcrc",
        "flake.lock",
    ]),
    LanguageSpec::new(
        &["py"],
        "python",
        || tree_sitter_python::LANGUAGE.into(),
        PYTHON_HIGHLIGHTS,
        PYTHON_CONTEXT_KINDS,
    ),
    LanguageSpec::new(
        &["go"],
        "go",
        || tree_sitter_go::LANGUAGE.into(),
        GO_HIGHLIGHTS,
        GO_CONTEXT_KINDS,
    ),
    LanguageSpec::new(
        &["css"],
        "css",
        || tree_sitter_css::LANGUAGE.into(),
        CSS_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["html"],
        "html",
        || tree_sitter_html::LANGUAGE.into(),
        HTML_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["toml"],
        "toml",
        || tree_sitter_toml_ng::LANGUAGE.into(),
        TOML_HIGHLIGHTS,
        &[],
    )
    .with_filenames(&["Cargo.lock", "poetry.lock", "uv.lock", "Pipfile"]),
    LanguageSpec::new(
        &["sh", "bash", "zsh"],
        "bash",
        || tree_sitter_bash::LANGUAGE.into(),
        BASH_HIGHLIGHTS,
        &[],
    )
    .with_filenames(&[
        ".bashrc",
        ".bash_profile",
        ".bash_login",
        ".bash_logout",
        ".profile",
        ".zshrc",
        ".zshenv",
        ".zprofile",
        ".zlogin",
        ".zlogout",
        ".envrc",
    ]),
    LanguageSpec::new(
        &["md", "mdx"],
        "markdown",
        || tree_sitter_md::LANGUAGE.into(),
        MD_HIGHLIGHTS,
        &[],
    )
    .with_injections(MD_INJECTIONS),
    LanguageSpec::new(
        &[],
        "markdown_inline",
        || tree_sitter_md::INLINE_LANGUAGE.into(),
        MD_INLINE_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["cs"],
        "c_sharp",
        || tree_sitter_c_sharp::LANGUAGE.into(),
        CSHARP_HIGHLIGHTS,
        CSHARP_CONTEXT_KINDS,
    )
    .with_injections(CSHARP_INJECTIONS),
    LanguageSpec::new(
        &["rb"],
        "ruby",
        || tree_sitter_ruby::LANGUAGE.into(),
        RUBY_HIGHLIGHTS,
        &[],
    )
    .with_filenames(&[
        "Gemfile",
        "Rakefile",
        "Guardfile",
        "Brewfile",
        "Podfile",
        "Fastfile",
        "Vagrantfile",
        "Dangerfile",
    ]),
    LanguageSpec::new(
        &["ex", "exs"],
        "elixir",
        || tree_sitter_elixir::LANGUAGE.into(),
        ELIXIR_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["java"],
        "java",
        || tree_sitter_java::LANGUAGE.into(),
        JAVA_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["zig"],
        "zig",
        || tree_sitter_zig::LANGUAGE.into(),
        ZIG_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["c", "h"],
        "c",
        || tree_sitter_c::LANGUAGE.into(),
        C_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["cpp", "cc", "cxx", "hpp", "hh", "hxx"],
        "cpp",
        || tree_sitter_cpp::LANGUAGE.into(),
        CPP_HIGHLIGHTS,
        &[],
    ),
    LanguageSpec::new(
        &["kt", "kts"],
        "kotlin",
        || tree_sitter_kotlin_ng::LANGUAGE.into(),
        KOTLIN_HIGHLIGHTS,
        KOTLIN_CONTEXT_KINDS,
    ),
    LanguageSpec::new(
        &["swift"],
        "swift",
        || tree_sitter_swift::LANGUAGE.into(),
        SWIFT_HIGHLIGHTS,
        SWIFT_CONTEXT_KINDS,
    ),
];

fn spec_for_file(filename: &str) -> Option<&'static LanguageSpec> {
    let path = Path::new(filename);
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if let Some(spec) = LANGUAGES
            .iter()
            .find(|language| language.filenames.contains(&name))
        {
            return Some(spec);
        }
    }
    let ext = path.extension().and_then(|e| e.to_str())?;
    LANGUAGES
        .iter()
        .find(|language| language.extensions.contains(&ext))
}

pub fn config_for_file(filename: &str) -> Option<&'static LanguageConfig> {
    spec_for_file(filename).and_then(LanguageSpec::config)
}

pub fn context_for_file(filename: &str) -> Option<&'static LanguageContext> {
    spec_for_file(filename).and_then(LanguageSpec::context)
}

#[cfg(test)]
pub(crate) fn primary_extensions() -> Vec<&'static str> {
    LANGUAGES
        .iter()
        .filter_map(|lang| lang.extensions.first().copied())
        .collect()
}

#[cfg(test)]
pub(crate) fn context_primary_extensions() -> Vec<&'static str> {
    LANGUAGES
        .iter()
        .filter(|lang| !lang.context_kinds.is_empty())
        .map(|lang| lang.extensions[0])
        .collect()
}

pub fn config_for_language(tag: &str) -> Option<&'static LanguageConfig> {
    let token = tag.split_whitespace().next()?.to_ascii_lowercase();
    let canonical = match token.as_str() {
        "c++" => "cpp",
        "c#" | "csharp" => "c_sharp",
        "shell" => "bash",
        "python3" | "py3" => "python",
        "golang" => "go",
        other => other,
    };
    LANGUAGES
        .iter()
        .find(|language| language.name == canonical || language.extensions.contains(&canonical))
        .and_then(LanguageSpec::config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_every_language_has_valid_highlight_and_context_rules() {
        for language in &LANGUAGES {
            assert!(
                language.config().is_some(),
                "highlight query failed to compile for {}",
                language.name
            );
            for extension in language.extensions {
                assert!(
                    config_for_file(&format!("sample.{extension}")).is_some(),
                    "no highlighting for .{} ({})",
                    extension,
                    language.name
                );
            }
            for filename in language.filenames {
                assert!(
                    config_for_file(filename).is_some(),
                    "no highlighting for {} ({})",
                    filename,
                    language.name
                );
            }
            if !language.context_kinds.is_empty() {
                let ctx = language.context().expect("context rules compile");
                assert_eq!(
                    ctx.context_kind_ids.len(),
                    language.context_kinds.len(),
                    "unknown context node kind in {}",
                    language.name
                );
                for extension in language.extensions {
                    assert!(
                        context_for_file(&format!("sample.{extension}")).is_some(),
                        "no context for .{} ({})",
                        extension,
                        language.name
                    );
                }
            }
        }
    }

    #[test]
    fn test_config_for_language_resolves_names_extensions_and_aliases() {
        for tag in [
            "py",
            "python",
            "Python3",
            "rust",
            "rs",
            "ts title=\"demo.ts\"",
            "typescript",
            "c++",
            "C#",
            "csharp",
            "shell",
            "zsh",
            "golang",
            "kt",
            "kts",
            "kotlin",
            "Kotlin",
            "swift",
            "Swift",
        ] {
            assert!(
                config_for_language(tag).is_some(),
                "expected config for {tag}"
            );
        }
        assert!(config_for_language("").is_none());
        assert!(config_for_language("   ").is_none());
        assert!(config_for_language("sql").is_none());
    }
}
