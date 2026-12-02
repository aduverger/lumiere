//! Herdr Core (`hc`) implementation of `AgentHost` using `hc` CLI and OSC 7501 status records.

use std::cmp::Reverse;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use super::{
    cwd_in_review_roots, is_known_agent, json_error_message, json_str, run_cli_output, AgentHost,
    AgentState, AgentStatus, AgentTarget, CLI_TIMEOUT,
};

#[derive(Clone, Debug)]
struct HcTerminalSummary {
    address: String,
    agent: String,
    state: String,
    status: String,
}

#[derive(Clone, Debug)]
struct HcTerminal {
    address: String,
    name: String,
    state: String,
    cwd: PathBuf,
    foreground_name: Option<String>,
    status_app: String,
    status_state: String,
    status_ms: u64,
}

trait HcTransport: Send + Sync {
    fn list_terminals(&self) -> Vec<HcTerminalSummary>;
    fn get_terminal(&self, target: &str) -> Option<HcTerminal>;
    fn send_text(&self, target: &str, message: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub struct HcCli;

impl HcCli {
    fn json(args: &[&str]) -> Option<Value> {
        let mut command = Command::new("hc");
        command.args(args);
        let output = run_cli_output(&mut command, "hc", None, CLI_TIMEOUT).ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice(&output.stdout).ok()
    }
}

impl HcTransport for HcCli {
    fn list_terminals(&self) -> Vec<HcTerminalSummary> {
        Self::json(&["ls", "--json"])
            .map(|value| summaries_from(&value))
            .unwrap_or_default()
    }

    fn get_terminal(&self, target: &str) -> Option<HcTerminal> {
        let value = Self::json(&["get", "--json", "--", target])?;
        terminal_from(&value)
    }

    fn send_text(&self, target: &str, message: &str) -> Result<(), String> {
        let mut command = Command::new("hc");
        command.args(["send", "--json", "--", target, message]);
        let output = run_cli_output(&mut command, "hc", None, CLI_TIMEOUT)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(json_error_message(&output.stderr, "hc send failed"))
        }
    }
}

fn summaries_from(value: &Value) -> Vec<HcTerminalSummary> {
    value["terminals"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| HcTerminalSummary {
            address: json_str(entry, "address"),
            agent: json_str(entry, "agent"),
            state: json_str(entry, "state"),
            status: json_str(entry, "status"),
        })
        .collect()
}

fn terminal_from(value: &Value) -> Option<HcTerminal> {
    let address = json_str(value, "address");
    if address.is_empty() {
        return None;
    }
    let foreground = value.get("foreground").filter(|fg| !fg.is_null());
    let foreground_name = foreground
        .map(|fg| json_str(fg, "name"))
        .filter(|name| !name.is_empty());
    let cwd = foreground
        .map(|fg| json_str(fg, "cwd"))
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| json_str(value, "cwd"));
    let status = value.get("status").filter(|st| !st.is_null());
    let status_app = status.map(|st| json_str(st, "app")).unwrap_or_default();
    let status_state = status.map(|st| json_str(st, "state")).unwrap_or_default();
    Some(HcTerminal {
        address,
        name: json_str(value, "name"),
        state: json_str(value, "state"),
        cwd: PathBuf::from(cwd),
        foreground_name,
        status_app,
        status_state,
        status_ms: value["status_ms"].as_u64().unwrap_or(0),
    })
}

fn is_interactive_shell(name: &str) -> bool {
    let trimmed = name.trim_start_matches('-');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    matches!(
        base,
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "ksh"
            | "mksh"
            | "ash"
            | "csh"
            | "tcsh"
            | "nu"
            | "elvish"
            | "pwsh"
    )
}

/// `hc` keeps the last OSC 7501 status after an agent exits back to an interactive shell,
/// so require both a live terminal and a non-shell foreground process.
fn running_agent(terminal: &HcTerminal) -> Option<AgentStatus> {
    if terminal.state != "live" || !is_known_agent(&terminal.status_app) {
        return None;
    }
    let foreground = terminal.foreground_name.as_deref()?;
    if is_interactive_shell(foreground) {
        return None;
    }
    Some(AgentStatus {
        app: terminal.status_app.clone(),
        state: AgentState::parse(&terminal.status_state),
        updated_at: String::new(),
    })
}

fn to_target(terminal: HcTerminal) -> Option<AgentTarget> {
    let status = running_agent(&terminal)?;
    let location = if terminal.name.is_empty() {
        terminal.address.clone()
    } else {
        terminal.name
    };
    Some(AgentTarget {
        id: terminal.address,
        location,
        cwd: terminal.cwd,
        status,
    })
}

pub struct HerdrCoreHost<T = HcCli> {
    transport: T,
    current_terminal_id: Option<Option<String>>,
}

impl HerdrCoreHost<HcCli> {
    pub fn new() -> Self {
        Self {
            transport: HcCli,
            current_terminal_id: None,
        }
    }
}

impl Default for HerdrCoreHost<HcCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> HerdrCoreHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_terminal_id: Option<String>) -> Self {
        Self {
            transport,
            current_terminal_id: Some(current_terminal_id),
        }
    }

    fn self_terminal_id(&self) -> Option<String> {
        match &self.current_terminal_id {
            Some(configured) => configured.clone(),
            None => std::env::var("HC_TERMINAL_ID")
                .ok()
                .filter(|value| !value.is_empty()),
        }
    }
}

impl<T: HcTransport> AgentHost for HerdrCoreHost<T> {
    fn name(&self) -> &'static str {
        "herdr-core"
    }

    fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget> {
        let self_id = self.self_terminal_id();
        let mut ranked = Vec::new();
        for summary in self.transport.list_terminals() {
            if summary.state != "live"
                || summary.status.is_empty()
                || !is_known_agent(&summary.agent)
                || self_id.as_deref() == Some(summary.address.as_str())
            {
                continue;
            }
            let Some(terminal) = self.transport.get_terminal(&summary.address) else {
                continue;
            };
            if !cwd_in_review_roots(&terminal.cwd, review_roots) {
                continue;
            }
            let status_ms = terminal.status_ms;
            if let Some(target) = to_target(terminal) {
                ranked.push((status_ms, target));
            }
        }
        ranked.sort_by_key(|item| Reverse(item.0));
        ranked.into_iter().map(|(_, target)| target).collect()
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        self.transport.get_terminal(target_hint).and_then(to_target)
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        self.transport
            .get_terminal(id)
            .as_ref()
            .and_then(running_agent)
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
        terminals: Mutex<Vec<HcTerminal>>,
        sent: Mutex<Vec<(String, String)>>,
    }

    impl FakeTransport {
        fn with(terminals: Vec<HcTerminal>) -> Self {
            Self {
                terminals: Mutex::new(terminals),
                sent: Mutex::new(Vec::new()),
            }
        }
    }

    impl HcTransport for FakeTransport {
        fn list_terminals(&self) -> Vec<HcTerminalSummary> {
            self.terminals
                .lock()
                .unwrap()
                .iter()
                .map(|terminal| HcTerminalSummary {
                    address: terminal.address.clone(),
                    agent: terminal.status_app.clone(),
                    state: terminal.state.clone(),
                    status: terminal.status_state.clone(),
                })
                .collect()
        }

        fn get_terminal(&self, target: &str) -> Option<HcTerminal> {
            self.terminals
                .lock()
                .unwrap()
                .iter()
                .find(|terminal| {
                    terminal.address == target
                        || (!terminal.name.is_empty() && terminal.name == target)
                })
                .cloned()
        }

        fn send_text(&self, target: &str, message: &str) -> Result<(), String> {
            self.sent
                .lock()
                .unwrap()
                .push((target.to_string(), message.to_string()));
            Ok(())
        }
    }

    fn make_terminal(
        address: &str,
        name: &str,
        app: &str,
        state: &str,
        cwd: &str,
        status_ms: u64,
    ) -> HcTerminal {
        HcTerminal {
            address: address.to_string(),
            name: name.to_string(),
            state: "live".to_string(),
            cwd: PathBuf::from(cwd),
            foreground_name: Some("node".to_string()),
            status_app: app.to_string(),
            status_state: state.to_string(),
            status_ms,
        }
    }

    #[test]
    fn test_lists_orders_and_filters_hc_terminals_rejecting_shells_and_self() {
        let mut exited_to_shell = make_terminal("t4", "shell", "pi", "idle", "/work", 999);
        exited_to_shell.foreground_name = Some("-zsh".to_string());
        let mut finished = make_terminal("t5", "done", "pi", "done", "/work", 888);
        finished.state = "finished".to_string();

        let host = Arc::new(HerdrCoreHost::with_transport(
            FakeTransport::with(vec![
                make_terminal("t1", "self", "pi", "idle", "/work", 500),
                make_terminal("t2", "reviewer", "claude-code", "working", "/work/api", 200),
                make_terminal("t3", "", "codex", "idle", "/work", 300),
                exited_to_shell,
                finished,
                make_terminal("t6", "build", "cargo", "working", "/work", 700),
                make_terminal("t7", "elsewhere", "pi", "idle", "/other", 700),
            ]),
            Some("t1".to_string()),
        ));
        let roots = vec![PathBuf::from("/work/api"), PathBuf::from("/work")];

        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots);

        assert_eq!(link.host_name(), "herdr-core");
        assert_eq!(link.attached_id(), Some("t3"));
        assert_eq!(link.label(), "codex idle");
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["t3", "t2"]);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "codex · t3 · idle · /work"
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "claude-code · reviewer · working · /work/api"
        );
    }

    #[test]
    fn test_find_by_name_blocked_guard_and_shell_exit_guard() {
        let host = Arc::new(HerdrCoreHost::with_transport(
            FakeTransport::with(vec![make_terminal(
                "t2", "reviewer", "pi", "blocked", "/work", 100,
            )]),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        link.attach(Some("reviewer"), &[PathBuf::from("/work")]);
        assert_eq!(link.attached_id(), Some("t2"));
        assert_eq!(
            link.send_comments("you: check?").unwrap_err(),
            "pi is waiting for you"
        );
        assert!(host.transport.sent.lock().unwrap().is_empty());

        host.transport.terminals.lock().unwrap()[0].status_state = "idle".to_string();
        assert_eq!(link.send_comments("you: check?"), Ok(()));
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);
        assert_eq!(host.transport.sent.lock().unwrap()[0].0, "t2");

        // Agent exits back to bash while stale OSC 7501 status remains -> must detach.
        host.transport.terminals.lock().unwrap()[0].foreground_name = Some("bash".to_string());
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
    }

    #[test]
    fn test_parses_live_hc_json_fixtures() {
        let ls_json = serde_json::json!({
            "hidden_finished": 0,
            "terminals": [
                {
                    "address": "t1",
                    "agent": "pi",
                    "cwd": "/work",
                    "name": "agent-shell",
                    "state": "live",
                    "status": "blocked",
                    "turn": 0
                }
            ]
        });
        let summaries = summaries_from(&ls_json);
        assert_eq!(summaries.len(), 1);
        assert_eq!(
            (
                summaries[0].address.as_str(),
                summaries[0].agent.as_str(),
                summaries[0].status.as_str()
            ),
            ("t1", "pi", "blocked")
        );

        let get_json = serde_json::json!({
            "address": "t1",
            "cwd": "/work",
            "foreground": {
                "argv": ["/usr/bin/node", "/bin/pi"],
                "cwd": "/work/sub",
                "name": "node",
                "pid": 47
            },
            "name": "agent-shell",
            "state": "live",
            "status": {
                "app": "pi",
                "kind": "permission",
                "state": "blocked"
            },
            "status_ms": 1796243850673u64
        });
        let terminal = terminal_from(&get_json).expect("terminal");
        assert_eq!(terminal.cwd, PathBuf::from("/work/sub"));
        assert_eq!(terminal.status_ms, 1796243850673u64);
        let status = running_agent(&terminal).expect("live agent");
        assert_eq!(
            (status.app.as_str(), status.state),
            ("pi", AgentState::Blocked)
        );

        let err_stderr = br#"{"error":{"kind":"blocked","message":"t1 is blocked (permission)"}}"#;
        assert_eq!(
            json_error_message(err_stderr, "hc send failed"),
            "t1 is blocked (permission)"
        );
    }
}
