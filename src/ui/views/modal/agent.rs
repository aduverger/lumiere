use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{List, ListItem, Padding, Paragraph},
};

use crate::review::agent::{AgentTarget, ForkStatus};
use crate::search::fuzzy_filter_multi;
use crate::ui::text::{
    erase_word_backward, sanitize_single_line_paste, str_width, truncate_with_ellipsis,
};
use crate::ui::theme::{self, Theme};
use crate::ui::views::modal::{
    render_query_input, render_tab_header, render_vertical_scrollbar, rounded_block, ModalResult,
    QueryInputStyle, TabBadge, TabBarHit,
};

const MODAL_MAX_WIDTH: u16 = 88;
const MAX_VISIBLE_ROWS: usize = 12;
const LIVE_CHROME_ROWS: u16 = 4;
const SESSIONS_CHROME_ROWS: u16 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentPickerTab {
    Live,
    Sessions,
    New,
}

impl AgentPickerTab {
    const ALL: [Self; 3] = [Self::Live, Self::Sessions, Self::New];

    const fn next(self) -> Self {
        match self {
            Self::Live => Self::Sessions,
            Self::Sessions => Self::New,
            Self::New => Self::Live,
        }
    }

    const fn prev(self) -> Self {
        match self {
            Self::Live => Self::New,
            Self::Sessions => Self::Live,
            Self::New => Self::Sessions,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionRow {
    Detach,
    Session(usize),
    NewSession(usize),
}

pub struct AgentPickerState {
    pub active_tab: AgentPickerTab,
    live_targets: Vec<AgentTarget>,
    session_targets: Vec<AgentTarget>,
    new_targets: Vec<AgentTarget>,
    filtered_rows: Vec<SessionRow>,
    query: String,
    live_selected: usize,
    session_selected: usize,
    new_selected: usize,
    attached_id: Option<String>,
    attached_parent_id: Option<String>,
    attached_is_session: bool,
    tab_hits: TabBarHit,
}

impl AgentPickerState {
    pub fn new(candidates: &[AgentTarget], attached: Option<&AgentTarget>) -> Self {
        let PartitionedTargets {
            live: live_targets,
            sessions: session_targets,
            new_sessions: new_targets,
        } = partition_targets(candidates);
        let attached_id = attached.map(|target| target.id.clone());
        let attached_parent_id = attached
            .and_then(AgentTarget::session_info)
            .and_then(|info| info.parent_id.clone());
        let attached_is_session = attached.is_some_and(AgentTarget::is_session);

        let active_tab = if attached_is_session {
            AgentPickerTab::Sessions
        } else if !live_targets.is_empty() {
            AgentPickerTab::Live
        } else if !session_targets.is_empty() {
            AgentPickerTab::Sessions
        } else if !new_targets.is_empty() {
            AgentPickerTab::New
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
            new_targets,
            filtered_rows: Vec::new(),
            query: String::new(),
            live_selected,
            session_selected: 0,
            new_selected: 0,
            attached_id,
            attached_parent_id,
            attached_is_session,
            tab_hits: TabBarHit::default(),
        };
        state.rebuild_filtered_rows(None);
        if attached_is_session {
            if let Some(pos) = state.filtered_rows.iter().position(|row| {
                state
                    .session_row_target(*row)
                    .is_some_and(|target| state.is_attached_session_row(target))
            }) {
                state.session_selected = pos;
            }
        }
        state
    }

    fn is_attached_session_row(&self, target: &AgentTarget) -> bool {
        self.attached_id.as_deref() == Some(target.id.as_str())
            || self.attached_parent_id.as_deref() == Some(target.id.as_str())
    }

    fn session_row_target(&self, row: SessionRow) -> Option<&AgentTarget> {
        match row {
            SessionRow::Detach => None,
            SessionRow::Session(idx) => self.session_targets.get(idx),
            SessionRow::NewSession(idx) => self.new_targets.get(idx),
        }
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
        let highlighted_session_id = self
            .filtered_rows
            .get(self.session_selected)
            .and_then(|row| self.session_row_target(*row))
            .map(|target| target.id.clone());
        let highlighted_new_id = self
            .new_targets
            .get(self.new_selected)
            .map(|target| target.id.clone());

        let PartitionedTargets {
            live,
            sessions,
            new_sessions,
        } = partition_targets(candidates);
        self.live_targets = live;
        self.session_targets = sessions;
        self.new_targets = new_sessions;
        self.attached_id = attached.map(|target| target.id.clone());
        self.attached_parent_id = attached
            .and_then(AgentTarget::session_info)
            .and_then(|info| info.parent_id.clone());
        self.attached_is_session = attached.is_some_and(AgentTarget::is_session);

        self.live_selected = match highlighted_live_id.as_deref() {
            Some(id) => self
                .live_targets
                .iter()
                .position(|target| target.id == id)
                .map_or_else(|| self.default_live_selected(), |idx| idx + 1),
            None if self.live_selected == 0 => 0,
            None => self.default_live_selected(),
        };
        self.new_selected = highlighted_new_id
            .as_deref()
            .and_then(|id| self.new_targets.iter().position(|target| target.id == id))
            .unwrap_or_else(|| {
                self.new_selected
                    .min(self.new_targets.len().saturating_sub(1))
            });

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
        let new_rows = self.new_targets.len().clamp(3, MAX_VISIBLE_ROWS) as u16;
        let live_height = live_rows + LIVE_CHROME_ROWS + 2;
        let sessions_height = session_rows + SESSIONS_CHROME_ROWS + 2;
        let new_height = new_rows + LIVE_CHROME_ROWS + 2;
        let height = live_height
            .max(sessions_height)
            .max(new_height)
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
            let ranked_new = fuzzy_filter_multi(&self.new_targets, trimmed, |target, visit| {
                visit(&target.status.app);
                if let Some(info) = target.session_info() {
                    visit(&info.summary);
                }
            });
            rows.extend(ranked_new.into_iter().map(SessionRow::NewSession));
        }

        if let Some(pos) = preserve_id.and_then(|id| {
            rows.iter()
                .position(|row| self.session_row_target(*row).is_some_and(|t| t.id == id))
        }) {
            self.session_selected = pos;
        } else if self.session_selected >= rows.len() {
            self.session_selected = rows.len().saturating_sub(1);
        }
        self.filtered_rows = rows;
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            if let Some(&tab) = self
                .tab_hits
                .tab_at(mouse.column, mouse.row)
                .and_then(|idx| AgentPickerTab::ALL.get(idx))
            {
                self.active_tab = tab;
                return true;
            }
            return false;
        }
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
            AgentPickerTab::New => {
                let len = self.new_targets.len();
                if len == 0 {
                    return false;
                }
                self.new_selected = step_index(self.new_selected, delta, len);
                true
            }
        }
    }

    pub fn handle_paste(&mut self, text: &str) -> bool {
        if self.active_tab != AgentPickerTab::Sessions {
            return false;
        }
        let pasted = sanitize_single_line_paste(text);
        if pasted.is_empty() {
            return false;
        }
        self.edit_query(|query| query.push_str(&pasted));
        true
    }

    pub fn handle_input(&mut self, key: KeyEvent) -> Option<ModalResult> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && ctrl) {
            return Some(ModalResult::Dismissed);
        }
        if key.code == KeyCode::Tab {
            self.active_tab = self.active_tab.next();
            return None;
        }
        if key.code == KeyCode::BackTab {
            self.active_tab = self.active_tab.prev();
            return None;
        }

        match self.active_tab {
            AgentPickerTab::Live => self.handle_live_input(key, ctrl, alt),
            AgentPickerTab::Sessions => self.handle_sessions_input(key, ctrl, alt),
            AgentPickerTab::New => self.handle_new_input(key, ctrl, alt),
        }
    }

    fn handle_live_input(&mut self, key: KeyEvent, ctrl: bool, alt: bool) -> Option<ModalResult> {
        if key.code == KeyCode::Enter {
            let target = self
                .live_selected
                .checked_sub(1)
                .and_then(|idx| self.live_targets.get(idx).cloned());
            return Some(ModalResult::AgentSelect { target });
        }
        let len = self.live_targets.len() + 1;
        handle_list_tab_nav(
            &mut self.active_tab,
            &mut self.live_selected,
            len,
            key,
            ctrl,
            alt,
        )
    }

    fn handle_new_input(&mut self, key: KeyEvent, ctrl: bool, alt: bool) -> Option<ModalResult> {
        if key.code == KeyCode::Enter {
            let target = self.new_targets.get(self.new_selected).cloned()?;
            return Some(ModalResult::AgentSelect {
                target: Some(target),
            });
        }
        let len = self.new_targets.len();
        handle_list_tab_nav(
            &mut self.active_tab,
            &mut self.new_selected,
            len,
            key,
            ctrl,
            alt,
        )
    }

    fn edit_query(&mut self, edit: impl FnOnce(&mut String)) {
        edit(&mut self.query);
        self.session_selected = 0;
        self.rebuild_filtered_rows(None);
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
            KeyCode::Enter => {
                let row = *self.filtered_rows.get(self.session_selected)?;
                Some(ModalResult::AgentSelect {
                    target: self.session_row_target(row).cloned(),
                })
            }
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

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let t = theme::get();
        let block = rounded_block("Agents").padding(Padding::new(1, 1, 0, 1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.height < 4 || inner.width == 0 {
            self.tab_hits = TabBarHit::default();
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
                AgentPickerTab::New => Cow::Borrowed("+ New"),
            };
            TabBadge {
                label,
                active: tab == self.active_tab,
                accent: false,
            }
        });
        let (body_area, tab_hits) = render_tab_header(frame, inner, &tabs, t);
        self.tab_hits = tab_hits;

        match self.active_tab {
            AgentPickerTab::Live => self.render_live_tab(frame, body_area, t),
            AgentPickerTab::Sessions => self.render_sessions_tab(frame, body_area, t),
            AgentPickerTab::New => self.render_new_tab(frame, body_area, t),
        }
    }

    fn render_live_tab(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let visible_count = area.height as usize;
        if visible_count == 0 {
            return;
        }
        let total_rows = self.live_targets.len() + 1;
        let (scroll_offset, row_width) = list_viewport(self.live_selected, total_rows, area);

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
    }

    fn render_new_tab(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        let visible_count = area.height as usize;
        if visible_count == 0 {
            return;
        }
        if self.new_targets.is_empty() {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "No supported headless agent harnesses found on PATH.",
                    Style::default().fg(t.ui.text_muted),
                )),
                area,
            );
            return;
        }
        let total_rows = self.new_targets.len();
        let (scroll_offset, row_width) = list_viewport(self.new_selected, total_rows, area);

        let items: Vec<ListItem> = self
            .new_targets
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(visible_count)
            .map(|(row_idx, target)| {
                render_new_session_row(target, row_idx == self.new_selected, row_width, t)
            })
            .collect();

        frame.render_widget(List::new(items), area);
        render_vertical_scrollbar(frame, area, total_rows, visible_count, scroll_offset, t);
    }

    fn render_sessions_list(&self, frame: &mut Frame, list_area: Rect, t: &Theme) {
        let visible_count = list_area.height as usize;
        if visible_count == 0 {
            return;
        }
        if self.filtered_rows.is_empty() {
            let empty = if self.session_targets.is_empty() && self.query.trim().is_empty() {
                if self.new_targets.is_empty() {
                    "No local headless sessions found for this repository."
                } else {
                    "No sessions for this repository yet — press Tab to start a new one."
                }
            } else {
                "No sessions match filter."
            };
            frame.render_widget(
                Paragraph::new(Span::styled(empty, Style::default().fg(t.ui.text_muted))),
                list_area,
            );
            return;
        }

        let (scroll_offset, row_width) =
            list_viewport(self.session_selected, self.filtered_rows.len(), list_area);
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
                let is_active = self.is_attached_session_row(target);
                render_session_row(target, is_active, is_selected, row_width, now, t)
            }
            SessionRow::NewSession(idx) => {
                let target = &self.new_targets[idx];
                render_session_row(target, false, is_selected, row_width, now, t)
            }
        }
    }
}

struct PartitionedTargets {
    live: Vec<AgentTarget>,
    sessions: Vec<AgentTarget>,
    new_sessions: Vec<AgentTarget>,
}

fn partition_targets(candidates: &[AgentTarget]) -> PartitionedTargets {
    let mut live = Vec::new();
    let mut sessions = Vec::new();
    let mut new_sessions = Vec::new();
    for target in candidates {
        if let Some(info) = target.session_info() {
            if info.is_new {
                new_sessions.push(target.clone());
            } else {
                sessions.push(target.clone());
            }
        } else {
            live.push(target.clone());
        }
    }
    PartitionedTargets {
        live,
        sessions,
        new_sessions,
    }
}

fn handle_list_tab_nav(
    active_tab: &mut AgentPickerTab,
    selected: &mut usize,
    len: usize,
    key: KeyEvent,
    ctrl: bool,
    alt: bool,
) -> Option<ModalResult> {
    if ctrl || alt {
        return None;
    }
    match key.code {
        KeyCode::Char('q') => return Some(ModalResult::Dismissed),
        KeyCode::Left | KeyCode::Char('h') => *active_tab = active_tab.prev(),
        KeyCode::Right | KeyCode::Char('l') => *active_tab = active_tab.next(),
        KeyCode::Char('1') => *active_tab = AgentPickerTab::Live,
        KeyCode::Char('2') => *active_tab = AgentPickerTab::Sessions,
        KeyCode::Char('3') => *active_tab = AgentPickerTab::New,
        KeyCode::Down | KeyCode::Char('j') if len > 0 => {
            *selected = step_index(*selected, 1, len);
        }
        KeyCode::Up | KeyCode::Char('k') if len > 0 => {
            *selected = step_index(*selected, -1, len);
        }
        KeyCode::Home | KeyCode::Char('g') => *selected = 0,
        KeyCode::End | KeyCode::Char('G') => *selected = len.saturating_sub(1),
        _ => {}
    }
    None
}

fn list_viewport(selected: usize, total_rows: usize, area: Rect) -> (usize, usize) {
    let visible_count = area.height as usize;
    let scroll_offset = selected.saturating_sub(visible_count.saturating_sub(1));
    let row_width = if total_rows > visible_count {
        area.width.saturating_sub(2) as usize
    } else {
        area.width as usize
    };
    (scroll_offset, row_width)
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

fn render_new_session_row(
    target: &AgentTarget,
    is_selected: bool,
    row_width: usize,
    t: &Theme,
) -> ListItem<'static> {
    let bg = if is_selected {
        t.ui.selection_bg
    } else {
        t.ui.bg
    };
    let app = &target.status.app;
    let prefix = "  + ";
    let prefix_w = str_width(prefix);
    let name = truncate_with_ellipsis(app, row_width.saturating_sub(prefix_w));
    let used = prefix_w + str_width(&name);
    let pad = row_width.saturating_sub(used);
    let prefix_style = if is_selected {
        Style::default().fg(t.ui.accent).bg(bg)
    } else {
        Style::default().fg(t.ui.text_muted).bg(bg)
    };
    ListItem::new(Line::from(vec![
        Span::styled(prefix, prefix_style),
        Span::styled(name, Style::default().fg(t.agent_color(app)).bg(bg).bold()),
        Span::styled(" ".repeat(pad), Style::default().bg(bg)),
    ]))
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
