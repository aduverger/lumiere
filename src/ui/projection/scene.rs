use std::collections::{BTreeMap, BTreeSet};

use graphlay::{Direction, GraphBuilder, LayoutOptions, MergeEdges, PortSides};
use ratatui::layout::{Position, Rect, Size};

use crate::projection::{
    ChangeKind, EdgeKind, ImpactModel, ImpactSymbol, SymbolKind, TierFileSlice,
};

const UNIT: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardRole {
    Subject,
    Neighbor,
}

#[derive(Clone, Debug)]
pub(crate) struct ImpactCard {
    pub(crate) symbol_id: String,
    pub(crate) label: String,
    pub(crate) kind: SymbolKind,
    pub(crate) path: String,
    pub(crate) start_line: usize,
    pub(crate) signature: String,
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
    pub(crate) points: Vec<Position>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ImpactScene {
    pub(crate) cards: Vec<ImpactCard>,
    pub(crate) routes: Vec<ImpactRoute>,
    pub(crate) size: Size,
    pub(crate) subject_count: usize,
    pub(crate) neighbor_count: usize,
}

impl ImpactScene {
    pub(crate) fn build(
        model: &ImpactModel,
        slice: &TierFileSlice,
        pane: Size,
    ) -> Result<Self, String> {
        let subject_set: BTreeSet<&str> = slice.symbol_ids.iter().map(String::as_str).collect();
        let (neighbor_ids, edges) = model.neighborhood(&slice.symbol_ids);

        let mut ordered_symbols: Vec<(&ImpactSymbol, CardRole)> = Vec::new();
        for id in &slice.symbol_ids {
            if let Some(sym) = model.symbols.get(id) {
                ordered_symbols.push((sym, CardRole::Subject));
            }
        }
        let subject_count = ordered_symbols.len();

        let mut neighbors: Vec<&ImpactSymbol> = neighbor_ids
            .iter()
            .filter(|id| !subject_set.contains(id.as_str()))
            .filter_map(|id| model.symbols.get(id))
            .collect();
        neighbors.sort_by(|a, b| {
            let pa = a.change.as_ref().map_or(0, |c| c.priority);
            let pb = b.change.as_ref().map_or(0, |c| c.priority);
            pb.cmp(&pa)
                .then_with(|| b.fan_in.cmp(&a.fan_in))
                .then_with(|| a.label.cmp(&b.label))
        });
        for sym in neighbors {
            ordered_symbols.push((sym, CardRole::Neighbor));
        }
        let neighbor_count = ordered_symbols.len().saturating_sub(subject_count);

        if ordered_symbols.is_empty() {
            return Ok(Self::default());
        }

        let card_width = (pane.width / 3).clamp(22, 34);
        let (drawing, box_sizes, routed_edges, edge_ids) =
            compute_layout(&ordered_symbols, &edges, pane, card_width)?;
        let origin_x = drawing.bounds.min.x;
        let origin_y = drawing.bounds.min.y;
        let pad_x = 2_u16;
        let pad_y = 1_u16;

        let mut cards = Vec::with_capacity(ordered_symbols.len());
        let mut max_right = 0_u16;
        let mut max_bottom = 0_u16;

        for ((sym, role), (placed, box_sz)) in ordered_symbols
            .iter()
            .zip(drawing.nodes.iter().zip(box_sizes.iter()))
        {
            let left = ((placed.center.x - placed.size.width * 0.5 - origin_x) / UNIT)
                .round()
                .max(0.0) as u16
                + pad_x;
            let top = ((placed.center.y - placed.size.height * 0.5 - origin_y) / UNIT)
                .round()
                .max(0.0) as u16
                + pad_y;
            let area = Rect::new(left, top, box_sz.width, box_sz.height);
            max_right = max_right.max(area.right() + pad_x);
            max_bottom = max_bottom.max(area.bottom() + pad_y);
            cards.push(card_from_symbol(sym, *role, area));
        }

        let mut routes = Vec::with_capacity(routed_edges.len());
        for (edge, eid) in routed_edges.into_iter().zip(edge_ids) {
            let Some(route) = drawing.edges.get(eid.index()) else {
                continue;
            };
            let points: Vec<Position> = route
                .points
                .iter()
                .map(|p| {
                    let x = ((p.x - origin_x) / UNIT).round().max(0.0) as u16 + pad_x;
                    let y = ((p.y - origin_y) / UNIT).round().max(0.0) as u16 + pad_y;
                    max_right = max_right.max(x + pad_x);
                    max_bottom = max_bottom.max(y + pad_y);
                    Position::new(x, y)
                })
                .collect();
            routes.push(ImpactRoute {
                from_id: edge.from.clone(),
                to_id: edge.to.clone(),
                kind: edge.kind,
                change_kind: edge.change_kind,
                points,
            });
        }

        Ok(Self {
            cards,
            routes,
            size: Size::new(max_right.max(1), max_bottom.max(1)),
            subject_count,
            neighbor_count,
        })
    }

    pub(crate) fn card_offset(&self, pane: Size) -> Position {
        let ox = pane.width.saturating_sub(self.size.width) / 2;
        let oy = pane.height.saturating_sub(self.size.height) / 2;
        Position::new(ox, oy)
    }

    /// Computes a compact full-width horizontal strip enclosing the focused card (and any
    /// incident routes if they stay compact) so Kitty can transmit a tiny `U=1` focus patch
    /// instead of re-encoding the entire viewport.
    pub(crate) fn focus_strip(
        &self,
        pane: Rect,
        viewport: Position,
        offset: Position,
        focus_idx: usize,
    ) -> Option<Rect> {
        let card = self.cards.get(focus_idx)?;
        let mut min_y = i32::from(card.area.y);
        let mut max_y = i32::from(card.area.bottom());

        for route in &self.routes {
            if route.from_id == card.symbol_id || route.to_id == card.symbol_id {
                for p in &route.points {
                    min_y = min_y.min(i32::from(p.y).saturating_sub(1));
                    max_y = max_y.max(i32::from(p.y).saturating_add(2));
                }
            }
        }
        // Include connected neighbor endpoint rings in the strip as well.
        for other in &self.cards {
            if self.is_endpoint_of(focus_idx, &other.symbol_id) {
                min_y = min_y.min(i32::from(other.area.y));
                max_y = max_y.max(i32::from(other.area.bottom()));
            }
        }

        let shift_y = i32::from(pane.y) + i32::from(offset.y) - i32::from(viewport.y);
        let top = (min_y - 1 + shift_y).clamp(i32::from(pane.y), i32::from(pane.bottom())) as u16;
        let bottom =
            (max_y + 1 + shift_y).clamp(i32::from(pane.y), i32::from(pane.bottom())) as u16;
        let height = bottom.saturating_sub(top);
        (height > 0).then(|| Rect::new(pane.x, top, pane.width, height))
    }

    pub(crate) fn is_endpoint_of(&self, focus_idx: usize, symbol_id: &str) -> bool {
        let Some(focused) = self.cards.get(focus_idx) else {
            return false;
        };
        if focused.symbol_id == symbol_id {
            return false;
        }
        self.routes.iter().any(|r| {
            (r.from_id == focused.symbol_id && r.to_id == symbol_id)
                || (r.to_id == focused.symbol_id && r.from_id == symbol_id)
        })
    }

    /// Computes a deterministic hash of the static scene geometry + content for caching `BaseLayer`.
    pub(crate) fn base_hash(
        &self,
        viewport: Position,
        theme_tag: u64,
        model_generation: u64,
    ) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ theme_tag;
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

type LayoutArtifacts<'a> = (
    graphlay::Layout,
    Vec<Size>,
    Vec<&'a crate::projection::ImpactEdge>,
    Vec<graphlay::EdgeId>,
);

fn compute_layout<'a>(
    ordered_symbols: &[(&ImpactSymbol, CardRole)],
    edges: &[&'a crate::projection::ImpactEdge],
    pane: Size,
    card_width: u16,
) -> Result<LayoutArtifacts<'a>, String> {
    let mut builder = GraphBuilder::new();
    let mut node_by_id = BTreeMap::new();
    let mut box_sizes = Vec::with_capacity(ordered_symbols.len());

    for (sym, role) in ordered_symbols {
        let size = card_size(sym, *role, card_width);
        let node_id = builder.add_box(graphlay::Size::new(
            f64::from(size.width) * UNIT,
            f64::from(size.height) * UNIT,
        ));
        node_by_id.insert(sym.id.as_str(), node_id);
        box_sizes.push(size);
    }

    let mut routed_edges = Vec::new();
    let mut edge_ids = Vec::new();
    for &edge in edges {
        let (Some(&from), Some(&to)) = (
            node_by_id.get(edge.from.as_str()),
            node_by_id.get(edge.to.as_str()),
        ) else {
            continue;
        };
        edge_ids.push(builder.connect(from, to));
        routed_edges.push(edge);
    }

    let mut options = LayoutOptions::layered_default();
    options.direction = Direction::TopBottom;
    options.routing.port_sides = PortSides::FacingOnly;
    options.routing.merge_edges = MergeEdges::None;
    options.spacing.node_gap = if pane.width < 64 { UNIT } else { 2.0 * UNIT };
    options.spacing.dummy_gap = 1.5 * UNIT;
    options.spacing.layer_gap = if pane.height < 22 {
        2.0 * UNIT
    } else {
        4.0 * UNIT
    };
    options.routing.lane_gap = UNIT;
    options.spacing.stub = if pane.height < 22 { UNIT } else { 1.5 * UNIT };
    options.spacing.isolated_gap = UNIT;
    options.spacing.isolated_max_columns = usize::from((pane.width / (card_width + 1)).max(1));

    let drawing = graphlay::layout(&builder.build(), &options).map_err(|e| e.to_string())?;
    Ok((drawing, box_sizes, routed_edges, edge_ids))
}

fn card_size(sym: &ImpactSymbol, role: CardRole, base_width: u16) -> Size {
    let label_len = sym.label.chars().count();
    let extra = if sym.change.is_some() { 14 } else { 10 };
    let width = base_width.max((label_len + extra).min(36) as u16);
    let height = if sym.change.is_some() || role == CardRole::Subject {
        5
    } else {
        4
    };
    Size::new(width, height)
}

fn card_from_symbol(sym: &ImpactSymbol, role: CardRole, area: Rect) -> ImpactCard {
    let change = sym.change.as_ref();
    ImpactCard {
        symbol_id: sym.id.clone(),
        label: sym.label.clone(),
        kind: sym.kind,
        path: sym.path.clone(),
        start_line: sym.start_line,
        signature: sym.signature.clone(),
        role,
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
