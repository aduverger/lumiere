use ratatui::layout::Rect;

use crate::diff::{DiffLine, DiffSide};
use crate::ui::keybindings::Action;

/// Screen rect of a rendered inline thread overlay (clicking opens the thread modal).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadHitRect {
    pub thread_id: String,
    pub area: Rect,
}

/// Screen rect of a clickable footer segment (clicking triggers its paired action).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FooterHit {
    pub area: Rect,
    pub action: Action,
}

/// Column mapping for one rendered visual row of a possibly wrapped diff line on one side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualColumnSpan {
    /// Starting 0-based character column in the expanded line (`usize::MAX` for blank padding rows).
    pub col_start: usize,
    /// Leading visual indent spaces added on wrapped continuation rows (`0` on the first row).
    pub continuation_indent: u16,
    /// Rendered source character count on this visual row (`u16::MAX` when unwrapped).
    pub char_len: u16,
}

impl Default for VisualColumnSpan {
    fn default() -> Self {
        Self {
            col_start: 0,
            continuation_indent: 0,
            char_len: u16::MAX,
        }
    }
}

impl VisualColumnSpan {
    pub const PADDING: Self = Self {
        col_start: usize::MAX,
        continuation_indent: 0,
        char_len: 0,
    };
}

/// Mapping from one rendered visual row inside the diff pane back to the diff model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisualRow {
    /// Sticky context header, folded separator, file-level overlay, or inline annotation/editor overlay.
    NonDiff {
        /// Nearest preceding rendered diff row (used to clamp mouse drags across overlays).
        preceding_diff_row: Option<usize>,
    },
    /// Rendered visual row belonging to `side_by_side[line_idx]`.
    Diff {
        line_idx: usize,
        old: VisualColumnSpan,
        new: VisualColumnSpan,
    },
    /// Rendered visual row belonging to `unified[line_idx]`.
    UnifiedDiff {
        line_idx: usize,
        side: DiffSide,
        col_span: VisualColumnSpan,
    },
}

impl VisualRow {
    fn diff_hit(self, side: DiffSide) -> Option<DiffRowHit> {
        match self {
            Self::Diff { line_idx, old, new } => Some(DiffRowHit {
                line_idx,
                col_span: match side {
                    DiffSide::Old => old,
                    DiffSide::New => new,
                },
            }),
            Self::NonDiff { .. } | Self::UnifiedDiff { .. } => None,
        }
    }

    fn unified_hit(self) -> Option<(DiffSide, DiffRowHit)> {
        match self {
            Self::UnifiedDiff {
                line_idx,
                side,
                col_span,
            } => Some((side, DiffRowHit { line_idx, col_span })),
            Self::NonDiff { .. } | Self::Diff { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffRowHit {
    pub line_idx: usize,
    pub col_span: VisualColumnSpan,
}

/// Per-frame hit-testing map emitted by `render_diff` and owned by `App`.
#[derive(Clone, Debug, Default)]
pub struct FrameHitMap {
    pub diff_content_top_y: u16,
    pub visual_rows: Vec<VisualRow>,
    pub annotation_rects: Vec<ThreadHitRect>,
    pub editor_rect: Option<Rect>,
    pub footer_hits: Vec<FooterHit>,
}

impl FrameHitMap {
    pub fn thread_at(&self, column: u16, row: u16) -> Option<&str> {
        self.annotation_rects
            .iter()
            .find(|hit| rect_contains(hit.area, column, row))
            .map(|hit| hit.thread_id.as_str())
    }

    pub fn footer_action_at(&self, column: u16, row: u16) -> Option<Action> {
        self.footer_hits
            .iter()
            .find(|hit| rect_contains(hit.area, column, row))
            .map(|hit| hit.action)
    }

    pub fn is_in_editor(&self, column: u16, row: u16) -> bool {
        self.editor_rect
            .is_some_and(|rect| rect_contains(rect, column, row))
    }

    pub fn diff_row_at(&self, screen_row: u16, side: DiffSide) -> Option<DiffRowHit> {
        let visual_idx = screen_row.checked_sub(self.diff_content_top_y)? as usize;
        self.visual_rows.get(visual_idx)?.diff_hit(side)
    }

    pub fn diff_row_clamped(&self, screen_row: u16, side: DiffSide) -> Option<DiffRowHit> {
        if self.visual_rows.is_empty() {
            return None;
        }
        let visual_idx = screen_row.saturating_sub(self.diff_content_top_y) as usize;
        if let Some(&row) = self.visual_rows.get(visual_idx) {
            return match row {
                VisualRow::Diff { .. } => row.diff_hit(side),
                VisualRow::NonDiff {
                    preceding_diff_row: Some(line_idx),
                } => Some(DiffRowHit {
                    line_idx,
                    col_span: VisualColumnSpan::PADDING,
                }),
                VisualRow::NonDiff {
                    preceding_diff_row: None,
                }
                | VisualRow::UnifiedDiff { .. } => {
                    self.visual_rows.iter().find_map(|r| r.diff_hit(side))
                }
            };
        }
        self.visual_rows.iter().rev().find_map(|r| r.diff_hit(side))
    }

    pub fn unified_row_at(&self, screen_row: u16) -> Option<(DiffSide, DiffRowHit)> {
        let visual_idx = screen_row.checked_sub(self.diff_content_top_y)? as usize;
        self.visual_rows.get(visual_idx)?.unified_hit()
    }

    pub fn unified_row_clamped(&self, screen_row: u16) -> Option<DiffRowHit> {
        if self.visual_rows.is_empty() {
            return None;
        }
        let visual_idx = screen_row.saturating_sub(self.diff_content_top_y) as usize;
        if let Some(&row) = self.visual_rows.get(visual_idx) {
            return match row {
                VisualRow::UnifiedDiff { .. } => row.unified_hit().map(|(_, hit)| hit),
                VisualRow::NonDiff {
                    preceding_diff_row: Some(line_idx),
                } => Some(DiffRowHit {
                    line_idx,
                    col_span: VisualColumnSpan::PADDING,
                }),
                VisualRow::NonDiff {
                    preceding_diff_row: None,
                }
                | VisualRow::Diff { .. } => self
                    .visual_rows
                    .iter()
                    .find_map(|r| r.unified_hit().map(|(_, hit)| hit)),
            };
        }
        self.visual_rows
            .iter()
            .rev()
            .find_map(|r| r.unified_hit().map(|(_, hit)| hit))
    }
}

pub fn rect_contains(rect: Rect, column: u16, row: u16) -> bool {
    column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct CursorPosition {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SelectionMode {
    #[default]
    None,
    Character,
    Line,
}

#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Selection {
    pub side: Option<DiffSide>,
    pub anchor: CursorPosition,
    pub head: CursorPosition,
    pub mode: SelectionMode,
}

impl Selection {
    pub fn normalized_range(&self) -> (CursorPosition, CursorPosition) {
        if self.anchor.line < self.head.line
            || (self.anchor.line == self.head.line && self.anchor.column <= self.head.column)
        {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    pub fn is_active(&self) -> bool {
        self.mode != SelectionMode::None && self.side.is_some()
    }

    pub fn has_visible_selection(&self) -> bool {
        self.is_active() && (self.mode == SelectionMode::Line || self.anchor != self.head)
    }
}

/// Slices `text` by 0-based Unicode scalar column offsets (matching how diff selection
/// columns are counted in characters), returning an empty slice when out of bounds.
fn slice_by_char_columns(text: &str, start_col: usize, end_col: usize) -> &str {
    if start_col >= end_col {
        return "";
    }
    let start_byte = text
        .char_indices()
        .nth(start_col)
        .map_or(text.len(), |(idx, _)| idx);
    let end_byte = if end_col == usize::MAX {
        text.len()
    } else {
        text.char_indices()
            .nth(end_col)
            .map_or(text.len(), |(idx, _)| idx)
    };
    &text[start_byte..end_byte.max(start_byte)]
}

pub fn extract_selected_text(selection: &Selection, side_by_side: &[DiffLine]) -> Option<String> {
    if !selection.is_active() {
        return None;
    }

    let (start, end) = selection.normalized_range();
    let mut result = String::new();

    for (line_idx, diff_line) in side_by_side
        .iter()
        .enumerate()
        .take(end.line + 1)
        .skip(start.line)
    {
        let line_content = match selection.side {
            Some(DiffSide::Old) => diff_line.old_line.as_ref().map(|(_, text)| text.as_str()),
            Some(DiffSide::New) => diff_line.new_line.as_ref().map(|(_, text)| text.as_str()),
            None => None,
        };

        let Some(text) = line_content else {
            continue;
        };

        match selection.mode {
            SelectionMode::Line => {
                if !result.is_empty() {
                    result.push('\n');
                }
                result.push_str(text);
            }
            SelectionMode::Character => {
                if !result.is_empty() {
                    result.push('\n');
                }
                let slice = if start.line == end.line {
                    slice_by_char_columns(text, start.column, end.column)
                } else if line_idx == start.line {
                    slice_by_char_columns(text, start.column, usize::MAX)
                } else if line_idx == end.line {
                    slice_by_char_columns(text, 0, end.column)
                } else {
                    text
                };
                result.push_str(slice);
            }
            SelectionMode::None => {}
        }
    }

    (!result.is_empty()).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::compute_side_by_side;

    #[test]
    fn test_extract_selected_text_handles_multibyte_utf8_char_columns() {
        let rows = compute_side_by_side("", "café → 世界\nsecond résumé line\n", 4);

        let single_line = Selection {
            side: Some(DiffSide::New),
            anchor: CursorPosition { line: 0, column: 3 },
            head: CursorPosition { line: 0, column: 9 },
            mode: SelectionMode::Character,
        };
        assert_eq!(
            extract_selected_text(&single_line, &rows).as_deref(),
            Some("é → 世界")
        );

        let reversed_multiline = Selection {
            side: Some(DiffSide::New),
            anchor: CursorPosition {
                line: 1,
                column: 13,
            },
            head: CursorPosition { line: 0, column: 5 },
            mode: SelectionMode::Character,
        };
        assert_eq!(
            extract_selected_text(&reversed_multiline, &rows).as_deref(),
            Some("→ 世界\nsecond résumé")
        );

        let line_mode = Selection {
            side: Some(DiffSide::New),
            anchor: CursorPosition { line: 0, column: 0 },
            head: CursorPosition { line: 1, column: 0 },
            mode: SelectionMode::Line,
        };
        assert_eq!(
            extract_selected_text(&line_mode, &rows).as_deref(),
            Some("café → 世界\nsecond résumé line")
        );
    }

    #[test]
    fn test_has_visible_selection_ignores_zero_width_character_clicks() {
        let pos = CursorPosition { line: 2, column: 4 };
        let empty_click = Selection {
            side: Some(DiffSide::New),
            anchor: pos,
            head: pos,
            mode: SelectionMode::Character,
        };
        assert!(!empty_click.has_visible_selection());

        let dragged = Selection {
            head: CursorPosition { line: 2, column: 8 },
            ..empty_click.clone()
        };
        assert!(dragged.has_visible_selection());

        let gutter_click = Selection {
            mode: SelectionMode::Line,
            ..empty_click
        };
        assert!(gutter_click.has_visible_selection());
        assert!(!Selection::default().has_visible_selection());
    }
}
