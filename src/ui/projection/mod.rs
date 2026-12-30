mod navigator;
mod pixels;
mod render;
mod scene;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::layout::Size;

use crate::diff::{resolve_diff_tree_pair, DiffSide, DiffSource, HunkLineSpan};
use crate::projection::{
    CargoTargetMode, ChangedFileSnapshot, ImpactJob, ImpactMode, ImpactModel, ImpactWorker,
    TierFileSlice,
};
use crate::ui::state::AppState;
use crate::vcs::{TreeRef, VcsBackend};

/// Trailing quiet window before `--watch` reloads kick off a fresh Impact indexer run,
/// preventing wasted CPU while a coding agent streams a burst of edits.
pub(crate) const IMPACT_WATCH_DEBOUNCE: Duration = Duration::from_secs(2);

pub(crate) use self::navigator::{ImpactPickerEntry, SliceKey};
pub(crate) use self::render::render_impact_frame;

use self::navigator::ImpactNavigator;
use self::pixels::GraphicsProbe;
use self::scene::ImpactScene;

pub(crate) const fn scroll_range_into_view(
    scroll: u16,
    start: u16,
    end: u16,
    view_len: u16,
) -> u16 {
    if start < scroll {
        start
    } else if end > scroll.saturating_add(view_len) {
        end.saturating_sub(view_len)
    } else {
        scroll
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectionLaunchConfig {
    pub enabled: bool,
    pub mode: ImpactMode,
    pub cargo_target: CargoTargetMode,
    pub indexer: Option<Vec<String>>,
    pub precomputed_scip: Option<(PathBuf, PathBuf)>,
}

#[derive(Clone, Debug)]
pub(crate) struct FocusedSymbolAnchor {
    pub(crate) path: String,
    pub(crate) start_line: usize,
    pub(crate) hunk_spans: Vec<HunkLineSpan>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveView {
    CodeDiff,
    Impact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImpactPaneMode {
    Visual,
    CodeDiff,
}

struct CachedImpactScene {
    slice_key: SliceKey,
    pane_size: Size,
    model_gen: u64,
    scene: ImpactScene,
}

pub(crate) struct ProjectionSession {
    pub(crate) active_view: ActiveView,
    pub(crate) pane_mode: ImpactPaneMode,
    pub(crate) navigator: ImpactNavigator,
    pub(crate) model: Option<ImpactModel>,
    pub(crate) error: Option<String>,
    pub(crate) indexing: bool,
    pub(crate) focused_card: usize,
    pub(crate) visual_scroll_x: u16,
    pub(crate) visual_scroll_y: u16,
    pub(crate) visual_max_scroll_y: u16,
    pub(crate) visual_focus_dirty: bool,
    pub(crate) applied_diff_slice: Option<SliceKey>,
    pub(crate) graphics: GraphicsProbe,
    mode: ImpactMode,
    cargo_target: CargoTargetMode,
    override_indexer: Option<Vec<String>>,
    precomputed_scip: Option<(PathBuf, PathBuf)>,
    worker: Option<ImpactWorker>,
    requested_once: bool,
    pending_watch_refresh: Option<Instant>,
    min_generation: u64,
    model_generation: u64,
    scene_cache: Option<CachedImpactScene>,
    #[cfg(test)]
    scene_build_count: usize,
}

impl ProjectionSession {
    pub(crate) fn new(config: ProjectionLaunchConfig) -> Self {
        Self {
            active_view: ActiveView::CodeDiff,
            pane_mode: ImpactPaneMode::Visual,
            navigator: ImpactNavigator::default(),
            model: None,
            error: None,
            indexing: false,
            focused_card: 0,
            visual_scroll_x: 0,
            visual_scroll_y: 0,
            visual_max_scroll_y: 0,
            visual_focus_dirty: false,
            applied_diff_slice: None,
            graphics: GraphicsProbe::Unprobed,
            mode: config.mode,
            cargo_target: config.cargo_target,
            override_indexer: config.indexer,
            precomputed_scip: config.precomputed_scip,
            worker: None,
            requested_once: false,
            pending_watch_refresh: None,
            min_generation: 0,
            model_generation: 0,
            scene_cache: None,
            #[cfg(test)]
            scene_build_count: 0,
        }
    }

    pub(crate) fn probe_graphics_once(&mut self) {
        self.graphics.probe_once();
    }

    pub(crate) fn clear_direct_kitty_if_visible(&mut self) {
        self.graphics.clear_direct_kitty_if_visible();
    }

    pub(crate) fn is_impact_active(&self) -> bool {
        self.active_view == ActiveView::Impact
    }

    pub(crate) fn is_impact_code_diff(&self) -> bool {
        self.active_view == ActiveView::Impact
            && self.pane_mode == ImpactPaneMode::CodeDiff
            && self.active_slice().is_some()
    }

    pub(crate) fn is_impact_code_diff_for_file(&self, current_filename: Option<&str>) -> bool {
        self.active_view == ActiveView::Impact
            && self.pane_mode == ImpactPaneMode::CodeDiff
            && self
                .active_slice()
                .is_some_and(|slice| current_filename == Some(slice.path.as_str()))
    }

    pub(crate) fn is_impact_visual_for_file(&self, current_filename: Option<&str>) -> bool {
        self.active_view == ActiveView::Impact
            && !self.is_impact_code_diff_for_file(current_filename)
    }

    pub(crate) fn model_generation(&self) -> u64 {
        self.model_generation
    }

    pub(crate) fn has_requested_impact(&self) -> bool {
        self.requested_once
    }

    pub(crate) fn has_pending_watch_refresh(&self) -> bool {
        self.pending_watch_refresh.is_some()
    }

    pub(crate) fn is_indexing_or_pending(&self) -> bool {
        self.indexing || self.pending_watch_refresh.is_some()
    }

    pub(crate) fn active_slice(&self) -> Option<&TierFileSlice> {
        let (tier, path) = self.navigator.active_slice.as_ref()?;
        self.model.as_ref()?.slice(*tier, path)
    }

    /// Returns `(path, optional_start_line)` for the active Impact slice (preferring the
    /// focused card's line when it belongs to the active slice, else the top symbol in the slice).
    pub(crate) fn active_slice_target(&self) -> Option<(String, Option<usize>)> {
        let slice = self.active_slice()?;
        let focused_line = self
            .scene_cache
            .as_ref()
            .and_then(|c| c.scene.cards.get(self.focused_card))
            .filter(|card| card.path == slice.path)
            .map(|card| card.start_line);
        let fallback_line = slice
            .symbol_ids
            .first()
            .and_then(|id| self.model.as_ref()?.symbols.get(id))
            .map(|sym| sym.start_line);
        Some((slice.path.clone(), focused_line.or(fallback_line)))
    }

    /// Returns the diff anchor `(path, start_line, hunk_spans)` for the currently focused card in
    /// the Call Graph, falling back to the active slice's top symbol if no scene is built yet.
    pub(crate) fn focused_symbol_anchor(&self) -> Option<FocusedSymbolAnchor> {
        let model = self.model.as_ref()?;
        if let Some(card) = self
            .scene_cache
            .as_ref()
            .and_then(|c| c.scene.cards.get(self.focused_card))
        {
            if let Some(sym) = model.symbols.get(&card.symbol_id) {
                return Some(FocusedSymbolAnchor {
                    path: sym.path.clone(),
                    start_line: sym.start_line,
                    hunk_spans: sym
                        .change
                        .as_ref()
                        .map_or_else(Vec::new, |c| c.hunk_spans.clone()),
                });
            }
            if !card.path.is_empty() {
                return Some(FocusedSymbolAnchor {
                    path: card.path.clone(),
                    start_line: card.start_line,
                    hunk_spans: Vec::new(),
                });
            }
        }
        let slice = self.active_slice()?;
        let sym = slice
            .symbol_ids
            .first()
            .and_then(|id| model.symbols.get(id))?;
        Some(FocusedSymbolAnchor {
            path: sym.path.clone(),
            start_line: sym.start_line,
            hunk_spans: sym
                .change
                .as_ref()
                .map_or_else(Vec::new, |c| c.hunk_spans.clone()),
        })
    }

    /// Moves `focused_card` to the Call Graph card corresponding to `(path, side, line)`.
    pub(crate) fn focus_card_for_line(&mut self, path: &str, side: DiffSide, line: usize) {
        let (Some(model), Some(cache)) = (self.model.as_ref(), self.scene_cache.as_ref()) else {
            return;
        };
        let cards = &cache.scene.cards;
        let exact = cards.iter().position(|card| {
            card.path == path
                && model.symbols.get(&card.symbol_id).is_some_and(|sym| {
                    sym.change.as_ref().is_some_and(|change| {
                        change
                            .hunk_spans
                            .iter()
                            .any(|(s, r)| *s == side && r.contains(&line))
                    })
                })
        });
        let enclosing = exact.or_else(|| {
            cards.iter().position(|card| {
                card.path == path
                    && model
                        .symbols
                        .get(&card.symbol_id)
                        .is_some_and(|sym| sym.start_line <= line && line <= sym.end_line)
            })
        });
        let nearest = enclosing.or_else(|| {
            cards
                .iter()
                .enumerate()
                .filter(|(_, card)| card.path == path)
                .min_by_key(|(_, card)| card.start_line.abs_diff(line))
                .map(|(idx, _)| idx)
        });
        if let Some(idx) = nearest {
            self.focused_card = idx;
            self.visual_focus_dirty = true;
        }
    }

    pub(crate) fn view_picker_items(&self) -> Vec<String> {
        let impact_label = if self.is_indexing_or_pending() {
            "Impact  (indexing…)"
        } else if self.error.is_some() && self.model.is_none() {
            "Impact  (unavailable)"
        } else {
            "Impact"
        };
        vec!["Code Diff".to_owned(), impact_label.to_owned()]
    }

    pub(crate) fn view_picker_selected(&self) -> usize {
        match self.active_view {
            ActiveView::CodeDiff => 0,
            ActiveView::Impact => 1,
        }
    }

    pub(crate) fn build_impact_job(
        &self,
        state: &mut AppState,
        backend: &dyn VcsBackend,
    ) -> ImpactJob {
        state.ensure_all_loaded(backend);
        let (raw_before, raw_after) = match &state.session.diff_source {
            DiffSource::Vcs { from, to } => (from.clone(), to.clone()),
            DiffSource::Eager => resolve_diff_tree_pair(
                state.session.vcs_query().reference.as_ref(),
                state.session.current_stacked_entry(),
                backend,
            ),
        };
        let resolve_tree = |tree: TreeRef| match tree {
            TreeRef::Commit(rev) => match backend.resolve_ref(&rev) {
                Ok(resolved) => {
                    // Jujutsu represents the virtual root commit as all-zero hex; Git has no such object.
                    if !resolved.is_empty() && resolved.bytes().all(|b| b == b'0') {
                        TreeRef::Empty
                    } else {
                        TreeRef::Commit(resolved)
                    }
                }
                // Unborn Git HEAD has no commit yet; compare against an empty tree just like ordinary diff.
                Err(_) if rev == backend.working_copy_parent_ref() => TreeRef::Empty,
                Err(_) => TreeRef::Commit(rev),
            },
            other => other,
        };
        let before_ref = resolve_tree(raw_before);
        let after_ref = resolve_tree(raw_after);
        let changed_files: Vec<ChangedFileSnapshot> = state
            .session
            .file_diffs
            .iter()
            .filter(|f| !f.is_binary)
            .map(|f| ChangedFileSnapshot {
                path: f.filename.clone(),
                old_content: f.old_content.clone(),
                new_content: f.new_content.clone(),
            })
            .collect();

        ImpactJob {
            repo_root: backend.working_tree_root().to_path_buf(),
            repo_common_dir: backend.repository_common_dir().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref,
            after_ref,
            changed_files,
            mode: self.mode,
            cargo_target: self.cargo_target,
            skip_working_tree_cache: state.session.vcs_query().file_filter.is_some(),
            override_indexer: self.override_indexer.clone(),
            precomputed_scip: self.precomputed_scip.clone(),
            cache_root: None,
        }
    }

    pub(crate) fn start_or_refresh_impact(
        &mut self,
        state: &mut AppState,
        backend: &dyn VcsBackend,
    ) {
        self.pending_watch_refresh = None;
        let job = self.build_impact_job(state, backend);
        let worker = self.worker.get_or_insert_with(ImpactWorker::new);
        let gen = worker.request(job);
        self.min_generation = self.min_generation.max(gen);
        self.requested_once = true;
        self.indexing = true;
        self.error = None;
    }

    /// Defers a `--watch` refresh until edits stay quiet for [`IMPACT_WATCH_DEBOUNCE`],
    /// invalidating any stale in-flight run so bursts of agent edits spawn at most one index.
    pub(crate) fn schedule_watch_refresh(&mut self, now: Instant) {
        self.invalidate_inflight();
        self.pending_watch_refresh = Some(now + IMPACT_WATCH_DEBOUNCE);
        self.error = None;
    }

    /// Starts a deferred `--watch` refresh once its quiet deadline has elapsed.
    pub(crate) fn flush_due_watch_refresh(
        &mut self,
        now: Instant,
        state: &mut AppState,
        backend: &dyn VcsBackend,
    ) -> bool {
        if self.pending_watch_refresh.is_none_or(|due| now < due) {
            return false;
        }
        self.pending_watch_refresh = None;
        if state.session.file_diffs.is_empty() {
            self.clear_for_empty_diff();
            return true;
        }
        self.start_or_refresh_impact(state, backend);
        true
    }

    fn invalidate_inflight(&mut self) {
        if let Some(ref worker) = self.worker {
            self.min_generation = self.min_generation.max(worker.latest_generation() + 1);
        }
    }

    /// Clears stale impact state when a reload empties the diff (and invalidates any in-flight
    /// worker results so they cannot repopulate an empty view).
    pub(crate) fn clear_for_empty_diff(&mut self) {
        self.invalidate_inflight();
        self.model = None;
        self.error = None;
        self.navigator = ImpactNavigator::default();
        self.reset_visual_focus();
        self.applied_diff_slice = None;
        self.requested_once = false;
        self.pending_watch_refresh = None;
        self.indexing = false;
    }

    /// Resets impact data when switching repositories, compare ranges, or stacked commits,
    /// discarding any in-flight worker updates from the previous source and restarting indexing
    /// once if Impact is active on a non-empty diff.
    pub(crate) fn reset_for_new_source(&mut self, state: &mut AppState, backend: &dyn VcsBackend) {
        self.clear_for_empty_diff();
        if self.is_impact_active() && !state.session.file_diffs.is_empty() {
            self.start_or_refresh_impact(state, backend);
        }
    }

    pub(crate) fn poll_worker(&mut self) -> bool {
        let Some(worker) = self.worker.as_mut() else {
            return false;
        };
        let Some(update) = worker.poll_latest() else {
            return false;
        };
        if update.generation < self.min_generation {
            self.indexing = self.requested_once && worker.is_busy();
            return false;
        }
        self.indexing = worker.is_busy();
        match update.result {
            Ok(model) => {
                self.model_generation = update.generation;
                self.navigator.rebuild(&model);
                self.model = Some(model);
                self.error = None;
                self.scene_cache = None;
            }
            Err(err) => {
                self.error = Some(err.to_string());
            }
        }
        true
    }

    pub(crate) fn reset_visual_focus(&mut self) {
        self.focused_card = 0;
        self.visual_scroll_x = 0;
        self.visual_scroll_y = 0;
        self.visual_max_scroll_y = 0;
        self.visual_focus_dirty = false;
        self.scene_cache = None;
    }

    pub(crate) fn step_visual_focus(&mut self, forward: bool) {
        let count = self.scene_cache.as_ref().map_or(0, |c| c.scene.cards.len());
        if count == 0 {
            return;
        }
        if forward {
            self.focused_card = (self.focused_card + 1).min(count - 1);
        } else {
            self.focused_card = self.focused_card.saturating_sub(1);
        }
        self.visual_focus_dirty = true;
        self.scroll_focused_card_into_view_graphics();
    }

    pub(crate) fn scroll_focused_card_into_view_graphics(&mut self) {
        let Some(cache) = self.scene_cache.as_ref() else {
            return;
        };
        let Some(card) = cache.scene.cards.get(self.focused_card) else {
            return;
        };
        let pane = cache.pane_size;
        let offset = cache.scene.card_offset(pane);
        let left = card.area.x.saturating_add(offset.x);
        let right = left.saturating_add(card.area.width);
        let top = card.area.y.saturating_add(offset.y);
        let bottom = top.saturating_add(card.area.height);

        let max_x = cache.scene.size.width.saturating_sub(pane.width);
        let max_y = cache.scene.size.height.saturating_sub(pane.height);
        self.visual_scroll_x =
            scroll_range_into_view(self.visual_scroll_x, left, right, pane.width).min(max_x);
        self.visual_scroll_y =
            scroll_range_into_view(self.visual_scroll_y, top, bottom, pane.height).min(max_y);
    }

    pub(crate) fn prepare_graphics_viewport(
        &mut self,
        scene: &ImpactScene,
        inner: Size,
    ) -> ratatui::layout::Position {
        let max_x = scene.size.width.saturating_sub(inner.width);
        let max_y = scene.size.height.saturating_sub(inner.height);
        self.visual_max_scroll_y = max_y;
        if self.visual_focus_dirty {
            self.scroll_focused_card_into_view_graphics();
            self.visual_focus_dirty = false;
        }
        self.visual_scroll_x = self.visual_scroll_x.min(max_x);
        self.visual_scroll_y = self.visual_scroll_y.min(max_y);
        ratatui::layout::Position::new(self.visual_scroll_x, self.visual_scroll_y)
    }

    pub(crate) fn pan_visual(&mut self, dx: i32, dy: i32) {
        if dx >= 0 {
            self.visual_scroll_x = self.visual_scroll_x.saturating_add(dx as u16);
        } else {
            self.visual_scroll_x = self.visual_scroll_x.saturating_sub((-dx) as u16);
        }
        if dy >= 0 {
            self.visual_scroll_y = self.visual_scroll_y.saturating_add(dy as u16);
        } else {
            self.visual_scroll_y = self.visual_scroll_y.saturating_sub((-dy) as u16);
        }
        if let Some(cache) = self.scene_cache.as_ref() {
            let max_x = cache.scene.size.width.saturating_sub(cache.pane_size.width);
            self.visual_scroll_x = self.visual_scroll_x.min(max_x);
        }
        self.visual_scroll_y = self.visual_scroll_y.min(self.visual_max_scroll_y);
        self.visual_focus_dirty = false;
    }

    pub(crate) fn ensure_scene(&mut self, pane_size: Size) -> Option<&ImpactScene> {
        let key = self.navigator.active_slice.clone()?;
        let model = self.model.as_ref()?;
        let slice = model.slice(key.0, &key.1)?;
        let hit = self.scene_cache.as_ref().is_some_and(|c| {
            c.slice_key == key && c.pane_size == pane_size && c.model_gen == self.model_generation
        });
        if !hit {
            let scene = ImpactScene::build(model, slice, pane_size);
            #[cfg(test)]
            {
                self.scene_build_count += 1;
            }
            self.focused_card = self.focused_card.min(scene.cards.len().saturating_sub(1));
            self.scene_cache = Some(CachedImpactScene {
                slice_key: key,
                pane_size,
                model_gen: self.model_generation,
                scene,
            });
        }
        self.scene_cache.as_ref().map(|c| &c.scene)
    }

    #[cfg(test)]
    pub(crate) fn scene_build_count(&self) -> usize {
        self.scene_build_count
    }

    #[cfg(test)]
    pub(crate) fn latest_worker_generation(&self) -> u64 {
        self.worker
            .as_ref()
            .map_or(0, ImpactWorker::latest_generation)
    }

    #[cfg(test)]
    pub(crate) fn min_accepted_generation(&self) -> u64 {
        self.min_generation
    }

    #[cfg(test)]
    pub(crate) fn set_model_for_test(&mut self, model: ImpactModel) {
        self.model_generation += 1;
        self.navigator.rebuild(&model);
        self.model = Some(model);
        self.error = None;
        self.indexing = false;
        self.requested_once = true;
        self.scene_cache = None;
    }

    #[cfg(test)]
    pub(crate) fn set_error_for_test(&mut self, error: impl Into<String>) {
        self.model = None;
        self.error = Some(error.into());
        self.indexing = false;
        self.requested_once = true;
        self.scene_cache = None;
    }

    #[cfg(test)]
    pub(crate) fn set_refresh_error_for_test(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
        self.indexing = false;
    }
}
