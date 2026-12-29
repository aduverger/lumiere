use std::collections::{BTreeMap, BTreeSet};

use crate::diff::{compute_side_by_side, ChangeType, DiffSide, HunkLineSpan, DEFAULT_TAB_WIDTH};

use super::quality::{GraphErosion, SymbolQuality};
use super::scip::{CallEdge, CallGraph, EdgeKind, SymbolKind, SymbolNode};

/// 1-based changed line numbers per file across a diff pair, used to attribute exact
/// `+added` / `-deleted` line counts to enclosing SCIP symbols without shelling out to `git`.
#[derive(Clone, Debug, Default)]
pub struct DiffLineSpans {
    pub files: BTreeSet<String>,
    pub added: BTreeMap<String, BTreeSet<usize>>,
    pub deleted: BTreeMap<String, BTreeSet<usize>>,
}

impl DiffLineSpans {
    /// Computes changed line numbers directly from `(path, old_content, new_content)` pairs
    /// using Lumiere's own diff engine.
    pub fn from_file_contents<'a>(
        files: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
    ) -> Self {
        let mut spans = Self::default();
        for (path, old, new) in files {
            spans.files.insert(path.to_owned());
            let (added, deleted) = diff_file_line_spans(old, new);
            if !added.is_empty() {
                spans.added.insert(path.to_owned(), added);
            }
            if !deleted.is_empty() {
                spans.deleted.insert(path.to_owned(), deleted);
            }
        }
        spans
    }

    fn includes_file(&self, path: &str) -> bool {
        self.files.contains(path)
    }

    fn count_in_span(
        lines_by_file: &BTreeMap<String, BTreeSet<usize>>,
        path: &str,
        start_line: usize,
        end_line: usize,
    ) -> usize {
        lines_by_file.get(path).map_or(0, |lines| {
            lines.range(start_line..=end_line.max(start_line)).count()
        })
    }
}

fn diff_file_line_spans(old: &str, new: &str) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let mut added = BTreeSet::new();
    let mut deleted = BTreeSet::new();
    for row in compute_side_by_side(old, new, DEFAULT_TAB_WIDTH) {
        if matches!(row.change_type, ChangeType::Insert | ChangeType::Modified) {
            if let Some((line, _)) = row.new_line {
                added.insert(line);
            }
        }
        if matches!(row.change_type, ChangeType::Delete | ChangeType::Modified) {
            if let Some((line, _)) = row.old_line {
                deleted.insert(line);
            }
        }
    }
    (added, deleted)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditKind {
    Contract,
    Modify,
    Remove,
    Add,
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImpactTier {
    HighBlastRadius,
    Entrypoint,
    Core,
    DeepHelper,
}

impl ImpactTier {
    pub const ALL: [Self; 4] = [
        Self::HighBlastRadius,
        Self::Entrypoint,
        Self::Core,
        Self::DeepHelper,
    ];

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::HighBlastRadius => "High impact",
            Self::Entrypoint => "Entrypoints",
            Self::Core => "Core logic",
            Self::DeepHelper => "Deep helpers",
        }
    }

    #[must_use]
    pub const fn classify(fan_in: usize, depth: usize, priority: u32) -> Self {
        if priority >= 50 || fan_in >= 3 {
            Self::HighBlastRadius
        } else if depth == 0 {
            Self::Entrypoint
        } else if depth <= 2 {
            Self::Core
        } else {
            Self::DeepHelper
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolChange {
    pub change_kind: ChangeKind,
    pub edit_kind: EditKind,
    pub priority: u32,
    pub tier: ImpactTier,
    pub added_lines: usize,
    pub deleted_lines: usize,
    pub flags: Vec<String>,
    pub hunk_spans: Vec<HunkLineSpan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpactSymbol {
    pub id: String,
    pub label: String,
    pub kind: SymbolKind,
    pub path: String,
    /// 1-based inclusive start line.
    pub start_line: usize,
    /// 1-based inclusive end line.
    pub end_line: usize,
    pub signature: String,
    pub exported: bool,
    pub fan_in: usize,
    pub fan_out: usize,
    pub depth: usize,
    pub quality: SymbolQuality,
    pub change: Option<SymbolChange>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpactEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    pub path: String,
    /// 1-based call/reference line.
    pub line: usize,
    pub change_kind: Option<ChangeKind>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierFileSlice {
    pub tier: ImpactTier,
    pub path: String,
    pub max_priority: u32,
    pub symbol_ids: Vec<String>,
    pub hunk_spans: Vec<HunkLineSpan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TierGroup {
    pub tier: ImpactTier,
    pub files: Vec<TierFileSlice>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImpactModel {
    pub symbols: BTreeMap<String, ImpactSymbol>,
    pub edges: Vec<ImpactEdge>,
    pub tiers: Vec<TierGroup>,
    pub before_erosion: GraphErosion,
    pub after_erosion: GraphErosion,
}

impl ImpactModel {
    /// Compares `before` and `after` enriched call graphs against exact diff line spans
    /// to build the ranked `(Tier -> File)` impact model.
    pub fn build(before: &CallGraph, after: &CallGraph, spans: &DiffLineSpans) -> Self {
        let mut symbols = BTreeMap::new();
        let all_ids: BTreeSet<&String> = before.nodes.keys().chain(after.nodes.keys()).collect();

        for id in all_ids {
            let b = before.nodes.get(id);
            let a = after.nodes.get(id);
            let Some(primary) = a.or(b) else {
                continue;
            };
            let change = classify_symbol_change(b, a, &after.erosion, spans);
            symbols.insert(id.clone(), symbol_from_node(primary, change));
        }

        let edges = diff_edges(&before.edges, &after.edges);
        let tiers = build_tier_groups(&symbols);

        Self {
            symbols,
            edges,
            tiers,
            before_erosion: before.erosion.clone(),
            after_erosion: after.erosion.clone(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn changed_symbol_count(&self) -> usize {
        self.symbols.values().filter(|s| s.change.is_some()).count()
    }

    #[must_use]
    pub fn slice(&self, tier: ImpactTier, path: &str) -> Option<&TierFileSlice> {
        self.tiers
            .iter()
            .find(|group| group.tier == tier)?
            .files
            .iter()
            .find(|file| file.path == path)
    }

    /// Returns 1-hop caller/callee neighbor IDs and connecting edges for a set of subject symbols.
    #[must_use]
    pub fn neighborhood(&self, subject_ids: &[String]) -> (BTreeSet<String>, Vec<&ImpactEdge>) {
        let subjects: BTreeSet<&str> = subject_ids.iter().map(String::as_str).collect();
        let mut neighbors = BTreeSet::new();
        let mut connecting = Vec::new();
        for edge in &self.edges {
            let from_in = subjects.contains(edge.from.as_str());
            let to_in = subjects.contains(edge.to.as_str());
            if from_in || to_in {
                if !from_in {
                    neighbors.insert(edge.from.clone());
                }
                if !to_in {
                    neighbors.insert(edge.to.clone());
                }
                connecting.push(edge);
            }
        }
        (neighbors, connecting)
    }
}

fn symbol_from_node(node: &SymbolNode, change: Option<SymbolChange>) -> ImpactSymbol {
    ImpactSymbol {
        id: node.id.clone(),
        label: node.label.clone(),
        kind: node.kind,
        path: node.path.clone(),
        start_line: node.start_line,
        end_line: node.end_line,
        signature: node.signature.clone(),
        exported: node.exported,
        fan_in: node.fan_in,
        fan_out: node.fan_out,
        depth: node.depth,
        quality: node.quality.clone(),
        change,
    }
}

fn score_erosion(
    before: Option<&SymbolNode>,
    after: &SymbolNode,
    after_erosion: &GraphErosion,
    flags: &mut Vec<String>,
) -> i32 {
    let mut score = 0_i32;
    let prev_cc = before.map_or(1, |b| b.quality.complexity.max(1));
    let curr_cc = after.quality.complexity.max(1);
    if before.is_some() && curr_cc > prev_cc {
        let delta = curr_cc - prev_cc;
        score += ((delta * 4).min(14)) as i32;
        flags.push(format!("cc+{delta}"));
    }
    if curr_cc > 10 {
        score += 8;
        flags.push(format!("cc{curr_cc}"));
    }
    let prev_nest = before.map_or(0, |b| b.quality.max_nesting);
    if before.is_some() && after.quality.max_nesting > prev_nest && after.quality.max_nesting >= 3 {
        score += 6;
        flags.push(format!("nest{}", after.quality.max_nesting));
    }
    if after.quality.trivial_wrapper {
        score += 6;
        flags.push("wrapper".to_owned());
    }
    if after_erosion.in_cycle.contains(&after.id) {
        score += 12;
        flags.push("cycle".to_owned());
    }
    if after_erosion.duplicate_nodes.contains(&after.id) {
        score += 8;
        flags.push("dup".to_owned());
    }
    score
}

fn classify_edit_kind(
    before: Option<&SymbolNode>,
    after: Option<&SymbolNode>,
    deleted_lines: usize,
    flags: &mut Vec<String>,
) -> EditKind {
    match (before, after) {
        (Some(b), Some(a)) => {
            if a.kind.is_model() {
                flags.push("model".to_owned());
                EditKind::Contract
            } else if !b.signature.is_empty()
                && !a.signature.is_empty()
                && b.signature != a.signature
            {
                flags.push("sig".to_owned());
                EditKind::Contract
            } else if (b.path != a.path || b.start_line != a.start_line)
                && b.quality.exact_hash != 0
                && b.quality.exact_hash == a.quality.exact_hash
            {
                flags.push("move".to_owned());
                EditKind::Move
            } else if deleted_lines > 0
                || b.quality.complexity != a.quality.complexity
                || b.quality.max_nesting != a.quality.max_nesting
            {
                EditKind::Modify
            } else {
                EditKind::Add
            }
        }
        (None, Some(a)) => {
            if a.kind.is_model() {
                flags.push("model".to_owned());
                EditKind::Contract
            } else {
                EditKind::Add
            }
        }
        (Some(b), None) => {
            if b.kind.is_model() || b.exported {
                flags.push(if b.kind.is_model() { "model" } else { "sig" }.to_owned());
                EditKind::Contract
            } else {
                EditKind::Remove
            }
        }
        (None, None) => EditKind::Add,
    }
}

fn classify_symbol_change(
    before: Option<&SymbolNode>,
    after: Option<&SymbolNode>,
    after_erosion: &GraphErosion,
    spans: &DiffLineSpans,
) -> Option<SymbolChange> {
    let added_lines = after.map_or(0, |a| {
        DiffLineSpans::count_in_span(&spans.added, &a.path, a.start_line, a.end_line)
    });
    let deleted_lines = before.map_or(0, |b| {
        DiffLineSpans::count_in_span(&spans.deleted, &b.path, b.start_line, b.end_line)
    });

    let primary_candidate = after.or(before)?;
    if !spans.includes_file(&primary_candidate.path) {
        return None;
    }

    let (change_kind, primary, hunk_spans) = match (before, after) {
        (None, Some(a)) => (
            ChangeKind::Added,
            a,
            vec![(DiffSide::New, a.start_line..=a.end_line)],
        ),
        (Some(b), None) => (
            ChangeKind::Removed,
            b,
            vec![(DiffSide::Old, b.start_line..=b.end_line)],
        ),
        (Some(b), Some(a)) => {
            let changed = b.signature != a.signature
                || b.path != a.path
                || added_lines > 0
                || deleted_lines > 0;
            if !changed {
                return None;
            }
            let mut symbol_spans = vec![(DiffSide::New, a.start_line..=a.end_line)];
            if b.path == a.path && deleted_lines > 0 {
                symbol_spans.push((DiffSide::Old, b.start_line..=b.end_line));
            }
            (ChangeKind::Modified, a, symbol_spans)
        }
        (None, None) => return None,
    };

    let mut flags = Vec::new();
    let edit_kind = classify_edit_kind(before, after, deleted_lines, &mut flags);
    let reach_base = (primary.fan_in.min(5) * 7) as i32
        + match primary.depth {
            0 => 8,
            1 => 4,
            d if d >= 3 && primary.fan_in <= 1 => -8,
            _ => 0,
        };
    let severity_base: i32 = match edit_kind {
        EditKind::Contract => 34,
        EditKind::Modify => 22,
        EditKind::Remove => 18,
        EditKind::Add => 12,
        EditKind::Move => 3,
    };
    let churn_score = (((deleted_lines * 2 + added_lines) / 3).min(8)) as i32;
    let erosion_score = after.map_or(0, |a| score_erosion(before, a, after_erosion, &mut flags));
    let priority = (reach_base + severity_base + churn_score + erosion_score).clamp(1, 99) as u32;
    let tier = ImpactTier::classify(primary.fan_in, primary.depth, priority);

    Some(SymbolChange {
        change_kind,
        edit_kind,
        priority,
        tier,
        added_lines,
        deleted_lines,
        flags,
        hunk_spans,
    })
}

fn diff_edges(
    before: &BTreeMap<String, CallEdge>,
    after: &BTreeMap<String, CallEdge>,
) -> Vec<ImpactEdge> {
    let mut out = Vec::new();
    let all_ids: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for id in all_ids {
        let (edge, change_kind) = match (before.get(id), after.get(id)) {
            (None, Some(a)) => (a, Some(ChangeKind::Added)),
            (Some(b), None) => (b, Some(ChangeKind::Removed)),
            (Some(_), Some(a)) => (a, None),
            (None, None) => continue,
        };
        out.push(ImpactEdge {
            from: edge.from.clone(),
            to: edge.to.clone(),
            kind: edge.kind,
            path: edge.path.clone(),
            line: edge.line,
            change_kind,
        });
    }
    out
}

fn build_tier_groups(symbols: &BTreeMap<String, ImpactSymbol>) -> Vec<TierGroup> {
    let mut buckets: BTreeMap<(ImpactTier, String), Vec<&ImpactSymbol>> = BTreeMap::new();
    for sym in symbols.values() {
        let Some(change) = &sym.change else {
            continue;
        };
        buckets
            .entry((change.tier, sym.path.clone()))
            .or_default()
            .push(sym);
    }

    let mut by_tier: BTreeMap<ImpactTier, Vec<TierFileSlice>> = BTreeMap::new();
    for ((tier, path), mut group_syms) in buckets {
        group_syms.sort_by(|a, b| {
            let pa = a.change.as_ref().map_or(0, |c| c.priority);
            let pb = b.change.as_ref().map_or(0, |c| c.priority);
            pb.cmp(&pa)
                .then_with(|| a.start_line.cmp(&b.start_line))
                .then_with(|| a.label.cmp(&b.label))
        });
        let max_priority = group_syms
            .first()
            .and_then(|s| s.change.as_ref())
            .map_or(0, |c| c.priority);
        let symbol_ids: Vec<String> = group_syms.iter().map(|s| s.id.clone()).collect();
        let hunk_spans: Vec<HunkLineSpan> = group_syms
            .iter()
            .filter_map(|s| s.change.as_ref())
            .flat_map(|c| c.hunk_spans.iter().cloned())
            .collect();
        by_tier.entry(tier).or_default().push(TierFileSlice {
            tier,
            path,
            max_priority,
            symbol_ids,
            hunk_spans,
        });
    }

    let mut tiers = Vec::new();
    for tier in ImpactTier::ALL {
        if let Some(mut files) = by_tier.remove(&tier) {
            files.sort_by(|a, b| {
                b.max_priority
                    .cmp(&a.max_priority)
                    .then_with(|| a.path.cmp(&b.path))
            });
            tiers.push(TierGroup { tier, files });
        }
    }
    tiers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::scip::{extract_call_graph, parse_scip_index, test_encoder::*};

    const DEF: i32 = 1;

    const SYM_ENTRY: &str = "rust-analyzer cargo app 0.1.0 api/entry().";
    const SYM_MID1: &str = "rust-analyzer cargo app 0.1.0 svc/mid1().";
    const SYM_MID2: &str = "rust-analyzer cargo app 0.1.0 svc/mid2().";
    const SYM_MID3: &str = "rust-analyzer cargo app 0.1.0 svc/mid3().";
    const SYM_HOT: &str = "rust-analyzer cargo app 0.1.0 core/charge().";
    const SYM_DEEP: &str = "rust-analyzer cargo app 0.1.0 core/format_cents().";
    const SYM_REMOVED: &str = "rust-analyzer cargo app 0.1.0 core/legacy_fee().";

    fn fixture_index(
        charge_sig: &str,
        include_removed: bool,
    ) -> crate::projection::scip::ScipIndex {
        let mut occs = vec![
            encode_occurrence(&[0, 0, 5], &[0, 0, 0, 40], SYM_ENTRY, DEF),
            encode_occurrence(&[0, 17, 21], &[], SYM_MID1, 0),
            encode_occurrence(&[0, 25, 29], &[], SYM_MID2, 0),
            encode_occurrence(&[0, 33, 37], &[], SYM_MID3, 0),
            encode_occurrence(&[1, 0, 4], &[1, 0, 1, 24], SYM_MID1, DEF),
            encode_occurrence(&[1, 12, 18], &[], SYM_HOT, 0),
            encode_occurrence(&[2, 0, 4], &[2, 0, 2, 24], SYM_MID2, DEF),
            encode_occurrence(&[2, 12, 18], &[], SYM_HOT, 0),
            encode_occurrence(&[3, 0, 4], &[3, 0, 3, 24], SYM_MID3, DEF),
            encode_occurrence(&[3, 12, 18], &[], SYM_HOT, 0),
            encode_occurrence(&[4, 0, 6], &[4, 0, 4, 42], SYM_HOT, DEF),
            encode_occurrence(&[4, 24, 36], &[], SYM_DEEP, 0),
            encode_occurrence(&[5, 0, 12], &[5, 0, 5, 36], SYM_DEEP, DEF),
        ];
        let mut syms = vec![
            encode_symbol_info(SYM_ENTRY, 17, "entry", "pub fn entry()"),
            encode_symbol_info(SYM_MID1, 17, "mid1", "fn mid1()"),
            encode_symbol_info(SYM_MID2, 17, "mid2", "fn mid2()"),
            encode_symbol_info(SYM_MID3, 17, "mid3", "fn mid3()"),
            encode_symbol_info(SYM_HOT, 17, "charge", charge_sig),
            encode_symbol_info(
                SYM_DEEP,
                17,
                "format_cents",
                "fn format_cents(x: i32) -> i32",
            ),
        ];
        if include_removed {
            occs.push(encode_occurrence(
                &[6, 7, 17],
                &[6, 0, 6, 38],
                SYM_REMOVED,
                DEF,
            ));
            syms.push(encode_symbol_info(
                SYM_REMOVED,
                17,
                "legacy_fee",
                "pub fn legacy_fee(x: i32) -> i32",
            ));
        }
        let doc = encode_document("src/core.rs", &occs, &syms);
        parse_scip_index(&encode_index(&[doc])).expect("parse")
    }

    #[test]
    fn groups_changed_symbols_by_tier_and_file_with_priority_and_hunk_spans() {
        let before_src = "\
pub fn entry() { mid1(); mid2(); mid3(); }
fn mid1() { charge(1); }
fn mid2() { charge(2); }
fn mid3() { charge(3); }
pub fn charge(x: i32) { format_cents(x); }
fn format_cents(x: i32) -> i32 { x }
pub fn legacy_fee(x: i32) -> i32 { x }
";
        let after_src = "\
pub fn entry() { mid1(); mid2(); mid3(); }
fn mid1() { charge(1, true); }
fn mid2() { charge(2, true); }
fn mid3() { charge(3, true); }
pub fn charge(x: i32, strict: bool) { format_cents(x); }
fn format_cents(x: i32) -> i32 { x + 1 }
";

        let mut before = extract_call_graph(&fixture_index("pub fn charge(x: i32)", true));
        before.enrich_quality(|_| Some(before_src.to_owned()));
        let mut after =
            extract_call_graph(&fixture_index("pub fn charge(x: i32, strict: bool)", false));
        after.enrich_quality(|_| Some(after_src.to_owned()));

        let spans = DiffLineSpans::from_file_contents([("src/core.rs", before_src, after_src)]);
        let model = ImpactModel::build(&before, &after, &spans);

        // `entry` is unchanged and excluded from tiers; 5 modified + 1 removed = 6 changed symbols.
        assert_eq!(model.changed_symbol_count(), 6);
        assert!(model
            .tiers
            .iter()
            .any(|t| t.tier == ImpactTier::HighBlastRadius));
        assert!(model.tiers.iter().any(|t| t.tier == ImpactTier::DeepHelper));

        // `src/core.rs` appears once in High impact (charge) and once in Deep helpers (format_cents),
        // with distinct HunkLineSpans scoped strictly to each tier's symbols.
        let high_slice = model
            .slice(ImpactTier::HighBlastRadius, "src/core.rs")
            .expect("high slice");
        let hot_sym = &model.symbols[&high_slice.symbol_ids[0]];
        assert_eq!(hot_sym.label, "core::charge");
        let hot_change = hot_sym.change.as_ref().expect("changed");
        assert_eq!(hot_change.edit_kind, EditKind::Contract);
        assert!(hot_change.flags.iter().any(|f| f == "sig"));
        assert_eq!(
            high_slice.hunk_spans,
            vec![(DiffSide::New, 5..=5), (DiffSide::Old, 5..=5)]
        );

        let deep_slice = model
            .slice(ImpactTier::DeepHelper, "src/core.rs")
            .expect("deep slice");
        assert_eq!(
            deep_slice.hunk_spans,
            vec![(DiffSide::New, 6..=6), (DiffSide::Old, 6..=6)]
        );
        assert_eq!(deep_slice.symbol_ids.len(), 1);

        // Removed exported symbol anchors on DiffSide::Old with Contract severity.
        let (removed_id, _) = crate::projection::scip::normalize_symbol(SYM_REMOVED);
        let removed_change = model.symbols[&removed_id].change.as_ref().expect("removed");
        assert_eq!(removed_change.change_kind, ChangeKind::Removed);
        assert_eq!(removed_change.edit_kind, EditKind::Contract);
        assert_eq!(removed_change.hunk_spans, vec![(DiffSide::Old, 7..=7)]);

        // 1-hop neighborhood of `charge` returns its 3 callers + 1 callee.
        let (neighbors, edges) = model.neighborhood(&high_slice.symbol_ids);
        assert_eq!(neighbors.len(), 4);
        assert_eq!(edges.len(), 4);
    }

    #[test]
    fn pure_deletion_in_modified_symbol_stays_visible_in_hunk_filter_and_callee_swap_is_modify() {
        use crate::diff::{find_hunk_starts, hide_unselected_hunks, HUNK_CONTEXT_ROWS};

        let sym_guard = "rust-analyzer cargo app 0.1.0 auth/verify().";
        let sym_swap = "rust-analyzer cargo app 0.1.0 billing/run().";

        let before_src = "\
pub fn verify(ok: bool) -> i32 {
    if !ok {
        return 0;
    }
    1
}

pub fn run(x: i32) {
    charge(x);
}
";
        let after_src = "\
pub fn verify(ok: bool) -> i32 {
    1
}

pub fn run(x: i32) {
    refund(x);
}
";
        let make_auth_doc = |guard_end: i32, swap_start: i32, swap_end: i32| {
            encode_document(
                "src/auth.rs",
                &[
                    encode_occurrence(&[0, 7, 13], &[0, 0, guard_end, 1], sym_guard, DEF),
                    encode_occurrence(
                        &[swap_start, 7, 10],
                        &[swap_start, 0, swap_end, 1],
                        sym_swap,
                        DEF,
                    ),
                ],
                &[
                    encode_symbol_info(sym_guard, 17, "verify", "pub fn verify(ok: bool) -> i32"),
                    encode_symbol_info(sym_swap, 17, "run", "pub fn run(x: i32)"),
                ],
            )
        };

        let mut before = extract_call_graph(
            &parse_scip_index(&encode_index(&[make_auth_doc(5, 7, 9)])).expect("parse before"),
        );
        before.enrich_quality(|_| Some(before_src.to_owned()));
        let mut after = extract_call_graph(
            &parse_scip_index(&encode_index(&[make_auth_doc(2, 4, 6)])).expect("parse after"),
        );
        after.enrich_quality(|_| Some(after_src.to_owned()));

        let spans = DiffLineSpans::from_file_contents([("src/auth.rs", before_src, after_src)]);
        let model = ImpactModel::build(&before, &after, &spans);

        // Pure-deletion hunk in `verify` must remain visible when passed to `hide_unselected_hunks`.
        let (guard_id, _) = crate::projection::scip::normalize_symbol(sym_guard);
        let guard_change = model.symbols[&guard_id].change.as_ref().expect("verify");
        let full_rows = compute_side_by_side(before_src, after_src, DEFAULT_TAB_WIDTH);
        let filtered = hide_unselected_hunks(
            full_rows,
            HUNK_CONTEXT_ROWS,
            false,
            &guard_change.hunk_spans,
            |_| false,
        );
        assert_eq!(find_hunk_starts(&filtered).len(), 1);
        assert!(filtered
            .iter()
            .any(|row| row.change_type == ChangeType::Delete));

        // Swapping `charge(x)` -> `refund(x)` in place must classify as Modify, never Move.
        let (swap_id, _) = crate::projection::scip::normalize_symbol(sym_swap);
        let swap_change = model.symbols[&swap_id].change.as_ref().expect("run");
        assert_eq!(swap_change.edit_kind, EditKind::Modify);
        assert!(!swap_change.flags.iter().any(|f| f == "move"));
    }

    #[test]
    fn symbols_in_files_outside_diff_stay_unchanged() {
        const DEF: i32 = 1;
        let sym_gen = "rust-analyzer cargo app 0.1.0 generated/gen_fn().";
        let sym_sig = "rust-analyzer cargo app 0.1.0 generated/sig_fn().";
        let before_doc = encode_document(
            "src/generated.rs",
            &[encode_occurrence(&[3, 7, 13], &[3, 0, 4, 1], sym_sig, DEF)],
            &[encode_symbol_info(
                sym_sig,
                17,
                "sig_fn",
                "pub fn sig_fn(a: i32)",
            )],
        );
        let after_doc = encode_document(
            "src/generated.rs",
            &[
                encode_occurrence(&[0, 7, 13], &[0, 0, 1, 1], sym_gen, DEF),
                encode_occurrence(&[3, 7, 13], &[3, 0, 4, 1], sym_sig, DEF),
            ],
            &[
                encode_symbol_info(sym_gen, 17, "gen_fn", "pub fn gen_fn()"),
                encode_symbol_info(sym_sig, 17, "sig_fn", "pub fn sig_fn(a: i32, b: bool)"),
            ],
        );
        let before = extract_call_graph(&parse_scip_index(&encode_index(&[before_doc])).unwrap());
        let after = extract_call_graph(&parse_scip_index(&encode_index(&[after_doc])).unwrap());

        // Covers both non-empty diff on another file (`--file`) and binary-only empty diff.
        for spans in [
            DiffLineSpans::from_file_contents([("src/auth.rs", "fn a() {}", "fn a() { 1 }")]),
            DiffLineSpans::default(),
        ] {
            let model = ImpactModel::build(&before, &after, &spans);
            let (gen_id, _) = crate::projection::scip::normalize_symbol(sym_gen);
            let (sig_id, _) = crate::projection::scip::normalize_symbol(sym_sig);
            assert!(model.symbols[&gen_id].change.is_none());
            assert!(model.symbols[&sig_id].change.is_none());
            assert!(model.tiers.is_empty());
        }
    }
}
