use std::collections::HashSet;
use std::fmt::Write;

use crate::diff::{
    compute_hunk_fingerprints, compute_side_by_side, find_hunk_starts, match_viewed_hunks,
    HunkFingerprint,
};
use crate::review::{
    anchor_context_for, anchor_text_for, diff_fingerprint, refresh_anchors, AnnotationTarget,
    Comment, CommentState, ReviewStore, ReviewTarget, Thread, ViewedFileState, ViewedScope,
    ViewedState,
};
use crate::vcs::VcsBackend;

use super::AppState;

impl AppState {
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
        self.reconcile_diff_focus();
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
                self.reconcile_diff_focus();
            }
            Err(error) => self.review_store_error = Some(error),
        }
    }

    pub(super) fn stop_saving_review(&mut self, error: String) {
        self.review_store = None;
        self.review_store_stamp = None;
        self.review_store_error = Some(error);
    }

    fn current_viewed_commit(&self) -> Option<String> {
        self.current_stacked_entry()
            .map(|entry| entry.viewed_key().to_string())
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

    pub(super) fn apply_viewed_state(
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
            self.apply_persisted_viewed_entries(entries, backend, sync_viewed_files);
        }
        if sync_viewed_files && self.unviewed_only {
            self.rebuild_sidebar_visible();
        }
    }

    fn apply_persisted_viewed_entries(
        &mut self,
        entries: &std::collections::BTreeMap<String, ViewedFileState>,
        backend: Option<&dyn VcsBackend>,
        sync_viewed_files: bool,
    ) {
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
        if candidate_indices.is_empty() {
            return;
        }
        if let Some(backend) = backend {
            self.ensure_files_loaded(&candidate_indices, backend);
        }
        for idx in candidate_indices {
            let diff = &self.file_diffs[idx];
            let Some(entry) = entries.get(&diff.filename) else {
                continue;
            };
            let matches_fingerprint = sync_viewed_files
                && entry.viewed
                && entry.fingerprint == diff_fingerprint(&diff.old_content, &diff.new_content);
            if matches_fingerprint {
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
                self.reconcile_diff_focus();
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

    pub(super) fn refresh_thread_anchors(&mut self) {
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
        self.add_thread_with_state(filename, target, body, CommentState::Queued)
    }

    pub fn add_thread_with_state(
        &mut self,
        filename: String,
        target: AnnotationTarget,
        body: String,
        state: CommentState,
    ) -> (String, String) {
        let anchor_text = anchor_text_for(&self.file_diffs, &filename, &target);
        let (context_before, context_after) =
            anchor_context_for(&self.file_diffs, &filename, &target);
        let comment = Comment::human(body, state);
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
        self.reconcile_diff_focus();
        ids
    }

    pub fn add_reply(&mut self, thread_id: &str, body: String) -> Option<String> {
        self.add_reply_with_state(thread_id, body, CommentState::Queued)
    }

    pub fn add_reply_with_state(
        &mut self,
        thread_id: &str,
        body: String,
        state: CommentState,
    ) -> Option<String> {
        let comment = Comment::human(body, state);
        let comment_id = comment.id.clone();
        self.change_threads(|threads| {
            let thread = threads.iter_mut().find(|thread| thread.id == thread_id)?;
            thread.comments.push(comment.clone());
            thread.resolved = false;
            thread.mark_read();
            Some(())
        })?;
        self.reconcile_diff_focus();
        Some(comment_id)
    }

    pub fn update_comment(
        &mut self,
        thread_id: &str,
        comment_id: &str,
        body: &str,
        state: CommentState,
    ) {
        self.change_threads(|threads| {
            let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) else {
                return;
            };
            if let Some(comment) = thread.comments.iter_mut().find(|c| c.id == comment_id) {
                body.clone_into(&mut comment.body);
                comment.state = state;
                if state != CommentState::Draft {
                    comment.touch();
                }
            }
            if state != CommentState::Draft {
                thread.mark_read();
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
        self.reconcile_diff_focus();
    }

    pub fn remove_thread(&mut self, thread_id: &str) {
        self.change_threads(|threads| threads.retain(|thread| thread.id != thread_id));
        self.reconcile_diff_focus();
    }

    pub fn toggle_thread_resolved(&mut self, thread_id: &str) {
        self.change_threads(|threads| {
            if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
                thread.resolved = !thread.resolved;
                if thread.resolved {
                    thread.mark_read();
                }
            }
        });
        self.reconcile_diff_focus();
    }

    pub fn unread_thread_count(&self) -> usize {
        self.threads
            .iter()
            .filter(|thread| thread.has_unread())
            .count()
    }

    pub fn mark_thread_read(&mut self, thread_id: &str) -> bool {
        if self
            .thread_by_id(thread_id)
            .is_none_or(|thread| !thread.comments.iter().any(|comment| comment.unread))
        {
            return false;
        }
        self.change_threads(|threads| {
            threads
                .iter_mut()
                .find(|thread| thread.id == thread_id)
                .is_some_and(Thread::mark_read)
        })
    }

    pub fn toggle_thread_read(&mut self, thread_id: &str) -> Option<bool> {
        let should_mark_read = {
            let thread = self.thread_by_id(thread_id)?;
            if thread.has_unread() {
                true
            } else if !thread.resolved && thread.has_agent_reply() {
                false
            } else {
                return None;
            }
        };
        let changed = self.change_threads(|threads| {
            let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) else {
                return false;
            };
            if should_mark_read {
                thread.mark_read()
            } else {
                thread.mark_latest_agent_unread()
            }
        });
        changed.then_some(!should_mark_read)
    }

    pub fn draft_count(&self) -> usize {
        self.threads.iter().map(Thread::draft_count).sum()
    }

    pub fn queued_count(&self) -> usize {
        self.threads.iter().map(Thread::queued_count).sum()
    }

    pub fn queued_text_for_agent(&self, only: Option<(&str, &str)>) -> (String, bool) {
        let mut sections = Vec::new();
        let mut has_earlier_comments = false;
        for thread in &self.threads {
            let comments: Vec<&Comment> = thread
                .comments
                .iter()
                .filter(|comment| {
                    comment.is_queued()
                        && only.is_none_or(|(thread_id, comment_id)| {
                            thread.id == thread_id && comment.id == comment_id
                        })
                })
                .collect();
            if comments.is_empty() {
                continue;
            }
            let (text, has_earlier) = thread.describe_for_prompt(comments.into_iter());
            has_earlier_comments |= has_earlier;
            sections.push(text);
        }
        (sections.join("\n\n"), has_earlier_comments)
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
            let _ = write!(result, "# {reference}\n\n");
        }

        let mut is_first = true;
        for thread in &self.threads {
            let comments: Vec<&Comment> = thread
                .comments
                .iter()
                .filter(|comment| comment.is_queued() || (!only_queued && !comment.is_draft()))
                .collect();
            if comments.is_empty() {
                continue;
            }
            if !is_first {
                result.push_str("---\n\n");
            }
            is_first = false;

            let _ = write!(result, "**{}**", thread.filename);
            if let Some(line_reference) = thread.line_reference() {
                let _ = write!(result, " {line_reference}");
            }
            result.push_str("\n\n");

            let names_authors = !only_queued && thread.comments.len() > 1;
            for comment in comments {
                if names_authors {
                    let _ = write!(result, "{}: ", comment.author_name);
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
