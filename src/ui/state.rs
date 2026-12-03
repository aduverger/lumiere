use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::RangeInclusive;

use tree_sitter::{Parser, Tree};

use crate::diff::context::get_language_context;
use crate::diff::highlight::{too_large_to_parse, FileHighlighter};
use crate::diff::{
    compute_hunk_fingerprints, compute_side_by_side, count_added_removed, find_hunk_starts,
    get_current_branch, load_all_file_contents, load_file_content, load_selected_file_contents,
    match_viewed_hunks, ComputedDiff, DiffFullscreen, DiffLine, DiffOptions, DiffPanelFocus,
    DiffSource, DiffViewSettings, FileDiff, FileStatus, HunkFingerprint, LineStats,
};
use crate::review::{
    anchor_context_for, anchor_text_for, diff_fingerprint, refresh_anchors, AnnotationTarget,
    Comment, ReviewStore, ReviewTarget, StoreStamp, Thread, ViewedFileState, ViewedScope,
    ViewedState,
};
use crate::search::SearchState;
use crate::ui::coordinates::{CursorPosition, Selection, SelectionMode, ThreadHitRect};
use crate::vcs::{StackedCommitInfo, VcsBackend};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum FocusedPanel {
    Sidebar,
    #[default]
    DiffView,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum PendingKey {
    #[default]
    None,
    G,
}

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

fn build_sidebar_visible_indices(
    items: &[SidebarItem],
    collapsed_dirs: &HashSet<String>,
    viewed_files: &HashSet<usize>,
    unviewed_only: bool,
) -> Vec<usize> {
    let unviewed_dirs: HashSet<&str> = if unviewed_only {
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

#[derive(Debug, Default)]
pub struct TreeCache {
    pub old_file_trees: HashMap<String, Tree>,
    pub new_file_trees: HashMap<String, Tree>,
}

pub struct AppState {
    pub file_diffs: Vec<FileDiff>,
    pub sidebar_items: Vec<SidebarItem>,
    pub sidebar_visible: Vec<usize>,
    pub collapsed_dirs: HashSet<String>,
    pub unviewed_only: bool,
    pub current_file: usize,
    pub sidebar_selected: usize,
    pub sidebar_scroll: usize,
    pub sidebar_h_scroll: u16,
    pub scroll: u16,
    pub h_scroll: u16,
    pub focused_panel: FocusedPanel,
    pub viewed_files: HashSet<usize>,
    pub viewed_hunks: HashMap<String, HashSet<usize>>,
    pub show_sidebar: bool,
    pub settings: DiffViewSettings,
    pub diff_fullscreen: DiffFullscreen,
    pub search_state: SearchState,
    pub pending_key: PendingKey,
    pub needs_reload: bool,
    pub watching: bool,
    pub focused_hunk: Option<usize>,
    pub threads: Vec<Thread>,
    review_store: Option<ReviewStore>,
    review_store_stamp: Option<StoreStamp>,
    pub review_store_error: Option<String>,
    last_seen_head: Option<String>,
    pub stacked_mode: bool,
    pub stacked_commits: Vec<StackedCommitInfo>,
    pub current_commit_index: usize,
    stacked_viewed_files: HashMap<String, HashSet<String>>,
    pub vcs_name: &'static str,
    pub current_branch: String,
    pub diff_reference: Option<String>,
    pub diff_panel_focus: DiffPanelFocus,
    pub selection: Selection,
    pub is_dragging: bool,
    pub show_selection_tooltip: bool,
    cached_diff: Option<ComputedDiff>,
    cached_highlighters: Option<(usize, FileHighlighter, FileHighlighter)>,
    pub cached_trees: TreeCache,
    search_dirty: bool,
    pub content_row_offset: usize,
    pub annotation_overlay_gaps: Vec<(usize, usize)>,
    pub annotation_rects: Vec<ThreadHitRect>,
    pub editor_rect: Option<ratatui::layout::Rect>,
    pub total_added: usize,
    pub total_removed: usize,
    pub stats_ready: bool,
    pub diff_source: DiffSource,
}

fn compute_total_line_stats(file_diffs: &[FileDiff]) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for diff in file_diffs {
        if diff.is_binary {
            continue;
        }
        let (a, r) = count_added_removed(&diff.old_content, &diff.new_content);
        added += a;
        removed += r;
    }
    (added, removed)
}

fn initial_total_stats(file_diffs: &[FileDiff], diff_source: &DiffSource) -> (usize, usize, bool) {
    if matches!(diff_source, DiffSource::Eager) {
        let (added, removed) = compute_total_line_stats(file_diffs);
        (added, removed, true)
    } else {
        (0, 0, file_diffs.is_empty())
    }
}

impl AppState {
    pub fn new(file_diffs: Vec<FileDiff>, focus_file: Option<&str>) -> Self {
        Self::new_with_settings(file_diffs, focus_file, DiffViewSettings::default())
    }

    pub fn new_with_settings(
        file_diffs: Vec<FileDiff>,
        focus_file: Option<&str>,
        settings: DiffViewSettings,
    ) -> Self {
        Self::build_state(file_diffs, focus_file, settings, DiffSource::Eager)
    }

    fn build_state(
        file_diffs: Vec<FileDiff>,
        focus_file: Option<&str>,
        settings: DiffViewSettings,
        diff_source: DiffSource,
    ) -> Self {
        let (total_added, total_removed, stats_ready) =
            initial_total_stats(&file_diffs, &diff_source);
        let sidebar_items = build_file_tree(&file_diffs);
        let collapsed_dirs = HashSet::new();
        let viewed_files = HashSet::new();
        let sidebar_visible =
            build_sidebar_visible_indices(&sidebar_items, &collapsed_dirs, &viewed_files, false);
        let (sidebar_selected, current_file) = if let Some(focus_path) = focus_file {
            if let Some(file_idx) = file_diffs.iter().position(|f| f.filename == focus_path) {
                let sidebar_idx = sidebar_visible
                    .iter()
                    .position(|&idx| {
                        matches!(sidebar_items[idx], SidebarItem::File { file_index, .. } if file_index == file_idx)
                    })
                    .unwrap_or(0);
                (sidebar_idx, file_idx)
            } else {
                eprintln!(
                    "\x1b[93mwarning:\x1b[0m --focus file '{focus_path}' not found in diff, using first file"
                );
                Self::find_first_file(&sidebar_items, &sidebar_visible)
            }
        } else {
            Self::find_first_file(&sidebar_items, &sidebar_visible)
        };

        let mut state = Self {
            file_diffs,
            sidebar_items,
            sidebar_visible,
            collapsed_dirs,
            unviewed_only: false,
            current_file,
            sidebar_selected,
            sidebar_scroll: 0,
            sidebar_h_scroll: 0,
            scroll: 0,
            h_scroll: 0,
            focused_panel: FocusedPanel::default(),
            viewed_files,
            viewed_hunks: HashMap::new(),
            show_sidebar: true,
            settings,
            diff_fullscreen: DiffFullscreen::default(),
            search_state: SearchState::default(),
            pending_key: PendingKey::default(),
            needs_reload: false,
            watching: false,
            focused_hunk: None,
            threads: Vec::new(),
            review_store: None,
            review_store_stamp: None,
            review_store_error: None,
            last_seen_head: None,
            stacked_mode: false,
            stacked_commits: Vec::new(),
            current_commit_index: 0,
            stacked_viewed_files: HashMap::new(),
            vcs_name: "git",
            current_branch: "unknown".to_string(),
            diff_reference: None,
            diff_panel_focus: DiffPanelFocus::default(),
            selection: Selection::default(),
            is_dragging: false,
            show_selection_tooltip: false,
            cached_diff: None,
            cached_highlighters: None,
            cached_trees: TreeCache::default(),
            search_dirty: true,
            content_row_offset: 0,
            annotation_overlay_gaps: Vec::new(),
            annotation_rects: Vec::new(),
            editor_rect: None,
            total_added,
            total_removed,
            stats_ready,
            diff_source,
        };
        if current_file < state.file_diffs.len() && state.file_diffs[current_file].loaded {
            state.select_file(current_file);
        }
        state
    }

    pub fn for_repo(
        options: &DiffOptions,
        file_diffs: Vec<FileDiff>,
        backend: &dyn VcsBackend,
        focus_file: Option<&str>,
    ) -> Self {
        Self::for_repo_lazy(options, file_diffs, DiffSource::Eager, backend, focus_file)
    }

    pub fn for_repo_lazy(
        options: &DiffOptions,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        backend: &dyn VcsBackend,
        focus_file: Option<&str>,
    ) -> Self {
        let settings = DiffViewSettings {
            wrap: options.wrap,
            hunks_only: options.hunks_only,
            ..DiffViewSettings::default()
        };
        let mut state = Self::build_state(file_diffs, focus_file, settings, diff_source);
        state.set_vcs_name(backend.name());
        state.refresh_branch(backend);
        state.set_diff_reference(options.reference.as_ref().map(ToString::to_string));
        if state.current_file < state.file_diffs.len()
            && !state.file_diffs[state.current_file].loaded
        {
            let current = state.current_file;
            state.select_file_loaded(current, backend);
        }
        state
    }

    fn sync_sidebar_statuses(&mut self) {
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

    pub fn ensure_file_loaded(&mut self, file_index: usize, backend: &dyn VcsBackend) {
        let Some(diff) = self.file_diffs.get_mut(file_index) else {
            return;
        };
        if load_file_content(diff, &self.diff_source, backend) {
            self.sync_sidebar_statuses();
        }
    }

    pub fn ensure_files_loaded(&mut self, indices: &[usize], backend: &dyn VcsBackend) {
        if load_selected_file_contents(&mut self.file_diffs, indices, &self.diff_source, backend) {
            self.sync_sidebar_statuses();
        }
    }

    pub fn ensure_all_loaded(&mut self, backend: &dyn VcsBackend) {
        load_all_file_contents(&mut self.file_diffs, &self.diff_source, backend);
        self.sync_sidebar_statuses();
    }

    pub fn ensure_loaded_for_threads(&mut self, backend: &dyn VcsBackend) {
        if self.threads.is_empty() || matches!(self.diff_source, DiffSource::Eager) {
            return;
        }
        let thread_files: HashSet<String> =
            self.threads.iter().map(|t| t.filename.clone()).collect();
        let indices: Vec<usize> = self
            .file_diffs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| (!d.loaded && thread_files.contains(&d.filename)).then_some(i))
            .collect();
        for idx in indices {
            self.ensure_file_loaded(idx, backend);
        }
    }

    pub fn select_file_loaded(&mut self, file_index: usize, backend: &dyn VcsBackend) {
        self.ensure_file_loaded(file_index, backend);
        self.select_file(file_index);
    }

    pub fn ensure_thread_file_loaded(&mut self, thread_id: &str, backend: &dyn VcsBackend) {
        let Some(filename) = self.thread_by_id(thread_id).map(|t| t.filename.as_str()) else {
            return;
        };
        if let Some(idx) = self.file_diffs.iter().position(|f| f.filename == filename) {
            self.ensure_file_loaded(idx, backend);
        }
    }

    pub fn attach_review_store(&mut self, target: ReviewTarget, backend: &dyn VcsBackend) {
        self.last_seen_head = backend.working_copy_review_id();
        match ReviewStore::for_repository(backend.repository_common_dir(), target) {
            Ok(store) => self.open_review_store_inner(store, Some(backend)),
            Err(error) => self.review_store_error = Some(error),
        }
    }

    pub fn open_review_store(&mut self, store: ReviewStore, backend: Option<&dyn VcsBackend>) {
        self.open_review_store_inner(store, backend);
    }

    pub fn review_target(&self) -> Option<&ReviewTarget> {
        self.review_store.as_ref().map(ReviewStore::target)
    }

    pub fn detach_review_store(&mut self) {
        self.review_store = None;
        self.review_store_stamp = None;
        self.threads.clear();
        self.viewed_files.clear();
        self.viewed_hunks.clear();
        if self.unviewed_only {
            self.rebuild_sidebar_visible();
        }
    }

    fn open_review_store_inner(&mut self, store: ReviewStore, backend: Option<&dyn VcsBackend>) {
        let stamp = store.stamp();
        match store.load() {
            Ok(review) => {
                self.threads = review.threads;
                self.review_store_stamp = stamp;
                self.review_store = Some(store);
                if let Some(backend) = backend {
                    self.ensure_loaded_for_threads(backend);
                }
                self.apply_viewed_state(&review.viewed, backend, true);
                self.refresh_thread_anchors();
            }
            Err(error) => self.review_store_error = Some(error),
        }
    }

    fn stop_saving_review(&mut self, error: String) {
        self.review_store = None;
        self.review_store_stamp = None;
        self.review_store_error = Some(error);
    }

    fn current_viewed_commit(&self) -> Option<String> {
        self.current_commit().map(|c| c.commit_id.clone())
    }

    fn hunk_fingerprints_for_file(&self, file_index: usize) -> Vec<HunkFingerprint> {
        if let Some(cached) = self
            .cached_diff
            .as_ref()
            .filter(|c| c.file_index == file_index)
        {
            return compute_hunk_fingerprints(&cached.rows, &cached.hunks);
        }
        let Some(diff) = self.file_diffs.get(file_index) else {
            return Vec::new();
        };
        let rows = compute_side_by_side(
            &diff.old_content,
            &diff.new_content,
            self.settings.tab_width,
        );
        let hunks = find_hunk_starts(&rows);
        compute_hunk_fingerprints(&rows, &hunks)
    }

    fn apply_viewed_state(
        &mut self,
        persisted: &ViewedState,
        backend: Option<&dyn VcsBackend>,
        sync_viewed_files: bool,
    ) {
        if sync_viewed_files {
            self.viewed_files.clear();
        }
        self.viewed_hunks.clear();
        let commit_id = self.current_viewed_commit();
        if let Some(entries) = persisted
            .entries(viewed_scope(commit_id.as_deref()))
            .filter(|entries| !entries.is_empty())
        {
            let candidate_indices: Vec<usize> = self
                .file_diffs
                .iter()
                .enumerate()
                .filter_map(|(idx, diff)| {
                    let entry = entries.get(&diff.filename)?;
                    let relevant = (sync_viewed_files && entry.viewed) || !entry.hunks.is_empty();
                    relevant.then_some(idx)
                })
                .collect();
            if !candidate_indices.is_empty() {
                if let Some(backend) = backend {
                    self.ensure_files_loaded(&candidate_indices, backend);
                }
                for idx in candidate_indices {
                    let diff = &self.file_diffs[idx];
                    let Some(entry) = entries.get(&diff.filename) else {
                        continue;
                    };
                    if sync_viewed_files
                        && entry.viewed
                        && entry.fingerprint
                            == diff_fingerprint(&diff.old_content, &diff.new_content)
                    {
                        self.viewed_files.insert(idx);
                    }
                    if !entry.hunks.is_empty() {
                        let current_fps = self.hunk_fingerprints_for_file(idx);
                        let matched = match_viewed_hunks(&current_fps, &entry.hunks);
                        if !matched.is_empty() {
                            self.viewed_hunks.insert(diff.filename.clone(), matched);
                        }
                    }
                }
            }
        }
        if sync_viewed_files && self.unviewed_only {
            self.rebuild_sidebar_visible();
        }
    }

    fn persist_viewed_for_indices(&mut self, indices: &[usize], backend: Option<&dyn VcsBackend>) {
        if self.review_store.is_none() || indices.is_empty() {
            return;
        }
        if let Some(backend) = backend {
            self.ensure_files_loaded(indices, backend);
        }
        let updates: Vec<(String, ViewedFileState)> = indices
            .iter()
            .copied()
            .filter_map(|idx| {
                let diff = self.file_diffs.get(idx)?;
                let hunks = self
                    .viewed_hunks
                    .get(&diff.filename)
                    .filter(|set| !set.is_empty())
                    .map(|set| {
                        let fps = self.hunk_fingerprints_for_file(idx);
                        set.iter()
                            .filter_map(|&hunk_idx| fps.get(hunk_idx).cloned())
                            .collect()
                    })
                    .unwrap_or_default();
                Some((
                    diff.filename.clone(),
                    ViewedFileState {
                        fingerprint: diff_fingerprint(&diff.old_content, &diff.new_content),
                        viewed: self.viewed_files.contains(&idx),
                        hunks,
                    },
                ))
            })
            .collect();
        let commit_id = self.current_viewed_commit();
        let head = backend
            .and_then(VcsBackend::working_copy_review_id)
            .or_else(|| self.last_seen_head.clone());
        if let Some(store) = &self.review_store {
            match store.update(head.as_deref(), |review| {
                let scope = viewed_scope(commit_id.as_deref());
                for (filename, entry) in updates {
                    review.viewed.set_file_state(scope, filename, entry);
                }
            }) {
                Ok((review, ())) => {
                    self.threads = review.threads;
                    self.review_store_stamp = store.stamp();
                }
                Err(error) => self.stop_saving_review(error),
            }
        }
    }

    pub fn set_files_viewed(
        &mut self,
        file_indices: &[usize],
        viewed: bool,
        backend: Option<&dyn VcsBackend>,
    ) {
        for &idx in file_indices {
            if idx >= self.file_diffs.len() {
                continue;
            }
            if viewed {
                self.viewed_files.insert(idx);
            } else {
                self.viewed_files.remove(&idx);
            }
        }
        if self.unviewed_only {
            self.rebuild_sidebar_visible();
        }
        self.persist_viewed_for_indices(file_indices, backend);
    }

    pub fn toggle_hunk_viewed(
        &mut self,
        file_index: usize,
        hunk_idx: usize,
        backend: Option<&dyn VcsBackend>,
    ) -> bool {
        let Some(filename) = self.file_diffs.get(file_index).map(|d| d.filename.clone()) else {
            return false;
        };
        let now_viewed = {
            let entry = self.viewed_hunks.entry(filename.clone()).or_default();
            if entry.remove(&hunk_idx) {
                false
            } else {
                entry.insert(hunk_idx);
                true
            }
        };
        if self
            .viewed_hunks
            .get(&filename)
            .is_some_and(HashSet::is_empty)
        {
            self.viewed_hunks.remove(&filename);
        }
        self.persist_viewed_for_indices(&[file_index], backend);
        now_viewed
    }

    pub fn refresh_branch(&mut self, backend: &dyn VcsBackend) {
        self.current_branch = get_current_branch(backend);
    }

    fn find_first_file(sidebar_items: &[SidebarItem], sidebar_visible: &[usize]) -> (usize, usize) {
        for (visible_idx, &item_idx) in sidebar_visible.iter().enumerate() {
            if let SidebarItem::File { file_index, .. } = &sidebar_items[item_idx] {
                return (visible_idx, *file_index);
            }
        }
        (0, 0)
    }

    pub fn get_hunks(&mut self) -> &[usize] {
        self.ensure_cache();
        self.hunks_ref()
    }

    pub fn ensure_cache(&mut self) {
        if self.file_diffs.is_empty() {
            return;
        }
        let cached_for_current = self
            .cached_diff
            .as_ref()
            .is_some_and(|c| c.file_index == self.current_file);
        if !cached_for_current {
            self.build_rows();
            self.parse_syntax_trees();
        } else if self
            .cached_diff
            .as_ref()
            .is_some_and(|c| c.pinned_ranges != self.thread_line_ranges())
        {
            self.rebuild_rows_keeping_in_place(self.scroll as usize);
        }
    }

    fn build_rows(&mut self) {
        let current = self.current_file;
        let diff = &self.file_diffs[current];
        let pinned_ranges = self.thread_line_ranges();
        self.cached_diff = Some(ComputedDiff::build(
            current,
            diff,
            &self.settings,
            pinned_ranges,
        ));
    }

    fn thread_line_ranges(&self) -> Vec<(DiffPanelFocus, RangeInclusive<usize>)> {
        let Some(diff) = self.file_diffs.get(self.current_file) else {
            return Vec::new();
        };
        if !self.settings.hunks_only {
            return Vec::new();
        }
        self.threads
            .iter()
            .filter(|thread| thread.filename == diff.filename)
            .filter_map(|thread| match &thread.target {
                AnnotationTarget::LineRange {
                    panel,
                    start_line,
                    end_line,
                } => Some((*panel, *start_line..=*end_line)),
                AnnotationTarget::File => None,
            })
            .collect()
    }

    fn rebuild_rows_keeping_in_place(&mut self, anchor_row: usize) {
        let line_of = |row: &DiffLine| {
            let line_on = |panel: DiffPanelFocus| row.line_number(panel).map(|line| (panel, line));
            line_on(DiffPanelFocus::New).or_else(|| line_on(DiffPanelFocus::Old))
        };
        let scroll = self.scroll as usize;
        let previous_rows = self.side_by_side_ref();
        let previous_row_count = previous_rows.len();
        let anchor = previous_rows
            .iter()
            .enumerate()
            .skip(anchor_row)
            .find_map(|(row, shown)| Some((row.saturating_sub(scroll), line_of(shown)?)));

        self.build_rows();
        self.search_dirty = true;
        let rows = self.side_by_side_ref();
        if rows.len() == previous_row_count {
            return;
        }
        let scroll_keeping_anchor = anchor.map(|(rows_below_top, (panel, line))| {
            rows.iter()
                .position(|row| row.line_number(panel).is_some_and(|shown| shown >= line))
                .unwrap_or(rows.len().saturating_sub(1))
                .saturating_sub(rows_below_top)
        });
        if let Some(scroll) = scroll_keeping_anchor {
            self.scroll = scroll.min(u16::MAX as usize) as u16;
        }
        self.clear_selection();
    }

    pub fn set_hunks_only(&mut self, hunks_only: bool, visible_rows: usize) {
        if self.settings.hunks_only == hunks_only {
            return;
        }
        self.settings.hunks_only = hunks_only;
        if self.cached_diff.is_none() {
            return;
        }
        let scroll = self.scroll as usize;
        let focused_hunk_row = self
            .focused_hunk
            .and_then(|hunk| self.hunks_ref().get(hunk).copied())
            .filter(|row| (scroll..scroll + visible_rows).contains(row));
        self.rebuild_rows_keeping_in_place(focused_hunk_row.unwrap_or(scroll));
    }

    fn parse_syntax_trees(&mut self) {
        let diff = &self.file_diffs[self.current_file];
        if self.current_file_is_too_large_to_parse() {
            self.cached_trees.old_file_trees.remove(&diff.filename);
            self.cached_trees.new_file_trees.remove(&diff.filename);
            return;
        }
        let Some(lang_ctx) = get_language_context(&diff.filename) else {
            return;
        };
        let mut parser = Parser::new();
        if parser.set_language(&lang_ctx.language).is_err() {
            return;
        }
        let filename = diff.filename.clone();
        if let Some(tree) = parser.parse(&diff.old_content, None) {
            self.cached_trees
                .old_file_trees
                .insert(filename.clone(), tree);
        }
        if let Some(tree) = parser.parse(&diff.new_content, None) {
            self.cached_trees.new_file_trees.insert(filename, tree);
        }
    }

    pub fn side_by_side_ref(&self) -> &[DiffLine] {
        self.cached_diff.as_ref().map_or(&[], |c| c.rows.as_slice())
    }

    pub fn hunks_ref(&self) -> &[usize] {
        self.cached_diff
            .as_ref()
            .map_or(&[], |c| c.hunks.as_slice())
    }

    pub fn line_stats(&self) -> LineStats {
        self.cached_diff
            .as_ref()
            .map_or_else(LineStats::default, |c| c.stats)
    }

    pub fn max_line_widths(&self) -> (usize, usize) {
        self.cached_diff
            .as_ref()
            .map_or((0, 0), |c| (c.max_old_width, c.max_new_width))
    }

    pub fn update_search_matches(&mut self) {
        self.ensure_cache();
        if self.search_dirty {
            let sbs = self
                .cached_diff
                .as_ref()
                .map_or(&[][..], |c| c.rows.as_slice());
            self.search_state.update_matches(sbs, self.diff_fullscreen);
            self.search_dirty = false;
        }
    }

    pub fn mark_search_dirty(&mut self) {
        self.search_dirty = true;
    }

    pub fn total_lines(&mut self) -> usize {
        self.ensure_cache();
        self.cached_diff.as_ref().map_or(0, |c| c.rows.len())
    }

    pub fn get_highlighters(&mut self) -> (&FileHighlighter, &FileHighlighter) {
        let current = self.current_file;
        let needs_recompute =
            !matches!(&self.cached_highlighters, Some((f, _, _)) if *f == current);
        if needs_recompute {
            let diff = &self.file_diffs[current];
            let (old_hl, new_hl) = if self.current_file_is_too_large_to_parse() {
                (FileHighlighter::default(), FileHighlighter::default())
            } else {
                (
                    FileHighlighter::new(&diff.old_content, &diff.filename),
                    FileHighlighter::new(&diff.new_content, &diff.filename),
                )
            };
            self.cached_highlighters = Some((current, old_hl, new_hl));
        }
        let (_, old_hl, new_hl) = self.cached_highlighters.as_ref().unwrap();
        (old_hl, new_hl)
    }

    pub fn current_file_is_too_large_to_parse(&self) -> bool {
        self.file_diffs
            .get(self.current_file)
            .is_some_and(|diff| too_large_to_parse(&diff.old_content, &diff.new_content))
    }

    pub fn highlighters_ref(&self) -> Option<(&FileHighlighter, &FileHighlighter)> {
        self.cached_highlighters
            .as_ref()
            .map(|(_, old_hl, new_hl)| (old_hl, new_hl))
    }

    pub fn invalidate_cache(&mut self) {
        self.cached_diff = None;
        self.cached_highlighters = None;
        self.search_dirty = true;
        self.content_row_offset = 0;
        self.annotation_overlay_gaps.clear();
        self.annotation_rects.clear();
        self.editor_rect = None;
    }

    pub fn adjust_for_overlay_gaps(&self, content_y: usize) -> Option<usize> {
        let mut cumulative = 0;
        for &(after_line, gap_height) in &self.annotation_overlay_gaps {
            let gap_screen_start = after_line + 1 + cumulative;
            let gap_screen_end = gap_screen_start + gap_height;
            if content_y < gap_screen_start {
                break;
            }
            if content_y < gap_screen_end {
                return None;
            }
            cumulative += gap_height;
        }
        Some(content_y - cumulative)
    }

    pub fn adjust_for_overlay_gaps_clamped(&self, content_y: usize) -> usize {
        let mut cumulative = 0;
        for &(after_line, gap_height) in &self.annotation_overlay_gaps {
            let gap_screen_start = after_line + 1 + cumulative;
            let gap_screen_end = gap_screen_start + gap_height;
            if content_y < gap_screen_start {
                break;
            }
            if content_y < gap_screen_end {
                return after_line;
            }
            cumulative += gap_height;
        }
        content_y - cumulative
    }

    pub fn clear_selection(&mut self) {
        self.diff_panel_focus = DiffPanelFocus::None;
        self.selection = Selection::default();
        self.is_dragging = false;
        self.show_selection_tooltip = false;
    }

    pub fn start_selection(
        &mut self,
        panel: DiffPanelFocus,
        pos: CursorPosition,
        mode: SelectionMode,
    ) {
        self.diff_panel_focus = panel;
        self.selection = Selection {
            panel,
            anchor: pos,
            head: pos,
            mode,
        };
        self.is_dragging = true;
    }

    pub fn extend_selection(&mut self, pos: CursorPosition) {
        if self.is_dragging {
            self.selection.head = pos;
        }
    }

    pub fn end_drag(&mut self) {
        self.is_dragging = false;
        if self.selection.is_active() && self.selection.anchor != self.selection.head {
            self.show_selection_tooltip = true;
        }
    }

    pub fn set_vcs_name(&mut self, name: &'static str) {
        self.vcs_name = name;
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
            return;
        }

        if let Some(idx) = self.sidebar_visible_index_for_file(self.current_file) {
            self.sidebar_selected = idx;
        } else if self.sidebar_selected >= self.sidebar_visible.len() {
            self.sidebar_selected = self.sidebar_visible.len() - 1;
        }

        if self.sidebar_scroll >= self.sidebar_visible.len() {
            self.sidebar_scroll = self.sidebar_visible.len() - 1;
        }
    }

    pub fn set_unviewed_only(&mut self, unviewed_only: bool) {
        if self.unviewed_only == unviewed_only {
            return;
        }
        let selected_item = self.sidebar_item_at_visible(self.sidebar_selected).cloned();
        self.unviewed_only = unviewed_only;
        self.rebuild_sidebar_visible();
        if let Some(item) = selected_item {
            let restored = match item {
                SidebarItem::Directory { path, .. } => self.sidebar_visible_index_for_dir(&path),
                SidebarItem::File { file_index, .. } => {
                    self.sidebar_visible_index_for_file(file_index)
                }
            };
            if let Some(idx) = restored {
                self.sidebar_selected = idx;
            }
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

        if let Some(item) = selected_item {
            match item {
                SidebarItem::Directory { path, .. } => {
                    if let Some(idx) = self.sidebar_visible_index_for_dir(&path) {
                        self.sidebar_selected = idx;
                    }
                }
                SidebarItem::File { file_index, .. } => {
                    if let Some(idx) = self.sidebar_visible_index_for_file(file_index) {
                        self.sidebar_selected = idx;
                    }
                }
            }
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

    pub fn set_diff_reference(&mut self, reference: Option<String>) {
        self.diff_reference = reference;
    }

    pub fn init_stacked_mode(&mut self, commits: Vec<StackedCommitInfo>) {
        self.stacked_mode = true;
        self.stacked_commits = commits;
        self.current_commit_index = 0;
    }

    pub fn current_commit(&self) -> Option<&StackedCommitInfo> {
        self.stacked_mode
            .then(|| self.stacked_commits.get(self.current_commit_index))
            .flatten()
    }

    pub fn save_stacked_viewed_files(&mut self) {
        if !self.stacked_mode || self.review_store.is_some() {
            return;
        }
        if let Some(commit) = self.stacked_commits.get(self.current_commit_index) {
            let viewed_filenames: HashSet<String> = self
                .viewed_files
                .iter()
                .filter_map(|&idx| self.file_diffs.get(idx).map(|f| f.filename.clone()))
                .collect();
            self.stacked_viewed_files
                .insert(commit.commit_id.clone(), viewed_filenames);
        }
    }

    pub fn load_stacked_viewed_files(&mut self) {
        if !self.stacked_mode || self.review_store.is_some() {
            return;
        }
        if let Some(commit) = self.stacked_commits.get(self.current_commit_index) {
            if let Some(viewed_filenames) = self.stacked_viewed_files.get(&commit.commit_id) {
                self.viewed_files = self
                    .file_diffs
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| viewed_filenames.contains(&f.filename))
                    .map(|(i, _)| i)
                    .collect();
            } else {
                self.viewed_files.clear();
            }
            if self.unviewed_only {
                self.rebuild_sidebar_visible();
            }
        }
    }

    pub fn reload(&mut self, file_diffs: Vec<FileDiff>, changed_files: Option<&HashSet<String>>) {
        self.diff_source = DiffSource::Eager;
        self.reload_inner(file_diffs, changed_files, None);
    }

    pub fn reload_lazy(
        &mut self,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        changed_files: Option<&HashSet<String>>,
        backend: &dyn VcsBackend,
    ) {
        self.diff_source = diff_source;
        self.reload_inner(file_diffs, changed_files, Some(backend));
    }

    fn reload_inner(
        &mut self,
        file_diffs: Vec<FileDiff>,
        changed_files: Option<&HashSet<String>>,
        backend: Option<&dyn VcsBackend>,
    ) {
        let old_filename = self
            .file_diffs
            .get(self.current_file)
            .map(|f| f.filename.clone());
        let old_scroll = self.scroll;
        let old_h_scroll = self.h_scroll;

        let mut viewed_filenames: HashSet<String> = self
            .viewed_files
            .iter()
            .filter_map(|&idx| self.file_diffs.get(idx).map(|f| f.filename.clone()))
            .collect();

        if let Some(changed) = changed_files {
            for filename in changed {
                viewed_filenames.remove(filename);
                self.viewed_hunks.remove(filename);
            }
        }

        self.file_diffs = file_diffs;
        self.invalidate_cache();
        (self.total_added, self.total_removed, self.stats_ready) =
            initial_total_stats(&self.file_diffs, &self.diff_source);
        self.sidebar_items = build_file_tree(&self.file_diffs);

        let persisted_viewed = if let Some(store) = &self.review_store {
            let head = backend
                .and_then(VcsBackend::working_copy_review_id)
                .or_else(|| self.last_seen_head.clone());
            let result = match changed_files {
                Some(changed) if !self.stacked_mode => store
                    .update(head.as_deref(), |review| {
                        review
                            .viewed
                            .unmark_files_viewed(ViewedScope::Files, changed.iter());
                    })
                    .map(|(review, ())| (review, store.stamp())),
                _ => {
                    let stamp = store.stamp();
                    store.load().map(|review| (review, stamp))
                }
            };
            self.last_seen_head = head;
            match result {
                Ok((review, stamp)) => {
                    self.threads = review.threads;
                    self.review_store_stamp = stamp;
                    Some(review.viewed)
                }
                Err(error) => {
                    self.stop_saving_review(error);
                    None
                }
            }
        } else {
            None
        };

        if let Some(persisted) = persisted_viewed {
            self.apply_viewed_state(&persisted, backend, true);
        } else {
            let filenames: HashSet<&str> = self
                .file_diffs
                .iter()
                .map(|f| f.filename.as_str())
                .collect();
            self.viewed_hunks
                .retain(|fname, _| filenames.contains(fname.as_str()));

            self.viewed_files = self
                .file_diffs
                .iter()
                .enumerate()
                .filter(|(_, f)| viewed_filenames.contains(&f.filename))
                .map(|(i, _)| i)
                .collect();
        }

        if let Some(name) = old_filename {
            self.current_file = self
                .file_diffs
                .iter()
                .position(|f| f.filename == name)
                .unwrap_or(0);
        }
        if self.current_file >= self.file_diffs.len() && !self.file_diffs.is_empty() {
            self.current_file = self.file_diffs.len() - 1;
        }

        if let Some(backend) = backend {
            if !self.file_diffs.is_empty() {
                let current = self.current_file;
                self.ensure_file_loaded(current, backend);
            }
            self.ensure_loaded_for_threads(backend);
        }

        self.rebuild_sidebar_visible();
        self.needs_reload = false;
        self.cached_trees.old_file_trees.clear();
        self.cached_trees.new_file_trees.clear();
        self.invalidate_cache();

        if !self.file_diffs.is_empty() {
            let total = self.total_lines();
            let max_scroll = total.saturating_sub(10).min(u16::MAX as usize) as u16;
            self.scroll = old_scroll.min(max_scroll);
            self.h_scroll = old_h_scroll;
            let hunk_count = self.hunks_ref().len();
            self.focused_hunk = if hunk_count == 0 {
                None
            } else {
                self.focused_hunk.map(|idx| idx.min(hunk_count - 1))
            };
        } else {
            self.focused_hunk = None;
        }

        self.refresh_thread_anchors();
    }

    pub fn select_file(&mut self, file_index: usize) {
        self.current_file = file_index;
        self.diff_fullscreen = DiffFullscreen::None;
        self.clear_selection();
        self.invalidate_cache();

        let hunks = self.get_hunks().to_vec();
        self.scroll = hunks
            .first()
            .map(|&h| (h as u16).saturating_sub(5))
            .unwrap_or(0);
        self.h_scroll = 0;
        self.focused_hunk = (!hunks.is_empty()).then_some(0);
    }

    pub fn reload_review_if_changed(
        &mut self,
        backend: Option<&dyn VcsBackend>,
        sync_viewed_files: bool,
    ) -> bool {
        let Some(store) = &self.review_store else {
            return false;
        };
        let stamp = store.stamp();
        if stamp == self.review_store_stamp {
            return false;
        }
        match store.load() {
            Ok(review) => {
                self.threads = review.threads;
                self.review_store_stamp = stamp;
                self.apply_viewed_state(&review.viewed, backend, sync_viewed_files);
            }
            Err(error) => self.stop_saving_review(error),
        }
        true
    }

    fn change_threads<T>(&mut self, change: impl Fn(&mut Vec<Thread>) -> T) -> T {
        let head = self.last_seen_head.clone();
        if let Some(store) = &self.review_store {
            match store.update(head.as_deref(), |review| change(&mut review.threads)) {
                Ok((review, outcome)) => {
                    self.threads = review.threads;
                    self.review_store_stamp = store.stamp();
                    return outcome;
                }
                Err(error) => self.stop_saving_review(error),
            }
        }
        change(&mut self.threads)
    }

    fn refresh_thread_anchors(&mut self) {
        if self.threads.is_empty() {
            return;
        }
        let file_diffs = std::mem::take(&mut self.file_diffs);
        self.change_threads(|threads| refresh_anchors(threads, &file_diffs));
        self.file_diffs = file_diffs;
    }

    pub fn thread_by_id(&self, id: &str) -> Option<&Thread> {
        self.threads.iter().find(|thread| thread.id == id)
    }

    pub fn thread_at(
        &self,
        filename: &str,
        target: &AnnotationTarget,
        or_resolved: bool,
    ) -> Option<&Thread> {
        let first_thread = |resolved: bool| {
            self.threads
                .iter()
                .find(|thread| thread.overlaps(filename, target) && thread.resolved == resolved)
        };
        first_thread(false).or_else(|| first_thread(true).filter(|_| or_resolved))
    }

    pub fn add_thread(
        &mut self,
        filename: String,
        target: AnnotationTarget,
        body: String,
    ) -> (String, String) {
        let anchor_text = anchor_text_for(&self.file_diffs, &filename, &target);
        let (context_before, context_after) =
            anchor_context_for(&self.file_diffs, &filename, &target);
        let comment = Comment::human(body, true);
        let thread = Thread::with_context(
            filename,
            target,
            anchor_text,
            context_before,
            context_after,
            comment,
        );
        let ids = (thread.id.clone(), thread.comments[0].id.clone());
        self.change_threads(|threads| threads.push(thread.clone()));
        ids
    }

    pub fn add_reply(&mut self, thread_id: &str, body: String) -> Option<String> {
        let comment = Comment::human(body, true);
        let comment_id = comment.id.clone();
        self.change_threads(|threads| {
            let thread = threads.iter_mut().find(|thread| thread.id == thread_id)?;
            thread.comments.push(comment.clone());
            thread.resolved = false;
            Some(())
        })?;
        Some(comment_id)
    }

    pub fn update_comment(&mut self, thread_id: &str, comment_id: &str, body: String) {
        self.change_threads(|threads| {
            let comment = threads
                .iter_mut()
                .filter(|thread| thread.id == thread_id)
                .flat_map(|thread| thread.comments.iter_mut())
                .find(|comment| comment.id == comment_id);
            if let Some(comment) = comment {
                comment.body = body.clone();
            }
        });
    }

    pub fn remove_comment(&mut self, thread_id: &str, comment_id: &str) {
        self.change_threads(|threads| {
            if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
                thread.comments.retain(|comment| comment.id != comment_id);
            }
            threads.retain(|thread| !thread.comments.is_empty());
        });
    }

    pub fn remove_thread(&mut self, thread_id: &str) {
        self.change_threads(|threads| threads.retain(|thread| thread.id != thread_id));
    }

    pub fn toggle_thread_resolved(&mut self, thread_id: &str) {
        self.change_threads(|threads| {
            if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
                thread.resolved = !thread.resolved;
            }
        });
    }

    pub fn queued_count(&self) -> usize {
        self.threads.iter().map(Thread::queued_count).sum()
    }

    pub fn queued_text_for_agent(&self, only: Option<(&str, &str)>) -> String {
        self.threads
            .iter()
            .filter_map(|thread| {
                let comments: Vec<&Comment> = thread
                    .comments
                    .iter()
                    .filter(|comment| {
                        comment.queued
                            && only.is_none_or(|(thread_id, comment_id)| {
                                thread.id == thread_id && comment.id == comment_id
                            })
                    })
                    .collect();
                (!comments.is_empty()).then(|| thread.describe(comments.into_iter()))
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub fn mark_sent(&mut self, only: Option<(&str, &str)>) -> usize {
        self.change_threads(|threads| {
            threads
                .iter_mut()
                .filter(|thread| only.is_none_or(|(thread_id, _)| thread.id == thread_id))
                .map(|thread| thread.mark_sent(only.map(|(_, comment_id)| comment_id)))
                .sum()
        })
    }

    pub fn format_threads_for_export(&self, only_queued: bool) -> String {
        let mut result = String::new();

        if let Some(ref reference) = self.diff_reference {
            result.push_str(&format!("# {reference}\n\n"));
        }

        let mut is_first = true;
        for thread in &self.threads {
            let comments: Vec<&Comment> = thread
                .comments
                .iter()
                .filter(|comment| comment.queued || !only_queued)
                .collect();
            if comments.is_empty() {
                continue;
            }
            if !is_first {
                result.push_str("---\n\n");
            }
            is_first = false;

            result.push_str(&format!("**{}**", thread.filename));
            if let Some(line_reference) = thread.line_reference() {
                result.push_str(&format!(" {line_reference}"));
            }
            result.push_str("\n\n");

            let names_authors = !only_queued && thread.comments.len() > 1;
            for comment in comments {
                if names_authors {
                    result.push_str(&format!("{}: ", comment.author_name));
                }
                result.push_str(&comment.body);
                result.push_str("\n\n");
            }
        }

        result.trim_end().to_string()
    }
}

fn viewed_scope(commit_id: Option<&str>) -> ViewedScope<'_> {
    match commit_id {
        Some(id) => ViewedScope::Commit(id),
        None => ViewedScope::Files,
    }
}

pub fn adjust_scroll_to_line(
    line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    let margin = 10usize;
    let scroll_usize = scroll as usize;
    let content_height = visible_height.saturating_sub(2);
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;

    let new_scroll = if line < scroll_usize + margin {
        line.saturating_sub(margin).min(u16::MAX as usize) as u16
    } else if line >= scroll_usize + content_height.saturating_sub(margin) {
        line.saturating_sub(content_height.saturating_sub(margin).saturating_sub(1))
            .min(u16::MAX as usize) as u16
    } else {
        scroll
    };
    new_scroll.min(max_scroll)
}

pub fn adjust_scroll_for_hunk(
    hunk_line: usize,
    scroll: u16,
    visible_height: usize,
    max_scroll: usize,
) -> u16 {
    let top_margin = 5usize;
    let bottom_margin = 25usize;
    let scroll_usize = scroll as usize;
    let content_height = visible_height.saturating_sub(2);
    let max_scroll = max_scroll.min(u16::MAX as usize) as u16;

    if hunk_line < scroll_usize + top_margin {
        return (hunk_line.saturating_sub(top_margin).min(u16::MAX as usize) as u16)
            .min(max_scroll);
    }

    if hunk_line >= scroll_usize + content_height.saturating_sub(bottom_margin) {
        return (hunk_line
            .saturating_sub(
                content_height
                    .saturating_sub(bottom_margin)
                    .saturating_sub(1),
            )
            .min(u16::MAX as usize) as u16)
            .min(max_scroll);
    }

    scroll
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn make_file_diff(filename: &str) -> FileDiff {
        FileDiff::from_contents(filename.to_string(), String::new(), "content\n".to_string())
    }

    fn line_target(line: usize) -> AnnotationTarget {
        AnnotationTarget::LineRange {
            panel: DiffPanelFocus::New,
            start_line: line,
            end_line: line,
        }
    }

    #[test]
    fn test_focus_selection_and_sidebar_ordering() {
        let diffs = vec![
            make_file_diff("src/main.rs"),
            make_file_diff("src/lib.rs"),
            make_file_diff("README.md"),
        ];
        let focused = AppState::new(diffs, Some("src/lib.rs"));
        assert_eq!(
            focused.file_diffs[focused.current_file].filename,
            "src/lib.rs"
        );
        assert!(matches!(
            focused.sidebar_item_at_visible(focused.sidebar_selected),
            Some(SidebarItem::File { file_index, .. }) if *file_index == focused.current_file
        ));

        let sorted = AppState::new(
            vec![make_file_diff("bbb.rs"), make_file_diff("aaa.rs")],
            None,
        );
        assert_eq!(sorted.file_diffs[sorted.current_file].filename, "aaa.rs");

        let fallback = AppState::new(
            vec![make_file_diff("bbb.rs"), make_file_diff("aaa.rs")],
            Some("nonexistent.rs"),
        );
        assert_eq!(
            fallback.file_diffs[fallback.current_file].filename,
            "aaa.rs"
        );

        let empty = AppState::new(vec![], Some("any.rs"));
        assert_eq!(empty.current_file, 0);
        assert!(empty.file_diffs.is_empty());
    }

    #[test]
    fn test_new_comments_are_queued_until_marked_sent() {
        let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
        let (thread_id, comment_id) =
            state.add_thread("a.rs".to_string(), line_target(1), "first".to_string());
        state.add_thread(
            "a.rs".to_string(),
            AnnotationTarget::File,
            "second".to_string(),
        );

        assert_eq!(state.queued_count(), 2);
        assert!(!state.threads[0].awaiting_agent());
        assert_eq!(
            state.queued_text_for_agent(Some((&thread_id, &comment_id))),
            format!(
                "## Thread {thread_id} · a.rs line 1 (RIGHT)\n\n```\ncontent\n```\n\nyou: first"
            )
        );
        assert_eq!(
            state
                .queued_text_for_agent(None)
                .matches("## Thread ")
                .count(),
            2
        );

        assert_eq!(state.mark_sent(Some((&thread_id, &comment_id))), 1);
        assert_eq!(state.queued_count(), 1);

        let follow_up_id = state
            .add_reply(&thread_id, "and this?".to_string())
            .expect("reply");
        assert_eq!(
            state.queued_text_for_agent(Some((&thread_id, &follow_up_id))),
            format!(
                "## Thread {thread_id} · a.rs line 1 (RIGHT) · awaiting your reply · earlier comments: 1\n\nyou: and this?"
            )
        );
        assert_eq!(state.mark_sent(Some((&thread_id, &follow_up_id))), 1);
        assert!(state.threads[0].awaiting_agent());
        assert_eq!(state.format_threads_for_export(true), "**a.rs**\n\nsecond");

        assert_eq!(state.mark_sent(None), 1);
        assert_eq!(state.mark_sent(None), 0);
    }

    #[test]
    fn test_hunks_only_view_keeps_thread_lines_and_top_line_when_toggled() {
        let numbered = |changed: usize| -> String {
            (1..=100)
                .map(|line| {
                    if line == changed {
                        format!("changed {line}\n")
                    } else {
                        format!("line {line}\n")
                    }
                })
                .collect()
        };
        let mut state = AppState::new(
            vec![FileDiff::from_contents(
                "a.rs".to_string(),
                numbered(0),
                numbered(50),
            )],
            None,
        );
        let top_line = |state: &AppState| {
            state.side_by_side_ref()[state.scroll as usize].line_number(DiffPanelFocus::New)
        };

        assert_eq!(state.total_lines(), 9);
        assert_eq!(
            state.line_stats(),
            LineStats {
                added: 1,
                removed: 1
            }
        );

        state.set_hunks_only(false, 20);
        assert_eq!((state.total_lines(), top_line(&state)), (100, Some(46)));
        state.set_hunks_only(true, 20);
        assert_eq!((state.total_lines(), state.scroll), (9, 0));

        let (thread_id, _) =
            state.add_thread("a.rs".to_string(), line_target(90), "why?".to_string());
        assert_eq!(state.total_lines(), 11);
        state.scroll = 9;
        assert_eq!(top_line(&state), Some(90));

        state.set_hunks_only(false, 0);
        assert_eq!(state.total_lines(), 100);
        assert_eq!(top_line(&state), Some(90));
        assert_eq!(state.get_hunks().len(), 1);

        state.set_hunks_only(true, 0);
        assert_eq!(top_line(&state), Some(90));
        assert_eq!(state.get_hunks().len(), 1);

        state.remove_thread(&thread_id);
        assert_eq!(state.total_lines(), 9);
    }

    #[test]
    fn test_replying_reopens_thread_and_open_thread_wins_over_resolved() {
        let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
        let (older_id, _) =
            state.add_thread("a.rs".to_string(), line_target(1), "first".to_string());
        state.toggle_thread_resolved(&older_id);
        assert!(state.threads[0].resolved);

        let (newer_id, _) =
            state.add_thread("a.rs".to_string(), line_target(1), "second".to_string());
        let found = |state: &AppState| {
            state
                .thread_at("a.rs", &line_target(1), true)
                .map(|t| t.id.clone())
        };
        assert_eq!(found(&state), Some(newer_id.clone()));

        state.toggle_thread_resolved(&newer_id);
        assert_eq!(found(&state), Some(older_id.clone()));

        state.add_reply(&older_id, "one more thing".to_string());
        assert!(!state.threads[0].resolved);
    }

    #[test]
    fn test_threads_persist_and_pick_up_external_replies() {
        let dir = TempDir::new().unwrap();
        let target = ReviewTarget::branch("main");
        let open_state = || {
            let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
            state.open_review_store(
                ReviewStore::for_repository(dir.path(), target.clone()).unwrap(),
                None,
            );
            state
        };
        let mut state = open_state();
        let (thread_id, _) =
            state.add_thread("a.rs".to_string(), line_target(1), "why?".to_string());
        state.mark_sent(None);
        assert_eq!(state.threads[0].anchor_text.as_deref(), Some("content"));
        let bodies = |state: &AppState| -> Vec<String> {
            state.threads[0]
                .comments
                .iter()
                .map(|c| c.body.clone())
                .collect()
        };
        let reply_as_agent = |body: &str| {
            ReviewStore::for_repository(dir.path(), target.clone())
                .unwrap()
                .update(None, |review| {
                    review.threads[0]
                        .add_agent_reply(Comment::agent(body.to_string(), "pi".to_string()))
                })
                .unwrap();
        };

        reply_as_agent("because");
        assert!(state.reload_review_if_changed(None, true));
        assert_eq!(bodies(&state), vec!["why?", "because"]);

        reply_as_agent("and also");
        state.add_reply(&thread_id, "ok".to_string());
        assert_eq!(bodies(&state), vec!["why?", "because", "and also", "ok"]);
        assert_eq!(
            bodies(&open_state()),
            vec!["why?", "because", "and also", "ok"]
        );

        // External viewed update and `clear()` refresh viewed files/hunks when `sync_viewed_files` is true,
        // while `sync_viewed_files = false` (PR mode) preserves in-memory `viewed_files`.
        let mut peer = open_state();
        peer.set_files_viewed(&[0], true, None);
        assert!(peer.toggle_hunk_viewed(0, 0, None));

        assert!(state.reload_review_if_changed(None, true));
        assert!(state.viewed_files.contains(&0));
        assert!(state
            .viewed_hunks
            .get("a.rs")
            .is_some_and(|hunks| hunks.contains(&0)));

        ReviewStore::for_repository(dir.path(), target.clone())
            .unwrap()
            .clear()
            .unwrap();
        assert!(state.reload_review_if_changed(None, true));
        assert!(state.threads.is_empty());
        assert!(state.viewed_files.is_empty());
        assert!(state.viewed_hunks.is_empty());

        // With `sync_viewed_files = false` (PR mode), external clear drops hunks but leaves GitHub-synced `viewed_files`.
        let mut peer_pr = open_state();
        peer_pr.set_files_viewed(&[0], true, None);
        assert!(peer_pr.toggle_hunk_viewed(0, 0, None));
        let mut pr_state = open_state();
        pr_state.viewed_files.insert(0);
        ReviewStore::for_repository(dir.path(), target)
            .unwrap()
            .clear()
            .unwrap();
        assert!(pr_state.reload_review_if_changed(None, false));
        assert!(pr_state.viewed_files.contains(&0));
        assert!(pr_state.viewed_hunks.is_empty());
    }

    #[test]
    fn test_reload_marks_removed_file_threads_outdated() {
        let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
        state.add_thread("a.rs".to_string(), line_target(1), "first".to_string());
        state.reload(vec![make_file_diff("b.rs")], None);
        assert_eq!(state.threads.len(), 1);
        assert!(state.threads[0].outdated);
    }

    fn python_file_diff(filename: &str, old_content: String) -> FileDiff {
        FileDiff::from_contents(
            filename.to_string(),
            old_content.clone(),
            format!("{old_content}added = True\n"),
        )
    }

    fn small_python_source() -> String {
        "def f():\n    return 1\n".to_string()
    }

    fn large_python_source() -> String {
        (0..60_000).map(|n| format!("value_{n} = {n}\n")).collect()
    }

    #[test]
    fn test_large_files_skip_whole_file_parsing_and_drop_stale_trees() {
        let mut state = AppState::new(
            vec![
                python_file_diff("a_small.py", small_python_source()),
                python_file_diff("b_large.py", large_python_source()),
            ],
            None,
        );

        assert!(!state.current_file_is_too_large_to_parse());
        assert!(!state.get_highlighters().1.is_empty());
        assert!(state.cached_trees.new_file_trees.contains_key("a_small.py"));

        state.select_file(1);
        assert!(state.current_file_is_too_large_to_parse());
        let (old_hl, new_hl) = state.get_highlighters();
        assert!(old_hl.is_empty() && new_hl.is_empty());
        assert!(!state.cached_trees.old_file_trees.contains_key("b_large.py"));
        assert!(!state.cached_trees.new_file_trees.contains_key("b_large.py"));

        let mut growing =
            AppState::new(vec![python_file_diff("a.py", small_python_source())], None);
        assert!(growing.cached_trees.new_file_trees.contains_key("a.py"));
        growing.reload(vec![python_file_diff("a.py", large_python_source())], None);
        growing.ensure_cache();
        assert!(!growing.cached_trees.old_file_trees.contains_key("a.py"));
        assert!(!growing.cached_trees.new_file_trees.contains_key("a.py"));
    }

    #[test]
    fn test_reload_clamps_focused_hunk_when_hunks_shrink() {
        let two_hunks = FileDiff::from_contents(
            "a.rs".to_string(),
            "a1\n".to_string() + &"same\n".repeat(12) + "b1\n",
            "a2\n".to_string() + &"same\n".repeat(12) + "b2\n",
        );
        let one_hunk = FileDiff::from_contents(
            "a.rs".to_string(),
            "a1\n".to_string() + &"same\n".repeat(12) + "b1\n",
            "a2\n".to_string() + &"same\n".repeat(12) + "b1\n",
        );

        let mut state = AppState::new(vec![two_hunks], None);
        assert_eq!(state.get_hunks().len(), 2);
        state.focused_hunk = Some(1);

        state.reload(vec![one_hunk], None);
        assert_eq!(state.get_hunks().len(), 1);
        assert_eq!(state.focused_hunk, Some(0));

        let no_hunks = FileDiff::from_contents(
            "a.rs".to_string(),
            "same\n".to_string(),
            "same\n".to_string(),
        );
        state.reload(vec![no_hunks], None);
        assert_eq!(state.focused_hunk, None);
    }

    #[test]
    fn test_reload_unmarks_changed_files_in_review_store_and_handles_corrupt_store() {
        let state_dir = TempDir::new().unwrap();
        let repo_dir = TempDir::new().unwrap();
        let diff_a = |new: &str| {
            FileDiff::from_contents("a.rs".to_string(), "old a\n".to_string(), new.to_string())
        };
        let diff_b = |new: &str| {
            FileDiff::from_contents("b.rs".to_string(), "old b\n".to_string(), new.to_string())
        };
        let target = ReviewTarget::branch("main");

        let mut state = AppState::new(vec![diff_a("v1\n"), diff_b("v1\n")], None);
        state.open_review_store(
            ReviewStore::in_state_dir(state_dir.path(), repo_dir.path(), target.clone()),
            None,
        );
        state.set_files_viewed(&[0, 1], true, None);
        assert!(state.toggle_hunk_viewed(0, 0, None));

        // Watch reload with `a.rs` modified unmarks the file and invalidates the modified hunk.
        state.reload(
            vec![diff_a("v2\n"), diff_b("v1\n")],
            Some(&HashSet::from(["a.rs".to_string()])),
        );
        assert!(!state.viewed_files.contains(&0));
        assert!(!state.viewed_hunks.contains_key("a.rs"));
        assert!(state.viewed_files.contains(&1));

        // Manual reload (`changed_files = None`) detects content change on `b.rs` via fingerprint.
        state.reload(vec![diff_a("v2\n"), diff_b("v2\n")], None);
        assert!(!state.viewed_files.contains(&1));

        // Corrupt/newer schema version records error without breaking in-memory toggles.
        let store = ReviewStore::in_state_dir(state_dir.path(), repo_dir.path(), target);
        store
            .update(None, |review| {
                review.viewed.set_file_state(
                    ViewedScope::Files,
                    "a.rs".to_string(),
                    ViewedFileState {
                        fingerprint: diff_fingerprint("old a\n", "v1\n"),
                        viewed: true,
                        hunks: BTreeSet::new(),
                    },
                );
            })
            .unwrap();
        let reviews_dir = std::fs::read_dir(state_dir.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("reviews");
        let review_json = std::fs::read_dir(&reviews_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .unwrap();
        let newer = std::fs::read_to_string(&review_json)
            .unwrap()
            .replace("\"version\": 1", "\"version\": 99");
        std::fs::write(&review_json, &newer).unwrap();

        let mut bad_state = AppState::new(vec![diff_a("v1\n")], None);
        bad_state.open_review_store(store, None);
        assert!(bad_state
            .review_store_error
            .as_deref()
            .is_some_and(|err| err.contains("schema version 99")));
        bad_state.set_files_viewed(&[0], true, None);
        assert!(bad_state.viewed_files.contains(&0));
        assert_eq!(std::fs::read_to_string(&review_json).unwrap(), newer);
    }

    #[test]
    fn test_unviewed_only_filters_viewed_files_and_empty_dirs_preserving_collapsed() {
        let make_diffs = || {
            vec![
                make_file_diff("README.md"),
                make_file_diff("collapsed/x.rs"),
                make_file_diff("nested/deep/file.rs"),
                make_file_diff("src/a.rs"),
                make_file_diff("src/b.rs"),
                make_file_diff("tests/t1.rs"),
                make_file_diff("tests/t2.rs"),
            ]
        };
        let mut state = AppState::new(make_diffs(), None);
        let visible_paths = |state: &AppState| -> Vec<String> {
            state
                .sidebar_visible
                .iter()
                .map(|&idx| state.sidebar_items[idx].path().to_string())
                .collect()
        };
        let file_idx = |state: &AppState, path: &str| {
            state
                .file_diffs
                .iter()
                .position(|d| d.filename == path)
                .unwrap()
        };

        state.toggle_directory("collapsed");
        let viewed = [
            file_idx(&state, "src/a.rs"),
            file_idx(&state, "tests/t1.rs"),
            file_idx(&state, "tests/t2.rs"),
        ];
        state.set_files_viewed(&viewed, true, None);
        state.set_unviewed_only(true);

        assert_eq!(state.unviewed_file_count(), 4);
        assert_eq!(
            visible_paths(&state),
            vec![
                "README.md",
                "collapsed",
                "nested/deep",
                "nested/deep/file.rs",
                "src",
                "src/b.rs",
            ]
        );

        let rest = [
            file_idx(&state, "README.md"),
            file_idx(&state, "collapsed/x.rs"),
            file_idx(&state, "nested/deep/file.rs"),
            file_idx(&state, "src/b.rs"),
        ];
        state.set_files_viewed(&rest, true, None);
        assert_eq!(state.unviewed_file_count(), 0);
        assert!(state.sidebar_visible.is_empty());
        assert_eq!(state.sidebar_selected, 0);
        assert_eq!(state.sidebar_scroll, 0);

        // Reloading with a changed file unmarks it and makes it reappear in the filtered tree.
        state.reload(
            make_diffs(),
            Some(&HashSet::from(["tests/t1.rs".to_string()])),
        );
        assert_eq!(visible_paths(&state), vec!["tests", "tests/t1.rs"]);

        // Disabling the filter restores all items while keeping manual `collapsed_dirs`.
        state.set_unviewed_only(false);
        assert!(visible_paths(&state).contains(&"tests/t2.rs".to_string()));
        assert!(visible_paths(&state).contains(&"collapsed".to_string()));
        assert!(!visible_paths(&state).contains(&"collapsed/x.rs".to_string()));
    }
}
