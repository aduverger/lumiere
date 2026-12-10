use std::cell::RefCell;
use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{Block, BorderType, Borders, List, ListItem, Paragraph},
};

use crate::diff::highlight::{too_large_to_parse, FileHighlighter};
use crate::diff::{
    compute_side_by_side, ChangeType, DiffLine, DiffSide, DiffViewSettings, FileDiff,
};
use crate::search::global::{GlobalSearchEntry, GlobalSearchIndex, ScoredResult};
use crate::ui::text::{erase_word_backward, expand_tabs_in_spans};
use crate::ui::theme::{self, Theme, ThemeMode};
use crate::ui::views::modal::ModalResult;

pub struct GlobalSearchModalState {
    index: GlobalSearchIndex,
    pub query: String,
    pub results: Vec<ScoredResult>,
    pub selected: usize,
    pub list_scroll: usize,
    pub list_scroll_x: usize,
    pub preview_scroll_y: i32,
    pub preview_scroll_x: usize,
    tab_width: usize,
    sbs_cache: RefCell<HashMap<usize, Vec<DiffLine>>>,
    highlighter_cache: RefCell<HashMap<(usize, DiffSide), FileHighlighter>>,
}

impl GlobalSearchModalState {
    pub fn new(file_diffs: &[FileDiff], settings: &DiffViewSettings) -> Self {
        Self {
            index: GlobalSearchIndex::build(file_diffs, settings.tab_width),
            query: String::new(),
            results: Vec::new(),
            selected: 0,
            list_scroll: 0,
            list_scroll_x: 0,
            preview_scroll_y: 0,
            preview_scroll_x: 0,
            tab_width: settings.tab_width,
            sbs_cache: RefCell::new(HashMap::new()),
            highlighter_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn rebuild(&mut self, file_diffs: &[FileDiff], tab_width: usize) {
        self.index = GlobalSearchIndex::build(file_diffs, tab_width);
        self.tab_width = tab_width;
        self.sbs_cache.borrow_mut().clear();
        self.highlighter_cache.borrow_mut().clear();
        self.refilter();
    }

    fn reset_preview_scroll(&mut self) {
        self.preview_scroll_y = 0;
        self.preview_scroll_x = 0;
    }

    fn scroll_preview_y(&mut self, delta: i32) {
        self.preview_scroll_y = self.preview_scroll_y.saturating_add(delta);
    }

    fn scroll_preview_x(&mut self, delta: i32) {
        self.preview_scroll_x =
            (self.preview_scroll_x as i32).saturating_add(delta).max(0) as usize;
    }

    fn scroll_list_y(&mut self, delta: i32, visible: usize) {
        let max = self.results.len().saturating_sub(visible.max(1));
        self.list_scroll = (self.list_scroll as i32 + delta).clamp(0, max as i32) as usize;
    }

    fn scroll_list_x(&mut self, delta: i32) {
        self.list_scroll_x = (self.list_scroll_x as i32 + delta).max(0) as usize;
    }

    fn ensure_selection_visible(&mut self, visible: usize) {
        let visible = visible.max(1);
        if self.selected < self.list_scroll {
            self.list_scroll = self.selected;
        } else if self.selected >= self.list_scroll + visible {
            self.list_scroll = self.selected + 1 - visible;
        }
    }

    fn with_sbs<R>(
        &self,
        file_index: usize,
        file_diffs: &[FileDiff],
        f: impl FnOnce(&[DiffLine]) -> R,
    ) -> R {
        if !self.sbs_cache.borrow().contains_key(&file_index) {
            if let Some(file) = file_diffs.get(file_index) {
                let sbs =
                    compute_side_by_side(&file.old_content, &file.new_content, self.tab_width);
                self.sbs_cache.borrow_mut().insert(file_index, sbs);
            }
        }
        let cache = self.sbs_cache.borrow();
        f(cache.get(&file_index).map_or(&[], Vec::as_slice))
    }

    fn highlighted_spans(
        &self,
        file_index: usize,
        side: DiffSide,
        line_no: usize,
        file_diffs: &[FileDiff],
        row_bg: Color,
        t: &Theme,
    ) -> Vec<Span<'static>> {
        let key = (file_index, side);
        if !self.highlighter_cache.borrow().contains_key(&key) {
            let Some(file) = file_diffs.get(file_index) else {
                return Vec::new();
            };
            let content = match side {
                DiffSide::Old => &file.old_content,
                DiffSide::New => &file.new_content,
            };
            let highlighter = if too_large_to_parse(&file.old_content, &file.new_content) {
                FileHighlighter::default()
            } else {
                FileHighlighter::new(content, &file.filename)
            };
            self.highlighter_cache.borrow_mut().insert(key, highlighter);
        }
        let cache = self.highlighter_cache.borrow();
        cache.get(&key).map_or_else(Vec::new, |h| {
            t.syntax
                .render_line_spans(h.line_tokens(line_no), Some(row_bg))
        })
    }

    fn push_char(&mut self, c: char) {
        self.query.push(c);
        self.refilter();
    }

    fn pop_char(&mut self) {
        self.query.pop();
        self.refilter();
    }

    fn clear_query(&mut self) {
        self.query.clear();
        self.refilter();
    }

    fn erase_query_word(&mut self) {
        erase_word_backward(&mut self.query);
        self.refilter();
    }

    fn set_selection(&mut self, target: usize, visible: usize, step_move: bool) {
        let max = self.results.len().saturating_sub(1);
        let new = target.min(max);
        if step_move && new == self.selected {
            return;
        }
        self.selected = new;
        self.ensure_selection_visible(visible);
        self.reset_preview_scroll();
    }

    fn move_down(&mut self, visible: usize) {
        self.set_selection(self.selected.saturating_add(1), visible, true);
    }

    fn move_up(&mut self, visible: usize) {
        self.set_selection(self.selected.saturating_sub(1), visible, true);
    }

    fn page_down(&mut self, visible: usize) {
        self.set_selection(self.selected.saturating_add(visible.max(1)), visible, true);
    }

    fn page_up(&mut self, visible: usize) {
        self.set_selection(self.selected.saturating_sub(visible.max(1)), visible, true);
    }

    fn jump_top(&mut self, visible: usize) {
        self.set_selection(0, visible, false);
    }

    fn jump_bottom(&mut self, visible: usize) {
        self.set_selection(usize::MAX, visible, false);
    }

    fn select(&mut self, target: usize, visible: usize) {
        self.set_selection(target, visible, false);
    }

    fn current_entry(&self) -> Option<&GlobalSearchEntry> {
        self.results
            .get(self.selected)
            .and_then(|r| self.index.entry(r.entry_index))
    }

    fn refilter(&mut self) {
        self.selected = 0;
        self.list_scroll = 0;
        self.reset_preview_scroll();
        self.results = self.index.search(&self.query);
    }

    pub fn handle_input(&mut self, key: KeyEvent, terminal_height: u16) -> Option<ModalResult> {
        let visible_rows = (terminal_height as usize).saturating_sub(4);
        let half_page = (visible_rows / 2).max(5);
        let full_page = visible_rows.saturating_sub(2).max(5);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let cmd = key.modifiers.contains(KeyModifiers::SUPER)
            || key.modifiers.contains(KeyModifiers::META);

        let is_down = matches!(key.code, KeyCode::Down)
            || (ctrl && matches!(key.code, KeyCode::Char('n' | 'j')));
        let is_up = matches!(key.code, KeyCode::Up)
            || (ctrl && matches!(key.code, KeyCode::Char('p' | 'k')));

        if is_down {
            self.move_down(visible_rows);
            return None;
        }
        if is_up {
            self.move_up(visible_rows);
            return None;
        }
        if ctrl && matches!(key.code, KeyCode::Char('d')) {
            self.page_down(half_page);
            return None;
        }
        if matches!(key.code, KeyCode::PageDown) {
            self.page_down(full_page);
            return None;
        }

        match key.code {
            KeyCode::Esc => Some(ModalResult::Dismissed),
            KeyCode::Char('c') if ctrl => Some(ModalResult::Dismissed),
            KeyCode::Enter => self.current_entry().map(|e| ModalResult::JumpToLine {
                file_index: e.file_index,
                line_no: e.line_no,
                side: e.side,
            }),
            KeyCode::PageUp => {
                self.page_up(full_page);
                None
            }
            KeyCode::Home => {
                self.jump_top(visible_rows);
                None
            }
            KeyCode::End => {
                self.jump_bottom(visible_rows);
                None
            }
            KeyCode::Char('u') if ctrl => {
                self.clear_query();
                None
            }
            KeyCode::Backspace if cmd => {
                self.clear_query();
                None
            }
            KeyCode::Backspace if alt => {
                self.erase_query_word();
                None
            }
            KeyCode::Char('w') if ctrl => {
                self.erase_query_word();
                None
            }
            KeyCode::Backspace => {
                self.pop_char();
                None
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.push_char(c);
                None
            }
            _ => None,
        }
    }

    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        terminal_width: u16,
        terminal_height: u16,
    ) -> bool {
        let pane_boundary = (u32::from(terminal_width) * 50 / 100) as u16;
        let in_left = mouse.column < pane_boundary;
        let list_y_start: u16 = 3;
        let visible_rows = (terminal_height as usize).saturating_sub(4);
        let horizontal = mouse.modifiers.contains(KeyModifiers::SHIFT);

        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if in_left && mouse.row >= list_y_start && mouse.row + 1 < terminal_height {
                    let row_in_list = (mouse.row - list_y_start) as usize;
                    let target = self.list_scroll + row_in_list;
                    if target < self.results.len() {
                        self.select(target, visible_rows);
                    }
                }
                true
            }
            MouseEventKind::ScrollDown => {
                if in_left {
                    if horizontal {
                        self.scroll_list_x(4);
                    } else {
                        self.scroll_list_y(3, visible_rows);
                    }
                } else if horizontal {
                    self.scroll_preview_x(4);
                } else {
                    self.scroll_preview_y(3);
                }
                true
            }
            MouseEventKind::ScrollUp => {
                if in_left {
                    if horizontal {
                        self.scroll_list_x(-4);
                    } else {
                        self.scroll_list_y(-3, visible_rows);
                    }
                } else if horizontal {
                    self.scroll_preview_x(-4);
                } else {
                    self.scroll_preview_y(-3);
                }
                true
            }
            MouseEventKind::ScrollLeft => {
                if in_left {
                    self.scroll_list_x(-4);
                } else {
                    self.scroll_preview_x(-4);
                }
                true
            }
            MouseEventKind::ScrollRight => {
                if in_left {
                    self.scroll_list_x(4);
                } else {
                    self.scroll_preview_x(4);
                }
                true
            }
            _ => false,
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, title: &str, file_diffs: &[FileDiff]) {
        let t = theme::get();
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(area);

        let count = self.results.len();
        let total = self.index.len();
        let results_title = if self.query.is_empty() {
            format!(" {title} · {total} lines ")
        } else {
            format!(" {title} · {count}/{total} ")
        };
        let results_block = Block::default()
            .title(results_title)
            .title_style(Style::default().fg(t.ui.text_secondary))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(t.ui.border_focused))
            .style(Style::default().bg(t.ui.bg));
        let results_inner = results_block.inner(cols[0]);
        frame.render_widget(results_block, cols[0]);

        let left_rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(results_inner);

        let prompt_line = Line::from(vec![
            Span::styled("❯ ", Style::default().fg(t.ui.accent).bold()),
            Span::styled(&self.query, Style::default().fg(t.ui.text_primary)),
            Span::styled("█", Style::default().fg(t.ui.accent)),
        ]);
        frame.render_widget(Paragraph::new(prompt_line), left_rows[0]);

        let sep = "─".repeat(left_rows[1].width as usize);
        frame.render_widget(
            Paragraph::new(Span::styled(sep, Style::default().fg(t.ui.border))),
            left_rows[1],
        );

        let list_area = left_rows[2];
        let visible = list_area.height as usize;
        let scroll = self
            .list_scroll
            .min(self.results.len().saturating_sub(visible.max(1)));

        let list_items: Vec<ListItem> = self
            .results
            .iter()
            .enumerate()
            .skip(scroll)
            .take(visible)
            .filter_map(|(i, r)| {
                let entry = self.index.entry(r.entry_index)?;
                let is_selected = i == self.selected;
                Some(build_result_row(
                    entry,
                    r,
                    is_selected,
                    t,
                    list_area.width,
                    self.list_scroll_x,
                ))
            })
            .collect();
        frame.render_widget(List::new(list_items), list_area);

        let preview_title = self
            .current_entry()
            .and_then(|e| {
                file_diffs
                    .get(e.file_index)
                    .map(|f| format!(" {}:{} ", f.filename, e.line_no))
            })
            .unwrap_or_else(|| " preview ".to_string());
        let preview_block = Block::default()
            .title(preview_title)
            .title_style(Style::default().fg(t.ui.text_secondary))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(t.ui.border))
            .style(Style::default().bg(t.ui.bg));
        let preview_inner = preview_block.inner(cols[1]);
        frame.render_widget(preview_block, cols[1]);

        render_preview_pane(frame, preview_inner, self, file_diffs, t);
    }
}

fn build_result_row(
    entry: &GlobalSearchEntry,
    result: &ScoredResult,
    is_selected: bool,
    t: &Theme,
    width: u16,
    scroll_x: usize,
) -> ListItem<'static> {
    let (sym_char, sym_color) = match entry.change {
        ChangeType::Insert => ('+', t.ui.added),
        ChangeType::Delete => ('-', t.ui.deleted),
        ChangeType::Modified => ('~', t.ui.modified),
        ChangeType::Equal => (' ', t.ui.text_muted),
    };

    let bg = is_selected.then_some(t.ui.selection_bg);
    let apply_bg = |mut s: Style| -> Style {
        if let Some(bg) = bg {
            s = s.bg(bg);
        }
        s
    };

    let body_color = t.ui.text_primary;
    let meta_color = if is_selected {
        t.ui.text_secondary
    } else {
        t.ui.text_muted
    };

    let mut spans: Vec<Span<'static>> = Vec::with_capacity(16);
    spans.push(if is_selected {
        Span::styled("❯ ", apply_bg(Style::default().fg(t.ui.accent).bold()))
    } else {
        Span::styled("  ", apply_bg(Style::default()))
    });
    spans.push(Span::styled(
        format!("{sym_char} "),
        apply_bg(Style::default().fg(sym_color).bold()),
    ));

    let prefix_len = entry.prefix_chars;

    let mut to_skip = scroll_x;
    let mut match_iter = result.match_indices.iter().peekable();
    let mut emitted_chars = 0;
    let mut run = String::new();
    let mut run_style: Option<Style> = None;

    for (i, ch) in entry.haystack.chars().enumerate() {
        let is_match = match match_iter.peek() {
            Some(&&idx) if idx as usize == i => {
                match_iter.next();
                true
            }
            _ => false,
        };
        if to_skip > 0 {
            to_skip -= 1;
            continue;
        }
        let fg = if is_match {
            t.ui.accent
        } else if i < prefix_len {
            meta_color
        } else {
            body_color
        };
        let mut style = Style::default().fg(fg);
        if is_match {
            style = style.bold();
        }
        let style = apply_bg(style);
        if run_style != Some(style) {
            if let Some(prev) = run_style.take() {
                if !run.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut run), prev));
                }
            }
            run_style = Some(style);
        }
        run.push(ch);
        emitted_chars += 1;
    }
    if let Some(prev) = run_style {
        if !run.is_empty() {
            spans.push(Span::styled(run, prev));
        }
    }

    if is_selected {
        let pad = (width as usize).saturating_sub(4 + emitted_chars);
        if pad > 0 {
            spans.push(Span::styled(
                " ".repeat(pad),
                Style::default().bg(t.ui.selection_bg),
            ));
        }
    }
    ListItem::new(Line::from(spans))
}

#[derive(Clone, Copy)]
struct PreviewRowMeta {
    sbs_idx: usize,
    side: DiffSide,
    is_cursor: bool,
}

fn collect_preview_rows(
    sbs: &[DiffLine],
    entry: &GlobalSearchEntry,
) -> (Vec<PreviewRowMeta>, Option<usize>) {
    let mut metas: Vec<PreviewRowMeta> = Vec::with_capacity(sbs.len() + sbs.len() / 4);
    let mut pending: Vec<PreviewRowMeta> = Vec::new();
    let mut cursor_idx: Option<usize> = None;

    let push_meta =
        |metas: &mut Vec<PreviewRowMeta>, cursor_idx: &mut Option<usize>, meta: PreviewRowMeta| {
            if meta.is_cursor {
                *cursor_idx = Some(metas.len());
            }
            metas.push(meta);
        };

    for (sbs_idx, sbs_line) in sbs.iter().enumerate() {
        let is_match_row = sbs_idx == entry.sbs_line_index;
        let old_cursor = is_match_row && entry.side == DiffSide::Old;
        let new_cursor = is_match_row && entry.side == DiffSide::New;
        match sbs_line.change_type {
            ChangeType::Equal => {
                for p in pending.drain(..) {
                    push_meta(&mut metas, &mut cursor_idx, p);
                }
                if sbs_line.new_line.is_some() {
                    push_meta(
                        &mut metas,
                        &mut cursor_idx,
                        PreviewRowMeta {
                            sbs_idx,
                            side: DiffSide::New,
                            is_cursor: new_cursor,
                        },
                    );
                }
            }
            ChangeType::Insert => {
                if sbs_line.new_line.is_some() {
                    pending.push(PreviewRowMeta {
                        sbs_idx,
                        side: DiffSide::New,
                        is_cursor: new_cursor,
                    });
                }
            }
            ChangeType::Delete => {
                if sbs_line.old_line.is_some() {
                    push_meta(
                        &mut metas,
                        &mut cursor_idx,
                        PreviewRowMeta {
                            sbs_idx,
                            side: DiffSide::Old,
                            is_cursor: old_cursor,
                        },
                    );
                }
            }
            ChangeType::Modified => {
                if sbs_line.old_line.is_some() {
                    push_meta(
                        &mut metas,
                        &mut cursor_idx,
                        PreviewRowMeta {
                            sbs_idx,
                            side: DiffSide::Old,
                            is_cursor: old_cursor,
                        },
                    );
                }
                if sbs_line.new_line.is_some() {
                    pending.push(PreviewRowMeta {
                        sbs_idx,
                        side: DiffSide::New,
                        is_cursor: new_cursor,
                    });
                }
            }
        }
    }
    for p in pending.drain(..) {
        push_meta(&mut metas, &mut cursor_idx, p);
    }
    (metas, cursor_idx)
}

fn render_preview_pane(
    frame: &mut Frame,
    area: Rect,
    state: &GlobalSearchModalState,
    file_diffs: &[FileDiff],
    t: &Theme,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }

    let Some(entry) = state.current_entry() else {
        if !state.query.is_empty() {
            let msg = Line::from(Span::styled(
                "  no matches",
                Style::default().fg(t.ui.text_muted).bg(t.ui.bg).italic(),
            ));
            frame.render_widget(Paragraph::new(msg), area);
        }
        return;
    };

    let body_width = area.width as usize;
    let body_height = area.height as usize;

    state.with_sbs(entry.file_index, file_diffs, |sbs| {
        let (metas, cursor_idx) = collect_preview_rows(sbs, entry);
        let total_rows = metas.len();
        let base_drop = cursor_idx.map_or(0, |i| i.saturating_sub(body_height / 2));
        let max_drop = total_rows.saturating_sub(body_height);
        let drop = ((base_drop as i32 + state.preview_scroll_y).max(0) as usize).min(max_drop);
        let end = (drop + body_height).min(total_rows);

        let lines: Vec<Line> = metas[drop..end]
            .iter()
            .filter_map(|m| {
                let sbs_line = sbs.get(m.sbs_idx)?;
                let (line_no, text, sym, row_bg, gutter_bg, side) = match m.side {
                    DiffSide::Old => {
                        let (ln, text) = sbs_line.old_line.as_ref()?;
                        (
                            *ln,
                            text.as_str(),
                            '-',
                            t.diff.deleted_bg,
                            t.diff.deleted_gutter_bg,
                            DiffSide::Old,
                        )
                    }
                    DiffSide::New => {
                        let (ln, text) = sbs_line.new_line.as_ref()?;
                        let (sym, row_bg, gutter_bg) = match sbs_line.change_type {
                            ChangeType::Equal => (' ', t.ui.bg, t.ui.bg),
                            ChangeType::Insert | ChangeType::Modified => {
                                ('+', t.diff.added_bg, t.diff.added_gutter_bg)
                            }
                            ChangeType::Delete => return None,
                        };
                        (*ln, text.as_str(), sym, row_bg, gutter_bg, DiffSide::New)
                    }
                };
                Some(make_preview_row(
                    &PreviewRowInput {
                        state,
                        file_diffs,
                        file_index: entry.file_index,
                        side,
                        line_no,
                        text,
                        sym,
                        row_bg,
                        gutter_bg,
                        is_cursor: m.is_cursor,
                        width: body_width,
                        scroll_x: state.preview_scroll_x,
                        tab_width: state.tab_width,
                    },
                    t,
                ))
            })
            .collect();

        frame.render_widget(Paragraph::new(lines), area);
    });
}

struct PreviewRowInput<'a> {
    state: &'a GlobalSearchModalState,
    file_diffs: &'a [FileDiff],
    file_index: usize,
    side: DiffSide,
    line_no: usize,
    text: &'a str,
    sym: char,
    row_bg: Color,
    gutter_bg: Color,
    is_cursor: bool,
    width: usize,
    scroll_x: usize,
    tab_width: usize,
}

fn make_preview_row(input: &PreviewRowInput<'_>, t: &Theme) -> Line<'static> {
    let (row_bg, gutter_bg) = if input.is_cursor {
        (
            cursor_row_bg(input.row_bg, t),
            cursor_row_bg(input.gutter_bg, t),
        )
    } else {
        (input.row_bg, input.gutter_bg)
    };

    let accent = if input.is_cursor {
        Span::styled("▌", Style::default().fg(t.ui.accent).bg(gutter_bg))
    } else {
        Span::styled(" ", Style::default().bg(gutter_bg))
    };

    let gutter_fg = match input.sym {
        '+' => t.diff.added_gutter_fg,
        '-' => t.diff.deleted_gutter_fg,
        _ => t.ui.line_number,
    };
    let gutter_text = format!("{:>4} ", input.line_no);
    let gutter_style = Style::default().fg(gutter_fg).bg(gutter_bg);

    let highlighted = input.state.highlighted_spans(
        input.file_index,
        input.side,
        input.line_no,
        input.file_diffs,
        row_bg,
        t,
    );
    let body_spans: Vec<Span<'static>> = if highlighted.is_empty() {
        vec![Span::styled(
            input.text.to_string(),
            Style::default().fg(t.ui.text_primary).bg(row_bg),
        )]
    } else {
        expand_tabs_in_spans(highlighted, input.tab_width)
    };

    let avail = input.width.saturating_sub(6);
    let mut row: Vec<Span<'static>> = Vec::with_capacity(body_spans.len() + 3);
    row.push(accent);
    row.push(Span::styled(gutter_text, gutter_style));

    let mut to_skip = input.scroll_x;
    let mut remaining = avail;
    let mut used_chars = 0;
    for sp in body_spans {
        if remaining == 0 {
            break;
        }
        let count = sp.content.chars().count();
        if to_skip >= count {
            to_skip -= count;
            continue;
        }
        let visible_text: String = if to_skip > 0 {
            let s: String = sp.content.chars().skip(to_skip).collect();
            to_skip = 0;
            s
        } else {
            sp.content.to_string()
        };
        let visible_count = visible_text.chars().count();
        if visible_count <= remaining {
            used_chars += visible_count;
            remaining -= visible_count;
            row.push(Span::styled(visible_text, sp.style));
        } else {
            let truncated: String = visible_text.chars().take(remaining).collect();
            used_chars += remaining;
            remaining = 0;
            row.push(Span::styled(truncated, sp.style));
        }
    }

    let pad = avail.saturating_sub(used_chars);
    if pad > 0 {
        row.push(Span::styled(" ".repeat(pad), Style::default().bg(row_bg)));
    }

    Line::from(row)
}

fn cursor_row_bg(base: Color, t: &Theme) -> Color {
    if base == t.ui.bg {
        return t.ui.selection_bg;
    }
    match (base, t.mode) {
        (Color::Rgb(r, g, b), ThemeMode::Dark) => Color::Rgb(
            r.saturating_add(14),
            g.saturating_add(14),
            b.saturating_add(14),
        ),
        (Color::Rgb(r, g, b), ThemeMode::Light) => Color::Rgb(
            r.saturating_sub(14),
            g.saturating_sub(14),
            b.saturating_sub(14),
        ),
        _ => t.ui.selection_bg,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    #[test]
    fn test_global_search_modal_renders_from_borrowed_diffs_and_rebuilds_preserving_query() {
        let diffs = vec![FileDiff::from_contents(
            "src/lib.rs".into(),
            "fn old_fn() {}\n".into(),
            "fn target_alpha() {}\n".into(),
        )];
        let mut state = GlobalSearchModalState::new(&diffs, &DiffViewSettings::default());
        state.handle_input(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE), 24);
        state.handle_input(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE), 24);
        state.handle_input(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE), 24);
        assert_eq!(state.results.len(), 1);

        let draw = |state: &GlobalSearchModalState, files: &[FileDiff]| {
            let mut terminal = Terminal::new(TestBackend::new(100, 16)).expect("terminal");
            terminal
                .draw(|frame| state.render(frame, frame.area(), "Search", files))
                .expect("draw");
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(buffer::Cell::symbol)
                .collect::<String>()
        };

        let first_screen = draw(&state, &diffs);
        assert!(first_screen.contains("src/lib.rs:1"));
        assert!(first_screen.contains("target_alpha"));

        let updated = vec![FileDiff::from_contents(
            "src/renamed.rs".into(),
            String::new(),
            "fn target_beta() {}\n".into(),
        )];
        state.rebuild(&updated, 4);
        assert_eq!(state.query, "tar");
        assert_eq!(state.results.len(), 1);

        let rebuilt_screen = draw(&state, &updated);
        assert!(rebuilt_screen.contains("src/renamed.rs:1"));
        assert!(rebuilt_screen.contains("target_beta"));
    }
}
