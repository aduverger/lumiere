use std::collections::HashMap;
use std::fmt::Write;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::vcs::TreeRef;

use super::impact::{DiffLineSpans, ImpactModel};
use super::scip::{extract_call_graph, parse_scip_index, CallGraph, ScipIndex};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Error, Debug)]
pub enum IndexerError {
    #[error(
        "Impact analysis couldn't detect a supported project (Cargo.toml, tsconfig.json, \
         package.json, go.mod, pyproject.toml). Configure `[projections.impact] indexer = [...]` \
         in config.toml."
    )]
    UnsupportedProject,

    #[error("Impact analysis needs `{binary}` for {language}. Install it with: `{install_hint}`")]
    MissingIndexer {
        language: &'static str,
        binary: String,
        install_hint: String,
    },

    #[error("Impact indexer `{binary}` failed: {stderr}")]
    IndexerFailed { binary: String, stderr: String },

    #[error("Failed to read impact index: {0}")]
    InvalidIndex(String),

    #[error("Cannot index historical commit snapshot: {0}")]
    UnsupportedCommitSnapshot(String),

    #[error("Impact indexing cancelled")]
    Cancelled,

    #[error("I/O error during impact indexing: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexerSpec {
    pub language: &'static str,
    pub program: String,
    pub args: Vec<String>,
    pub install_hint: Option<&'static str>,
}

impl IndexerSpec {
    /// Deterministic short hash of this indexer command so switching indexers invalidates cached files.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.program.as_bytes());
        for arg in &self.args {
            hasher.update([0]);
            hasher.update(arg.as_bytes());
        }
        short_hex(hasher)
    }

    fn expand_args(&self, output_path: &Path) -> (Vec<String>, bool) {
        let output_str = output_path.to_string_lossy();
        let mut substituted = false;
        let args = self
            .args
            .iter()
            .map(|arg| {
                if arg.contains("{output}") {
                    substituted = true;
                    arg.replace("{output}", &output_str)
                } else {
                    arg.clone()
                }
            })
            .collect();
        (args, substituted)
    }
}

struct BuiltinIndexer {
    markers: &'static [&'static str],
    language: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    install_hint: &'static str,
}

const BUILTIN_INDEXERS: &[BuiltinIndexer] = &[
    BuiltinIndexer {
        markers: &["Cargo.toml"],
        language: "Rust",
        program: "rust-analyzer",
        args: &["scip", ".", "--output", "{output}"],
        install_hint: "rustup component add rust-analyzer",
    },
    BuiltinIndexer {
        markers: &["tsconfig.json", "package.json"],
        language: "TypeScript/JavaScript",
        program: "scip-typescript",
        args: &["index", "--output", "{output}"],
        install_hint: "npm install -g @sourcegraph/scip-typescript",
    },
    BuiltinIndexer {
        markers: &["go.mod"],
        language: "Go",
        program: "scip-go",
        args: &["--output", "{output}"],
        install_hint: "go install github.com/sourcegraph/scip-go/cmd/scip-go@latest",
    },
    BuiltinIndexer {
        markers: &["pyproject.toml", "setup.py"],
        language: "Python",
        program: "scip-python",
        args: &["index", ".", "--output", "{output}"],
        install_hint: "npm install -g @sourcegraph/scip-python",
    },
];

/// Detects the repository's language indexer from root marker files unless an explicit
/// `[projections.impact] indexer = [...]` override was configured.
pub fn resolve_indexer(
    repo_root: &Path,
    override_cmd: Option<&[String]>,
) -> Result<IndexerSpec, IndexerError> {
    if let Some(cmd) = override_cmd {
        let Some((program, rest)) = cmd.split_first() else {
            return Err(IndexerError::UnsupportedProject);
        };
        return Ok(IndexerSpec {
            language: "custom project",
            program: program.clone(),
            args: rest.to_vec(),
            install_hint: None,
        });
    }

    for entry in BUILTIN_INDEXERS {
        if entry
            .markers
            .iter()
            .any(|marker| repo_root.join(marker).is_file())
        {
            return Ok(IndexerSpec {
                language: entry.language,
                program: entry.program.to_owned(),
                args: entry.args.iter().map(|&arg| arg.to_owned()).collect(),
                install_hint: Some(entry.install_hint),
            });
        }
    }

    Err(IndexerError::UnsupportedProject)
}

pub fn find_binary_in_path(binary: &str) -> Option<PathBuf> {
    let candidate = Path::new(binary);
    if candidate.components().count() > 1 {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(binary);
        if full.is_file() {
            return Some(full);
        }
        #[cfg(windows)]
        {
            let with_exe = dir.join(format!("{binary}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

pub fn ensure_indexer_available(spec: &IndexerSpec) -> Result<PathBuf, IndexerError> {
    find_binary_in_path(&spec.program).ok_or_else(|| IndexerError::MissingIndexer {
        language: spec.language,
        binary: spec.program.clone(),
        install_hint: spec.install_hint.map_or_else(
            || format!("ensure `{}` is installed and on PATH", spec.program),
            str::to_owned,
        ),
    })
}

pub fn default_cache_root() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("lumiere/projections/scip"));
    }
    dirs::cache_dir().map(|dir| dir.join("lumiere/projections/scip"))
}

fn repo_cache_key(repo_common_dir: &Path) -> String {
    let mut repo_hasher = Sha256::new();
    let canonical = fs::canonicalize(repo_common_dir).unwrap_or_else(|_| repo_common_dir.into());
    repo_hasher.update(canonical.to_string_lossy().as_bytes());
    short_hex(repo_hasher)
}

fn resolve_commit_oid(git_dir: &Path, rev: &str) -> Result<String, IndexerError> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(["rev-parse", "--verify", &format!("{rev}^{{commit}}")])
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(IndexerError::UnsupportedCommitSnapshot(format!(
            "failed to resolve commit `{rev}`: {stderr}"
        )));
    }
    let oid = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if oid.is_empty() {
        return Err(IndexerError::UnsupportedCommitSnapshot(format!(
            "empty commit OID resolved for `{rev}`"
        )));
    }
    Ok(oid)
}

/// Computes the deterministic cache path for a committed snapshot identified by its immutable OID.
#[must_use]
pub fn scip_cache_path(
    cache_root: &Path,
    repo_common_dir: &Path,
    commit_oid: &str,
    spec: &IndexerSpec,
) -> PathBuf {
    let repo_key = repo_cache_key(repo_common_dir);
    let safe_commit: String = commit_oid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let indexer_key = spec.fingerprint();
    cache_root
        .join(repo_key)
        .join(format!("{safe_commit}-{indexer_key}.scip"))
}

fn short_hex(hasher: Sha256) -> String {
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Exclusive temporary directory cleaned up automatically on drop.
struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, std::io::Error> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..64 {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("{prefix}-{pid}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "failed to allocate unique temporary directory",
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Detached temporary Git worktree cleaned up on drop.
struct TempWorktree {
    git_dir: PathBuf,
    dir: TempDirGuard,
}

impl TempWorktree {
    fn checkout(git_dir: &Path, commit_sha: &str) -> Result<Self, IndexerError> {
        let dir = TempDirGuard::create("lumiere-impact-wt")?;
        let output = Command::new("git")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["worktree", "add", "--detach", "--quiet"])
            .arg(dir.path())
            .arg(commit_sha)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(IndexerError::UnsupportedCommitSnapshot(format!(
                "git worktree add failed for {commit_sha}: {stderr}"
            )));
        }
        Ok(Self {
            git_dir: git_dir.to_path_buf(),
            dir,
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for TempWorktree {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .arg("--git-dir")
            .arg(&self.git_dir)
            .args(["worktree", "remove", "--force"])
            .arg(self.dir.path())
            .output();
    }
}

fn spawn_pipe_reader(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut reader) = pipe {
            let _ = reader.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).trim().to_owned()
    })
}

fn run_indexer_to_bytes(
    spec: &IndexerSpec,
    binary: &Path,
    work_dir: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, IndexerError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(IndexerError::Cancelled);
    }
    let out_dir = TempDirGuard::create("lumiere-impact-out")?;
    let output_file = out_dir.path().join("index.scip");
    let (args, substituted) = spec.expand_args(&output_file);

    let mut child = Command::new(binary)
        .args(&args)
        .current_dir(work_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout_reader = spawn_pipe_reader(child.stdout.take());
    let stderr_reader = spawn_pipe_reader(child.stderr.take());

    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            // Do not join pipe readers on cancel: grandchildren may still hold pipe FDs open.
            return Err(IndexerError::Cancelled);
        }
        thread::sleep(Duration::from_millis(25));
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    if !status.success() {
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(IndexerError::IndexerFailed {
            binary: spec.program.clone(),
            stderr: detail,
        });
    }

    let expected = if substituted {
        output_file
    } else {
        work_dir.join("index.scip")
    };
    fs::read(&expected).map_err(|err| {
        IndexerError::InvalidIndex(format!(
            "indexer `{}` succeeded but did not write {}: {err}",
            spec.program,
            expected.display()
        ))
    })
}

fn write_cache_atomic(cache_path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cache_path.with_extension(format!("scip.tmp-{}-{seq}", std::process::id()));
    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, cache_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Snapshot of a changed file's before/after contents passed from the VCS layer so impact
/// analysis stays VCS-agnostic (Git and Jujutsu) without shelling out to `git diff`/`git show`.
#[derive(Clone, Debug)]
pub struct ChangedFileSnapshot {
    pub path: String,
    pub old_content: String,
    pub new_content: String,
}

/// Self-contained, `Send`-safe input bundle for building an [`ImpactModel`] on a worker thread.
#[derive(Clone, Debug)]
pub struct ImpactJob {
    pub repo_root: PathBuf,
    pub repo_common_dir: PathBuf,
    pub git_dir: Option<PathBuf>,
    pub before_ref: TreeRef,
    pub after_ref: TreeRef,
    pub changed_files: Vec<ChangedFileSnapshot>,
    pub override_indexer: Option<Vec<String>>,
    pub precomputed_scip: Option<(PathBuf, PathBuf)>,
    pub cache_root: Option<PathBuf>,
}

#[cfg(test)]
/// Indexes one [`TreeRef`] snapshot, resolving commit refs to immutable OIDs before
/// reading/writing the commit-keyed disk cache and running in-place for `WorkingTree`.
pub fn load_or_index_snapshot(
    job: &ImpactJob,
    tree_ref: &TreeRef,
    spec: &IndexerSpec,
    binary: &Path,
) -> Result<ScipIndex, IndexerError> {
    load_or_index_snapshot_cancellable(job, tree_ref, spec, binary, &AtomicBool::new(false))
}

fn load_or_index_snapshot_cancellable(
    job: &ImpactJob,
    tree_ref: &TreeRef,
    spec: &IndexerSpec,
    binary: &Path,
    cancel: &AtomicBool,
) -> Result<ScipIndex, IndexerError> {
    match tree_ref {
        TreeRef::Empty => Ok(ScipIndex::default()),
        TreeRef::WorkingTree => {
            let bytes = run_indexer_to_bytes(spec, binary, &job.repo_root, cancel)?;
            parse_scip_index(&bytes).map_err(IndexerError::InvalidIndex)
        }
        TreeRef::Commit(rev) => {
            let Some(git_dir) = job.git_dir.as_deref() else {
                return Err(IndexerError::UnsupportedCommitSnapshot(
                    "historical commit indexing requires a Git-backed repository (or pass \
                     --scip-before and --scip-after)"
                        .to_owned(),
                ));
            };
            let oid = resolve_commit_oid(git_dir, rev)?;
            let cache_path = job
                .cache_root
                .clone()
                .or_else(default_cache_root)
                .map(|root| scip_cache_path(&root, &job.repo_common_dir, &oid, spec));

            if let Some(path) = cache_path.as_deref() {
                if let Ok(bytes) = fs::read(path) {
                    if let Ok(index) = parse_scip_index(&bytes) {
                        return Ok(index);
                    }
                }
            }

            if cancel.load(Ordering::Relaxed) {
                return Err(IndexerError::Cancelled);
            }
            let worktree = TempWorktree::checkout(git_dir, &oid)?;
            let bytes = run_indexer_to_bytes(spec, binary, worktree.path(), cancel)?;
            let index = parse_scip_index(&bytes).map_err(IndexerError::InvalidIndex)?;
            if let Some(path) = cache_path.as_deref() {
                let _ = write_cache_atomic(path, &bytes);
            }
            Ok(index)
        }
    }
}

fn extract_enriched_graph(
    index: &ScipIndex,
    repo_root: &Path,
    changed_by_path: &HashMap<&str, &str>,
) -> CallGraph {
    let mut graph = extract_call_graph(index);
    graph.enrich_quality(|path| {
        if let Some(&content) = changed_by_path.get(path) {
            return Some(content.to_owned());
        }
        fs::read_to_string(repo_root.join(path)).ok()
    });
    graph
}

fn load_graph_from_scip_file(
    path: &Path,
    repo_root: &Path,
    changed_by_path: &HashMap<&str, &str>,
) -> Result<CallGraph, IndexerError> {
    let bytes = fs::read(path)?;
    let index = parse_scip_index(&bytes).map_err(IndexerError::InvalidIndex)?;
    Ok(extract_enriched_graph(&index, repo_root, changed_by_path))
}

/// Cached `before` graph keyed by `(commit_sha, indexer_fingerprint)` so `--watch` refreshes
/// only re-index `after` (`WorkingTree`) without re-parsing or re-analyzing `before`.
#[derive(Clone, Debug)]
pub struct CachedBeforeGraph {
    pub key: String,
    pub graph: CallGraph,
}

fn load_indexed_graphs(
    job: &ImpactJob,
    old_by_path: &HashMap<&str, &str>,
    new_by_path: &HashMap<&str, &str>,
    cached_before: &mut Option<CachedBeforeGraph>,
    cancel: &AtomicBool,
) -> Result<(CallGraph, CallGraph), IndexerError> {
    let spec = resolve_indexer(&job.repo_root, job.override_indexer.as_deref())?;
    let binary = ensure_indexer_available(&spec)?;

    let before_resolved = match (&job.before_ref, job.git_dir.as_deref()) {
        (TreeRef::Commit(rev), Some(git_dir)) => Some(resolve_commit_oid(git_dir, rev)?),
        _ => None,
    };
    let before_cache_key = before_resolved.as_deref().map(|oid| {
        format!(
            "{}:{oid}:{}",
            repo_cache_key(&job.repo_common_dir),
            spec.fingerprint()
        )
    });
    let before_ref_resolved =
        before_resolved.map_or_else(|| job.before_ref.clone(), TreeRef::Commit);

    let before = match (&before_cache_key, cached_before.as_ref()) {
        (Some(key), Some(entry)) if &entry.key == key => entry.graph.clone(),
        _ => {
            let before_index = load_or_index_snapshot_cancellable(
                job,
                &before_ref_resolved,
                &spec,
                &binary,
                cancel,
            )?;
            let graph = extract_enriched_graph(&before_index, &job.repo_root, old_by_path);
            if let Some(key) = before_cache_key {
                *cached_before = Some(CachedBeforeGraph {
                    key,
                    graph: graph.clone(),
                });
            }
            graph
        }
    };

    let after_index =
        load_or_index_snapshot_cancellable(job, &job.after_ref, &spec, &binary, cancel)?;
    let after = extract_enriched_graph(&after_index, &job.repo_root, new_by_path);
    Ok((before, after))
}

#[cfg(test)]
/// Executes a full [`ImpactJob`], optionally reusing an in-memory `before` graph across
/// `--watch` refreshes.
pub fn run_impact_job(
    job: &ImpactJob,
    cached_before: &mut Option<CachedBeforeGraph>,
) -> Result<ImpactModel, IndexerError> {
    run_impact_job_cancellable(job, cached_before, &AtomicBool::new(false))
}

pub(crate) fn run_impact_job_cancellable(
    job: &ImpactJob,
    cached_before: &mut Option<CachedBeforeGraph>,
    cancel: &AtomicBool,
) -> Result<ImpactModel, IndexerError> {
    let old_by_path: HashMap<&str, &str> = job
        .changed_files
        .iter()
        .map(|f| (f.path.as_str(), f.old_content.as_str()))
        .collect();
    let new_by_path: HashMap<&str, &str> = job
        .changed_files
        .iter()
        .map(|f| (f.path.as_str(), f.new_content.as_str()))
        .collect();

    let (before_graph, after_graph) = if let Some((before_path, after_path)) = &job.precomputed_scip
    {
        (
            load_graph_from_scip_file(before_path, &job.repo_root, &old_by_path)?,
            load_graph_from_scip_file(after_path, &job.repo_root, &new_by_path)?,
        )
    } else {
        load_indexed_graphs(job, &old_by_path, &new_by_path, cached_before, cancel)?
    };

    let spans = DiffLineSpans::from_file_contents(job.changed_files.iter().map(|f| {
        (
            f.path.as_str(),
            f.old_content.as_str(),
            f.new_content.as_str(),
        )
    }));
    Ok(ImpactModel::build(&before_graph, &after_graph, &spans))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::scip::test_encoder::*;
    use crate::vcs::test_utils::git;
    use crate::vcs::{GitBackend, VcsBackend};

    fn init_git_repo(initial_path: &str, initial_content: &str) -> (tempfile::TempDir, GitBackend) {
        let dir = tempfile::tempdir().expect("tempdir");
        git(dir.path(), &["init"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "user.name", "Test User"]);
        let full = dir.path().join(initial_path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full, initial_content).unwrap();
        git(dir.path(), &["add", "."]);
        git(dir.path(), &["commit", "-m", "init"]);
        let backend = GitBackend::new(dir.path()).expect("git backend");
        (dir, backend)
    }

    #[test]
    fn detects_language_indexers_and_respects_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(matches!(
            resolve_indexer(dir.path(), None),
            Err(IndexerError::UnsupportedProject)
        ));

        fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let rust = resolve_indexer(dir.path(), None).expect("rust");
        assert_eq!(rust.program, "rust-analyzer");
        assert_eq!(rust.language, "Rust");
        assert!(rust.install_hint.unwrap().contains("rustup"));

        let custom = resolve_indexer(
            dir.path(),
            Some(&["my-indexer".to_owned(), "--out={output}".to_owned()]),
        )
        .expect("custom");
        assert_eq!(custom.program, "my-indexer");
        assert_eq!(custom.args, vec!["--out={output}"]);

        let ts_dir = tempfile::tempdir().expect("tempdir");
        fs::write(ts_dir.path().join("tsconfig.json"), "{}").unwrap();
        assert_eq!(
            resolve_indexer(ts_dir.path(), None).unwrap().program,
            "scip-typescript"
        );

        let go_dir = tempfile::tempdir().expect("tempdir");
        fs::write(go_dir.path().join("go.mod"), "module example.com/a\n").unwrap();
        assert_eq!(
            resolve_indexer(go_dir.path(), None).unwrap().program,
            "scip-go"
        );

        let py_dir = tempfile::tempdir().expect("tempdir");
        fs::write(py_dir.path().join("pyproject.toml"), "[project]\n").unwrap();
        assert_eq!(
            resolve_indexer(py_dir.path(), None).unwrap().program,
            "scip-python"
        );

        // Missing binary yields a clear install hint without exposing SCIP jargon.
        let missing = IndexerSpec {
            language: "Rust",
            program: "lumiere-nonexistent-indexer-bin-xyz".to_owned(),
            args: Vec::new(),
            install_hint: Some("rustup component add rust-analyzer"),
        };
        let msg = ensure_indexer_available(&missing)
            .expect_err("missing")
            .to_string();
        assert!(msg.contains("rustup component add rust-analyzer"));
        assert!(!msg.contains("SCIP"));
    }

    #[test]
    fn commit_cache_path_changes_with_commit_and_indexer_and_hits_disk_cache() {
        let (repo_dir, backend) = init_git_repo("src/lib.rs", "pub fn f() -> i32 { 1 }\n");
        let head = backend.resolve_ref("HEAD").expect("head");

        let cache_dir = tempfile::tempdir().expect("cache");
        let spec_a = IndexerSpec {
            language: "Rust",
            program: "indexer-a".to_owned(),
            args: vec!["--output".to_owned(), "{output}".to_owned()],
            install_hint: None,
        };
        let spec_b = IndexerSpec {
            language: "Rust",
            program: "indexer-b".to_owned(),
            args: vec!["--output".to_owned(), "{output}".to_owned()],
            install_hint: None,
        };
        let p_a = scip_cache_path(cache_dir.path(), repo_dir.path(), &head, &spec_a);
        let p_b = scip_cache_path(cache_dir.path(), repo_dir.path(), &head, &spec_b);
        assert_ne!(p_a, p_b);

        // Pre-populate commit cache; load_or_index_snapshot must read it without invoking the binary.
        let sym = "rust-analyzer cargo app 0.1.0 f().";
        let doc = encode_document(
            "src/lib.rs",
            &[encode_occurrence(&[0, 0, 1], &[0, 0, 0, 23], sym, 1)],
            &[encode_symbol_info(sym, 17, "f", "pub fn f() -> i32")],
        );
        write_cache_atomic(&p_a, &encode_index(&[doc])).expect("write cache");

        let job = ImpactJob {
            repo_root: repo_dir.path().to_path_buf(),
            repo_common_dir: repo_dir.path().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref: TreeRef::Commit(head.clone()),
            after_ref: TreeRef::WorkingTree,
            changed_files: Vec::new(),
            override_indexer: None,
            precomputed_scip: None,
            cache_root: Some(cache_dir.path().to_path_buf()),
        };
        let loaded = load_or_index_snapshot(
            &job,
            &TreeRef::Commit(head),
            &spec_a,
            Path::new("/nonexistent/should-not-run"),
        )
        .expect("cache hit");
        assert_eq!(loaded.documents.len(), 1);
        assert_eq!(loaded.documents[0].relative_path, "src/lib.rs");
    }

    #[test]
    fn runs_precomputed_scip_job_against_git_repo() {
        let before_src = "pub fn compute(x: i32) -> i32 {\n    x + 1\n}\n";
        let after_src = "pub fn compute(x: i32, y: i32) -> i32 {\n    x + y\n}\n";
        let (repo_dir, backend) = init_git_repo("src/lib.rs", before_src);
        fs::write(repo_dir.path().join("src/lib.rs"), after_src).unwrap();

        let tmp = tempfile::tempdir().expect("tmp");
        let sym = "rust-analyzer cargo app 0.1.0 compute().";
        let write_scip = |name: &str, sig: &str| {
            let doc = encode_document(
                "src/lib.rs",
                &[encode_occurrence(&[0, 7, 14], &[0, 0, 2, 1], sym, 1)],
                &[encode_symbol_info(sym, 17, "compute", sig)],
            );
            let p = tmp.path().join(name);
            fs::write(&p, encode_index(&[doc])).unwrap();
            p
        };
        let before_path = write_scip("before.scip", "pub fn compute(x: i32) -> i32");
        let after_path = write_scip("after.scip", "pub fn compute(x: i32, y: i32) -> i32");

        let job = ImpactJob {
            repo_root: repo_dir.path().to_path_buf(),
            repo_common_dir: repo_dir.path().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref: TreeRef::Commit(backend.resolve_ref("HEAD").unwrap()),
            after_ref: TreeRef::WorkingTree,
            changed_files: vec![ChangedFileSnapshot {
                path: "src/lib.rs".to_owned(),
                old_content: before_src.to_owned(),
                new_content: after_src.to_owned(),
            }],
            override_indexer: None,
            precomputed_scip: Some((before_path, after_path)),
            cache_root: None,
        };

        let mut before_cache = None;
        let model = run_impact_job(&job, &mut before_cache).expect("run job");
        assert_eq!(model.changed_symbol_count(), 1);
        let sym_entry = model.symbols.values().next().unwrap();
        let change = sym_entry.change.as_ref().unwrap();
        assert_eq!(change.added_lines, 2);
        assert_eq!(change.deleted_lines, 2);
        assert!(change.flags.iter().any(|f| f == "sig"));
    }

    #[cfg(unix)]
    #[test]
    fn indexes_commit_via_temp_worktree_caches_before_and_surfaces_indexer_failures() {
        use std::os::unix::fs::PermissionsExt;

        let before_src = "pub fn total(x: i32) -> i32 { x }\n";
        let after_src = "pub fn total(x: i32) -> i32 { x + 1 }\n";
        let (repo_dir, backend) = init_git_repo("src/lib.rs", before_src);
        fs::write(repo_dir.path().join("src/lib.rs"), after_src).unwrap();
        let head = backend.resolve_ref("HEAD").unwrap();

        let scratch = tempfile::tempdir().expect("scratch");
        let fixture_scip = scratch.path().join("fixture.scip");
        let sym = "rust-analyzer cargo app 0.1.0 total().";
        let doc = encode_document(
            "src/lib.rs",
            &[encode_occurrence(&[0, 7, 12], &[0, 0, 0, 32], sym, 1)],
            &[encode_symbol_info(
                sym,
                17,
                "total",
                "pub fn total(x: i32) -> i32",
            )],
        );
        fs::write(&fixture_scip, encode_index(&[doc])).unwrap();

        let count_file = scratch.path().join("invocations.log");
        let script = scratch.path().join("fake-indexer.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$PWD\" >> \"{}\"\ncp \"{}\" \"$1\"\n",
                count_file.display(),
                fixture_scip.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let cache_dir = scratch.path().join("cache");
        let job = ImpactJob {
            repo_root: repo_dir.path().to_path_buf(),
            repo_common_dir: repo_dir.path().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref: TreeRef::Commit(head.clone()),
            after_ref: TreeRef::WorkingTree,
            changed_files: vec![ChangedFileSnapshot {
                path: "src/lib.rs".to_owned(),
                old_content: before_src.to_owned(),
                new_content: after_src.to_owned(),
            }],
            override_indexer: Some(vec![
                script.to_string_lossy().into_owned(),
                "{output}".to_owned(),
            ]),
            precomputed_scip: None,
            cache_root: Some(cache_dir.clone()),
        };

        // First run indexes both HEAD (in a detached temp worktree) and WorkingTree.
        let mut before_cache = None;
        let model = run_impact_job(&job, &mut before_cache).expect("first run");
        assert_eq!(model.changed_symbol_count(), 1);
        assert!(before_cache.is_some());
        let first_invocations = fs::read_to_string(&count_file).unwrap();
        assert_eq!(first_invocations.lines().count(), 2);

        // Detached temp worktree must be fully cleaned up.
        let wt_list = Command::new("git")
            .arg("--git-dir")
            .arg(backend.git_dir().unwrap())
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        let wt_count = String::from_utf8_lossy(&wt_list.stdout)
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count();
        assert_eq!(wt_count, 1);

        // Second run (`--watch` refresh) reuses in-memory `before_cache` and only runs for after.
        let _ = run_impact_job(&job, &mut before_cache).expect("watch refresh");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 3);

        // Fresh process (empty in-memory cache) hits the commit disk cache and still only runs after.
        let mut fresh_cache = None;
        let _ = run_impact_job(&job, &mut fresh_cache).expect("disk cache hit");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 4);

        // Mutable ref `HEAD`: advancing HEAD with a new commit must invalidate both in-memory
        // and disk caches and re-index the new commit rather than serving stale `HEAD-*.scip`.
        let mut head_job = job.clone();
        head_job.before_ref = TreeRef::Commit("HEAD".to_owned());
        let _ = run_impact_job(&head_job, &mut before_cache).expect("HEAD matches cached OID");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 5);

        fs::write(repo_dir.path().join("src/lib.rs"), after_src).unwrap();
        git(repo_dir.path(), &["add", "."]);
        git(repo_dir.path(), &["commit", "-m", "advance HEAD"]);
        let _ = run_impact_job(&head_job, &mut before_cache).expect("HEAD advanced");
        // Both new HEAD commit (cache miss) and WorkingTree must run (+2 invocations -> 7).
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 7);

        // Failing indexer surfaces stderr via IndexerError::IndexerFailed.
        let fail_script = scratch.path().join("fail-indexer.sh");
        fs::write(&fail_script, "#!/bin/sh\necho 'boom' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&fail_script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut fail_job = job;
        fail_job.override_indexer = Some(vec![
            fail_script.to_string_lossy().into_owned(),
            "{output}".to_owned(),
        ]);
        let err = run_impact_job(&fail_job, &mut None).expect_err("must fail");
        assert!(matches!(err, IndexerError::IndexerFailed { ref stderr, .. } if stderr == "boom"));
    }
}
