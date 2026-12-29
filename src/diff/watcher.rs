use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use notify::{Config, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

use crate::vcs::WatchSpec;

const QUIET_TIME: Duration = Duration::from_millis(150);
const MAX_GATHERING_TIME: Duration = Duration::from_millis(1000);

fn gather_batch(
    first: PathBuf,
    rx: &Receiver<PathBuf>,
    quiet: Duration,
    max_wait: Duration,
    mut on_path: impl FnMut(PathBuf),
) {
    on_path(first);
    let now = Instant::now();
    let max_deadline = now + max_wait;
    let mut quiet_deadline = (now + quiet).min(max_deadline);
    while let Some(wait) = quiet_deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
    {
        let Ok(path) = rx.recv_timeout(wait) else {
            break;
        };
        on_path(path);
        quiet_deadline = (Instant::now() + quiet).min(max_deadline);
    }
}

pub struct WatchEvent {
    pub changed_files: HashSet<String>,
}

/// Owns the filesystem watcher; dropping it stops watching.
#[expect(
    dead_code,
    reason = "owns the watcher so dropping WatchHandle stops watching"
)]
pub struct WatchHandle(Arc<Mutex<RecommendedWatcher>>);

struct WatchedTree {
    root: PathBuf,
    ignored_dir_names: Vec<&'static str>,
    metadata_non_recursive: Vec<PathBuf>,
    metadata_recursive: Vec<PathBuf>,
    is_ignored: Box<dyn Fn(&Path) -> bool + Send>,
}

impl WatchedTree {
    fn from_spec(spec: WatchSpec) -> Result<Self, PathBuf> {
        match spec.is_ignored {
            Some(is_ignored) => Ok(Self {
                root: spec.root,
                ignored_dir_names: spec.ignored_dir_names,
                metadata_non_recursive: spec.metadata_non_recursive,
                metadata_recursive: spec.metadata_recursive,
                is_ignored,
            }),
            None => Err(spec.root),
        }
    }

    fn is_reviewed_folder(&self, folder: &Path) -> bool {
        let Ok(relative) = folder.strip_prefix(&self.root) else {
            return false;
        };
        let is_excluded_name = folder
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| self.ignored_dir_names.contains(&name));
        !is_excluded_name && !(self.is_ignored)(relative)
    }

    fn watch(&self, watcher: &mut RecommendedWatcher, folder: &Path) -> notify::Result<()> {
        watcher.watch(folder, RecursiveMode::NonRecursive)?;
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) && self.is_reviewed_folder(&path) {
                let _ = self.watch(watcher, &path);
            }
        }
        Ok(())
    }

    fn watch_metadata(&self, watcher: &mut RecommendedWatcher) {
        for dir in &self.metadata_non_recursive {
            let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
        }
        for dir in &self.metadata_recursive {
            let _ = watcher.watch(dir, RecursiveMode::Recursive);
        }
    }
}

fn ignored_metadata_roots(spec: &WatchSpec) -> Vec<PathBuf> {
    let mut candidates = spec.metadata_non_recursive.clone();
    candidates.push(spec.root.join(".git"));
    candidates.push(spec.root.join(".jj").join("repo").join("store").join("git"));

    let mut dirs = Vec::new();
    for meta in candidates {
        if !dirs.contains(&meta) {
            dirs.push(meta.clone());
        }
        if let Ok(canon) = fs::canonicalize(&meta) {
            if !dirs.contains(&canon) {
                dirs.push(canon);
            }
        }
    }
    dirs
}

fn is_ignored_metadata_event(path: &Path, metadata_roots: &[PathBuf]) -> bool {
    // Recognise Lumiere's own temporary worktree entries regardless of metadata root layout
    // (covers recursive watchers on macOS and non-colocated Jujutsu repositories).
    let mut prev_was_worktrees = false;
    for comp in path.components() {
        let name = comp.as_os_str().to_str();
        if prev_was_worktrees && name.is_some_and(|s| s.starts_with("lumiere-impact-wt-")) {
            return true;
        }
        prev_was_worktrees = name == Some("worktrees");
    }

    for meta_root in metadata_roots {
        let Ok(rel) = path.strip_prefix(meta_root) else {
            continue;
        };
        let mut comps = rel.components();
        let Some(first) = comps.next().and_then(|c| c.as_os_str().to_str()) else {
            continue;
        };
        // Ignore transient Git lockfiles (e.g. `packed-refs.lock` touched by `git worktree add`).
        if comps.clone().next().is_none()
            && Path::new(first)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        {
            return true;
        }
        if first == "worktrees" {
            let second = comps.next().and_then(|c| c.as_os_str().to_str());
            if second.is_none_or(|s| s.starts_with("lumiere-impact-wt-")) {
                return true;
            }
        }
    }
    false
}

/// Watch a repository described by `spec` and report relative changed paths.
pub fn setup_watcher(spec: WatchSpec) -> Option<(WatchHandle, Receiver<WatchEvent>)> {
    let metadata_roots = ignored_metadata_roots(&spec);
    let (changed_path_tx, changed_path_rx) = mpsc::channel::<PathBuf>();
    let mut watcher = RecommendedWatcher::new(
        move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else {
                return;
            };
            for path in event.paths {
                if is_ignored_metadata_event(&path, &metadata_roots) {
                    continue;
                }
                let _ = changed_path_tx.send(path);
            }
        },
        // Exclude access events at the watcher layer so reload reads do not wake or loop.
        Config::default().with_event_kinds(EventKindMask::CORE),
    )
    .ok()?;

    let root = spec.root.clone();
    let tree = match WatchedTree::from_spec(spec) {
        Ok(tree) => {
            tree.watch(&mut watcher, &root).ok()?;
            tree.watch_metadata(&mut watcher);
            Some(tree)
        }
        Err(root) => {
            watcher.watch(&root, RecursiveMode::Recursive).ok()?;
            None
        }
    };

    let watcher = Arc::new(Mutex::new(watcher));
    let watcher_of_new_folders = Arc::downgrade(&watcher);
    let watch_if_new_folder = move |path: &Path| {
        let Some(tree) = &tree else {
            return;
        };
        if path.is_dir() && tree.is_reviewed_folder(path) {
            if let Some(watcher) = watcher_of_new_folders.upgrade() {
                if let Ok(mut guard) = watcher.lock() {
                    let _ = tree.watch(&mut guard, path);
                }
            }
        }
    };

    let (event_tx, event_rx) = mpsc::channel();
    let relative_to_root = move |path: PathBuf| {
        path.strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .to_string()
    };
    thread::spawn(move || {
        while let Ok(first_path) = changed_path_rx.recv() {
            let mut changed_files = HashSet::new();
            gather_batch(
                first_path,
                &changed_path_rx,
                QUIET_TIME,
                MAX_GATHERING_TIME,
                |path| {
                    watch_if_new_folder(&path);
                    changed_files.insert(relative_to_root(path));
                },
            );
            if event_tx.send(WatchEvent { changed_files }).is_err() {
                break;
            }
        }
    });

    Some((WatchHandle(watcher), event_rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vcs::test_utils::git;
    use crate::vcs::{GitBackend, VcsBackend};

    fn plain_spec(root: &Path) -> WatchSpec {
        WatchSpec {
            root: root.to_path_buf(),
            ignored_dir_names: Vec::new(),
            metadata_non_recursive: Vec::new(),
            metadata_recursive: Vec::new(),
            is_ignored: None,
        }
    }

    fn wait_for_path(events: &Receiver<WatchEvent>, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let Ok(event) = events.recv_timeout(remaining) else {
                break;
            };
            if event.changed_files.contains(expected) {
                return;
            }
        }
        panic!("timed out waiting for watch event containing {expected}");
    }

    #[test]
    fn test_writing_a_file_is_reported_and_reading_it_is_not() {
        let root = tempfile::tempdir().expect("temp dir");
        let root_path = root.path().canonicalize().expect("canonical temp dir");
        fs::create_dir(root_path.join("src")).expect("create src");
        let file = root_path.join("src").join("a.rs");
        let (_handle, events) = setup_watcher(plain_spec(&root_path)).expect("watcher");

        // Write after starting the watcher and wait for that batch so macOS
        // FSEvents flushes pre-watch temp-dir setup events before the read check.
        fs::write(&file, "one\n").expect("write the file");
        wait_for_path(&events, "src/a.rs");

        fs::read_to_string(&file).expect("read the file");
        fs::read_dir(root_path.join("src"))
            .expect("list the directory")
            .count();
        if let Ok(event) = events.recv_timeout(MAX_GATHERING_TIME) {
            panic!("a read was reported: {:?}", event.changed_files);
        }

        fs::write(&file, "two\n").expect("change the file");
        let event = events
            .recv_timeout(Duration::from_secs(5))
            .expect("the change is reported");
        assert_eq!(event.changed_files, HashSet::from(["src/a.rs".to_string()]));
    }

    fn repository_with_an_ignored_folder() -> (tempfile::TempDir, PathBuf, GitBackend) {
        let root = tempfile::tempdir().expect("temp dir");
        let root_path = root.path().canonicalize().expect("canonical temp dir");
        git(&root_path, &["init"]);
        fs::write(root_path.join(".gitignore"), ".venv/\n").expect("write .gitignore");
        fs::create_dir(root_path.join("src")).expect("create src");
        fs::create_dir_all(root_path.join(".venv/lib")).expect("create .venv/lib");
        let backend = GitBackend::new(&root_path).expect("open git repo");
        (root, root_path, backend)
    }

    #[cfg(target_os = "linux")]
    fn changed_files(events: &Receiver<WatchEvent>) -> Option<HashSet<String>> {
        events
            .recv_timeout(MAX_GATHERING_TIME * 2)
            .ok()
            .map(|event| event.changed_files)
    }

    #[test]
    fn test_gather_batch_flushes_after_quiet_time() {
        let (_tx, rx) = mpsc::channel();
        let start = Instant::now();
        let mut paths = Vec::new();
        gather_batch(
            PathBuf::from("a.rs"),
            &rx,
            Duration::from_millis(30),
            Duration::from_millis(500),
            |path| paths.push(path),
        );
        assert_eq!(paths, vec![PathBuf::from("a.rs")]);
        assert!(start.elapsed() < Duration::from_millis(350));
    }

    #[test]
    fn test_gather_batch_coalesces_burst_until_quiet() {
        let (tx, rx) = mpsc::channel();
        let _keep_open = tx.clone();
        let sender = thread::spawn(move || {
            for name in ["b.rs", "c.rs", "d.rs", "e.rs", "f.rs", "g.rs"] {
                thread::sleep(Duration::from_millis(50));
                if tx.send(PathBuf::from(name)).is_err() {
                    break;
                }
            }
        });

        let start = Instant::now();
        let mut paths = Vec::new();
        gather_batch(
            PathBuf::from("a.rs"),
            &rx,
            Duration::from_millis(250),
            Duration::from_millis(2500),
            |path| paths.push(path),
        );
        sender.join().expect("sender thread");

        assert_eq!(
            paths,
            vec![
                PathBuf::from("a.rs"),
                PathBuf::from("b.rs"),
                PathBuf::from("c.rs"),
                PathBuf::from("d.rs"),
                PathBuf::from("e.rs"),
                PathBuf::from("f.rs"),
                PathBuf::from("g.rs"),
            ]
        );
        assert!(start.elapsed() < Duration::from_millis(2000));
    }

    #[test]
    fn test_gather_batch_flushes_at_max_wait_under_continuous_events() {
        let (tx, rx) = mpsc::channel();
        let sender = thread::spawn(move || {
            for index in 0..60 {
                thread::sleep(Duration::from_millis(20));
                if tx.send(PathBuf::from(format!("f{index}.rs"))).is_err() {
                    break;
                }
            }
        });

        let start = Instant::now();
        let mut paths = Vec::new();
        gather_batch(
            PathBuf::from("first.rs"),
            &rx,
            Duration::from_millis(250),
            Duration::from_millis(400),
            |path| paths.push(path),
        );

        assert!(start.elapsed() >= Duration::from_millis(350));
        assert!(paths.len() >= 2, "expected coalesced paths, got {paths:?}");
        assert!(
            paths.len() < 61,
            "expected flush at max_wait before stream ended"
        );
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok());

        drop(rx);
        sender.join().expect("sender thread");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_changes_in_a_folder_git_ignores_are_not_reported() {
        let (_root, root_path, backend) = repository_with_an_ignored_folder();
        let (_handle, events) = setup_watcher(backend.watch_spec()).expect("watcher");

        fs::write(root_path.join(".venv/lib/module.py"), "x = 1\n").expect("write ignored file");
        fs::create_dir(root_path.join(".venv/lib/package")).expect("create ignored folder");
        assert_eq!(changed_files(&events), None);

        fs::write(root_path.join("src/a.rs"), "one\n").expect("write the file");
        assert_eq!(
            changed_files(&events),
            Some(HashSet::from(["src/a.rs".to_string()]))
        );
    }

    #[test]
    fn test_a_change_in_a_folder_created_during_the_review_is_reported() {
        let (_root, root_path, backend) = repository_with_an_ignored_folder();
        let (_handle, events) = setup_watcher(backend.watch_spec()).expect("watcher");

        fs::create_dir_all(root_path.join("src/new/deeper")).expect("create folders");
        wait_for_path(&events, "src/new");

        fs::write(root_path.join("src/new/deeper/b.rs"), "one\n").expect("write the file");
        wait_for_path(&events, "src/new/deeper/b.rs");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_what_git_writes_on_a_commit_or_checkout_is_reported() {
        let (_root, root_path, backend) = repository_with_an_ignored_folder();
        git(&root_path, &["config", "user.email", "test@example.com"]);
        git(&root_path, &["config", "user.name", "Test User"]);
        git(&root_path, &["add", "."]);
        git(&root_path, &["commit", "-m", "init"]);
        let (_handle, events) = setup_watcher(backend.watch_spec()).expect("watcher");

        // Creating and removing Lumiere's own temporary detached worktree must not trigger
        // a watch reload (even when `.git/worktrees` is created and removed in the process).
        let wt_parent = tempfile::tempdir().expect("temp worktree parent");
        let wt_path = wt_parent.path().join("lumiere-impact-wt-test");
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(&root_path)
                .args(args)
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        let wt_str = wt_path.to_str().expect("utf8 path");
        run_git(&["worktree", "add", "--detach", "--quiet", wt_str, "HEAD"]);
        run_git(&["worktree", "remove", "--force", wt_str]);
        assert_eq!(changed_files(&events), None);

        fs::write(root_path.join(".git/index"), "").expect("write the index");
        assert_eq!(
            changed_files(&events),
            Some(HashSet::from([".git/index".to_string()]))
        );

        fs::write(root_path.join(".git/refs/heads/main"), "deadbeef\n").expect("write branch ref");
        assert_eq!(
            changed_files(&events),
            Some(HashSet::from([".git/refs/heads/main".to_string()]))
        );

        fs::create_dir_all(root_path.join(".git/refs/heads/feat")).expect("create ref folder");
        wait_for_path(&events, ".git/refs/heads/feat");
        fs::write(root_path.join(".git/refs/heads/feat/topic"), "deadbeef\n")
            .expect("write nested branch ref");
        assert_eq!(
            changed_files(&events),
            Some(HashSet::from([".git/refs/heads/feat/topic".to_string()]))
        );

        fs::create_dir_all(root_path.join(".git/objects/ab")).expect("create an object folder");
        fs::write(root_path.join(".git/objects/ab/cdef"), "").expect("write an object");
        assert_eq!(changed_files(&events), None);
    }

    #[test]
    fn test_recursive_watcher_ignores_lumiere_impact_worktree_events() {
        let (_root, root_path, _backend) = repository_with_an_ignored_folder();
        git(&root_path, &["config", "user.email", "test@example.com"]);
        git(&root_path, &["config", "user.name", "Test User"]);
        git(&root_path, &["add", "."]);
        git(&root_path, &["commit", "-m", "init"]);

        // Recursive watch spec whose metadata_non_recursive omits `.git` (mirrors macOS & jj).
        let (_handle, events) = setup_watcher(plain_spec(&root_path)).expect("watcher");

        // Flush any pre-watch setup events on macOS FSEvents by writing & observing a source file.
        fs::write(root_path.join("src/a.rs"), "one\n").expect("write source");
        wait_for_path(&events, "src/a.rs");

        let wt_parent = tempfile::tempdir().expect("temp worktree parent");
        let wt_path = wt_parent.path().join("lumiere-impact-wt-recursive");
        let wt_str = wt_path.to_str().expect("utf8 path");
        for args in [
            &["worktree", "add", "--detach", "--quiet", wt_str, "HEAD"][..],
            &["worktree", "remove", "--force", wt_str][..],
        ] {
            let status = std::process::Command::new("git")
                .current_dir(&root_path)
                .args(args)
                .status()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        }
        if let Ok(event) = events.recv_timeout(MAX_GATHERING_TIME) {
            panic!(
                "internal worktree operation triggered recursive watch: {:?}",
                event.changed_files
            );
        }

        // Normal source edit is still reported.
        fs::write(root_path.join("src/a.rs"), "two\n").expect("write source again");
        wait_for_path(&events, "src/a.rs");
    }
}
