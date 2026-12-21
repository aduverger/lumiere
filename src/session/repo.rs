use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

use tree_sitter::Parser;

use crate::diff::context::get_language_context;
use crate::diff::github::{fetch_viewed_files, load_pr_file_diffs};
use crate::diff::highlight::{too_large_to_parse, FileHighlighter};
use crate::diff::{
    count_added_removed, get_current_branch, load_all_file_contents, load_file_content,
    load_lazy_file_diffs_with_warning, load_lazy_stacked_entry_diffs, load_selected_file_contents,
    ComputedDiff, DiffFullscreen, DiffLine, DiffQuery, DiffSettings, DiffSide, DiffSource,
    FileDiff, LineStats, PrInfo,
};
use crate::review::{
    resolve_review_target, AnnotationTarget, ReviewStore, StoreStamp, Thread, ViewedScope,
};
use crate::search::SearchState;
use crate::vcs::{CommitReference, StackedCommitInfo, StackedEntry, VcsBackend};

use super::{ReloadOutcome, ReviewSource, StackedState, TreeCache};

/// Headless per-repository review session state (files, diff/syntax caches,
/// review persistence, threads, viewed state, stacked commits, and reload).
///
/// Intentionally free of terminal/UI types so non-TUI frontends can reuse it in-process.
pub struct RepoSession {
    pub file_diffs: Vec<FileDiff>,
    pub diff_source: DiffSource,
    pub source: ReviewSource,
    pub diff_settings: DiffSettings,
    pub vcs_name: &'static str,
    pub current_branch: String,
    pub watching: bool,
    pub needs_reload: bool,
    pub total_added: usize,
    pub total_removed: usize,
    pub stats_ready: bool,
    pub viewed_files: HashSet<usize>,
    pub viewed_hunks: HashMap<String, HashSet<usize>>,
    stacked_viewed_files: HashMap<String, HashSet<String>>,
    pub threads: Vec<Thread>,
    pub(super) review_store: Option<ReviewStore>,
    pub(super) review_store_stamp: Option<StoreStamp>,
    pub review_store_error: Option<String>,
    pub(super) last_seen_head: Option<String>,
    pub(super) cached_diff: Option<ComputedDiff>,
    cached_highlighters: Option<(usize, FileHighlighter, FileHighlighter)>,
    pub cached_trees: TreeCache,
    pub search_state: SearchState,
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

impl RepoSession {
    pub fn new(file_diffs: Vec<FileDiff>, diff_settings: DiffSettings) -> Self {
        Self::build(
            file_diffs,
            diff_settings,
            DiffSource::Eager,
            ReviewSource::default(),
        )
    }

    pub fn build(
        file_diffs: Vec<FileDiff>,
        diff_settings: DiffSettings,
        diff_source: DiffSource,
        source: ReviewSource,
    ) -> Self {
        let (total_added, total_removed, stats_ready) =
            initial_total_stats(&file_diffs, &diff_source);
        Self {
            file_diffs,
            diff_source,
            source,
            diff_settings,
            vcs_name: "git",
            current_branch: "unknown".to_string(),
            watching: false,
            needs_reload: false,
            total_added,
            total_removed,
            stats_ready,
            viewed_files: HashSet::new(),
            viewed_hunks: HashMap::new(),
            stacked_viewed_files: HashMap::new(),
            threads: Vec::new(),
            review_store: None,
            review_store_stamp: None,
            review_store_error: None,
            last_seen_head: None,
            cached_diff: None,
            cached_highlighters: None,
            cached_trees: TreeCache::default(),
            search_state: SearchState::default(),
        }
    }

    pub fn for_source(
        source: ReviewSource,
        diff_settings: DiffSettings,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        backend: &dyn VcsBackend,
    ) -> Self {
        let mut session = Self::build(file_diffs, diff_settings, diff_source, source);
        session.vcs_name = backend.name();
        session.refresh_branch(backend);
        session
    }

    pub fn for_repo_lazy(
        query: DiffQuery,
        diff_settings: DiffSettings,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        backend: &dyn VcsBackend,
    ) -> Self {
        Self::for_source(
            ReviewSource::vcs(query, None),
            diff_settings,
            file_diffs,
            diff_source,
            backend,
        )
    }

    pub fn is_pr(&self) -> bool {
        self.source.is_pr()
    }

    pub fn pr_info(&self) -> Option<&PrInfo> {
        self.source.pr_info()
    }

    pub fn vcs_query(&self) -> Option<&DiffQuery> {
        self.source.query()
    }

    pub fn is_stacked(&self) -> bool {
        self.source.is_stacked()
    }

    pub fn stacked(&self) -> Option<&StackedState> {
        self.source.stacked()
    }

    pub fn current_stacked_entry(&self) -> Option<&StackedEntry> {
        self.source.current_stacked_entry()
    }

    pub fn current_commit(&self) -> Option<&StackedCommitInfo> {
        self.source.current_commit()
    }

    pub fn diff_reference(&self) -> Option<String> {
        self.source.display_reference()
    }

    pub fn refresh_branch(&mut self, backend: &dyn VcsBackend) {
        self.current_branch = get_current_branch(backend);
    }

    pub fn enter_stacked_mode(&mut self, entries: Vec<StackedEntry>, index: usize) {
        if let ReviewSource::Vcs { stacked, .. } = &mut self.source {
            *stacked = StackedState::new(entries, index);
        }
    }

    pub fn exit_stacked_mode(&mut self) {
        if let ReviewSource::Vcs { stacked, .. } = &mut self.source {
            *stacked = None;
        }
    }

    pub fn set_compare_reference(&mut self, reference: Option<CommitReference>) {
        self.save_stacked_viewed_files();
        if let ReviewSource::Vcs { query, stacked } = &mut self.source {
            query.reference = reference;
            *stacked = None;
        }
    }

    pub fn set_stacked_index(&mut self, new_index: usize) -> bool {
        let in_bounds = self
            .source
            .stacked()
            .is_some_and(|stacked| new_index < stacked.len());
        if !in_bounds {
            return false;
        }
        self.save_stacked_viewed_files();
        if let ReviewSource::Vcs {
            stacked: Some(stacked),
            ..
        } = &mut self.source
        {
            stacked.index = new_index;
            true
        } else {
            false
        }
    }

    pub fn ensure_file_loaded(&mut self, file_index: usize, backend: &dyn VcsBackend) -> bool {
        let Some(diff) = self.file_diffs.get_mut(file_index) else {
            return false;
        };
        load_file_content(diff, &self.diff_source, backend)
    }

    pub fn ensure_files_loaded(&mut self, indices: &[usize], backend: &dyn VcsBackend) -> bool {
        load_selected_file_contents(&mut self.file_diffs, indices, &self.diff_source, backend)
    }

    pub fn ensure_all_loaded(&mut self, backend: &dyn VcsBackend) {
        load_all_file_contents(&mut self.file_diffs, &self.diff_source, backend);
    }

    pub fn ensure_loaded_for_threads(&mut self, backend: &dyn VcsBackend) -> bool {
        if self.threads.is_empty() || matches!(self.diff_source, DiffSource::Eager) {
            return false;
        }
        let thread_files: HashSet<String> =
            self.threads.iter().map(|t| t.filename.clone()).collect();
        let indices: Vec<usize> = self
            .file_diffs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| (!d.loaded && thread_files.contains(&d.filename)).then_some(i))
            .collect();
        self.ensure_files_loaded(&indices, backend)
    }

    pub fn ensure_thread_file_loaded(&mut self, thread_id: &str, backend: &dyn VcsBackend) -> bool {
        let Some(filename) = self.thread_by_id(thread_id).map(|t| t.filename.as_str()) else {
            return false;
        };
        if let Some(idx) = self.file_diffs.iter().position(|f| f.filename == filename) {
            return self.ensure_file_loaded(idx, backend);
        }
        false
    }

    pub fn save_stacked_viewed_files(&mut self) {
        if !self.is_stacked() || self.review_store.is_some() {
            return;
        }
        if let Some(entry) = self.current_stacked_entry() {
            let key = entry.viewed_key().to_string();
            let viewed_filenames: HashSet<String> = self
                .viewed_files
                .iter()
                .filter_map(|&idx| self.file_diffs.get(idx).map(|f| f.filename.clone()))
                .collect();
            self.stacked_viewed_files.insert(key, viewed_filenames);
        }
    }

    pub fn load_stacked_viewed_files(&mut self) -> bool {
        if !self.is_stacked() || self.review_store.is_some() {
            return false;
        }
        let Some(key) = self
            .current_stacked_entry()
            .map(|entry| entry.viewed_key().to_string())
        else {
            return false;
        };
        if let Some(viewed_filenames) = self.stacked_viewed_files.get(&key) {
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
        true
    }

    pub fn sync_viewed_files_from_github(&mut self) -> bool {
        let Some(pr) = self.pr_info() else {
            return false;
        };
        let Ok(viewed_paths) = fetch_viewed_files(pr) else {
            return false;
        };
        self.viewed_files.clear();
        for (idx, diff) in self.file_diffs.iter().enumerate() {
            if viewed_paths.contains(&diff.filename) {
                self.viewed_files.insert(idx);
            }
        }
        true
    }

    pub fn cached_diff_for(&self, file_index: usize) -> bool {
        self.cached_diff
            .as_ref()
            .is_some_and(|c| c.file_index == file_index)
    }

    pub fn has_cached_diff(&self) -> bool {
        self.cached_diff.is_some()
    }

    pub fn pinned_ranges_changed(&self, file_index: usize) -> bool {
        self.cached_diff
            .as_ref()
            .is_some_and(|c| c.pinned_ranges != self.thread_line_ranges(file_index))
    }

    pub fn build_rows(&mut self, file_index: usize) {
        let diff = &self.file_diffs[file_index];
        let pinned_ranges = self.thread_line_ranges(file_index);
        self.cached_diff = Some(ComputedDiff::build(
            file_index,
            diff,
            &self.diff_settings,
            pinned_ranges,
        ));
        self.search_state.invalidate();
    }

    pub fn parse_syntax_trees(&mut self, file_index: usize) {
        let diff = &self.file_diffs[file_index];
        if self.file_is_too_large_to_parse(file_index) {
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

    pub fn thread_line_ranges(&self, file_index: usize) -> Vec<(DiffSide, RangeInclusive<usize>)> {
        let Some(diff) = self.file_diffs.get(file_index) else {
            return Vec::new();
        };
        if !self.diff_settings.hunks_only {
            return Vec::new();
        }
        self.threads
            .iter()
            .filter(|thread| thread.filename == diff.filename)
            .filter_map(|thread| match &thread.target {
                AnnotationTarget::LineRange {
                    side,
                    start_line,
                    end_line,
                } => Some((*side, *start_line..=*end_line)),
                AnnotationTarget::File => None,
            })
            .collect()
    }

    pub fn side_by_side_ref(&self) -> &[DiffLine] {
        self.cached_diff.as_ref().map_or(&[], |c| c.rows.as_slice())
    }

    pub fn unified_rows_ref(&self) -> &[DiffLine] {
        self.cached_diff
            .as_ref()
            .map_or(&[], |c| c.unified().rows.as_slice())
    }

    pub fn rows_ref(&self, unified: bool) -> &[DiffLine] {
        if unified {
            self.unified_rows_ref()
        } else {
            self.side_by_side_ref()
        }
    }

    pub fn hunks_ref(&self) -> &[usize] {
        self.cached_diff
            .as_ref()
            .map_or(&[], |c| c.hunks.as_slice())
    }

    pub fn unified_hunks_ref(&self) -> &[usize] {
        self.cached_diff
            .as_ref()
            .map_or(&[], |c| c.unified().hunks.as_slice())
    }

    pub fn hunks_for(&self, unified: bool) -> &[usize] {
        if unified {
            self.unified_hunks_ref()
        } else {
            self.hunks_ref()
        }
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

    pub fn update_search_matches(&mut self, fullscreen: DiffFullscreen, unified: bool) {
        let rows = self.cached_diff.as_ref().map_or(&[][..], |c| {
            if unified {
                c.unified().rows.as_slice()
            } else {
                c.rows.as_slice()
            }
        });
        self.search_state.sync(rows, fullscreen, unified);
    }

    pub fn get_highlighters(&mut self, file_index: usize) -> (&FileHighlighter, &FileHighlighter) {
        if !matches!(&self.cached_highlighters, Some((f, _, _)) if *f == file_index) {
            self.cached_highlighters = None;
        }
        let too_large = self.file_is_too_large_to_parse(file_index);
        let diff = &self.file_diffs[file_index];
        let (_, old_hl, new_hl) = self.cached_highlighters.get_or_insert_with(|| {
            let (old_hl, new_hl) = if too_large {
                (FileHighlighter::default(), FileHighlighter::default())
            } else {
                (
                    FileHighlighter::new(&diff.old_content, &diff.filename),
                    FileHighlighter::new(&diff.new_content, &diff.filename),
                )
            };
            (file_index, old_hl, new_hl)
        });
        (old_hl, new_hl)
    }

    pub fn file_is_too_large_to_parse(&self, file_index: usize) -> bool {
        self.file_diffs
            .get(file_index)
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
        self.search_state.invalidate();
    }

    /// Unified reload path for watch reloads, manual refreshes, compare target changes,
    /// and stacked commit navigation.
    pub fn reload_from_source(
        &mut self,
        backend: &dyn VcsBackend,
        changed_files: Option<&HashSet<String>>,
        active_file: usize,
        save_stacked_before: bool,
    ) -> Result<ReloadOutcome, String> {
        backend.refresh();

        match self.source.clone() {
            ReviewSource::GitHubPr(pr) => match load_pr_file_diffs(&pr, |_| {}) {
                Ok(file_diffs) => {
                    let next_file = self.reload_eager(file_diffs, changed_files, active_file);
                    self.refresh_branch(backend);
                    self.sync_viewed_files_from_github();
                    Ok(ReloadOutcome {
                        active_file: next_file,
                        warning: None,
                        should_start_stats: false,
                        files_reloaded: true,
                    })
                }
                Err(error) => {
                    self.needs_reload = false;
                    Err(error)
                }
            },
            ReviewSource::Vcs {
                query,
                stacked: Some(stacked),
            } => {
                if save_stacked_before {
                    self.save_stacked_viewed_files();
                }
                let Some(entry) = stacked.current() else {
                    self.needs_reload = false;
                    return Ok(ReloadOutcome {
                        active_file,
                        warning: None,
                        should_start_stats: false,
                        files_reloaded: false,
                    });
                };
                let (file_diffs, diff_source) =
                    load_lazy_stacked_entry_diffs(entry, query.file_filter.as_deref(), backend);
                let watch_changes = entry.is_working_tree().then_some(changed_files).flatten();
                let next_file = self.reload_with_review_target(
                    file_diffs,
                    diff_source,
                    watch_changes,
                    backend,
                    active_file,
                );
                self.refresh_branch(backend);
                self.load_stacked_viewed_files();
                Ok(ReloadOutcome {
                    active_file: next_file,
                    warning: None,
                    should_start_stats: true,
                    files_reloaded: true,
                })
            }
            ReviewSource::Vcs {
                query,
                stacked: None,
            } => {
                let (file_diffs, diff_source, warning) =
                    load_lazy_file_diffs_with_warning(&query, backend);
                let next_file = self.reload_with_review_target(
                    file_diffs,
                    diff_source,
                    changed_files,
                    backend,
                    active_file,
                );
                self.refresh_branch(backend);
                Ok(ReloadOutcome {
                    active_file: next_file,
                    warning,
                    should_start_stats: true,
                    files_reloaded: true,
                })
            }
        }
    }

    fn reload_with_review_target(
        &mut self,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        changed_files: Option<&HashSet<String>>,
        backend: &dyn VcsBackend,
        active_file: usize,
    ) -> usize {
        let next_target = resolve_review_target(self.vcs_query(), None, backend);
        let target_changed = self
            .review_target()
            .is_some_and(|current| current != &next_target);
        if target_changed {
            self.detach_review_store();
            let next_file = self.reload_lazy(file_diffs, diff_source, None, backend, active_file);
            self.attach_review_store(next_target, backend);
            next_file
        } else {
            self.reload_lazy(file_diffs, diff_source, changed_files, backend, active_file)
        }
    }

    pub fn reload_eager(
        &mut self,
        file_diffs: Vec<FileDiff>,
        changed_files: Option<&HashSet<String>>,
        active_file: usize,
    ) -> usize {
        self.diff_source = DiffSource::Eager;
        self.reload_inner(file_diffs, changed_files, None, active_file)
    }

    pub fn reload_lazy(
        &mut self,
        file_diffs: Vec<FileDiff>,
        diff_source: DiffSource,
        changed_files: Option<&HashSet<String>>,
        backend: &dyn VcsBackend,
        active_file: usize,
    ) -> usize {
        self.diff_source = diff_source;
        self.reload_inner(file_diffs, changed_files, Some(backend), active_file)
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
        let unmark_scope = if !self.is_stacked() {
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
        active_file: usize,
    ) -> usize {
        let old_filename = self.file_diffs.get(active_file).map(|f| f.filename.clone());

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

        let mut next_file = old_filename
            .and_then(|name| self.file_diffs.iter().position(|f| f.filename == name))
            .unwrap_or(0);
        if next_file >= self.file_diffs.len() && !self.file_diffs.is_empty() {
            next_file = self.file_diffs.len() - 1;
        }

        if let Some(backend) = backend {
            if !self.file_diffs.is_empty() {
                self.ensure_file_loaded(next_file, backend);
            }
            self.ensure_loaded_for_threads(backend);
        }

        self.needs_reload = false;
        self.cached_trees.old_file_trees.clear();
        self.cached_trees.new_file_trees.clear();
        self.refresh_thread_anchors();

        next_file
    }
}
