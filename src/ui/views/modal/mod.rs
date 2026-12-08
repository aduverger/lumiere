mod global_search;
pub mod thread;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::{
    prelude::*,
    widgets::{
        Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Scrollbar,
        ScrollbarOrientation, ScrollbarState,
    },
};

use crate::diff::FileStatus;
use crate::review::Thread;
use crate::search::global::GlobalSearchState;
use crate::search::{erase_word_backward, MatchPanel};
use crate::ui::editor::AnnotationEditor;
use crate::ui::keybindings::KeyBindSection;
use crate::ui::markdown::truncate_with_ellipsis;
use crate::ui::theme;

pub use thread::ThreadViewState;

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
    Annotations {
        title: String,
        items: Vec<String>,
        annotations: Vec<Thread>,
        selected: usize,
    },
    ThreadView(ThreadViewState),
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
    },
    AnnotationJump {
        annotation_id: String,
    },
    AnnotationEdit {
        annotation_id: String,
    },
    AnnotationDelete {
        annotation_id: String,
    },
    AnnotationToggleResolved {
        annotation_id: String,
    },
    AnnotationsToggleResolvedShown {
        selected_id: Option<String>,
    },
    ThreadReply {
        thread_id: String,
    },
    ThreadToggleResolved {
        thread_id: String,
    },
}

const KEYBINDINGS_GAP: &str = "   ";
const KEYBINDINGS_CHROME_ROWS: u16 = 4;

fn keybindings_key_width(sections: &[KeyBindSection]) -> usize {
    sections
        .iter()
        .flat_map(|section| section.bindings.iter())
        .map(|bind| bind.key.len())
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
    tabs_width + gaps + 2
}

fn rounded_block(title: &str, focused_border: bool) -> Block<'static> {
    let t = theme::get();
    let (title_style, border_color) = if focused_border {
        (
            Style::default().fg(t.ui.text_secondary),
            t.ui.border_focused,
        )
    } else {
        (Style::default().fg(t.ui.accent).bold(), t.ui.border)
    };
    Block::default()
        .title(format!(" {title} "))
        .title_style(title_style)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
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

    pub fn annotations(
        title: impl Into<String>,
        items: Vec<String>,
        annotations: Vec<Thread>,
        selected: usize,
    ) -> Self {
        Self {
            content: ModalContent::Annotations {
                title: title.into(),
                items,
                annotations,
                selected,
            },
        }
    }

    pub fn thread_view(thread_id: String, tab_width: usize, return_to_list: bool) -> Self {
        Self {
            content: ModalContent::ThreadView(ThreadViewState::new(
                thread_id,
                tab_width,
                return_to_list,
            )),
        }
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

    pub fn render(&self, frame: &mut Frame, threads: &[Thread], editor: Option<&AnnotationEditor>) {
        let area = frame.area();

        if let ModalContent::GlobalSearch { title, state } = &self.content {
            frame.render_widget(Clear, area);
            global_search::render_global_search(frame, area, title, state);
            return;
        }

        let (modal_width, modal_height) = match &self.content {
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
            ModalContent::Annotations { items, .. } => {
                let width = 100.min(area.width.saturating_sub(4));
                let items_count = items.len().min(12) as u16;
                let height = (items_count + 4).min(area.height * 80 / 100).max(8);
                (width, height)
            }
            ModalContent::ThreadView(_) => {
                let width = (area.width * 85 / 100)
                    .max(50)
                    .min(area.width.saturating_sub(4));
                let height = (area.height * 85 / 100)
                    .max(12)
                    .min(area.height.saturating_sub(2));
                (width, height)
            }
            ModalContent::GlobalSearch { .. } => unreachable!(),
        };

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
            ModalContent::Annotations {
                title,
                items,
                selected,
                ..
            } => {
                render_annotations(frame, modal_area, title, items, *selected);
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
            ModalContent::GlobalSearch { .. } => unreachable!(),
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
            ModalContent::ThreadView(view) => view.handle_mouse(mouse),
            ModalContent::GlobalSearch { state, .. } => global_search::handle_global_search_mouse(
                state,
                mouse,
                terminal_width,
                terminal_height,
            ),
            _ => false,
        }
    }

    pub fn handle_input(&mut self, key: KeyEvent, terminal_height: u16) -> Option<ModalResult> {
        if !matches!(
            self.content,
            ModalContent::FilePicker { .. } | ModalContent::GlobalSearch { .. }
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
            } => match key.code {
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
            },
            ModalContent::KeyBindings {
                sections,
                active_tab,
                scroll,
                ..
            } => {
                let tab_count = sections.len();
                let active_height = sections
                    .get(*active_tab)
                    .map_or(0, |section| section.bindings.len() as u16);
                let visible_height =
                    calculate_keybindings_visible_height(terminal_height, sections);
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
            ModalContent::FilePicker {
                items,
                filtered_indices,
                query,
                selected,
                ..
            } => match key.code {
                KeyCode::Esc => Some(ModalResult::Dismissed),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    Some(ModalResult::Dismissed)
                }
                KeyCode::Down | KeyCode::Char('j')
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        || key.code == KeyCode::Down =>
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
            },
            ModalContent::Annotations {
                items,
                annotations,
                selected,
                ..
            } => {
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
                        annotations
                            .get(*selected)
                            .map(|ann| ModalResult::AnnotationOpen {
                                annotation_id: ann.id.clone(),
                            })
                    }
                    KeyCode::Char('g') => {
                        annotations
                            .get(*selected)
                            .map(|ann| ModalResult::AnnotationJump {
                                annotation_id: ann.id.clone(),
                            })
                    }
                    KeyCode::Char('e') => {
                        annotations
                            .get(*selected)
                            .map(|ann| ModalResult::AnnotationEdit {
                                annotation_id: ann.id.clone(),
                            })
                    }
                    KeyCode::Char('d') => {
                        annotations
                            .get(*selected)
                            .map(|ann| ModalResult::AnnotationDelete {
                                annotation_id: ann.id.clone(),
                            })
                    }
                    KeyCode::Char('x') => annotations.get(*selected).map(|ann| {
                        ModalResult::AnnotationToggleResolved {
                            annotation_id: ann.id.clone(),
                        }
                    }),
                    KeyCode::Char('r') => Some(ModalResult::AnnotationsToggleResolvedShown {
                        selected_id: annotations.get(*selected).map(|ann| ann.id.clone()),
                    }),
                    _ => None,
                }
            }
            ModalContent::ThreadView(view) => view.handle_input(key),
            ModalContent::GlobalSearch { state, .. } => {
                global_search::handle_global_search_input(state, key, terminal_height)
            }
        }
    }
}

fn render_info(frame: &mut Frame, area: Rect, title: &str, message: &str) {
    let t = theme::get();
    let block = rounded_block(title, false);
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
    let block = rounded_block(title, false);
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
    let block = rounded_block(title, false);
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
    let block = rounded_block(title, false);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 3 || inner.width == 0 {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);
    let (tab_area, top_rule, body_area, bottom_rule, footer_area) =
        (chunks[0], chunks[1], chunks[2], chunks[3], chunks[4]);

    let mut tab_spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            tab_spans.push(Span::raw(" "));
        }
        let style = if i == active_tab {
            Style::default()
                .fg(t.ui.accent)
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
    frame.render_widget(rule.clone(), top_rule);
    frame.render_widget(rule, bottom_rule);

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

    let muted = Style::default().fg(t.ui.text_muted);
    let sep = Span::styled("│  ", Style::default().fg(t.ui.border));
    let mut footer_spans = vec![
        Span::styled("tab / h / l", muted),
        Span::styled(" switch  ", muted),
    ];
    if sections.len() > 1 {
        footer_spans.push(sep.clone());
        footer_spans.push(Span::styled(format!("1-{}", sections.len()), muted));
        footer_spans.push(Span::styled(" jump  ", muted));
    }
    footer_spans.push(sep);
    footer_spans.push(Span::styled("esc", muted));
    footer_spans.push(Span::styled(" close", muted));
    frame.render_widget(
        Paragraph::new(Line::from(footer_spans)).alignment(Alignment::Center),
        footer_area,
    );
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
    let block = rounded_block(title, false);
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

fn render_annotations(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    items: &[String],
    selected: usize,
) {
    let t = theme::get();
    let block = rounded_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let (list_area, footer_area) = (chunks[0], chunks[1]);

    let visible_count = list_area.height as usize;
    let scroll_offset = if selected >= visible_count {
        selected - visible_count + 1
    } else {
        0
    };

    let list_items: Vec<ListItem> = items
        .iter()
        .enumerate()
        .skip(scroll_offset)
        .take(visible_count)
        .map(|(i, item)| {
            let is_selected = i == selected;
            let parts: Vec<&str> = item.splitn(3, " | ").collect();
            let location = parts.first().copied().unwrap_or("");
            let preview = parts.get(1).copied().unwrap_or("");
            let time = parts.get(2).copied().unwrap_or("");

            let available_width = list_area.width as usize;
            let time_width = Span::raw(time).width() + 2;
            let content_width = available_width.saturating_sub(time_width + 4);
            let location_max = (content_width * 45 / 100)
                .max(20)
                .min(content_width.saturating_sub(20));
            let preview_max = content_width.saturating_sub(location_max);

            let truncated_location = if location_max > 3 {
                truncate_with_ellipsis(location, location_max)
            } else {
                location.to_string()
            };
            let truncated_preview = if preview_max > 3 {
                truncate_with_ellipsis(preview, preview_max)
            } else {
                preview.to_string()
            };

            let used_width = Span::raw(&truncated_location).width()
                + 2
                + Span::raw(&truncated_preview).width()
                + 1
                + time_width;
            let padding = available_width.saturating_sub(used_width);

            let row_bg = is_selected.then_some(t.ui.selection_bg);
            let with_bg = |s: Style| row_bg.map_or(s, |bg| s.bg(bg));
            let (location_style, preview_style) = if is_selected {
                (
                    with_bg(Style::default().fg(t.ui.text_primary).bold()),
                    with_bg(Style::default().fg(t.ui.text_secondary).italic()),
                )
            } else {
                (
                    Style::default().fg(t.ui.text_secondary),
                    Style::default().fg(t.ui.text_muted).italic(),
                )
            };
            let spans = vec![
                if is_selected {
                    Span::styled("▌", with_bg(Style::default().fg(t.ui.accent)))
                } else {
                    Span::raw(" ")
                },
                Span::styled(format!("{truncated_location} "), location_style),
                Span::styled(format!(" {truncated_preview}"), preview_style),
                Span::styled(" ".repeat(padding), with_bg(Style::default())),
                Span::styled(
                    format!(" {time} "),
                    with_bg(Style::default().fg(t.ui.text_muted)),
                ),
            ];
            ListItem::new(Line::from(spans))
        })
        .collect();

    frame.render_widget(List::new(list_items), list_area);

    let muted = Style::default().fg(t.ui.text_muted);
    let sep = Span::styled("│  ", Style::default().fg(t.ui.border));
    let footer_text = Line::from(vec![
        Span::styled("enter", muted),
        Span::styled(" open  ", muted),
        sep.clone(),
        Span::styled("g", muted),
        Span::styled(" jump  ", muted),
        sep.clone(),
        Span::styled("e", muted),
        Span::styled(" edit/reply  ", muted),
        sep.clone(),
        Span::styled("x", muted),
        Span::styled(" resolve  ", muted),
        sep.clone(),
        Span::styled("r", muted),
        Span::styled(" resolved  ", muted),
        sep,
        Span::styled("d", muted),
        Span::styled(" del", muted),
    ]);
    frame.render_widget(
        Paragraph::new(footer_text).alignment(Alignment::Center),
        footer_area,
    );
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

fn fuzzy_match(text: &str, pattern: &str) -> bool {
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
        .max(8)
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
            .map(|cell| cell.symbol())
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
                    key: "q",
                    description: "Quit",
                }],
            },
            KeyBindSection {
                title: "Threads",
                bindings: vec![
                    KeyBind {
                        key: "{ / } or opt+up/down",
                        description,
                    },
                    KeyBind {
                        key: "i",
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

        help.handle_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 20);
        let threads_screen = drawn_with_editor(&help, &[], None, 120, 20);
        assert!(threads_screen.contains(description));
        assert!(!threads_screen.contains("Quit"));
    }

    #[test]
    fn test_modals_use_standard_jk_navigation_and_thread_full_page_scrolling() {
        let mut select = Modal::select("Pick", vec!["a".into(), "b".into(), "c".into()], 0);
        select.handle_input(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 20);
        assert!(matches!(
            select.content,
            ModalContent::Select { selected: 1, .. }
        ));
        select.handle_input(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 20);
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
        picker.handle_input(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL), 20);
        assert!(matches!(
            picker.content,
            ModalContent::FilePicker { selected: 1, .. }
        ));
        picker.handle_input(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL), 20);
        assert!(matches!(
            picker.content,
            ModalContent::FilePicker { selected: 0, .. }
        ));

        let mut list = Modal::annotations("Threads (2)", vec!["a".into(), "b".into()], vec![], 0);
        list.handle_input(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 20);
        assert!(matches!(
            list.content,
            ModalContent::Annotations { selected: 1, .. }
        ));
        list.handle_input(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 20);
        assert!(matches!(
            list.content,
            ModalContent::Annotations { selected: 0, .. }
        ));

        let gs_lines: String = (1..=40).map(|n| format!("item {n}\n")).collect();
        let gs = GlobalSearchState::build(
            &[crate::diff::FileDiff::from_contents(
                "a.rs".into(),
                String::new(),
                gs_lines,
            )],
            &crate::diff::DiffViewSettings::default(),
        );
        let mut search = Modal::global_search("Search", gs);
        search.handle_input(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE), 24);
        search.handle_input(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL), 24);
        assert!(matches!(
            &search.content,
            ModalContent::GlobalSearch { state, .. } if state.selected == 1
        ));
        search.handle_input(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL), 24);
        assert!(matches!(
            &search.content,
            ModalContent::GlobalSearch { state, .. } if state.selected == 0
        ));
        search.handle_input(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), 24);
        let gs_half = match &search.content {
            ModalContent::GlobalSearch { state, .. } => state.selected,
            _ => unreachable!(),
        };
        search.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24);
        search.handle_input(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), 24);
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
        let mut modal = Modal::thread_view(thread.id.clone(), 4, false);
        drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 24);
        modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24);
        modal.handle_input(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), 24);
        let after_j = match &modal.content {
            ModalContent::ThreadView(v) => v.scroll,
            _ => unreachable!(),
        };
        assert_eq!(after_j, 1);
        modal.handle_input(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE), 24);
        modal.handle_input(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL), 24);
        let after_half = match &modal.content {
            ModalContent::ThreadView(v) => v.scroll,
            _ => unreachable!(),
        };
        modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24);
        modal.handle_input(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE), 24);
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

        let mut modal = Modal::thread_view(thread.id.clone(), 4, false);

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

        modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 20);
        let at_top = drawn_with_editor(&modal, std::slice::from_ref(&thread), None, 90, 20);
        assert!(at_top.contains("let v1 = 1;"));
        assert!(at_top.contains("let v8 = 8;"));
        assert!(!at_top.contains("let v9 = 9;"));
        assert!(at_top.contains("⋯ 2 more anchored lines"));

        modal.handle_input(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE), 20);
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

        assert!(matches!(
            modal.handle_input(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE), 20),
            Some(ModalResult::ThreadReply { ref thread_id }) if thread_id == &thread.id
        ));
        assert!(matches!(
            modal.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20),
            Some(ModalResult::ThreadReply { ref thread_id }) if thread_id == &thread.id
        ));
        assert!(matches!(
            modal.handle_input(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE), 20),
            Some(ModalResult::ThreadToggleResolved { ref thread_id }) if thread_id == &thread.id
        ));
        assert!(matches!(
            modal.handle_input(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE), 20),
            Some(ModalResult::AnnotationJump { ref annotation_id }) if annotation_id == &thread.id
        ));
        assert!(matches!(
            modal.handle_input(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), 20),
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
        let modal = Modal::thread_view(thread.id.clone(), 4, false);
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

        let modal = Modal::thread_view(thread.id.clone(), 4, false);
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

    #[test]
    fn test_threads_list_modal_highlights_selected_row_with_accent_bar_and_preserves_columns() {
        let t = theme::get();
        let items = vec![
            "src/app.rs:L10 [new] | you: first preview | 18:00".to_string(),
            "src/lib.rs:L20 [new] | pi: second preview | 18:05".to_string(),
        ];
        let modal = Modal::annotations("Threads (2)", items, Vec::new(), 0);
        let mut terminal = Terminal::new(TestBackend::new(90, 16)).expect("terminal");
        terminal
            .draw(|frame| modal.render(frame, &[], None))
            .expect("draw");
        let buf = terminal.backend().buffer();

        let (sel_x, sel_y) = (0..16u16)
            .find_map(|y| {
                (0..90u16).find_map(|x| (buf.cell((x, y))?.symbol() == "▌").then_some((x, y)))
            })
            .expect("selected row accent bar");
        let bar = buf.cell((sel_x, sel_y)).unwrap();
        assert_eq!(bar.fg, t.ui.accent);
        assert_eq!(bar.bg, t.ui.selection_bg);

        let loc_cell = buf.cell((sel_x + 1, sel_y)).unwrap();
        assert_eq!(loc_cell.symbol(), "s");
        assert_eq!(loc_cell.fg, t.ui.text_primary);
        assert_eq!(loc_cell.bg, t.ui.selection_bg);

        let unsel_cell = buf.cell((sel_x + 1, sel_y + 1)).unwrap();
        assert_eq!(unsel_cell.symbol(), "s");
        assert_eq!(unsel_cell.fg, t.ui.text_secondary);
        assert_eq!(unsel_cell.bg, t.ui.bg);
    }
}
