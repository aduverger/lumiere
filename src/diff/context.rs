use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use tree_sitter::{Language, Point, Tree, TreeCursor};

use super::expand_tabs;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextConfig {
    pub enabled: bool,
    pub max_lines: usize,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_lines: 5,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ContextLine {
    pub line_number: usize,
    pub content: String,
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
    "class_declaration",
    "struct_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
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

pub struct LanguageContext {
    pub language: Language,
    context_kind_ids: Vec<u16>,
}

impl LanguageContext {
    fn is_context_kind(&self, kind_id: u16) -> bool {
        self.context_kind_ids.contains(&kind_id)
    }
}

struct ContextRule {
    extensions: &'static [&'static str],
    grammar: fn() -> Language,
    kind_names: &'static [&'static str],
    compiled: OnceLock<LanguageContext>,
}

impl ContextRule {
    const fn new(
        extensions: &'static [&'static str],
        grammar: fn() -> Language,
        kind_names: &'static [&'static str],
    ) -> Self {
        Self {
            extensions,
            grammar,
            kind_names,
            compiled: OnceLock::new(),
        }
    }

    fn get(&self) -> &LanguageContext {
        self.compiled.get_or_init(|| {
            let language = (self.grammar)();
            let context_kind_ids = self
                .kind_names
                .iter()
                .filter_map(|name| {
                    let id = language.id_for_node_kind(name, true);
                    (id != 0).then_some(id)
                })
                .collect();
            LanguageContext {
                language,
                context_kind_ids,
            }
        })
    }
}

/// Initialized lazily per language so opening a Python file does not load
/// Rust/TypeScript/C# grammars.
static CONTEXT_RULES: [ContextRule; 7] = [
    ContextRule::new(
        &["rs"],
        || tree_sitter_rust::LANGUAGE.into(),
        RUST_CONTEXT_KINDS,
    ),
    ContextRule::new(
        &["ts"],
        || tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        TYPESCRIPT_CONTEXT_KINDS,
    ),
    ContextRule::new(
        &["tsx"],
        || tree_sitter_typescript::LANGUAGE_TSX.into(),
        TYPESCRIPT_CONTEXT_KINDS,
    ),
    ContextRule::new(
        &["js", "jsx"],
        || tree_sitter_javascript::LANGUAGE.into(),
        JAVASCRIPT_CONTEXT_KINDS,
    ),
    ContextRule::new(
        &["py"],
        || tree_sitter_python::LANGUAGE.into(),
        PYTHON_CONTEXT_KINDS,
    ),
    ContextRule::new(
        &["go"],
        || tree_sitter_go::LANGUAGE.into(),
        GO_CONTEXT_KINDS,
    ),
    ContextRule::new(
        &["cs"],
        || tree_sitter_c_sharp::LANGUAGE.into(),
        CSHARP_CONTEXT_KINDS,
    ),
];

pub fn get_language_context(filename: &str) -> Option<&'static LanguageContext> {
    let ext = Path::new(filename).extension().and_then(|e| e.to_str())?;
    CONTEXT_RULES
        .iter()
        .find(|rule| rule.extensions.contains(&ext))
        .map(ContextRule::get)
}

/// Returns the full source line containing `byte_offset` in O(line length).
fn line_at_byte(source: &str, byte_offset: usize) -> Option<&str> {
    if byte_offset > source.len() {
        return None;
    }
    let bytes = source.as_bytes();
    let start = bytes[..byte_offset]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    let end = bytes[byte_offset..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(source.len(), |rel| byte_offset + rel);
    let line = &source[start..end];
    Some(line.strip_suffix('\r').unwrap_or(line))
}

fn spans_scroll_row(node: tree_sitter::Node<'_>, scroll_position: usize) -> bool {
    node.start_position().row < scroll_position && node.end_position().row >= scroll_position
}

/// Advances `cursor` to the unique child spanning `scroll_position` (`start_row < row <= end_row`).
fn descend_to_spanning_child(cursor: &mut TreeCursor<'_>, scroll_position: usize) -> bool {
    let target = Point::new(scroll_position, 0);
    if cursor.goto_first_child_for_point(target).is_some() {
        if spans_scroll_row(cursor.node(), scroll_position) {
            return true;
        }
        // A sibling ending at exactly `(scroll_position, 0)` precedes the first child extending past it.
        if cursor.goto_previous_sibling() && spans_scroll_row(cursor.node(), scroll_position) {
            return true;
        }
        cursor.goto_parent();
        return false;
    }
    if cursor.goto_last_child() {
        if spans_scroll_row(cursor.node(), scroll_position) {
            return true;
        }
        cursor.goto_parent();
    }
    false
}

fn visit_enclosing_context_nodes(
    source: &str,
    filename: &str,
    trees: &HashMap<String, Tree>,
    scroll_position: usize,
    config: &ContextConfig,
    mut on_match: impl FnMut(usize, usize),
) {
    if !config.enabled || config.max_lines == 0 || source.is_empty() || scroll_position == 0 {
        return;
    }
    let Some(lang_ctx) = get_language_context(filename) else {
        return;
    };
    let Some(tree) = trees.get(filename) else {
        return;
    };

    let mut cursor = tree.walk();
    let mut emitted = 0usize;
    let mut last_row: Option<usize> = None;

    while descend_to_spanning_child(&mut cursor, scroll_position) {
        let node = cursor.node();
        if lang_ctx.is_context_kind(node.kind_id()) {
            let start_row = node.start_position().row;
            if last_row != Some(start_row) {
                last_row = Some(start_row);
                on_match(start_row, node.start_byte());
                emitted += 1;
                if emitted >= config.max_lines {
                    break;
                }
            }
        }
    }
}

/// Counts enclosing AST scope headers above `scroll_position` without allocating strings.
pub fn count_context_lines(
    source: &str,
    filename: &str,
    trees: &HashMap<String, Tree>,
    scroll_position: usize,
    config: &ContextConfig,
) -> usize {
    let mut count = 0;
    visit_enclosing_context_nodes(source, filename, trees, scroll_position, config, |_, _| {
        count += 1;
    });
    count
}

/// Enclosing AST scope headers above `scroll_position` that still span across it.
pub fn compute_context_lines(
    source: &str,
    filename: &str,
    trees: &HashMap<String, Tree>,
    scroll_position: usize,
    config: &ContextConfig,
    tab_width: usize,
) -> Vec<ContextLine> {
    let mut result = Vec::new();
    visit_enclosing_context_nodes(
        source,
        filename,
        trees,
        scroll_position,
        config,
        |start_row, start_byte| {
            if let Some(line_content) = line_at_byte(source, start_byte) {
                result.push(ContextLine {
                    line_number: start_row + 1,
                    content: expand_tabs(line_content, tab_width),
                });
            }
        },
    );
    result
}

#[cfg(test)]
mod tests {
    use tree_sitter::Parser;

    use super::*;

    fn parse_tree(filename: &str, source: &str) -> HashMap<String, Tree> {
        let mut tree_cache = HashMap::new();
        let Some(lang_ctx) = get_language_context(filename) else {
            return tree_cache;
        };
        let mut parser = Parser::new();
        if parser.set_language(&lang_ctx.language).is_err() {
            return tree_cache;
        }
        if let Some(tree) = parser.parse(source, None) {
            tree_cache.insert(filename.to_string(), tree);
        }
        tree_cache
    }

    #[test]
    fn test_rust_function_and_nested_scopes() {
        let config = ContextConfig::default();
        let source = "impl Foo {\n    fn bar() {\n        if true {\n            let x = 1;\n        }\n    }\n}";
        let trees = parse_tree("test.rs", source);

        assert!(compute_context_lines(source, "test.rs", &trees, 0, &config, 4).is_empty());

        let result = compute_context_lines(source, "test.rs", &trees, 3, &config, 4);
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].content, "impl Foo {");
        assert_eq!(result[0].line_number, 1);
        assert_eq!(result[1].content, "    fn bar() {");
        assert_eq!(result[2].content, "        if true {");

        let disabled = ContextConfig {
            enabled: false,
            max_lines: 5,
        };
        assert!(compute_context_lines(source, "test.rs", &trees, 3, &disabled, 4).is_empty());
    }

    #[test]
    fn test_all_language_context_rules_resolve_valid_kinds_and_python_nested_scopes() {
        for rule in &CONTEXT_RULES {
            let ctx = rule.get();
            assert_eq!(
                ctx.context_kind_ids.len(),
                rule.kind_names.len(),
                "unknown node kind in {:?}",
                rule.extensions
            );
        }

        let source = concat!(
            "class Calc:\n",
            "    def compute(self, x):\n",
            "        if x > 0:\n",
            "            return x + 1\n",
            "        return 0\n",
            "\n",
            "def second():\n",
            "    return 2\n",
        );
        let trees = parse_tree("calc.py", source);
        let config = ContextConfig::default();

        let at_return = compute_context_lines(source, "calc.py", &trees, 3, &config, 4);
        let lines: Vec<usize> = at_return.iter().map(|c| c.line_number).collect();
        assert_eq!(lines, vec![1, 2, 3]);
        assert_eq!(
            count_context_lines(source, "calc.py", &trees, 3, &config),
            3
        );

        let at_else_return = compute_context_lines(source, "calc.py", &trees, 4, &config, 4);
        assert_eq!(
            at_else_return
                .iter()
                .map(|c| c.line_number)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );

        assert!(compute_context_lines(source, "calc.py", &trees, 6, &config, 4).is_empty());
        let in_second = compute_context_lines(source, "calc.py", &trees, 7, &config, 4);
        assert_eq!(in_second.len(), 1);
        assert_eq!(in_second[0].line_number, 7);
    }

    #[test]
    fn test_unsupported_language_and_empty_source() {
        let config = ContextConfig::default();
        let trees = parse_tree("test.xyz", "some\ncontent\nhere");
        assert!(
            compute_context_lines("some\ncontent", "test.xyz", &trees, 1, &config, 4).is_empty()
        );

        let empty_trees = parse_tree("test.rs", "");
        assert!(compute_context_lines("", "test.rs", &empty_trees, 2, &config, 4).is_empty());
    }
}
