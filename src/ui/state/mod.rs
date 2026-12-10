mod diff;
mod review;
mod sidebar;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use crate::diff::highlight::FileHighlighter;
use crate::diff::{
    count_added_removed, get_current_branch, load_all_file_contents, load_file_content,
    load_selected_file_contents, ComputedDiff, DiffFullscreen, DiffQuery, DiffSide, DiffSource,
    DiffViewSettings, FileDiff,
};
use crate::review::{ReviewStore, StoreStamp, Thread, ViewedScope};
use crate::search::SearchState;
use crate::ui::coordinates::{Selection, ThreadHitRect};
use crate::ui::keybindings::KeyChord;
use crate::vcs::{StackedCommitInfo, StackedEntry, VcsBackend};

pub use diff::{find_thread_anchor_row, thread_row_span, DiffNavStop, HunkThreads, TreeCache};
pub use sidebar::{build_file_tree, is_child_path, SidebarItem};

use sidebar::build_sidebar_visible_indices;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum FocusedPanel {
    Sidebar,
    #[default]
    DiffView,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffFocus {
    Hunk(usize),
    Thread(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineSelectMode {
    Cursor,
    Range,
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
    pub pending_key: Option<KeyChord>,
    pub needs_reload: bool,
    pub watching: bool,
    pub diff_focus: Option<DiffFocus>,
    pub threads: Vec<Thread>,
    review_store: Option<ReviewStore>,
    review_store_stamp: Option<StoreStamp>,
    pub review_store_error: Option<String>,
    last_seen_head: Option<String>,
    pub stacked_mode: bool,
    pub stacked_commits: Vec<StackedEntry>,
    pub current_commit_index: usize,
    stacked_viewed_files: HashMap<String, HashSet<String>>,
    pub vcs_name: &'static str,
    pub current_branch: String,
    pub diff_reference: Option<String>,
    pub diff_panel_focus: Option<DiffSide>,
    pub selection: Selection,
    pub line_select: Option<LineSelectMode>,
    pub is_dragging: bool,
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
                #[expect(
                    clippy::print_stderr,
                    reason = "startup CLI warning before TUI enters raw mode"
                )]
                {
                    eprintln!(
                        "\x1b[93mwarning:\x1b[0m --focus file '{focus_path}' not found in diff, using first file"
                    );
                }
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
            pending_key: None,
            needs_reload: false,
            watching: false,
            diff_focus: None,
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
            diff_panel_focus: None,
            selection: Selection::default(),
            line_select: None,
            is_dragging: false,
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
        query: &DiffQuery,
        settings: DiffViewSettings,
        show_sidebar: bool,
        file_diffs: Vec<FileDiff>,
        backend: &dyn VcsBackend,
        focus_file: Option<&str>,
    ) -> Self {
        Self::for_repo_lazy(
            query,
            settings,
            show_sidebar,
            file_diffs,
            DiffSource::Eager,
            backend,
            focus_file,
        )
    }

    pub fn for_repo_lazy(
        query: &DiffQuery,
        settings: DiffViewSettings,
        show_sidebar: bool,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        backend: &dyn VcsBackend,
        focus_file: Option<&str>,
    ) -> Self {
        let mut state = Self::build_state(file_diffs, focus_file, settings, diff_source);
        state.show_sidebar = show_sidebar;
        state.set_vcs_name(backend.name());
        state.refresh_branch(backend);
        state.set_diff_reference(query.reference.as_ref().map(ToString::to_string));
        if state.current_file < state.file_diffs.len()
            && !state.file_diffs[state.current_file].loaded
        {
            let current = state.current_file;
            state.select_file_loaded(current, backend);
        }
        state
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

    pub fn refresh_branch(&mut self, backend: &dyn VcsBackend) {
        self.current_branch = get_current_branch(backend);
    }

    pub fn set_vcs_name(&mut self, name: &'static str) {
        self.vcs_name = name;
    }

    pub fn set_diff_reference(&mut self, reference: Option<String>) {
        self.diff_reference = reference;
    }

    pub fn init_stacked_mode(&mut self, entries: Vec<StackedEntry>) {
        self.enter_stacked_mode(entries, 0);
    }

    pub fn enter_stacked_mode(&mut self, entries: Vec<StackedEntry>, index: usize) {
        self.stacked_mode = !entries.is_empty();
        self.current_commit_index = index.min(entries.len().saturating_sub(1));
        self.stacked_commits = entries;
    }

    pub fn exit_stacked_mode(&mut self) {
        self.stacked_mode = false;
        self.stacked_commits.clear();
        self.current_commit_index = 0;
    }

    pub fn current_stacked_entry(&self) -> Option<&StackedEntry> {
        self.stacked_mode
            .then(|| self.stacked_commits.get(self.current_commit_index))
            .flatten()
    }

    pub fn current_commit(&self) -> Option<&StackedCommitInfo> {
        self.current_stacked_entry().and_then(StackedEntry::commit)
    }

    pub fn save_stacked_viewed_files(&mut self) {
        if !self.stacked_mode || self.review_store.is_some() {
            return;
        }
        if let Some(entry) = self.stacked_commits.get(self.current_commit_index) {
            let viewed_filenames: HashSet<String> = self
                .viewed_files
                .iter()
                .filter_map(|&idx| self.file_diffs.get(idx).map(|f| f.filename.clone()))
                .collect();
            self.stacked_viewed_files
                .insert(entry.viewed_key().to_string(), viewed_filenames);
        }
    }

    pub fn load_stacked_viewed_files(&mut self) {
        if !self.stacked_mode || self.review_store.is_some() {
            return;
        }
        if let Some(entry) = self.stacked_commits.get(self.current_commit_index) {
            if let Some(viewed_filenames) = self.stacked_viewed_files.get(entry.viewed_key()) {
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

    fn reload_persisted_viewed(
        &mut self,
        changed_files: Option<&HashSet<String>>,
        backend: Option<&dyn VcsBackend>,
    ) -> Option<crate::review::ViewedState> {
        let store = self.review_store.as_ref()?;
        let head = backend
            .and_then(VcsBackend::working_copy_review_id)
            .or_else(|| self.last_seen_head.clone());
        let unmark_scope = if !self.stacked_mode {
            Some(ViewedScope::Files)
        } else if self
            .current_stacked_entry()
            .is_some_and(StackedEntry::is_working_tree)
        {
            Some(ViewedScope::Commit(StackedEntry::WORKING_TREE_VIEWED_KEY))
        } else {
            None
        };
        let result = match (changed_files, unmark_scope) {
            (Some(changed), Some(scope)) => store
                .update(head.as_deref(), |review| {
                    review.viewed.unmark_files_viewed(scope, changed.iter());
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

        if let Some(persisted) = self.reload_persisted_viewed(changed_files, backend) {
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
        if self.line_select.is_some() {
            self.clear_selection();
        }

        self.refresh_thread_anchors();

        if !self.file_diffs.is_empty() {
            let total = self.total_lines();
            let max_scroll = total.saturating_sub(10).min(u16::MAX as usize) as u16;
            self.scroll = old_scroll.min(max_scroll);
            self.h_scroll = old_h_scroll;
            self.reconcile_diff_focus();
        } else {
            self.diff_focus = None;
        }
    }
}
