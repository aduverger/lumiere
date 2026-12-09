pub mod compare;
mod global_search;
pub mod thread;
pub mod threads_list;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, Padding, Paragraph, Scrollbar,
        ScrollbarOrientation, ScrollbarState,
    },
};

use crate::diff::{DiffViewSettings, FileStatus};
use crate::review::Thread;
use crate::search::global::GlobalSearchState;
use crate::search::{erase_word_backward, MatchPanel};
use crate::ui::editor::AnnotationEditor;
use crate::ui::keybindings::KeyBindSection;
use crate::ui::theme;

pub use compare::{CompareModalInput, CompareModalState, CompareTab};
pub use thread::ThreadViewState;
pub use threads_list::{ordered_threads_for_tab, ThreadsListState, ThreadsTab};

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
        title: String,
        message: String,
    },
    Select {
        title: String,
        items: Vec<String>,
        selected: usize,
    },
    KeyBindings {
        title: String,
        sections: Vec<KeyBindSection>,
        active_tab: usize,
        scroll: u16,
    },
    FilePicker {
        title: String,
        items: Vec<FilePickerItem>,
        filtered_indices: Vec<usize>,
        query: String,
        selected: usize,
    },
    Annotations(ThreadsListState),
    ThreadView(ThreadViewState),
    Compare(CompareModalState),
    GlobalSearch {
        title: String,
        state: Box<GlobalSearchState>,
    },
}

pub struct Modal {
    pub content: ModalContent,
}

#[derive(Clone)]
pub enum ModalResult {
    Dismissed,
    Confirmed,
    Selected(usize, String),
    FileSelected(usize),
    JumpToLine {
        file_index: usize,
        line_no: usize,
        panel: MatchPanel,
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

    pub fn confirm(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            content: ModalContent::Confirm {
                title: title.into(),
                message: message.into(),
            },
        }
    }

    pub fn select(title: impl Into<String>, items: Vec<String>, selected: usize) -> Self {
        Self {
            content: ModalContent::Select {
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

    pub fn global_search(title: impl Into<String>, state: GlobalSearchState) -> Self {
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
        settings: &DiffViewSettings,
        return_to_tab: Option<ThreadsTab>,
    ) -> Self {
        Self {
            content: ModalContent::ThreadView(ThreadViewState::new(
                thread_id,
                settings,
                return_to_tab,
            )),
        }
    }

    pub fn compare(input: CompareModalInput<'_>) -> Self {
        Self {
            content: ModalContent::Compare(CompareModalState::new(input)),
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
            ModalContent::ThreadView(view) => view.last_editor_rect.get(),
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
            ModalContent::GlobalSearch { .. } => (area.width, area.height),
        }
    }

    pub fn render(&self, frame: &mut Frame, threads: &[Thread], editor: Option<&AnnotationEditor>) {
        let area = frame.area();

        if let ModalContent::GlobalSearch { title, state } = &self.content {
            frame.render_widget(Clear, area);
            global_search::render_global_search(frame, area, title, state);
            return;
        }

        let (modal_width, modal_height) = self.modal_dimensions(area, threads);

        let modal_x = area.width.saturating_sub(modal_width) / 2;
        let modal_y = area.height.saturating_sub(modal_height) / 2;
        let modal_area = Rect::new(modal_x, modal_y, modal_width, modal_height);

        dim_backdrop(frame, area);
        frame.render_widget(Clear, modal_area);

        match &self.content {
            ModalContent::Info { title, message } => {
                render_info(frame, modal_area, title, message);
            }
            ModalContent::Confirm { title, message } => {
                render_confirm(frame, modal_area, title, message);
            }
            ModalContent::Select {
                title,
                items,
                selected,
            } => {
                render_select(frame, modal_area, title, items, *selected);
            }
            ModalContent::KeyBindings {
                title,
                sections,
                active_tab,
                scroll,
            } => {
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
            ModalContent::Annotations(list) => {
                list.render(frame, modal_area, threads);
            }
            ModalContent::ThreadView(view) => {
                if let Some(thread) = threads.iter().find(|t| t.id == view.thread_id) {
                    view.render(frame, modal_area, thread, editor);
                } else {
                    view.last_max_scroll.set(0);
                    view.last_visible_height.set(0);
                    view.last_editor_rect.set(None);
                    view.last_reply_box_rect.set(None);
                }
            }
            ModalContent::Compare(state) => state.render(frame, modal_area),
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
                ..
            } => {
                let active_height = sections
                    .get(*active_tab)
                    .map_or(0, |section| section.bindings.len() as u16);
                let visible_height =
                    calculate_keybindings_visible_height(terminal_height, sections);
                let max_scroll = active_height.saturating_sub(visible_height);
                match mouse.kind {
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
            ModalContent::Annotations(list) => list.handle_mouse(mouse),
            ModalContent::ThreadView(view) => view.handle_mouse(mouse),
            ModalContent::Compare(state) => state.handle_mouse(mouse),
            ModalContent::GlobalSearch { state, .. } => global_search::handle_global_search_mouse(
                state,
                mouse,
                terminal_width,
                terminal_height,
            ),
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
                | ModalContent::GlobalSearch { .. }
                | ModalContent::Compare(_)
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
            ModalContent::Confirm { .. } => {
                (key.code == KeyCode::Enter).then_some(ModalResult::Confirmed)
            }
            ModalContent::Select {
                items, selected, ..
            } => handle_select_input(key, items, selected),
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
            ModalContent::Annotations(list) => list.handle_input(key, threads),
            ModalContent::ThreadView(view) => view.handle_input(key),
            ModalContent::Compare(state) => state.handle_input(key),
            ModalContent::GlobalSearch { state, .. } => {
                global_search::handle_global_search_input(state, key, terminal_height)
            }
        }
    }
}

fn handle_select_input(
    key: KeyEvent,
    items: &[String],
    selected: &mut usize,
) -> Option<ModalResult> {
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => {
            if *selected < items.len().saturating_sub(1) {
                *selected += 1;
            }
            None
        }
        KeyCode::Up | KeyCode::Char('k') => {
            *selected = selected.saturating_sub(1);
            None
        }
        KeyCode::Enter => {
            let idx = *selected;
            let value = items.get(idx).cloned().unwrap_or_default();
            Some(ModalResult::Selected(idx, value))
        }
        _ => None,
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
) {
    let t = theme::get();
    let block = rounded_block(title).padding(Padding::new(1, 1, 0, 1));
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
    let (tab_area, top_rule, body_area) = (chunks[0], chunks[1], chunks[3]);

    let mut tab_spans: Vec<Span<'static>> = Vec::with_capacity(sections.len() * 2);
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            tab_spans.push(Span::raw(" "));
        }
        let style = if i == active_tab {
            Style::default()
                .fg(t.ui.text_primary)
                .bg(t.ui.selection_bg)
                .bold()
        } else {
            Style::default().fg(t.ui.text_muted)
        };
        tab_spans.push(Span::styled(format!(" {} ", section.title), style));
    }
    frame.render_widget(Paragraph::new(Line::from(tab_spans)), tab_area);

    let rule = Paragraph::new(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(t.ui.border),
    ));
    frame.render_widget(rule, top_rule);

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

    let content_height = lines.len() as u16;
    let content_area = Rect::new(
        body_area.x,
        body_area.y,
        body_area.width.saturating_sub(1),
        body_area.height,
    );
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), content_area);

    let visible_height = body_area.height;
    if content_height > visible_height {
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .track_style(Style::default().fg(t.ui.border))
            .thumb_symbol("█")
            .thumb_style(Style::default().fg(t.ui.text_muted));
        let mut scrollbar_state =
            ScrollbarState::new(content_height.saturating_sub(visible_height) as usize)
                .position(scroll as usize);
        frame.render_stateful_widget(scrollbar, body_area, &mut scrollbar_state);
    }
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

    let input_line = Line::from(vec![
        Span::styled("> ", Style::default().fg(t.ui.accent).bold()),
        Span::styled(query, Style::default().fg(t.ui.text_primary)),
        Span::styled("_", Style::default().fg(t.ui.text_muted)),
    ]);
    frame.render_widget(Paragraph::new(input_line), chunks[0]);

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
    let query_lower = query.to_lowercase();
    *filtered_indices = items
        .iter()
        .enumerate()
        .filter(|(_, item)| fuzzy_match(&item.name.to_lowercase(), &query_lower))
        .map(|(i, _)| i)
        .collect();
    if *selected >= filtered_indices.len() {
        *selected = filtered_indices.len().saturating_sub(1);
    }
}

pub(super) fn fuzzy_match(text: &str, pattern: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let mut pattern_chars = pattern.chars().peekable();
    for c in text.chars() {
        if pattern_chars.peek() == Some(&c) {
            pattern_chars.next();
        }
        if pattern_chars.peek().is_none() {
            return true;
        }
    }
    pattern_chars.peek().is_none()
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

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::diff::DiffPanelFocus;
    use crate::review::{AnnotationTarget, Comment, CommentState};
    use crate::ui::keybindings::KeyBind;

    fn drawn_with_editor(
        modal: &Modal,
        threads: &[Thread],
        editor: Option<&AnnotationEditor>,
        columns: u16,
        rows: u16,
    ) -> String {
        let mut terminal = Terminal::new(TestBackend::new(columns, rows)).expect("terminal");
        terminal
            .draw(|frame| modal.render(frame, threads, editor))
            .expect("draw");
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(buffer::Cell::symbol)
            .collect::<Vec<_>>()
            .join("")
    }

    #[test]
    fn test_the_help_shows_its_longest_row_in_full_when_the_terminal_has_room() {
        let description = "Comment on the selection, the hunk or the file, or reply to a thread";
        let sections = vec![
            KeyBindSection {
                title: "General",
                bindings: vec![KeyBind {
                    key: "q".to_string(),
                    description: "Quit",
                }],
            },
            KeyBindSection {
                title: "Threads",
                bindings: vec![
                    KeyBind {
                        key: "{ / } or opt+up/down".to_string(),
                        description,
                    },
                    KeyBind {
                        key: "i".to_string(),
                        description: "Reply",
                    },
                ],
            },
        ];
        let mut help = Modal::keybindings("Keybindings", sections, 0);
        let general_screen = drawn_with_editor(&help, &[], None, 120, 20);
        assert!(general_screen.contains("General"));
        assert!(general_screen.contains("Threads"));
        assert!(general_screen.contains("Quit"));
        assert!(!general_screen.contains(description));

        help.handle_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 20, &[]);
        let threads_screen = drawn_with_editor(&help, &[], None, 120, 20);
        assert!(threads_screen.contains(description));
        assert!(!threads_screen.contains("Quit"));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        clippy::cognitive_complexity,
        reason = "exercises j/k navigation across all modal variants"
    )]
    fn test_modals_use_standard_jk_navigation_and_thread_full_page_scrolling() {
        let mut select = Modal::select("Pick", vec!["a".into(), "b".into(), "c".into()], 0);
        select.handle_input(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            20,
            &[],
        );
        assert!(matches!(
            select.content,
            ModalContent::Select { selected: 1, .. }
        ));
        select.handle_input(
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            20,
            &[],
        );
        assert!(matches!(
            select.content,
            ModalContent::Select { selected: 0, .. }
        ));

        let mut picker = Modal::file_picker(
            "Find File",
            vec![
                FilePickerItem {
                    name: "a.rs".into(),
                    file_index: 0,
                    status: FileStatus::Modified,
                    viewed: false,
                },
                FilePickerItem {
                    name: "b.rs".into(),
                    file_index: 1,
                    status: FileStatus::Modified,
                    viewed: false,
                },
            ],
        );
        picker.handle_input(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            20,
            &[],
        );
        assert!(matches!(
            picker.content,
            ModalContent::FilePicker { selected: 1, .. }
        ));
        picker.handle_input(
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
            20,
            &[],
        );
        assert!(matches!(
            picker.content,
            ModalContent::FilePicker { selected: 0, .. }
        ));

        let t1 = Thread::new(
            "src/a.rs".into(),
            AnnotationTarget::File,
            None,
            Comment::human("first".into(), CommentState::Sent),
        );
        let t2 = Thread::new(
            "src/b.rs".into(),
            AnnotationTarget::File,
            None,
            Comment::human("second".into(), CommentState::Sent),
        );
        let list_threads = vec![t1.clone(), t2.clone()];
        let mut list = Modal::annotations(ThreadsTab::Open, None);
        list.handle_input(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            20,
            &list_threads,
        );
        assert!(matches!(
            &list.content,
            ModalContent::Annotations(state) if state.selected_id.as_deref() == Some(t1.id.as_str())
        ));
        list.handle_input(
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            20,
            &list_threads,
        );
        assert!(matches!(
            &list.content,
            ModalContent::Annotations(state) if state.selected_id.as_deref() == Some(t2.id.as_str())
        ));

        let mut gs_lines = String::new();
        for n in 1..=40 {
            use std::fmt::Write;
            let _ = writeln!(gs_lines, "item {n}");
        }
        let gs = GlobalSearchState::build(
            &[crate::diff::FileDiff::from_contents(
                "a.rs".into(),
                String::new(),
                gs_lines,
            )],
            &DiffViewSettings::default(),
        );
        let mut search = Modal::global_search("Search", gs);
        search.handle_input(
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            24,
            &[],
        );
        search.handle_input(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
            24,
            &[],
        );
        assert!(matches!(
            &search.content,
            ModalContent::GlobalSearch { state, .. } if state.selected == 1
        ));
        search.handle_input(
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
            24,
            &[],
        );
        assert!(matches!(
            &search.content,
            ModalContent::GlobalSearch { state, .. } if state.selected == 0
        ));
        search.handle_input(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            24,
            &[],
        );
        let gs_half = match &search.content {
            ModalContent::GlobalSearch { state, .. } => state.selected,
            _ => unreachable!(),
        };
        search.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24, &[]);
        search.handle_input(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            24,
            &[],
        );
        let gs_full = match &search.content {
            ModalContent::GlobalSearch { state, .. } => state.selected,
            _ => unreachable!(),
        };
        assert!(
            gs_full > gs_half,
            "GlobalSearch PageDown ({gs_full}) should exceed Ctrl+d ({gs_half})"
        );

        let mut thread = Thread::new(
            "src/app.rs".into(),
            AnnotationTarget::File,
            None,
            Comment::human(
                (1..=40)
                    .map(|n| format!("row {n}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                CommentState::Sent,
            ),
        );
        thread
            .comments
            .push(Comment::agent("end".into(), "pi".into()));
        let mut modal = Modal::thread_view(thread.id.clone(), &DiffViewSettings::default(), None);
        drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 24);
        modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24, &[]);
        modal.handle_input(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            24,
            &[],
        );
        let after_j = match &modal.content {
            ModalContent::ThreadView(v) => v.scroll,
            _ => unreachable!(),
        };
        assert_eq!(after_j, 1);
        modal.handle_input(
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            24,
            &[],
        );
        modal.handle_input(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            24,
            &[],
        );
        let after_half = match &modal.content {
            ModalContent::ThreadView(v) => v.scroll,
            _ => unreachable!(),
        };
        modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24, &[]);
        modal.handle_input(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            24,
            &[],
        );
        let after_full = match &modal.content {
            ModalContent::ThreadView(v) => v.scroll,
            _ => unreachable!(),
        };
        assert!(
            after_full > after_half,
            "PageDown ({after_full}) should exceed Ctrl+d ({after_half})"
        );
    }

    #[test]
    #[expect(
        clippy::cognitive_complexity,
        reason = "exercises thread modal scrolling and editor docking lifecycle"
    )]
    fn test_thread_view_opens_at_bottom_scrolls_and_docks_editor() {
        let anchor = (1..=10)
            .map(|n| format!("let v{n} = {n};"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut thread = Thread::new(
            "src/app.rs".to_string(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::New,
                start_line: 10,
                end_line: 19,
            },
            Some(anchor),
            Comment::human("comment-01 opening".to_string(), CommentState::Sent),
        );
        for i in 2..=8 {
            thread.comments.push(Comment::agent(
                format!("comment-{i:02} body line\nsecond line {i}"),
                "pi".to_string(),
            ));
        }

        let mut modal = Modal::thread_view(thread.id.clone(), &DiffViewSettings::default(), None);

        let initial = drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 20);
        assert!(initial.contains("src/app.rs:L10-19 [new] · 8 comments"));
        assert!(initial.contains("comment-08 body line"));
        assert!(!initial.contains("comment-01 opening"));
        assert!(initial.contains("Reply... (i / enter)"));
        assert!(modal.editor_rect().is_none());
        let reply_rect = match &modal.content {
            ModalContent::ThreadView(view) => view.last_reply_box_rect.get().expect("reply rect"),
            _ => unreachable!(),
        };
        assert_eq!(
            modal.thread_reply_hit(reply_rect.x + 2, reply_rect.y + 1),
            Some(thread.id.as_str())
        );
        assert_eq!(modal.thread_reply_hit(0, 0), None);

        modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 20, &[]);
        let at_top = drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 20);
        assert!(at_top.contains("let v1 = 1;"));
        assert!(at_top.contains("let v8 = 8;"));
        assert!(!at_top.contains("let v9 = 9;"));
        assert!(at_top.contains("⋯ 2 more anchored lines"));

        modal.handle_input(
            KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE),
            20,
            &[],
        );
        let back_at_bottom = drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 20);
        assert!(back_at_bottom.contains("comment-08 body line"));

        let wheel_up = MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 45,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        assert!(modal.handle_mouse(wheel_up, 90, 20));
        let scrolled_up = drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 20);
        assert!(!scrolled_up.contains("second line 8"));

        let press =
            |m: &mut Modal, code| m.handle_input(KeyEvent::new(code, KeyModifiers::NONE), 20, &[]);
        assert!(
            matches!(press(&mut modal, KeyCode::Char('i')), Some(ModalResult::ThreadReply { ref thread_id }) if thread_id == &thread.id)
        );
        assert!(
            matches!(press(&mut modal, KeyCode::Enter), Some(ModalResult::ThreadReply { ref thread_id }) if thread_id == &thread.id)
        );
        assert!(
            matches!(press(&mut modal, KeyCode::Char('x')), Some(ModalResult::ThreadToggleResolved { ref thread_id }) if thread_id == &thread.id)
        );
        assert!(
            matches!(press(&mut modal, KeyCode::Char('g')), Some(ModalResult::AnnotationJump { ref annotation_id }) if annotation_id == &thread.id)
        );
        assert!(matches!(
            press(&mut modal, KeyCode::Esc),
            Some(ModalResult::Dismissed)
        ));

        thread.comments.push(Comment::human(
            "unsent draft text".to_string(),
            CommentState::Draft,
        ));
        modal.pin_thread_to_bottom();
        let live_reply = drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 24);
        assert!(live_reply.contains("unsent draft text"));
        assert!(live_reply.contains("Continue draft... (i / enter)"));

        thread.comments.last_mut().unwrap().state = CommentState::Queued;
        let queued_reply = drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 24);
        assert!(queued_reply.contains("Edit queued comment... (i / enter)"));

        let editor = AnnotationEditor::for_thread(&thread);
        let with_editor =
            drawn_with_editor(&modal, std::slice::from_ref(&thread), Some(&editor), 90, 24);
        assert!(modal.editor_rect().is_some());
        assert_eq!(
            modal.thread_reply_hit(reply_rect.x + 2, reply_rect.y + 1),
            None
        );
        assert!(with_editor.contains("Enter send"));
        assert!(with_editor.contains("comment-08 body line"));
        assert_eq!(with_editor.matches("unsent draft text").count(), 1);
    }

    #[test]
    fn test_floating_modal_dims_backdrop_and_pads_thread_top() {
        let t = theme::get();
        let thread = Thread::new(
            "src/app.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::human("hello".to_string(), CommentState::Sent),
        );
        let modal = Modal::thread_view(thread.id.clone(), &DiffViewSettings::default(), None);
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                frame.render_widget(
                    Paragraph::new("bg")
                        .style(Style::default().fg(t.ui.added).bg(t.diff.added_bg).bold()),
                    area,
                );
                modal.render(frame, std::slice::from_ref(&thread), None);
            })
            .expect("draw");

        let buf = terminal.backend().buffer();
        let outside = buf.cell((0, 0)).unwrap();
        assert_eq!(outside.fg, t.ui.text_muted);
        assert_eq!(outside.bg, t.ui.bg);
        assert_eq!(outside.modifier, Modifier::DIM);

        let (modal_x, modal_y) = (0..20u16)
            .find_map(|y| {
                (0..80u16).find_map(|x| (buf.cell((x, y))?.symbol() == "╭").then_some((x, y)))
            })
            .expect("modal top-left border");
        let modal_right = (modal_x..80u16)
            .find(|&x| buf.cell((x, modal_y)).is_some_and(|c| c.symbol() == "╮"))
            .expect("modal top-right border");
        let top_pad_row = modal_y + 1;
        for x in (modal_x + 1)..modal_right {
            assert_eq!(buf.cell((x, top_pad_row)).unwrap().symbol(), " ");
        }
    }

    #[test]
    fn test_thread_modal_colors_status_badges_separates_comments_and_pads_horizontally() {
        let t = theme::get();
        let mut thread = Thread::new(
            "src/app.rs".to_string(),
            AnnotationTarget::File,
            None,
            Comment::human("first turn".to_string(), CommentState::Sent),
        );
        thread.outdated = true;
        thread.resolved = true;
        thread
            .comments
            .push(Comment::agent("second turn".to_string(), "pi".to_string()));

        let modal = Modal::thread_view(thread.id.clone(), &DiffViewSettings::default(), None);
        let mut terminal = Terminal::new(TestBackend::new(90, 20)).expect("terminal");
        terminal
            .draw(|frame| modal.render(frame, std::slice::from_ref(&thread), None))
            .expect("draw");
        let buf = terminal.backend().buffer();

        let (modal_x, modal_y) = (0..20u16)
            .find_map(|y| {
                (0..90u16).find_map(|x| (buf.cell((x, y))?.symbol() == "╭").then_some((x, y)))
            })
            .expect("modal top-left");
        let title_row: String = (0..90u16)
            .map(|x| buf.cell((x, modal_y)).unwrap().symbol())
            .collect();
        let col_of = |needle: &str| {
            let byte_offset = title_row.find(needle).expect("badge in title");
            title_row[..byte_offset].chars().count() as u16
        };
        let outdated_x = col_of("outdated");
        let resolved_x = col_of("resolved");
        assert_eq!(buf.cell((outdated_x, modal_y)).unwrap().symbol(), "o");
        assert_eq!(buf.cell((outdated_x, modal_y)).unwrap().fg, t.ui.modified);
        assert_eq!(buf.cell((resolved_x, modal_y)).unwrap().symbol(), "r");
        assert_eq!(buf.cell((resolved_x, modal_y)).unwrap().fg, t.ui.added);

        let rows: Vec<String> = (0..20u16)
            .map(|y| {
                (0..90u16)
                    .map(|x| buf.cell((x, y)).unwrap().symbol())
                    .collect()
            })
            .collect();
        let first_turn_y = rows
            .iter()
            .position(|row| row.contains("first turn"))
            .expect("first turn row") as u16;
        assert_eq!(buf.cell((modal_x + 1, first_turn_y)).unwrap().symbol(), " ");
        assert_eq!(buf.cell((modal_x + 2, first_turn_y)).unwrap().symbol(), " ");
        assert_eq!(buf.cell((modal_x + 3, first_turn_y)).unwrap().symbol(), "f");

        let divider_y = first_turn_y + 1;
        assert_eq!(buf.cell((modal_x + 3, divider_y)).unwrap().symbol(), "─");
        assert_eq!(buf.cell((modal_x + 3, divider_y)).unwrap().fg, t.ui.border);

        let mut narrow = Terminal::new(TestBackend::new(20, 12)).expect("narrow terminal");
        narrow
            .draw(|frame| modal.render(frame, std::slice::from_ref(&thread), None))
            .expect("narrow draw");
    }

    fn sample_inbox_threads() -> Vec<Thread> {
        let mut first = Thread::new(
            "src/ui/mod.rs".to_string(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::New,
                start_line: 10,
                end_line: 14,
            },
            Some("fn render_card()".to_string()),
            Comment::human("Normalize unit conversion?".to_string(), CommentState::Sent),
        );
        first.created_at = 100;
        first.comments[0].created_at = 100;
        let mut reply = Comment::agent(
            "Converted to MWh before summing.".to_string(),
            "agy".to_string(),
        );
        reply.created_at = 300;
        first.add_agent_reply(reply);

        let mut second = Thread::new(
            "src/diff/mod.rs".to_string(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::Old,
                start_line: 4,
                end_line: 4,
            },
            Some("let stale = true;".to_string()),
            Comment::human("Remove old flag".to_string(), CommentState::Sent),
        );
        second.created_at = 200;
        second.comments[0].created_at = 200;

        let mut resolved = Thread::new(
            "a/b/c/manufacturing.py".to_string(),
            AnnotationTarget::File,
            None,
            Comment::human("Done item".to_string(), CommentState::Sent),
        );
        resolved.resolved = true;

        vec![second, first, resolved]
    }

    #[test]
    fn test_threads_inbox_renders_two_line_cards_disambiguated_paths_and_harness_colors() {
        let t = theme::get();
        let threads = sample_inbox_threads();
        let modal = Modal::annotations(ThreadsTab::Open, None);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
        terminal
            .draw(|frame| modal.render(frame, &threads, None))
            .expect("draw");
        let buf = terminal.backend().buffer();
        let screen: String = buf.content.iter().map(buffer::Cell::symbol).collect();

        assert!(screen.contains("Open (2)"));
        assert!(screen.contains("Unread (1)"));
        assert!(screen.contains("Resolved (1)"));
        assert!(screen.contains("Normalize unit conversion?"));
        assert!(screen.contains("ui/mod.rs:L10-14"));
        assert!(!screen.contains("[new]"));
        assert!(screen.contains("2 msgs"));
        assert!(screen.contains("agy: Converted to MWh"));
        assert!(screen.contains("diff/mod.rs:L4 [old]"));
        assert!(screen.contains("let stale = true;"));

        let (sel_x, sel_y) = (0..20u16)
            .find_map(|y| {
                (0..100u16).find_map(|x| (buf.cell((x, y))?.symbol() == "▌").then_some((x, y)))
            })
            .expect("selected card accent bar");
        let bar = buf.cell((sel_x, sel_y)).unwrap();
        assert_eq!(bar.fg, t.ui.accent);
        assert_eq!(bar.bg, t.ui.selection_bg);
        assert_eq!(buf.cell((sel_x - 1, sel_y)).unwrap().symbol(), " ");
        let dot = buf.cell((sel_x + 1, sel_y)).unwrap();
        assert_eq!(dot.symbol(), "●");
        assert_eq!(dot.fg, t.ui.accent);

        assert_eq!(buf.cell((sel_x, sel_y - 1)).unwrap().symbol(), " ");
        let open_tab_cell = buf.cell((sel_x + 1, sel_y - 3)).unwrap();
        assert_eq!(open_tab_cell.symbol(), "O");
        assert_eq!(open_tab_cell.fg, t.ui.text_primary);
        assert_eq!(open_tab_cell.bg, t.ui.selection_bg);

        let bottom_row: String = (0..100u16)
            .map(|x| buf.cell((x, sel_y + 1)).unwrap().symbol())
            .collect();
        let agy_col = bottom_row[..bottom_row.find("agy").expect("agent label")]
            .chars()
            .count() as u16;
        assert_eq!(
            buf.cell((agy_col, sel_y + 1)).unwrap().fg,
            t.agent_color("agy")
        );
    }

    #[test]
    fn test_threads_inbox_tab_filtering_switches_between_unread_and_resolved() {
        let threads = sample_inbox_threads();
        let mut modal = Modal::annotations(ThreadsTab::Open, None);

        modal.handle_input(
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            20,
            &threads,
        );
        let unread_screen = drawn_with_editor(&modal, &threads, None, 100, 20);
        assert!(unread_screen.contains("Normalize unit conversion?"));
        assert!(!unread_screen.contains("Remove old flag"));

        modal.handle_input(
            KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE),
            20,
            &threads,
        );
        let resolved_screen = drawn_with_editor(&modal, &threads, None, 100, 20);
        assert!(resolved_screen.contains("Done item"));
        assert!(resolved_screen.contains("manufacturing.py [file]"));
        assert!(!resolved_screen.contains("a/b/c/"));
    }

    #[test]
    fn test_threads_inbox_mouse_scroll_persists_and_draft_does_not_mask_newer_reply() {
        let mut threads: Vec<Thread> = (0..6)
            .map(|i| {
                let mut t = Thread::new(
                    format!("src/f{i}.rs"),
                    AnnotationTarget::File,
                    None,
                    Comment::human(format!("Topic {i:02}"), CommentState::Sent),
                );
                t.created_at = 100 + i as u64;
                t.comments[0].created_at = 100 + i as u64;
                t
            })
            .collect();

        // Thread 5 has an older trailing draft and a newer unread agent reply inserted before it.
        let mut draft = Comment::human("wip draft".to_string(), CommentState::Draft);
        draft.created_at = 200;
        threads[5].comments.push(draft);
        let mut reply = Comment::agent("fresh answer".to_string(), "pi".to_string());
        reply.created_at = 500;
        threads[5].add_agent_reply(reply);

        let mut modal = Modal::annotations(ThreadsTab::Open, None);
        let initial = drawn_with_editor(&modal, &threads, None, 100, 14);
        assert!(initial.contains("Topic 05"));
        assert!(initial.contains("pi: fresh answer"));
        assert!(!initial.contains("you: wip draft"));
        assert!(!initial.contains("Topic 00"));

        let wheel = |kind| MouseEvent {
            kind,
            column: 50,
            row: 7,
            modifiers: KeyModifiers::NONE,
        };
        for _ in 0..4 {
            assert!(modal.handle_mouse(wheel(MouseEventKind::ScrollDown), 100, 14));
        }
        let scrolled = drawn_with_editor(&modal, &threads, None, 100, 14);
        assert!(scrolled.contains("Topic 00"));
        assert!(!scrolled.contains("Topic 05"));

        // Keyboard navigation resumes following selection back into view.
        modal.handle_input(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            14,
            &threads,
        );
        let after_key = drawn_with_editor(&modal, &threads, None, 100, 14);
        assert!(after_key.contains("Topic 04"));
    }

    fn long_preview_thread(
        line: usize,
        created_at: u64,
        outdated: bool,
        title: &str,
        reply_body: &str,
        reply_at: u64,
    ) -> Thread {
        let mut thread = Thread::new(
            "src/concrete.py".to_string(),
            AnnotationTarget::LineRange {
                panel: DiffPanelFocus::New,
                start_line: line,
                end_line: line,
            },
            None,
            Comment::human(title.to_string(), CommentState::Sent),
        );
        thread.created_at = created_at;
        thread.comments[0].created_at = created_at;
        thread.outdated = outdated;
        let mut reply = Comment::agent(reply_body.to_string(), "agy".to_string());
        reply.created_at = reply_at;
        thread.add_agent_reply(reply);
        thread
    }

    #[test]
    fn test_threads_inbox_caps_titles_aligns_bottom_margin_and_strips_markdown() {
        let threads = vec![
            long_preview_thread(
                33,
                200,
                true,
                "**First** I thought these 3 sub-categories were already defined somewhere as they are the only ones",
                "In EMI-2874, generic `\"crane\"` scenario forms are hardcoded per element and should remain explicit.",
                400,
            ),
            long_preview_thread(
                71,
                100,
                false,
                "Why do we need a `\"crane\"` default here when every caller already provides an explicit fallback value?",
                "We need the `\"crane\"` default for two distinct backwards-compatibility reasons across legacy payloads.",
                300,
            ),
        ];

        let modal = Modal::annotations(ThreadsTab::Open, None);
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("terminal");
        terminal
            .draw(|frame| modal.render(frame, &threads, None))
            .expect("draw");
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..20u16)
            .map(|y| {
                (0..120u16)
                    .map(|x| buf.cell((x, y)).unwrap().symbol())
                    .collect()
            })
            .collect();

        let first_title_y = rows
            .iter()
            .position(|row| row.contains("First I thought these 3 sub-categories"))
            .expect("first card title row");
        let second_title_y = rows
            .iter()
            .position(|row| row.contains("Why do we need a \"crane\" default"))
            .expect("second card title row");

        let screen = rows.join("\n");
        assert!(!screen.contains("**First**"));
        assert!(!screen.contains("`\"crane\"`"));

        let first_top = &rows[first_title_y];
        let first_ellipsis_x = first_top.chars().position(|c| c == '…').expect("title cap");
        let outdated_x = first_top[..first_top.find("outdated").expect("outdated tag")]
            .chars()
            .count();

        let second_ellipsis_x = rows[second_title_y]
            .chars()
            .position(|c| c == '…')
            .expect("second title cap");
        assert_eq!(first_ellipsis_x, second_ellipsis_x);

        let first_bottom_ellipsis_x = rows[first_title_y + 1]
            .chars()
            .position(|c| c == '…')
            .expect("first bottom ellipsis");
        let second_bottom_ellipsis_x = rows[second_title_y + 1]
            .chars()
            .position(|c| c == '…')
            .expect("second bottom ellipsis");
        assert_eq!(first_bottom_ellipsis_x, second_bottom_ellipsis_x);
        assert!(first_ellipsis_x < first_bottom_ellipsis_x);
        assert!(first_bottom_ellipsis_x + 3 < outdated_x);

        let mut narrow = Terminal::new(TestBackend::new(44, 16)).expect("narrow terminal");
        narrow
            .draw(|frame| modal.render(frame, &threads, None))
            .expect("narrow draw");
    }
}
