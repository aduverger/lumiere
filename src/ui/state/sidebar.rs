use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::diff::{FileDiff, FileStatus};

use super::AppState;

#[derive(Clone)]
pub enum SidebarItem {
    Directory {
        name: String,
        path: String,
        depth: usize,
    },
    File {
        name: String,
        path: String,
        file_index: usize,
        depth: usize,
        status: FileStatus,
    },
}

impl SidebarItem {
    pub fn path(&self) -> &str {
        match self {
            Self::Directory { path, .. } | Self::File { path, .. } => path,
        }
    }
}

pub fn is_child_path(path: &str, parent: &str) -> bool {
    !parent.is_empty()
        && path
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub fn build_file_tree(file_diffs: &[FileDiff]) -> Vec<SidebarItem> {
    if file_diffs.is_empty() {
        return Vec::new();
    }

    let mut file_paths: Vec<(String, usize, FileStatus)> = file_diffs
        .iter()
        .enumerate()
        .map(|(idx, diff)| (diff.filename.clone(), idx, diff.status))
        .collect();
    file_paths.sort_by(|a, b| a.0.cmp(&b.0));

    let mut dir_children: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    dir_children.insert(String::new(), BTreeSet::new());

    for (path, _, _) in &file_paths {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() > 1 {
            let parent_path = parts[..parts.len() - 1].join("/");
            dir_children
                .entry(parent_path)
                .or_default()
                .insert(path.clone());
        } else {
            dir_children.get_mut("").unwrap().insert(path.clone());
        }

        for i in 0..parts.len().saturating_sub(1) {
            let dir_path = parts[..=i].join("/");
            let parent_path = if i == 0 {
                String::new()
            } else {
                parts[..i].join("/")
            };
            dir_children.entry(dir_path.clone()).or_default();
            dir_children
                .entry(parent_path)
                .or_default()
                .insert(dir_path);
        }
    }

    fn collapse_single_child_dirs(
        dir_path: &str,
        dir_children: &BTreeMap<String, BTreeSet<String>>,
        file_paths_set: &BTreeSet<String>,
    ) -> String {
        let mut current = dir_path.to_string();
        while let Some(children) = dir_children.get(&current) {
            if children.len() == 1 {
                let child = children.iter().next().unwrap();
                if !file_paths_set.contains(child) {
                    current = child.clone();
                    continue;
                }
            }
            break;
        }
        current
    }

    let file_paths_set: BTreeSet<String> = file_paths.iter().map(|(p, _, _)| p.clone()).collect();
    let mut items = Vec::new();
    let mut added_dirs = BTreeSet::new();
    let mut path_to_collapsed: BTreeMap<String, String> = BTreeMap::new();
    let mut collapsed_depth: BTreeMap<String, usize> = BTreeMap::new();

    for (path, file_idx, status) in &file_paths {
        let parts: Vec<&str> = path.split('/').collect();
        let file_name = (*parts.last().unwrap_or(&"")).to_string();

        let mut i = 0;
        while i < parts.len().saturating_sub(1) {
            let dir_path = parts[..=i].join("/");
            let collapsed_path =
                collapse_single_child_dirs(&dir_path, &dir_children, &file_paths_set);
            let collapsed_len = collapsed_path.split('/').count();

            if added_dirs.insert(collapsed_path.clone()) {
                let collapsed_parts: Vec<&str> = collapsed_path.split('/').collect();
                for j in 0..collapsed_parts.len() {
                    let intermediate = collapsed_parts[..=j].join("/");
                    path_to_collapsed
                        .entry(intermediate)
                        .or_insert_with(|| collapsed_path.clone());
                }

                let depth = if i == 0 {
                    0
                } else {
                    let parent_dir = parts[..i].join("/");
                    path_to_collapsed
                        .get(&parent_dir)
                        .and_then(|parent_collapsed| collapsed_depth.get(parent_collapsed))
                        .map_or(0, |d| d + 1)
                };
                collapsed_depth.insert(collapsed_path.clone(), depth);

                let display_name = if i == 0 {
                    collapsed_path.clone()
                } else {
                    let parent_dir = parts[..i].join("/");
                    path_to_collapsed
                        .get(&parent_dir)
                        .and_then(|parent_collapsed| {
                            collapsed_path
                                .strip_prefix(parent_collapsed.as_str())
                                .and_then(|rest| rest.strip_prefix('/'))
                        })
                        .map_or_else(|| collapsed_path.clone(), str::to_string)
                };

                items.push(SidebarItem::Directory {
                    name: display_name,
                    path: collapsed_path,
                    depth,
                });
            }

            i = collapsed_len;
        }

        let file_depth = if parts.len() > 1 {
            let parent_dir = parts[..parts.len() - 1].join("/");
            path_to_collapsed
                .get(&parent_dir)
                .and_then(|parent_collapsed| collapsed_depth.get(parent_collapsed))
                .map_or(0, |d| d + 1)
        } else {
            0
        };

        items.push(SidebarItem::File {
            name: file_name,
            path: path.clone(),
            file_index: *file_idx,
            depth: file_depth,
            status: *status,
        });
    }

    items
}

fn unviewed_ancestor_dirs<'a>(
    items: &'a [SidebarItem],
    viewed_files: &HashSet<usize>,
) -> HashSet<&'a str> {
    let mut dirs = HashSet::new();
    for item in items {
        if let SidebarItem::File {
            path, file_index, ..
        } = item
        {
            if !viewed_files.contains(file_index) {
                let mut prefix = path.as_str();
                while let Some((parent, _)) = prefix.rsplit_once('/') {
                    if !dirs.insert(parent) {
                        break;
                    }
                    prefix = parent;
                }
            }
        }
    }
    dirs
}

pub(super) fn build_sidebar_visible_indices(
    items: &[SidebarItem],
    collapsed_dirs: &HashSet<String>,
    viewed_files: &HashSet<usize>,
    unviewed_only: bool,
) -> Vec<usize> {
    let unviewed_dirs = if unviewed_only {
        unviewed_ancestor_dirs(items, viewed_files)
    } else {
        HashSet::new()
    };

    let mut visible = Vec::new();
    let mut collapsed_stack: Vec<&str> = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        let path = item.path();
        while let Some(&last) = collapsed_stack.last() {
            if is_child_path(path, last) {
                break;
            }
            collapsed_stack.pop();
        }
        if collapsed_stack
            .last()
            .is_some_and(|&last| is_child_path(path, last))
        {
            continue;
        }
        if unviewed_only {
            match item {
                SidebarItem::File { file_index, .. } if viewed_files.contains(file_index) => {
                    continue;
                }
                SidebarItem::Directory { path, .. } if !unviewed_dirs.contains(path.as_str()) => {
                    continue;
                }
                _ => {}
            }
        }
        visible.push(idx);
        if let SidebarItem::Directory { path, .. } = item {
            if collapsed_dirs.contains(path) {
                collapsed_stack.push(path.as_str());
            }
        }
    }

    visible
}

impl AppState {
    pub(super) fn sync_sidebar_statuses(&mut self) {
        for item in &mut self.sidebar_items {
            if let SidebarItem::File {
                file_index, status, ..
            } = item
            {
                if let Some(diff) = self.file_diffs.get(*file_index) {
                    *status = diff.status;
                }
            }
        }
    }

    pub(super) fn find_first_file(
        sidebar_items: &[SidebarItem],
        sidebar_visible: &[usize],
    ) -> (usize, usize) {
        for (visible_idx, &item_idx) in sidebar_visible.iter().enumerate() {
            if let SidebarItem::File { file_index, .. } = &sidebar_items[item_idx] {
                return (visible_idx, *file_index);
            }
        }
        (0, 0)
    }

    pub fn sidebar_visible_len(&self) -> usize {
        self.sidebar_visible.len()
    }

    pub fn sidebar_item_at_visible(&self, visible_index: usize) -> Option<&SidebarItem> {
        self.sidebar_visible
            .get(visible_index)
            .and_then(|idx| self.sidebar_items.get(*idx))
    }

    pub fn unviewed_file_count(&self) -> usize {
        self.file_diffs
            .len()
            .saturating_sub(self.viewed_files.len())
    }

    pub fn sidebar_item_index_for_file(&self, file_index: usize) -> Option<usize> {
        self.sidebar_items.iter().position(
            |item| matches!(item, SidebarItem::File { file_index: fi, .. } if *fi == file_index),
        )
    }

    pub fn sidebar_visible_index_for_file(&self, file_index: usize) -> Option<usize> {
        self.sidebar_visible.iter().position(|idx| {
            matches!(self.sidebar_items[*idx], SidebarItem::File { file_index: fi, .. } if fi == file_index)
        })
    }

    pub fn sidebar_visible_index_for_dir(&self, dir_path: &str) -> Option<usize> {
        self.sidebar_visible.iter().position(|idx| {
            matches!(&self.sidebar_items[*idx], SidebarItem::Directory { path, .. } if path == dir_path)
        })
    }

    pub fn rebuild_sidebar_visible(&mut self) {
        let existing_dirs: HashSet<&str> = self
            .sidebar_items
            .iter()
            .filter_map(|item| match item {
                SidebarItem::Directory { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect();
        self.collapsed_dirs
            .retain(|path| existing_dirs.contains(path.as_str()));
        self.sidebar_visible = build_sidebar_visible_indices(
            &self.sidebar_items,
            &self.collapsed_dirs,
            &self.viewed_files,
            self.unviewed_only,
        );

        if self.sidebar_visible.is_empty() {
            self.sidebar_selected = 0;
            self.sidebar_scroll = 0;
            self.sidebar_h_scroll = 0;
            return;
        }

        if let Some(idx) = self.sidebar_visible_index_for_file(self.current_file) {
            self.sidebar_selected = idx;
        } else if self.sidebar_selected >= self.sidebar_visible.len() {
            self.sidebar_selected = self.sidebar_visible.len() - 1;
        }

        self.sidebar_scroll = self.sidebar_scroll.min(self.sidebar_selected);
    }

    fn select_sidebar_item(&mut self, item: &SidebarItem) {
        let restored = match item {
            SidebarItem::Directory { path, .. } => self.sidebar_visible_index_for_dir(path),
            SidebarItem::File { file_index, .. } => {
                self.sidebar_visible_index_for_file(*file_index)
            }
        };
        if let Some(idx) = restored {
            self.sidebar_selected = idx;
        }
    }

    pub fn set_unviewed_only(&mut self, unviewed_only: bool) {
        if self.unviewed_only == unviewed_only {
            return;
        }
        let selected_item = self.sidebar_item_at_visible(self.sidebar_selected).cloned();
        self.unviewed_only = unviewed_only;
        self.rebuild_sidebar_visible();
        if let Some(item) = &selected_item {
            self.select_sidebar_item(item);
        }
    }

    pub fn toggle_directory(&mut self, dir_path: &str) {
        let selected_item = self.sidebar_item_at_visible(self.sidebar_selected).cloned();
        let collapsing = !self.collapsed_dirs.contains(dir_path);

        if collapsing {
            self.collapsed_dirs.insert(dir_path.to_string());
        } else {
            self.collapsed_dirs.remove(dir_path);
        }

        self.rebuild_sidebar_visible();

        if collapsing {
            if let Some(item) = &selected_item {
                if is_child_path(item.path(), dir_path) {
                    if let Some(idx) = self.sidebar_visible_index_for_dir(dir_path) {
                        self.sidebar_selected = idx;
                        return;
                    }
                }
            }
        }

        if let Some(item) = &selected_item {
            self.select_sidebar_item(item);
        }
    }

    pub fn reveal_file(&mut self, file_index: usize) {
        if file_index >= self.file_diffs.len() {
            return;
        }
        let path = self.file_diffs[file_index].filename.clone();
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() > 1 {
            for i in 0..parts.len() - 1 {
                let dir_path = parts[..=i].join("/");
                self.collapsed_dirs.remove(&dir_path);
            }
        }
        self.rebuild_sidebar_visible();
        if let Some(idx) = self.sidebar_visible_index_for_file(file_index) {
            self.sidebar_selected = idx;
        }
    }
}
