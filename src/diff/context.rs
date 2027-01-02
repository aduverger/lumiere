use tree_sitter::{Point, Tree, TreeCursor};

use super::expand_tabs;
use super::highlight::config::context_for_file;
pub use super::highlight::config::LanguageContext;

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

pub fn get_language_context(filename: &str) -> Option<&'static LanguageContext> {
    context_for_file(filename)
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
    tree: Option<&Tree>,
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
    let Some(tree) = tree else {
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
    tree: Option<&Tree>,
    scroll_position: usize,
    config: &ContextConfig,
) -> usize {
    let mut count = 0;
    visit_enclosing_context_nodes(source, filename, tree, scroll_position, config, |_, _| {
        count += 1;
    });
    count
}

/// Enclosing AST scope headers above `scroll_position` that still span across it.
pub fn compute_context_lines(
    source: &str,
    filename: &str,
    tree: Option<&Tree>,
    scroll_position: usize,
    config: &ContextConfig,
    tab_width: usize,
) -> Vec<ContextLine> {
    let mut result = Vec::new();
    visit_enclosing_context_nodes(
        source,
        filename,
        tree,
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

    fn parse_tree(filename: &str, source: &str) -> Option<Tree> {
        let lang_ctx = get_language_context(filename)?;
        let mut parser = Parser::new();
        parser.set_language(&lang_ctx.language).ok()?;
        parser.parse(source, None)
    }

    #[test]
    fn test_rust_function_and_nested_scopes() {
        let config = ContextConfig::default();
        let source = "impl Foo {\n    fn bar() {\n        if true {\n            let x = 1;\n        }\n    }\n}";
        let tree = parse_tree("test.rs", source);

        assert!(compute_context_lines(source, "test.rs", tree.as_ref(), 0, &config, 4).is_empty());

        let result = compute_context_lines(source, "test.rs", tree.as_ref(), 3, &config, 4);
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].content, "impl Foo {");
        assert_eq!(result[0].line_number, 1);
        assert_eq!(result[1].content, "    fn bar() {");
        assert_eq!(result[2].content, "        if true {");

        let disabled = ContextConfig {
            enabled: false,
            max_lines: 5,
        };
        assert!(
            compute_context_lines(source, "test.rs", tree.as_ref(), 3, &disabled, 4).is_empty()
        );
    }

    #[test]
    fn test_python_nested_scopes() {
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
        let tree = parse_tree("calc.py", source);
        let config = ContextConfig::default();

        let at_return = compute_context_lines(source, "calc.py", tree.as_ref(), 3, &config, 4);
        let lines: Vec<usize> = at_return.iter().map(|c| c.line_number).collect();
        assert_eq!(lines, vec![1, 2, 3]);
        assert_eq!(
            count_context_lines(source, "calc.py", tree.as_ref(), 3, &config),
            3
        );

        let at_else_return = compute_context_lines(source, "calc.py", tree.as_ref(), 4, &config, 4);
        assert_eq!(
            at_else_return
                .iter()
                .map(|c| c.line_number)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );

        assert!(compute_context_lines(source, "calc.py", tree.as_ref(), 6, &config, 4).is_empty());
        let in_second = compute_context_lines(source, "calc.py", tree.as_ref(), 7, &config, 4);
        assert_eq!(in_second.len(), 1);
        assert_eq!(in_second[0].line_number, 7);
    }

    #[test]
    fn test_unsupported_language_and_empty_source() {
        let config = ContextConfig::default();
        let tree = parse_tree("test.xyz", "some\ncontent\nhere");
        assert!(
            compute_context_lines("some\ncontent", "test.xyz", tree.as_ref(), 1, &config, 4)
                .is_empty()
        );

        let empty_tree = parse_tree("test.rs", "");
        assert!(
            compute_context_lines("", "test.rs", empty_tree.as_ref(), 2, &config, 4).is_empty()
        );
    }

    #[test]
    fn test_context_lines_cover_every_context_enabled_language() {
        let cases: &[(&str, &str, usize, &[usize])] = &[
            (
                "ts",
                "class A {\n  run(x: number) {\n    if (x > 0) {\n      return x;\n    }\n  }\n}\n",
                3,
                &[1, 2, 3],
            ),
            (
                "tsx",
                "function View() {\n  if (true) {\n    return <div />;\n  }\n}\n",
                2,
                &[1, 2],
            ),
            (
                "js",
                "class A {\n  run(x) {\n    for (const v of x) {\n      console.log(v);\n    }\n  }\n}\n",
                3,
                &[1, 2, 3],
            ),
            (
                "rs",
                "mod m {\n    fn f() {\n        let x = 1;\n    }\n}\n",
                2,
                &[1, 2],
            ),
            (
                "py",
                "class C:\n    def f(self):\n        return 1\n",
                2,
                &[1, 2],
            ),
            (
                "go",
                "package main\nfunc f(xs []int) int {\n\tfor _, x := range xs {\n\t\treturn x\n\t}\n\treturn 0\n}\n",
                3,
                &[2, 3],
            ),
            (
                "cs",
                "class C {\n    int M() {\n        if (true) {\n            return 1;\n        }\n    }\n}\n",
                3,
                &[1, 2, 3],
            ),
            (
                "kt",
                "class C {\n    fun m(x: Int): Int {\n        if (x > 0) {\n            return x\n        }\n        return 0\n    }\n}\n",
                3,
                &[1, 2, 3],
            ),
            (
                "swift",
                "struct S {\n    func m(x: Int) -> Int {\n        if x > 0 {\n            return x\n        }\n        return 0\n    }\n}\n",
                3,
                &[1, 2, 3],
            ),
        ];

        let tested: Vec<&str> = cases.iter().map(|(ext, _, _, _)| *ext).collect();
        assert_eq!(
            tested,
            crate::diff::highlight::config::context_primary_extensions()
        );

        let config = ContextConfig::default();
        for &(ext, source, scroll_row, expected_lines) in cases {
            let filename = format!("sample.{ext}");
            let tree = parse_tree(&filename, source).expect("parse tree");
            let ctx = compute_context_lines(source, &filename, Some(&tree), scroll_row, &config, 4);
            let lines: Vec<usize> = ctx.iter().map(|line| line.line_number).collect();
            assert_eq!(lines, expected_lines, "context lines for {filename}");
            assert_eq!(
                count_context_lines(source, &filename, Some(&tree), scroll_row, &config),
                expected_lines.len(),
                "context count for {filename}"
            );
        }
    }

    #[test]
    fn test_context_lines_survive_malformed_syntax() {
        let source = "let bad = @@@ `unrecognized;\nfn valid() {\n    if true {\n        let x = 1;\n    }\n}\n";
        let tree = parse_tree("broken.rs", source).expect("parse tree");
        let config = ContextConfig::default();
        let ctx = compute_context_lines(source, "broken.rs", Some(&tree), 3, &config, 4);
        let lines: Vec<usize> = ctx.iter().map(|line| line.line_number).collect();
        assert_eq!(lines, vec![2, 3]);
    }

    #[test]
    fn test_csharp_file_scoped_namespace_union_and_extension_contexts() {
        let config = ContextConfig::default();

        let union_source = concat!(
            "namespace Demo;\n",
            "\n",
            "public union Shape(Circle, Rect)\n",
            "{\n",
            "    public int Area()\n",
            "    {\n",
            "        return 1;\n",
            "    }\n",
            "}\n",
        );
        let union_tree = parse_tree("Shape.cs", union_source).expect("parse union");
        let union_ctx =
            compute_context_lines(union_source, "Shape.cs", Some(&union_tree), 6, &config, 4);
        let union_lines: Vec<usize> = union_ctx.iter().map(|line| line.line_number).collect();
        assert_eq!(union_lines, vec![1, 3, 5]);

        let ext_source = concat!(
            "namespace Demo;\n",
            "\n",
            "public static class StringExt\n",
            "{\n",
            "    extension(string value)\n",
            "    {\n",
            "        public int Len()\n",
            "        {\n",
            "            return value.Length;\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        let ext_tree = parse_tree("StringExt.cs", ext_source).expect("parse extension");
        let ext_ctx =
            compute_context_lines(ext_source, "StringExt.cs", Some(&ext_tree), 8, &config, 4);
        let ext_lines: Vec<usize> = ext_ctx.iter().map(|line| line.line_number).collect();
        assert_eq!(ext_lines, vec![1, 3, 5, 7]);
    }

    #[test]
    fn test_kotlin_and_swift_nested_contexts() {
        let config = ContextConfig::default();

        let kt_source = concat!(
            "class Store {\n",
            "    companion object {\n",
            "        fun find(id: Int): String {\n",
            "            return when (id) {\n",
            "                0 -> \"root\"\n",
            "                else -> \"other\"\n",
            "            }\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        let kt_tree = parse_tree("Store.kt", kt_source).expect("parse kotlin");
        let kt_ctx = compute_context_lines(kt_source, "Store.kt", Some(&kt_tree), 4, &config, 4);
        let kt_lines: Vec<usize> = kt_ctx.iter().map(|line| line.line_number).collect();
        assert_eq!(kt_lines, vec![1, 2, 3, 4]);

        let swift_source = concat!(
            "actor Cache {\n",
            "    var summary: String {\n",
            "        get {\n",
            "            do {\n",
            "                return \"ok\"\n",
            "            }\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        let swift_tree = parse_tree("Cache.swift", swift_source).expect("parse swift");
        let swift_ctx = compute_context_lines(
            swift_source,
            "Cache.swift",
            Some(&swift_tree),
            4,
            &config,
            4,
        );
        let swift_lines: Vec<usize> = swift_ctx.iter().map(|line| line.line_number).collect();
        assert_eq!(swift_lines, vec![1, 2, 3, 4]);

        let swift_ext_source = concat!(
            "protocol Greetable {\n",
            "    func greet() -> String\n",
            "}\n",
            "extension String: Greetable {\n",
            "    func greet() -> String {\n",
            "        switch self {\n",
            "        default:\n",
            "            return self\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        let swift_ext_tree = parse_tree("Greetable.swift", swift_ext_source).expect("parse swift");
        let swift_ext_ctx = compute_context_lines(
            swift_ext_source,
            "Greetable.swift",
            Some(&swift_ext_tree),
            7,
            &config,
            4,
        );
        let swift_ext_lines: Vec<usize> =
            swift_ext_ctx.iter().map(|line| line.line_number).collect();
        assert_eq!(swift_ext_lines, vec![4, 5, 6]);
    }
}
