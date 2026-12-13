use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{List, ListItem, Padding, Paragraph},
};

use crate::review::agent::{AgentTarget, ForkStatus, HeadlessPermissions};
use crate::search::fuzzy_filter_multi;
use crate::ui::text::{erase_word_backward, str_width, truncate_with_ellipsis};
use crate::ui::theme::{self, Theme};
use crate::ui::views::modal::{
    render_query_input, render_tab_header, render_vertical_scrollbar, rounded_block, ModalResult,
    QueryInputStyle, TabBadge,
};

const MODAL_MAX_WIDTH: u16 = 88;
const MAX_VISIBLE_ROWS: usize = 12;
const LIVE_CHROME_ROWS: u16 = 4;
const SESSIONS_CHROME_ROWS: u16 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentPickerTab {
    Live,
    Sessions,
}

impl AgentPickerTab {
    const ALL: [Self; 2] = [Self::Live, Self::Sessions];

    const fn toggle(self) -> Self {
        match self {
            Self::Live => Self::Sessions,
            Self::Sessions => Self::Live,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionRow {
    Detach,
    Session(usize),
}

pub struct AgentPickerState {
    pub active_tab: AgentPickerTab,
    live_targets: Vec<AgentTarget>,
    session_targets: Vec<AgentTarget>,
    filtered_rows: Vec<SessionRow>,
    query: String,
    live_selected: usize,
    session_selected: usize,
    attached_id: Option<String>,
    attached_is_session: bool,
    attached_resume_command: Option<String>,
    permissions: HeadlessPermissions,
}

impl AgentPickerState {
    pub fn new(
        candidates: &[AgentTarget],
        attached: Option<&AgentTarget>,
        permissions: HeadlessPermissions,
    ) -> Self {
        let (live_targets, session_targets) = partition_targets(candidates);
        let attached_id = attached.map(|target| target.id.clone());
        let attached_is_session = attached.is_some_and(AgentTarget::is_session);
        let attached_resume_command = attached
            .and_then(AgentTarget::resume_command)
            .map(ToString::to_string);

        let active_tab =
            if attached_is_session || (live_targets.is_empty() && !session_targets.is_empty()) {
                AgentPickerTab::Sessions
            } else {
                AgentPickerTab::Live
            };

        let live_selected = attached_id
            .as_deref()
            .and_then(|id| live_targets.iter().position(|target| target.id == id))
            .map_or(0, |idx| idx + 1);

        let mut state = Self {
            active_tab,
            live_targets,
            session_targets,
            filtered_rows: Vec::new(),
            query: String::new(),
            live_selected,
            session_selected: 0,
            attached_id,
            attached_is_session,
            attached_resume_command,
            permissions,
        };
        state.rebuild_filtered_rows(None);
        if attached_is_session {
            if let Some(pos) = state.filtered_rows.iter().position(|row| match row {
                SessionRow::Session(idx) => {
                    Some(state.session_targets[*idx].id.as_str()) == state.attached_id.as_deref()
                }
                SessionRow::Detach => false,
            }) {
                state.session_selected = pos;
            }
        }
        state
    }

    pub fn update_candidates(
        &mut self,
        candidates: &[AgentTarget],
        attached: Option<&AgentTarget>,
    ) {
        let highlighted_live_id = self
            .live_selected
            .checked_sub(1)
            .and_then(|idx| self.live_targets.get(idx))
            .map(|target| target.id.clone());
        let highlighted_session_id =
            self.filtered_rows
                .get(self.session_selected)
                .and_then(|row| match row {
                    SessionRow::Detach => None,
                    SessionRow::Session(idx) => {
                        self.session_targets.get(*idx).map(|t| t.id.clone())
                    }
                });

        let (live_targets, session_targets) = partition_targets(candidates);
        self.live_targets = live_targets;
        self.session_targets = session_targets;
        self.attached_id = attached.map(|target| target.id.clone());
        self.attached_is_session = attached.is_some_and(AgentTarget::is_session);
        self.attached_resume_command = attached
            .and_then(AgentTarget::resume_command)
            .map(ToString::to_string);

        self.live_selected = match highlighted_live_id.as_deref() {
            Some(id) => self
                .live_targets
                .iter()
                .position(|target| target.id == id)
                .map_or_else(|| self.default_live_selected(), |idx| idx + 1),
            None if self.live_selected == 0 => 0,
            None => self.default_live_selected(),
        };

        self.rebuild_filtered_rows(highlighted_session_id.as_deref());
    }

    fn default_live_selected(&self) -> usize {
        self.attached_id
            .as_deref()
            .and_then(|id| self.live_targets.iter().position(|target| target.id == id))
            .map_or(0, |idx| idx + 1)
    }

    pub fn modal_dimensions(&self, area: Rect) -> (u16, u16) {
        let width = MODAL_MAX_WIDTH.min(area.width.saturating_sub(4));
        let live_rows = (self.live_targets.len() + 1).clamp(3, MAX_VISIBLE_ROWS) as u16;
        let session_rows = self.filtered_rows.len().clamp(3, MAX_VISIBLE_ROWS) as u16;
        let live_height = live_rows + LIVE_CHROME_ROWS + 2;
        let sessions_height = session_rows + SESSIONS_CHROME_ROWS + 2;
        let height = live_height
            .max(sessions_height)
            .min(area.height * 80 / 100)
            .max(10)
            .min(area.height);
        (width, height)
    }

    fn rebuild_filtered_rows(&mut self, preserve_id: Option<&str>) {
        let trimmed = self.query.trim();
        let mut rows = Vec::new();
        if trimmed.is_empty() {
            if self.attached_is_session {
                rows.push(SessionRow::Detach);
            }
            rows.extend((0..self.session_targets.len()).map(SessionRow::Session));
        } else {
            let ranked = fuzzy_filter_multi(&self.session_targets, trimmed, |target, visit| {
                visit(&target.status.app);
                if let Some(info) = target.session_info() {
                    visit(&info.summary);
                }
                visit(&target.location);
                visit(&target.id);
            });
            rows.extend(ranked.into_iter().map(SessionRow::Session));
        }

        if let Some(id) = preserve_id {
            if let Some(pos) = rows.iter().position(|row| match row {
                SessionRow::Session(idx) => self.session_targets[*idx].id == id,
                SessionRow::Detach => false,
            }) {
                self.session_selected = pos;
            } else if self.session_selected >= rows.len() {
                self.session_selected = rows.len().saturating_sub(1);
            }
        } else if self.session_selected >= rows.len() {
            self.session_selected = rows.len().saturating_sub(1);
        }
        self.filtered_rows = rows;
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        let delta = match mouse.kind {
            MouseEventKind::ScrollDown => 1isize,
            MouseEventKind::ScrollUp => -1isize,
            _ => return false,
        };
        match self.active_tab {
            AgentPickerTab::Live => {
                let len = self.live_targets.len() + 1;
                self.live_selected = step_index(self.live_selected, delta, len);
                true
            }
            AgentPickerTab::Sessions => {
                let len = self.filtered_rows.len();
                if len == 0 {
                    return false;
                }
                self.session_selected = step_index(self.session_selected, delta, len);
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
            return None;
        }

        match self.active_tab {
            AgentPickerTab::Live => self.handle_live_input(key, ctrl, alt),
            AgentPickerTab::Sessions => self.handle_sessions_input(key, ctrl, alt),
        }
    }

    fn handle_live_input(&mut self, key: KeyEvent, ctrl: bool, alt: bool) -> Option<ModalResult> {
        let len = self.live_targets.len() + 1;
        match key.code {
            KeyCode::Char('q') if !ctrl && !alt => Some(ModalResult::Dismissed),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') if !ctrl && !alt => {
                self.active_tab = self.active_tab.toggle();
                None
            }
            KeyCode::Char('1') if !ctrl && !alt => {
                self.active_tab = AgentPickerTab::Live;
                None
            }
            KeyCode::Char('2') if !ctrl && !alt => {
                self.active_tab = AgentPickerTab::Sessions;
                None
            }
            KeyCode::Down | KeyCode::Char('j') if !ctrl && !alt => {
                self.live_selected = step_index(self.live_selected, 1, len);
                None
            }
            KeyCode::Up | KeyCode::Char('k') if !ctrl && !alt => {
                self.live_selected = step_index(self.live_selected, -1, len);
                None
            }
            KeyCode::Home | KeyCode::Char('g') if !ctrl && !alt => {
                self.live_selected = 0;
                None
            }
            KeyCode::End | KeyCode::Char('G') if !ctrl && !alt => {
                self.live_selected = len.saturating_sub(1);
                None
            }
            KeyCode::Enter => {
                let target = self
                    .live_selected
                    .checked_sub(1)
                    .and_then(|idx| self.live_targets.get(idx).cloned());
                Some(ModalResult::AgentSelect {
                    target,
                    force_new_fork: false,
                })
            }
            _ => None,
        }
    }

    fn edit_query(&mut self, edit: impl FnOnce(&mut String)) {
        edit(&mut self.query);
        self.session_selected = 0;
        self.rebuild_filtered_rows(None);
    }

    fn selected_session_target(&self) -> Option<&AgentTarget> {
        match self.filtered_rows.get(self.session_selected)? {
            SessionRow::Detach => None,
            SessionRow::Session(idx) => self.session_targets.get(*idx),
        }
    }

    fn active_resume_command(&self) -> Option<&str> {
        self.selected_session_target()
            .and_then(AgentTarget::resume_command)
            .or(self.attached_resume_command.as_deref())
    }

    fn handle_sessions_input(
        &mut self,
        key: KeyEvent,
        ctrl: bool,
        alt: bool,
    ) -> Option<ModalResult> {
        let len = self.filtered_rows.len();
        match key.code {
            KeyCode::Down | KeyCode::Char('j' | 'n') if ctrl || key.code == KeyCode::Down => {
                if len > 0 {
                    self.session_selected = step_index(self.session_selected, 1, len);
                }
                None
            }
            KeyCode::Up | KeyCode::Char('k' | 'p') if ctrl || key.code == KeyCode::Up => {
                if len > 0 {
                    self.session_selected = step_index(self.session_selected, -1, len);
                }
                None
            }
            KeyCode::Char('f') if ctrl => {
                let target = self.selected_session_target().cloned()?;
                if target.session_info().is_some_and(|info| info.is_new) {
                    return Some(ModalResult::AgentSelect {
                        target: Some(target),
                        force_new_fork: false,
                    });
                }
                Some(ModalResult::AgentSelect {
                    target: Some(target),
                    force_new_fork: true,
                })
            }
            KeyCode::Char('y') if ctrl => {
                self.active_resume_command()
                    .map(|command| ModalResult::CopyResumeCommand {
                        command: command.to_string(),
                    })
            }
            KeyCode::Enter => match self.filtered_rows.get(self.session_selected)? {
                SessionRow::Detach => Some(ModalResult::AgentSelect {
                    target: None,
                    force_new_fork: false,
                }),
                SessionRow::Session(idx) => Some(ModalResult::AgentSelect {
                    target: self.session_targets.get(*idx).cloned(),
                    force_new_fork: false,
                }),
            },
            KeyCode::Backspace if alt => {
                self.edit_query(erase_word_backward);
                None
            }
            KeyCode::Char('w') if ctrl => {
                self.edit_query(erase_word_backward);
                None
            }
            KeyCode::Backspace => {
                self.edit_query(|q| {
                    q.pop();
                });
                None
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.edit_query(|q| q.push(c));
                None
            }
            _ => None,
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let t = theme::get();
        let block = rounded_block("Agents").padding(Padding::new(1, 1, 0, 1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.height < 4 || inner.width == 0 {
            return;
        }

        let tabs = AgentPickerTab::ALL.map(|tab| {
            let label = match tab {
                AgentPickerTab::Live if self.live_targets.is_empty() => Cow::Borrowed("Live"),
                AgentPickerTab::Live => Cow::Owned(format!("Live ({})", self.live_targets.len())),
                AgentPickerTab::Sessions if self.session_targets.is_empty() => {
                    Cow::Borrowed("Sessions")
                }
                AgentPickerTab::Sessions => {
                    Cow::Owned(format!("Sessions ({})", self.session_targets.len()))
                }
            };
            TabBadge {
                label,
                active: tab == self.active_tab,
                accent: false,
            }
        });
        let body_area = render_tab_header(frame, inner, &tabs, t);

        match self.active_tab {
            AgentPickerTab::Live => self.render_live_tab(frame, body_area, t),
            AgentPickerTab::Sessions => self.render_sessions_tab(frame, body_area, t),
        }
    }

    fn render_live_tab(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let visible_count = area.height as usize;
        if visible_count == 0 {
            return;
        }
        let total_rows = self.live_targets.len() + 1;
        let scroll_offset = self
            .live_selected
            .saturating_sub(visible_count.saturating_sub(1));
        let row_width = area.width as usize;

        let items: Vec<ListItem> = (0..total_rows)
            .skip(scroll_offset)
            .take(visible_count)
            .map(|row_idx| {
                let is_selected = row_idx == self.live_selected;
                if row_idx == 0 {
                    let is_active = self.attached_id.is_none();
                    render_simple_row("none", is_active, is_selected, row_width, t)
                } else {
                    let target = &self.live_targets[row_idx - 1];
                    let is_active = self.attached_id.as_deref() == Some(target.id.as_str());
                    render_simple_row(&target.picker_label(), is_active, is_selected, row_width, t)
                }
            })
            .collect();

        frame.render_widget(List::new(items), area);
        render_vertical_scrollbar(frame, area, total_rows, visible_count, scroll_offset, t);
    }

    fn render_sessions_tab(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .split(area);

        render_query_input(
            frame,
            chunks[0],
            &self.query,
            &QueryInputStyle {
                prompt: "> ",
                placeholder: Some("filter sessions by harness, title, or id"),
                cursor: "_",
                cursor_color: t.ui.text_muted,
            },
            t,
        );

        self.render_sessions_list(frame, chunks[2], t);
        self.render_sessions_footer(frame, chunks[3], t);
    }

    fn render_sessions_list(&self, frame: &mut Frame, list_area: Rect, t: &Theme) {
        let visible_count = list_area.height as usize;
        if visible_count == 0 {
            return;
        }
        if self.filtered_rows.is_empty() {
            let empty = if self.session_targets.is_empty() {
                "No local headless sessions found for this repository."
            } else {
                "No sessions match filter."
            };
            frame.render_widget(
                Paragraph::new(Span::styled(empty, Style::default().fg(t.ui.text_muted))),
                list_area,
            );
            return;
        }

        let scroll_offset = self
            .session_selected
            .saturating_sub(visible_count.saturating_sub(1));
        let row_width = list_area.width as usize;
        let now = current_unix_seconds();

        let items: Vec<ListItem> = self
            .filtered_rows
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(visible_count)
            .map(|(i, row)| {
                self.build_session_item(*row, i == self.session_selected, row_width, now, t)
            })
            .collect();

        frame.render_widget(List::new(items), list_area);
        render_vertical_scrollbar(
            frame,
            list_area,
            self.filtered_rows.len(),
            visible_count,
            scroll_offset,
            t,
        );
    }

    fn build_session_item(
        &self,
        row: SessionRow,
        is_selected: bool,
        row_width: usize,
        now: u64,
        t: &Theme,
    ) -> ListItem<'static> {
        match row {
            SessionRow::Detach => {
                render_simple_row("none (detach)", false, is_selected, row_width, t)
            }
            SessionRow::Session(idx) => {
                let target = &self.session_targets[idx];
                let is_active = self.attached_id.as_deref() == Some(target.id.as_str());
                render_session_row(target, is_active, is_selected, row_width, now, t)
            }
        }
    }

    fn render_sessions_footer(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let mode_label = format!("mode: {}", self.permissions.as_str());
        let hints = if self.active_resume_command().is_some() {
            "enter attach · ctrl+f fresh fork · ctrl+y copy resume"
        } else {
            "enter attach · ctrl+f fresh fork · tab switch"
        };
        let width = area.width as usize;
        let mode_w = str_width(&mode_label);
        let hints_budget = width.saturating_sub(mode_w + 2);
        let hints_text = truncate_with_ellipsis(hints, hints_budget);
        let pad = width.saturating_sub(mode_w + str_width(&hints_text));
        let muted = Style::default().fg(t.ui.text_muted);
        let line = Line::from(vec![
            Span::styled(mode_label, Style::default().fg(t.ui.text_secondary)),
            Span::raw(" ".repeat(pad)),
            Span::styled(hints_text, muted),
        ]);
        frame.render_widget(Paragraph::new(line), area);
    }
}

fn partition_targets(candidates: &[AgentTarget]) -> (Vec<AgentTarget>, Vec<AgentTarget>) {
    let mut live = Vec::new();
    let mut sessions = Vec::new();
    for target in candidates {
        if target.is_session() {
            sessions.push(target.clone());
        } else {
            live.push(target.clone());
        }
    }
    (live, sessions)
}

fn step_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let next = current as isize + delta;
    next.clamp(0, (len - 1) as isize) as usize
}

fn render_simple_row(
    label: &str,
    is_active: bool,
    is_selected: bool,
    row_width: usize,
    t: &Theme,
) -> ListItem<'static> {
    let bg = if is_selected {
        t.ui.selection_bg
    } else {
        t.ui.bg
    };
    let marker = if is_active { "● " } else { "  " };
    let marker_style = Style::default().fg(t.ui.accent).bg(bg);
    let label_style = if is_selected {
        Style::default().fg(t.ui.text_primary).bg(bg).bold()
    } else {
        Style::default().fg(t.ui.text_secondary).bg(bg)
    };
    let text = truncate_with_ellipsis(label, row_width.saturating_sub(2));
    let used = 2 + str_width(&text);
    let pad = row_width.saturating_sub(used);
    ListItem::new(Line::from(vec![
        Span::styled(marker, marker_style),
        Span::styled(text, label_style),
        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
    ]))
}

fn session_detail_label(target: &AgentTarget, now: u64) -> String {
    let Some(info) = target.session_info() else {
        return String::new();
    };
    let mut parts = Vec::new();
    match info.fork_status {
        ForkStatus::None => {}
        ForkStatus::ResumableFork => parts.push("fork".to_string()),
        ForkStatus::ParentUpdated => parts.push("updated".to_string()),
    }
    if let Some(updated_at) = info.updated_at {
        parts.push(format_relative_age(now, updated_at));
    }
    parts.join(" · ")
}

fn render_session_row(
    target: &AgentTarget,
    is_active: bool,
    is_selected: bool,
    row_width: usize,
    now: u64,
    t: &Theme,
) -> ListItem<'static> {
    let bg = if is_selected {
        t.ui.selection_bg
    } else {
        t.ui.bg
    };
    let marker = if is_active { "● " } else { "  " };
    let app = &target.status.app;
    let app_prefix = format!("{app}  ");
    let raw_summary = target
        .session_info()
        .map(|info| info.summary.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(target.location.as_str());
    let detail = session_detail_label(target, now);

    let detail_w = if detail.is_empty() {
        0
    } else {
        str_width(&detail) + 2
    };
    let fixed_w = 2 + str_width(&app_prefix) + detail_w;
    let summary_budget = row_width.saturating_sub(fixed_w);
    let summary = truncate_with_ellipsis(raw_summary, summary_budget);
    let used = 2 + str_width(&app_prefix) + str_width(&summary) + str_width(&detail);
    let pad = row_width.saturating_sub(used);

    let summary_style = if is_selected {
        Style::default().fg(t.ui.text_primary).bg(bg).bold()
    } else {
        Style::default().fg(t.ui.text_secondary).bg(bg)
    };
    let mut spans = vec![
        Span::styled(marker, Style::default().fg(t.ui.accent).bg(bg)),
        Span::styled(
            app_prefix,
            Style::default().fg(t.agent_color(app)).bg(bg).bold(),
        ),
        Span::styled(summary, summary_style),
        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
    ];
    if !detail.is_empty() {
        spans.push(Span::styled(
            detail,
            Style::default().fg(t.ui.text_muted).bg(bg),
        ));
    }
    ListItem::new(Line::from(spans))
}

fn format_relative_age(now: u64, timestamp: u64) -> String {
    let elapsed = now.saturating_sub(timestamp);
    if elapsed < 60 {
        "just now".to_string()
    } else if elapsed < 3_600 {
        format!("{}m ago", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{}h ago", elapsed / 3_600)
    } else {
        format!("{}d ago", elapsed / 86_400)
    }
}

fn current_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
