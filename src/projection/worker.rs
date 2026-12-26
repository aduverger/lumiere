use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
#[cfg(test)]
use std::thread::JoinHandle;

use super::impact::ImpactModel;
use super::indexer::{run_impact_job, CachedBeforeGraph, ImpactJob, IndexerError};

#[derive(Debug)]
pub struct ImpactUpdate {
    pub generation: u64,
    pub result: Result<ImpactModel, IndexerError>,
}

struct SharedState {
    pending: Option<(u64, ImpactJob)>,
    running: bool,
    shutdown: bool,
}

type RunnerFn = Box<
    dyn FnMut(&ImpactJob, &mut Option<CachedBeforeGraph>) -> Result<ImpactModel, IndexerError>
        + Send,
>;

/// Single-flight background worker that executes [`ImpactJob`]s without blocking the TUI
/// event loop. If new watch events arrive while a job is running, only the latest pending
/// snapshot is kept and executed once the current run finishes.
pub struct ImpactWorker {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    rx: Receiver<ImpactUpdate>,
    generation: u64,
    #[cfg(test)]
    handle: Option<JoinHandle<()>>,
}

impl Default for ImpactWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl ImpactWorker {
    #[must_use]
    pub fn new() -> Self {
        Self::with_runner(Box::new(run_impact_job))
    }

    fn with_runner(runner: RunnerFn) -> Self {
        let shared = Arc::new((
            Mutex::new(SharedState {
                pending: None,
                running: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let (tx, rx) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let handle = thread::spawn(move || worker_loop(&worker_shared, &tx, runner));

        #[cfg(not(test))]
        let _ = handle;

        Self {
            shared,
            rx,
            generation: 0,
            #[cfg(test)]
            handle: Some(handle),
        }
    }

    /// Queues `job` for execution, replacing any unstarted queued job (single-flight coalescing).
    /// Returns the monotonically increasing generation number for this request.
    pub fn request(&mut self, job: ImpactJob) -> u64 {
        self.generation += 1;
        let gen = self.generation;
        let (lock, cvar) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.pending = Some((gen, job));
            cvar.notify_one();
        }
        gen
    }

    /// Returns the latest completed update if any, dropping older superseded results in the queue.
    pub fn poll_latest(&mut self) -> Option<ImpactUpdate> {
        let mut latest = None;
        while let Ok(update) = self.rx.try_recv() {
            latest = Some(update);
        }
        latest
    }

    #[must_use]
    pub fn latest_generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        let (lock, _) = &*self.shared;
        lock.lock()
            .is_ok_and(|state| state.running || state.pending.is_some())
    }
}

impl Drop for ImpactWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.shutdown = true;
            state.pending = None;
            cvar.notify_all();
        }
        #[cfg(test)]
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn wait_for_next_job(shared: &(Mutex<SharedState>, Condvar)) -> Option<(u64, ImpactJob)> {
    let (lock, cvar) = shared;
    let mut state = lock.lock().ok()?;
    loop {
        if state.shutdown {
            return None;
        }
        if let Some(job) = state.pending.take() {
            state.running = true;
            return Some(job);
        }
        state = cvar.wait(state).ok()?;
    }
}

fn worker_loop(
    shared: &(Mutex<SharedState>, Condvar),
    tx: &mpsc::Sender<ImpactUpdate>,
    mut runner: RunnerFn,
) {
    let mut cached_before: Option<CachedBeforeGraph> = None;
    while let Some((generation, job)) = wait_for_next_job(shared) {
        let result = runner(&job, &mut cached_before);
        if let Ok(mut state) = shared.0.lock() {
            state.running = false;
        }
        if tx.send(ImpactUpdate { generation, result }).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;
    use std::time::Duration;

    use crate::vcs::TreeRef;

    use super::*;

    fn dummy_job(tag: &str) -> ImpactJob {
        ImpactJob {
            repo_root: PathBuf::from(tag),
            repo_common_dir: PathBuf::from(tag),
            git_dir: None,
            before_ref: TreeRef::Empty,
            after_ref: TreeRef::WorkingTree,
            changed_files: Vec::new(),
            override_indexer: None,
            precomputed_scip: None,
            cache_root: None,
        }
    }

    #[test]
    fn coalesces_bursts_into_single_flight_rerun() {
        let started_first = Arc::new(Barrier::new(2));
        let release_first = Arc::new(Barrier::new(2));
        let run_count = Arc::new(AtomicUsize::new(0));
        let seen_roots = Arc::new(Mutex::new(Vec::<PathBuf>::new()));

        let s1 = Arc::clone(&started_first);
        let r1 = Arc::clone(&release_first);
        let runs = Arc::clone(&run_count);
        let roots = Arc::clone(&seen_roots);

        let mut worker = ImpactWorker::with_runner(Box::new(move |job, _cache| {
            let idx = runs.fetch_add(1, Ordering::SeqCst);
            roots.lock().unwrap().push(job.repo_root.clone());
            if idx == 0 {
                s1.wait();
                r1.wait();
            }
            Ok(ImpactModel::default())
        }));

        let g1 = worker.request(dummy_job("v1"));
        assert_eq!(g1, 1);
        started_first.wait();
        assert!(worker.is_busy());

        // Queue three rapid watch saves while v1 is still running: only v4 should execute after v1.
        let _g2 = worker.request(dummy_job("v2"));
        let _g3 = worker.request(dummy_job("v3"));
        let g4 = worker.request(dummy_job("v4"));
        assert_eq!(g4, 4);

        release_first.wait();

        // Wait until generation 4 finishes.
        let mut latest = None;
        for _ in 0..200 {
            if let Some(upd) = worker.poll_latest() {
                latest = Some(upd);
                if latest.as_ref().is_some_and(|u| u.generation == g4) {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(5));
        }

        let final_upd = latest.expect("final update");
        assert_eq!(final_upd.generation, 4);
        assert!(final_upd.result.is_ok());
        assert_eq!(run_count.load(Ordering::SeqCst), 2);
        assert_eq!(
            *seen_roots.lock().unwrap(),
            vec![PathBuf::from("v1"), PathBuf::from("v4")]
        );
    }
}
