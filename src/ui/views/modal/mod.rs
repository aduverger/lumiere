pub mod agent;
pub mod compare;
mod global_search;
#[cfg(test)]
mod tests;
pub mod thread;
pub mod threads_list;

use std::borrow::Cow;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, Padding, Paragraph, Scrollbar,
        ScrollbarOrientation, ScrollbarState,
    },
};

use crate::diff::{DiffSide, FileDiff, FileStatus};
use crate::review::agent::AgentTarget;
use crate::review::Thread;
use crate::search::fuzzy_filter_indices;
use crate::ui::editor::AnnotationEditor;
use crate::ui::keybindings::KeyBindSection;
use crate::ui::projection::{ImpactPickerEntry, SliceKey};
use crate::ui::text::{erase_word_backward, sanitize_single_line_paste};
use crate::ui::theme::{self, Theme};
use crate::ui::UiSettings;

pub use agent::AgentPickerState;
pub use compare::{CompareModalInput, CompareModalState};
pub use global_search::GlobalSearchModalState;
pub use thread::ThreadViewState;
pub use threads_list::{ordered_threads_for_tab, ThreadsListState, ThreadsTab};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitPickerMode {
    SendToAgent,
    ExportStdout,
    KeepOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerKind {
    Repository,
    Projection,
    Quit(QuitPickerMode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmAction {
    ExportQueuedOnExit,
    QuitWhileHeadlessWorking,
}

#[derive(Clone)]
pub struct FilePickerItem {
    pub name: String,
    pub file_index: usize,
    pub status: FileStatus,
    pub viewed: bool,
}

pub enum ModalContent {
    Info {
        title: String,
        message: String,
    },
    Confirm {
        action: ConfirmAction,
        title: String,
        message: String,
    },
    Select {
        kind: PickerKind,
        title: String,
        items: Vec<String>,
        selected: usize,
    },
    KeyBindings {
        title: String,
        sections: Vec<KeyBindSection>,
        active_tab: usize,
        scroll: u16,
        tab_hits: TabBarHit,
    },
    FilePicker {
        title: String,
        items: Vec<FilePickerItem>,
        filtered_indices: Vec<usize>,
        query: String,
        selected: usize,
    },
    ImpactPicker {
        title: String,
        items: Vec<ImpactPickerEntry>,
        filtered_indices: Vec<usize>,
        query: String,
        selected: usize,
    },
    Annotations(ThreadsListState),
    ThreadView(ThreadViewState),
    Compare(CompareModalState),
    AgentPicker(AgentPickerState),
    GlobalSearch {
        title: String,
        state: Box<GlobalSearchModalState>,
    },
}

pub struct Modal {
    pub content: ModalContent,
}

#[derive(Clone)]
pub enum ModalResult {
    Dismissed,
    Confirmed(ConfirmAction),
    Selected {
        kind: PickerKind,
        index: usize,
    },
    FileSelected(usize),
    ImpactSliceSelected(SliceKey),
    JumpToLine {
        file_index: usize,
        line_no: usize,
        side: DiffSide,
    },
    AnnotationOpen {
        annotation_id: String,
        tab: ThreadsTab,
    },
    AnnotationJump {
        annotation_id: String,
    },
    AnnotationDelete {
        annotation_id: String,
    },
    AnnotationToggleResolved {
        annotation_id: String,
    },
    AnnotationToggleRead {
        annotation_id: String,
    },
    ThreadReply {
        thread_id: String,
    },
    ThreadToggleResolved {
        thread_id: String,
    },
    ThreadSwitch {
        thread_id: String,
        forward: bool,
    },
    CompareSelect {
        reference: Option<crate::vcs::CommitReference>,
    },
    CompareCommit {
        index: Option<usize>,
    },
    AgentSelect {
        target: Option<AgentTarget>,
    },
}

const KEYBINDINGS_GAP: &str = "   ";
const KEYBINDINGS_CHROME_ROWS: u16 = 4;

fn keybindings_key_width(sections: &[KeyBindSection]) -> usize {
    sections
        .iter()
        .flat_map(|section| section.bindings.iter())
        .map(|bind| bind.key.chars().count())
        .max()
        .unwrap_or(0)
}

fn keybindings_max_rows(sections: &[KeyBindSection]) -> u16 {
    sections
        .iter()
        .map(|section| section.bindings.len() as u16)
        .max()
        .unwrap_or(0)
}

fn keybindings_tab_bar_width(sections: &[KeyBindSection]) -> usize {
    let tabs_width: usize = sections
        .iter()
        .map(|section| section.title.chars().count() + 2)
        .sum();
    let gaps = sections.len().saturating_sub(1);
    tabs_width + gaps
}

pub(super) fn rounded_block(title: &str) -> Block<'static> {
    let t = theme::get();
    Block::default()
        .title(format!(" {title} "))
        .title_style(Style::default().fg(t.ui.accent).bold())
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.ui.border))
        .style(Style::default().bg(t.ui.bg))
}

pub(super) struct TabBadge<'a> {
    pub label: Cow<'a, str>,
    pub active: bool,
    pub accent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabStep {
    Next,
    Prev,
}

pub(super) fn tab_step_for_key(key: KeyEvent) -> Option<TabStep> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Tab => Some(TabStep::Next),
        KeyCode::BackTab => Some(TabStep::Prev),
        KeyCode::Right if !ctrl && !alt => Some(TabStep::Next),
        KeyCode::Left if !ctrl && !alt => Some(TabStep::Prev),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabBarHit {
    y: u16,
    ranges: Vec<(u16, u16)>,
}

impl TabBarHit {
    pub(super) fn tab_at(&self, column: u16, row: u16) -> Option<usize> {
        if row != self.y {
            return None;
        }
        self.ranges
            .iter()
            .position(|&(start, end)| column >= start && column < end)
    }
}

pub(super) fn render_tab_header(
    frame: &mut Frame,
    inner: Rect,
    tabs: &[TabBadge<'_>],
    t: &Theme,
) -> (Rect, TabBarHit) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    let mut tab_spans: Vec<Span<'static>> = Vec::with_capacity(tabs.len() * 2);
    let mut ranges = Vec::with_capacity(tabs.len());
    let mut x = chunks[0].x;
    let right_edge = chunks[0].right();
    for (idx, tab) in tabs.iter().enumerate() {
        if idx > 0 {
            tab_spans.push(Span::raw(" "));
            x = x.saturating_add(1);
        }
        let style = if tab.active {
            Style::default()
                .fg(t.ui.text_primary)
                .bg(t.ui.selection_bg)
                .bold()
        } else if tab.accent {
            Style::default().fg(t.ui.accent_muted)
        } else {
            Style::default().fg(t.ui.text_muted)
        };
        let span = Span::styled(format!(" {} ", tab.label), style);
        let w = span.width() as u16;
        let end = x.saturating_add(w).min(right_edge);
        ranges.push((x.min(right_edge), end));
        x = x.saturating_add(w);
        tab_spans.push(span);
    }
    frame.render_widget(Paragraph::new(Line::from(tab_spans)), chunks[0]);

    let rule = Paragraph::new(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(t.ui.border),
    ));
    frame.render_widget(rule, chunks[1]);

    (
        chunks[3],
        TabBarHit {
            y: chunks[0].y,
            ranges,
        },
    )
}

pub(super) fn render_vertical_scrollbar(
    frame: &mut Frame,
    area: Rect,
    content_len: usize,
    visible_len: usize,
    position: usize,
    t: &Theme,
) {
    if content_len <= visible_len {
        return;
    }
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(None)
        .thumb_symbol("┃")
        .thumb_style(Style::default().fg(t.ui.text_muted));
    let mut state = ScrollbarState::new(content_len.saturating_sub(visible_len)).position(position);
    frame.render_stateful_widget(scrollbar, area, &mut state);
}

pub(super) struct QueryInputStyle<'a> {
    pub prompt: &'a str,
    pub placeholder: Option<&'a str>,
    pub cursor: &'a str,
    pub cursor_color: Color,
}

pub(super) fn render_query_input(
    frame: &mut Frame,
    area: Rect,
    query: &str,
    style: &QueryInputStyle<'_>,
    t: &Theme,
) {
    let mut spans = vec![Span::styled(
        style.prompt,
        Style::default().fg(t.ui.accent).bold(),
    )];
    if query.is_empty() {
        if let Some(placeholder) = style.placeholder {
            spans.push(Span::styled(
                placeholder,
                Style::default().fg(t.ui.text_muted),
            ));
        } else {
            spans.push(Span::styled(
                style.cursor,
                Style::default().fg(style.cursor_color),
            ));
        }
    } else {
        spans.push(Span::styled(query, Style::default().fg(t.ui.text_primary)));
        spans.push(Span::styled(
            style.cursor,
            Style::default().fg(style.cursor_color),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn dim_backdrop(frame: &mut Frame, area: Rect) {
    let t = theme::get();
    let buf = frame.buffer_mut();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut(Position::new(x, y)) {
                cell.set_fg(t.ui.text_muted);
                cell.set_bg(t.ui.bg);
                cell.modifier = Modifier::DIM;
            }
        }
    }
}

impl Modal {
    pub fn info(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            content: ModalContent::Info {
                title: title.into(),
                message: message.into(),
            },
        }
    }

    pub fn confirm(
        action: ConfirmAction,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            content: ModalContent::Confirm {
                action,
                title: title.into(),
                message: message.into(),
            },
        }
    }

    pub fn select(
        kind: PickerKind,
        title: impl Into<String>,
        items: Vec<String>,
        selected: usize,
    ) -> Self {
        Self {
            content: ModalContent::Select {
                kind,
                title: title.into(),
                items,
                selected,
            },
        }
    }

    pub fn keybindings(
        title: impl Into<String>,
        sections: Vec<KeyBindSection>,
        initial_tab: usize,
    ) -> Self {
        let active_tab = initial_tab.min(sections.len().saturating_sub(1));
        Self {
            content: ModalContent::KeyBindings {
                title: title.into(),
                sections,
                active_tab,
                scroll: 0,
                tab_hits: TabBarHit::default(),
            },
        }
    }

    pub fn file_picker(title: impl Into<String>, items: Vec<FilePickerItem>) -> Self {
        let filtered_indices = (0..items.len()).collect();
        Self {
            content: ModalContent::FilePicker {
                title: title.into(),
                items,
                filtered_indices,
                query: String::new(),
                selected: 0,
            },
        }
    }

    pub(crate) fn impact_picker(title: impl Into<String>, items: Vec<ImpactPickerEntry>) -> Self {
        let filtered_indices = (0..items.len()).collect();
        Self {
            content: ModalContent::ImpactPicker {
                title: title.into(),
                items,
                filtered_indices,
                query: String::new(),
                selected: 0,
            },
        }
    }

    pub fn global_search(title: impl Into<String>, state: GlobalSearchModalState) -> Self {
        Self {
            content: ModalContent::GlobalSearch {
                title: title.into(),
                state: Box::new(state),
            },
        }
    }

    pub fn annotations(active_tab: ThreadsTab, selected_id: Option<String>) -> Self {
        Self {
            content: ModalContent::Annotations(ThreadsListState::new(active_tab, selected_id)),
        }
    }

    pub fn thread_view(
        thread_id: String,
        tab_width: usize,
        ui_settings: &UiSettings,
        return_to_tab: Option<ThreadsTab>,
    ) -> Self {
        Self {
            content: ModalContent::ThreadView(ThreadViewState::new(
                thread_id,
                tab_width,
                ui_settings,
                return_to_tab,
            )),
        }
    }

    pub fn compare(input: CompareModalInput<'_>) -> Self {
        Self {
            content: ModalContent::Compare(CompareModalState::new(input)),
        }
    }

    pub fn agent_picker(candidates: &[AgentTarget], attached: Option<&AgentTarget>) -> Self {
        Self {
            content: ModalContent::AgentPicker(AgentPickerState::new(candidates, attached)),
        }
    }

    pub fn update_agent_picker(
        &mut self,
        candidates: &[AgentTarget],
        attached: Option<&AgentTarget>,
    ) -> bool {
        if let ModalContent::AgentPicker(state) = &mut self.content {
            state.update_candidates(candidates, attached);
            true
        } else {
            false
        }
    }

    pub fn set_compare_error(&mut self, error: String) {
        if let ModalContent::Compare(state) = &mut self.content {
            state.set_error(error);
        }
    }

    #[must_use]
    pub fn with_unread_queue(mut self, queue: Vec<String>) -> Self {
        if let ModalContent::ThreadView(view) = &mut self.content {
            view.unread_queue = queue;
        }
        self
    }

    pub fn is_thread_view(&self) -> bool {
        matches!(self.content, ModalContent::ThreadView(_))
    }

    pub fn pin_thread_to_bottom(&mut self) {
        if let ModalContent::ThreadView(view) = &mut self.content {
            view.pinned_to_bottom = true;
        }
    }

    pub fn editor_rect(&self) -> Option<Rect> {
        match &self.content {
            ModalContent::ThreadView(view) => view.last_editor_rect,
            _ => None,
        }
    }

    pub fn thread_reply_hit(&self, column: u16, row: u16) -> Option<&str> {
        match &self.content {
            ModalContent::ThreadView(view) if view.reply_box_contains(column, row) => {
                Some(view.thread_id.as_str())
            }
            _ => None,
        }
    }

    fn modal_dimensions(&self, area: Rect, threads: &[Thread]) -> (u16, u16) {
        match &self.content {
            ModalContent::Info { message, .. } => {
                let width = 80.min(area.width.saturating_sub(4));
                let lines = message.lines().count() as u16;
                let height = (lines + 4).min(area.height * 80 / 100).max(5);
                (width, height)
            }
            ModalContent::Confirm { message, .. } => {
                let width = 80.min(area.width.saturating_sub(4));
                let lines = message.lines().count() as u16;
                let height = (lines + 5).min(area.height * 80 / 100).max(6);
                (width, height)
            }
            ModalContent::Select { items, .. } => {
                let width = 80.min(area.width.saturating_sub(4));
                let height = (items.len() as u16 + 4).min(area.height * 80 / 100).max(5);
                (width, height)
            }
            ModalContent::KeyBindings { sections, .. } => {
                let widest_row = sections
                    .iter()
                    .flat_map(|section| section.bindings.iter())
                    .map(|bind| bind.description.chars().count())
                    .max()
                    .unwrap_or(0)
                    + keybindings_key_width(sections)
                    + KEYBINDINGS_GAP.len()
                    + 2;
                let min_chrome_width = keybindings_tab_bar_width(sections).max(48);
                let width =
                    (widest_row.max(min_chrome_width) as u16 + 4).min(area.width.saturating_sub(4));
                let height = keybindings_modal_height(area.height, sections);
                (width, height)
            }
            ModalContent::FilePicker {
                filtered_indices, ..
            }
            | ModalContent::ImpactPicker {
                filtered_indices, ..
            } => {
                let width = 80.min(area.width.saturating_sub(4));
                let items_count = filtered_indices.len().min(15) as u16;
                let height = (items_count + 5).min(area.height * 80 / 100).max(8);
                (width, height)
            }
            ModalContent::Annotations(_) => ThreadsListState::modal_dimensions(area, threads),
            ModalContent::ThreadView(_) => {
                let width = (area.width * 85 / 100)
                    .max(50)
                    .min(area.width.saturating_sub(4));
                let height = (area.height * 85 / 100)
                    .max(12)
                    .min(area.height.saturating_sub(2));
                (width, height)
            }
            ModalContent::Compare(state) => state.modal_dimensions(area),
            ModalContent::AgentPicker(state) => state.modal_dimensions(area),
            ModalContent::GlobalSearch { .. } => (area.width, area.height),
        }
    }

    pub fn render(
        &mut self,
        frame: &mut Frame,
        file_diffs: &[FileDiff],
        threads: &[Thread],
        editor: Option<&AnnotationEditor>,
    ) {
        let area = frame.area();

        if let ModalContent::GlobalSearch { title, state } = &mut self.content {
            frame.render_widget(Clear, area);
            state.render(frame, area, title, file_diffs);
            return;
        }

        let (modal_width, modal_height) = self.modal_dimensions(area, threads);

        let modal_x = area.width.saturating_sub(modal_width) / 2;
        let modal_y = area.height.saturating_sub(modal_height) / 2;
        let modal_area = Rect::new(modal_x, modal_y, modal_width, modal_height);

        dim_backdrop(frame, area);
        frame.render_widget(Clear, modal_area);

        match &mut self.content {
            ModalContent::Info { title, message } => {
                render_info(frame, modal_area, title, message);
            }
            ModalContent::Confirm { title, message, .. } => {
                render_confirm(frame, modal_area, title, message);
            }
            ModalContent::Select {
                title,
                items,
                selected,
                ..
            } => {
                render_select(frame, modal_area, title, items, *selected);
            }
            ModalContent::KeyBindings {
                title,
                sections,
                active_tab,
                scroll,
                tab_hits,
            } => {
                *tab_hits =
                    render_keybindings(frame, modal_area, title, sections, *active_tab, *scroll);
            }
            ModalContent::FilePicker {
                title,
                items,
                filtered_indices,
                query,
                selected,
            } => {
                render_file_picker(
                    frame,
                    modal_area,
                    title,
                    items,
                    filtered_indices,
                    query,
                    *selected,
                );
            }
            ModalContent::ImpactPicker {
                title,
                items,
                filtered_indices,
                query,
                selected,
            } => {
                render_impact_picker(
                    frame,
                    modal_area,
                    title,
                    items,
                    filtered_indices,
                    query,
                    *selected,
                );
            }
            ModalContent::Annotations(list) => {
                list.render(frame, modal_area, threads);
            }
            ModalContent::ThreadView(view) => {
                if let Some(thread) = threads.iter().find(|t| t.id == view.thread_id) {
                    view.render(frame, modal_area, thread, editor);
                } else {
                    view.clear_layout_cache();
                }
            }
            ModalContent::Compare(state) => state.render(frame, modal_area),
            ModalContent::AgentPicker(state) => state.render(frame, modal_area),
            ModalContent::GlobalSearch { .. } => {}
        }
    }

    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        terminal_width: u16,
        terminal_height: u16,
    ) -> bool {
        match &mut self.content {
            ModalContent::KeyBindings {
                sections,
                active_tab,
                scroll,
                tab_hits,
                ..
            } => handle_keybindings_mouse(
                mouse,
                terminal_height,
                sections,
                active_tab,
                scroll,
                tab_hits,
            ),
            ModalContent::Annotations(list) => list.handle_mouse(mouse),
            ModalContent::ThreadView(view) => view.handle_mouse(mouse),
            ModalContent::Compare(state) => state.handle_mouse(mouse),
            ModalContent::AgentPicker(state) => state.handle_mouse(mouse),
            ModalContent::GlobalSearch { state, .. } => {
                state.handle_mouse(mouse, terminal_width, terminal_height)
            }
            _ => false,
        }
    }

    pub fn handle_input(
        &mut self,
        key: KeyEvent,
        terminal_height: u16,
        threads: &[Thread],
    ) -> Option<ModalResult> {
        if !matches!(
            self.content,
            ModalContent::FilePicker { .. }
                | ModalContent::ImpactPicker { .. }
                | ModalContent::GlobalSearch { .. }
                | ModalContent::Compare(_)
                | ModalContent::AgentPicker(_)
        ) && (key.code == KeyCode::Esc
            || key.code == KeyCode::Char('q')
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)))
        {
            return Some(ModalResult::Dismissed);
        }

        match &mut self.content {
            ModalContent::Info { .. } => {
                (key.code == KeyCode::Enter).then_some(ModalResult::Dismissed)
            }
            ModalContent::Confirm { action, .. } => {
                (key.code == KeyCode::Enter).then_some(ModalResult::Confirmed(*action))
            }
            ModalContent::Select {
                kind,
                items,
                selected,
                ..
            } => handle_select_input(key, *kind, items.len(), selected),
            ModalContent::KeyBindings {
                sections,
                active_tab,
                scroll,
                ..
            } => handle_keybindings_input(key, terminal_height, sections, active_tab, scroll),
            ModalContent::FilePicker {
                items,
                filtered_indices,
                query,
                selected,
                ..
            } => handle_file_picker_input(key, items, filtered_indices, query, selected),
            ModalContent::ImpactPicker {
                items,
                filtered_indices,
                query,
                selected,
                ..
            } => handle_impact_picker_input(key, items, filtered_indices, query, selected),
            ModalContent::Annotations(list) => list.handle_input(key, threads),
            ModalContent::ThreadView(view) => {
                view.handle_input(key, threads.iter().find(|t| t.id == view.thread_id))
            }
            ModalContent::Compare(state) => state.handle_input(key),
            ModalContent::AgentPicker(state) => state.handle_input(key),
            ModalContent::GlobalSearch { state, .. } => state.handle_input(key, terminal_height),
        }
    }

    pub fn handle_paste(&mut self, text: &str) -> bool {
        let pasted = sanitize_single_line_paste(text);
        if pasted.is_empty() {
            return false;
        }
        match &mut self.content {
            ModalContent::FilePicker {
                items,
                filtered_indices,
                query,
                selected,
                ..
            } => {
                query.push_str(&pasted);
                update_filtered_indices(items, query, filtered_indices, selected);
                true
            }
            ModalContent::ImpactPicker {
                items,
                filtered_indices,
                query,
                selected,
                ..
            } => {
                query.push_str(&pasted);
                *filtered_indices =
                    fuzzy_filter_indices(items, query, |item| item.search_text.as_str());
                *selected = 0;
                true
            }
            ModalContent::GlobalSearch { state, .. } => {
                state.append_query(&pasted);
                true
            }
            ModalContent::Compare(state) => state.append_query(&pasted),
            ModalContent::AgentPicker(state) => state.append_query(&pasted),
            _ => false,
        }
    }
}

fn handle_select_input(
    key: KeyEvent,
    kind: PickerKind,
    item_count: usize,
    selected: &mut usize,
) -> Option<ModalResult> {
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
            if *selected < item_count.saturating_sub(1) {
                *selected += 1;
            }
            None
        }
        KeyCode::Up | KeyCode::Char('k') => {
            *selected = selected.saturating_sub(1);
            None
        }
        KeyCode::Enter => Some(ModalResult::Selected {
            kind,
            index: *selected,
        }),
        _ => None,
    }
}

fn handle_keybindings_mouse(
    mouse: MouseEvent,
    terminal_height: u16,
    sections: &[KeyBindSection],
    active_tab: &mut usize,
    scroll: &mut u16,
    tab_hits: &TabBarHit,
) -> bool {
    let active_height = sections
        .get(*active_tab)
        .map_or(0, |section| section.bindings.len() as u16);
    let visible_height = calculate_keybindings_visible_height(terminal_height, sections);
    let max_scroll = active_height.saturating_sub(visible_height);
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            let Some(idx) = tab_hits.tab_at(mouse.column, mouse.row) else {
                return false;
            };
            if idx < sections.len() && idx != *active_tab {
                *active_tab = idx;
                *scroll = 0;
            }
            true
        }
        MouseEventKind::ScrollDown => {
            *scroll = (*scroll + 3).min(max_scroll);
            true
        }
        MouseEventKind::ScrollUp => {
            *scroll = scroll.saturating_sub(3);
            true
        }
        _ => false,
    }
}

fn handle_keybindings_input(
    key: KeyEvent,
    terminal_height: u16,
    sections: &[KeyBindSection],
    active_tab: &mut usize,
    scroll: &mut u16,
) -> Option<ModalResult> {
    let tab_count = sections.len();
    let active_height = sections
        .get(*active_tab)
        .map_or(0, |section| section.bindings.len() as u16);
    let visible_height = calculate_keybindings_visible_height(terminal_height, sections);
    let max_scroll = active_height.saturating_sub(visible_height);
    let half_page = (visible_height / 2).max(1);
    let full_page = visible_height.saturating_sub(2).max(1);

    match key.code {
        KeyCode::Enter | KeyCode::Char('?') => Some(ModalResult::Dismissed),
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') if tab_count > 0 => {
            *active_tab = (*active_tab + 1) % tab_count;
            *scroll = 0;
            None
        }
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') if tab_count > 0 => {
            *active_tab = (*active_tab + tab_count - 1) % tab_count;
            *scroll = 0;
            None
        }
        KeyCode::Char(c @ '1'..='9') => {
            let idx = (c as usize) - ('1' as usize);
            if idx < tab_count {
                *active_tab = idx;
                *scroll = 0;
            }
            None
        }
        KeyCode::Down | KeyCode::Char('j') => {
            *scroll = (*scroll + 1).min(max_scroll);
            None
        }
        KeyCode::Up | KeyCode::Char('k') => {
            *scroll = scroll.saturating_sub(1);
            None
        }
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *scroll = (*scroll + half_page).min(max_scroll);
            None
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *scroll = scroll.saturating_sub(half_page);
            None
        }
        KeyCode::PageDown => {
            *scroll = (*scroll + full_page).min(max_scroll);
            None
        }
        KeyCode::PageUp => {
            *scroll = scroll.saturating_sub(full_page);
            None
        }
        KeyCode::Home | KeyCode::Char('g') => {
            *scroll = 0;
            None
        }
        KeyCode::End | KeyCode::Char('G') => {
            *scroll = max_scroll;
            None
        }
        _ => None,
    }
}

fn handle_file_picker_input(
    key: KeyEvent,
    items: &[FilePickerItem],
    filtered_indices: &mut Vec<usize>,
    query: &mut String,
    selected: &mut usize,
) -> Option<ModalResult> {
    match key.code {
        KeyCode::Esc => Some(ModalResult::Dismissed),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(ModalResult::Dismissed)
        }
        KeyCode::Down | KeyCode::Char('j')
            if key.modifiers.contains(KeyModifiers::CONTROL) || key.code == KeyCode::Down =>
        {
            if *selected < filtered_indices.len().saturating_sub(1) {
                *selected += 1;
            }
            None
        }
        KeyCode::Up | KeyCode::Char('k')
            if key.modifiers.contains(KeyModifiers::CONTROL) || key.code == KeyCode::Up =>
        {
            *selected = selected.saturating_sub(1);
            None
        }
        KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            if *selected < filtered_indices.len().saturating_sub(1) {
                *selected += 1;
            }
            None
        }
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *selected = selected.saturating_sub(1);
            None
        }
        KeyCode::Enter => {
            if let Some(&file_idx) = filtered_indices.get(*selected) {
                Some(ModalResult::FileSelected(items[file_idx].file_index))
            } else {
                Some(ModalResult::Dismissed)
            }
        }
        KeyCode::Backspace if key.modifiers.contains(KeyModifiers::ALT) => {
            erase_word_backward(query);
            update_filtered_indices(items, query, filtered_indices, selected);
            None
        }
        KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            erase_word_backward(query);
            update_filtered_indices(items, query, filtered_indices, selected);
            None
        }
        KeyCode::Backspace => {
            query.pop();
            update_filtered_indices(items, query, filtered_indices, selected);
            None
        }
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::ALT)
                && !key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            query.push(c);
            update_filtered_indices(items, query, filtered_indices, selected);
            None
        }
        _ => None,
    }
}

fn render_info(frame: &mut Frame, area: Rect, title: &str, message: &str) {
    let t = theme::get();
    let block = rounded_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines: Vec<Line> = message
        .lines()
        .map(|line| Line::from(Span::styled(line, Style::default().fg(t.ui.text_primary))))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_confirm(frame: &mut Frame, area: Rect, title: &str, message: &str) {
    let t = theme::get();
    let block = rounded_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line> = message
        .lines()
        .map(|line| Line::from(Span::styled(line, Style::default().fg(t.ui.text_primary))))
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled("enter", Style::default().fg(t.ui.accent).bold()),
        Span::styled(" confirm  ", Style::default().fg(t.ui.text_muted)),
        Span::styled("esc", Style::default().fg(t.ui.accent).bold()),
        Span::styled(" cancel", Style::default().fg(t.ui.text_muted)),
    ]));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_select(frame: &mut Frame, area: Rect, title: &str, items: &[String], selected: usize) {
    let t = theme::get();
    let block = rounded_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let list_items: Vec<ListItem> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            if i == selected {
                let bg = t.ui.selection_bg;
                let pad = (inner.width as usize).saturating_sub(2 + Span::raw(item).width() + 1);
                ListItem::new(Line::from(vec![
                    Span::styled("▌ ", Style::default().fg(t.ui.accent).bg(bg)),
                    Span::styled(
                        format!("{item} "),
                        Style::default().fg(t.ui.text_primary).bg(bg).bold(),
                    ),
                    Span::styled(" ".repeat(pad), Style::default().bg(bg)),
                ]))
            } else {
                ListItem::new(format!("  {item} ")).style(Style::default().fg(t.ui.text_primary))
            }
        })
        .collect();
    frame.render_widget(List::new(list_items), inner);
}

fn render_keybindings(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    sections: &[KeyBindSection],
    active_tab: usize,
    scroll: u16,
) -> TabBarHit {
    let t = theme::get();
    let block = rounded_block(title).padding(Padding::new(1, 1, 0, 1));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 4 || inner.width == 0 {
        return TabBarHit::default();
    }

    let tabs: Vec<TabBadge<'_>> = sections
        .iter()
        .enumerate()
        .map(|(i, section)| TabBadge {
            label: Cow::Borrowed(section.title),
            active: i == active_tab,
            accent: false,
        })
        .collect();
    let (body_area, tab_hits) = render_tab_header(frame, inner, &tabs, t);

    let key_width = keybindings_key_width(sections);
    let lines: Vec<Line> = sections
        .get(active_tab)
        .map(|section| {
            section
                .bindings
                .iter()
                .map(|bind| {
                    Line::from(vec![
                        Span::raw(" "),
                        Span::styled(
                            format!("{:>key_width$}", bind.key),
                            Style::default().fg(t.ui.accent_muted),
                        ),
                        Span::styled(KEYBINDINGS_GAP, Style::default()),
                        Span::styled(bind.description, Style::default().fg(t.ui.text_primary)),
                    ])
                })
                .collect()
        })
        .unwrap_or_default();

    let content_height = lines.len();
    let content_area = Rect::new(
        body_area.x,
        body_area.y,
        body_area.width.saturating_sub(1),
        body_area.height,
    );
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), content_area);

    render_vertical_scrollbar(
        frame,
        body_area,
        content_height,
        body_area.height as usize,
        scroll as usize,
        t,
    );
    tab_hits
}

fn render_file_picker(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    items: &[FilePickerItem],
    filtered_indices: &[usize],
    query: &str,
    selected: usize,
) {
    let t = theme::get();
    let block = rounded_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    render_query_input(
        frame,
        chunks[0],
        query,
        &QueryInputStyle {
            prompt: "> ",
            placeholder: None,
            cursor: "_",
            cursor_color: t.ui.text_muted,
        },
        t,
    );

    let visible_count = chunks[2].height as usize;
    let scroll_offset = if selected >= visible_count {
        selected - visible_count + 1
    } else {
        0
    };

    let list_items: Vec<ListItem> = filtered_indices
        .iter()
        .enumerate()
        .skip(scroll_offset)
        .take(visible_count)
        .map(|(i, &idx)| {
            let item = &items[idx];
            let is_selected = i == selected;
            let status_color = match item.status {
                FileStatus::Added => t.ui.added,
                FileStatus::Modified => t.ui.modified,
                FileStatus::Deleted => t.ui.deleted,
            };
            let viewed_char = if item.viewed { "✓" } else { " " };
            let row_bg = is_selected.then_some(t.ui.selection_bg);
            let with_bg = |s: Style| row_bg.map_or(s, |bg| s.bg(bg));
            let name_style = if is_selected {
                with_bg(Style::default().fg(t.ui.text_primary).bold())
            } else {
                Style::default().fg(t.ui.text_primary)
            };
            let mut spans = vec![
                if is_selected {
                    Span::styled("▌", with_bg(Style::default().fg(t.ui.accent)))
                } else {
                    Span::raw(" ")
                },
                Span::styled(
                    format!("{viewed_char} "),
                    with_bg(Style::default().fg(t.ui.added)),
                ),
                Span::styled(
                    format!("{} ", item.status.symbol()),
                    with_bg(Style::default().fg(status_color)),
                ),
                Span::styled(item.name.as_str(), name_style),
            ];
            if let Some(bg) = row_bg {
                let pad =
                    (chunks[2].width as usize).saturating_sub(5 + Span::raw(&item.name).width());
                if pad > 0 {
                    spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
                }
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    frame.render_widget(List::new(list_items), chunks[2]);
}

fn update_filtered_indices(
    items: &[FilePickerItem],
    query: &str,
    filtered_indices: &mut Vec<usize>,
    selected: &mut usize,
) {
    *filtered_indices = fuzzy_filter_indices(items, query, |item| item.name.as_str());
    *selected = 0;
}

fn handle_impact_picker_input(
    key: KeyEvent,
    items: &[ImpactPickerEntry],
    filtered_indices: &mut Vec<usize>,
    query: &mut String,
    selected: &mut usize,
) -> Option<ModalResult> {
    match key.code {
        KeyCode::Esc => Some(ModalResult::Dismissed),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            Some(ModalResult::Dismissed)
        }
        KeyCode::Down | KeyCode::Char('j')
            if key.modifiers.contains(KeyModifiers::CONTROL) || key.code == KeyCode::Down =>
        {
            if *selected < filtered_indices.len().saturating_sub(1) {
                *selected += 1;
            }
            None
        }
        KeyCode::Up | KeyCode::Char('k')
            if key.modifiers.contains(KeyModifiers::CONTROL) || key.code == KeyCode::Up =>
        {
            *selected = selected.saturating_sub(1);
            None
        }
        KeyCode::Char('n') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            if *selected < filtered_indices.len().saturating_sub(1) {
                *selected += 1;
            }
            None
        }
        KeyCode::Char('p') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            *selected = selected.saturating_sub(1);
            None
        }
        KeyCode::Enter => {
            if let Some(&idx) = filtered_indices.get(*selected) {
                let entry = &items[idx];
                Some(ModalResult::ImpactSliceSelected((
                    entry.tier,
                    entry.path.clone(),
                )))
            } else {
                Some(ModalResult::Dismissed)
            }
        }
        KeyCode::Backspace if key.modifiers.contains(KeyModifiers::ALT) => {
            erase_word_backward(query);
            *filtered_indices =
                fuzzy_filter_indices(items, query, |item| item.search_text.as_str());
            *selected = 0;
            None
        }
        KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            erase_word_backward(query);
            *filtered_indices =
                fuzzy_filter_indices(items, query, |item| item.search_text.as_str());
            *selected = 0;
            None
        }
        KeyCode::Backspace => {
            query.pop();
            *filtered_indices =
                fuzzy_filter_indices(items, query, |item| item.search_text.as_str());
            *selected = 0;
            None
        }
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::ALT)
                && !key.modifiers.contains(KeyModifiers::CONTROL) =>
        {
            query.push(c);
            *filtered_indices =
                fuzzy_filter_indices(items, query, |item| item.search_text.as_str());
            *selected = 0;
            None
        }
        _ => None,
    }
}

fn render_impact_picker(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    items: &[ImpactPickerEntry],
    filtered_indices: &[usize],
    query: &str,
    selected: usize,
) {
    let t = theme::get();
    let block = rounded_block(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    render_query_input(
        frame,
        chunks[0],
        query,
        &QueryInputStyle {
            prompt: "> ",
            placeholder: Some("filter files or symbols…"),
            cursor: "_",
            cursor_color: t.ui.text_muted,
        },
        t,
    );

    let visible_count = chunks[2].height as usize;
    let scroll_offset = if selected >= visible_count {
        selected - visible_count + 1
    } else {
        0
    };

    let list_items: Vec<ListItem> = filtered_indices
        .iter()
        .enumerate()
        .skip(scroll_offset)
        .take(visible_count)
        .map(|(i, &idx)| {
            let item = &items[idx];
            let is_selected = i == selected;
            let viewed_char = if item.viewed { "✓" } else { " " };
            let row_bg = is_selected.then_some(t.ui.selection_bg);
            let with_bg = |s: Style| row_bg.map_or(s, |bg| s.bg(bg));
            let label_style = if is_selected {
                with_bg(Style::default().fg(t.ui.text_primary).bold())
            } else {
                Style::default().fg(t.ui.text_primary)
            };
            let mut spans = vec![
                if is_selected {
                    Span::styled("▌", with_bg(Style::default().fg(t.ui.accent)))
                } else {
                    Span::raw(" ")
                },
                Span::styled(
                    format!("{viewed_char} "),
                    with_bg(Style::default().fg(t.ui.added)),
                ),
                Span::styled(item.label.as_str(), label_style),
            ];
            if let Some(bg) = row_bg {
                let pad =
                    (chunks[2].width as usize).saturating_sub(3 + Span::raw(&item.label).width());
                if pad > 0 {
                    spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
                }
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    frame.render_widget(List::new(list_items), chunks[2]);
}

fn keybindings_modal_height(terminal_height: u16, sections: &[KeyBindSection]) -> u16 {
    let max_rows = keybindings_max_rows(sections);
    (max_rows + KEYBINDINGS_CHROME_ROWS + 2)
        .min(terminal_height * 80 / 100)
        .max(9)
        .min(terminal_height)
}

fn calculate_keybindings_visible_height(terminal_height: u16, sections: &[KeyBindSection]) -> u16 {
    keybindings_modal_height(terminal_height, sections).saturating_sub(KEYBINDINGS_CHROME_ROWS + 2)
}
