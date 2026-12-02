//! Zellij multiplexer implementation of `AgentHost` using `zellij action` CLI,
//! OSC 7501 `program_status` records (Zellij 0.46+), and foreground `pane_command` inspection.

use std::cmp::Reverse;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use super::process::{agent_from_cmdline, is_interactive_shell};
use super::{
    cwd_in_review_roots, is_known_agent, json_str, run_cli_output, AgentHost, AgentState,
    AgentStatus, AgentTarget, CLI_TIMEOUT,
};

const TARGET_ID_SEP: char = '\x1f';

#[derive(Clone, Debug, PartialEq, Eq)]
enum ZellijSession {
    Current,
    Named(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ZellijProgramStatus {
    app: String,
    state: String,
    updated_ms: u64,
}

#[derive(Clone, Debug)]
struct ZellijPane {
    id: u64,
    is_plugin: bool,
    is_focused: bool,
    exited: bool,
    tab_name: String,
    title: String,
    cwd: PathBuf,
    command: String,
    program_status: Vec<ZellijProgramStatus>,
}

impl ZellijPane {
    fn pane_id(&self) -> String {
        format!("terminal_{}", self.id)
    }
}

trait ZellijTransport: Send + Sync {
    fn sessions(&self) -> Vec<ZellijSession>;
    fn list_panes(&self, session: &ZellijSession) -> Vec<ZellijPane>;
    fn send_text(
        &self,
        session: &ZellijSession,
        pane_id: &str,
        message: &str,
    ) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub struct ZellijCli;

impl ZellijCli {
    fn command(session: &ZellijSession, args: &[&str]) -> Command {
        let mut command = Command::new("zellij");
        if let ZellijSession::Named(name) = session {
            command.args(["--session", name]);
        }
        command.args(args);
        command
    }

    fn run(session: &ZellijSession, args: &[&str], fallback_error: &str) -> Result<String, String> {
        let mut command = Self::command(session, args);
        let output = run_cli_output(&mut command, "zellij", None, CLI_TIMEOUT)?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if stderr.is_empty() {
                fallback_error.to_string()
            } else {
                stderr
            })
        }
    }

    fn has_current_session_env() -> bool {
        ["ZELLIJ", "ZELLIJ_SESSION_NAME"]
            .into_iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
    }
}

impl ZellijTransport for ZellijCli {
    fn sessions(&self) -> Vec<ZellijSession> {
        if Self::has_current_session_env() {
            return vec![ZellijSession::Current];
        }
        let Ok(stdout) = Self::run(
            &ZellijSession::Current,
            &["list-sessions", "--no-formatting"],
            "",
        ) else {
            return Vec::new();
        };
        parse_sessions(&stdout)
    }

    fn list_panes(&self, session: &ZellijSession) -> Vec<ZellijPane> {
        let Ok(stdout) = Self::run(session, &["action", "list-panes", "--all", "--json"], "")
        else {
            return Vec::new();
        };
        serde_json::from_str::<Value>(&stdout)
            .map(|value| panes_from(&value))
            .unwrap_or_default()
    }

    fn send_text(
        &self,
        session: &ZellijSession,
        pane_id: &str,
        message: &str,
    ) -> Result<(), String> {
        Self::run(
            session,
            &["action", "paste", "-p", pane_id, "--", message],
            "zellij action paste failed",
        )?;
        Self::run(
            session,
            &["action", "write", "-p", pane_id, "13"],
            "zellij action write failed",
        )?;
        Ok(())
    }
}

fn parse_sessions(output: &str) -> Vec<ZellijSession> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.contains("(EXITED") {
                return None;
            }
            let name = trimmed.split(" [Created").next().unwrap_or(trimmed).trim();
            (!name.is_empty()).then(|| ZellijSession::Named(name.to_string()))
        })
        .collect()
}

fn panes_from(value: &Value) -> Vec<ZellijPane> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(pane_from)
        .collect()
}

fn pane_from(value: &Value) -> Option<ZellijPane> {
    let id = value["id"].as_u64()?;
    let pane_command = json_str(value, "pane_command");
    let command = if pane_command.is_empty() {
        json_str(value, "terminal_command")
    } else {
        pane_command
    };
    let program_status = value["program_status"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| ZellijProgramStatus {
            app: json_str(entry, "app"),
            state: json_str(entry, "state"),
            updated_ms: entry["updated_ms"].as_u64().unwrap_or(0),
        })
        .collect();
    Some(ZellijPane {
        id,
        is_plugin: value["is_plugin"].as_bool().unwrap_or(false),
        is_focused: value["is_focused"].as_bool().unwrap_or(false),
        exited: value["exited"].as_bool().unwrap_or(false),
        tab_name: json_str(value, "tab_name"),
        title: json_str(value, "title"),
        cwd: PathBuf::from(json_str(value, "pane_cwd")),
        command,
        program_status,
    })
}

fn normalize_pane_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("terminal_") {
        return rest.parse::<u64>().ok().map(|id| format!("terminal_{id}"));
    }
    trimmed
        .parse::<u64>()
        .ok()
        .map(|id| format!("terminal_{id}"))
}

fn encode_target_id(session: &ZellijSession, pane_id: &str) -> String {
    match session {
        ZellijSession::Current => pane_id.to_string(),
        ZellijSession::Named(name) => format!("{name}{TARGET_ID_SEP}{pane_id}"),
    }
}

fn decode_target_id(id: &str) -> (ZellijSession, &str) {
    match id.split_once(TARGET_ID_SEP) {
        Some((session, pane_id)) if !session.is_empty() => {
            (ZellijSession::Named(session.to_string()), pane_id)
        }
        _ => (ZellijSession::Current, id),
    }
}

/// Resolves a running agent from OSC 7501 `program_status` (when not back in an interactive shell)
/// or falls back to foreground `pane_command` inspection with `AgentState::Unknown`.
fn running_agent(pane: &ZellijPane) -> Option<(u64, AgentStatus)> {
    if pane.is_plugin || pane.exited {
        return None;
    }

    let cmdline_agent = agent_from_cmdline(&pane.command);
    if !is_interactive_shell(&pane.command) {
        let best_status = pane
            .program_status
            .iter()
            .filter_map(|entry| {
                let app = if !entry.app.is_empty() {
                    is_known_agent(&entry.app).then(|| entry.app.clone())?
                } else {
                    cmdline_agent?.to_string()
                };
                let state = AgentState::parse(&entry.state.to_ascii_lowercase());
                Some((
                    entry.updated_ms,
                    AgentStatus {
                        app,
                        state,
                        updated_at: String::new(),
                    },
                ))
            })
            .max_by_key(|(updated_ms, _)| *updated_ms);
        if best_status.is_some() {
            return best_status;
        }
    }

    let app = cmdline_agent?;
    Some((
        0,
        AgentStatus {
            app: app.to_string(),
            state: AgentState::Unknown,
            updated_at: String::new(),
        },
    ))
}

fn location_for(session: &ZellijSession, pane: &ZellijPane) -> String {
    let session_label = match session {
        ZellijSession::Named(name) => name.as_str(),
        ZellijSession::Current => "",
    };
    let pane_label = if !pane.tab_name.is_empty() {
        pane.tab_name.as_str()
    } else if !pane.title.is_empty() {
        pane.title.as_str()
    } else {
        ""
    };
    let joined = [session_label, pane_label]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    if joined.is_empty() {
        pane.pane_id()
    } else {
        joined
    }
}

fn to_target(session: &ZellijSession, pane: ZellijPane) -> Option<(u64, bool, AgentTarget)> {
    let (updated_ms, status) = running_agent(&pane)?;
    let pane_id = pane.pane_id();
    let id = encode_target_id(session, &pane_id);
    let location = location_for(session, &pane);
    let is_focused = pane.is_focused;
    Some((
        updated_ms,
        is_focused,
        AgentTarget {
            id,
            location,
            cwd: pane.cwd,
            status,
        },
    ))
}

pub struct ZellijHost<T = ZellijCli> {
    transport: T,
    current_pane_id: Option<Option<String>>,
}

impl ZellijHost<ZellijCli> {
    pub fn new() -> Self {
        Self {
            transport: ZellijCli,
            current_pane_id: None,
        }
    }
}

impl Default for ZellijHost<ZellijCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> ZellijHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_pane_id: Option<String>) -> Self {
        Self {
            transport,
            current_pane_id: Some(current_pane_id),
        }
    }

    fn self_pane_id(&self) -> Option<String> {
        let raw = match &self.current_pane_id {
            Some(configured) => configured.clone(),
            None => std::env::var("ZELLIJ_PANE_ID")
                .ok()
                .filter(|value| !value.is_empty()),
        }?;
        normalize_pane_id(&raw)
    }
}

fn find_pane(
    transport: &impl ZellijTransport,
    session: &ZellijSession,
    pane_id: &str,
) -> Option<ZellijPane> {
    transport
        .list_panes(session)
        .into_iter()
        .find(|pane| !pane.is_plugin && pane.pane_id() == pane_id)
}

impl<T: ZellijTransport> AgentHost for ZellijHost<T> {
    fn name(&self) -> &'static str {
        "zellij"
    }

    fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget> {
        let self_pane = self.self_pane_id();
        let mut ranked = Vec::new();
        for session in self.transport.sessions() {
            for pane in self.transport.list_panes(&session) {
                if session == ZellijSession::Current
                    && self_pane.as_deref() == Some(pane.pane_id().as_str())
                {
                    continue;
                }
                if !cwd_in_review_roots(&pane.cwd, review_roots) {
                    continue;
                }
                if let Some((updated_ms, is_focused, target)) = to_target(&session, pane) {
                    ranked.push(((updated_ms, is_focused), target));
                }
            }
        }
        ranked.sort_by_key(|item| Reverse(item.0));
        ranked.into_iter().map(|(_, target)| target).collect()
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if target_hint.contains(TARGET_ID_SEP) {
            let (session, raw_pane_id) = decode_target_id(target_hint);
            let pane_id = normalize_pane_id(raw_pane_id)?;
            let pane = find_pane(&self.transport, &session, &pane_id)?;
            return to_target(&session, pane).map(|(_, _, target)| target);
        }
        let wanted_pane_id = normalize_pane_id(target_hint)?;
        for session in self.transport.sessions() {
            if let Some((_, _, target)) = find_pane(&self.transport, &session, &wanted_pane_id)
                .and_then(|pane| to_target(&session, pane))
            {
                return Some(target);
            }
        }
        None
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let (session, raw_pane_id) = decode_target_id(id);
        let pane_id = normalize_pane_id(raw_pane_id)?;
        let pane = find_pane(&self.transport, &session, &pane_id)?;
        running_agent(&pane).map(|(_, status)| status)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let (session, raw_pane_id) = decode_target_id(id);
        let pane_id = normalize_pane_id(raw_pane_id)
            .ok_or_else(|| format!("invalid zellij pane id: {raw_pane_id}"))?;
        self.transport.send_text(&session, &pane_id, message)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::review::agent::AgentLink;

    struct FakeTransport {
        sessions: Vec<ZellijSession>,
        panes: Mutex<HashMap<String, Vec<ZellijPane>>>,
        sent: Mutex<Vec<(String, String, String)>>,
    }

    impl FakeTransport {
        fn current(panes: Vec<ZellijPane>) -> Self {
            Self {
                sessions: vec![ZellijSession::Current],
                panes: Mutex::new(HashMap::from([(String::new(), panes)])),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn key(session: &ZellijSession) -> String {
            match session {
                ZellijSession::Current => String::new(),
                ZellijSession::Named(name) => name.clone(),
            }
        }
    }

    impl ZellijTransport for FakeTransport {
        fn sessions(&self) -> Vec<ZellijSession> {
            self.sessions.clone()
        }

        fn list_panes(&self, session: &ZellijSession) -> Vec<ZellijPane> {
            self.panes
                .lock()
                .unwrap()
                .get(&Self::key(session))
                .cloned()
                .unwrap_or_default()
        }

        fn send_text(
            &self,
            session: &ZellijSession,
            pane_id: &str,
            message: &str,
        ) -> Result<(), String> {
            self.sent.lock().unwrap().push((
                Self::key(session),
                pane_id.to_string(),
                message.to_string(),
            ));
            Ok(())
        }
    }

    fn make_pane(id: u64, tab_name: &str, cwd: &str, command: &str) -> ZellijPane {
        ZellijPane {
            id,
            is_plugin: false,
            is_focused: false,
            exited: false,
            tab_name: tab_name.to_string(),
            title: format!("Pane #{id}"),
            cwd: PathBuf::from(cwd),
            command: command.to_string(),
            program_status: Vec::new(),
        }
    }

    #[test]
    fn test_lists_orders_and_filters_zellij_panes_with_hybrid_status_and_cmdline_fallback() {
        let mut osc_pi = make_pane(1, "api", "/work/api", "/usr/bin/node /usr/local/bin/pi");
        osc_pi.program_status.push(ZellijProgramStatus {
            app: "pi".to_string(),
            state: "Working".to_string(),
            updated_ms: 500,
        });

        let mut cmdline_codex = make_pane(2, "dev", "/work", "/opt/homebrew/bin/codex");
        cmdline_codex.is_focused = true;

        let mut stale_shell = make_pane(3, "shell", "/work", "/bin/zsh -l");
        stale_shell.program_status.push(ZellijProgramStatus {
            app: "pi".to_string(),
            state: "Idle".to_string(),
            updated_ms: 999,
        });

        let mut plugin = make_pane(4, "Tab #1", "/work", "tab-bar");
        plugin.is_plugin = true;

        let mut exited = make_pane(5, "old", "/work", "claude");
        exited.exited = true;

        let self_pane = make_pane(0, "review", "/work", "claude");
        let elsewhere = make_pane(6, "other", "/other", "claude");

        let host = Arc::new(ZellijHost::with_transport(
            FakeTransport::current(vec![
                self_pane,
                cmdline_codex,
                osc_pi,
                stale_shell,
                plugin,
                exited,
                elsewhere,
            ]),
            Some("0".to_string()),
        ));
        let roots = vec![PathBuf::from("/work/api"), PathBuf::from("/work")];

        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots);

        assert_eq!(link.host_name(), "zellij");
        assert_eq!(link.attached_id(), Some("terminal_1"));
        assert_eq!(link.label(), "pi working");
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["terminal_1", "terminal_2"]);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "pi · api · working · /work/api"
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "codex · dev · /work"
        );
    }

    #[test]
    fn test_find_by_bare_or_prefixed_id_blocked_guard_and_shell_exit_guard() {
        let mut agent = make_pane(2, "Tab #1", "/work", "/usr/bin/node /usr/local/bin/pi");
        agent.program_status.push(ZellijProgramStatus {
            app: "pi".to_string(),
            state: "Blocked".to_string(),
            updated_ms: 200,
        });
        let host = Arc::new(ZellijHost::with_transport(
            FakeTransport::current(vec![agent]),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        // Both bare ZELLIJ_PANE_ID ("2") and prefixed ("terminal_2") resolve to "terminal_2".
        assert_eq!(
            host.find_agent("terminal_2").map(|target| target.id),
            Some("terminal_2".to_string())
        );
        link.attach(Some("2"), &[PathBuf::from("/work")]);
        assert_eq!(link.attached_id(), Some("terminal_2"));
        assert_eq!(link.label(), "pi blocked");
        assert_eq!(
            link.send_comments("you: check?").unwrap_err(),
            "pi is waiting for you"
        );
        assert!(host.transport.sent.lock().unwrap().is_empty());

        // Transition to Idle -> delivers via terminal_2.
        host.transport.panes.lock().unwrap().get_mut("").unwrap()[0].program_status[0].state =
            "Idle".to_string();
        assert_eq!(link.send_comments("you: check?"), Ok(()));
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);
        assert_eq!(host.transport.sent.lock().unwrap()[0].1, "terminal_2");

        // Agent exits back to zsh while stale program_status remains -> detaches without sending.
        host.transport.panes.lock().unwrap().get_mut("").unwrap()[0].command = "zsh".to_string();
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);

        // Named external sessions skip non-agent panes with the same ID, encode
        // `<session>\x1fterminal_<id>`, and route prompts back to the matching session.
        let named_transport = FakeTransport {
            sessions: vec![
                ZellijSession::Named("idle-shell".to_string()),
                ZellijSession::Named("work".to_string()),
            ],
            panes: Mutex::new(HashMap::from([
                (
                    "idle-shell".to_string(),
                    vec![make_pane(7, "main", "/work", "/bin/zsh")],
                ),
                (
                    "work".to_string(),
                    vec![make_pane(7, "backend", "/work", "claude --resume")],
                ),
            ])),
            sent: Mutex::new(Vec::new()),
        };
        let named_host = Arc::new(ZellijHost::with_transport(named_transport, None));
        let mut named_link = AgentLink::new(named_host.clone(), PathBuf::from("/work"));
        named_link.attach(Some("terminal_7"), &[PathBuf::from("/work")]);
        assert_eq!(
            named_link.known_candidates()[0].picker_label(),
            "claude-code · work / backend · /work"
        );
        assert_eq!(named_link.send_comments("you: hi"), Ok(()));
        let sent = named_host.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].0.as_str(), sent[0].1.as_str()),
            ("work", "terminal_7")
        );
    }

    #[test]
    fn test_parses_live_zellij_sessions_and_json_fixtures() {
        let sessions_output = "\
alpha [Created 1s ago] 
beta [Created 0s ago] (EXITED - attach to resurrect)
my work [Created 12m ago] (current)
";
        assert_eq!(
            parse_sessions(sessions_output),
            vec![
                ZellijSession::Named("alpha".to_string()),
                ZellijSession::Named("my work".to_string()),
            ]
        );

        let panes_json = serde_json::json!([
            {
                "id": 2,
                "is_plugin": true,
                "is_focused": false,
                "is_fullscreen": false,
                "is_floating": false,
                "exited": false,
                "tab_name": "Tab #1",
                "title": "tab-bar",
                "pane_cwd": null,
                "pane_command": null,
                "terminal_command": null,
                "program_status": []
            },
            {
                "id": 1,
                "is_plugin": false,
                "is_focused": true,
                "is_fullscreen": false,
                "is_floating": false,
                "exited": false,
                "tab_name": "Tab #1",
                "title": "Pane #2",
                "pane_cwd": "/work/lumiere",
                "pane_command": "/home/u/.local/bin/node /home/u/bin/pi",
                "terminal_command": null,
                "program_status": [
                    {
                        "id": null,
                        "state": "Working",
                        "kind": null,
                        "progress": null,
                        "app": "cargo",
                        "title": null,
                        "msg": null,
                        "updated_ms": 1796247599999u64
                    },
                    {
                        "id": null,
                        "state": "Blocked",
                        "kind": "Permission",
                        "progress": null,
                        "app": "pi",
                        "title": null,
                        "msg": null,
                        "updated_ms": 1796247585734u64
                    }
                ]
            }
        ]);
        let panes = panes_from(&panes_json);
        assert_eq!(panes.len(), 2);
        assert!(running_agent(&panes[0]).is_none());
        let (updated_ms, status) = running_agent(&panes[1]).expect("live agent");
        assert_eq!(updated_ms, 1796247585734u64);
        assert_eq!(
            (status.app.as_str(), status.state),
            ("pi", AgentState::Blocked)
        );
        assert_eq!(panes[1].cwd, PathBuf::from("/work/lumiere"));
    }
}
