use std::collections::{BTreeMap, BTreeSet};

use ratatui::layout::{Position, Rect, Size};

use crate::projection::{
    ChangeKind, EdgeKind, ImpactEdge, ImpactModel, ImpactSymbol, SymbolKind, TierFileSlice,
};

const GROUP_NEIGHBORS_THRESHOLD: usize = 8;
const MAX_NEIGHBOR_CARDS: usize = 12;
const SUBJECT_CARD_HEIGHT: u16 = 5;
const NEIGHBOR_CARD_HEIGHT: u16 = 3;
const CARD_GAP_Y: u16 = 1;
const FIRST_CARD_Y: u16 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardRole {
    Subject,
    Neighbor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum NeighborSide {
    Callers,
    Callees,
}

#[derive(Clone, Debug)]
pub(crate) struct ColumnHeader {
    pub(crate) title: String,
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) width: u16,
}

#[derive(Clone, Debug)]
pub(crate) struct ImpactCard {
    pub(crate) symbol_id: String,
    pub(crate) label: String,
    pub(crate) kind: SymbolKind,
    pub(crate) path: String,
    pub(crate) start_line: usize,
    pub(crate) signature: String,
    pub(crate) subtitle: Option<String>,
    pub(crate) cluster_count: usize,
    pub(crate) role: CardRole,
    pub(crate) area: Rect,
    pub(crate) change_kind: Option<ChangeKind>,
    pub(crate) priority: Option<u32>,
    pub(crate) fan_in: usize,
    pub(crate) depth: usize,
    pub(crate) cc: usize,
    pub(crate) added_lines: usize,
    pub(crate) deleted_lines: usize,
    pub(crate) flags: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ImpactRoute {
    pub(crate) from_id: String,
    pub(crate) to_id: String,
    pub(crate) kind: EdgeKind,
    pub(crate) change_kind: Option<ChangeKind>,
    pub(crate) from_pt: (f32, f32),
    pub(crate) to_pt: (f32, f32),
    pub(crate) intra_column: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ImpactScene {
    pub(crate) headers: Vec<ColumnHeader>,
    pub(crate) cards: Vec<ImpactCard>,
    pub(crate) routes: Vec<ImpactRoute>,
    pub(crate) size: Size,
}

struct NeighborDraft<'a> {
    card: ImpactCard,
    touched_subjects: BTreeSet<&'a str>,
    edge_kind: EdgeKind,
    edge_change: Option<ChangeKind>,
}

struct ColumnLayout {
    left: Option<(u16, u16)>,
    center: (u16, u16),
    right: Option<(u16, u16)>,
    total_width: u16,
}

impl ImpactScene {
    /// Builds a fixed-width Left (`Callers`) -> Center (`Changed`) -> Right (`Callees`) call-graph
    /// scene that always fits within `pane.width`, grouping large unchanged neighbor hubs by file
    /// and ordering neighbor columns by barycenter to minimize edge crossings.
    pub(crate) fn build(model: &ImpactModel, slice: &TierFileSlice, pane: Size) -> Self {
        let subject_set: BTreeSet<&str> = slice.symbol_ids.iter().map(String::as_str).collect();
        let subjects: Vec<&ImpactSymbol> = slice
            .symbol_ids
            .iter()
            .filter_map(|id| model.symbols.get(id))
            .collect();
        if subjects.is_empty() {
            return Self::default();
        }

        let (_, edges) = model.neighborhood(&slice.symbol_ids);
        let (caller_ids, callee_ids, edge_lookup) =
            partition_neighbors(&subject_set, &edges, model);

        let mut left_drafts =
            build_neighbor_column(&caller_ids, NeighborSide::Callers, &edge_lookup, model);
        let mut right_drafts =
            build_neighbor_column(&callee_ids, NeighborSide::Callees, &edge_lookup, model);

        let cols = compute_columns(
            pane.width.max(24),
            !left_drafts.is_empty(),
            !right_drafts.is_empty(),
        );

        let subject_centers = compute_subject_centers(&subjects);
        sort_by_barycenter(&mut left_drafts, &subject_centers);
        sort_by_barycenter(&mut right_drafts, &subject_centers);

        let center_h = column_height(subjects.len(), SUBJECT_CARD_HEIGHT);
        let left_h = column_height(left_drafts.len(), NEIGHBOR_CARD_HEIGHT);
        let right_h = column_height(right_drafts.len(), NEIGHBOR_CARD_HEIGHT);
        let max_col_h = center_h.max(left_h).max(right_h);

        let mut headers = Vec::new();
        let mut cards = Vec::with_capacity(subjects.len() + left_drafts.len() + right_drafts.len());

        let center_start_y = vertical_offset(center_h, max_col_h, pane.height);
        headers.push(ColumnHeader {
            title: format!("CHANGED ({})", subjects.len()),
            x: cols.center.0,
            y: center_start_y.saturating_sub(2),
            width: cols.center.1,
        });
        for (idx, sym) in subjects.iter().enumerate() {
            let y = center_start_y + (idx as u16) * (SUBJECT_CARD_HEIGHT + CARD_GAP_Y);
            let area = Rect::new(cols.center.0, y, cols.center.1, SUBJECT_CARD_HEIGHT);
            cards.push(subject_card(sym, area));
        }

        if let Some((lx, lw)) = cols.left {
            let start_y = vertical_offset(left_h, max_col_h, pane.height);
            headers.push(ColumnHeader {
                title: format!("CALLERS ({})", caller_ids.len()),
                x: lx,
                y: start_y.saturating_sub(2),
                width: lw,
            });
            for (idx, draft) in left_drafts.iter().enumerate() {
                let y = start_y + (idx as u16) * (NEIGHBOR_CARD_HEIGHT + CARD_GAP_Y);
                let mut card = draft.card.clone();
                card.area = Rect::new(lx, y, lw, NEIGHBOR_CARD_HEIGHT);
                cards.push(card);
            }
        }

        if let Some((rx, rw)) = cols.right {
            let start_y = vertical_offset(right_h, max_col_h, pane.height);
            headers.push(ColumnHeader {
                title: format!("CALLEES ({})", callee_ids.len()),
                x: rx,
                y: start_y.saturating_sub(2),
                width: rw,
            });
            for (idx, draft) in right_drafts.iter().enumerate() {
                let y = start_y + (idx as u16) * (NEIGHBOR_CARD_HEIGHT + CARD_GAP_Y);
                let mut card = draft.card.clone();
                card.area = Rect::new(rx, y, rw, NEIGHBOR_CARD_HEIGHT);
                cards.push(card);
            }
        }

        let routes = build_routes(&cards, &left_drafts, &right_drafts, &subject_set, &edges);
        let max_bottom = cards
            .iter()
            .map(|c| c.area.bottom())
            .max()
            .unwrap_or(1)
            .saturating_add(1);

        Self {
            headers,
            cards,
            routes,
            size: Size::new(cols.total_width.min(pane.width.max(1)), max_bottom),
        }
    }

    pub(crate) fn card_offset(&self, pane: Size) -> Position {
        let ox = pane.width.saturating_sub(self.size.width) / 2;
        let oy = pane.height.saturating_sub(self.size.height) / 2;
        Position::new(ox, oy)
    }

    pub(crate) fn is_endpoint_of(&self, focus_idx: usize, symbol_id: &str) -> bool {
        let Some(focused) = self.cards.get(focus_idx) else {
            return false;
        };
        self.routes.iter().any(|r| {
            (r.from_id == focused.symbol_id && r.to_id == symbol_id)
                || (r.to_id == focused.symbol_id && r.from_id == symbol_id)
        })
    }

    pub(crate) fn base_hash(
        &self,
        viewport: Position,
        theme_key: u64,
        model_generation: u64,
    ) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ theme_key;
        let mix = |h: &mut u64, v: u64| {
            *h ^= v;
            *h = h.wrapping_mul(0x0100_0000_01b3);
        };
        mix(&mut h, model_generation);
        mix(&mut h, u64::from(viewport.x));
        mix(&mut h, u64::from(viewport.y));
        mix(&mut h, u64::from(self.size.width));
        mix(&mut h, u64::from(self.size.height));
        mix(&mut h, self.cards.len() as u64);
        mix(&mut h, self.routes.len() as u64);
        for card in &self.cards {
            for b in card.symbol_id.bytes() {
                mix(&mut h, u64::from(b));
            }
            mix(&mut h, card.role as u64);
            mix(&mut h, u64::from(card.area.x));
            mix(&mut h, u64::from(card.area.y));
            mix(&mut h, u64::from(card.priority.unwrap_or(0)));
        }
        h
    }
}

type EdgeLookup<'a> =
    BTreeMap<(&'a str, NeighborSide), Vec<(&'a str, EdgeKind, Option<ChangeKind>)>>;

fn partition_neighbors<'a>(
    subject_set: &BTreeSet<&'a str>,
    edges: &[&'a ImpactEdge],
    model: &'a ImpactModel,
) -> (Vec<&'a str>, Vec<&'a str>, EdgeLookup<'a>) {
    let mut callers = BTreeSet::new();
    let mut callees = BTreeSet::new();
    let mut lookup: EdgeLookup<'a> = BTreeMap::new();

    for edge in edges {
        let from_subj = subject_set.contains(edge.from.as_str());
        let to_subj = subject_set.contains(edge.to.as_str());
        if !from_subj && to_subj && model.symbols.contains_key(&edge.from) {
            callers.insert(edge.from.as_str());
            lookup
                .entry((edge.from.as_str(), NeighborSide::Callers))
                .or_default()
                .push((edge.to.as_str(), edge.kind, edge.change_kind));
        } else if from_subj && !to_subj && model.symbols.contains_key(&edge.to) {
            callees.insert(edge.to.as_str());
            lookup
                .entry((edge.to.as_str(), NeighborSide::Callees))
                .or_default()
                .push((edge.from.as_str(), edge.kind, edge.change_kind));
        }
    }

    // If a symbol is both caller and callee (mutual recursion), keep it on the Caller side.
    callees.retain(|id| !callers.contains(id));

    (
        callers.into_iter().collect(),
        callees.into_iter().collect(),
        lookup,
    )
}

fn build_neighbor_column<'a>(
    neighbor_ids: &[&'a str],
    column: NeighborSide,
    edge_lookup: &EdgeLookup<'a>,
    model: &'a ImpactModel,
) -> Vec<NeighborDraft<'a>> {
    if neighbor_ids.is_empty() {
        return Vec::new();
    }

    let mut changed: Vec<&'a ImpactSymbol> = Vec::new();
    let mut unchanged: Vec<&'a ImpactSymbol> = Vec::new();
    for &id in neighbor_ids {
        let Some(sym) = model.symbols.get(id) else {
            continue;
        };
        if sym.change.is_some() {
            changed.push(sym);
        } else {
            unchanged.push(sym);
        }
    }
    sort_symbols_by_importance(&mut changed);
    sort_symbols_by_importance(&mut unchanged);

    let mut drafts = Vec::new();
    for sym in &changed {
        drafts.push(single_neighbor_draft(sym, column, edge_lookup));
    }

    if neighbor_ids.len() <= GROUP_NEIGHBORS_THRESHOLD {
        for sym in &unchanged {
            drafts.push(single_neighbor_draft(sym, column, edge_lookup));
        }
    } else {
        let mut by_file: BTreeMap<&'a str, Vec<&'a ImpactSymbol>> = BTreeMap::new();
        for sym in &unchanged {
            by_file.entry(sym.path.as_str()).or_default().push(sym);
        }
        let mut clusters: Vec<NeighborDraft<'a>> = by_file
            .into_iter()
            .map(|(path, syms)| file_cluster_draft(path, &syms, column, edge_lookup))
            .collect();
        clusters.sort_by(|a, b| {
            b.card
                .cluster_count
                .cmp(&a.card.cluster_count)
                .then_with(|| b.card.fan_in.cmp(&a.card.fan_in))
                .then_with(|| a.card.label.cmp(&b.card.label))
        });
        drafts.extend(clusters);
    }

    if drafts.len() > MAX_NEIGHBOR_CARDS {
        let overflow = drafts.split_off(MAX_NEIGHBOR_CARDS - 1);
        drafts.push(overflow_summary_draft(&overflow, column));
    }

    drafts
}

fn sort_symbols_by_importance(syms: &mut Vec<&ImpactSymbol>) {
    syms.sort_by(|a, b| {
        let pa = a.change.as_ref().map_or(0, |c| c.priority);
        let pb = b.change.as_ref().map_or(0, |c| c.priority);
        pb.cmp(&pa)
            .then_with(|| b.fan_in.cmp(&a.fan_in))
            .then_with(|| a.label.cmp(&b.label))
    });
}

fn single_neighbor_draft<'a>(
    sym: &'a ImpactSymbol,
    column: NeighborSide,
    edge_lookup: &EdgeLookup<'a>,
) -> NeighborDraft<'a> {
    let connections = edge_lookup
        .get(&(sym.id.as_str(), column))
        .map_or(&[][..], Vec::as_slice);
    let touched_subjects = connections.iter().map(|(id, _, _)| *id).collect();
    let edge_kind = connections
        .first()
        .map_or(EdgeKind::Calls, |(_, kind, _)| *kind);
    let edge_change = connections.iter().find_map(|(_, _, ck)| *ck);
    let change = sym.change.as_ref();

    let card = ImpactCard {
        symbol_id: sym.id.clone(),
        label: sym.label.clone(),
        kind: sym.kind,
        path: sym.path.clone(),
        start_line: sym.start_line,
        signature: sym.signature.clone(),
        subtitle: Some(format!("{} · {}", sym.kind.as_str(), short_path(&sym.path))),
        cluster_count: 0,
        role: CardRole::Neighbor,
        area: Rect::default(),
        change_kind: change.map(|c| c.change_kind),
        priority: change.map(|c| c.priority),
        fan_in: sym.fan_in,
        depth: sym.depth,
        cc: sym.quality.complexity,
        added_lines: change.map_or(0, |c| c.added_lines),
        deleted_lines: change.map_or(0, |c| c.deleted_lines),
        flags: change.map_or_else(Vec::new, |c| c.flags.clone()),
    };
    NeighborDraft {
        card,
        touched_subjects,
        edge_kind,
        edge_change,
    }
}

fn file_cluster_draft<'a>(
    path: &'a str,
    syms: &[&'a ImpactSymbol],
    column: NeighborSide,
    edge_lookup: &EdgeLookup<'a>,
) -> NeighborDraft<'a> {
    if syms.len() == 1 {
        return single_neighbor_draft(syms[0], column, edge_lookup);
    }
    let mut touched_subjects = BTreeSet::new();
    let mut edge_kind = EdgeKind::Uses;
    for sym in syms {
        if let Some(conns) = edge_lookup.get(&(sym.id.as_str(), column)) {
            for (subj, kind, _) in conns {
                touched_subjects.insert(*subj);
                edge_kind = *kind;
            }
        }
    }
    let sample_names: Vec<&str> = syms
        .iter()
        .take(2)
        .map(|s| s.label.rsplit("::").next().unwrap_or(&s.label))
        .collect();
    let noun = side_tag(column);
    let subtitle = format!("{} {noun}: {}", syms.len(), sample_names.join(", "));
    let first = syms[0];
    let card = ImpactCard {
        symbol_id: format!("cluster:{noun}:{path}"),
        label: short_path(path),
        kind: first.kind,
        path: path.to_owned(),
        start_line: first.start_line,
        signature: subtitle.clone(),
        subtitle: Some(subtitle),
        cluster_count: syms.len(),
        role: CardRole::Neighbor,
        area: Rect::default(),
        change_kind: None,
        priority: None,
        fan_in: syms.iter().map(|s| s.fan_in).sum(),
        depth: syms.iter().map(|s| s.depth).min().unwrap_or(0),
        cc: 0,
        added_lines: 0,
        deleted_lines: 0,
        flags: Vec::new(),
    };
    NeighborDraft {
        card,
        touched_subjects,
        edge_kind,
        edge_change: None,
    }
}

fn overflow_summary_draft<'a>(
    overflow: &[NeighborDraft<'a>],
    column: NeighborSide,
) -> NeighborDraft<'a> {
    let mut touched_subjects = BTreeSet::new();
    let mut total_symbols = 0_usize;
    for d in overflow {
        touched_subjects.extend(d.touched_subjects.iter().copied());
        total_symbols += d.card.cluster_count.max(1);
    }
    let noun = side_tag(column);
    let label = format!("+{total_symbols} more {noun}");
    let subtitle = format!("across {} files", overflow.len());
    let card = ImpactCard {
        symbol_id: format!("overflow:{noun}"),
        label,
        kind: SymbolKind::Function,
        path: String::new(),
        start_line: 1,
        signature: subtitle.clone(),
        subtitle: Some(subtitle),
        cluster_count: total_symbols,
        role: CardRole::Neighbor,
        area: Rect::default(),
        change_kind: None,
        priority: None,
        fan_in: 0,
        depth: 0,
        cc: 0,
        added_lines: 0,
        deleted_lines: 0,
        flags: Vec::new(),
    };
    NeighborDraft {
        card,
        touched_subjects,
        edge_kind: EdgeKind::Uses,
        edge_change: None,
    }
}

fn compute_subject_centers<'a>(subjects: &[&'a ImpactSymbol]) -> BTreeMap<&'a str, f32> {
    subjects
        .iter()
        .enumerate()
        .map(|(idx, sym)| {
            let center_y = f32::from(FIRST_CARD_Y)
                + (idx as f32) * f32::from(SUBJECT_CARD_HEIGHT + CARD_GAP_Y)
                + f32::from(SUBJECT_CARD_HEIGHT) * 0.5;
            (sym.id.as_str(), center_y)
        })
        .collect()
}

fn sort_by_barycenter(drafts: &mut [NeighborDraft<'_>], subject_centers: &BTreeMap<&str, f32>) {
    drafts.sort_by(|a, b| {
        let is_overflow_a = a.card.symbol_id.starts_with("overflow:");
        let is_overflow_b = b.card.symbol_id.starts_with("overflow:");
        is_overflow_a
            .cmp(&is_overflow_b)
            .then_with(|| {
                let ba = barycenter(&a.touched_subjects, subject_centers);
                let bb = barycenter(&b.touched_subjects, subject_centers);
                ba.total_cmp(&bb)
            })
            .then_with(|| {
                b.card
                    .change_kind
                    .is_some()
                    .cmp(&a.card.change_kind.is_some())
            })
            .then_with(|| {
                b.card
                    .priority
                    .unwrap_or(0)
                    .cmp(&a.card.priority.unwrap_or(0))
            })
            .then_with(|| b.card.cluster_count.cmp(&a.card.cluster_count))
            .then_with(|| a.card.label.cmp(&b.card.label))
    });
}

fn barycenter(subjects: &BTreeSet<&str>, centers: &BTreeMap<&str, f32>) -> f32 {
    let mut sum = 0.0_f32;
    let mut count = 0_usize;
    for s in subjects {
        if let Some(&y) = centers.get(s) {
            sum += y;
            count += 1;
        }
    }
    if count == 0 {
        f32::MAX
    } else {
        sum / (count as f32)
    }
}

fn compute_columns(pane_width: u16, has_left: bool, has_right: bool) -> ColumnLayout {
    let margin = if pane_width >= 48 { 2 } else { 1 };
    match (has_left, has_right) {
        (true, true) => {
            let gutter = (pane_width / 14).clamp(4, 9);
            let avail = pane_width.saturating_sub(2 * margin + 2 * gutter);
            let center_w = ((u32::from(avail) * 38) / 100).clamp(16, 46) as u16;
            let side_w = (avail.saturating_sub(center_w) / 2).clamp(12, 38);
            let total_w = 2 * margin + 2 * side_w + center_w + 2 * gutter;
            let lx = margin;
            let cx = lx + side_w + gutter;
            let rx = cx + center_w + gutter;
            ColumnLayout {
                left: Some((lx, side_w)),
                center: (cx, center_w),
                right: Some((rx, side_w)),
                total_width: total_w,
            }
        }
        (true, false) => {
            let gutter = (pane_width / 12).clamp(5, 10);
            let avail = pane_width.saturating_sub(2 * margin + gutter);
            let center_w = ((u32::from(avail) * 54) / 100).clamp(18, 50) as u16;
            let side_w = avail.saturating_sub(center_w).clamp(14, 44);
            let total_w = 2 * margin + side_w + center_w + gutter;
            let lx = margin;
            let cx = lx + side_w + gutter;
            ColumnLayout {
                left: Some((lx, side_w)),
                center: (cx, center_w),
                right: None,
                total_width: total_w,
            }
        }
        (false, true) => {
            let gutter = (pane_width / 12).clamp(5, 10);
            let avail = pane_width.saturating_sub(2 * margin + gutter);
            let center_w = ((u32::from(avail) * 54) / 100).clamp(18, 50) as u16;
            let side_w = avail.saturating_sub(center_w).clamp(14, 44);
            let total_w = 2 * margin + center_w + side_w + gutter;
            let cx = margin;
            let rx = cx + center_w + gutter;
            ColumnLayout {
                left: None,
                center: (cx, center_w),
                right: Some((rx, side_w)),
                total_width: total_w,
            }
        }
        (false, false) => {
            let center_w = pane_width.saturating_sub(2 * margin).clamp(18, 56);
            ColumnLayout {
                left: None,
                center: (margin, center_w),
                right: None,
                total_width: center_w + 2 * margin,
            }
        }
    }
}

fn column_height(count: usize, card_h: u16) -> u16 {
    if count == 0 {
        return 0;
    }
    let n = count as u16;
    n * card_h + (n - 1) * CARD_GAP_Y
}

fn vertical_offset(col_h: u16, max_col_h: u16, pane_h: u16) -> u16 {
    // Only vertically center shorter columns against the tallest column when the overall graph
    // is reasonably compact; for tall scrolling columns, align tops so the first cards are always
    // visible immediately at scroll = 0.
    if max_col_h <= pane_h.saturating_sub(FIRST_CARD_Y) {
        FIRST_CARD_Y + max_col_h.saturating_sub(col_h) / 2
    } else {
        FIRST_CARD_Y
    }
}

fn subject_card(sym: &ImpactSymbol, area: Rect) -> ImpactCard {
    let change = sym.change.as_ref();
    ImpactCard {
        symbol_id: sym.id.clone(),
        label: sym.label.clone(),
        kind: sym.kind,
        path: sym.path.clone(),
        start_line: sym.start_line,
        signature: sym.signature.clone(),
        subtitle: None,
        cluster_count: 0,
        role: CardRole::Subject,
        area,
        change_kind: change.map(|c| c.change_kind),
        priority: change.map(|c| c.priority),
        fan_in: sym.fan_in,
        depth: sym.depth,
        cc: sym.quality.complexity,
        added_lines: change.map_or(0, |c| c.added_lines),
        deleted_lines: change.map_or(0, |c| c.deleted_lines),
        flags: change.map_or_else(Vec::new, |c| c.flags.clone()),
    }
}

type RawRoute = (String, String, EdgeKind, Option<ChangeKind>, bool);
type PortSlotMap = BTreeMap<usize, (usize, usize)>;

fn assign_port_slots(
    raw_pairs: &[RawRoute],
    area_by_id: &BTreeMap<&str, Rect>,
) -> (PortSlotMap, PortSlotMap) {
    let mut out_ports: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut in_ports: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, (from, to, _, _, intra)) in raw_pairs.iter().enumerate() {
        if !intra {
            out_ports.entry(from.as_str()).or_default().push(idx);
            in_ports.entry(to.as_str()).or_default().push(idx);
        }
    }
    let sort_by_peer = |ports: &mut BTreeMap<&str, Vec<usize>>, use_target: bool| {
        for indices in ports.values_mut() {
            indices.sort_by_key(|&i| {
                let peer = if use_target {
                    raw_pairs[i].1.as_str()
                } else {
                    raw_pairs[i].0.as_str()
                };
                area_by_id.get(peer).map_or(0, |r| r.y * 2 + r.height)
            });
        }
    };
    sort_by_peer(&mut out_ports, true);
    sort_by_peer(&mut in_ports, false);

    let to_slot_map = |ports: BTreeMap<&str, Vec<usize>>| -> PortSlotMap {
        let mut map = BTreeMap::new();
        for indices in ports.values() {
            let total = indices.len();
            for (slot, &idx) in indices.iter().enumerate() {
                map.insert(idx, (slot, total));
            }
        }
        map
    };
    (to_slot_map(out_ports), to_slot_map(in_ports))
}

fn build_routes(
    cards: &[ImpactCard],
    left_drafts: &[NeighborDraft<'_>],
    right_drafts: &[NeighborDraft<'_>],
    subject_set: &BTreeSet<&str>,
    raw_edges: &[&ImpactEdge],
) -> Vec<ImpactRoute> {
    let area_by_id: BTreeMap<&str, Rect> = cards
        .iter()
        .map(|c| (c.symbol_id.as_str(), c.area))
        .collect();

    let mut raw_pairs: Vec<RawRoute> = Vec::new();
    for draft in left_drafts {
        for &subj in &draft.touched_subjects {
            if area_by_id.contains_key(subj) {
                raw_pairs.push((
                    draft.card.symbol_id.clone(),
                    subj.to_owned(),
                    draft.edge_kind,
                    draft.edge_change,
                    false,
                ));
            }
        }
    }
    for draft in right_drafts {
        for &subj in &draft.touched_subjects {
            if area_by_id.contains_key(subj) {
                raw_pairs.push((
                    subj.to_owned(),
                    draft.card.symbol_id.clone(),
                    draft.edge_kind,
                    draft.edge_change,
                    false,
                ));
            }
        }
    }
    let mut seen_intra = BTreeSet::new();
    for edge in raw_edges {
        if subject_set.contains(edge.from.as_str())
            && subject_set.contains(edge.to.as_str())
            && edge.from != edge.to
            && seen_intra.insert((edge.from.as_str(), edge.to.as_str()))
        {
            raw_pairs.push((
                edge.from.clone(),
                edge.to.clone(),
                edge.kind,
                edge.change_kind,
                true,
            ));
        }
    }

    let (out_slot, in_slot) = assign_port_slots(&raw_pairs, &area_by_id);

    let mut routes = Vec::with_capacity(raw_pairs.len());
    for (idx, (from_id, to_id, kind, change_kind, intra_column)) in
        raw_pairs.into_iter().enumerate()
    {
        let (Some(&from_rect), Some(&to_rect)) = (
            area_by_id.get(from_id.as_str()),
            area_by_id.get(to_id.as_str()),
        ) else {
            continue;
        };
        let (from_pt, to_pt) = if intra_column {
            (
                (
                    f32::from(from_rect.right()),
                    f32::from(from_rect.y) + f32::from(from_rect.height) * 0.5,
                ),
                (
                    f32::from(to_rect.right()),
                    f32::from(to_rect.y) + f32::from(to_rect.height) * 0.5,
                ),
            )
        } else {
            let (os, ot) = out_slot.get(&idx).copied().unwrap_or((0, 1));
            let (is, it) = in_slot.get(&idx).copied().unwrap_or((0, 1));
            (
                (
                    f32::from(from_rect.right()),
                    staggered_port_y(from_rect, os, ot),
                ),
                (f32::from(to_rect.x), staggered_port_y(to_rect, is, it)),
            )
        };
        routes.push(ImpactRoute {
            from_id,
            to_id,
            kind,
            change_kind,
            from_pt,
            to_pt,
            intra_column,
        });
    }
    routes
}

fn staggered_port_y(rect: Rect, slot: usize, total: usize) -> f32 {
    let margin = 0.65_f32.min(f32::from(rect.height) * 0.28);
    let span = (f32::from(rect.height) - 2.0 * margin).max(0.0);
    let frac = (slot as f32 + 0.5) / (total.max(1) as f32);
    f32::from(rect.y) + margin + span * frac
}

fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= 2 {
        path.to_owned()
    } else {
        parts[parts.len() - 2..].join("/")
    }
}

fn side_tag(side: NeighborSide) -> &'static str {
    match side {
        NeighborSide::Callers => "callers",
        NeighborSide::Callees => "callees",
    }
}
