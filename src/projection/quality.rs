use std::collections::{BTreeMap, BTreeSet, VecDeque};

use tree_sitter::{Node, Parser, Tree};

use crate::diff::context::get_language_context;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SymbolQuality {
    pub complexity: usize,
    pub max_nesting: usize,
    pub sloc: usize,
    /// Identifier-normalized AST hash (rename-invariant) used for duplicate-body detection.
    pub body_hash: u64,
    /// Identifier-preserving AST hash (comment-insensitive) used to distinguish pure moves
    /// from in-place callee/field edits.
    pub exact_hash: u64,
    pub trivial_wrapper: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphErosion {
    pub max_cc: usize,
    pub high_cc_count: usize,
    pub deep_nesting_count: usize,
    pub trivial_wrapper_count: usize,
    pub duplicate_body_count: usize,
    pub cyclic_dependency_mass: f64,
    pub propagation_cost: f64,
    pub in_cycle: BTreeSet<String>,
    pub duplicate_nodes: BTreeSet<String>,
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

struct FnvHasher(u64);

impl FnvHasher {
    const fn new() -> Self {
        Self(FNV_OFFSET_BASIS)
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
        // Separate tokens so adjacent strings cannot collide.
        self.0 ^= 0xff;
        self.0 = self.0.wrapping_mul(FNV_PRIME);
    }

    const fn finish(&self) -> u64 {
        self.0
    }
}

fn is_branch_kind(kind: &str) -> bool {
    matches!(
        kind,
        "if_expression"
            | "if_statement"
            | "elif_clause"
            | "else_if_clause"
            | "match_arm"
            | "case_clause"
            | "switch_case"
            | "for_expression"
            | "for_statement"
            | "for_in_statement"
            | "while_expression"
            | "while_statement"
            | "loop_expression"
            | "catch_clause"
            | "except_clause"
            | "ternary_expression"
            | "conditional_expression"
            | "try_expression"
    )
}

fn is_nesting_kind(kind: &str) -> bool {
    matches!(
        kind,
        "if_expression"
            | "if_statement"
            | "match_expression"
            | "switch_statement"
            | "for_expression"
            | "for_statement"
            | "for_in_statement"
            | "while_expression"
            | "while_statement"
            | "loop_expression"
            | "try_statement"
            | "catch_clause"
            | "except_clause"
    )
}

fn is_call_kind(kind: &str) -> bool {
    matches!(
        kind,
        "call_expression" | "call" | "method_invocation" | "invocation_expression"
    )
}

fn is_identifier_kind(kind: &str) -> bool {
    matches!(
        kind,
        "identifier" | "field_identifier" | "property_identifier" | "shorthand_field_identifier"
    )
}

fn count_sloc(source: &str, start_row: usize, end_row: usize) -> usize {
    source
        .lines()
        .skip(start_row)
        .take(end_row.saturating_sub(start_row) + 1)
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty()
                && !trimmed.starts_with("//")
                && !trimmed.starts_with('#')
                && !trimmed.starts_with("/*")
                && !trimmed.starts_with('*')
        })
        .count()
}

struct WalkStats {
    branches: usize,
    max_nesting: usize,
    calls: usize,
    statements: usize,
    body_hasher: FnvHasher,
    exact_hasher: FnvHasher,
}

fn is_logical_binary_operator(node: Node<'_>, source: &[u8]) -> bool {
    if let Some(op) = node.child_by_field_name("operator") {
        return op
            .utf8_text(source)
            .is_ok_and(|text| matches!(text, "&&" | "||" | "and" | "or"));
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if !child.is_named()
            && child
                .utf8_text(source)
                .is_ok_and(|text| matches!(text, "&&" | "||" | "and" | "or"))
        {
            return true;
        }
    }
    false
}

fn walk_span(
    node: Node<'_>,
    source: &[u8],
    start_row: usize,
    end_row: usize,
    nesting: usize,
    stats: &mut WalkStats,
) {
    let row_start = node.start_position().row;
    let row_end = node.end_position().row;
    if row_end < start_row || row_start > end_row {
        return;
    }
    let kind = node.kind();
    if kind.contains("comment") {
        return;
    }
    let next_nesting = if row_start >= start_row && row_end <= end_row {
        record_node_stats(node, kind, source, nesting, stats)
    } else {
        nesting
    };
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_span(child, source, start_row, end_row, next_nesting, stats);
    }
}

fn record_node_stats(
    node: Node<'_>,
    kind: &str,
    source: &[u8],
    nesting: usize,
    stats: &mut WalkStats,
) -> usize {
    if is_branch_kind(kind)
        || kind == "boolean_operator"
        || (kind == "binary_expression" && is_logical_binary_operator(node, source))
    {
        stats.branches += 1;
    }
    let next_nesting = if is_nesting_kind(kind) {
        let depth = nesting + 1;
        stats.max_nesting = stats.max_nesting.max(depth);
        depth
    } else {
        nesting
    };
    if is_call_kind(kind) {
        stats.calls += 1;
    }
    if kind.ends_with("_statement") || kind == "let_declaration" || kind == "return_expression" {
        stats.statements += 1;
    }
    let leaf_text = (node.child_count() == 0)
        .then(|| node.utf8_text(source).ok())
        .flatten();
    if is_identifier_kind(kind) {
        stats.body_hasher.write_bytes(b"$id");
    } else {
        stats.body_hasher.write_bytes(kind.as_bytes());
        if let Some(text) = leaf_text {
            stats.body_hasher.write_bytes(text.as_bytes());
        }
    }
    stats.exact_hasher.write_bytes(kind.as_bytes());
    if let Some(text) = leaf_text {
        stats.exact_hasher.write_bytes(text.as_bytes());
    }
    next_nesting
}

/// Parses `source` once using Lumiere's embedded Tree-sitter grammar for `path`.
pub fn parse_source_tree(path: &str, source: &str) -> Option<Tree> {
    let ctx = get_language_context(path)?;
    let mut parser = Parser::new();
    parser.set_language(&ctx.language).ok()?;
    parser.parse(source, None)
}

/// Computes quality metrics for a 1-based inclusive line span using a pre-parsed Tree-sitter tree.
pub fn analyze_symbol_in_tree(
    tree: Option<&Tree>,
    source: &str,
    start_line: usize,
    end_line: usize,
) -> SymbolQuality {
    let start_row = start_line.saturating_sub(1);
    let end_row = end_line.saturating_sub(1).max(start_row);
    let sloc = count_sloc(source, start_row, end_row);
    let Some(tree) = tree else {
        return SymbolQuality {
            complexity: 1,
            max_nesting: 0,
            sloc,
            body_hash: 0,
            exact_hash: 0,
            trivial_wrapper: false,
        };
    };
    let mut stats = WalkStats {
        branches: 0,
        max_nesting: 0,
        calls: 0,
        statements: 0,
        body_hasher: FnvHasher::new(),
        exact_hasher: FnvHasher::new(),
    };
    walk_span(
        tree.root_node(),
        source.as_bytes(),
        start_row,
        end_row,
        0,
        &mut stats,
    );
    let complexity = 1 + stats.branches;
    let trivial_wrapper = complexity == 1 && sloc <= 4 && stats.calls == 1 && stats.statements <= 1;
    SymbolQuality {
        complexity,
        max_nesting: stats.max_nesting,
        sloc,
        body_hash: stats.body_hasher.finish(),
        exact_hash: stats.exact_hasher.finish(),
        trivial_wrapper,
    }
}

/// Convenience helper for analyzing a single 1-based inclusive symbol span.
#[cfg(test)]
pub fn analyze_symbol_span(
    path: &str,
    source: &str,
    start_line: usize,
    end_line: usize,
) -> SymbolQuality {
    let tree = parse_source_tree(path, source);
    analyze_symbol_in_tree(tree.as_ref(), source, start_line, end_line)
}

struct Tarjan<'a> {
    adj: &'a BTreeMap<&'a str, Vec<&'a str>>,
    index: usize,
    indices: BTreeMap<&'a str, usize>,
    lowlink: BTreeMap<&'a str, usize>,
    on_stack: BTreeSet<&'a str>,
    stack: Vec<&'a str>,
    sccs: Vec<Vec<&'a str>>,
}

impl<'a> Tarjan<'a> {
    fn strongconnect(&mut self, v: &'a str) {
        let idx = self.index;
        self.index += 1;
        self.indices.insert(v, idx);
        self.lowlink.insert(v, idx);
        self.stack.push(v);
        self.on_stack.insert(v);

        let neighbors = self.adj.get(v).map_or(&[][..], Vec::as_slice);
        for &w in neighbors {
            let candidate = if !self.indices.contains_key(w) {
                self.strongconnect(w);
                self.lowlink.get(w).copied()
            } else if self.on_stack.contains(w) {
                self.indices.get(w).copied()
            } else {
                None
            };
            if let (Some(cand), Some(lv)) = (candidate, self.lowlink.get_mut(v)) {
                *lv = (*lv).min(cand);
            }
        }

        if self.lowlink.get(v) == self.indices.get(v) {
            let mut comp = Vec::new();
            while let Some(w) = self.stack.pop() {
                self.on_stack.remove(w);
                comp.push(w);
                if w == v {
                    break;
                }
            }
            self.sccs.push(comp);
        }
    }
}

fn compute_propagation_cost(adj: &BTreeMap<&str, Vec<&str>>, all_ids: &[&str]) -> f64 {
    let n = all_ids.len();
    if n == 0 {
        return 0.0;
    }
    let mut total_reachable = 0usize;
    for &start in all_ids {
        let mut visited = BTreeSet::from([start]);
        let mut queue = VecDeque::from([start]);
        while let Some(curr) = queue.pop_front() {
            let Some(nexts) = adj.get(curr) else {
                continue;
            };
            for &nxt in nexts {
                if visited.insert(nxt) {
                    queue.push_back(nxt);
                }
            }
        }
        total_reachable += visited.len();
    }
    total_reachable as f64 / (n * n) as f64
}

pub fn compute_graph_erosion(
    callable_nodes: &[(&str, &SymbolQuality)],
    all_node_ids: &[&str],
    edges: &[(&str, &str)],
) -> GraphErosion {
    let mut erosion = GraphErosion::default();
    let mut by_hash: BTreeMap<u64, Vec<&str>> = BTreeMap::new();
    for &(id, q) in callable_nodes {
        erosion.max_cc = erosion.max_cc.max(q.complexity);
        if q.complexity > 10 {
            erosion.high_cc_count += 1;
        }
        if q.max_nesting >= 4 {
            erosion.deep_nesting_count += 1;
        }
        if q.trivial_wrapper {
            erosion.trivial_wrapper_count += 1;
        }
        if q.body_hash != 0 && q.sloc >= 4 {
            by_hash.entry(q.body_hash).or_default().push(id);
        }
    }
    for group in by_hash.values().filter(|g| g.len() >= 2) {
        erosion.duplicate_body_count += group.len();
        for &id in group {
            erosion.duplicate_nodes.insert(id.to_owned());
        }
    }

    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for &id in all_node_ids {
        adj.entry(id).or_default();
    }
    for &(from, to) in edges {
        adj.entry(from).or_default().push(to);
    }

    let mut tarjan = Tarjan {
        adj: &adj,
        index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        on_stack: BTreeSet::new(),
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    for &id in all_node_ids {
        if !tarjan.indices.contains_key(id) {
            tarjan.strongconnect(id);
        }
    }

    let mut node_scc: BTreeMap<&str, usize> = BTreeMap::new();
    for (scc_idx, comp) in tarjan.sccs.iter().enumerate() {
        if comp.len() >= 2 {
            for &id in comp {
                node_scc.insert(id, scc_idx);
                erosion.in_cycle.insert(id.to_owned());
            }
        }
    }
    if !edges.is_empty() {
        let cyclic_edges = edges
            .iter()
            .filter(|&&(u, v)| node_scc.contains_key(u) && node_scc.get(u) == node_scc.get(v))
            .count();
        erosion.cyclic_dependency_mass = cyclic_edges as f64 / edges.len() as f64;
    }

    erosion.propagation_cost = compute_propagation_cost(&adj, all_node_ids);
    erosion
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_complexity_nesting_wrapper_and_rename_invariant_body_hash() {
        let src = "\
pub fn wrap(x: i32) -> i32 {
    inner(x)
}

pub fn branchy(a: i32, b: bool) -> i32 {
    if a > 0 {
        for i in 0..a {
            if b && i > 2 {
                return i;
            }
        }
    }
    0
}

pub fn branchy_renamed(n: i32, flag: bool) -> i32 {
    if n > 0 {
        for k in 0..n {
            if flag && k > 2 {
                return k;
            }
        }
    }
    0
}
";
        let w = analyze_symbol_span("src/lib.rs", src, 1, 3);
        assert_eq!(w.complexity, 1);
        assert!(w.trivial_wrapper);

        let b1 = analyze_symbol_span("src/lib.rs", src, 5, 14);
        let b2 = analyze_symbol_span("src/lib.rs", src, 16, 25);
        assert!(b1.complexity >= 5);
        assert_eq!(b1.max_nesting, 3);
        assert!(!b1.trivial_wrapper);
        assert_ne!(b1.body_hash, 0);
        assert_eq!(b1.body_hash, b2.body_hash);
        assert_ne!(b1.exact_hash, b2.exact_hash);

        // Nested binary expressions and string literals containing "&&" must not inflate CC.
        let expr_src = "\
fn nested(a: bool, b: bool, s: &str) -> bool {
    let x = (a && b) == true;
    x && s == \"a && b\"
}
";
        let expr_q = analyze_symbol_span("src/expr.rs", expr_src, 1, 4);
        assert_eq!(expr_q.complexity, 3); // 1 base + 2 real `&&` operators

        // Python `and` / `or` boolean operators increment complexity.
        let py_src = "\
def check(a, b, c):
    if a and b or c:
        return True
    return False
";
        let py_q = analyze_symbol_span("src/check.py", py_src, 1, 4);
        assert_eq!(py_q.complexity, 4); // 1 base + if + and + or
    }

    #[test]
    fn computes_scc_cycles_and_propagation_cost() {
        let q = SymbolQuality {
            complexity: 12,
            max_nesting: 4,
            sloc: 10,
            body_hash: 42,
            exact_hash: 42,
            trivial_wrapper: false,
        };
        let q2 = SymbolQuality {
            complexity: 2,
            max_nesting: 1,
            sloc: 10,
            body_hash: 42,
            exact_hash: 99,
            trivial_wrapper: true,
        };
        let nodes = [("a", &q), ("b", &q2), ("c", &q2)];
        let all_ids = ["a", "b", "c"];
        let edges = vec![("a", "b"), ("b", "a"), ("b", "c")];
        let e = compute_graph_erosion(&nodes, &all_ids, &edges);
        assert_eq!(e.max_cc, 12);
        assert_eq!(e.high_cc_count, 1);
        assert_eq!(e.deep_nesting_count, 1);
        assert_eq!(e.trivial_wrapper_count, 2);
        assert_eq!(e.duplicate_body_count, 3);
        assert!(e.in_cycle.contains("a") && e.in_cycle.contains("b"));
        assert!(!e.in_cycle.contains("c"));
        assert!((e.cyclic_dependency_mass - (2.0 / 3.0)).abs() < 1e-6);
        assert!(e.propagation_cost > 0.6);
    }
}
