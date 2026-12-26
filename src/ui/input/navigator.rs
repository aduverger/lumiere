use ratatui::layout::Rect;

use crate::ui::keybindings::Action;
use crate::ui::state::{FocusedPanel, SidebarItem};
use crate::ui::views::DiffPaneGeometry;
use crate::ui::App;

use super::{clamp_sidebar_h_scroll, ensure_sidebar_visible};

/// Unified `[1]` sidebar navigator input and mouse dispatch.
///
/// Every sidebar-targeting keyboard shortcut (including cross-panel shortcuts like
/// `Space`, `u`, `Ctrl+P`, `{`/`}`, `1`, and `Tab`) and every sidebar mouse interaction
/// routes through this module before `[2]` content-pane handling, ensuring alternate
/// navigators (such as Impact) never leak actions into the inactive file tree.
impl App<'_> {
    pub(super) fn handle_navigator_action(&mut self, action: Action, term_size: Rect) -> bool {
        if self.handle_global_navigator_action(action, term_size) {
            return true;
        }
        if self.state.focused_panel != FocusedPanel::Sidebar {
            return false;
        }
        self.handle_focused_navigator_action(action, term_size)
    }

    fn handle_global_navigator_action(&mut self, action: Action, term_size: Rect) -> bool {
        match action {
            Action::FocusSidebar => self.focus_sidebar_panel(term_size),
            Action::ToggleSidebar => {
                self.state.show_sidebar = !self.state.show_sidebar;
                if !self.state.show_sidebar {
                    self.state.focused_panel = FocusedPanel::DiffView;
                }
                self.sync_after_layout_change(term_size);
            }
            Action::NextFile => self.select_adjacent_file(true, term_size.height),
            Action::PrevFile => self.select_adjacent_file(false, term_size.height),
            Action::ToggleViewed => self.handle_toggle_viewed(term_size),
            Action::ToggleUnviewedOnly => self.toggle_unviewed_only(term_size),
            Action::FilePicker => self.open_file_picker(),
            _ => return false,
        }
        true
    }

    fn handle_focused_navigator_action(&mut self, action: Action, term_size: Rect) -> bool {
        match action {
            Action::ScrollDown => self.step_sidebar_cursor(true, term_size.height),
            Action::ScrollUp => self.step_sidebar_cursor(false, term_size.height),
            Action::ScrollLeft => self.scroll_sidebar_horizontal(false, term_size.width),
            Action::ScrollRight => self.scroll_sidebar_horizontal(true, term_size.width),
            Action::JumpTop => self.jump_sidebar_to_edge(true, term_size.height),
            Action::JumpBottom => self.jump_sidebar_to_edge(false, term_size.height),
            Action::Open => self.open_selected_sidebar_item(term_size.height),
            _ => return false,
        }
        true
    }

    pub(in crate::ui) fn handle_navigator_click(&mut self, row: u16, geometry: &DiffPaneGeometry) {
        let Some(inner) = geometry.sidebar_inner_rect() else {
            return;
        };
        if row < inner.y || row >= inner.y.saturating_add(inner.height) {
            return;
        }
        self.state.clear_selection();
        let clicked_row = (row - inner.y) as usize + self.state.sidebar_scroll;
        let Some(item) = self.state.sidebar_item_at_visible(clicked_row).cloned() else {
            return;
        };
        self.state.sidebar_selected = clicked_row;
        match item {
            SidebarItem::File { file_index, .. } => {
                self.state.focused_panel = FocusedPanel::DiffView;
                self.state.select_file_loaded(file_index, self.backend);
            }
            SidebarItem::Directory { path, .. } => {
                self.state.focused_panel = FocusedPanel::Sidebar;
                self.state.toggle_directory(&path);
                ensure_sidebar_visible(&mut self.state, inner.height as usize);
            }
        }
    }

    pub(in crate::ui) fn handle_navigator_scroll_y(&mut self, scroll_delta: i32) {
        let max_sidebar_scroll = self.state.sidebar_visible_len().saturating_sub(1);
        if scroll_delta > 0 {
            self.state.sidebar_scroll =
                (self.state.sidebar_scroll + scroll_delta as usize).min(max_sidebar_scroll);
        } else {
            self.state.sidebar_scroll = self
                .state
                .sidebar_scroll
                .saturating_sub((-scroll_delta) as usize);
        }
    }

    pub(in crate::ui) fn handle_navigator_scroll_x(&mut self, h_delta: i32, term_width: u16) {
        if h_delta > 0 {
            self.state.sidebar_h_scroll =
                self.state.sidebar_h_scroll.saturating_add(h_delta as u16);
            clamp_sidebar_h_scroll(&mut self.state, term_width);
        } else {
            self.state.sidebar_h_scroll = self
                .state
                .sidebar_h_scroll
                .saturating_sub((-h_delta) as u16);
        }
    }

    fn focus_sidebar_panel(&mut self, term_size: Rect) {
        let was_shown = self.state.show_sidebar;
        self.state.focused_panel = FocusedPanel::Sidebar;
        self.state.show_sidebar = true;
        if !was_shown {
            self.sync_after_layout_change(term_size);
        }
        let on_file = matches!(
            self.state
                .sidebar_item_at_visible(self.state.sidebar_selected),
            Some(SidebarItem::File { .. })
        );
        if !on_file {
            if let Some(idx) =
                self.state.sidebar_visible.iter().position(|idx| {
                    matches!(self.state.sidebar_items[*idx], SidebarItem::File { .. })
                })
            {
                self.state.sidebar_selected = idx;
            }
        }
    }

    fn open_selected_sidebar_item(&mut self, term_height: u16) {
        let Some(item) = self
            .state
            .sidebar_item_at_visible(self.state.sidebar_selected)
            .cloned()
        else {
            return;
        };
        match item {
            SidebarItem::File { file_index, .. } => {
                self.state.select_file_loaded(file_index, self.backend);
                self.state.focused_panel = FocusedPanel::DiffView;
            }
            SidebarItem::Directory { path, .. } => {
                self.state.toggle_directory(&path);
                let sidebar_height = self.sidebar_visible_height(term_height);
                ensure_sidebar_visible(&mut self.state, sidebar_height);
            }
        }
    }

    fn toggle_unviewed_only(&mut self, term_size: Rect) {
        let unviewed_only = !self.state.unviewed_only;
        self.state.set_unviewed_only(unviewed_only);
        let sidebar_height = self.sidebar_visible_height(term_size.height);
        ensure_sidebar_visible(&mut self.state, sidebar_height);
        clamp_sidebar_h_scroll(&mut self.state, term_size.width);
        self.set_notice(if unviewed_only {
            "unviewed files only"
        } else {
            "all files"
        });
    }

    fn step_sidebar_cursor(&mut self, down: bool, term_height: u16) {
        if down {
            if self.state.sidebar_selected + 1 < self.state.sidebar_visible_len() {
                self.state.sidebar_selected += 1;
            }
        } else {
            self.state.sidebar_selected = self.state.sidebar_selected.saturating_sub(1);
        }
        let sidebar_height = self.sidebar_visible_height(term_height);
        ensure_sidebar_visible(&mut self.state, sidebar_height);
    }

    fn scroll_sidebar_horizontal(&mut self, forward: bool, term_width: u16) {
        if forward {
            self.state.sidebar_h_scroll = self.state.sidebar_h_scroll.saturating_add(4);
            clamp_sidebar_h_scroll(&mut self.state, term_width);
        } else {
            self.state.sidebar_h_scroll = self.state.sidebar_h_scroll.saturating_sub(4);
        }
    }

    fn jump_sidebar_to_edge(&mut self, top: bool, term_height: u16) {
        self.state.sidebar_selected = if top {
            0
        } else {
            self.state.sidebar_visible_len().saturating_sub(1)
        };
        let sidebar_height = self.sidebar_visible_height(term_height);
        ensure_sidebar_visible(&mut self.state, sidebar_height);
    }

    fn select_adjacent_file(&mut self, forward: bool, term_height: u16) {
        if self.state.session.file_diffs.is_empty() || self.state.sidebar_visible.is_empty() {
            return;
        }
        let anchor_item_idx = if self
            .state
            .sidebar_visible_index_for_file(self.state.current_file)
            .is_some()
        {
            self.state
                .sidebar_visible
                .get(self.state.sidebar_selected)
                .copied()
        } else {
            self.state
                .sidebar_item_index_for_file(self.state.current_file)
        };
        let Some(anchor_item_idx) = anchor_item_idx else {
            return;
        };
        let visible_files =
            self.state
                .sidebar_visible
                .iter()
                .enumerate()
                .filter_map(
                    |(vis_idx, &item_idx)| match &self.state.sidebar_items[item_idx] {
                        SidebarItem::File { file_index, .. } => {
                            Some((vis_idx, item_idx, *file_index))
                        }
                        SidebarItem::Directory { .. } => None,
                    },
                );
        let found = if forward {
            visible_files
                .filter(|&(_, item_idx, _)| item_idx > anchor_item_idx)
                .map(|(vis_idx, _, file_index)| (vis_idx, file_index))
                .next()
        } else {
            visible_files
                .filter(|&(_, item_idx, _)| item_idx < anchor_item_idx)
                .map(|(vis_idx, _, file_index)| (vis_idx, file_index))
                .next_back()
        };
        if let Some((visible_idx, file_index)) = found {
            self.state.sidebar_selected = visible_idx;
            self.state.select_file_loaded(file_index, self.backend);
            let sidebar_height = self.sidebar_visible_height(term_height);
            ensure_sidebar_visible(&mut self.state, sidebar_height);
        }
    }
}
