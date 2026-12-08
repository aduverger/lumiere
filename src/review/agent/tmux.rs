//! tmux implementation of `AgentHost` using `tmux` CLI and POSIX foreground-process inspection.

use std::cmp::Reverse;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::process::{canonical_agent_name, ProcessSnapshot};
use super::{run_cli_text, AgentHost, AgentStatus, AgentTarget, EnvOverride, ReviewScope};

const FIELD_SEP: char = '\t';
const PANE_FORMAT: &str = "#{pane_id}\t#{session_name}:#{window_name}\t#{pane_current_path}\t#{pane_pid}\t#{pane_tty}\t#{pane_current_command}\t#{pane_dead}\t#{pane_active}\t#{window_active}\t#{window_activity}";

static NEXT_BUFFER_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
struct TmuxPane {
    pane_id: String,
    location: String,
    cwd: PathBuf,
    pid: Option<u32>,
    tty: String,
    current_command: String,
    dead: bool,
    pane_active: bool,
    window_active: bool,
    window_activity: u64,
}

trait TmuxTransport: Send + Sync {
    fn list_panes(&self) -> Vec<TmuxPane>;
    fn get_pane(&self, target: &str) -> Option<TmuxPane>;
    fn process_snapshot(&self) -> ProcessSnapshot;
    fn send_text(&self, pane_id: &str, message: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub struct TmuxCli;

impl TmuxCli {
    fn run(
        args: &[&str],
        stdin_data: Option<&str>,
        fallback_error: &str,
    ) -> Result<String, String> {
        let mut command = Command::new("tmux");
        command.args(args);
        run_cli_text(&mut command, "tmux", stdin_data, fallback_error)
    }
}

impl TmuxTransport for TmuxCli {
    fn list_panes(&self) -> Vec<TmuxPane> {
        let Ok(stdout) = Self::run(&["list-panes", "-a", "-F", PANE_FORMAT], None, "") else {
            return Vec::new();
        };
        stdout.lines().filter_map(parse_pane_line).collect()
    }

    fn get_pane(&self, target: &str) -> Option<TmuxPane> {
        let stdout = Self::run(
            &["display-message", "-p", "-t", target, PANE_FORMAT],
            None,
            "",
        )
        .ok()?;
        let pane = stdout.lines().next().and_then(parse_pane_line)?;
        if target.starts_with('%') && pane.pane_id != target {
            return None;
        }
        Some(pane)
    }

    fn process_snapshot(&self) -> ProcessSnapshot {
        ProcessSnapshot::capture()
    }

    fn send_text(&self, pane_id: &str, message: &str) -> Result<(), String> {
        let buffer_name = format!(
            "lumiere-{}-{}",
            std::process::id(),
            NEXT_BUFFER_ID.fetch_add(1, Ordering::Relaxed)
        );
        Self::run(
            &["load-buffer", "-b", &buffer_name, "-"],
            Some(message),
            "tmux load-buffer failed",
        )?;
        // `-d` deletes the temporary buffer after pasting, `-p` wraps in bracketed paste when
        // supported by the pane, and `-r` preserves LF newlines verbatim instead of mapping to CR.
        if let Err(error) = Self::run(
            &[
                "paste-buffer",
                "-d",
                "-p",
                "-r",
                "-b",
                &buffer_name,
                "-t",
                pane_id,
            ],
            None,
            "tmux paste-buffer failed",
        ) {
            let _ = Self::run(&["delete-buffer", "-b", &buffer_name], None, "");
            return Err(error);
        }
        Self::run(
            &["send-keys", "-t", pane_id, "Enter"],
            None,
            "tmux send-keys failed",
        )?;
        Ok(())
    }
}

fn parse_pane_line(line: &str) -> Option<TmuxPane> {
    let mut parts = line.split(FIELD_SEP);
    let pane_id = parts.next()?.trim();
    if pane_id.is_empty() || !pane_id.starts_with('%') {
        return None;
    }
    let location = parts.next()?.trim().to_string();
    let cwd = PathBuf::from(parts.next()?.trim());
    let pid = parts.next()?.trim().parse::<u32>().ok();
    let tty = parts.next()?.trim().to_string();
    let current_command = parts.next()?.trim().to_string();
    let dead = parts.next()?.trim() == "1";
    let pane_active = parts.next()?.trim() == "1";
    let window_active = parts.next()?.trim() == "1";
    let window_activity = parts
        .next()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    Some(TmuxPane {
        pane_id: pane_id.to_string(),
        location,
        cwd,
        pid,
        tty,
        current_command,
        dead,
        pane_active,
        window_active,
        window_activity,
    })
}

fn running_agent(pane: &TmuxPane, snapshot: &ProcessSnapshot) -> Option<AgentStatus> {
    if pane.dead {
        return None;
    }
    let app = snapshot
        .foreground_agent(pane.pid, Some(&pane.tty))
        .or_else(|| canonical_agent_name(&pane.current_command))?;
    Some(AgentStatus::unknown(app))
}

fn to_target(pane: TmuxPane, snapshot: &ProcessSnapshot) -> Option<AgentTarget> {
    let status = running_agent(&pane, snapshot)?;
    let location = if pane.location.is_empty() {
        pane.pane_id.clone()
    } else {
        pane.location
    };
    Some(AgentTarget {
        id: pane.pane_id,
        location,
        cwd: pane.cwd,
        status,
    })
}

pub struct TmuxHost<T = TmuxCli> {
    transport: T,
    current_pane_id: EnvOverride,
}

impl TmuxHost<TmuxCli> {
    pub fn new() -> Self {
        Self {
            transport: TmuxCli,
            current_pane_id: EnvOverride::Env("TMUX_PANE"),
        }
    }
}

impl Default for TmuxHost<TmuxCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> TmuxHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_pane_id: Option<String>) -> Self {
        Self {
            transport,
            current_pane_id: EnvOverride::Fixed(current_pane_id),
        }
    }
}

impl<T: TmuxTransport> AgentHost for TmuxHost<T> {
    fn name(&self) -> &'static str {
        "tmux"
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let self_id = self.current_pane_id.resolve();
        let candidates: Vec<_> = self
            .transport
            .list_panes()
            .into_iter()
            .filter_map(|pane| {
                if pane.dead || self_id.as_deref() == Some(pane.pane_id.as_str()) {
                    return None;
                }
                let scope_match = scope.match_cwd(&pane.cwd)?;
                Some((scope_match, pane))
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        let snapshot = self.transport.process_snapshot();
        let mut ranked = Vec::new();
        for (scope_match, pane) in candidates {
            let rank = (
                scope_match,
                pane.window_activity,
                pane.window_active,
                pane.pane_active,
            );
            if let Some(target) = to_target(pane, &snapshot) {
                ranked.push((rank, target));
            }
        }
        ranked.sort_by_key(|item| Reverse(item.0));
        ranked.into_iter().map(|(_, target)| target).collect()
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let pane = self.transport.get_pane(target_hint)?;
        if pane.dead {
            return None;
        }
        let snapshot = self.transport.process_snapshot();
        to_target(pane, &snapshot)
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let pane = self.transport.get_pane(id)?;
        if pane.dead {
            return None;
        }
        let snapshot = self.transport.process_snapshot();
        running_agent(&pane, &snapshot)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        self.transport.send_text(id, message)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::review::agent::AgentLink;

    struct FakeTransport {
        panes: Mutex<Vec<TmuxPane>>,
        ps_output: Mutex<String>,
        sent: Mutex<Vec<(String, String)>>,
        ps_calls: Mutex<usize>,
    }

    impl FakeTransport {
        fn with(panes: Vec<TmuxPane>, ps_output: &str) -> Self {
            Self {
                panes: Mutex::new(panes),
                ps_output: Mutex::new(ps_output.to_string()),
                sent: Mutex::new(Vec::new()),
                ps_calls: Mutex::new(0),
            }
        }
    }

    impl TmuxTransport for FakeTransport {
        fn list_panes(&self) -> Vec<TmuxPane> {
            self.panes.lock().unwrap().clone()
        }

        fn get_pane(&self, target: &str) -> Option<TmuxPane> {
            self.panes
                .lock()
                .unwrap()
                .iter()
                .find(|pane| pane.pane_id == target || pane.location == target)
                .cloned()
        }

        fn process_snapshot(&self) -> ProcessSnapshot {
            *self.ps_calls.lock().unwrap() += 1;
            ProcessSnapshot::parse(&self.ps_output.lock().unwrap())
        }

        fn send_text(&self, pane_id: &str, message: &str) -> Result<(), String> {
            self.sent
                .lock()
                .unwrap()
                .push((pane_id.to_string(), message.to_string()));
            Ok(())
        }
    }

    fn pane_line(fields: [&str; 10]) -> String {
        fields.join(&FIELD_SEP.to_string())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "multi-pane tmux fixture table covering ordering and filtering"
    )]
    fn test_lists_orders_and_filters_tmux_panes_rejecting_shells_dead_and_self() {
        let panes = vec![
            parse_pane_line(&pane_line([
                "%0",
                "work:lumiere",
                "/work",
                "100",
                "/dev/pts/0",
                "lumiere",
                "0",
                "1",
                "1",
                "900",
            ]))
            .unwrap(),
            parse_pane_line(&pane_line([
                "%1",
                "work:api",
                "/work/api",
                "200",
                "/dev/pts/1",
                "node",
                "0",
                "0",
                "0",
                "200",
            ]))
            .unwrap(),
            parse_pane_line(&pane_line([
                "%2",
                "work:dev",
                "/work",
                "300",
                "/dev/pts/2",
                "2.1.72",
                "0",
                "1",
                "1",
                "500",
            ]))
            .unwrap(),
            parse_pane_line(&pane_line([
                "%3",
                "work:shell",
                "/work",
                "400",
                "/dev/pts/3",
                "zsh",
                "0",
                "0",
                "0",
                "800",
            ]))
            .unwrap(),
            parse_pane_line(&pane_line([
                "%4",
                "work:dead",
                "/work",
                "500",
                "/dev/pts/4",
                "codex",
                "1",
                "0",
                "0",
                "999",
            ]))
            .unwrap(),
            parse_pane_line(&pane_line([
                "%5",
                "other:dev",
                "/other",
                "600",
                "/dev/pts/5",
                "codex",
                "0",
                "1",
                "1",
                "999",
            ]))
            .unwrap(),
        ];
        let ps_output = "\
  100     1 pts/0    Ss+  lumiere diff
  200     1 pts/1    Ss   -zsh
  210   200 pts/1    Sl+  node /usr/local/bin/pi
  300     1 pts/2    Ss   -bash
  310   300 pts/2    Sl+  claude --resume
  400     1 pts/3    Ss+  -zsh
  500     1 pts/4    Ss+  codex
  600     1 pts/5    Ss+  codex
";
        let host = Arc::new(TmuxHost::with_transport(
            FakeTransport::with(panes, ps_output),
            Some("%0".to_string()),
        ));
        let roots = ReviewScope::direct(vec![PathBuf::from("/work/api"), PathBuf::from("/work")]);

        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots);

        assert_eq!(link.host_name(), "tmux");
        assert_eq!(link.attached_id(), Some("%2"));
        assert_eq!(link.label(), "claude-code");
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["%2", "%1"]);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "claude-code · work:dev · /work"
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "pi · work:api · /work/api"
        );
    }

    #[test]
    fn test_single_repo_ranks_repo_local_ahead_of_parent_workspace_in_tmux() {
        let panes = vec![
            parse_pane_line(&pane_line([
                "%1",
                "ws:api",
                "/home/u/ws/api",
                "200",
                "/dev/pts/1",
                "node",
                "0",
                "0",
                "0",
                "200",
            ]))
            .unwrap(),
            parse_pane_line(&pane_line([
                "%2",
                "ws:root",
                "/home/u/ws",
                "300",
                "/dev/pts/2",
                "claude",
                "0",
                "1",
                "1",
                "900",
            ]))
            .unwrap(),
            parse_pane_line(&pane_line([
                "%3",
                "ws:web",
                "/home/u/ws/web",
                "400",
                "/dev/pts/3",
                "codex",
                "0",
                "1",
                "1",
                "999",
            ]))
            .unwrap(),
        ];
        let ps_output = "\
  200     1 pts/1    Ss   -zsh
  210   200 pts/1    Sl+  node /usr/local/bin/pi
  300     1 pts/2    Ss   -bash
  310   300 pts/2    Sl+  claude --resume
  400     1 pts/3    Ss+  codex
";
        let host = Arc::new(TmuxHost::with_transport(
            FakeTransport::with(panes, ps_output),
            None,
        ));
        let scope = ReviewScope::for_single_repo(
            PathBuf::from("/home/u/ws/api"),
            None,
            Some(std::path::Path::new("/home/u")),
        );

        let mut link = AgentLink::new(host, PathBuf::from("/home/u/ws/api"));
        link.attach(None, &scope);

        assert_eq!(link.attached_id(), Some("%1"));
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["%1", "%2"]);
    }

    #[test]
    fn test_find_target_send_and_exit_guard() {
        let panes = vec![parse_pane_line(&pane_line([
            "%2",
            "work:agent",
            "/work",
            "300",
            "/dev/pts/2",
            "node",
            "0",
            "1",
            "1",
            "500",
        ]))
        .unwrap()];
        let ps_running = "\
  300     1 pts/2    Ss   -bash
  310   300 pts/2    Sl+  node /usr/local/bin/pi
";
        let host = Arc::new(TmuxHost::with_transport(
            FakeTransport::with(panes, ps_running),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        link.attach(
            Some("%2"),
            &ReviewScope::direct(vec![PathBuf::from("/work")]),
        );
        assert_eq!(link.attached_id(), Some("%2"));
        assert_eq!(link.label(), "pi");
        assert_eq!(link.send_comments("you: check this"), Ok(()));
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);
        assert_eq!(host.transport.sent.lock().unwrap()[0].0, "%2");

        // Agent exits back to bash -> must detach and refuse to send.
        *host.transport.ps_output.lock().unwrap() = "  300     1 pts/2    Ss+  -bash\n".to_string();
        host.transport.panes.lock().unwrap()[0].current_command = "bash".to_string();
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);

        // Empty or dead pane results short-circuit before spawning `ps`.
        let empty_host = TmuxHost::with_transport(FakeTransport::with(Vec::new(), ""), None);
        assert!(empty_host
            .list_agents(&ReviewScope::direct(vec![PathBuf::from("/work")]))
            .is_empty());
        assert_eq!(*empty_host.transport.ps_calls.lock().unwrap(), 0);
    }

    #[test]
    fn test_parse_pane_line_rejects_empty_and_malformed_lines() {
        assert!(parse_pane_line("").is_none());
        assert!(parse_pane_line("not-a-pane").is_none());
        let line = pane_line([
            "%7",
            "dev:editor",
            "/tmp/repo",
            "42",
            "/dev/ttys002",
            "codex",
            "0",
            "1",
            "0",
            "1700000000",
        ]);
        let pane = parse_pane_line(&line).expect("valid pane");
        assert_eq!(pane.pane_id, "%7");
        assert_eq!(pane.location, "dev:editor");
        assert_eq!(pane.cwd, PathBuf::from("/tmp/repo"));
        assert_eq!(pane.pid, Some(42));
        assert_eq!(pane.tty, "/dev/ttys002");
        assert!(!pane.dead);
        assert!(pane.pane_active);
        assert!(!pane.window_active);
        assert_eq!(pane.window_activity, 1700000000);
    }
}
