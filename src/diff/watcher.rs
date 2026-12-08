use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use git2::Repository;
use notify::{Config, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

const GATHERING_TIME: Duration = Duration::from_millis(500);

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
    repository: Repository,
}

impl WatchedTree {
    fn is_reviewed_folder(&self, folder: &Path) -> bool {
        let Ok(relative) = folder.strip_prefix(&self.root) else {
            return false;
        };
        folder.file_name().is_some_and(|name| name != ".git")
            && !self.repository.is_path_ignored(relative).unwrap_or(false)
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

    fn watch_git_metadata(&self, watcher: &mut RecommendedWatcher) {
        let git_dir = self.repository.path();
        let common_dir = self.repository.commondir();
        let _ = watcher.watch(git_dir, RecursiveMode::NonRecursive);
        if common_dir != git_dir {
            let _ = watcher.watch(common_dir, RecursiveMode::NonRecursive);
        }
        let refs_dir = common_dir.join("refs");
        if refs_dir.is_dir() {
            let _ = watcher.watch(&refs_dir, RecursiveMode::Recursive);
        }
    }
}

/// Watch `root` and report relative changed paths.
///
/// On Linux (per-folder inotify watches), gitignored folders are skipped and
/// `.git` metadata plus `refs/` are watched for commits/checkouts/staging.
pub fn setup_watcher(root: &Path) -> Option<(WatchHandle, Receiver<WatchEvent>)> {
    let (changed_path_tx, changed_path_rx) = mpsc::channel::<PathBuf>();
    let mut watcher = RecommendedWatcher::new(
        move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else {
                return;
            };
            for path in event.paths {
                let _ = changed_path_tx.send(path);
            }
        },
        // Exclude access events at the watcher layer so reload reads do not wake or loop.
        Config::default().with_event_kinds(EventKindMask::CORE),
    )
    .ok()?;
    let repository = cfg!(target_os = "linux")
        .then(|| Repository::open(root).ok())
        .flatten();
    let tree = repository.map(|repository| WatchedTree {
        root: root.to_path_buf(),
        repository,
    });
    match &tree {
        Some(tree) => {
            tree.watch(&mut watcher, root).ok()?;
            tree.watch_git_metadata(&mut watcher);
        }
        None => watcher.watch(root, RecursiveMode::Recursive).ok()?,
    }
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
    let root = root.to_path_buf();
    let relative_to_root = move |path: PathBuf| {
        path.strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .to_string()
    };
    thread::spawn(move || {
        while let Ok(first_path) = changed_path_rx.recv() {
            watch_if_new_folder(&first_path);
            let mut changed_files = HashSet::from([relative_to_root(first_path)]);
            let gathered_until = Instant::now() + GATHERING_TIME;
            while let Ok(path) = changed_path_rx
                .recv_timeout(gathered_until.saturating_duration_since(Instant::now()))
            {
                watch_if_new_folder(&path);
                changed_files.insert(relative_to_root(path));
            }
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
        let (_handle, events) = setup_watcher(&root_path).expect("watcher");

        // Write after starting the watcher and wait for that batch so macOS
        // FSEvents flushes pre-watch temp-dir setup events before the read check.
        fs::write(&file, "one\n").expect("write the file");
        wait_for_path(&events, "src/a.rs");

        fs::read_to_string(&file).expect("read the file");
        fs::read_dir(root_path.join("src"))
            .expect("list the directory")
            .count();
        if let Ok(event) = events.recv_timeout(GATHERING_TIME * 3) {
            panic!("a read was reported: {:?}", event.changed_files);
        }

        fs::write(&file, "two\n").expect("change the file");
        let event = events
            .recv_timeout(Duration::from_secs(5))
            .expect("the change is reported");
        assert_eq!(event.changed_files, HashSet::from(["src/a.rs".to_string()]));
    }

    fn repository_with_an_ignored_folder() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().expect("temp dir");
        let root_path = root.path().canonicalize().expect("canonical temp dir");
        Repository::init(&root_path).expect("git init");
        fs::write(root_path.join(".gitignore"), ".venv/\n").expect("write .gitignore");
        fs::create_dir(root_path.join("src")).expect("create src");
        fs::create_dir_all(root_path.join(".venv/lib")).expect("create .venv/lib");
        (root, root_path)
    }

    fn changed_files(events: &Receiver<WatchEvent>) -> Option<HashSet<String>> {
        events
            .recv_timeout(GATHERING_TIME * 4)
            .ok()
            .map(|event| event.changed_files)
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_changes_in_a_folder_git_ignores_are_not_reported() {
        let (_root, root_path) = repository_with_an_ignored_folder();
        let (_handle, events) = setup_watcher(&root_path).expect("watcher");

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
        let (_root, root_path) = repository_with_an_ignored_folder();
        let (_handle, events) = setup_watcher(&root_path).expect("watcher");

        fs::create_dir_all(root_path.join("src/new/deeper")).expect("create folders");
        wait_for_path(&events, "src/new");

        fs::write(root_path.join("src/new/deeper/b.rs"), "one\n").expect("write the file");
        assert_eq!(
            changed_files(&events),
            Some(HashSet::from(["src/new/deeper/b.rs".to_string()]))
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn test_what_git_writes_on_a_commit_or_checkout_is_reported() {
        let (_root, root_path) = repository_with_an_ignored_folder();
        let (_handle, events) = setup_watcher(&root_path).expect("watcher");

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
}
