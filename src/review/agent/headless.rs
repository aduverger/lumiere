//! Shared subprocess, NDJSON framing, and bounded JSONL scanning utilities
//! used by headless coding-agent hosts (Pi, Claude, Codex, AGY).

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(20);
const STDERR_RING_LIMIT: usize = 4096;
const EXIT_STDERR_WAIT: Duration = Duration::from_millis(100);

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

/// Validates that a shell command string is strictly a single `lumiere thread reply` or
/// `lumiere thread show` invocation with no shell chaining, redirection, or command substitution.
pub(super) fn is_allowed_lumiere_thread_command(
    raw_command: &str,
    lumiere_exe: Option<&Path>,
) -> bool {
    if !has_no_shell_metacharacters(raw_command) {
        return false;
    }
    let Some(argv) = shlex::split(raw_command) else {
        return false;
    };
    is_allowed_lumiere_thread_argv(&argv, lumiere_exe)
}

pub(super) fn is_allowed_lumiere_thread_argv(argv: &[String], lumiere_exe: Option<&Path>) -> bool {
    if argv.len() < 3 {
        return false;
    }
    if !is_lumiere_executable(&argv[0], lumiere_exe) {
        return false;
    }
    argv[1] == "thread" && matches!(argv[2].as_str(), "reply" | "show")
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
