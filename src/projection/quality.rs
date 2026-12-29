use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::{Node, Parser, Point, Tree};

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

fn count_sloc_lines(lines: &[&str], start_row: usize, end_row: usize) -> usize {
    let start = start_row.min(lines.len());
    let end = (end_row + 1).min(lines.len());
    lines[start..end]
        .iter()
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

/// Parses `source` once using Lumiere's embedded Tree-sitter grammar for `path`, reusing
/// `parser` across files to avoid repeated parser allocation.
pub(crate) fn parse_source_tree_with(
    parser: &mut Parser,
    path: &str,
    source: &str,
) -> Option<Tree> {
    let ctx = get_language_context(path)?;
    parser.set_language(&ctx.language).ok()?;
    parser.parse(source, None)
}

#[cfg(test)]
/// Parses `source` once using Lumiere's embedded Tree-sitter grammar for `path`.
pub fn parse_source_tree(path: &str, source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parse_source_tree_with(&mut parser, path, source)
}

/// Computes quality metrics for a 1-based inclusive line span using a pre-parsed Tree-sitter tree
/// and pre-split source lines.
pub(crate) fn analyze_symbol_in_tree_lines(
    tree: Option<&Tree>,
    source: &str,
    lines: &[&str],
    start_line: usize,
    end_line: usize,
) -> SymbolQuality {
    let start_row = start_line.saturating_sub(1);
    let end_row = end_line.saturating_sub(1).max(start_row);
    let sloc = count_sloc_lines(lines, start_row, end_row);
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
    let start_node = tree
        .root_node()
        .descendant_for_point_range(Point::new(start_row, 0), Point::new(end_row, usize::MAX))
        .unwrap_or_else(|| tree.root_node());
    walk_span(
        start_node,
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
    let lines: Vec<&str> = source.lines().collect();
    analyze_symbol_in_tree_lines(tree.as_ref(), source, &lines, start_line, end_line)
}

struct DenseTarjan<'a> {
    adj: &'a [Vec<usize>],
    next_index: usize,
    indices: Vec<Option<usize>>,
    lowlink: Vec<usize>,
    on_stack: Vec<bool>,
    stack: Vec<usize>,
    sccs: Vec<Vec<usize>>,
}

impl<'a> DenseTarjan<'a> {
    fn new(adj: &'a [Vec<usize>]) -> Self {
        let n = adj.len();
        Self {
            adj,
            next_index: 0,
            indices: vec![None; n],
            lowlink: vec![0; n],
            on_stack: vec![false; n],
            stack: Vec::with_capacity(n.min(256)),
            sccs: Vec::new(),
        }
    }

    fn run(mut self) -> Vec<Vec<usize>> {
        for v in 0..self.adj.len() {
            if self.indices[v].is_none() {
                self.strongconnect(v);
            }
        }
        self.sccs
    }

    fn strongconnect(&mut self, v: usize) {
        let idx = self.next_index;
        self.next_index += 1;
        self.indices[v] = Some(idx);
        self.lowlink[v] = idx;
        self.stack.push(v);
        self.on_stack[v] = true;

        for &w in &self.adj[v] {
            if self.indices[w].is_none() {
                self.strongconnect(w);
                self.lowlink[v] = self.lowlink[v].min(self.lowlink[w]);
            } else if self.on_stack[w] {
                if let Some(w_idx) = self.indices[w] {
                    self.lowlink[v] = self.lowlink[v].min(w_idx);
                }
            }
        }

        if self.indices[v] == Some(self.lowlink[v]) {
            let mut comp = Vec::new();
            while let Some(w) = self.stack.pop() {
                self.on_stack[w] = false;
                comp.push(w);
                if w == v {
                    break;
                }
            }
            self.sccs.push(comp);
        }
    }
}

fn or_bitset_row(reach: &mut [u64], dst_row: usize, src_row: usize, words: usize) {
    for w in 0..words {
        reach[dst_row + w] |= reach[src_row + w];
    }
}

fn count_reachable_in_row(reach_row: &[u64], sccs: &[Vec<usize>]) -> usize {
    let mut reachable_nodes = 0_usize;
    for (w, &word) in reach_row.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let tz = bits.trailing_zeros() as usize;
            reachable_nodes += sccs[w * 64 + tz].len();
            bits &= bits - 1;
        }
    }
    reachable_nodes
}

/// Computes exact propagation cost (fraction of ordered node pairs `(u, v)` with a path
/// `u ->* v`, including `u == v`) in `O((S + E) * S / 64)` via SCC condensation bitsets.
/// Tarjan emits `sccs` in reverse topological order (sinks first), so every cross-SCC target
/// `target_scc < scc_idx` already has its complete reachability bitset computed.
fn compute_propagation_cost_condensed(
    adj: &[Vec<usize>],
    sccs: &[Vec<usize>],
    node_scc: &[usize],
) -> f64 {
    let n = adj.len();
    let num_sccs = sccs.len();
    if n == 0 || num_sccs == 0 {
        return 0.0;
    }

    let words = num_sccs.div_ceil(64);
    let mut reach = vec![0_u64; num_sccs * words];
    let mut total_reachable = 0_usize;

    for (scc_idx, comp) in sccs.iter().enumerate() {
        let row_start = scc_idx * words;
        reach[row_start + (scc_idx / 64)] |= 1_u64 << (scc_idx % 64);

        for &u in comp {
            for &v in &adj[u] {
                let target_scc = node_scc[v];
                if target_scc != scc_idx {
                    or_bitset_row(&mut reach, row_start, target_scc * words, words);
                }
            }
        }

        let reachable_nodes = count_reachable_in_row(&reach[row_start..row_start + words], sccs);
        total_reachable += comp.len() * reachable_nodes;
    }

    total_reachable as f64 / (n * n) as f64
}

fn intern_node<'a>(
    id: &'a str,
    id_to_idx: &mut BTreeMap<&'a str, usize>,
    idx_to_id: &mut Vec<&'a str>,
    adj: &mut Vec<Vec<usize>>,
) -> usize {
    if let Some(&idx) = id_to_idx.get(id) {
        return idx;
    }
    let idx = idx_to_id.len();
    id_to_idx.insert(id, idx);
    idx_to_id.push(id);
    adj.push(Vec::new());
    idx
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

    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    let mut idx_to_id: Vec<&str> = Vec::with_capacity(all_node_ids.len());
    let mut adj: Vec<Vec<usize>> = Vec::with_capacity(all_node_ids.len());
    for &id in all_node_ids {
        intern_node(id, &mut id_to_idx, &mut idx_to_id, &mut adj);
    }
    for &(from, to) in edges {
        let u = intern_node(from, &mut id_to_idx, &mut idx_to_id, &mut adj);
        let v = intern_node(to, &mut id_to_idx, &mut idx_to_id, &mut adj);
        adj[u].push(v);
    }

    let n = idx_to_id.len();
    let sccs = DenseTarjan::new(&adj).run();
    let mut node_scc = vec![0_usize; n];
    for (scc_idx, comp) in sccs.iter().enumerate() {
        let in_cycle = comp.len() >= 2;
        for &u in comp {
            node_scc[u] = scc_idx;
            if in_cycle {
                erosion.in_cycle.insert(idx_to_id[u].to_owned());
            }
        }
    }
    if !edges.is_empty() {
        let cyclic_edges: usize = adj
            .iter()
            .enumerate()
            .map(|(u, neighbors)| {
                let scc_u = node_scc[u];
                if sccs[scc_u].len() < 2 {
                    return 0;
                }
                neighbors.iter().filter(|&&v| node_scc[v] == scc_u).count()
            })
            .sum();
        erosion.cyclic_dependency_mass = cyclic_edges as f64 / edges.len() as f64;
    }

    erosion.propagation_cost = compute_propagation_cost_condensed(&adj, &sccs, &node_scc);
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

    #[test]
    fn condensed_propagation_cost_matches_naive_bfs_across_cycles_and_diamonds() {
        let ids: Vec<String> = (0..80).map(|i| format!("n{i}")).collect();
        let all_ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        // Mix of cycles, diamonds, chains, and isolated nodes crossing a 64-bit word boundary.
        let mut edges: Vec<(&str, &str)> = Vec::new();
        for i in 0..70 {
            edges.push((all_ids[i], all_ids[i + 1]));
        }
        edges.push((all_ids[10], all_ids[5])); // cycle 5..=10
        edges.push((all_ids[40], all_ids[20])); // large cycle 20..=40
        edges.push((all_ids[0], all_ids[30])); // diamond shortcut
        edges.push((all_ids[65], all_ids[60])); // cycle crossing bit 64

        let erosion = compute_graph_erosion(&[], &all_ids, &edges);

        // Naive all-pairs BFS reference.
        let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for &(u, v) in &edges {
            adj.entry(u).or_default().push(v);
        }
        let bfs_count = |start: &str| {
            let mut visited = BTreeSet::from([start]);
            let mut queue = std::collections::VecDeque::from([start]);
            while let Some(curr) = queue.pop_front() {
                if let Some(nexts) = adj.get(curr) {
                    queue.extend(nexts.iter().copied().filter(|&n| visited.insert(n)));
                }
            }
            visited.len()
        };
        let total: usize = all_ids.iter().map(|&s| bfs_count(s)).sum();
        let expected = total as f64 / (all_ids.len() * all_ids.len()) as f64;
        assert!(
            (erosion.propagation_cost - expected).abs() < 1e-12,
            "condensed={} expected={}",
            erosion.propagation_cost,
            expected
        );
    }
}
