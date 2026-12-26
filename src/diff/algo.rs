use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;

use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};

use super::{
    expand_tabs, ChangeType, DiffFullscreen, DiffLine, DiffRows, DiffSide, HiddenLinesKind,
    HunkLineSpan, InlineSegment, LineStats, UnifiedRow,
};

const MAX_INLINE_DIFF_BYTES: usize = 8_192;

fn has_meaningful_content(s: &str) -> bool {
    s.chars().any(|c| !c.is_whitespace())
}

/// Word-level diff segments for a modified line pair, suppressed when either
/// line exceeds `MAX_INLINE_DIFF_BYTES` or less than 20% of non-whitespace
/// content is unchanged (Git's diff-highlight heuristic).
fn compute_word_diff(
    old_text: &str,
    new_text: &str,
) -> Option<(Vec<InlineSegment>, Vec<InlineSegment>)> {
    const MIN_UNCHANGED_RATIO: f64 = 0.20;
    if old_text.len() > MAX_INLINE_DIFF_BYTES || new_text.len() > MAX_INLINE_DIFF_BYTES {
        return None;
    }
    let diff = TextDiff::configure().diff_unicode_words(old_text, new_text);

    let mut old_segments = Vec::new();
    let mut new_segments = Vec::new();
    let mut unchanged_len = 0usize;

    for change in diff.iter_all_changes() {
        let text = change.value().to_string();
        match change.tag() {
            ChangeTag::Equal => {
                if has_meaningful_content(&text) {
                    unchanged_len += text.trim().len();
                }
                old_segments.push(InlineSegment {
                    text: text.clone(),
                    emphasized: false,
                });
                new_segments.push(InlineSegment {
                    text,
                    emphasized: false,
                });
            }
            ChangeTag::Delete => {
                old_segments.push(InlineSegment {
                    text,
                    emphasized: true,
                });
            }
            ChangeTag::Insert => {
                new_segments.push(InlineSegment {
                    text,
                    emphasized: true,
                });
            }
        }
    }

    let total_len = old_text.trim().len().max(new_text.trim().len());
    if total_len == 0 || (unchanged_len as f64 / total_len as f64) < MIN_UNCHANGED_RATIO {
        return None;
    }

    Some((old_segments, new_segments))
}

pub fn count_added_removed(old: &str, new: &str) -> (usize, usize) {
    let diff = TextDiff::from_lines(old, new);
    let mut added = 0usize;
    let mut removed = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }
    (added, removed)
}

pub fn compute_line_stats(side_by_side: &[DiffLine]) -> LineStats {
    let mut added = 0;
    let mut removed = 0;
    for line in side_by_side {
        match line.change_type {
            ChangeType::Insert => added += 1,
            ChangeType::Delete => removed += 1,
            ChangeType::Modified => {
                added += 1;
                removed += 1;
            }
            ChangeType::Equal => {}
        }
    }
    LineStats { added, removed }
}

const MAX_PAIRING_BLOCK: usize = 128;
const MAX_PAIRING_OFFSET: usize = 16;
const MIN_PAIR_SIMILARITY: f64 = 0.40;

fn line_similarity(a: &str, b: &str) -> f64 {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    if a.len() > MAX_INLINE_DIFF_BYTES || b.len() > MAX_INLINE_DIFF_BYTES {
        return 0.0;
    }

    let a_len = a.chars().count();
    let b_len = b.chars().count();
    let min_chars = a_len.min(b_len);
    let max_chars = a_len.max(b_len);
    let prefix = a
        .chars()
        .zip(b.chars())
        .take_while(|(ca, cb)| ca == cb)
        .count();
    let suffix = a
        .chars()
        .rev()
        .zip(b.chars().rev())
        .take(min_chars - prefix)
        .take_while(|(ca, cb)| ca == cb)
        .count();
    let affix_ratio = (prefix + suffix) as f64 / max_chars as f64;

    let is_delim = |c: char| !c.is_alphanumeric() && c != '_';
    let a_tokens: Vec<&str> = a.split(is_delim).filter(|t| !t.is_empty()).collect();
    let b_tokens: Vec<&str> = b.split(is_delim).filter(|t| !t.is_empty()).collect();
    let token_dice = if a_tokens.is_empty() || b_tokens.is_empty() {
        0.0
    } else {
        let mut used = vec![false; b_tokens.len()];
        let mut shared = 0usize;
        for tok in &a_tokens {
            if let Some(pos) = b_tokens
                .iter()
                .enumerate()
                .position(|(idx, candidate)| !used[idx] && candidate == tok)
            {
                used[pos] = true;
                shared += 1;
            }
        }
        (2 * shared) as f64 / (a_tokens.len() + b_tokens.len()) as f64
    };

    affix_ratio.max(token_dice)
}

/// Finds an order-preserving pairing of similar lines across a replace block
/// within `MAX_PAIRING_OFFSET` lines of each other.
fn find_best_line_pairs(
    deletions: &[(usize, String)],
    insertions: &[(usize, String)],
) -> Vec<(usize, usize)> {
    let m = deletions.len();
    let n = insertions.len();
    if m == 0 || n == 0 || m > MAX_PAIRING_BLOCK || n > MAX_PAIRING_BLOCK {
        return Vec::new();
    }
    if m == 1 && n == 1 {
        return vec![(0, 0)];
    }

    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];

    for di in 0..m {
        let j_start = di.saturating_sub(MAX_PAIRING_OFFSET);
        let j_end = (di + MAX_PAIRING_OFFSET + 1).min(n);
        for ii in 0..n {
            let skip_d = dp[di * stride + (ii + 1)];
            let skip_i = dp[(di + 1) * stride + ii];
            let mut best = skip_d.max(skip_i);

            if (j_start..j_end).contains(&ii) {
                let score = line_similarity(&deletions[di].1, &insertions[ii].1);
                if score >= MIN_PAIR_SIMILARITY {
                    let bonus = ((score * 1000.0) as u32)
                        .saturating_sub(di.abs_diff(ii) as u32)
                        .max(1);
                    best = best.max(dp[di * stride + ii] + bonus);
                }
            }
            dp[(di + 1) * stride + (ii + 1)] = best;
        }
    }

    let mut pairs = Vec::new();
    let mut di = m;
    let mut ii = n;
    while di > 0 && ii > 0 {
        let skip_d = dp[(di - 1) * stride + ii];
        let skip_i = dp[di * stride + (ii - 1)];
        if dp[di * stride + ii] > skip_d.max(skip_i) {
            pairs.push((di - 1, ii - 1));
            di -= 1;
            ii -= 1;
        } else if skip_d >= skip_i {
            di -= 1;
        } else {
            ii -= 1;
        }
    }
    pairs.reverse();
    pairs
}

fn push_paired_row(
    lines: &mut Vec<DiffLine>,
    old_line: Option<(usize, String)>,
    new_line: Option<(usize, String)>,
) {
    let (change_type, old_segments, new_segments) = match (&old_line, &new_line) {
        (Some((_, old_text)), Some((_, new_text))) => {
            let (old_segs, new_segs) = compute_word_diff(old_text, new_text).unzip();
            (ChangeType::Modified, old_segs, new_segs)
        }
        (Some(_), None) => (ChangeType::Delete, None, None),
        (None, Some(_)) => (ChangeType::Insert, None, None),
        (None, None) => return,
    };

    lines.push(DiffLine {
        old_line,
        new_line,
        change_type,
        old_segments,
        new_segments,
        hidden_lines: 0,
        hidden_kind: HiddenLinesKind::Unchanged,
    });
}

fn push_positional_rows(
    lines: &mut Vec<DiffLine>,
    deletions: &[(usize, String)],
    insertions: &[(usize, String)],
) {
    for j in 0..deletions.len().max(insertions.len()) {
        push_paired_row(lines, deletions.get(j).cloned(), insertions.get(j).cloned());
    }
}

fn emit_replace_block(
    lines: &mut Vec<DiffLine>,
    deletions: &[(usize, String)],
    insertions: &[(usize, String)],
) {
    let pairs = find_best_line_pairs(deletions, insertions);
    let mut prev_d = 0usize;
    let mut prev_i = 0usize;

    for (d_idx, i_idx) in pairs {
        push_positional_rows(lines, &deletions[prev_d..d_idx], &insertions[prev_i..i_idx]);
        push_paired_row(
            lines,
            Some(deletions[d_idx].clone()),
            Some(insertions[i_idx].clone()),
        );
        prev_d = d_idx + 1;
        prev_i = i_idx + 1;
    }

    push_positional_rows(lines, &deletions[prev_d..], &insertions[prev_i..]);
}

/// Computes a side-by-side diff pairing consecutive deletions with following insertions.
pub fn compute_side_by_side(old: &str, new: &str, tab_width: usize) -> Vec<DiffLine> {
    let diff = TextDiff::configure()
        .indent_heuristic(true)
        .diff_lines(old, new);
    let mut lines = Vec::new();
    let mut old_num = 1usize;
    let mut new_num = 1usize;

    let changes: Vec<_> = diff.iter_all_changes().collect();
    let mut i = 0;

    while i < changes.len() {
        match changes[i].tag() {
            ChangeTag::Equal => {
                let text = expand_tabs(changes[i].value().trim_end(), tab_width);
                lines.push(DiffLine {
                    old_line: Some((old_num, text.clone())),
                    new_line: Some((new_num, text)),
                    change_type: ChangeType::Equal,
                    old_segments: None,
                    new_segments: None,
                    hidden_lines: 0,
                    hidden_kind: HiddenLinesKind::Unchanged,
                });
                old_num += 1;
                new_num += 1;
                i += 1;
            }
            ChangeTag::Delete => {
                let mut deletions = Vec::new();
                while i < changes.len() && changes[i].tag() == ChangeTag::Delete {
                    deletions.push((
                        old_num,
                        expand_tabs(changes[i].value().trim_end(), tab_width),
                    ));
                    old_num += 1;
                    i += 1;
                }

                let mut insertions = Vec::new();
                while i < changes.len() && changes[i].tag() == ChangeTag::Insert {
                    insertions.push((
                        new_num,
                        expand_tabs(changes[i].value().trim_end(), tab_width),
                    ));
                    new_num += 1;
                    i += 1;
                }

                emit_replace_block(&mut lines, &deletions, &insertions);
            }
            ChangeTag::Insert => {
                lines.push(DiffLine {
                    old_line: None,
                    new_line: Some((
                        new_num,
                        expand_tabs(changes[i].value().trim_end(), tab_width),
                    )),
                    change_type: ChangeType::Insert,
                    old_segments: None,
                    new_segments: None,
                    hidden_lines: 0,
                    hidden_kind: HiddenLinesKind::Unchanged,
                });
                new_num += 1;
                i += 1;
            }
        }
    }
    lines
}

pub const HUNK_CONTEXT_ROWS: usize = 3;

/// Hides unchanged rows further than `context` rows from any change unless `always_shown`
/// keeps them. A run of one hidden row is shown directly since a separator takes the same space.
pub fn hide_unchanged_rows(
    rows: Vec<DiffLine>,
    context: usize,
    always_shown: impl Fn(&DiffLine) -> bool,
) -> Vec<DiffLine> {
    if rows.is_empty() {
        return rows;
    }
    let mut shown: Vec<bool> = rows.iter().map(&always_shown).collect();
    for (index, row) in rows.iter().enumerate() {
        if !matches!(row.change_type, ChangeType::Equal) {
            let last = (index + context).min(rows.len() - 1);
            shown[index.saturating_sub(context)..=last].fill(true);
        }
    }

    let mut result = Vec::new();
    let mut hidden_run: Vec<DiffLine> = Vec::new();
    for (row, is_shown) in rows.into_iter().zip(shown) {
        if is_shown {
            push_hidden_run(&mut result, &mut hidden_run);
            result.push(row);
        } else {
            hidden_run.push(row);
        }
    }
    push_hidden_run(&mut result, &mut hidden_run);
    result
}

fn push_hidden_run(result: &mut Vec<DiffLine>, hidden_run: &mut Vec<DiffLine>) {
    if hidden_run.len() > 1 {
        result.push(DiffLine::separator(hidden_run.len()));
        hidden_run.clear();
    } else {
        result.append(hidden_run);
    }
}

fn mark_context_across_equal(rows: &[DiffLine], idx: usize, context: usize, shown: &mut [bool]) {
    shown[idx] = true;
    for step in 1..=context {
        let Some(prev) = idx.checked_sub(step) else {
            break;
        };
        if !matches!(rows[prev].change_type, ChangeType::Equal) {
            break;
        }
        shown[prev] = true;
    }
    for step in 1..=context {
        let next = idx + step;
        if next >= rows.len() || !matches!(rows[next].change_type, ChangeType::Equal) {
            break;
        }
        shown[next] = true;
    }
}

fn mark_selected_hunks(
    rows: &[DiffLine],
    context: usize,
    whole_file_single_hunk: bool,
    selected_spans: &[HunkLineSpan],
    shown: &mut [bool],
) -> bool {
    let len = rows.len();
    let mut matched_any = false;
    if whole_file_single_hunk {
        for (idx, row) in rows.iter().enumerate() {
            if row.matches_any_span(selected_spans) {
                matched_any = true;
                let last = (idx + context).min(len - 1);
                shown[idx.saturating_sub(context)..=last].fill(true);
            }
        }
        return matched_any;
    }

    let mut idx = 0;
    while idx < len {
        if matches!(rows[idx].change_type, ChangeType::Equal) {
            idx += 1;
            continue;
        }
        let start = idx;
        while idx < len && !matches!(rows[idx].change_type, ChangeType::Equal) {
            idx += 1;
        }
        let matches_filter = rows[start..idx]
            .iter()
            .any(|row| row.matches_any_span(selected_spans));
        let has_pinned = shown[start..idx].iter().any(|&keep| keep);
        if matches_filter {
            matched_any = true;
        }
        if matches_filter || has_pinned {
            shown[start..idx].fill(true);
            mark_context_across_equal(rows, start, context, shown);
            mark_context_across_equal(rows, idx - 1, context, shown);
        }
    }
    if matched_any {
        return true;
    }

    // No changed hunk overlapped `selected_spans` (e.g. a live `--watch` edit reverted the
    // hunk before re-indexing finished): keep the requested lines visible as context while
    // keeping unrelated hunks collapsed behind filtered separators.
    for (row_idx, row) in rows.iter().enumerate() {
        if row.matches_any_span(selected_spans) {
            matched_any = true;
            mark_context_across_equal(rows, row_idx, context, shown);
        }
    }
    matched_any
}

fn push_filtered_hidden_run(result: &mut Vec<DiffLine>, hidden_run: &mut Vec<DiffLine>) {
    if hidden_run.is_empty() {
        return;
    }
    let contains_changes = hidden_run
        .iter()
        .any(|row| !matches!(row.change_type, ChangeType::Equal));
    if contains_changes {
        result.push(DiffLine::filtered_separator(hidden_run.len()));
        hidden_run.clear();
    } else {
        push_hidden_run(result, hidden_run);
    }
}

/// Filters `rows` to keep only hunks overlapping `selected_spans` (plus surrounding `context`
/// rows and any `always_shown` rows), collapsing omitted lines into separators that report
/// whether any changes were hidden. Returns `(filtered_rows, canonical_hunk_indices)`.
///
/// Falls back to [`hide_unchanged_rows`] if `selected_spans` is empty or matches nothing.
pub fn hide_unselected_hunks(
    rows: Vec<DiffLine>,
    context: usize,
    whole_file_single_hunk: bool,
    selected_spans: &[HunkLineSpan],
    always_shown: impl Fn(&DiffLine) -> bool,
) -> (Vec<DiffLine>, Vec<usize>) {
    if rows.is_empty() || selected_spans.is_empty() {
        return (hide_unchanged_rows(rows, context, always_shown), Vec::new());
    }
    let mut shown: Vec<bool> = rows.iter().map(&always_shown).collect();
    if !mark_selected_hunks(
        &rows,
        context,
        whole_file_single_hunk,
        selected_spans,
        &mut shown,
    ) {
        return (hide_unchanged_rows(rows, context, always_shown), Vec::new());
    }

    let mut result = Vec::new();
    let mut canonical_hunks = Vec::new();
    let mut hidden_run: Vec<DiffLine> = Vec::new();
    let mut in_canonical_hunk = false;
    let mut next_canonical_hunk = 0usize;
    let mut in_displayed_hunk = false;

    for (row, is_shown) in rows.into_iter().zip(shown) {
        let is_change = !matches!(row.change_type, ChangeType::Equal);
        if is_change && !in_canonical_hunk {
            in_canonical_hunk = true;
            next_canonical_hunk += 1;
        } else if !is_change {
            in_canonical_hunk = false;
        }

        if is_shown {
            if !hidden_run.is_empty() {
                push_filtered_hidden_run(&mut result, &mut hidden_run);
                in_displayed_hunk = false;
            }
            if is_change && !in_displayed_hunk {
                canonical_hunks.push(next_canonical_hunk - 1);
                in_displayed_hunk = true;
            } else if !is_change {
                in_displayed_hunk = false;
            }
            result.push(row);
        } else {
            hidden_run.push(row);
        }
    }
    push_filtered_hidden_run(&mut result, &mut hidden_run);
    (result, canonical_hunks)
}

pub fn hunk_lines_on(
    rows: DiffRows<'_>,
    hunk_start: usize,
    side: DiffSide,
) -> Option<(usize, usize)> {
    let mut lines = rows
        .iter()
        .skip(hunk_start)
        .take_while(|row| !matches!(row.change_type(), ChangeType::Equal))
        .filter_map(|row| row.line_number(side));
    let start_line = lines.next()?;
    Some((start_line, lines.last().unwrap_or(start_line)))
}

/// Side and line range a hunk comment attaches to: the visible reading side
/// (`Old` in `OldOnly`, otherwise `New`), falling back to the opposite side when empty.
pub fn hunk_comment_lines(
    rows: DiffRows<'_>,
    hunk_start: usize,
    fullscreen: DiffFullscreen,
) -> Option<(DiffSide, usize, usize)> {
    let (shown_side, other_side) = match fullscreen {
        DiffFullscreen::OldOnly => (DiffSide::Old, DiffSide::New),
        _ => (DiffSide::New, DiffSide::Old),
    };
    [shown_side, other_side].into_iter().find_map(|side| {
        let (start_line, end_line) = hunk_lines_on(rows, hunk_start, side)?;
        Some((side, start_line, end_line))
    })
}

pub fn find_hunk_starts(lines: &[DiffLine]) -> Vec<usize> {
    let mut hunks = Vec::new();
    let mut in_hunk = false;

    for (i, line) in lines.iter().enumerate() {
        let is_change = !matches!(line.change_type, ChangeType::Equal);
        if is_change && !in_hunk {
            hunks.push(i);
            in_hunk = true;
        } else if !is_change {
            in_hunk = false;
        }
    }
    hunks
}

/// Projects canonical side-by-side rows into zero-copy unified row entries
/// (`-` lines then `+` lines per hunk), preserving word-diff emphasis and 1:1 hunk indexing.
pub fn project_unified_rows(rows: &[DiffLine]) -> (Vec<UnifiedRow>, Vec<usize>) {
    let mut unified = Vec::with_capacity(rows.len());
    let mut hunks = Vec::new();
    let mut i = 0;

    while i < rows.len() {
        if matches!(rows[i].change_type, ChangeType::Equal) {
            unified.push(UnifiedRow::Equal(i as u32));
            i += 1;
            continue;
        }

        let hunk_start = i;
        while i < rows.len() && !matches!(rows[i].change_type, ChangeType::Equal) {
            i += 1;
        }

        hunks.push(unified.len());
        for (offset, row) in rows[hunk_start..i].iter().enumerate() {
            if row.old_line.is_some() {
                unified.push(UnifiedRow::Delete((hunk_start + offset) as u32));
            }
        }
        for (offset, row) in rows[hunk_start..i].iter().enumerate() {
            if row.new_line.is_some() {
                unified.push(UnifiedRow::Insert((hunk_start + offset) as u32));
            }
        }
    }

    (unified, hunks)
}

const HUNK_FINGERPRINT_CONTEXT_LINES: usize = 2;

#[derive(
    Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct HunkFingerprint {
    pub change: String,
    pub context: String,
}

fn short_hex(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn feed_opt_line(hasher: &mut Sha256, line: Option<&(usize, String)>) {
    match line {
        Some((_, text)) => {
            hasher.update([1u8]);
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        None => hasher.update([0u8]),
    }
}

fn is_plain_equal(row: &DiffLine) -> bool {
    matches!(row.change_type, ChangeType::Equal) && row.hidden_lines == 0
}

fn feed_context_row(hasher: &mut Sha256, row: &DiffLine) {
    let text = row
        .new_line
        .as_ref()
        .or(row.old_line.as_ref())
        .map_or("", |(_, s)| s.as_str());
    hasher.update((text.len() as u64).to_le_bytes());
    hasher.update(text.as_bytes());
}

/// Content-based fingerprints for each hunk in `rows` (never hashing line numbers).
/// Uses at most 2 contiguous unchanged rows on each side, producing identical
/// fingerprints in both hunks-only (`HUNK_CONTEXT_ROWS = 3`) and full-file views.
pub fn compute_hunk_fingerprints(rows: &[DiffLine], hunks: &[usize]) -> Vec<HunkFingerprint> {
    hunks
        .iter()
        .map(|&start| {
            let mut end = start;
            while end < rows.len() && !matches!(rows[end].change_type, ChangeType::Equal) {
                end += 1;
            }

            let mut change_hasher = Sha256::new();
            for row in &rows[start..end] {
                let tag = match row.change_type {
                    ChangeType::Equal => 0u8,
                    ChangeType::Delete => 1u8,
                    ChangeType::Insert => 2u8,
                    ChangeType::Modified => 3u8,
                };
                change_hasher.update([tag]);
                feed_opt_line(&mut change_hasher, row.old_line.as_ref());
                feed_opt_line(&mut change_hasher, row.new_line.as_ref());
            }

            let mut before_start = start;
            while before_start > 0
                && start - before_start < HUNK_FINGERPRINT_CONTEXT_LINES
                && is_plain_equal(&rows[before_start - 1])
            {
                before_start -= 1;
            }

            let mut after_end = end;
            while after_end < rows.len()
                && after_end - end < HUNK_FINGERPRINT_CONTEXT_LINES
                && is_plain_equal(&rows[after_end])
            {
                after_end += 1;
            }

            let mut context_hasher = Sha256::new();
            context_hasher.update([0x01]);
            for row in &rows[before_start..start] {
                feed_context_row(&mut context_hasher, row);
            }
            context_hasher.update([0x02]);
            for row in &rows[end..after_end] {
                feed_context_row(&mut context_hasher, row);
            }

            HunkFingerprint {
                change: short_hex(change_hasher),
                context: short_hex(context_hasher),
            }
        })
        .collect()
}

/// Matches saved viewed hunk fingerprints against current hunks:
/// 1. Exact `(change, context)` matches (distinguishes duplicate hunks in one file).
/// 2. Unique `change`-only fallback (survives edits to adjacent unchanged lines).
pub fn match_viewed_hunks(
    current: &[HunkFingerprint],
    saved: &BTreeSet<HunkFingerprint>,
) -> HashSet<usize> {
    if current.is_empty() || saved.is_empty() {
        return HashSet::new();
    }

    let mut matched_indices = HashSet::new();
    let mut current_change_counts: HashMap<&str, usize> = HashMap::new();
    for (idx, fp) in current.iter().enumerate() {
        *current_change_counts.entry(fp.change.as_str()).or_insert(0) += 1;
        if saved.contains(fp) {
            matched_indices.insert(idx);
        }
    }

    let mut saved_change_counts: HashMap<&str, usize> = HashMap::new();
    for fp in saved {
        *saved_change_counts.entry(fp.change.as_str()).or_insert(0) += 1;
    }

    for (idx, fp) in current.iter().enumerate() {
        if !matched_indices.contains(&idx)
            && current_change_counts.get(fp.change.as_str()) == Some(&1)
            && saved_change_counts.get(fp.change.as_str()) == Some(&1)
        {
            matched_indices.insert(idx);
        }
    }

    matched_indices
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered_lines(count: usize, changed: &[usize]) -> String {
        (1..=count)
            .map(|line| {
                if changed.contains(&line) {
                    format!("changed {line}\n")
                } else {
                    format!("line {line}\n")
                }
            })
            .collect()
    }

    fn hunks_only_rows(
        line_count: usize,
        changed: &[usize],
        always_shown: &[usize],
    ) -> Vec<String> {
        let rows = compute_side_by_side(
            &numbered_lines(line_count, &[]),
            &numbered_lines(line_count, changed),
            4,
        );
        let kept = |row: &DiffLine| {
            row.new_line
                .as_ref()
                .is_some_and(|(n, _)| always_shown.contains(n))
        };
        hide_unchanged_rows(rows, HUNK_CONTEXT_ROWS, kept)
            .iter()
            .map(|row| match &row.new_line {
                Some((line, _)) => line.to_string(),
                None => format!("~{}", row.hidden_lines),
            })
            .collect()
    }

    #[test]
    fn test_a_change_is_shown_with_three_lines_around_it_and_the_rest_is_counted() {
        assert_eq!(
            hunks_only_rows(20, &[10], &[]),
            ["~6", "7", "8", "9", "10", "11", "12", "13", "~7"]
        );
        assert_eq!(hunks_only_rows(8, &[1], &[]), ["1", "2", "3", "4", "~4"]);
        assert_eq!(hunks_only_rows(8, &[8], &[]), ["~4", "5", "6", "7", "8"]);
    }

    #[test]
    fn test_changes_close_to_each_other_are_shown_without_a_separator() {
        let between = |second_change: usize| {
            let rows = hunks_only_rows(40, &[10, second_change], &[]);
            let from = rows.iter().position(|row| row == "13").unwrap();
            let to = rows
                .iter()
                .position(|row| row == &(second_change - 3).to_string())
                .unwrap();
            rows[from + 1..to].to_vec()
        };

        assert!(between(17).is_empty());
        assert_eq!(between(18), ["14"]);
        assert_eq!(between(19), ["~2"]);
    }

    #[test]
    fn test_a_kept_line_far_from_any_change_stays_between_two_separators() {
        assert_eq!(
            hunks_only_rows(30, &[5], &[20]),
            ["1", "2", "3", "4", "5", "6", "7", "8", "~11", "20", "~10"]
        );
    }

    #[test]
    fn test_hunks_start_at_the_same_changes_in_both_views() {
        let old = numbered_lines(60, &[]);
        let new = numbered_lines(60, &[10, 11, 30, 55]);
        let full_file = compute_side_by_side(&old, &new, 4);
        let hunks_in_full_file = find_hunk_starts(&full_file).len();

        let hunks_only = hide_unchanged_rows(full_file, HUNK_CONTEXT_ROWS, |_| false);

        assert_eq!(find_hunk_starts(&hunks_only).len(), hunks_in_full_file);
        assert_eq!(hunks_in_full_file, 3);
    }

    #[test]
    fn test_bounded_similarity_pairing_aligns_edited_lines_past_inserted_or_deleted_lines() {
        let old = "let tax = subtotal * 0.2;\nlet total = subtotal + tax;\n";
        let new = "let discount = coupon.amount();\nlet net = subtotal - discount;\nlet tax = net * 0.2;\nlet total = net + tax;\n";
        let rows = compute_side_by_side(old, new, 4);

        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].change_type, ChangeType::Insert);
        assert_eq!(rows[1].change_type, ChangeType::Insert);
        assert_eq!(rows[2].change_type, ChangeType::Modified);
        assert_eq!(
            rows[2].old_line.as_ref().map(|(_, s)| s.as_str()),
            Some("let tax = subtotal * 0.2;")
        );
        assert_eq!(
            rows[2].new_line.as_ref().map(|(_, s)| s.as_str()),
            Some("let tax = net * 0.2;")
        );
        assert!(rows[2].old_segments.is_some());
        assert_eq!(rows[3].change_type, ChangeType::Modified);
        assert!(rows[3].old_segments.is_some());
        assert_eq!(
            compute_line_stats(&rows),
            LineStats {
                added: 4,
                removed: 2,
            }
        );

        let middle_old = "compute(alpha, 1);\nfinish(beta, 1);\n";
        let middle_new = "compute(alpha, 2);\nlog_step();\nfinish(beta, 2);\n";
        let middle_rows = compute_side_by_side(middle_old, middle_new, 4);
        assert_eq!(middle_rows.len(), 3);
        assert_eq!(middle_rows[0].change_type, ChangeType::Modified);
        assert_eq!(middle_rows[1].change_type, ChangeType::Insert);
        assert_eq!(middle_rows[2].change_type, ChangeType::Modified);
        assert_eq!(
            compute_line_stats(&middle_rows),
            LineStats {
                added: 3,
                removed: 2,
            }
        );
    }

    #[test]
    fn test_hunk_fingerprints_survive_line_shifts_adjacent_edits_and_distinguish_duplicates() {
        let fps_of = |old: &str, new: &str, hunks_only: bool| {
            let mut rows = compute_side_by_side(old, new, 4);
            if hunks_only {
                rows = hide_unchanged_rows(rows, HUNK_CONTEXT_ROWS, |_| false);
            }
            let hunks = find_hunk_starts(&rows);
            compute_hunk_fingerprints(&rows, &hunks)
        };

        let old_base = "fn top() {\n    a = 1;\n}\n\n\n\n\n\n\nfn bottom() {\n    b = 1;\n}\n";
        let new_v1 = "fn top() {\n    a = 2;\n}\n\n\n\n\n\n\nfn bottom() {\n    b = 2;\n}\n";
        let full_fps = fps_of(old_base, new_v1, false);
        let hunks_only_fps = fps_of(old_base, new_v1, true);
        assert_eq!(full_fps.len(), 2);
        assert_eq!(full_fps, hunks_only_fps);

        // Save bottom hunk (index 1) as viewed.
        let saved = BTreeSet::from([full_fps[1].clone()]);

        // Edit top hunk to add 5 lines (shifting bottom hunk's line numbers and adding an extra hunk above).
        let new_v2 = "fn top() {\n    a = 3;\n    extra1();\n    extra2();\n    extra3();\n    extra4();\n    extra5();\n}\n\n\n\n\n\n\nfn bottom() {\n    b = 2;\n}\n";
        let shifted_fps = fps_of(old_base, new_v2, true);
        assert_eq!(match_viewed_hunks(&shifted_fps, &saved), HashSet::from([1]));

        // Editing an adjacent context line near a unique hunk still matches via `change`-only fallback.
        let adj_fps = fps_of(
            "fn bottom_renamed() {\n    b = 1;\n}\n",
            "fn bottom_renamed() {\n    b = 2;\n}\n",
            false,
        );
        assert_eq!(match_viewed_hunks(&adj_fps, &saved), HashSet::from([0]));

        // Editing the actual hunk text invalidates it.
        let new_v3 = "fn top() {\n    a = 2;\n}\n\n\n\n\n\n\nfn bottom() {\n    b = 99;\n}\n";
        assert!(match_viewed_hunks(&fps_of(old_base, new_v3, true), &saved).is_empty());

        // Duplicate identical hunks in different functions: marking only the first must not match the second.
        let dup_old = "fn alpha() {\n    x = 1;\n}\n\n\n\n\n\n\nfn beta() {\n    x = 1;\n}\n";
        let dup_new = "fn alpha() {\n    x = 2;\n}\n\n\n\n\n\n\nfn beta() {\n    x = 2;\n}\n";
        let dup_fps = fps_of(dup_old, dup_new, true);
        assert_eq!(dup_fps.len(), 2);
        assert_eq!(dup_fps[0].change, dup_fps[1].change);
        assert_ne!(dup_fps[0].context, dup_fps[1].context);
        let only_first = BTreeSet::from([dup_fps[0].clone()]);
        assert_eq!(
            match_viewed_hunks(&dup_fps, &only_first),
            HashSet::from([0])
        );
    }

    #[test]
    fn test_indent_heuristic_aligns_inserted_blocks_to_logical_boundaries() {
        let old = "#[test]\nfn a() {}\n\n#[test]\nfn c() {}\n";
        let new = "#[test]\nfn a() {}\n\n#[test]\nfn b() {}\n\n#[test]\nfn c() {}\n";
        let rows = compute_side_by_side(old, new, 4);
        let inserted: Vec<&str> = rows
            .iter()
            .filter(|row| row.change_type == ChangeType::Insert)
            .filter_map(|row| row.new_line.as_ref().map(|(_, s)| s.as_str()))
            .collect();
        assert_eq!(inserted, vec!["#[test]", "fn b() {}", ""]);
        assert_eq!(
            compute_line_stats(&rows),
            LineStats {
                added: count_added_removed(old, new).0,
                removed: count_added_removed(old, new).1,
            }
        );
    }

    #[test]
    fn test_project_unified_rows_groups_hunks_and_preserves_word_segments() {
        let old = "keep 1\nlet a = 1;\nlet b = 2;\nkeep 2\nremoved only\nkeep 3\n";
        let new = "keep 1\nlet a = 10;\nlet b = 20;\nlet c = 30;\nkeep 2\nkeep 3\n";
        let split = compute_side_by_side(old, new, 4);
        let split_hunks = find_hunk_starts(&split);
        let (entries, unified_hunks) = project_unified_rows(&split);
        let unified = DiffRows::Unified {
            split: &split,
            entries: &entries,
        };

        assert_eq!(unified_hunks.len(), split_hunks.len());
        assert_eq!(unified_hunks, vec![1, 7]);

        let kinds: Vec<(ChangeType, Option<usize>, Option<usize>)> = unified
            .iter()
            .map(|r| {
                (
                    r.change_type(),
                    r.line_number(DiffSide::Old),
                    r.line_number(DiffSide::New),
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                (ChangeType::Equal, Some(1), Some(1)),
                (ChangeType::Delete, Some(2), None),
                (ChangeType::Delete, Some(3), None),
                (ChangeType::Insert, None, Some(2)),
                (ChangeType::Insert, None, Some(3)),
                (ChangeType::Insert, None, Some(4)),
                (ChangeType::Equal, Some(4), Some(5)),
                (ChangeType::Delete, Some(5), None),
                (ChangeType::Equal, Some(6), Some(6)),
            ]
        );

        assert!(unified.get(1).unwrap().old_segments().is_some());
        assert!(unified.get(3).unwrap().new_segments().is_some());
        assert!(unified.get(5).unwrap().new_segments().is_none());

        assert_eq!(
            hunk_lines_on(unified, unified_hunks[0], DiffSide::Old),
            hunk_lines_on(DiffRows::Split(&split), split_hunks[0], DiffSide::Old)
        );
        assert_eq!(
            hunk_lines_on(unified, unified_hunks[0], DiffSide::New),
            hunk_lines_on(DiffRows::Split(&split), split_hunks[0], DiffSide::New)
        );
    }

    #[test]
    fn test_long_line_guard_skips_inline_word_diff_without_truncating() {
        let prefix = "a ".repeat(MAX_INLINE_DIFF_BYTES / 2 - 2);
        let at_limit_old = format!("{prefix}old!");
        let at_limit_new = format!("{prefix}new!");
        assert_eq!(at_limit_old.len(), MAX_INLINE_DIFF_BYTES);
        let at_limit_rows = compute_side_by_side(
            &format!("{at_limit_old}\n"),
            &format!("{at_limit_new}\n"),
            4,
        );
        assert_eq!(at_limit_rows.len(), 1);
        assert_eq!(at_limit_rows[0].change_type, ChangeType::Modified);
        assert!(at_limit_rows[0].old_segments.is_some());
        assert!(at_limit_rows[0].new_segments.is_some());

        let over_limit_old = format!("{at_limit_old}x");
        let over_limit_new = format!("{at_limit_new}x");
        assert_eq!(over_limit_old.len(), MAX_INLINE_DIFF_BYTES + 1);
        let over_limit_rows = compute_side_by_side(
            &format!("{over_limit_old}\n"),
            &format!("{over_limit_new}\n"),
            4,
        );
        assert_eq!(over_limit_rows.len(), 1);
        assert_eq!(over_limit_rows[0].change_type, ChangeType::Modified);
        assert_eq!(
            over_limit_rows[0]
                .old_line
                .as_ref()
                .map(|(_, s)| s.as_str()),
            Some(over_limit_old.as_str())
        );
        assert_eq!(
            over_limit_rows[0]
                .new_line
                .as_ref()
                .map(|(_, s)| s.as_str()),
            Some(over_limit_new.as_str())
        );
        assert!(over_limit_rows[0].old_segments.is_none());
        assert!(over_limit_rows[0].new_segments.is_none());

        let block_old = format!("{over_limit_old}\nlet count = 1;\n");
        let block_new = format!("let inserted = 1;\n{over_limit_new}\nlet count = 2;\n");
        let block_rows = compute_side_by_side(&block_old, &block_new, 4);
        assert_eq!(block_rows.len(), 3);
        assert_eq!(block_rows[0].change_type, ChangeType::Modified);
        assert!(block_rows[0].old_segments.is_none());
        assert_eq!(block_rows[1].change_type, ChangeType::Insert);
        assert_eq!(block_rows[2].change_type, ChangeType::Modified);
        assert!(block_rows[2].old_segments.is_some());
    }

    #[test]
    fn test_hide_unselected_hunks_filters_modified_and_whole_files_honestly() {
        let old = numbered_lines(40, &[]);
        let new = numbered_lines(40, &[5, 20, 35]);
        let full = compute_side_by_side(&old, &new, 4);

        // Selecting only hunk 1 (line 20) hides hunks 0 and 2 behind Filtered separators.
        let (filtered, canonical) = hide_unselected_hunks(
            full,
            HUNK_CONTEXT_ROWS,
            false,
            &[(DiffSide::New, 19..=21)],
            |_| false,
        );
        assert_eq!(canonical, vec![1]);
        assert_eq!(find_hunk_starts(&filtered).len(), 1);
        let filtered_seps: Vec<_> = filtered
            .iter()
            .filter(|r| r.hidden_lines > 0)
            .map(|r| (r.hidden_lines, r.hidden_kind))
            .collect();
        assert_eq!(
            filtered_seps,
            vec![
                (16, HiddenLinesKind::Filtered),
                (17, HiddenLinesKind::Filtered),
            ]
        );

        // A pinned thread on line 5 keeps hunk 0 whole alongside selected hunk 1.
        let full_with_pin = compute_side_by_side(&old, &new, 4);
        let (pinned, canonical_pinned) = hide_unselected_hunks(
            full_with_pin,
            HUNK_CONTEXT_ROWS,
            false,
            &[(DiffSide::New, 20..=20)],
            |row| row.line_number(DiffSide::New) == Some(5),
        );
        assert_eq!(canonical_pinned, vec![0, 1]);
        assert_eq!(find_hunk_starts(&pinned).len(), 2);
        // The gap between hunk 0 (lines 2..=8) and hunk 1 (lines 17..=23) is pure unchanged lines;
        // the trailing gap (lines 24..=40) hides hunk 2 so it must be Filtered.
        let pin_seps: Vec<_> = pinned
            .iter()
            .filter(|r| r.hidden_lines > 0)
            .map(|r| (r.hidden_lines, r.hidden_kind))
            .collect();
        assert_eq!(
            pin_seps,
            vec![
                (8, HiddenLinesKind::Unchanged),
                (17, HiddenLinesKind::Filtered),
            ]
        );

        // Whole-file newly added file: filter around lines 15..=17 with context=3 -> lines 12..=20.
        let added_new = numbered_lines(30, &[]);
        let added_rows = compute_side_by_side("", &added_new, 4);
        let (added_filtered, added_canonical) = hide_unselected_hunks(
            added_rows,
            HUNK_CONTEXT_ROWS,
            true,
            &[(DiffSide::New, 15..=17)],
            |_| false,
        );
        assert_eq!(added_canonical, vec![0]);
        assert_eq!(added_filtered[0].hidden_lines, 11);
        assert_eq!(added_filtered[0].hidden_kind, HiddenLinesKind::Filtered);
        assert_eq!(added_filtered[1].line_number(DiffSide::New), Some(12));
        assert_eq!(
            added_filtered
                .last()
                .map(|r| (r.hidden_lines, r.hidden_kind)),
            Some((10, HiddenLinesKind::Filtered))
        );
    }

    #[test]
    fn test_hide_unselected_hunks_preserves_unchanged_span_context_and_isolates_single_line_edits()
    {
        let old = numbered_lines(40, &[]);
        let new = numbered_lines(40, &[5, 20, 35]);

        // Span on unchanged lines (no overlapping hunk): shows those lines as context and
        // still hides unrelated hunks behind Filtered separators without slicing into them.
        let unchanged_span_rows = compute_side_by_side(&old, &new, 4);
        let (ctx_only, ctx_canonical) = hide_unselected_hunks(
            unchanged_span_rows,
            HUNK_CONTEXT_ROWS,
            false,
            &[(DiffSide::New, 12..=14)],
            |_| false,
        );
        assert!(ctx_canonical.is_empty());
        assert!(find_hunk_starts(&ctx_only).is_empty());
        assert!(ctx_only
            .iter()
            .any(|r| r.line_number(DiffSide::New) == Some(13)));
        let ctx_seps: Vec<_> = ctx_only
            .iter()
            .filter(|r| r.hidden_lines > 0)
            .map(|r| r.hidden_kind)
            .collect();
        assert_eq!(
            ctx_seps,
            vec![HiddenLinesKind::Filtered, HiddenLinesKind::Filtered]
        );

        // Out-of-bounds span that matches zero rows falls back to showing all hunks.
        let stale_rows = compute_side_by_side(&old, &new, 4);
        let (fallback, fallback_canonical) = hide_unselected_hunks(
            stale_rows,
            HUNK_CONTEXT_ROWS,
            false,
            &[(DiffSide::New, 999..=1000)],
            |_| false,
        );
        assert!(fallback_canonical.is_empty());
        assert_eq!(find_hunk_starts(&fallback).len(), 3);

        // A 1-line filtered-out change must still collapse behind a 1-line Filtered separator,
        // never leaking into the active slice.
        let one_line_old = "a\nb\nc\nd\ne\n";
        let one_line_new = "A\nb\nc\nd\nE\n";
        let one_line_rows = compute_side_by_side(one_line_old, one_line_new, 4);
        let (one_filtered, one_canonical) =
            hide_unselected_hunks(one_line_rows, 3, false, &[(DiffSide::New, 5..=5)], |_| {
                false
            });
        assert_eq!(one_canonical, vec![1]);
        assert_eq!(one_filtered[0].hidden_lines, 1);
        assert_eq!(one_filtered[0].hidden_kind, HiddenLinesKind::Filtered);

        // Closely spaced hunks (1 unchanged line between edits, smaller than context = 3):
        // context must stop at changed rows without slicing preceding or cascading following hunks.
        let close_old = numbered_lines(9, &[]);
        let close_new = numbered_lines(9, &[2, 4, 6]);
        let (mid_filtered, mid_canonical) = hide_unselected_hunks(
            compute_side_by_side(&close_old, &close_new, 4),
            HUNK_CONTEXT_ROWS,
            false,
            &[(DiffSide::New, 4..=4)],
            |_| false,
        );
        assert_eq!(mid_canonical, vec![1]);
        assert_eq!(find_hunk_starts(&mid_filtered).len(), 1);
        assert!(mid_filtered
            .iter()
            .all(|r| r.line_number(DiffSide::New) != Some(2)
                && r.line_number(DiffSide::New) != Some(6)));

        let (first_filtered, first_canonical) = hide_unselected_hunks(
            compute_side_by_side(&close_old, &close_new, 4),
            HUNK_CONTEXT_ROWS,
            false,
            &[(DiffSide::New, 2..=2)],
            |_| false,
        );
        assert_eq!(first_canonical, vec![0]);
        assert_eq!(find_hunk_starts(&first_filtered).len(), 1);
        assert!(first_filtered
            .iter()
            .all(|r| r.line_number(DiffSide::New) != Some(4)
                && r.line_number(DiffSide::New) != Some(6)));
    }
}
