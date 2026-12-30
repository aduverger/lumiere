use std::collections::{HashMap, HashSet};

use tree_sitter::{Parser, Tree};

use crate::diff::context::get_language_context;
use crate::diff::github::{ensure_pr_commits_local, fetch_pr_info, fetch_viewed_files};
use crate::diff::highlight::{too_large_to_parse, FileHighlighter};
use crate::diff::{
    count_added_removed, get_current_branch, load_file_content, load_lazy_file_diffs_with_warning,
    load_lazy_stacked_entry_diffs, load_selected_file_contents, resolve_stacked_entries,
    ComputedDiff, DiffFullscreen, DiffLine, DiffQuery, DiffRows, DiffScope, DiffSettings, DiffSide,
    DiffSource, FileDiff, HunkFingerprint, HunkLineSpan, LineStats, PrInfo,
};
use crate::review::{
    resolve_review_target, AnnotationTarget, ReviewStore, StoreStamp, Thread, ViewedScope,
};
use crate::search::SearchState;
use crate::vcs::{CommitReference, StackedCommitInfo, StackedEntry, VcsBackend};

use super::cache::{estimate_trees_bytes, FileCache};
use super::{ReloadOutcome, ReviewSource, StackedState};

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
    pub viewed_hunks: HashMap<String, HashSet<HunkFingerprint>>,
    stacked_viewed_files: HashMap<String, HashSet<String>>,
    pub threads: Vec<Thread>,
    pub(super) review_store: Option<ReviewStore>,
    pub(super) review_store_stamp: Option<StoreStamp>,
    pub review_store_error: Option<String>,
    pub(super) last_seen_head: Option<String>,
    pub(super) file_cache: FileCache,
    diff_scope: Option<(usize, DiffScope)>,
    pub search_state: SearchState,
}

fn parse_file_trees(diff: &FileDiff) -> (Option<Tree>, Option<Tree>, usize) {
    if too_large_to_parse(&diff.old_content, &diff.new_content) {
        return (None, None, 0);
    }
    let Some(lang_ctx) = get_language_context(&diff.filename) else {
        return (None, None, 0);
    };
    let mut parser = Parser::new();
    if parser.set_language(&lang_ctx.language).is_err() {
        return (None, None, 0);
    }
    let old_tree = parser.parse(&diff.old_content, None);
    let new_tree = parser.parse(&diff.new_content, None);
    let bytes = estimate_trees_bytes(
        old_tree.as_ref(),
        diff.old_content.len(),
        new_tree.as_ref(),
        diff.new_content.len(),
    );
    (old_tree, new_tree, bytes)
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
            file_cache: FileCache::default(),
            diff_scope: None,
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

    pub fn vcs_query(&self) -> &DiffQuery {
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
        self.source.stacked = StackedState::new(entries, index);
    }

    pub fn exit_stacked_mode(&mut self) {
        self.source.stacked = None;
    }

    pub fn set_compare_reference(&mut self, reference: Option<CommitReference>) {
        self.save_stacked_viewed_files();
        self.source.query.reference = reference;
        self.source.stacked = None;
        self.source.pr = None;
    }

    pub fn set_stacked_index(&mut self, new_index: usize) -> bool {
        let Some(stacked) = self.source.stacked.as_ref() else {
            return false;
        };
        if new_index >= stacked.len() {
            return false;
        }
        self.save_stacked_viewed_files();
        if let Some(stacked) = &mut self.source.stacked {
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
        let loaded = load_file_content(diff, &self.diff_source, backend);
        if loaded {
            self.file_cache.remove(file_index);
        }
        loaded
    }

    fn load_unloaded_indices(&mut self, unloaded: Vec<usize>, backend: &dyn VcsBackend) -> bool {
        if unloaded.is_empty() {
            return false;
        }
        let loaded = load_selected_file_contents(
            &mut self.file_diffs,
            &unloaded,
            &self.diff_source,
            backend,
        );
        if loaded {
            for idx in unloaded {
                self.file_cache.remove(idx);
            }
        }
        loaded
    }

    pub fn ensure_files_loaded(&mut self, indices: &[usize], backend: &dyn VcsBackend) -> bool {
        let unloaded: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| self.file_diffs.get(i).is_some_and(|d| !d.loaded))
            .collect();
        self.load_unloaded_indices(unloaded, backend)
    }

    pub fn ensure_all_loaded(&mut self, backend: &dyn VcsBackend) {
        let unloaded: Vec<usize> = self
            .file_diffs
            .iter()
            .enumerate()
            .filter_map(|(i, d)| (!d.loaded).then_some(i))
            .collect();
        self.load_unloaded_indices(unloaded, backend);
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

    pub fn activate_file_cache(&mut self, file_index: usize) {
        if self.file_cache.activate(file_index) {
            self.search_state.invalidate();
        }
    }

    pub fn diff_scope_for(&self, file_index: usize) -> &DiffScope {
        static FULL_FILE: DiffScope = DiffScope::FullFile;
        match &self.diff_scope {
            Some((idx, scope)) if *idx == file_index => scope,
            _ => &FULL_FILE,
        }
    }

    /// Sets or clears an optional per-file [`DiffScope`], invalidating only the affected
    /// file's computed diff rows while keeping syntax highlighters and ASTs warm.
    pub fn set_diff_scope(&mut self, scope: Option<(usize, DiffScope)>) -> bool {
        let normalized = scope.filter(|(_, s)| !s.is_full_file());
        if self.diff_scope == normalized {
            return false;
        }
        let previous_file = self.diff_scope.as_ref().map(|(idx, _)| *idx);
        let next_file = normalized.as_ref().map(|(idx, _)| *idx);
        self.diff_scope = normalized;
        for idx in [previous_file, next_file].into_iter().flatten() {
            self.file_cache.clear_diff(idx);
        }
        self.search_state.invalidate();
        true
    }

    pub fn hunk_fingerprints_ref(&self) -> &[HunkFingerprint] {
        self.file_cache
            .active_diff()
            .map_or(&[], ComputedDiff::hunk_fingerprints)
    }

    pub fn hunk_fingerprint(&self, displayed_idx: usize) -> Option<&HunkFingerprint> {
        self.hunk_fingerprints_ref().get(displayed_idx)
    }

    pub fn hunk_index_for_fingerprint(&self, fp: &HunkFingerprint) -> Option<usize> {
        let fps = self.hunk_fingerprints_ref();
        fps.iter()
            .position(|candidate| candidate == fp)
            .or_else(|| {
                fps.iter()
                    .position(|candidate| candidate.change == fp.change)
            })
    }

    pub fn cached_diff_for(&self, file_index: usize) -> bool {
        self.file_cache.diff(file_index).is_some_and(|c| {
            c.settings == self.diff_settings && c.scope == *self.diff_scope_for(file_index)
        })
    }

    pub fn has_cached_diff(&self) -> bool {
        self.file_cache.active_diff().is_some()
    }

    pub fn pinned_ranges_changed(&self, file_index: usize) -> bool {
        self.file_cache
            .diff(file_index)
            .is_some_and(|c| c.pinned_ranges != self.thread_line_ranges(file_index))
    }

    pub fn build_rows(&mut self, file_index: usize) {
        let diff = &self.file_diffs[file_index];
        let pinned_ranges = self.thread_line_ranges(file_index);
        let scope = self.diff_scope_for(file_index).clone();
        let computed = ComputedDiff::build(diff, &self.diff_settings, pinned_ranges, scope);
        self.file_cache.set_diff(file_index, computed);
        self.search_state.invalidate();
    }

    pub fn ensure_syntax_trees(&mut self, file_index: usize) {
        if self.file_cache.has_trees(file_index) {
            return;
        }
        let (old_tree, new_tree, bytes) = parse_file_trees(&self.file_diffs[file_index]);
        self.file_cache
            .set_trees(file_index, old_tree, new_tree, bytes);
    }

    pub fn syntax_tree(&self, file_index: usize, side: DiffSide) -> Option<&Tree> {
        self.file_cache.syntax_tree(file_index, side)
    }

    pub fn thread_line_ranges(&self, file_index: usize) -> Vec<HunkLineSpan> {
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
        self.file_cache
            .active_diff()
            .map_or(&[], |c| c.rows.as_slice())
    }

    pub fn rows_for(&self, unified: bool) -> DiffRows<'_> {
        self.file_cache
            .active_diff()
            .map_or(DiffRows::EMPTY, |c| c.rows_for(unified))
    }

    pub fn hunks_ref(&self) -> &[usize] {
        self.file_cache
            .active_diff()
            .map_or(&[], |c| c.hunks.as_slice())
    }

    pub fn hunks_for(&self, unified: bool) -> &[usize] {
        self.file_cache.active_diff().map_or(&[], |c| {
            if unified {
                c.unified().hunks.as_slice()
            } else {
                c.hunks.as_slice()
            }
        })
    }

    pub fn line_stats(&self) -> LineStats {
        self.file_cache
            .active_diff()
            .map_or_else(LineStats::default, |c| c.stats)
    }

    pub fn max_line_widths(&self) -> (usize, usize) {
        self.file_cache
            .active_diff()
            .map_or((0, 0), |c| (c.max_old_width, c.max_new_width))
    }

    pub fn update_search_matches(&mut self, fullscreen: DiffFullscreen, unified: bool) {
        let rows = self
            .file_cache
            .active_diff()
            .map_or(DiffRows::EMPTY, |c| c.rows_for(unified));
        self.search_state.sync(rows, fullscreen, unified);
    }

    pub fn get_highlighters(&mut self, file_index: usize) -> (&FileHighlighter, &FileHighlighter) {
        let too_large = self.file_is_too_large_to_parse(file_index);
        let diff = &self.file_diffs[file_index];
        self.file_cache.get_or_insert_highlighters(file_index, || {
            if too_large {
                (FileHighlighter::default(), FileHighlighter::default())
            } else {
                (
                    FileHighlighter::new(&diff.old_content, &diff.filename),
                    FileHighlighter::new(&diff.new_content, &diff.filename),
                )
            }
        })
    }

    pub fn file_is_too_large_to_parse(&self, file_index: usize) -> bool {
        self.file_diffs
            .get(file_index)
            .is_some_and(|diff| too_large_to_parse(&diff.old_content, &diff.new_content))
    }

    pub fn highlighters_ref(&self) -> Option<(&FileHighlighter, &FileHighlighter)> {
        self.file_cache.active_highlighters()
    }

    pub fn invalidate_cache(&mut self) {
        self.file_cache.clear();
        self.search_state.invalidate();
    }

    #[cfg(test)]
    pub fn file_cache_presence(&self, file_index: usize) -> (bool, bool, bool) {
        (
            self.file_cache.diff(file_index).is_some(),
            self.file_cache.has_highlighters(file_index),
            self.file_cache.has_trees(file_index),
        )
    }

    /// Refreshes PR metadata and fetches any newly pushed commits locally.
    /// Returns `Ok(true)` when a PR session was refreshed, `Ok(false)` for non-PR sessions.
    pub fn refresh_pr(&mut self, backend: &dyn VcsBackend) -> Result<bool, String> {
        let Some(pr) = self.source.pr.clone() else {
            return Ok(false);
        };
        let repo_slug = format!("{}/{}", pr.repo_owner, pr.repo_name);
        let updated = fetch_pr_info(&pr.number.to_string(), Some(&repo_slug), None)?;
        ensure_pr_commits_local(&updated, backend)?;
        let reference = updated.commit_reference();
        self.source.query.reference = Some(reference.clone());
        if let Some(stacked) = &self.source.stacked {
            let entries = resolve_stacked_entries(
                Some(&reference),
                self.source.query.file_filter.as_deref(),
                backend,
            )?;
            self.source.stacked = StackedState::new(entries, stacked.index);
        }
        self.source.pr = Some(updated);
        Ok(true)
    }

    /// Unified reload path for watch reloads, manual refreshes, compare target changes,
    /// and stacked commit navigation.
    pub fn reload_from_source(
        &mut self,
        backend: &dyn VcsBackend,
        changed_files: Option<&HashSet<String>>,
        active_file: usize,
        save_stacked_before: bool,
    ) -> ReloadOutcome {
        backend.refresh();

        let query = self.source.query.clone();
        if let Some(stacked) = self.source.stacked.clone() {
            if save_stacked_before {
                self.save_stacked_viewed_files();
            }
            let Some(entry) = stacked.current() else {
                self.needs_reload = false;
                return ReloadOutcome {
                    active_file,
                    warning: None,
                    should_start_stats: false,
                    files_reloaded: false,
                };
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
            return ReloadOutcome {
                active_file: next_file,
                warning: None,
                should_start_stats: true,
                files_reloaded: true,
            };
        }

        let (file_diffs, diff_source, warning) = load_lazy_file_diffs_with_warning(&query, backend);
        let next_file = self.reload_with_review_target(
            file_diffs,
            diff_source,
            changed_files,
            backend,
            active_file,
        );
        self.refresh_branch(backend);
        ReloadOutcome {
            active_file: next_file,
            warning,
            should_start_stats: true,
            files_reloaded: true,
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
        let next_target = resolve_review_target(Some(self.vcs_query()), self.pr_info(), backend);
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
        self.diff_scope = None;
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
        self.refresh_thread_anchors();

        next_file
    }
}
