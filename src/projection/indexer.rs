use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::vcs::TreeRef;

use super::impact::{DiffLineSpans, ImpactModel};
use super::scip::{extract_call_graph, parse_scip_index, CallGraph, ScipIndex, SymbolNode};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_WORKING_TREE_CACHE_FILES: usize = 4;
const RUST_ANALYZER_FAST_CONFIG: &str = r#"{"cargo":{"noDeps":true,"sysroot":null}}"#;
const RUST_ANALYZER_FAST_FINGERPRINT_TAG: &str = "rust-fast-v1";

/// Speed vs completeness preset for Impact indexing and AST quality analysis.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ImpactMode {
    /// Skips third-party dependencies and Rust sysroot during indexing and runs Tree-sitter
    /// quality analysis only on changed files.
    #[default]
    Fast,
    /// Runs full dependency + sysroot indexing and whole-repository Tree-sitter quality analysis.
    Full,
}

/// Where built-in Rust indexing stores Cargo build-script and proc-macro artifacts.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CargoTargetMode {
    /// Reuses `$CARGO_TARGET_DIR` if set, otherwise `<repo>/target` (zero warmup on built repos).
    #[default]
    Repo,
    /// Uses an isolated Lumiere cache directory (`~/.cache/lumiere/projections/cargo-target/<repo>`)
    /// so indexing never locks or writes into `<repo>/target`.
    Cache,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinLanguage {
    Rust,
    TypeScript,
    Go,
    Python,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexerSpec {
    pub language: &'static str,
    pub builtin: Option<BuiltinLanguage>,
    pub mode: ImpactMode,
    pub program: String,
    pub args: Vec<String>,
    pub install_hint: Option<&'static str>,
}

impl IndexerSpec {
    /// Deterministic short hash of this indexer command so switching indexers or modes
    /// invalidates cached files.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.program.as_bytes());
        for arg in &self.args {
            hasher.update([0]);
            hasher.update(arg.as_bytes());
        }
        if self.uses_rust_fast_config() {
            hasher.update([0]);
            hasher.update(RUST_ANALYZER_FAST_FINGERPRINT_TAG.as_bytes());
        }
        short_hex(hasher)
    }

    const fn uses_rust_fast_config(&self) -> bool {
        matches!(self.builtin, Some(BuiltinLanguage::Rust)) && matches!(self.mode, ImpactMode::Fast)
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
    builtin: BuiltinLanguage,
    language: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    install_hint: &'static str,
}

const BUILTIN_INDEXERS: &[BuiltinIndexer] = &[
    BuiltinIndexer {
        markers: &["Cargo.toml"],
        builtin: BuiltinLanguage::Rust,
        language: "Rust",
        program: "rust-analyzer",
        args: &["scip", ".", "--output", "{output}"],
        install_hint: "rustup component add rust-analyzer",
    },
    BuiltinIndexer {
        markers: &["tsconfig.json", "package.json"],
        builtin: BuiltinLanguage::TypeScript,
        language: "TypeScript/JavaScript",
        program: "scip-typescript",
        args: &["index", "--no-progress-bar", "--output", "{output}"],
        install_hint: "npm install -g @sourcegraph/scip-typescript",
    },
    BuiltinIndexer {
        markers: &["go.mod"],
        builtin: BuiltinLanguage::Go,
        language: "Go",
        program: "scip-go",
        args: &["--output", "{output}"],
        install_hint: "go install github.com/sourcegraph/scip-go/cmd/scip-go@latest",
    },
    BuiltinIndexer {
        markers: &["pyproject.toml", "setup.py"],
        builtin: BuiltinLanguage::Python,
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
    mode: ImpactMode,
) -> Result<IndexerSpec, IndexerError> {
    if let Some(cmd) = override_cmd {
        let Some((program, rest)) = cmd.split_first() else {
            return Err(IndexerError::UnsupportedProject);
        };
        return Ok(IndexerSpec {
            language: "custom project",
            builtin: None,
            mode,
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
                builtin: Some(entry.builtin),
                mode,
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

/// Dedicated Lumiere-owned `CARGO_TARGET_DIR` for isolated Rust indexing so historical
/// worktrees and background refreshes never lock or dirty `<repo>/target`.
#[must_use]
pub fn rust_cargo_target_dir(cache_root: &Path, repo_common_dir: &Path) -> PathBuf {
    let repo_key = repo_cache_key(repo_common_dir);
    let base = if cache_root.file_name().is_some_and(|n| n == "scip") {
        cache_root.parent().unwrap_or(cache_root)
    } else {
        cache_root
    };
    base.join("cargo-target").join(repo_key)
}

fn resolve_cargo_target_dir(job: &ImpactJob, cache_root: Option<&Path>) -> Option<PathBuf> {
    match job.cargo_target {
        CargoTargetMode::Repo => {
            if std::env::var_os("CARGO_TARGET_DIR").is_some_and(|v| !v.is_empty()) {
                None
            } else {
                Some(job.repo_root.join("target"))
            }
        }
        CargoTargetMode::Cache => {
            cache_root.map(|root| rust_cargo_target_dir(root, &job.repo_common_dir))
        }
    }
}

fn working_tree_cache_path(
    cache_root: &Path,
    job: &ImpactJob,
    head_oid: &str,
    before_oid: Option<&str>,
    spec: &IndexerSpec,
) -> Option<PathBuf> {
    if job.changed_files.is_empty() {
        return None;
    }
    let mut sorted: Vec<&ChangedFileSnapshot> = job.changed_files.iter().collect();
    sorted.sort_unstable_by(|a, b| a.path.cmp(&b.path));

    let mut hasher = Sha256::new();
    hasher.update(head_oid.as_bytes());
    hasher.update([0]);
    if let Some(before) = before_oid {
        hasher.update(before.as_bytes());
    }
    hasher.update([0]);
    for file in sorted {
        hasher.update(file.path.as_bytes());
        hasher.update([0]);
        hasher.update((file.new_content.len() as u64).to_le_bytes());
        hasher.update(file.new_content.as_bytes());
        hasher.update([0xff]);
    }
    let wt_hash = short_hex(hasher);
    let repo_key = repo_cache_key(&job.repo_common_dir);
    let indexer_key = spec.fingerprint();
    Some(
        cache_root
            .join(repo_key)
            .join(format!("wt-{wt_hash}-{indexer_key}.scip")),
    )
}

fn prune_working_tree_cache(cache_dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let mut wt_files: Vec<(SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name_str = name.to_str()?;
            if !name_str.starts_with("wt-")
                || !Path::new(name_str)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("scip"))
            {
                return None;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((modified, entry.path()))
        })
        .collect();
    if wt_files.len() <= keep {
        return;
    }
    wt_files.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
    for (_, path) in wt_files.into_iter().skip(keep) {
        let _ = fs::remove_file(path);
    }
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
/// Links gitignored dependency directories (`node_modules`, `.venv`, `venv`) from the
/// main repository into the worktree when present so TypeScript/Python indexers resolve
/// project dependencies cleanly, and removes those symlinks before worktree teardown.
struct TempWorktree {
    git_dir: PathBuf,
    dir: TempDirGuard,
    linked_deps: Vec<PathBuf>,
}

const WORKTREE_SHARED_DEP_DIRS: &[&str] = &["node_modules", ".venv", "venv"];

impl TempWorktree {
    fn checkout(git_dir: &Path, commit_sha: &str, repo_root: &Path) -> Result<Self, IndexerError> {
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
        let linked_deps = link_shared_dep_dirs(repo_root, dir.path());
        Ok(Self {
            git_dir: git_dir.to_path_buf(),
            dir,
            linked_deps,
        })
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

#[cfg(unix)]
fn link_shared_dep_dirs(repo_root: &Path, worktree_root: &Path) -> Vec<PathBuf> {
    let mut linked = Vec::new();
    for &name in WORKTREE_SHARED_DEP_DIRS {
        let src = repo_root.join(name);
        let dst = worktree_root.join(name);
        if src.is_dir() && !dst.exists() && std::os::unix::fs::symlink(&src, &dst).is_ok() {
            linked.push(dst);
        }
    }
    linked
}

#[cfg(not(unix))]
fn link_shared_dep_dirs(_repo_root: &Path, _worktree_root: &Path) -> Vec<PathBuf> {
    Vec::new()
}

impl Drop for TempWorktree {
    fn drop(&mut self) {
        for link in &self.linked_deps {
            let _ = fs::remove_file(link);
        }
        let _ = Command::new("git")
            .arg("--git-dir")
            .arg(&self.git_dir)
            .args(["worktree", "remove", "--force"])
            .arg(self.dir.path())
            .output();
    }
}

struct CancelSignal<'a> {
    outer: &'a AtomicBool,
    local: &'a AtomicBool,
}

impl CancelSignal<'_> {
    fn is_cancelled(&self) -> bool {
        self.outer.load(Ordering::Relaxed) || self.local.load(Ordering::Relaxed)
    }
}

struct IndexerRunOpts<'a> {
    cargo_target_dir: Option<&'a Path>,
    rust_threads: Option<usize>,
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
    opts: &IndexerRunOpts<'_>,
    cancel: &CancelSignal<'_>,
) -> Result<Vec<u8>, IndexerError> {
    if cancel.is_cancelled() {
        return Err(IndexerError::Cancelled);
    }
    let out_dir = TempDirGuard::create("lumiere-impact-out")?;
    let output_file = out_dir.path().join("index.scip");
    let (mut args, substituted) = spec.expand_args(&output_file);

    if spec.uses_rust_fast_config() {
        let cfg_path = out_dir.path().join("ra-scip-config.json");
        fs::write(&cfg_path, RUST_ANALYZER_FAST_CONFIG)?;
        args.push("--config-path".to_owned());
        args.push(cfg_path.to_string_lossy().into_owned());
    }
    if spec.builtin == Some(BuiltinLanguage::Rust) {
        if let Some(threads) = opts.rust_threads {
            args.push("--num-threads".to_owned());
            args.push(threads.to_string());
        }
    }

    let mut cmd = Command::new(binary);
    cmd.args(&args)
        .current_dir(work_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if spec.builtin == Some(BuiltinLanguage::Rust) {
        if let Some(target_dir) = opts.cargo_target_dir {
            let _ = fs::create_dir_all(target_dir);
            cmd.env("CARGO_TARGET_DIR", target_dir);
        }
    }
    let mut child = cmd.spawn()?;
    let stdout_reader = spawn_pipe_reader(child.stdout.take());
    let stderr_reader = spawn_pipe_reader(child.stderr.take());

    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancel.is_cancelled() {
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
    pub mode: ImpactMode,
    pub cargo_target: CargoTargetMode,
    pub skip_working_tree_cache: bool,
    pub override_indexer: Option<Vec<String>>,
    pub precomputed_scip: Option<(PathBuf, PathBuf)>,
    pub cache_root: Option<PathBuf>,
}

struct SnapshotContext<'a> {
    job: &'a ImpactJob,
    spec: &'a IndexerSpec,
    binary: &'a Path,
    cache_root: Option<&'a Path>,
    before_oid: Option<&'a str>,
    opts: IndexerRunOpts<'a>,
}

fn read_cached_scip(cache_path: Option<&Path>) -> Option<ScipIndex> {
    let bytes = fs::read(cache_path?).ok()?;
    parse_scip_index(&bytes).ok()
}

fn read_commit_blobs(git_dir: &Path, oid: &str, paths: &[&str]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if paths.is_empty() {
        return out;
    }
    let Ok(mut child) = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return out;
    };
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return out;
    };
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        return out;
    };

    thread::scope(|scope| {
        let writer = scope.spawn(move || {
            for &path in paths {
                if writeln!(stdin, "{oid}:{path}").is_err() {
                    break;
                }
            }
        });
        let mut reader = BufReader::new(stdout);
        let mut header = String::new();
        for &path in paths {
            header.clear();
            let Ok(read_len) = reader.read_line(&mut header) else {
                break;
            };
            if read_len == 0 {
                break;
            }
            let parts: Vec<&str> = header.split_whitespace().collect();
            if parts.len() == 3 && parts[1] == "blob" {
                let Ok(size) = parts[2].parse::<usize>() else {
                    break;
                };
                let mut buf = vec![0_u8; size];
                if reader.read_exact(&mut buf).is_err() {
                    break;
                }
                let mut nl = [0_u8; 1];
                if reader.read_exact(&mut nl).is_err() {
                    break;
                }
                out.insert(path.to_owned(), String::from_utf8_lossy(&buf).into_owned());
            }
        }
        let _ = writer.join();
    });
    let _ = child.wait();
    out
}

fn read_snapshot_files(
    job: &ImpactJob,
    tree_ref: &TreeRef,
    changed_by_path: &HashMap<&str, &str>,
    only_changed: bool,
    paths: &[&str],
) -> HashMap<String, String> {
    let mut out = HashMap::with_capacity(paths.len());
    let mut unmodified: Vec<&str> = Vec::new();
    for &path in paths {
        if let Some(&content) = changed_by_path.get(path) {
            out.insert(path.to_owned(), content.to_owned());
        } else if !only_changed {
            unmodified.push(path);
        }
    }
    if unmodified.is_empty() {
        return out;
    }
    match tree_ref {
        TreeRef::Empty => {}
        TreeRef::WorkingTree => {
            for path in unmodified {
                if let Ok(content) = fs::read_to_string(job.repo_root.join(path)) {
                    out.insert(path.to_owned(), content);
                }
            }
        }
        TreeRef::Commit(rev) => {
            if let Some(git_dir) = job.git_dir.as_deref() {
                if let Ok(oid) = resolve_commit_oid(git_dir, rev) {
                    out.extend(read_commit_blobs(git_dir, &oid, &unmodified));
                }
            }
        }
    }
    out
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
    let never = AtomicBool::new(false);
    let cancel = CancelSignal {
        outer: &never,
        local: &never,
    };
    let cache_root = job.cache_root.clone().or_else(default_cache_root);
    let cargo_target = resolve_cargo_target_dir(job, cache_root.as_deref());
    let ctx = SnapshotContext {
        job,
        spec,
        binary,
        cache_root: cache_root.as_deref(),
        before_oid: None,
        opts: IndexerRunOpts {
            cargo_target_dir: cargo_target.as_deref(),
            rust_threads: None,
        },
    };
    load_or_index_snapshot_cancellable(&ctx, tree_ref, &cancel)
}

fn load_or_index_snapshot_cancellable(
    ctx: &SnapshotContext<'_>,
    tree_ref: &TreeRef,
    cancel: &CancelSignal<'_>,
) -> Result<ScipIndex, IndexerError> {
    match tree_ref {
        TreeRef::Empty => Ok(ScipIndex::default()),
        TreeRef::WorkingTree => {
            let wt_cache_path = (!ctx.job.skip_working_tree_cache)
                .then(|| {
                    ctx.cache_root.and_then(|root| {
                        let git_dir = ctx.job.git_dir.as_deref()?;
                        let head_oid = resolve_commit_oid(git_dir, "HEAD").ok()?;
                        working_tree_cache_path(root, ctx.job, &head_oid, ctx.before_oid, ctx.spec)
                    })
                })
                .flatten();
            if let Some(index) = read_cached_scip(wt_cache_path.as_deref()) {
                return Ok(index);
            }
            let bytes =
                run_indexer_to_bytes(ctx.spec, ctx.binary, &ctx.job.repo_root, &ctx.opts, cancel)?;
            let index = parse_scip_index(&bytes).map_err(IndexerError::InvalidIndex)?;
            if let Some(path) = wt_cache_path.as_deref() {
                if write_cache_atomic(path, &bytes).is_ok() {
                    if let Some(dir) = path.parent() {
                        prune_working_tree_cache(dir, MAX_WORKING_TREE_CACHE_FILES);
                    }
                }
            }
            Ok(index)
        }
        TreeRef::Commit(rev) => {
            let Some(git_dir) = ctx.job.git_dir.as_deref() else {
                return Err(IndexerError::UnsupportedCommitSnapshot(
                    "historical commit indexing requires a Git-backed repository (or pass \
                     --scip-before and --scip-after)"
                        .to_owned(),
                ));
            };
            let oid = resolve_commit_oid(git_dir, rev)?;
            let cache_path = ctx
                .cache_root
                .map(|root| scip_cache_path(root, &ctx.job.repo_common_dir, &oid, ctx.spec));
            if let Some(index) = read_cached_scip(cache_path.as_deref()) {
                return Ok(index);
            }
            if cancel.is_cancelled() {
                return Err(IndexerError::Cancelled);
            }
            let worktree = TempWorktree::checkout(git_dir, &oid, &ctx.job.repo_root)?;
            let bytes =
                run_indexer_to_bytes(ctx.spec, ctx.binary, worktree.path(), &ctx.opts, cancel)?;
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
    job: &ImpactJob,
    tree_ref: &TreeRef,
    changed_by_path: &HashMap<&str, &str>,
    reusable: Option<&BTreeMap<String, SymbolNode>>,
    changed_paths: &HashSet<&str>,
    only_changed: bool,
) -> CallGraph {
    let mut graph = extract_call_graph(index);
    graph.enrich_quality_reusing_unmodified(
        |paths| read_snapshot_files(job, tree_ref, changed_by_path, only_changed, paths),
        reusable,
        changed_paths,
        only_changed,
    );
    graph
}

fn enrich_graph_pair(
    before_index: &ScipIndex,
    after_index: &ScipIndex,
    job: &ImpactJob,
    before_ref: &TreeRef,
    old_by_path: &HashMap<&str, &str>,
    new_by_path: &HashMap<&str, &str>,
    changed_paths: &HashSet<&str>,
) -> (CallGraph, CallGraph) {
    let only_changed = job.mode == ImpactMode::Fast;
    if only_changed {
        return thread::scope(|scope| {
            let before_h = scope.spawn(|| {
                extract_enriched_graph(
                    before_index,
                    job,
                    before_ref,
                    old_by_path,
                    None,
                    changed_paths,
                    true,
                )
            });
            let after = extract_enriched_graph(
                after_index,
                job,
                &job.after_ref,
                new_by_path,
                None,
                changed_paths,
                true,
            );
            let before = before_h.join().unwrap_or_default();
            (before, after)
        });
    }

    let (mut before, mut after) = thread::scope(|scope| {
        let before_h = scope.spawn(|| extract_call_graph(before_index));
        let after = extract_call_graph(after_index);
        let before = before_h.join().unwrap_or_default();
        (before, after)
    });
    before.enrich_quality_reusing_unmodified(
        |paths| read_snapshot_files(job, before_ref, old_by_path, false, paths),
        None,
        changed_paths,
        false,
    );
    after.enrich_quality_reusing_unmodified(
        |paths| read_snapshot_files(job, &job.after_ref, new_by_path, false, paths),
        Some(&before.nodes),
        changed_paths,
        false,
    );
    (before, after)
}

fn load_precomputed_scip_indices(
    before_path: &Path,
    after_path: &Path,
) -> Result<(ScipIndex, ScipIndex), IndexerError> {
    let parse_file = |path: &Path| -> Result<ScipIndex, IndexerError> {
        let bytes = fs::read(path)?;
        parse_scip_index(&bytes).map_err(IndexerError::InvalidIndex)
    };
    let (before_res, after_res) = thread::scope(|scope| {
        let bh = scope.spawn(|| parse_file(before_path));
        let ar = parse_file(after_path);
        let br = bh.join().unwrap_or(Err(IndexerError::Cancelled));
        (br, ar)
    });
    Ok((before_res?, after_res?))
}

/// Cached `before` graph keyed by `(commit_sha, indexer_fingerprint, mode)` so `--watch`
/// refreshes only re-index `after` (`WorkingTree`) without re-parsing or re-analyzing `before`.
#[derive(Clone, Debug)]
pub struct CachedBeforeGraph {
    pub key: String,
    pub graph: CallGraph,
    pub enriched_paths: HashSet<String>,
}

fn load_before_and_after_indices(
    ctx: &SnapshotContext<'_>,
    before_ref: &TreeRef,
    outer_cancel: &AtomicBool,
) -> Result<(ScipIndex, ScipIndex), IndexerError> {
    let local_abort = AtomicBool::new(false);
    let signal = CancelSignal {
        outer: outer_cancel,
        local: &local_abort,
    };

    let (before_res, after_res) = thread::scope(|scope| {
        let before_handle = scope.spawn(|| {
            let res = load_or_index_snapshot_cancellable(ctx, before_ref, &signal);
            if res.is_err() {
                local_abort.store(true, Ordering::Relaxed);
            }
            res
        });
        let after_res = load_or_index_snapshot_cancellable(ctx, &ctx.job.after_ref, &signal);
        if after_res.is_err() {
            local_abort.store(true, Ordering::Relaxed);
        }
        let before_res = before_handle.join().unwrap_or(Err(IndexerError::Cancelled));
        (before_res, after_res)
    });
    match (before_res, after_res) {
        (Ok(before), Ok(after)) => Ok((before, after)),
        (Err(IndexerError::Cancelled), Err(err)) | (Err(err), Err(IndexerError::Cancelled)) => {
            Err(err)
        }
        (Err(err), _) | (_, Err(err)) => Err(err),
    }
}

fn enrich_missing_before_paths(
    entry: &mut CachedBeforeGraph,
    old_by_path: &HashMap<&str, &str>,
    changed_paths: &HashSet<&str>,
) {
    let missing: HashSet<&str> = changed_paths
        .iter()
        .copied()
        .filter(|&p| !entry.enriched_paths.contains(p))
        .collect();
    if missing.is_empty() {
        return;
    }
    entry.graph.enrich_quality_reusing_unmodified(
        |paths| {
            paths
                .iter()
                .filter_map(|&p| old_by_path.get(p).map(|&c| (p.to_owned(), c.to_owned())))
                .collect()
        },
        None,
        &missing,
        true,
    );
    entry
        .enriched_paths
        .extend(missing.into_iter().map(str::to_owned));
}

fn parallel_rust_threads(before_on_disk: bool) -> Option<usize> {
    if before_on_disk {
        return None;
    }
    thread::available_parallelism()
        .map(|n| (n.get() / 2).max(1))
        .ok()
}

fn load_indexed_graphs(
    job: &ImpactJob,
    old_by_path: &HashMap<&str, &str>,
    new_by_path: &HashMap<&str, &str>,
    changed_paths: &HashSet<&str>,
    cached_before: &mut Option<CachedBeforeGraph>,
    cancel: &AtomicBool,
) -> Result<(CallGraph, CallGraph), IndexerError> {
    let spec = resolve_indexer(&job.repo_root, job.override_indexer.as_deref(), job.mode)?;
    let binary = ensure_indexer_available(&spec)?;
    let cache_root = job.cache_root.clone().or_else(default_cache_root);
    let cargo_target = resolve_cargo_target_dir(job, cache_root.as_deref());
    let only_changed = job.mode == ImpactMode::Fast;

    let before_resolved = match (&job.before_ref, job.git_dir.as_deref()) {
        (TreeRef::Commit(rev), Some(git_dir)) => Some(resolve_commit_oid(git_dir, rev)?),
        _ => None,
    };
    let mode_tag = match job.mode {
        ImpactMode::Fast => "fast",
        ImpactMode::Full => "full",
    };
    let before_cache_key = before_resolved.as_deref().map(|oid| {
        format!(
            "{}:{oid}:{}:{mode_tag}",
            repo_cache_key(&job.repo_common_dir),
            spec.fingerprint()
        )
    });
    let before_ref_resolved = before_resolved
        .clone()
        .map_or_else(|| job.before_ref.clone(), TreeRef::Commit);

    if let (Some(key), Some(entry)) = (&before_cache_key, cached_before.as_mut()) {
        if &entry.key == key {
            if only_changed {
                enrich_missing_before_paths(entry, old_by_path, changed_paths);
            }
            let local_abort = AtomicBool::new(false);
            let signal = CancelSignal {
                outer: cancel,
                local: &local_abort,
            };
            let ctx = SnapshotContext {
                job,
                spec: &spec,
                binary: &binary,
                cache_root: cache_root.as_deref(),
                before_oid: before_resolved.as_deref(),
                opts: IndexerRunOpts {
                    cargo_target_dir: cargo_target.as_deref(),
                    rust_threads: None,
                },
            };
            let after_index = load_or_index_snapshot_cancellable(&ctx, &job.after_ref, &signal)?;
            let before = entry.graph.clone();
            let after = extract_enriched_graph(
                &after_index,
                job,
                &job.after_ref,
                new_by_path,
                (!only_changed).then_some(&before.nodes),
                changed_paths,
                only_changed,
            );
            return Ok((before, after));
        }
    }

    let before_on_disk = before_resolved.as_deref().is_some_and(|oid| {
        cache_root
            .as_deref()
            .is_some_and(|root| scip_cache_path(root, &job.repo_common_dir, oid, &spec).is_file())
    });
    let ctx = SnapshotContext {
        job,
        spec: &spec,
        binary: &binary,
        cache_root: cache_root.as_deref(),
        before_oid: before_resolved.as_deref(),
        opts: IndexerRunOpts {
            cargo_target_dir: cargo_target.as_deref(),
            rust_threads: parallel_rust_threads(before_on_disk),
        },
    };
    let (before_index, after_index) =
        load_before_and_after_indices(&ctx, &before_ref_resolved, cancel)?;
    let (before, after) = enrich_graph_pair(
        &before_index,
        &after_index,
        job,
        &before_ref_resolved,
        old_by_path,
        new_by_path,
        changed_paths,
    );
    if let Some(key) = before_cache_key {
        *cached_before = Some(CachedBeforeGraph {
            key,
            graph: before.clone(),
            enriched_paths: changed_paths.iter().map(|&p| p.to_owned()).collect(),
        });
    }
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
    let changed_paths: HashSet<&str> = job.changed_files.iter().map(|f| f.path.as_str()).collect();

    let (graphs_res, spans) = thread::scope(|scope| {
        let spans_h = scope.spawn(|| {
            DiffLineSpans::from_file_contents(job.changed_files.iter().map(|f| {
                (
                    f.path.as_str(),
                    f.old_content.as_str(),
                    f.new_content.as_str(),
                )
            }))
        });
        let graphs_res = if let Some((before_path, after_path)) = &job.precomputed_scip {
            load_precomputed_scip_indices(before_path, after_path).map(|(bi, ai)| {
                enrich_graph_pair(
                    &bi,
                    &ai,
                    job,
                    &job.before_ref,
                    &old_by_path,
                    &new_by_path,
                    &changed_paths,
                )
            })
        } else {
            load_indexed_graphs(
                job,
                &old_by_path,
                &new_by_path,
                &changed_paths,
                cached_before,
                cancel,
            )
        };
        let spans = spans_h.join().unwrap_or_default();
        (graphs_res, spans)
    });
    let (before_graph, after_graph) = graphs_res?;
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
            resolve_indexer(dir.path(), None, ImpactMode::Fast),
            Err(IndexerError::UnsupportedProject)
        ));

        fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        let rust = resolve_indexer(dir.path(), None, ImpactMode::Fast).expect("rust");
        assert_eq!(rust.program, "rust-analyzer");
        assert_eq!(rust.language, "Rust");
        assert!(rust.install_hint.unwrap().contains("rustup"));

        let rust_full = resolve_indexer(dir.path(), None, ImpactMode::Full).expect("rust full");
        assert_ne!(rust.fingerprint(), rust_full.fingerprint());

        let custom = resolve_indexer(
            dir.path(),
            Some(&["my-indexer".to_owned(), "--out={output}".to_owned()]),
            ImpactMode::Fast,
        )
        .expect("custom");
        assert_eq!(custom.program, "my-indexer");
        assert_eq!(custom.args, vec!["--out={output}"]);

        let ts_dir = tempfile::tempdir().expect("tempdir");
        fs::write(ts_dir.path().join("tsconfig.json"), "{}").unwrap();
        assert_eq!(
            resolve_indexer(ts_dir.path(), None, ImpactMode::Fast)
                .unwrap()
                .program,
            "scip-typescript"
        );

        let go_dir = tempfile::tempdir().expect("tempdir");
        fs::write(go_dir.path().join("go.mod"), "module example.com/a\n").unwrap();
        assert_eq!(
            resolve_indexer(go_dir.path(), None, ImpactMode::Fast)
                .unwrap()
                .program,
            "scip-go"
        );

        let py_dir = tempfile::tempdir().expect("tempdir");
        fs::write(py_dir.path().join("pyproject.toml"), "[project]\n").unwrap();
        assert_eq!(
            resolve_indexer(py_dir.path(), None, ImpactMode::Fast)
                .unwrap()
                .program,
            "scip-python"
        );

        // Missing binary yields a clear install hint without exposing SCIP jargon.
        let missing = IndexerSpec {
            language: "Rust",
            builtin: Some(BuiltinLanguage::Rust),
            mode: ImpactMode::Fast,
            program: "lumiere-nonexistent-indexer-bin-xyz".to_owned(),
            args: Vec::new(),
            install_hint: Some("rustup component add rust-analyzer"),
        };
        let msg = ensure_indexer_available(&missing)
            .expect_err("missing")
            .to_string();
        assert!(msg.contains("rustup component add rust-analyzer"));
        assert!(!msg.contains("SCIP"));

        // Built-in Rust fast spec must have a distinct cache fingerprint from a manual override
        // with identical raw args because built-in fast Rust passes `--config-path`.
        let manual_rust = resolve_indexer(
            dir.path(),
            Some(&[
                "rust-analyzer".to_owned(),
                "scip".to_owned(),
                ".".to_owned(),
                "--output".to_owned(),
                "{output}".to_owned(),
            ]),
            ImpactMode::Fast,
        )
        .expect("manual rust");
        assert_ne!(rust.fingerprint(), manual_rust.fingerprint());
    }

    #[test]
    fn commit_cache_path_changes_with_commit_and_indexer_and_hits_disk_cache() {
        let (repo_dir, backend) = init_git_repo("src/lib.rs", "pub fn f() -> i32 { 1 }\n");
        let head = backend.resolve_ref("HEAD").expect("head");

        let cache_dir = tempfile::tempdir().expect("cache");
        let spec_a = IndexerSpec {
            language: "Rust",
            builtin: None,
            mode: ImpactMode::Fast,
            program: "indexer-a".to_owned(),
            args: vec!["--output".to_owned(), "{output}".to_owned()],
            install_hint: None,
        };
        let spec_b = IndexerSpec {
            language: "Rust",
            builtin: None,
            mode: ImpactMode::Fast,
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
            mode: ImpactMode::Fast,
            cargo_target: CargoTargetMode::Repo,
            skip_working_tree_cache: false,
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
            mode: ImpactMode::Fast,
            cargo_target: CargoTargetMode::Repo,
            skip_working_tree_cache: false,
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
        let body = format!(
            "#!/bin/sh\necho \"$PWD\" >> \"{}\"\ncp \"{}\" \"$1\"\n",
            count_file.display(),
            fixture_scip.display()
        );
        fs::write(&script, body).unwrap();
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
            mode: ImpactMode::Fast,
            cargo_target: CargoTargetMode::Cache,
            skip_working_tree_cache: false,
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

        // Unchanged reopen hits both commit cache and working-tree content cache (0 new runs).
        let _ = run_impact_job(&job, &mut before_cache).expect("unchanged reopen");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 2);

        // Fresh process with empty in-memory cache also hits both disk caches (0 new runs).
        let mut fresh_cache = None;
        let _ = run_impact_job(&job, &mut fresh_cache).expect("disk cache hit");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 2);

        // `--watch` edit changes working-tree content: reuses `before_cache` and runs only `after`.
        let edited_src = "pub fn total(x: i32) -> i32 { x + 2 }\n";
        fs::write(repo_dir.path().join("src/lib.rs"), edited_src).unwrap();
        let mut edited_job = job.clone();
        edited_job.changed_files[0].new_content = edited_src.to_owned();
        let _ = run_impact_job(&edited_job, &mut before_cache).expect("watch refresh");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 3);

        // Mutable ref `HEAD`: matching OID hits both caches (0 new runs).
        let mut head_job = edited_job.clone();
        head_job.before_ref = TreeRef::Commit("HEAD".to_owned());
        let _ = run_impact_job(&head_job, &mut before_cache).expect("HEAD matches cached OID");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 3);

        // Advancing HEAD invalidates commit and working-tree caches (+2 invocations -> 5).
        fs::write(repo_dir.path().join("src/lib.rs"), after_src).unwrap();
        git(repo_dir.path(), &["add", "."]);
        git(repo_dir.path(), &["commit", "-m", "advance HEAD"]);
        let _ = run_impact_job(&head_job, &mut before_cache).expect("HEAD advanced");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 5);
    }

    #[cfg(unix)]
    #[test]
    fn parallel_after_failure_is_not_masked_by_sibling_cancellation() {
        use std::os::unix::fs::PermissionsExt;

        let before_src = "pub fn total(x: i32) -> i32 { x }\n";
        let after_src = "pub fn total(x: i32) -> i32 { x + 1 }\n";
        let (repo_dir, backend) = init_git_repo("src/lib.rs", before_src);
        fs::write(repo_dir.path().join("src/lib.rs"), after_src).unwrap();
        let head = backend.resolve_ref("HEAD").unwrap();

        let scratch = tempfile::tempdir().expect("scratch");
        let fail_script = scratch.path().join("fail-indexer.sh");
        let repo_canon = fs::canonicalize(repo_dir.path()).unwrap();
        fs::write(
            &fail_script,
            format!(
                "#!/bin/sh\nif [ \"$(pwd -P)\" = \"{}\" ]; then echo 'boom' >&2; exit 1; else sleep 10; fi\n",
                repo_canon.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fail_script, fs::Permissions::from_mode(0o755)).unwrap();

        let fail_job = ImpactJob {
            repo_root: repo_dir.path().to_path_buf(),
            repo_common_dir: repo_dir.path().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref: TreeRef::Commit(head),
            after_ref: TreeRef::WorkingTree,
            changed_files: vec![ChangedFileSnapshot {
                path: "src/lib.rs".to_owned(),
                old_content: before_src.to_owned(),
                new_content: after_src.to_owned(),
            }],
            mode: ImpactMode::Fast,
            cargo_target: CargoTargetMode::Cache,
            skip_working_tree_cache: false,
            override_indexer: Some(vec![
                fail_script.to_string_lossy().into_owned(),
                "{output}".to_owned(),
            ]),
            precomputed_scip: None,
            cache_root: Some(scratch.path().join("cache")),
        };
        let err = run_impact_job(&fail_job, &mut None).expect_err("must fail");
        assert!(matches!(err, IndexerError::IndexerFailed { ref stderr, .. } if stderr == "boom"));
    }

    #[cfg(unix)]
    #[test]
    fn temp_worktree_links_shared_deps_and_prunes_working_tree_cache() {
        let (repo_dir, backend) =
            init_git_repo("src/index.ts", "export function f() { return 1; }\n");
        let head = backend.resolve_ref("HEAD").unwrap();
        fs::create_dir_all(repo_dir.path().join("node_modules/pkg")).unwrap();
        fs::write(repo_dir.path().join("node_modules/pkg/ok.txt"), "keep").unwrap();
        fs::create_dir_all(repo_dir.path().join(".venv/bin")).unwrap();
        fs::write(repo_dir.path().join(".venv/bin/py"), "keep").unwrap();

        {
            let wt = TempWorktree::checkout(&backend.git_dir().unwrap(), &head, repo_dir.path())
                .expect("checkout");
            assert!(wt.path().join("node_modules/pkg/ok.txt").is_file());
            assert!(wt.path().join(".venv/bin/py").is_file());
        }
        // Dropping TempWorktree must remove symlinks without touching real dependency dirs.
        assert!(repo_dir.path().join("node_modules/pkg/ok.txt").is_file());
        assert!(repo_dir.path().join(".venv/bin/py").is_file());

        let scratch = tempfile::tempdir().expect("scratch");
        let prune_dir = scratch.path().join("prune");
        fs::create_dir_all(&prune_dir).unwrap();
        for i in 0..7 {
            fs::write(prune_dir.join(format!("wt-{i:04}-abc.scip")), b"x").unwrap();
        }
        fs::write(prune_dir.join("deadbeef-abc.scip"), b"keep-commit").unwrap();
        prune_working_tree_cache(&prune_dir, MAX_WORKING_TREE_CACHE_FILES);
        let remaining_wt = fs::read_dir(&prune_dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("wt-"))
            .count();
        assert_eq!(remaining_wt, MAX_WORKING_TREE_CACHE_FILES);
        assert!(prune_dir.join("deadbeef-abc.scip").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn rust_indexer_respects_impact_mode_and_cargo_target_mode() {
        use std::os::unix::fs::PermissionsExt;

        let (repo_dir, _backend) = init_git_repo("src/lib.rs", "pub fn f() -> i32 { 1 }\n");
        let scratch = tempfile::tempdir().expect("scratch");
        let args_log = scratch.path().join("args.log");
        let env_log = scratch.path().join("env.log");
        let cfg_log = scratch.path().join("cfg.log");
        let fixture_scip = scratch.path().join("fixture.scip");
        fs::write(&fixture_scip, encode_index(&[])).unwrap();

        let fake_ra = scratch.path().join("fake-ra.sh");
        fs::write(
            &fake_ra,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" > \"{}\"\n\
                 printf '%s' \"$CARGO_TARGET_DIR\" > \"{}\"\n\
                 out=\"\"\n\
                 cfg=\"\"\n\
                 while [ $# -gt 0 ]; do\n\
                   case \"$1\" in\n\
                     --output) out=\"$2\"; shift 2 ;;\n\
                     --config-path) cfg=\"$2\"; shift 2 ;;\n\
                     *) shift ;;\n\
                   esac\n\
                 done\n\
                 [ -n \"$cfg\" ] && cp \"$cfg\" \"{}\"\n\
                 cp \"{}\" \"$out\"\n",
                args_log.display(),
                env_log.display(),
                cfg_log.display(),
                fixture_scip.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_ra, fs::Permissions::from_mode(0o755)).unwrap();

        let cache_root = scratch.path().join("projections/scip");
        let target_dir = rust_cargo_target_dir(&cache_root, repo_dir.path());
        assert!(target_dir.starts_with(scratch.path().join("projections/cargo-target")));

        let rust_spec = IndexerSpec {
            language: "Rust",
            builtin: Some(BuiltinLanguage::Rust),
            mode: ImpactMode::Fast,
            program: "rust-analyzer".to_owned(),
            args: vec![
                "scip".to_owned(),
                ".".to_owned(),
                "--output".to_owned(),
                "{output}".to_owned(),
            ],
            install_hint: Some("rustup component add rust-analyzer"),
        };
        let never = AtomicBool::new(false);
        let cancel = CancelSignal {
            outer: &never,
            local: &never,
        };
        let opts = IndexerRunOpts {
            cargo_target_dir: Some(&target_dir),
            rust_threads: Some(2),
        };
        let _ = run_indexer_to_bytes(&rust_spec, &fake_ra, repo_dir.path(), &opts, &cancel)
            .expect("run fake ra");

        assert_eq!(
            fs::read_to_string(&env_log).unwrap(),
            target_dir.to_string_lossy()
        );
        assert_eq!(
            fs::read_to_string(&cfg_log).unwrap(),
            RUST_ANALYZER_FAST_CONFIG
        );
        let logged_args = fs::read_to_string(&args_log).unwrap();
        assert!(logged_args.contains("--config-path"));
        assert!(logged_args.contains("--num-threads\n2"));

        // `ImpactMode::Full` omits `--config-path` so rust-analyzer loads full deps + sysroot.
        let mut full_spec = rust_spec;
        full_spec.mode = ImpactMode::Full;
        let _ = run_indexer_to_bytes(&full_spec, &fake_ra, repo_dir.path(), &opts, &cancel)
            .expect("run fake ra full");
        assert!(!fs::read_to_string(&args_log)
            .unwrap()
            .contains("--config-path"));
    }

    #[test]
    fn cargo_target_mode_switches_between_repo_target_and_cache_dir() {
        let (repo_dir, backend) = init_git_repo("src/lib.rs", "pub fn f() -> i32 { 1 }\n");
        let scratch = tempfile::tempdir().expect("scratch");
        let cache_root = scratch.path().join("projections/scip");
        let target_dir = rust_cargo_target_dir(&cache_root, repo_dir.path());
        assert!(target_dir.starts_with(scratch.path().join("projections/cargo-target")));

        let mut job = ImpactJob {
            repo_root: repo_dir.path().to_path_buf(),
            repo_common_dir: repo_dir.path().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref: TreeRef::Empty,
            after_ref: TreeRef::WorkingTree,
            changed_files: Vec::new(),
            mode: ImpactMode::Fast,
            cargo_target: CargoTargetMode::Repo,
            skip_working_tree_cache: false,
            override_indexer: None,
            precomputed_scip: None,
            cache_root: Some(cache_root.clone()),
        };
        if std::env::var_os("CARGO_TARGET_DIR").is_none() {
            assert_eq!(
                resolve_cargo_target_dir(&job, Some(&cache_root)),
                Some(repo_dir.path().join("target"))
            );
        }
        job.cargo_target = CargoTargetMode::Cache;
        assert_eq!(
            resolve_cargo_target_dir(&job, Some(&cache_root)),
            Some(target_dir)
        );
    }

    #[cfg(unix)]
    #[test]
    fn fast_mode_cached_before_incrementally_enriches_newly_edited_file() {
        use std::os::unix::fs::PermissionsExt;

        let a_old = "pub fn a() -> i32 { 1 }\n";
        let a_new = "pub fn a() -> i32 { 2 }\n";
        let b_old = "pub fn b(x: i32) -> i32 {\n    if x > 0 { x } else { 0 }\n}\n";
        let b_new =
            "pub fn b(x: i32) -> i32 {\n    if x > 10 { x } else if x > 0 { 1 } else { 0 }\n}\n";
        let (repo_dir, backend) = init_git_repo("src/a.rs", a_old);
        fs::write(repo_dir.path().join("src/b.rs"), b_old).unwrap();
        git(repo_dir.path(), &["add", "."]);
        git(repo_dir.path(), &["commit", "-m", "add b"]);
        let head = backend.resolve_ref("HEAD").unwrap();

        let scratch = tempfile::tempdir().expect("scratch");
        let sym_a = "rust-analyzer cargo app 0.1.0 a/a().";
        let sym_b = "rust-analyzer cargo app 0.1.0 b/b().";
        let fixture_scip = scratch.path().join("fixture.scip");
        let bytes = encode_index(&[
            encode_document(
                "src/a.rs",
                &[encode_occurrence(&[0, 7, 8], &[0, 0, 0, 23], sym_a, 1)],
                &[encode_symbol_info(sym_a, 17, "a", "pub fn a() -> i32")],
            ),
            encode_document(
                "src/b.rs",
                &[encode_occurrence(&[0, 7, 8], &[0, 0, 2, 1], sym_b, 1)],
                &[encode_symbol_info(
                    sym_b,
                    17,
                    "b",
                    "pub fn b(x: i32) -> i32",
                )],
            ),
        ]);
        fs::write(&fixture_scip, bytes).unwrap();

        let count_file = scratch.path().join("count.log");
        let script = scratch.path().join("fake.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho x >> \"{}\"\ncp \"{}\" \"$1\"\n",
                count_file.display(),
                fixture_scip.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut job = ImpactJob {
            repo_root: repo_dir.path().to_path_buf(),
            repo_common_dir: repo_dir.path().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref: TreeRef::Commit(head),
            after_ref: TreeRef::WorkingTree,
            changed_files: vec![ChangedFileSnapshot {
                path: "src/a.rs".to_owned(),
                old_content: a_old.to_owned(),
                new_content: a_new.to_owned(),
            }],
            mode: ImpactMode::Fast,
            cargo_target: CargoTargetMode::Cache,
            skip_working_tree_cache: false,
            override_indexer: Some(vec![
                script.to_string_lossy().into_owned(),
                "{output}".to_owned(),
            ]),
            precomputed_scip: None,
            cache_root: Some(scratch.path().join("cache")),
        };

        // Run 1: only src/a.rs changed -> before caches enriched_paths = {"src/a.rs"}.
        let mut before_cache = None;
        let _ = run_impact_job(&job, &mut before_cache).expect("run 1");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 2);

        // Run 2 (`--watch`): user now edits src/b.rs too -> before hits cache (only after runs),
        // and src/b.rs's baseline complexity is incrementally enriched so `cc+1` fires accurately.
        job.changed_files.push(ChangedFileSnapshot {
            path: "src/b.rs".to_owned(),
            old_content: b_old.to_owned(),
            new_content: b_new.to_owned(),
        });
        let model = run_impact_job(&job, &mut before_cache).expect("run 2");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 3);
        let (id_b, _) = crate::projection::scip::normalize_symbol(sym_b);
        let b_change = model.symbols[&id_b].change.as_ref().expect("b changed");
        assert!(
            b_change.flags.iter().any(|f| f == "cc+1"),
            "expected cc+1 from incrementally enriched before baseline, got {:?}",
            b_change.flags
        );

        // With a file filter active (`skip_working_tree_cache = true`), repeated runs re-index
        // the working tree instead of serving a stale cache entry.
        job.skip_working_tree_cache = true;
        let _ = run_impact_job(&job, &mut before_cache).expect("filtered run 1");
        let _ = run_impact_job(&job, &mut before_cache).expect("filtered run 2");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 5);
    }

    #[test]
    fn full_mode_reads_unmodified_files_from_commit_snapshot_not_live_checkout() {
        let helper_v1 = "pub fn helper(x: i32) -> i32 {\n    if x > 0 { x } else { 0 }\n}\n";
        let helper_live = "pub fn helper(x: i32) -> i32 {\n    if x > 10 { 1 } else if x > 5 { 2 } else if x > 0 { 3 } else { 0 }\n}\n";
        let changed_v1 = "pub fn entry() -> i32 { 1 }\n";
        let changed_v2 = "pub fn entry() -> i32 { 2 }\n";

        let (repo_dir, backend) = init_git_repo("src/helper.rs", helper_v1);
        fs::write(repo_dir.path().join("src/entry.rs"), changed_v1).unwrap();
        git(repo_dir.path(), &["add", "."]);
        git(repo_dir.path(), &["commit", "-m", "c1"]);
        let c1 = backend.resolve_ref("HEAD").unwrap();

        fs::write(repo_dir.path().join("src/entry.rs"), changed_v2).unwrap();
        git(repo_dir.path(), &["add", "."]);
        git(repo_dir.path(), &["commit", "-m", "c2"]);
        let c2 = backend.resolve_ref("HEAD").unwrap();

        // Advance checkout to a third state where unmodified `src/helper.rs` has higher complexity.
        fs::write(repo_dir.path().join("src/helper.rs"), helper_live).unwrap();

        let scratch = tempfile::tempdir().expect("scratch");
        let sym_entry = "rust-analyzer cargo app 0.1.0 entry/entry().";
        let sym_helper = "rust-analyzer cargo app 0.1.0 helper/helper().";
        let scip_bytes = encode_index(&[
            encode_document(
                "src/entry.rs",
                &[encode_occurrence(&[0, 7, 12], &[0, 0, 0, 27], sym_entry, 1)],
                &[encode_symbol_info(
                    sym_entry,
                    17,
                    "entry",
                    "pub fn entry() -> i32",
                )],
            ),
            encode_document(
                "src/helper.rs",
                &[encode_occurrence(&[0, 7, 13], &[0, 0, 2, 1], sym_helper, 1)],
                &[encode_symbol_info(
                    sym_helper,
                    17,
                    "helper",
                    "pub fn helper(x: i32) -> i32",
                )],
            ),
        ]);
        let before_scip = scratch.path().join("c1.scip");
        let after_scip = scratch.path().join("c2.scip");
        fs::write(&before_scip, &scip_bytes).unwrap();
        fs::write(&after_scip, &scip_bytes).unwrap();

        let job = ImpactJob {
            repo_root: repo_dir.path().to_path_buf(),
            repo_common_dir: repo_dir.path().to_path_buf(),
            git_dir: backend.git_dir(),
            before_ref: TreeRef::Commit(c1),
            after_ref: TreeRef::Commit(c2),
            changed_files: vec![ChangedFileSnapshot {
                path: "src/entry.rs".to_owned(),
                old_content: changed_v1.to_owned(),
                new_content: changed_v2.to_owned(),
            }],
            mode: ImpactMode::Full,
            cargo_target: CargoTargetMode::Repo,
            skip_working_tree_cache: false,
            override_indexer: None,
            precomputed_scip: Some((before_scip, after_scip)),
            cache_root: None,
        };
        let model = run_impact_job(&job, &mut None).expect("full mode commit range");
        let (id_helper, _) = crate::projection::scip::normalize_symbol(sym_helper);
        // Must reflect `helper_v1` (cc == 2 from commits c1/c2), NOT `helper_live` (cc == 4).
        assert_eq!(model.symbols[&id_helper].quality.complexity, 2);
    }
}
