use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use tree_sitter::Parser;

use super::quality::{
    analyze_symbol_in_tree_lines, compute_graph_erosion, parse_source_tree_with, GraphErosion,
    SymbolQuality,
};

#[derive(Clone, Debug, Default)]
pub struct ScipIndex {
    pub documents: Vec<ScipDocument>,
}

#[derive(Clone, Debug, Default)]
pub struct ScipDocument {
    pub relative_path: String,
    pub occurrences: Vec<ScipOccurrence>,
    pub symbols: Vec<ScipSymbolInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct ScipOccurrence {
    pub range: Vec<i32>,
    pub enclosing_range: Vec<i32>,
    pub symbol: String,
    pub symbol_roles: i32,
}

#[derive(Clone, Debug, Default)]
pub struct ScipSymbolInfo {
    pub symbol: String,
    pub kind: i32,
    pub display_name: String,
    pub signature: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Function,
    Method,
    Constructor,
    Model,
    Enum,
    Interface,
}

impl SymbolKind {
    #[must_use]
    pub const fn is_callable(self) -> bool {
        matches!(self, Self::Function | Self::Method | Self::Constructor)
    }

    #[must_use]
    pub const fn is_model(self) -> bool {
        matches!(self, Self::Model | Self::Enum | Self::Interface)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Constructor => "constructor",
            Self::Model => "model",
            Self::Enum => "enum",
            Self::Interface => "interface",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    Calls,
    Uses,
}

impl EdgeKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Calls => "calls",
            Self::Uses => "uses",
        }
    }
}

const ROLE_DEFINITION: i32 = 1;

fn classify_scip_kind(kind: i32, symbol: &str) -> Option<SymbolKind> {
    // SCIP SymbolInformation.Kind enum values for callables and data/type contracts.
    match kind {
        9 => Some(SymbolKind::Constructor),
        17 | 25 => Some(SymbolKind::Function),
        26 | 46 | 74 => Some(SymbolKind::Method),
        7 | 49 => Some(SymbolKind::Model),
        11 => Some(SymbolKind::Enum),
        21 | 53 => Some(SymbolKind::Interface),
        0 if symbol.ends_with("().") => Some(SymbolKind::Function),
        _ => None,
    }
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut val = 0_u64;
    let mut shift = 0_u32;
    loop {
        let &byte = buf
            .get(*pos)
            .ok_or_else(|| "truncated SCIP protobuf varint".to_owned())?;
        *pos += 1;
        val |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 64 {
            return Err("SCIP protobuf varint overflow".to_owned());
        }
    }
}

fn read_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = usize::try_from(read_varint(buf, pos)?).map_err(|_| "SCIP length overflow")?;
    let end = pos
        .checked_add(len)
        .filter(|&e| e <= buf.len())
        .ok_or_else(|| "truncated SCIP length-delimited field".to_owned())?;
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

fn skip_field(buf: &[u8], pos: &mut usize, wire_type: u64) -> Result<(), String> {
    match wire_type {
        0 => {
            let _ = read_varint(buf, pos)?;
        }
        1 => {
            *pos = pos
                .checked_add(8)
                .filter(|&e| e <= buf.len())
                .ok_or_else(|| "truncated SCIP fixed64".to_owned())?;
        }
        2 => {
            let _ = read_bytes(buf, pos)?;
        }
        5 => {
            *pos = pos
                .checked_add(4)
                .filter(|&e| e <= buf.len())
                .ok_or_else(|| "truncated SCIP fixed32".to_owned())?;
        }
        _ => return Err(format!("unsupported SCIP protobuf wire type {wire_type}")),
    }
    Ok(())
}

fn read_packed_i32s(bytes: &[u8], out: &mut Vec<i32>) -> Result<(), String> {
    let mut pos = 0;
    while pos < bytes.len() {
        out.push(read_varint(bytes, &mut pos)? as i32);
    }
    Ok(())
}

fn parse_signature_doc(bytes: &[u8]) -> Result<String, String> {
    let mut pos = 0;
    while pos < bytes.len() {
        let tag = read_varint(bytes, &mut pos)?;
        let (field, wt) = (tag >> 3, tag & 7);
        // Document.text is field 5 in scip.proto.
        if field == 5 && wt == 2 {
            return Ok(String::from_utf8_lossy(read_bytes(bytes, &mut pos)?).into_owned());
        }
        skip_field(bytes, &mut pos, wt)?;
    }
    Ok(String::new())
}

fn parse_symbol_info(bytes: &[u8]) -> Result<Option<ScipSymbolInfo>, String> {
    let mut symbol_raw: &[u8] = &[];
    let mut kind = 0_i32;
    let mut display_raw: &[u8] = &[];
    let mut sig_raw: Option<&[u8]> = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let tag = read_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => symbol_raw = read_bytes(bytes, &mut pos)?,
            (5, 0) => kind = read_varint(bytes, &mut pos)? as i32,
            (6, 2) => display_raw = read_bytes(bytes, &mut pos)?,
            (7, 2) => sig_raw = Some(read_bytes(bytes, &mut pos)?),
            (_, wt) => skip_field(bytes, &mut pos, wt)?,
        }
    }
    if symbol_raw.is_empty() || symbol_raw.starts_with(b"local ") {
        return Ok(None);
    }
    let signature = match sig_raw {
        Some(raw) => parse_signature_doc(raw)?,
        None => String::new(),
    };
    Ok(Some(ScipSymbolInfo {
        symbol: String::from_utf8_lossy(symbol_raw).into_owned(),
        kind,
        display_name: String::from_utf8_lossy(display_raw).into_owned(),
        signature,
    }))
}

fn parse_occurrence(bytes: &[u8]) -> Result<Option<ScipOccurrence>, String> {
    let mut symbol_raw: &[u8] = &[];
    let mut symbol_roles = 0_i32;
    let mut range_packed: Option<&[u8]> = None;
    let mut enclosing_packed: Option<&[u8]> = None;
    let mut range_unpacked = Vec::new();
    let mut enclosing_unpacked = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let tag = read_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => range_packed = Some(read_bytes(bytes, &mut pos)?),
            (1, 0) => range_unpacked.push(read_varint(bytes, &mut pos)? as i32),
            (2, 2) => symbol_raw = read_bytes(bytes, &mut pos)?,
            (3, 0) => symbol_roles = read_varint(bytes, &mut pos)? as i32,
            (7, 2) => enclosing_packed = Some(read_bytes(bytes, &mut pos)?),
            (7, 0) => enclosing_unpacked.push(read_varint(bytes, &mut pos)? as i32),
            (_, wt) => skip_field(bytes, &mut pos, wt)?,
        }
    }
    if symbol_raw.is_empty() || symbol_raw.starts_with(b"local ") {
        return Ok(None);
    }
    if let Some(raw) = range_packed {
        read_packed_i32s(raw, &mut range_unpacked)?;
    }
    if let Some(raw) = enclosing_packed {
        read_packed_i32s(raw, &mut enclosing_unpacked)?;
    }
    Ok(Some(ScipOccurrence {
        range: range_unpacked,
        enclosing_range: enclosing_unpacked,
        symbol: String::from_utf8_lossy(symbol_raw).into_owned(),
        symbol_roles,
    }))
}

fn parse_document(bytes: &[u8]) -> Result<ScipDocument, String> {
    let mut doc = ScipDocument::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let tag = read_varint(bytes, &mut pos)?;
        match (tag >> 3, tag & 7) {
            (1, 2) => {
                doc.relative_path = String::from_utf8_lossy(read_bytes(bytes, &mut pos)?).into();
            }
            (2, 2) => {
                if let Some(occ) = parse_occurrence(read_bytes(bytes, &mut pos)?)? {
                    doc.occurrences.push(occ);
                }
            }
            (3, 2) => {
                if let Some(sym) = parse_symbol_info(read_bytes(bytes, &mut pos)?)? {
                    doc.symbols.push(sym);
                }
            }
            (_, wt) => skip_field(bytes, &mut pos, wt)?,
        }
    }
    Ok(doc)
}

/// Decodes a binary `.scip` index without external protobuf dependencies.
pub fn parse_scip_index(bytes: &[u8]) -> Result<ScipIndex, String> {
    let mut index = ScipIndex::default();
    let mut pos = 0;
    while pos < bytes.len() {
        let tag = read_varint(bytes, &mut pos)?;
        let (field, wt) = (tag >> 3, tag & 7);
        if field == 2 && wt == 2 {
            index
                .documents
                .push(parse_document(read_bytes(bytes, &mut pos)?)?);
        } else {
            skip_field(bytes, &mut pos, wt)?;
        }
    }
    Ok(index)
}

#[derive(Clone, Debug)]
pub struct SymbolNode {
    pub id: String,
    pub label: String,
    pub kind: SymbolKind,
    pub path: String,
    /// 1-based inclusive start line of the symbol definition.
    pub start_line: usize,
    /// 1-based inclusive end line of the symbol definition.
    pub end_line: usize,
    pub signature: String,
    pub exported: bool,
    pub fan_in: usize,
    pub fan_out: usize,
    pub depth: usize,
    pub quality: SymbolQuality,
}

#[derive(Clone, Debug)]
pub struct CallEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    pub path: String,
    /// 1-based line number of the call/reference site.
    pub line: usize,
}

#[derive(Clone, Debug, Default)]
pub struct CallGraph {
    pub nodes: BTreeMap<String, SymbolNode>,
    pub edges: BTreeMap<String, CallEdge>,
    pub erosion: GraphErosion,
}

fn try_reuse_file_quality(
    nodes: &mut BTreeMap<String, SymbolNode>,
    ids: &[String],
    prev_nodes: &BTreeMap<String, SymbolNode>,
) -> bool {
    let all_match = ids.iter().all(|id| {
        matches!(
            (nodes.get(id), prev_nodes.get(id)),
            (Some(cur), Some(prev))
                if cur.path == prev.path
                    && cur.start_line == prev.start_line
                    && cur.end_line == prev.end_line
                    && cur.fan_out == prev.fan_out
        )
    });
    if !all_match {
        return false;
    }
    for id in ids {
        if let (Some(cur), Some(prev)) = (nodes.get_mut(id), prev_nodes.get(id)) {
            cur.quality = prev.quality.clone();
        }
    }
    true
}

struct FileQualityTask {
    path: String,
    source: String,
    symbols: Vec<(String, usize, usize, bool)>,
}

fn analyze_file_quality_batch(tasks: &[FileQualityTask]) -> Vec<(String, SymbolQuality)> {
    let mut parser = Parser::new();
    let mut results = Vec::new();
    for task in tasks {
        let tree = parse_source_tree_with(&mut parser, &task.path, &task.source);
        let lines: Vec<&str> = task.source.lines().collect();
        for (id, start_line, end_line, single_call_out) in &task.symbols {
            let mut quality = analyze_symbol_in_tree_lines(
                tree.as_ref(),
                &task.source,
                &lines,
                *start_line,
                *end_line,
            );
            quality.trivial_wrapper &= *single_call_out;
            results.push((id.clone(), quality));
        }
    }
    results
}

fn run_file_quality_tasks(tasks: &[FileQualityTask]) -> Vec<(String, SymbolQuality)> {
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(tasks.len());
    if workers <= 1 || tasks.len() < 4 {
        return analyze_file_quality_batch(tasks);
    }
    let chunk_size = tasks.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = tasks
            .chunks(chunk_size)
            .map(|chunk| scope.spawn(move || analyze_file_quality_batch(chunk)))
            .collect();
        let mut all = Vec::new();
        for handle in handles {
            if let Ok(part) = handle.join() {
                all.extend(part);
            }
        }
        all
    })
}

impl CallGraph {
    #[cfg(test)]
    /// Populates per-symbol Tree-sitter quality metrics (parsing each source file at most once)
    /// and graph-level erosion metrics (SCC cycles, duplicate bodies, propagation cost).
    pub fn enrich_quality(&mut self, mut read_file: impl FnMut(&str) -> Option<String>) {
        self.enrich_quality_reusing_unmodified(
            |paths| {
                paths
                    .iter()
                    .filter_map(|&p| read_file(p).map(|s| (p.to_owned(), s)))
                    .collect()
            },
            None,
            &HashSet::new(),
            false,
        );
    }

    /// Populates per-symbol Tree-sitter quality metrics in parallel across files.
    /// When `only_changed` is `true` (`ImpactMode::Fast`), only files in `changed_paths`
    /// are parsed by Tree-sitter; otherwise untouched files reuse matching `SymbolQuality`
    /// from `reusable` when available. `read_files` receives all non-reused paths at once
    /// so commit snapshots can batch-read blobs in a single VCS call.
    pub(crate) fn enrich_quality_reusing_unmodified(
        &mut self,
        read_files: impl FnOnce(&[&str]) -> HashMap<String, String>,
        reusable: Option<&BTreeMap<String, SymbolNode>>,
        changed_paths: &HashSet<&str>,
        only_changed: bool,
    ) {
        let mut calls_out: BTreeMap<&str, usize> = BTreeMap::new();
        for edge in self.edges.values().filter(|e| e.kind == EdgeKind::Calls) {
            *calls_out.entry(edge.from.as_str()).or_default() += 1;
        }

        let mut node_ids_by_path: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (id, node) in &self.nodes {
            if node.kind.is_callable()
                && (!only_changed || changed_paths.contains(node.path.as_str()))
            {
                node_ids_by_path
                    .entry(node.path.clone())
                    .or_default()
                    .push(id.clone());
            }
        }

        let mut to_fetch: Vec<(String, Vec<String>)> = Vec::new();
        for (path, ids) in node_ids_by_path {
            let can_reuse = !only_changed && !changed_paths.contains(path.as_str());
            if let Some(prev_nodes) = reusable.filter(|_| can_reuse) {
                if try_reuse_file_quality(&mut self.nodes, &ids, prev_nodes) {
                    continue;
                }
            }
            to_fetch.push((path, ids));
        }

        let path_refs: Vec<&str> = to_fetch.iter().map(|(p, _)| p.as_str()).collect();
        let mut sources = if path_refs.is_empty() {
            HashMap::new()
        } else {
            read_files(&path_refs)
        };

        let mut tasks = Vec::new();
        for (path, ids) in to_fetch {
            let Some(source) = sources.remove(&path) else {
                continue;
            };
            let symbols = ids
                .into_iter()
                .filter_map(|id| {
                    let node = self.nodes.get(&id)?;
                    let single_call = calls_out.get(id.as_str()).copied() == Some(1);
                    Some((id, node.start_line, node.end_line, single_call))
                })
                .collect();
            tasks.push(FileQualityTask {
                path,
                source,
                symbols,
            });
        }

        for (id, quality) in run_file_quality_tasks(&tasks) {
            if let Some(node) = self.nodes.get_mut(&id) {
                node.quality = quality;
            }
        }

        let callable_nodes: Vec<(&str, &SymbolQuality)> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.kind.is_callable())
            .map(|(id, n)| (id.as_str(), &n.quality))
            .collect();
        let all_ids: Vec<&str> = self.nodes.keys().map(String::as_str).collect();
        let edge_pairs: Vec<(&str, &str)> = self
            .edges
            .values()
            .map(|e| (e.from.as_str(), e.to.as_str()))
            .collect();
        self.erosion = compute_graph_erosion(&callable_nodes, &all_ids, &edge_pairs);
    }
}

/// Normalizes a SCIP symbol string by stripping package version tokens so version bumps
/// do not churn entity IDs, and extracts a concise `Type::method` display label.
pub fn normalize_symbol(symbol: &str) -> (String, String) {
    let parts: Vec<&str> = symbol.splitn(5, ' ').collect();
    if parts.len() == 5 {
        let descriptor = parts[4];
        let stable = format!("fn:{}:{descriptor}", parts[2]);
        let clean = descriptor
            .trim_end_matches("().")
            .trim_end_matches('.')
            .replace("impl#[", "")
            .replace("impl#", "")
            .replace(']', "::")
            .replace(['#', '/'], "::");
        let segments: Vec<&str> = clean.split("::").filter(|s| !s.is_empty()).collect();
        let label = segments
            .iter()
            .rev()
            .take(2)
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .join("::");
        (stable, label)
    } else {
        (format!("fn:{symbol}"), symbol.to_owned())
    }
}

fn range_lines_one_based(range: &[i32]) -> Option<(usize, usize)> {
    let start = usize::try_from(*range.first()?).ok()?;
    let end = if range.len() >= 4 {
        usize::try_from(range[2]).ok()?
    } else {
        start
    };
    Some((start + 1, end.max(start) + 1))
}

struct Definitions {
    raw_to_id: BTreeMap<String, String>,
    nodes: BTreeMap<String, SymbolNode>,
    callable_spans_by_file: BTreeMap<String, Vec<(usize, usize, String)>>,
}

fn collect_definitions(index: &ScipIndex) -> Definitions {
    let mut sym_info: BTreeMap<&str, &ScipSymbolInfo> = BTreeMap::new();
    for doc in &index.documents {
        for sym in &doc.symbols {
            sym_info.entry(sym.symbol.as_str()).or_insert(sym);
        }
    }

    let mut raw_to_id = BTreeMap::new();
    let mut nodes = BTreeMap::new();
    let mut callable_spans_by_file: BTreeMap<String, Vec<(usize, usize, String)>> = BTreeMap::new();

    for doc in &index.documents {
        for occ in &doc.occurrences {
            if occ.symbol_roles & ROLE_DEFINITION == 0
                || occ.symbol.is_empty()
                || occ.symbol.starts_with("local ")
            {
                continue;
            }
            let info = sym_info.get(occ.symbol.as_str()).copied();
            let Some(kind) = classify_scip_kind(info.map_or(0, |i| i.kind), &occ.symbol) else {
                continue;
            };
            let Some((start_line, end_line)) = range_lines_one_based(&occ.enclosing_range)
                .or_else(|| range_lines_one_based(&occ.range))
            else {
                continue;
            };
            let (id, fallback_label) = normalize_symbol(&occ.symbol);
            let signature = info.map(|i| i.signature.clone()).unwrap_or_default();
            let exported = signature.starts_with("pub ") || signature.starts_with("export ");
            let label = if fallback_label.is_empty() {
                info.map_or_else(|| id.clone(), |i| i.display_name.clone())
            } else {
                fallback_label
            };
            raw_to_id.insert(occ.symbol.clone(), id.clone());
            if kind.is_callable() {
                callable_spans_by_file
                    .entry(doc.relative_path.clone())
                    .or_default()
                    .push((start_line, end_line, id.clone()));
            }
            nodes.entry(id.clone()).or_insert(SymbolNode {
                id,
                label,
                kind,
                path: doc.relative_path.clone(),
                start_line,
                end_line,
                signature,
                exported,
                fan_in: 0,
                fan_out: 0,
                depth: 0,
                quality: SymbolQuality::default(),
            });
        }
    }
    Definitions {
        raw_to_id,
        nodes,
        callable_spans_by_file,
    }
}

fn compute_depths(nodes: &mut BTreeMap<String, SymbolNode>, edges: &BTreeMap<String, CallEdge>) {
    let mut callers: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut callees: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for edge in edges.values() {
        callers
            .entry(edge.to.as_str())
            .or_default()
            .insert(edge.from.as_str());
        callees
            .entry(edge.from.as_str())
            .or_default()
            .insert(edge.to.as_str());
    }
    for (id, node) in nodes.iter_mut() {
        node.fan_in = callers.get(id.as_str()).map_or(0, BTreeSet::len);
        node.fan_out = callees.get(id.as_str()).map_or(0, BTreeSet::len);
    }

    let mut depth: BTreeMap<String, usize> = BTreeMap::new();
    let mut queue = VecDeque::new();
    for (id, node) in nodes.iter() {
        if node.fan_in == 0 {
            depth.insert(id.clone(), 0);
            queue.push_back(id.clone());
        }
    }
    if queue.is_empty() {
        for (id, node) in nodes.iter() {
            if node.exported {
                depth.insert(id.clone(), 0);
                queue.push_back(id.clone());
            }
        }
    }
    while let Some(curr) = queue.pop_front() {
        let next_d = depth.get(&curr).copied().unwrap_or(0) + 1;
        if let Some(targets) = callees.get(curr.as_str()) {
            for &target in targets {
                if !depth.contains_key(target) {
                    depth.insert(target.to_owned(), next_d);
                    queue.push_back(target.to_owned());
                }
            }
        }
    }
    for (id, node) in nodes.iter_mut() {
        node.depth = depth.get(id).copied().unwrap_or(0);
    }
}

pub fn extract_call_graph(index: &ScipIndex) -> CallGraph {
    let Definitions {
        raw_to_id,
        mut nodes,
        mut callable_spans_by_file,
    } = collect_definitions(index);
    for spans in callable_spans_by_file.values_mut() {
        spans.sort_unstable_by_key(|(start, _, _)| *start);
    }
    let mut edges = BTreeMap::new();

    for doc in &index.documents {
        let Some(spans) = callable_spans_by_file.get(&doc.relative_path) else {
            continue;
        };
        for occ in &doc.occurrences {
            if occ.symbol_roles & ROLE_DEFINITION != 0 {
                continue;
            }
            let Some(callee_id) = raw_to_id.get(&occ.symbol) else {
                continue;
            };
            let Some((ref_line, _)) = range_lines_one_based(&occ.range) else {
                continue;
            };
            let caller = spans
                .iter()
                .take_while(|(s, _, _)| *s <= ref_line)
                .filter(|(_, e, _)| ref_line <= *e)
                .min_by_key(|(s, e, _)| e - s)
                .map(|(_, _, id)| id);
            let Some(caller_id) = caller.filter(|c| *c != callee_id) else {
                continue;
            };
            let edge_kind = match nodes.get(callee_id).map(|n| n.kind) {
                Some(kind) if kind.is_model() => EdgeKind::Uses,
                _ => EdgeKind::Calls,
            };
            let edge_id = format!("call:{caller_id}->{callee_id}");
            edges.entry(edge_id).or_insert(CallEdge {
                from: caller_id.clone(),
                to: callee_id.clone(),
                kind: edge_kind,
                path: doc.relative_path.clone(),
                line: ref_line,
            });
        }
    }

    compute_depths(&mut nodes, &edges);
    CallGraph {
        nodes,
        edges,
        erosion: GraphErosion::default(),
    }
}

#[cfg(test)]
pub(crate) mod test_encoder {
    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                break;
            }
            out.push(byte | 0x80);
        }
    }

    fn encode_bytes_field(field: u64, bytes: &[u8], out: &mut Vec<u8>) {
        encode_varint((field << 3) | 2, out);
        encode_varint(bytes.len() as u64, out);
        out.extend_from_slice(bytes);
    }

    fn encode_varint_field(field: u64, val: u64, out: &mut Vec<u8>) {
        encode_varint(field << 3, out);
        encode_varint(val, out);
    }

    fn encode_packed_i32_field(field: u64, vals: &[i32], out: &mut Vec<u8>) {
        let mut packed = Vec::new();
        for &v in vals {
            encode_varint(v as u64, &mut packed);
        }
        encode_bytes_field(field, &packed, out);
    }

    pub fn encode_symbol_info(symbol: &str, kind: i32, display_name: &str, sig: &str) -> Vec<u8> {
        let mut out = Vec::new();
        encode_bytes_field(1, symbol.as_bytes(), &mut out);
        encode_varint_field(5, kind as u64, &mut out);
        if !display_name.is_empty() {
            encode_bytes_field(6, display_name.as_bytes(), &mut out);
        }
        if !sig.is_empty() {
            let mut sig_doc = Vec::new();
            encode_bytes_field(5, sig.as_bytes(), &mut sig_doc);
            encode_bytes_field(7, &sig_doc, &mut out);
        }
        out
    }

    pub fn encode_occurrence(
        range: &[i32],
        enclosing: &[i32],
        symbol: &str,
        roles: i32,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        encode_packed_i32_field(1, range, &mut out);
        encode_bytes_field(2, symbol.as_bytes(), &mut out);
        if roles != 0 {
            encode_varint_field(3, roles as u64, &mut out);
        }
        if !enclosing.is_empty() {
            encode_packed_i32_field(7, enclosing, &mut out);
        }
        out
    }

    pub fn encode_document(path: &str, occs: &[Vec<u8>], syms: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        encode_bytes_field(1, path.as_bytes(), &mut out);
        for occ in occs {
            encode_bytes_field(2, occ, &mut out);
        }
        for sym in syms {
            encode_bytes_field(3, sym, &mut out);
        }
        out
    }

    pub fn encode_index(docs: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for doc in docs {
            encode_bytes_field(2, doc, &mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::test_encoder::*;
    use super::*;

    #[test]
    fn decodes_scip_index_and_extracts_call_and_model_edges() {
        let sym_entry = "rust-analyzer cargo app 0.1.0 api/handle().";
        let sym_svc = "rust-analyzer cargo app 0.1.0 service/OrderService#process().";
        let sym_model = "rust-analyzer cargo app 0.1.0 db/Order#";

        let doc = encode_document(
            "src/app.rs",
            &[
                encode_occurrence(&[0, 0, 5], &[0, 0, 4, 1], sym_entry, ROLE_DEFINITION),
                encode_occurrence(&[2, 4, 11], &[], sym_svc, 0),
                encode_occurrence(&[6, 0, 7], &[6, 0, 12, 1], sym_svc, ROLE_DEFINITION),
                encode_occurrence(&[8, 8, 13], &[], sym_model, 0),
                encode_occurrence(&[14, 0, 5], &[14, 0, 18, 1], sym_model, ROLE_DEFINITION),
            ],
            &[
                encode_symbol_info(sym_entry, 17, "handle", "pub fn handle()"),
                encode_symbol_info(sym_svc, 26, "process", "pub fn process(&self, o: Order)"),
                encode_symbol_info(sym_model, 49, "Order", "pub struct Order"),
            ],
        );
        let bytes = encode_index(&[doc]);
        let index = parse_scip_index(&bytes).expect("decode scip");
        let graph = extract_call_graph(&index);

        assert_eq!(graph.nodes.len(), 3);
        let (entry_id, entry_label) = normalize_symbol(sym_entry);
        let (svc_id, svc_label) = normalize_symbol(sym_svc);
        let (model_id, _) = normalize_symbol(sym_model);

        assert_eq!(entry_label, "api::handle");
        assert_eq!(svc_label, "OrderService::process");
        assert_eq!(graph.nodes[&entry_id].start_line, 1);
        assert_eq!(graph.nodes[&entry_id].end_line, 5);
        assert_eq!(graph.nodes[&entry_id].depth, 0);
        assert_eq!(graph.nodes[&svc_id].depth, 1);
        assert_eq!(graph.nodes[&svc_id].fan_in, 1);
        assert_eq!(graph.nodes[&model_id].kind, SymbolKind::Model);
        assert_eq!(graph.nodes[&model_id].depth, 2);

        assert_eq!(graph.edges.len(), 2);
        assert_eq!(
            graph.edges[&format!("call:{entry_id}->{svc_id}")].kind,
            EdgeKind::Calls
        );
        assert_eq!(
            graph.edges[&format!("call:{svc_id}->{model_id}")].kind,
            EdgeKind::Uses
        );

        // Package version bumps must preserve symbol identity and label.
        let v1 = normalize_symbol("rust-analyzer cargo app 0.1.0 orders/impl#[Order]charge().");
        let v2 = normalize_symbol("rust-analyzer cargo app 0.2.0 orders/impl#[Order]charge().");
        assert_eq!(v1, v2);
        assert_eq!(v1.1, "Order::charge");

        // Corrupt or truncated protobuf payloads return Err without panicking.
        for bad in [&[0x80u8][..], &[0x12, 0x05, 0x01][..], &[0x0e][..]] {
            assert!(parse_scip_index(bad).is_err());
        }
    }

    #[test]
    fn parser_skips_local_symbols_and_reuses_unmodified_file_quality() {
        let sym_a = "rust-analyzer cargo app 0.1.0 a/unchanged().";
        let sym_b = "rust-analyzer cargo app 0.1.0 b/changed().";
        let doc_a = encode_document(
            "src/a.rs",
            &[
                encode_occurrence(&[0, 0, 9], &[0, 0, 2, 1], sym_a, ROLE_DEFINITION),
                encode_occurrence(&[1, 4, 5], &[], "local 0", ROLE_DEFINITION),
                encode_occurrence(&[1, 8, 9], &[], "local 0", 0),
            ],
            &[
                encode_symbol_info(sym_a, 17, "unchanged", "pub fn unchanged()"),
                encode_symbol_info("local 0", 0, "x", ""),
            ],
        );
        let doc_b = encode_document(
            "src/b.rs",
            &[encode_occurrence(
                &[0, 0, 7],
                &[0, 0, 2, 1],
                sym_b,
                ROLE_DEFINITION,
            )],
            &[encode_symbol_info(sym_b, 17, "changed", "pub fn changed()")],
        );
        let bytes = encode_index(&[doc_a, doc_b]);
        let index = parse_scip_index(&bytes).expect("decode scip");
        assert_eq!(index.documents[0].occurrences.len(), 1);
        assert_eq!(index.documents[0].symbols.len(), 1);

        let src_a = "pub fn unchanged() {\n    let x = 1;\n}\n";
        let src_b_old = "pub fn changed() {\n    let y = 1;\n}\n";
        let src_b_new = "pub fn changed() {\n    if true { let y = 2; }\n}\n";

        let mut before = extract_call_graph(&index);
        before.enrich_quality(|p| match p {
            "src/a.rs" => Some(src_a.to_owned()),
            "src/b.rs" => Some(src_b_old.to_owned()),
            _ => None,
        });

        let mut after = extract_call_graph(&index);
        let mut read_paths = Vec::new();
        let changed = HashSet::from(["src/b.rs"]);
        after.enrich_quality_reusing_unmodified(
            |paths| {
                paths
                    .iter()
                    .filter_map(|&p| {
                        read_paths.push(p.to_owned());
                        match p {
                            "src/a.rs" => Some((p.to_owned(), src_a.to_owned())),
                            "src/b.rs" => Some((p.to_owned(), src_b_new.to_owned())),
                            _ => None,
                        }
                    })
                    .collect()
            },
            Some(&before.nodes),
            &changed,
            false,
        );

        assert_eq!(read_paths, vec!["src/b.rs"]);
        let (id_a, _) = normalize_symbol(sym_a);
        let (id_b, _) = normalize_symbol(sym_b);
        assert_eq!(after.nodes[&id_a].quality, before.nodes[&id_a].quality);
        assert!(after.nodes[&id_b].quality.complexity > before.nodes[&id_b].quality.complexity);

        // `only_changed = true` (`ImpactMode::Fast`) skips untouched files even without `reusable`.
        let mut fast = extract_call_graph(&index);
        let mut fast_reads = Vec::new();
        fast.enrich_quality_reusing_unmodified(
            |paths| {
                paths
                    .iter()
                    .filter_map(|&p| {
                        fast_reads.push(p.to_owned());
                        match p {
                            "src/a.rs" => Some((p.to_owned(), src_a.to_owned())),
                            "src/b.rs" => Some((p.to_owned(), src_b_new.to_owned())),
                            _ => None,
                        }
                    })
                    .collect()
            },
            None,
            &changed,
            true,
        );
        assert_eq!(fast_reads, vec!["src/b.rs"]);
        assert_eq!(fast.nodes[&id_b].quality, after.nodes[&id_b].quality);
        assert_eq!(fast.nodes[&id_a].quality.body_hash, 0);
    }

    #[test]
    fn parallel_file_quality_enrichment_populates_all_files() {
        let mut docs = Vec::new();
        let mut expected_ids = Vec::new();
        for i in 0..5 {
            let sym = format!("rust-analyzer cargo app 0.1.0 m{i}/work{i}().");
            docs.push(encode_document(
                &format!("src/m{i}.rs"),
                &[encode_occurrence(
                    &[0, 0, 5],
                    &[0, 0, 2, 1],
                    &sym,
                    ROLE_DEFINITION,
                )],
                &[encode_symbol_info(
                    &sym,
                    17,
                    &format!("work{i}"),
                    &format!("pub fn work{i}()"),
                )],
            ));
            expected_ids.push(normalize_symbol(&sym).0);
        }
        let multi_idx = parse_scip_index(&encode_index(&docs)).expect("decode multi");
        let mut multi_graph = extract_call_graph(&multi_idx);
        multi_graph.enrich_quality(|_| {
            Some("pub fn work() {\n    if true { let x = 1; }\n}\n".to_owned())
        });
        for id in &expected_ids {
            assert_eq!(multi_graph.nodes[id].quality.complexity, 2);
        }
    }
}
