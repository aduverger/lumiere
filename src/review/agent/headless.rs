//! Shared subprocess, NDJSON framing, and bounded JSONL scanning utilities
//! used by headless coding-agent hosts (Pi, Claude, Codex, AGY).

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(20);
const STDERR_RING_LIMIT: usize = 4096;

pub(super) fn find_binary_on_path(binary: &str) -> Option<PathBuf> {
    find_binary_in_paths(binary, std::env::var_os("PATH").as_deref())
}

pub(super) fn find_binary_in_paths(binary: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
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
    let Ok(metadata) = std::fs::metadata(path) else {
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
