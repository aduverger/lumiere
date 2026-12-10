use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{
        List, ListItem, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    },
};

use crate::search::fuzzy_filter_multi;
use crate::ui::text::{erase_word_backward, truncate_with_ellipsis};
use crate::ui::theme::{self, Theme};
use crate::ui::views::modal::{rounded_block, ModalResult};
use crate::vcs::{BranchRef, CommitReference, StackedEntry};

const MODAL_MAX_WIDTH: u16 = 86;
const MAX_VISIBLE_ROWS: usize = 12;
const COMPARE_CHROME_ROWS: u16 = 6;
const COMMITS_CHROME_ROWS: u16 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareTab {
    Branches,
    Commits,
}

impl CompareTab {
    const ALL: [Self; 2] = [Self::Branches, Self::Commits];

    const fn toggle(self) -> Self {
        match self {
            Self::Branches => Self::Commits,
            Self::Commits => Self::Branches,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ComparePreset {
    label: String,
    detail: String,
    reference: Option<CommitReference>,
    is_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CompareRow {
    Preset(usize),
    Custom(String),
}

pub struct CompareModalInput<'a> {
    pub current_reference: Option<&'a CommitReference>,
    pub stacked_mode: bool,
    pub current_commit_index: usize,
    pub working_copy_spec_label: &'static str,
    pub branches: Vec<BranchRef>,
    pub default_base: Option<String>,
    pub commits: Vec<StackedEntry>,
}

pub struct CompareModalState {
    pub active_tab: CompareTab,
    presets: Vec<ComparePreset>,
    filtered_rows: Vec<CompareRow>,
    query: String,
    compare_selected: usize,
    commits: Vec<StackedEntry>,
    stacked_mode: bool,
    active_commit_index: usize,
    commit_selected: usize,
    current_reference: Option<CommitReference>,
    error: Option<String>,
}

impl CompareModalState {
    pub fn new(input: CompareModalInput<'_>) -> Self {
        let presets = build_presets(
            input.current_reference,
            input.working_copy_spec_label,
            &input.branches,
            input.default_base.as_deref(),
        );
        let compare_selected = presets.iter().position(|p| p.is_active).unwrap_or(0);
        let active_tab = if input.stacked_mode && !input.commits.is_empty() {
            CompareTab::Commits
        } else {
            CompareTab::Branches
        };
        let commit_selected = if input.stacked_mode && !input.commits.is_empty() {
            (input.current_commit_index + 1).min(input.commits.len())
        } else {
            0
        };
        let mut state = Self {
            active_tab,
            presets,
            filtered_rows: Vec::new(),
            query: String::new(),
            compare_selected,
            commits: input.commits,
            stacked_mode: input.stacked_mode,
            active_commit_index: input.current_commit_index,
            commit_selected,
            current_reference: input.current_reference.cloned(),
            error: None,
        };
        state.rebuild_filtered_rows();
        state
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }

    pub fn modal_dimensions(&self, area: Rect) -> (u16, u16) {
        let width = MODAL_MAX_WIDTH.min(area.width.saturating_sub(4));
        let compare_rows = self.presets.len().clamp(3, MAX_VISIBLE_ROWS) as u16;
        let commit_rows = (self.commits.len() + 1).clamp(3, MAX_VISIBLE_ROWS) as u16;
        let compare_height = compare_rows + COMPARE_CHROME_ROWS + 2;
        let commits_height = commit_rows + COMMITS_CHROME_ROWS + 2;
        let height = compare_height
            .max(commits_height)
            .min(area.height * 80 / 100)
            .max(10)
            .min(area.height);
        (width, height)
    }

    fn rebuild_filtered_rows(&mut self) {
        let trimmed = self.query.trim();
        let rows = if trimmed.is_empty() {
            (0..self.presets.len()).map(CompareRow::Preset).collect()
        } else {
            let mut exact_rows = Vec::new();
            let mut candidates: Vec<(usize, Option<String>)> = Vec::new();
            for (idx, preset) in self.presets.iter().enumerate() {
                let ref_str = preset.reference.as_ref().map(ToString::to_string);
                let is_exact = preset.label.eq_ignore_ascii_case(trimmed)
                    || ref_str.as_deref() == Some(trimmed);
                if is_exact {
                    exact_rows.push(CompareRow::Preset(idx));
                } else {
                    candidates.push((idx, ref_str));
                }
            }
            let has_exact_preset = !exact_rows.is_empty();
            let ranked = fuzzy_filter_multi(&candidates, trimmed, |&(idx, ref ref_str), visit| {
                visit(&self.presets[idx].label);
                if let Some(ref_str) = ref_str {
                    visit(ref_str);
                }
            });
            let mut rows = exact_rows;
            rows.extend(
                ranked
                    .into_iter()
                    .map(|cand_idx| CompareRow::Preset(candidates[cand_idx].0)),
            );
            if !has_exact_preset {
                if trimmed.contains("..") {
                    rows.insert(0, CompareRow::Custom(trimmed.to_string()));
                } else {
                    rows.push(CompareRow::Custom(trimmed.to_string()));
                }
            }
            rows
        };

        if self.compare_selected >= rows.len() {
            self.compare_selected = rows.len().saturating_sub(1);
        }
        self.filtered_rows = rows;
    }

    fn commit_row_count(&self) -> usize {
        if self.commits.is_empty() {
            0
        } else {
            self.commits.len() + 1
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        let delta = match mouse.kind {
            MouseEventKind::ScrollDown => 1isize,
            MouseEventKind::ScrollUp => -1isize,
            _ => return false,
        };
        match self.active_tab {
            CompareTab::Branches => {
                let len = self.filtered_rows.len();
                if len == 0 {
                    return false;
                }
                self.compare_selected = step_index(self.compare_selected, delta, len);
                true
            }
            CompareTab::Commits => {
                let len = self.commit_row_count();
                if len == 0 {
                    return false;
                }
                self.commit_selected = step_index(self.commit_selected, delta, len);
                true
            }
        }
    }

    pub fn handle_input(&mut self, key: KeyEvent) -> Option<ModalResult> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && ctrl) {
            return Some(ModalResult::Dismissed);
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            self.active_tab = self.active_tab.toggle();
            self.error = None;
            return None;
        }

        match self.active_tab {
            CompareTab::Branches => self.handle_compare_input(key, ctrl, alt),
            CompareTab::Commits => self.handle_commits_input(key, ctrl, alt),
        }
    }

    fn handle_compare_input(
        &mut self,
        key: KeyEvent,
        ctrl: bool,
        alt: bool,
    ) -> Option<ModalResult> {
        let len = self.filtered_rows.len();
        match key.code {
            KeyCode::Down | KeyCode::Char('j' | 'n') if ctrl || key.code == KeyCode::Down => {
                self.error = None;
                self.compare_selected = step_index(self.compare_selected, 1, len);
                None
            }
            KeyCode::Up | KeyCode::Char('k' | 'p') if ctrl || key.code == KeyCode::Up => {
                self.error = None;
                self.compare_selected = step_index(self.compare_selected, -1, len);
                None
            }
            KeyCode::Enter => self.submit_compare_selection(),
            KeyCode::Backspace if alt => {
                erase_word_backward(&mut self.query);
                self.error = None;
                self.rebuild_filtered_rows();
                None
            }
            KeyCode::Char('w') if ctrl => {
                erase_word_backward(&mut self.query);
                self.error = None;
                self.rebuild_filtered_rows();
                None
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.error = None;
                self.rebuild_filtered_rows();
                None
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.query.push(c);
                self.error = None;
                self.compare_selected = 0;
                self.rebuild_filtered_rows();
                None
            }
            _ => None,
        }
    }

    fn submit_compare_selection(&self) -> Option<ModalResult> {
        let row = self.filtered_rows.get(self.compare_selected)?;
        match row {
            CompareRow::Preset(idx) => Some(ModalResult::CompareSelect {
                reference: self.presets[*idx].reference.clone(),
            }),
            CompareRow::Custom(raw) => {
                raw.parse::<CommitReference>()
                    .ok()
                    .map(|reference| ModalResult::CompareSelect {
                        reference: Some(reference),
                    })
            }
        }
    }

    fn handle_commits_input(
        &mut self,
        key: KeyEvent,
        ctrl: bool,
        alt: bool,
    ) -> Option<ModalResult> {
        match key.code {
            KeyCode::Char('q') if !ctrl && !alt => return Some(ModalResult::Dismissed),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') if !ctrl && !alt => {
                self.active_tab = self.active_tab.toggle();
                self.error = None;
                return None;
            }
            KeyCode::Char('1') if !ctrl && !alt => {
                self.active_tab = CompareTab::Branches;
                self.error = None;
                return None;
            }
            KeyCode::Char('2') if !ctrl && !alt => {
                self.active_tab = CompareTab::Commits;
                self.error = None;
                return None;
            }
            _ => {}
        }

        let len = self.commit_row_count();
        if len == 0 {
            return None;
        }
        match key.code {
            KeyCode::Down | KeyCode::Char('j') if !ctrl && !alt => {
                self.error = None;
                self.commit_selected = step_index(self.commit_selected, 1, len);
                None
            }
            KeyCode::Up | KeyCode::Char('k') if !ctrl && !alt => {
                self.error = None;
                self.commit_selected = step_index(self.commit_selected, -1, len);
                None
            }
            KeyCode::Char('d') if ctrl => {
                self.error = None;
                self.commit_selected = step_index(self.commit_selected, 5, len);
                None
            }
            KeyCode::Char('u') if ctrl => {
                self.error = None;
                self.commit_selected = step_index(self.commit_selected, -5, len);
                None
            }
            KeyCode::Home | KeyCode::Char('g') if !ctrl && !alt => {
                self.error = None;
                self.commit_selected = 0;
                None
            }
            KeyCode::End | KeyCode::Char('G') if !ctrl && !alt => {
                self.error = None;
                self.commit_selected = len - 1;
                None
            }
            KeyCode::Enter => {
                let index = self.commit_selected.checked_sub(1);
                Some(ModalResult::CompareCommit { index })
            }
            _ => None,
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let t = theme::get();
        let block = rounded_block("Compare").padding(Padding::new(1, 1, 0, 1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.height < 4 || inner.width == 0 {
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(inner);

        self.render_tabs(frame, chunks[0], t);
        let rule = Paragraph::new(Span::styled(
            "─".repeat(inner.width as usize),
            Style::default().fg(t.ui.border),
        ));
        frame.render_widget(rule, chunks[1]);

        match self.active_tab {
            CompareTab::Branches => self.render_compare_tab(frame, chunks[3], t),
            CompareTab::Commits => self.render_commits_tab(frame, chunks[3], t),
        }
    }

    fn render_tabs(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let mut spans: Vec<Span<'static>> = Vec::with_capacity(4);
        for (i, tab) in CompareTab::ALL.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            let label = match tab {
                CompareTab::Branches => " Branches ".to_string(),
                CompareTab::Commits if self.commits.is_empty() => " Commits ".to_string(),
                CompareTab::Commits => format!(" Commits ({}) ", self.commits.len()),
            };
            let style = if *tab == self.active_tab {
                Style::default()
                    .fg(t.ui.text_primary)
                    .bg(t.ui.selection_bg)
                    .bold()
            } else {
                Style::default().fg(t.ui.text_muted)
            };
            spans.push(Span::styled(label, style));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn render_compare_tab(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(area);

        let input_line = if self.query.is_empty() {
            Line::from(vec![
                Span::styled("> ", Style::default().fg(t.ui.accent).bold()),
                Span::styled(
                    "type a branch or range (e.g. main..HEAD)",
                    Style::default().fg(t.ui.text_muted),
                ),
            ])
        } else {
            Line::from(vec![
                Span::styled("> ", Style::default().fg(t.ui.accent).bold()),
                Span::styled(self.query.as_str(), Style::default().fg(t.ui.text_primary)),
                Span::styled("_", Style::default().fg(t.ui.text_muted)),
            ])
        };
        frame.render_widget(Paragraph::new(input_line), chunks[0]);

        if let Some(error) = &self.error {
            let err_text = truncate_with_ellipsis(error, chunks[1].width as usize);
            frame.render_widget(
                Paragraph::new(Span::styled(err_text, Style::default().fg(t.ui.deleted))),
                chunks[1],
            );
        }

        let list_area = chunks[2];
        let visible_count = list_area.height as usize;
        if visible_count == 0 {
            return;
        }
        let scroll_offset = self
            .compare_selected
            .saturating_sub(visible_count.saturating_sub(1));
        let row_width = list_area.width as usize;

        let items: Vec<ListItem> = self
            .filtered_rows
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(visible_count)
            .map(|(i, row)| {
                let is_selected = i == self.compare_selected;
                match row {
                    CompareRow::Preset(idx) => {
                        let preset = &self.presets[*idx];
                        render_two_col_row(
                            &preset.label,
                            &preset.detail,
                            preset.is_active,
                            is_selected,
                            row_width,
                            t,
                        )
                    }
                    CompareRow::Custom(raw) => {
                        let detail = if raw.contains("..") {
                            "custom range"
                        } else {
                            "custom ref"
                        };
                        render_two_col_row(raw, detail, false, is_selected, row_width, t)
                    }
                }
            })
            .collect();

        frame.render_widget(List::new(items), list_area);
        render_scrollbar(
            frame,
            list_area,
            self.filtered_rows.len(),
            visible_count,
            scroll_offset,
            t,
        );
    }

    fn render_commits_tab(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let body_area = if let Some(error) = &self.error {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(area);
            let err_text = truncate_with_ellipsis(error, chunks[0].width as usize);
            frame.render_widget(
                Paragraph::new(Span::styled(err_text, Style::default().fg(t.ui.deleted))),
                chunks[0],
            );
            chunks[1]
        } else {
            area
        };

        if self.commits.is_empty() {
            let message = match &self.current_reference {
                None => {
                    " Viewing uncommitted working tree changes.\n Pick a base branch in Branches to browse commits."
                }
                Some(CommitReference::Single(_)) => {
                    " Viewing a single commit.\n Pick a range in Branches to browse multiple commits."
                }
                Some(_) => " No commits in the current range.",
            };
            let lines: Vec<Line> = message
                .lines()
                .map(|line| Line::from(Span::styled(line, Style::default().fg(t.ui.text_muted))))
                .collect();
            frame.render_widget(Paragraph::new(lines), body_area);
            return;
        }

        let visible_count = body_area.height as usize;
        if visible_count == 0 {
            return;
        }
        let total_rows = self.commits.len() + 1;
        let scroll_offset = self
            .commit_selected
            .saturating_sub(visible_count.saturating_sub(1));
        let row_width = body_area.width as usize;

        let commit_count = self.commits.iter().filter(|e| !e.is_working_tree()).count();
        let has_wt = self.commits.iter().any(StackedEntry::is_working_tree);
        let all_detail = format_all_changes_detail(commit_count, has_wt);

        let items: Vec<ListItem> = (0..total_rows)
            .skip(scroll_offset)
            .take(visible_count)
            .map(|row_idx| {
                let is_selected = row_idx == self.commit_selected;
                if row_idx == 0 {
                    render_two_col_row(
                        "All changes",
                        &all_detail,
                        !self.stacked_mode,
                        is_selected,
                        row_width,
                        t,
                    )
                } else {
                    let entry_idx = row_idx - 1;
                    let is_active = self.stacked_mode && self.active_commit_index == entry_idx;
                    render_commit_row(
                        &self.commits[entry_idx],
                        entry_idx,
                        self.commits.len(),
                        is_active,
                        is_selected,
                        row_width,
                        t,
                    )
                }
            })
            .collect();

        frame.render_widget(List::new(items), body_area);
        render_scrollbar(
            frame,
            body_area,
            total_rows,
            visible_count,
            scroll_offset,
            t,
        );
    }
}

fn build_presets(
    current_reference: Option<&CommitReference>,
    working_copy_spec_label: &'static str,
    branches: &[BranchRef],
    default_base: Option<&str>,
) -> Vec<ComparePreset> {
    let mut presets = vec![ComparePreset {
        label: "Working tree".to_string(),
        detail: working_copy_spec_label.to_string(),
        reference: None,
        is_active: current_reference.is_none(),
    }];

    let is_active_merge_base = |name: &str| {
        matches!(
            current_reference,
            Some(CommitReference::MergeBaseToWorkingTree { from }) if from.as_deref() == Some(name)
        )
    };

    let mut seen_names = std::collections::HashSet::new();
    if let Some(base) = default_base {
        let base_is_current = branches
            .iter()
            .any(|b| b.name == base && b.is_current && !b.is_remote);
        if !base_is_current {
            seen_names.insert(base.to_string());
            presets.push(ComparePreset {
                label: base.to_string(),
                detail: "...-".to_string(),
                reference: Some(CommitReference::MergeBaseToWorkingTree {
                    from: Some(base.to_string()),
                }),
                is_active: is_active_merge_base(base),
            });
        }
    }

    for branch in branches {
        if branch.is_current || !seen_names.insert(branch.name.clone()) {
            continue;
        }
        presets.push(ComparePreset {
            label: branch.name.clone(),
            detail: "...-".to_string(),
            reference: Some(CommitReference::MergeBaseToWorkingTree {
                from: Some(branch.name.clone()),
            }),
            is_active: is_active_merge_base(&branch.name),
        });
    }

    if let Some(reference) = current_reference {
        if !presets.iter().any(|p| p.is_active) {
            presets.insert(
                1,
                ComparePreset {
                    label: reference.to_string(),
                    detail: "active".to_string(),
                    reference: Some(reference.clone()),
                    is_active: true,
                },
            );
        }
    }

    presets
}

fn format_all_changes_detail(commit_count: usize, has_wt: bool) -> String {
    let noun = if commit_count == 1 {
        "commit"
    } else {
        "commits"
    };
    match (commit_count, has_wt) {
        (0, true) => "working tree".to_string(),
        (n, true) => format!("{n} {noun} + working tree"),
        (n, false) => format!("{n} {noun}"),
    }
}

fn step_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    if delta >= 0 {
        current.saturating_add(delta as usize).min(len - 1)
    } else {
        current.saturating_sub(delta.unsigned_abs())
    }
}

fn render_two_col_row(
    label: &str,
    detail: &str,
    is_active: bool,
    is_selected: bool,
    width: usize,
    t: &Theme,
) -> ListItem<'static> {
    let row_bg = is_selected.then_some(t.ui.selection_bg);
    let with_bg = |s: Style| row_bg.map_or(s, |bg| s.bg(bg));

    let prefix_span = if is_selected {
        Span::styled("▌ ", with_bg(Style::default().fg(t.ui.accent)))
    } else {
        Span::raw("  ")
    };
    let active_marker = if is_active { "● " } else { "  " };
    let active_span = Span::styled(active_marker, with_bg(Style::default().fg(t.ui.accent)));

    let detail_width = Span::raw(detail).width();
    let max_label = width.saturating_sub(4 + detail_width + 3);
    let label_text = truncate_with_ellipsis(label, max_label);
    let label_width = Span::raw(&label_text).width();
    let gap = width
        .saturating_sub(4 + label_width + detail_width + 1)
        .max(1);

    let label_style = if is_selected {
        with_bg(Style::default().fg(t.ui.text_primary).bold())
    } else {
        Style::default().fg(t.ui.text_primary)
    };
    let detail_style = with_bg(Style::default().fg(t.ui.text_muted));

    let spans = vec![
        prefix_span,
        active_span,
        Span::styled(label_text, label_style),
        Span::styled(" ".repeat(gap), with_bg(Style::default())),
        Span::styled(detail.to_string(), detail_style),
        Span::styled(" ", with_bg(Style::default())),
    ];
    ListItem::new(Line::from(spans))
}

fn render_commit_row(
    entry: &StackedEntry,
    index: usize,
    total: usize,
    is_active: bool,
    is_selected: bool,
    width: usize,
    t: &Theme,
) -> ListItem<'static> {
    let row_bg = is_selected.then_some(t.ui.selection_bg);
    let with_bg = |s: Style| row_bg.map_or(s, |bg| s.bg(bg));

    let prefix_span = if is_selected {
        Span::styled("▌ ", with_bg(Style::default().fg(t.ui.accent)))
    } else {
        Span::raw("  ")
    };
    let active_marker = if is_active { "● " } else { "  " };
    let active_span = Span::styled(active_marker, with_bg(Style::default().fg(t.ui.accent)));

    let pos_text = format!("{}/{total} ", index + 1);
    let (id_text, summary_raw, id_color) = match entry {
        StackedEntry::Commit(c) => (format!("{}  ", c.short_id), c.summary.as_str(), t.ui.accent),
        StackedEntry::WorkingTree => (
            "workdir  ".to_string(),
            "Uncommitted changes",
            t.ui.modified,
        ),
    };

    let fixed_width = 4 + Span::raw(&pos_text).width() + Span::raw(&id_text).width() + 1;
    let max_summary = width.saturating_sub(fixed_width);
    let summary_text = truncate_with_ellipsis(summary_raw, max_summary);
    let summary_width = Span::raw(&summary_text).width();
    let pad = width.saturating_sub(fixed_width + summary_width);

    let summary_style = if is_selected {
        with_bg(Style::default().fg(t.ui.text_primary).bold())
    } else {
        Style::default().fg(t.ui.text_primary)
    };

    let spans = vec![
        prefix_span,
        active_span,
        Span::styled(pos_text, with_bg(Style::default().fg(t.ui.text_muted))),
        Span::styled(id_text, with_bg(Style::default().fg(id_color))),
        Span::styled(summary_text, summary_style),
        Span::styled(" ".repeat(pad + 1), with_bg(Style::default())),
    ];
    ListItem::new(Line::from(spans))
}

fn render_scrollbar(
    frame: &mut Frame,
    area: Rect,
    total: usize,
    visible: usize,
    offset: usize,
    t: &Theme,
) {
    if total <= visible {
        return;
    }
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .thumb_symbol("┃")
        .track_style(Style::default().fg(t.ui.border))
        .thumb_style(Style::default().fg(t.ui.text_muted));
    let mut state = ScrollbarState::new(total.saturating_sub(visible)).position(offset);
    frame.render_stateful_widget(scrollbar, area, &mut state);
}
