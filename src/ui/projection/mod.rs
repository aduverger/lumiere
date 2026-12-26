mod navigator;
mod pixels;
mod render;
mod scene;

use std::path::PathBuf;

use ratatui::layout::Size;

use crate::diff::DiffSource;
use crate::projection::{ChangedFileSnapshot, ImpactJob, ImpactModel, ImpactWorker, TierFileSlice};
use crate::review::Thread;
use crate::ui::state::AppState;
use crate::vcs::{TreeRef, VcsBackend};

pub(crate) use self::navigator::{ImpactPickerEntry, SliceKey};
pub(crate) use self::render::{render_impact_frame, render_projection_pill};

use self::navigator::ImpactNavigator;
use self::pixels::GraphicsProbe;
use self::scene::ImpactScene;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectionLaunchConfig {
    pub enabled: bool,
    pub start_in_impact: bool,
    pub indexer: Option<Vec<String>>,
    pub precomputed_scip: Option<(PathBuf, PathBuf)>,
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
    pub(crate) graphics: GraphicsProbe,
    override_indexer: Option<Vec<String>>,
    precomputed_scip: Option<(PathBuf, PathBuf)>,
    worker: Option<ImpactWorker>,
    requested_once: bool,
    min_generation: u64,
    model_generation: u64,
    scene_cache: Option<CachedImpactScene>,
    #[cfg(test)]
    scene_build_count: usize,
}

impl ProjectionSession {
    pub(crate) fn new(config: ProjectionLaunchConfig) -> Self {
        let active_view = if config.start_in_impact {
            ActiveView::Impact
        } else {
            ActiveView::CodeDiff
        };
        Self {
            active_view,
            pane_mode: ImpactPaneMode::Visual,
            navigator: ImpactNavigator::default(),
            model: None,
            error: None,
            indexing: false,
            focused_card: 0,
            visual_scroll_x: 0,
            visual_scroll_y: 0,
            graphics: GraphicsProbe::Unprobed,
            override_indexer: config.indexer,
            precomputed_scip: config.precomputed_scip,
            worker: None,
            requested_once: false,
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

    pub(crate) fn view_picker_items(&self) -> Vec<String> {
        let impact_label = if self.indexing {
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

    pub(crate) fn start_or_refresh_impact(
        &mut self,
        state: &mut AppState,
        backend: &dyn VcsBackend,
    ) {
        state.ensure_all_loaded(backend);
        let (before_ref, after_ref) = match &state.session.diff_source {
            DiffSource::Vcs { from, to } => (from.clone(), to.clone()),
            DiffSource::Eager => (TreeRef::Empty, TreeRef::WorkingTree),
        };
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

        let job = ImpactJob {
            repo_root: backend.working_tree_root().to_path_buf(),
            repo_common_dir: backend.repository_common_dir().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref,
            after_ref,
            changed_files,
            override_indexer: self.override_indexer.clone(),
            precomputed_scip: self.precomputed_scip.clone(),
            cache_root: None,
        };

        let worker = self.worker.get_or_insert_with(ImpactWorker::new);
        let gen = worker.request(job);
        self.min_generation = self.min_generation.max(gen);
        self.requested_once = true;
        self.indexing = true;
        self.error = None;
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
        self.scene_cache = None;
        self.navigator = ImpactNavigator::default();
        self.focused_card = 0;
        self.visual_scroll_x = 0;
        self.visual_scroll_y = 0;
        self.requested_once = false;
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

    pub(crate) fn poll_worker(&mut self, threads: &[Thread]) -> bool {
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
                self.navigator.rebuild(&model, threads);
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

    pub(crate) fn refresh_thread_indicators(&mut self, threads: &[Thread]) {
        if let Some(ref model) = self.model {
            self.navigator.rebuild(model, threads);
        }
    }

    pub(crate) fn reset_visual_focus(&mut self) {
        self.focused_card = 0;
        self.visual_scroll_x = 0;
        self.visual_scroll_y = 0;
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
    }

    pub(crate) fn ensure_scene(&mut self, pane_size: Size) -> Option<&ImpactScene> {
        let key = self.navigator.active_slice.clone()?;
        let model = self.model.as_ref()?;
        let slice = model.slice(key.0, &key.1)?;
        let hit = self.scene_cache.as_ref().is_some_and(|c| {
            c.slice_key == key && c.pane_size == pane_size && c.model_gen == self.model_generation
        });
        if !hit {
            let scene = ImpactScene::build(model, slice, pane_size).ok()?;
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
    pub(crate) fn set_model_for_test(&mut self, model: ImpactModel, threads: &[Thread]) {
        self.model_generation += 1;
        self.navigator.rebuild(&model, threads);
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
}
