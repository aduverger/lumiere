use ratatui::layout::Rect;

use crate::ui::keybindings::Action;
use crate::ui::state::{FocusedPanel, SidebarItem};
use crate::ui::views::{DiffPaneGeometry, Modal};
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
            Action::NextFile => {
                if self.is_impact_active() {
                    self.select_adjacent_impact_slice(true, term_size.height);
                } else {
                    self.select_adjacent_file(true, term_size.height);
                }
            }
            Action::PrevFile => {
                if self.is_impact_active() {
                    self.select_adjacent_impact_slice(false, term_size.height);
                } else {
                    self.select_adjacent_file(false, term_size.height);
                }
            }
            Action::ToggleViewed => {
                if self.is_impact_active() {
                    self.toggle_impact_slice_viewed(term_size);
                } else {
                    self.handle_toggle_viewed(term_size);
                }
            }
            Action::ToggleUnviewedOnly => {
                if self.is_impact_active() {
                    self.toggle_impact_unviewed_only(term_size);
                } else {
                    self.toggle_unviewed_only(term_size);
                }
            }
            Action::FilePicker => {
                if self.is_impact_active() {
                    self.open_impact_picker();
                } else {
                    self.open_file_picker();
                }
            }
            _ => return false,
        }
        true
    }

    fn handle_focused_navigator_action(&mut self, action: Action, term_size: Rect) -> bool {
        if self.is_impact_active() {
            return self.handle_focused_impact_navigator_action(action, term_size);
        }
        match action {
            Action::ScrollDown => self.step_sidebar_cursor(true, term_size.height),
            Action::ScrollUp => self.step_sidebar_cursor(false, term_size.height),
            Action::ScrollLeft => self.handle_navigator_scroll_x(-4, term_size.width),
            Action::ScrollRight => self.handle_navigator_scroll_x(4, term_size.width),
            Action::JumpTop => self.jump_sidebar_to_edge(true, term_size.height),
            Action::JumpBottom => self.jump_sidebar_to_edge(false, term_size.height),
            Action::Open => self.open_selected_sidebar_item(term_size.height),
            _ => return false,
        }
        true
    }

    fn handle_focused_impact_navigator_action(&mut self, action: Action, term_size: Rect) -> bool {
        let visible_height = self.sidebar_visible_height(term_size.height);
        match action {
            Action::ScrollDown => {
                if let Some(ref mut proj) = self.projections {
                    proj.navigator.step_cursor(true, visible_height);
                }
            }
            Action::ScrollUp => {
                if let Some(ref mut proj) = self.projections {
                    proj.navigator.step_cursor(false, visible_height);
                }
            }
            Action::ScrollLeft => self.handle_navigator_scroll_x(-4, term_size.width),
            Action::ScrollRight => self.handle_navigator_scroll_x(4, term_size.width),
            Action::JumpTop => {
                if let Some(ref mut proj) = self.projections {
                    proj.navigator.jump_edge(true, visible_height);
                }
            }
            Action::JumpBottom => {
                if let Some(ref mut proj) = self.projections {
                    proj.navigator.jump_edge(false, visible_height);
                }
            }
            Action::Open => self.open_selected_impact_row(visible_height),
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
        if self.is_impact_active() {
            let clicked_row = self.projections.as_ref().map_or(0, |p| p.navigator.scroll)
                + (row - inner.y) as usize;
            self.activate_impact_row(clicked_row, inner.height as usize);
            return;
        }
        let clicked_row = (row - inner.y) as usize + self.state.sidebar_scroll;
        let Some(item) = self.state.sidebar_item_at_visible(clicked_row).cloned() else {
            return;
        };
        self.state.sidebar_selected = clicked_row;
        self.activate_sidebar_item(item, inner.height as usize);
    }

    pub(in crate::ui) fn handle_navigator_scroll_y(&mut self, scroll_delta: i32) {
        if self.is_impact_active() {
            if let Some(ref mut proj) = self.projections {
                proj.navigator.scroll_y(scroll_delta);
            }
            return;
        }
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
        if self.is_impact_active() {
            let sidebar_width = DiffPaneGeometry::sidebar_width_for(
                term_width,
                self.state.show_sidebar,
                self.state.sidebar_width,
            ) as usize;
            let inner_width = sidebar_width.saturating_sub(1);
            if let Some(ref mut proj) = self.projections {
                proj.navigator.scroll_x(h_delta, inner_width);
            }
            return;
        }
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
        if self.is_impact_active() {
            if let Some(ref mut proj) = self.projections {
                proj.navigator.focus_on_slice_if_needed();
            }
            return;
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

    fn open_selected_impact_row(&mut self, visible_height: usize) {
        let selected = self
            .projections
            .as_ref()
            .map_or(0, |p| p.navigator.selected);
        self.activate_impact_row(selected, visible_height);
    }

    fn activate_impact_row(&mut self, row_idx: usize, visible_height: usize) {
        let activated_slice = self.projections.as_mut().and_then(|proj| {
            let model = proj.model.as_ref()?;
            let key = proj.navigator.activate_row(
                row_idx,
                model,
                &self.state.session.threads,
                visible_height,
            );
            if key.is_some() {
                proj.reset_visual_focus();
            }
            key
        });
        if activated_slice.is_some() {
            self.state.focused_panel = FocusedPanel::DiffView;
            self.sync_impact_hunk_filter();
        } else {
            self.state.focused_panel = FocusedPanel::Sidebar;
        }
    }

    fn select_adjacent_impact_slice(&mut self, forward: bool, term_height: u16) {
        let visible_height = self.sidebar_visible_height(term_height);
        let changed = self.projections.as_mut().is_some_and(|proj| {
            let next = proj
                .navigator
                .select_adjacent_slice(forward, visible_height);
            if next.is_some() {
                proj.reset_visual_focus();
                true
            } else {
                false
            }
        });
        if changed {
            self.sync_impact_hunk_filter();
        }
    }

    fn toggle_impact_slice_viewed(&mut self, term_size: Rect) {
        let visible_height = self.sidebar_visible_height(term_size.height);
        let advanced = self.projections.as_mut().is_some_and(|proj| {
            let Some(model) = proj.model.as_ref() else {
                return false;
            };
            let next = proj.navigator.toggle_viewed(
                self.state.focused_panel,
                model,
                &self.state.session.threads,
                visible_height,
            );
            if next.is_some() {
                proj.reset_visual_focus();
                true
            } else {
                false
            }
        });
        if advanced {
            self.sync_impact_hunk_filter();
        }
    }

    fn toggle_impact_unviewed_only(&mut self, term_size: Rect) {
        let visible_height = self.sidebar_visible_height(term_size.height);
        let sidebar_width = DiffPaneGeometry::sidebar_width_for(
            term_size.width,
            self.state.show_sidebar,
            self.state.sidebar_width,
        ) as usize;
        let Some(unviewed_only) = self.projections.as_mut().map(|proj| {
            proj.navigator.unviewed_only = !proj.navigator.unviewed_only;
            let flag = proj.navigator.unviewed_only;
            if let Some(ref model) = proj.model {
                proj.navigator.rebuild(model, &self.state.session.threads);
            }
            proj.navigator.ensure_visible(visible_height);
            proj.navigator
                .clamp_h_scroll(sidebar_width.saturating_sub(1));
            flag
        }) else {
            return;
        };
        self.set_notice(if unviewed_only {
            "unviewed slices only"
        } else {
            "all slices"
        });
    }

    fn open_impact_picker(&mut self) {
        let entries = self.projections.as_ref().and_then(|proj| {
            let model = proj.model.as_ref()?;
            Some(proj.navigator.picker_entries(model))
        });
        if let Some(entries) = entries.filter(|e| !e.is_empty()) {
            self.active_modal = Some(Modal::impact_picker("Find Impact Slice", entries));
        }
    }

    fn activate_sidebar_item(&mut self, item: SidebarItem, visible_height: usize) {
        match item {
            SidebarItem::File { file_index, .. } => {
                self.state.select_file_loaded(file_index, self.backend);
                self.state.focused_panel = FocusedPanel::DiffView;
            }
            SidebarItem::Directory { path, .. } => {
                self.state.focused_panel = FocusedPanel::Sidebar;
                self.state.toggle_directory(&path);
                ensure_sidebar_visible(&mut self.state, visible_height);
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
        let sidebar_height = self.sidebar_visible_height(term_height);
        self.activate_sidebar_item(item, sidebar_height);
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
