//! Shared subprocess, NDJSON framing, JSON-RPC 2.0, turn-queue, and session
//! lifecycle primitives used by headless coding-agent hosts (Pi, Claude, Codex, `OpenCode`, AGY).

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::hash::Hash;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::fork_ledger::{
    AttachPlan, ForkLedger, ForkLock, ForkRecord, LedgerSnapshot, SessionSnapshot,
};
#[cfg(test)]
use super::AgentHost;
use super::{
    rank_targets, AgentError, AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus,
    KnownAgent, PromptMode, ReviewScope,
};

pub(super) const NEW_SESSION_ID: &str = "new";
pub(super) const SUMMARY_MAX_CHARS: usize = 80;
pub(super) const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);
pub(super) const EXIT_READER_WAIT: Duration = Duration::from_millis(150);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(20);
const STDERR_RING_LIMIT: usize = 4096;
const EXIT_STDERR_WAIT: Duration = Duration::from_millis(100);

pub(super) fn find_binary_on_path(binary: &str) -> Option<PathBuf> {
    find_binary_in_paths(binary, std::env::var_os("PATH").as_deref())
}

pub(crate) fn find_binary_in_paths(binary: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = candidate.with_extension(ext);
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Reads a single LF-terminated record without splitting on Unicode U+2028/U+2029.
/// Strips the trailing `\n` and an optional preceding `\r`.
pub(super) fn read_lf_line<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> io::Result<Option<String>> {
    buf.clear();
    let read = reader.read_until(b'\n', buf)?;
    if read == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(buf).into_owned()))
}

struct StderrState {
    bytes: Vec<u8>,
    eof: bool,
}

#[derive(Clone)]
pub(super) struct StderrBuffer {
    inner: Arc<(Mutex<StderrState>, Condvar)>,
}

impl StderrBuffer {
    /// Waits briefly for the stderr collector to hit EOF (so immediate startup or crash
    /// diagnostics aren't lost in a stdout-vs-stderr pipe close race) and returns the tail.
    pub fn tail_after_eof(&self, timeout: Duration) -> String {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.eof {
            let (next, _) = cvar
                .wait_timeout_while(guard, timeout, |state| !state.eof)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next;
        }
        String::from_utf8_lossy(&guard.bytes).trim().to_string()
    }
}

/// Continuously drains a child's `stderr` pipe into a bounded tail buffer so the
/// child process never blocks on stderr writes.
pub(super) struct StderrCollector {
    buffer: StderrBuffer,
    handle: Option<thread::JoinHandle<()>>,
}

impl StderrCollector {
    pub fn spawn(mut stderr: ChildStderr) -> Self {
        let inner = Arc::new((
            Mutex::new(StderrState {
                bytes: Vec::new(),
                eof: false,
            }),
            Condvar::new(),
        ));
        let shared = Arc::clone(&inner);
        let handle = thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                append_stderr_tail(&shared.0, &chunk[..n]);
            }
            shared.0.lock().unwrap_or_else(PoisonError::into_inner).eof = true;
            shared.1.notify_all();
        });
        Self {
            buffer: StderrBuffer { inner },
            handle: Some(handle),
        }
    }

    pub fn buffer(&self) -> StderrBuffer {
        self.buffer.clone()
    }

    pub fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn append_stderr_tail(shared: &Mutex<StderrState>, chunk: &[u8]) {
    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
    guard.bytes.extend_from_slice(chunk);
    if guard.bytes.len() > STDERR_RING_LIMIT {
        let excess = guard.bytes.len() - STDERR_RING_LIMIT;
        guard.bytes.drain(..excess);
    }
}

/// Waits up to `grace` for a child process whose `stdin` was already closed to exit
/// cleanly, then forcefully kills and reaps any straggler.
pub(super) fn shutdown_child(child: &mut Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => thread::sleep(SHUTDOWN_POLL_INTERVAL),
        }
    }
}

pub(super) fn collapse_whitespace(text: &str, max_chars: usize) -> String {
    let mut collapsed = String::new();
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    let trimmed = collapsed.trim_end();
    if max_chars == 0 || trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Scans up to `head_limit` bytes from the beginning of a JSONL file and, when the
/// file is larger than `head_limit`, also scans complete lines within the final
/// `tail_limit` bytes (catching metadata entries appended near EOF).
pub(super) fn scan_jsonl_head_and_tail(
    path: &Path,
    head_limit: usize,
    tail_limit: usize,
    mut on_line: impl FnMut(&str),
) -> io::Result<()> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut reader = BufReader::new(&mut file);
    let mut buf = Vec::new();
    let mut scanned = 0usize;

    while scanned < head_limit {
        buf.clear();
        let read = reader.read_until(b'\n', &mut buf)?;
        if read == 0 {
            break;
        }
        scanned += read;
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        if !buf.is_empty() {
            on_line(&String::from_utf8_lossy(&buf));
        }
    }

    if tail_limit > 0 && file_len > scanned as u64 {
        let seek_pos = file_len
            .saturating_sub(tail_limit as u64)
            .max(scanned as u64);
        drop(reader);
        file.seek(SeekFrom::Start(seek_pos))?;
        let mut tail_reader = BufReader::new(&mut file);
        // If we jumped mid-line (seek_pos > scanned), discard the partial leading line.
        if seek_pos > scanned as u64 {
            buf.clear();
            let _ = tail_reader.read_until(b'\n', &mut buf)?;
        }
        while let Some(line) = read_lf_line(&mut tail_reader, &mut buf)? {
            if !line.is_empty() {
                on_line(&line);
            }
        }
    }

    Ok(())
}

pub(super) fn exit_error_message(harness: &str, stderr: &StderrBuffer) -> String {
    let tail = stderr.tail_after_eof(EXIT_STDERR_WAIT);
    if tail.is_empty() {
        format!("{harness} process exited unexpectedly")
    } else {
        format!("{harness} exited: {tail}")
    }
}

pub(super) fn write_json_line(
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    line: &str,
    harness: &str,
    stderr: &StderrBuffer,
) -> Result<(), String> {
    let mut guard = stdin.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(pipe) = guard.as_mut() else {
        return Err(format!("{harness} stdin is closed"));
    };
    pipe.write_all(line.as_bytes())
        .and_then(|()| pipe.write_all(b"\n"))
        .and_then(|()| pipe.flush())
        .map_err(|err| {
            if err.kind() == io::ErrorKind::BrokenPipe {
                exit_error_message(harness, stderr)
            } else {
                format!("cannot write to {harness}: {err}")
            }
        })
}

/// Parses an RFC 3339 timestamp (e.g. `2026-12-13T23:31:53.123Z` or `+02:00`) into
/// Unix epoch milliseconds without external date-crate dependencies.
pub(super) fn parse_rfc3339_millis(raw: &str) -> Option<u64> {
    let bytes = raw.trim().as_bytes();
    if bytes.len() < 20 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = std::str::from_utf8(&bytes[0..4]).ok()?.parse().ok()?;
    let month: u32 = std::str::from_utf8(&bytes[5..7]).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(&bytes[8..10]).ok()?.parse().ok()?;
    let hour: i64 = std::str::from_utf8(&bytes[11..13]).ok()?.parse().ok()?;
    let minute: i64 = std::str::from_utf8(&bytes[14..16]).ok()?.parse().ok()?;
    let second: i64 = std::str::from_utf8(&bytes[17..19]).ok()?.parse().ok()?;
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let mut idx = 19;
    let mut millis: i64 = 0;
    if bytes.get(idx) == Some(&b'.') {
        idx += 1;
        let frac_start = idx;
        let mut scale = 100i64;
        while let Some(&b) = bytes.get(idx) {
            if !b.is_ascii_digit() {
                break;
            }
            if scale > 0 {
                millis += i64::from(b - b'0') * scale;
                scale /= 10;
            }
            idx += 1;
        }
        if idx == frac_start {
            return None;
        }
    }

    let tz_offset_secs = parse_rfc3339_offset(&bytes[idx..])?;
    let days = days_from_civil(year, i64::from(month), i64::from(day));
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second.min(59))?
        .checked_sub(tz_offset_secs)?;
    let total_millis = total_secs.checked_mul(1_000)?.checked_add(millis)?;
    u64::try_from(total_millis).ok()
}

fn parse_rfc3339_offset(tail: &[u8]) -> Option<i64> {
    match tail {
        [b'Z' | b'z'] => Some(0),
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let hours: i64 = std::str::from_utf8(&[*h1, *h2]).ok()?.parse().ok()?;
            let mins: i64 = std::str::from_utf8(&[*m1, *m2]).ok()?.parse().ok()?;
            if !(0..=23).contains(&hours) || !(0..=59).contains(&mins) {
                return None;
            }
            let total = hours * 3_600 + mins * 60;
            Some(if *sign == b'-' { -total } else { total })
        }
        _ => None,
    }
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub(super) fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

/// Validates that a shell command string is strictly a single safe `lumiere` CLI
/// invocation (`thread list|show|new|reply|resolve|reopen` or `review list`) with no shell
/// chaining, redirection, or command substitution.
pub(super) fn is_allowed_lumiere_command(raw_command: &str, lumiere_exe: Option<&Path>) -> bool {
    if !has_no_shell_metacharacters(raw_command) {
        return false;
    }
    let Some(argv) = shlex::split(raw_command) else {
        return false;
    };
    is_allowed_lumiere_argv(&argv, lumiere_exe)
}

pub(super) fn is_allowed_lumiere_argv(argv: &[String], lumiere_exe: Option<&Path>) -> bool {
    if argv.len() < 3 {
        return false;
    }
    if !is_lumiere_executable(&argv[0], lumiere_exe) {
        return false;
    }
    match argv[1].as_str() {
        "thread" => matches!(
            argv[2].as_str(),
            "list" | "show" | "new" | "reply" | "resolve" | "reopen"
        ),
        "review" => argv[2] == "list",
        _ => false,
    }
}

pub(super) fn has_no_shell_metacharacters(command: &str) -> bool {
    let mut chars = command.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => {
                    if chars.next().is_none() {
                        return false;
                    }
                }
                '$' | '`' => return false,
                _ => {}
            }
            continue;
        }
        match ch {
            '\'' => in_single = true,
            '"' => in_double = true,
            '\\' => match chars.next() {
                Some('\n' | '\r') | None => return false,
                Some(_) => {}
            },
            ';' | '|' | '&' | '>' | '<' | '(' | ')' | '`' | '$' | '#' | '\n' | '\r' => {
                return false;
            }
            _ => {}
        }
    }
    !in_single && !in_double
}

fn is_lumiere_executable(arg0: &str, lumiere_exe: Option<&Path>) -> bool {
    if arg0 == "lumiere" {
        return true;
    }
    let Some(expected) = lumiere_exe else {
        return false;
    };
    let candidate = Path::new(arg0);
    if candidate == expected {
        return true;
    }
    matches!(
        (candidate.canonicalize(), expected.canonicalize()),
        (Ok(left), Ok(right)) if left == right
    )
}

/// Validates a shell command string that is either a bare safe `lumiere` CLI
/// invocation or wrapped in a single trusted POSIX shell (`sh|bash|zsh|dash -c|-lc ...`).
pub(super) fn is_allowed_shell_wrapped_lumiere_command(
    raw_command: &str,
    lumiere_exe: Option<&Path>,
) -> bool {
    if !has_no_shell_metacharacters(raw_command) {
        return false;
    }
    let Some(argv) = shlex::split(raw_command) else {
        return false;
    };
    is_allowed_shell_wrapped_lumiere_argv(&argv, lumiere_exe)
}

pub(super) fn is_allowed_shell_wrapped_lumiere_argv(
    argv: &[String],
    lumiere_exe: Option<&Path>,
) -> bool {
    if is_allowed_lumiere_argv(argv, lumiere_exe) {
        return true;
    }
    if argv.len() == 3
        && is_posix_shell_binary(&argv[0])
        && matches!(argv[1].as_str(), "-c" | "-lc")
    {
        return is_allowed_lumiere_command(&argv[2], lumiere_exe);
    }
    false
}

fn is_posix_shell_binary(arg0: &str) -> bool {
    if !arg0.contains('/') {
        return matches!(arg0, "sh" | "bash" | "zsh" | "dash");
    }
    let path = Path::new(arg0);
    if !path.is_absolute() {
        return false;
    }
    let Some(base) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !matches!(base, "sh" | "bash" | "zsh" | "dash") {
        return false;
    }
    if path.parent().is_some_and(|dir| {
        matches!(
            dir.to_str(),
            Some(
                "/bin"
                    | "/usr/bin"
                    | "/usr/local/bin"
                    | "/opt/homebrew/bin"
                    | "/run/current-system/sw/bin"
            )
        )
    }) {
        return true;
    }
    let Some(resolved) = find_binary_on_path(base) else {
        return false;
    };
    matches!(
        (path.canonicalize(), resolved.canonicalize()),
        (Ok(left), Ok(right)) if left == right
    )
}

pub(super) fn configure_headless_command(cmd: &mut Command, work_dir: Option<&Path>) {
    if std::env::var_os("LUMIERE_BIN").is_none() {
        if let Ok(exe) = std::env::current_exe() {
            cmd.env("LUMIERE_BIN", exe);
        }
    }
    if let Some(dir) = work_dir.filter(|dir| dir.is_dir()) {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
}

/// Manages a spawned headless child process with piped `stdin`, bounded `stderr`
/// collection, and deterministic ordered shutdown.
pub(super) struct PipedChild {
    child: Child,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stderr: StderrCollector,
}

impl PipedChild {
    pub fn spawn(cmd: &mut Command, harness: &str) -> Result<(Self, ChildStdout), String> {
        let mut child = cmd
            .spawn()
            .map_err(|err| format!("cannot start {harness}: {err}"))?;
        let Some(stdin) = child.stdin.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err(format!("{harness} started without stdin pipe"));
        };
        let Some(stdout) = child.stdout.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err(format!("{harness} started without stdout pipe"));
        };
        let Some(stderr_pipe) = child.stderr.take() else {
            shutdown_child(&mut child, SHUTDOWN_GRACE);
            return Err(format!("{harness} started without stderr pipe"));
        };

        let stderr = StderrCollector::spawn(stderr_pipe);
        Ok((
            Self {
                child,
                stdin: Arc::new(Mutex::new(Some(stdin))),
                stderr,
            },
            stdout,
        ))
    }

    pub fn stdin(&self) -> Arc<Mutex<Option<ChildStdin>>> {
        Arc::clone(&self.stdin)
    }

    pub fn stderr_buffer(&self) -> StderrBuffer {
        self.stderr.buffer()
    }

    pub fn shutdown(mut self, reader_handle: Option<thread::JoinHandle<()>>) {
        self.stdin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        shutdown_child(&mut self.child, SHUTDOWN_GRACE);
        if let Some(handle) = reader_handle {
            let _ = handle.join();
        }
        self.stderr.join();
    }
}

pub(super) fn spawn_ndjson_reader(
    stdout: ChildStdout,
    mut on_record: impl FnMut(&Value) + Send + 'static,
    on_eof: impl FnOnce() + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        while let Ok(Some(line)) = read_lf_line(&mut reader, &mut buf) {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(record) = serde_json::from_str::<Value>(&line) {
                on_record(&record);
            }
        }
        on_eof();
    })
}

/// Tracks in-flight request/response channels keyed by request ID, supporting
/// fail-fast on disconnect and lock-free waiter notification.
pub(super) struct PendingRequests<K: Eq + Hash> {
    map: HashMap<K, Sender<Result<Value, String>>>,
    closed: bool,
    close_error: Option<String>,
}

impl<K: Eq + Hash> PendingRequests<K> {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            closed: false,
            close_error: None,
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn close_error(&self) -> Option<&str> {
        self.close_error.as_deref()
    }

    pub fn register(&mut self, key: K) -> Option<Receiver<Result<Value, String>>> {
        if self.closed {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        self.map.insert(key, tx);
        Some(rx)
    }

    pub fn take(&mut self, key: &K) -> Option<Sender<Result<Value, String>>> {
        self.map.remove(key)
    }

    pub fn remove(&mut self, key: &K) {
        self.map.remove(key);
    }

    pub fn mark_closed(&mut self) {
        self.closed = true;
    }

    pub fn close_and_drain(&mut self) -> Vec<Sender<Result<Value, String>>> {
        self.closed = true;
        self.map.drain().map(|(_, tx)| tx).collect()
    }

    pub fn close_and_drain_with_error(
        &mut self,
        error: &str,
    ) -> Vec<Sender<Result<Value, String>>> {
        if self.close_error.is_none() && !error.is_empty() {
            self.close_error = Some(error.to_string());
        }
        self.close_and_drain()
    }
}

pub(super) fn fail_pending_waiters(waiters: Vec<Sender<Result<Value, String>>>, error: &str) {
    for tx in waiters {
        let _ = tx.send(Err(error.to_string()));
    }
}

/// Recovers any final response written to stdout right before a `BrokenPipe` write
/// failure, falling back to `disconnect_err` if the stream closed or `write_err`.
pub(super) fn resolve_write_error<K: Eq + Hash>(
    pending: &Mutex<PendingRequests<K>>,
    key: &K,
    rx: &Receiver<Result<Value, String>>,
    write_err: String,
    disconnect_err: impl FnOnce() -> String,
) -> Result<Value, String> {
    let drained = rx.recv_timeout(EXIT_READER_WAIT);
    let was_closed = {
        let mut guard = pending.lock().unwrap_or_else(PoisonError::into_inner);
        guard.remove(key);
        let closed = guard.is_closed();
        guard.mark_closed();
        closed
    };
    match drained {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(disconnect_err()),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if was_closed {
                Err(disconnect_err())
            } else {
                Err(write_err)
            }
        }
    }
}

pub(super) fn await_pending_response<K: Eq + Hash>(
    pending: &Mutex<PendingRequests<K>>,
    key: &K,
    rx: &Receiver<Result<Value, String>>,
    timeout: Duration,
    timeout_msg: &str,
    disconnect_err: impl FnOnce() -> String,
) -> Result<Value, String> {
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(key);
            Err(timeout_msg.to_string())
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(disconnect_err()),
    }
}

pub(super) trait JsonLineSink: Send + Sync {
    fn write_line(&self, line: &str) -> Result<(), String>;
    fn disconnect_error(&self) -> String;
    fn close(&self);
}

pub(super) struct StdioSink {
    harness: &'static str,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stderr: StderrBuffer,
}

impl StdioSink {
    pub fn new(
        harness: &'static str,
        stdin: Arc<Mutex<Option<ChildStdin>>>,
        stderr: StderrBuffer,
    ) -> Self {
        Self {
            harness,
            stdin,
            stderr,
        }
    }
}

impl JsonLineSink for StdioSink {
    fn write_line(&self, line: &str) -> Result<(), String> {
        write_json_line(&self.stdin, line, self.harness, &self.stderr)
    }

    fn disconnect_error(&self) -> String {
        exit_error_message(self.harness, &self.stderr)
    }

    fn close(&self) {
        self.stdin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}

/// Shared JSON-RPC 2.0 request/notification client over any line-oriented sink
/// (piped stdio for AGY and Codex fallback; Unix WebSocket for shared Codex daemon).
#[derive(Clone)]
pub(super) struct JsonRpc2Client {
    harness: &'static str,
    sink: Arc<dyn JsonLineSink>,
    pending: Arc<Mutex<PendingRequests<u64>>>,
    next_req_id: Arc<AtomicU64>,
}

impl JsonRpc2Client {
    pub fn new(harness: &'static str, sink: Arc<dyn JsonLineSink>) -> Self {
        Self {
            harness,
            sink,
            pending: Arc::new(Mutex::new(PendingRequests::new())),
            next_req_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn next_id(&self) -> u64 {
        self.next_req_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn is_closed(&self) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_closed()
    }

    pub fn close_error(&self) -> Option<String> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close_error()
            .map(ToString::to_string)
    }

    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pending, &other.pending)
    }

    pub fn disconnect_error(&self) -> String {
        self.sink.disconnect_error()
    }

    pub fn write_value(&self, value: &Value) -> Result<(), String> {
        let line = serde_json::to_string(value).map_err(|err| err.to_string())?;
        self.sink.write_line(&line)
    }

    pub fn call(&self, method: &str, params: &Value, timeout: Duration) -> Result<Value, String> {
        let req_id = self.next_id();
        self.call_with_id(req_id, method, params, timeout)
    }

    pub fn call_with_id(
        &self,
        req_id: u64,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        });
        let line = serde_json::to_string(&payload).map_err(|err| err.to_string())?;

        let rx = {
            let mut guard = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(rx) = guard.register(req_id) else {
                drop(guard);
                return Err(self.disconnect_error());
            };
            rx
        };

        if let Err(err) = self.sink.write_line(&line) {
            return resolve_write_error(&self.pending, &req_id, &rx, err, || {
                self.disconnect_error()
            });
        }

        let timeout_msg = format!("{} did not respond to {method} in time", self.harness);
        await_pending_response(&self.pending, &req_id, &rx, timeout, &timeout_msg, || {
            self.disconnect_error()
        })
    }

    pub fn notify(&self, method: &str, params: &Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_value(&payload)
    }

    pub fn take_waiter(&self, req_id: u64) -> Option<Sender<Result<Value, String>>> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(&req_id)
    }

    pub fn close_with_error(&self, error: &str) {
        let waiters = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .close_and_drain_with_error(error);
        fail_pending_waiters(waiters, error);
    }

    pub fn close_sink(&self) {
        self.sink.close();
    }

    pub fn extract_result(&self, record: &Value) -> Result<Value, String> {
        if let Some(error) = record.get("error").filter(|v| !v.is_null()) {
            let fallback = format!("{} RPC error", self.harness);
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map_or(fallback, ToString::to_string);
            return Err(message);
        }
        Ok(record.get("result").cloned().unwrap_or(Value::Null))
    }
}

pub(super) fn jsonrpc2_result_response(id: &Value, result: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

pub(super) fn jsonrpc2_method_not_found(id: &Value, method: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32601,
            "message": format!("unsupported client method: {method}"),
        },
    })
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum EnqueueAction {
    StartNow,
    Queued,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TurnFinishOutcome {
    Succeeded,
    Failed(String),
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TurnFinishAction {
    DispatchNext(String),
    BecameIdle,
    Stopped,
}

/// Pure client-side turn & FIFO prompt queue state machine shared across headless
/// harnesses that serialize one active turn at a time (AGY, Codex, Claude).
pub(super) struct TurnQueue {
    pub state: AgentState,
    pub error: Option<AgentError>,
    pub exited: bool,
    pub detaching: bool,
    pub in_flight: bool,
    pub queued_prompts: VecDeque<String>,
    pub interrupt_waiter: Option<Sender<()>>,
}

impl TurnQueue {
    pub fn new() -> Self {
        Self {
            state: AgentState::Idle,
            error: None,
            exited: false,
            detaching: false,
            in_flight: false,
            queued_prompts: VecDeque::new(),
            interrupt_waiter: None,
        }
    }

    pub fn current_status(&self) -> SessionStatus {
        if self.exited {
            let error = self
                .error
                .as_ref()
                .map(|err| AgentError::Fatal(err.detail().to_string()));
            SessionStatus {
                state: AgentState::Error,
                error,
            }
        } else {
            SessionStatus {
                state: self.state.clone(),
                error: (self.state == AgentState::Error)
                    .then(|| self.error.clone())
                    .flatten(),
            }
        }
    }

    pub fn current_status_with_rpc(&self, rpc: &JsonRpc2Client, harness: &str) -> SessionStatus {
        if self.exited || rpc.is_closed() {
            let detail = self
                .error
                .as_ref()
                .map(|err| err.detail().to_string())
                .filter(|detail| !detail.is_empty())
                .or_else(|| rpc.close_error())
                .unwrap_or_else(|| format!("{harness} connection closed"));
            SessionStatus {
                state: AgentState::Error,
                error: Some(AgentError::Fatal(detail)),
            }
        } else {
            self.current_status()
        }
    }

    pub fn set_recoverable_error(&mut self, detail: String) {
        if !self.exited && !self.detaching && !self.in_flight {
            self.state = AgentState::Error;
            self.error = Some(AgentError::Recoverable(detail));
        }
    }

    pub fn enqueue_or_start(&mut self, message: &str) -> Result<EnqueueAction, ()> {
        if self.exited {
            return Err(());
        }
        self.error = None;
        if self.in_flight {
            self.queued_prompts.push_back(message.to_string());
            self.state = AgentState::Working;
            Ok(EnqueueAction::Queued)
        } else {
            self.in_flight = true;
            self.state = AgentState::Working;
            Ok(EnqueueAction::StartNow)
        }
    }

    pub fn on_start_write_failed(&mut self, mark_exited: bool, detail: &str) {
        self.in_flight = false;
        self.queued_prompts.clear();
        if mark_exited {
            self.exited = true;
        }
        if self.exited {
            if !self.detaching {
                self.state = AgentState::Error;
                if !detail.is_empty() {
                    self.error = Some(AgentError::Fatal(detail.to_string()));
                }
            }
        } else {
            self.state = AgentState::Idle;
            self.error = None;
        }
    }

    pub fn on_turn_finished(
        &mut self,
        outcome: TurnFinishOutcome,
    ) -> (Option<Sender<()>>, TurnFinishAction) {
        let waiter = self.interrupt_waiter.take();
        if !self.exited && !self.detaching && outcome == TurnFinishOutcome::Succeeded {
            self.error = None;
            if let Some(next) = self.queued_prompts.pop_front() {
                self.in_flight = true;
                self.state = AgentState::Working;
                return (waiter, TurnFinishAction::DispatchNext(next));
            }
            self.in_flight = false;
            self.state = AgentState::Idle;
            return (waiter, TurnFinishAction::BecameIdle);
        }

        self.in_flight = false;
        self.queued_prompts.clear();
        if !self.exited {
            match (!self.detaching, outcome) {
                (true, TurnFinishOutcome::Failed(detail)) => {
                    self.state = AgentState::Error;
                    self.error = Some(AgentError::Recoverable(detail));
                }
                _ => {
                    self.state = AgentState::Idle;
                    self.error = None;
                }
            }
        }
        (waiter, TurnFinishAction::Stopped)
    }

    pub fn begin_detach(&mut self) -> Option<Receiver<()>> {
        self.detaching = true;
        self.queued_prompts.clear();
        if !self.exited && self.in_flight {
            let (tx, rx) = mpsc::channel();
            self.interrupt_waiter = Some(tx);
            Some(rx)
        } else {
            None
        }
    }

    pub fn on_eof(&mut self, detail: String) -> Option<Sender<()>> {
        self.exited = true;
        self.in_flight = false;
        self.queued_prompts.clear();
        if !self.detaching {
            self.state = AgentState::Error;
            self.error = Some(AgentError::Fatal(detail));
        }
        self.interrupt_waiter.take()
    }

    pub fn reset_for_reuse(&mut self) {
        self.detaching = false;
        self.queued_prompts.clear();
        self.interrupt_waiter = None;
        if !self.exited {
            self.state = AgentState::Idle;
            self.error = None;
        }
    }
}

pub(super) fn default_work_dir(scope: &ReviewScope) -> PathBuf {
    scope
        .roots
        .first()
        .cloned()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub(super) fn resolve_work_dir(meta_cwd: &Path, scope: &ReviewScope) -> PathBuf {
    if meta_cwd.is_dir() {
        meta_cwd.to_path_buf()
    } else {
        default_work_dir(scope)
    }
}

pub(super) fn extra_workspace_dirs(scope: &ReviewScope, work_dir: &Path) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    seen.insert(
        work_dir
            .canonicalize()
            .unwrap_or_else(|_| work_dir.to_path_buf()),
    );
    let mut extras = Vec::new();
    for root in &scope.roots {
        if !root.is_dir() {
            continue;
        }
        let canonical = root.canonicalize().unwrap_or_else(|_| root.clone());
        if seen.insert(canonical) {
            extras.push(root.clone());
        }
    }
    extras
}

pub(super) fn acquire_fork_lock(
    ledger: &ForkLedger,
    harness: &str,
    fork_id: &str,
) -> Result<ForkLock, String> {
    match ledger.try_lock_fork(harness, fork_id)? {
        Some(lock) => Ok(lock),
        None => Err(format!(
            "{harness} session {fork_id} is locked by another Lumiere"
        )),
    }
}

/// Persists the final on-disk snapshot of a file-backed fork on detach, or removes
/// the ledger entry if no session file was ever written (empty `+ New` or untouched fork).
pub(super) fn finalize_file_fork_on_detach(
    ledger: &ForkLedger,
    harness: &str,
    fork_id: &str,
    fork_path: Option<&Path>,
) {
    if let Some(path) = fork_path {
        if let Some(snapshot) = SessionSnapshot::from_path(path) {
            let _ = ledger.update_fork_snapshot_with_path(harness, fork_id, Some(path), snapshot);
            return;
        }
    }
    let _ = ledger.remove_record(harness, fork_id);
}

pub(super) fn scan_matching_subdirs(
    base_dir: &Path,
    mut predicate: impl FnMut(&str) -> bool,
) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(base_dir) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if entry.file_name().to_str().is_some_and(&mut predicate) {
            dirs.push(path);
        }
    }
    dirs
}

pub(super) fn extract_text_content(
    content: &Value,
    allowed_part_types: &[&str],
    keep: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(text) = content.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty() && keep(trimmed)).then(|| trimmed.to_string());
    }
    let parts = content.as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter(|part| {
            part.get("type")
                .and_then(Value::as_str)
                .is_some_and(|ty| allowed_part_types.contains(&ty))
        })
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty() && keep(text))
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join(" "))
    }
}

#[derive(Clone, Debug)]
pub(super) struct DiscoveredSession {
    pub id: String,
    pub cwd: PathBuf,
    pub summary: String,
    pub updated_at: Option<u64>,
    pub snapshot: Option<SessionSnapshot>,
    pub path: Option<PathBuf>,
}

pub(super) fn match_session_hint<'a>(
    sessions: &'a [DiscoveredSession],
    hint: &str,
) -> Option<&'a DiscoveredSession> {
    if let Some(exact) = sessions.iter().find(|meta| meta.id == hint) {
        return Some(exact);
    }
    if hint.len() < 6 {
        return None;
    }
    let mut matches = sessions.iter().filter(|meta| meta.id.starts_with(hint));
    let first = matches.next()?;
    if matches.next().is_some() {
        None
    } else {
        Some(first)
    }
}

fn filename_matches_session_id(path: &Path, id: &str) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    stem == id
        || stem
            .strip_suffix(id)
            .is_some_and(|prefix| prefix.ends_with('-') || prefix.ends_with('_'))
}

pub(super) fn find_session_in_jsonl_files(
    files: Vec<PathBuf>,
    hint: &str,
    mut parse: impl FnMut(&Path) -> Option<DiscoveredSession>,
) -> Option<DiscoveredSession> {
    let (preferred, rest): (Vec<_>, Vec<_>) = files
        .into_iter()
        .partition(|path| filename_matches_session_id(path, hint));
    let mut sessions = Vec::new();
    let mut seen_ids = HashSet::new();
    for path in preferred.into_iter().chain(rest) {
        let Some(meta) = parse(&path) else {
            continue;
        };
        if meta.id == hint {
            return Some(meta);
        }
        if seen_ids.insert(meta.id.clone()) {
            sessions.push(meta);
        }
    }
    match_session_hint(&sessions, hint).cloned()
}

/// Per-harness cache of recently discovered sessions so `attach` avoids re-scanning disk.
/// File-backed entries (`path: Some(...)`) refresh their snapshot with a single `stat`.
pub(super) struct DiscoveredSessionCache {
    by_id: Mutex<HashMap<String, DiscoveredSession>>,
}

impl DiscoveredSessionCache {
    pub fn new() -> Self {
        Self {
            by_id: Mutex::new(HashMap::new()),
        }
    }

    pub fn remember_all(&self, sessions: &[DiscoveredSession]) {
        let mut guard = self.by_id.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clear();
        for session in sessions {
            guard.insert(session.id.clone(), session.clone());
        }
    }

    pub fn remember(&self, session: &DiscoveredSession) {
        self.by_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.id.clone(), session.clone());
    }

    pub fn get_refreshed(&self, id: &str) -> Option<DiscoveredSession> {
        let mut session = self
            .by_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()?;
        if let Some(path) = &session.path {
            let Some(fresh) = SessionSnapshot::from_path(path) else {
                self.by_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(id);
                return None;
            };
            session.snapshot = Some(fresh);
            session.updated_at = Some(fresh.updated_at_secs());
        }
        Some(session)
    }
}

pub(super) enum FileAttachAction {
    New,
    Fork {
        parent_id: String,
        parent_path: Option<PathBuf>,
    },
    Resume {
        record: ForkRecord,
        lock: ForkLock,
    },
}

pub(super) struct FileAttachPlan {
    pub action: FileAttachAction,
    pub work_dir: PathBuf,
    pub parent_id: Option<String>,
    pub parent_snapshot: Option<SessionSnapshot>,
    pub summary: String,
}

pub(super) fn plan_file_session_attach(
    harness: &str,
    ledger: &ForkLedger,
    id: &str,
    scope: &ReviewScope,
    cached: Option<&DiscoveredSession>,
    find_session: impl FnOnce() -> Option<DiscoveredSession>,
) -> Result<FileAttachPlan, String> {
    if id == NEW_SESSION_ID {
        return Ok(FileAttachPlan {
            action: FileAttachAction::New,
            work_dir: default_work_dir(scope),
            parent_id: None,
            parent_snapshot: None,
            summary: format!("New {harness} session"),
        });
    }

    let meta = cached
        .cloned()
        .or_else(find_session)
        .ok_or_else(|| format!("{harness} session not found: {id}"))?;
    let work_dir = resolve_work_dir(&meta.cwd, scope);

    match ledger.plan_attach_session(harness, &meta.id, meta.snapshot) {
        AttachPlan::ResumeFork { record, lock } => {
            let parent_id = record.parent_id.clone();
            let parent_snapshot = parent_id.is_some().then_some(meta.snapshot).flatten();
            Ok(FileAttachPlan {
                action: FileAttachAction::Resume { record, lock },
                work_dir,
                parent_id,
                parent_snapshot,
                summary: meta.summary,
            })
        }
        AttachPlan::ForkParent => Ok(FileAttachPlan {
            action: FileAttachAction::Fork {
                parent_id: meta.id.clone(),
                parent_path: meta.path,
            },
            work_dir,
            parent_id: Some(meta.id),
            parent_snapshot: meta.snapshot,
            summary: meta.summary,
        }),
    }
}

#[derive(Clone, Debug)]
pub(super) struct ActiveSessionInfo {
    pub id: String,
    pub parent_id: Option<String>,
    pub cwd: PathBuf,
    pub summary: String,
    pub fork_status: ForkStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionStatus {
    pub state: AgentState,
    pub error: Option<AgentError>,
}

impl SessionStatus {
    pub fn into_agent_status(self, kind: KnownAgent) -> AgentStatus {
        AgentStatus::known(kind, self.state).with_error(self.error)
    }
}

/// Owned active headless session managed by `CompositeHost` or `HeadlessHost`.
///
/// Implementations must make `detach(&self)` idempotent (taking teardown-owned resources
/// once) so concurrent `send_message` calls never block behind the host's active-session lock.
pub(super) trait HeadlessSession: Send + Sync {
    fn info(&self) -> ActiveSessionInfo;
    fn current_status(&self) -> SessionStatus;
    fn send_message(&self, message: &str) -> Result<(), String>;
    fn detach(&self);
}

/// Stateless discovery & session factory implemented by each headless harness.
pub(super) trait HeadlessHarness: Send + Sync {
    fn kind(&self) -> KnownAgent;

    fn ledger(&self) -> Option<&ForkLedger> {
        None
    }

    fn uses_fork_ledger_badges(&self) -> bool {
        true
    }

    fn prompt_mode(&self) -> PromptMode {
        PromptMode::ShellCli
    }

    fn discover_sessions(&self, scope: &ReviewScope) -> Vec<DiscoveredSession>;

    fn find_session(&self, hint: &str) -> Option<DiscoveredSession>;

    fn attach(
        &self,
        id: &str,
        scope: &ReviewScope,
        cached: Option<&DiscoveredSession>,
    ) -> Result<Arc<dyn HeadlessSession>, String>;

    fn shutdown(&self) {}
}

pub(super) fn new_session_target(kind: KnownAgent, cwd: PathBuf) -> AgentTarget {
    let label = format!("+ New {} session", kind.as_str());
    AgentTarget {
        id: NEW_SESSION_ID.to_string(),
        location: label.clone(),
        cwd,
        status: AgentStatus::known(kind, AgentState::Idle),
        kind: AgentTargetKind::Session(super::SessionTargetInfo {
            summary: label,
            updated_at: None,
            is_new: true,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    }
}

pub(super) fn session_target(
    kind: KnownAgent,
    meta: &DiscoveredSession,
    fork_status: ForkStatus,
) -> AgentTarget {
    AgentTarget {
        id: meta.id.clone(),
        location: meta.summary.clone(),
        cwd: meta.cwd.clone(),
        status: AgentStatus::known(kind, AgentState::Idle),
        kind: AgentTargetKind::Session(super::SessionTargetInfo {
            summary: meta.summary.clone(),
            updated_at: meta.updated_at,
            is_new: false,
            fork_status,
            parent_id: None,
        }),
    }
}

pub(super) fn active_session_target(
    kind: KnownAgent,
    info: &ActiveSessionInfo,
    status: SessionStatus,
) -> AgentTarget {
    AgentTarget {
        id: info.id.clone(),
        location: info.summary.clone(),
        cwd: info.cwd.clone(),
        status: status.into_agent_status(kind),
        kind: AgentTargetKind::Session(super::SessionTargetInfo {
            summary: info.summary.clone(),
            updated_at: None,
            is_new: false,
            fork_status: info.fork_status,
            parent_id: info.parent_id.clone(),
        }),
    }
}

fn classify_fork_status(
    ledger: Option<&LedgerSnapshot>,
    harness_name: &str,
    meta: &DiscoveredSession,
    snapshots_by_id: &HashMap<&str, SessionSnapshot>,
) -> ForkStatus {
    let Some(ledger) = ledger else {
        return ForkStatus::None;
    };
    let (status, _) =
        ledger.classify_parent_with(harness_name, &meta.id, meta.snapshot, |record| {
            snapshots_by_id
                .get(record.fork_id.as_str())
                .copied()
                .or_else(|| {
                    record
                        .fork_path
                        .as_deref()
                        .and_then(SessionSnapshot::from_path)
                })
        });
    status
}

pub(super) fn list_harness_targets(
    harness: &dyn HeadlessHarness,
    cache: &DiscoveredSessionCache,
    scope: &ReviewScope,
) -> Vec<AgentTarget> {
    let kind = harness.kind();
    let harness_name = kind.as_str();
    let discovered = harness.discover_sessions(scope);
    cache.remember_all(&discovered);
    let ledger = harness.ledger().map(ForkLedger::snapshot);
    let snapshots_by_id: HashMap<&str, SessionSnapshot> = discovered
        .iter()
        .filter_map(|s| Some((s.id.as_str(), s.snapshot?)))
        .collect();
    let scoped: Vec<_> = discovered
        .iter()
        .filter_map(|meta| Some((scope.match_cwd(&meta.cwd)?, meta)))
        .collect();
    let visible_ids: HashSet<&str> = scoped.iter().map(|(_, m)| m.id.as_str()).collect();
    let show_badges = harness.uses_fork_ledger_badges();

    let ranked = rank_targets(scoped.iter().filter_map(|(tier, meta)| {
        if let Some(snapshot) = &ledger {
            if snapshot.is_owned_child_fork(harness_name, &meta.id, meta.snapshot, &visible_ids) {
                return None;
            }
        }
        let fork_status = if show_badges {
            classify_fork_status(ledger.as_ref(), harness_name, meta, &snapshots_by_id)
        } else {
            ForkStatus::None
        };
        Some((
            (*tier, meta.updated_at.unwrap_or(0)),
            session_target(kind, meta, fork_status),
        ))
    }));

    let new_cwd = scope.roots.first().cloned().unwrap_or_default();
    let mut targets = Vec::with_capacity(ranked.len() + 1);
    targets.push(new_session_target(kind, new_cwd));
    targets.extend(ranked);
    targets
}

pub(super) fn find_harness_target(
    harness: &dyn HeadlessHarness,
    cache: &DiscoveredSessionCache,
    active: Option<&dyn HeadlessSession>,
    hint: &str,
) -> Option<AgentTarget> {
    let kind = harness.kind();
    if hint == NEW_SESSION_ID {
        let cwd = std::env::current_dir().unwrap_or_default();
        return Some(new_session_target(kind, cwd));
    }

    if let Some(session) = active {
        let info = session.info();
        if info.id == hint || info.parent_id.as_deref() == Some(hint) {
            return Some(active_session_target(kind, &info, session.current_status()));
        }
    }

    let meta = harness.find_session(hint)?;
    cache.remember(&meta);
    let ledger = harness.ledger().map(ForkLedger::snapshot);
    let fork_status = if harness.uses_fork_ledger_badges() {
        classify_fork_status(ledger.as_ref(), kind.as_str(), &meta, &HashMap::new())
    } else {
        ForkStatus::None
    };
    Some(session_target(kind, &meta, fork_status))
}

/// Adapts a single `HeadlessHarness` into an `AgentHost` with one owned active session slot.
#[cfg(test)]
pub(super) struct HeadlessHost<H: HeadlessHarness> {
    harness: H,
    cache: DiscoveredSessionCache,
    active: Mutex<Option<Arc<dyn HeadlessSession>>>,
}

#[cfg(test)]
impl<H: HeadlessHarness> HeadlessHost<H> {
    pub fn new(harness: H) -> Self {
        Self {
            harness,
            cache: DiscoveredSessionCache::new(),
            active: Mutex::new(None),
        }
    }

    fn detach_active_session(&self) {
        let session = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(session) = session {
            session.detach();
        }
    }
}

#[cfg(test)]
impl<H: HeadlessHarness> Drop for HeadlessHost<H> {
    fn drop(&mut self) {
        self.detach_active_session();
        self.harness.shutdown();
    }
}

#[cfg(test)]
impl<H: HeadlessHarness> AgentHost for HeadlessHost<H> {
    fn name(&self) -> &'static str {
        self.harness.kind().as_str()
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        list_harness_targets(&self.harness, &self.cache, scope)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        find_harness_target(&self.harness, &self.cache, active.as_deref(), target_hint)
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        if active.info().id != id {
            return None;
        }
        Some(
            active
                .current_status()
                .into_agent_status(self.harness.kind()),
        )
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let session = {
            let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(session) = active.as_ref().filter(|s| s.info().id == id) else {
                return Err(format!(
                    "{} session is not attached",
                    self.harness.kind().as_str()
                ));
            };
            Arc::clone(session)
        };
        session.send_message(message)
    }

    fn prompt_mode(&self, _id: &str) -> PromptMode {
        self.harness.prompt_mode()
    }

    fn attach_agent(&self, id: &str, scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        self.detach_active_session();
        let cached = self.cache.get_refreshed(id);
        let session = self.harness.attach(id, scope, cached.as_ref())?;
        let target = active_session_target(
            self.harness.kind(),
            &session.info(),
            session.current_status(),
        );
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) = Some(session);
        Ok(Some(target))
    }

    fn detach_agent(&self, id: &str) {
        let to_stop = {
            let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            if active.as_deref().is_some_and(|s| s.info().id == id) {
                active.take()
            } else {
                None
            }
        };
        if let Some(session) = to_stop {
            session.detach();
        }
    }

    fn detach_active(&self) {
        self.detach_active_session();
        self.harness.shutdown();
    }
}
