//! Zellij multiplexer implementation of `AgentHost` using `zellij action` CLI,
//! OSC 7501 `program_status` records (Zellij 0.46+), and foreground `pane_command` inspection.

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use super::process::{agent_from_cmdline, is_interactive_shell};
use super::{
    any_env_set, join_location, json_str, match_osc_record, rank_targets, run_cli_json,
    run_cli_text, AgentHost, AgentStatus, AgentTarget, EnvOverride, OscOwnership, ReviewScope,
    SessionScope, TARGET_ID_SEP,
};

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
    fn sessions(&self) -> Vec<SessionScope>;
    fn list_panes(&self, session: &SessionScope) -> Vec<ZellijPane>;
    fn send_text(&self, session: &SessionScope, pane_id: &str, message: &str)
        -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub(super) struct ZellijCli;

impl ZellijCli {
    fn command(session: &SessionScope, args: &[&str]) -> Command {
        let mut command = Command::new("zellij");
        if let Some(name) = session.as_named() {
            command.args(["--session", name]);
        }
        command.args(args);
        command
    }

    fn run(session: &SessionScope, args: &[&str], fallback_error: &str) -> Result<String, String> {
        let mut command = Self::command(session, args);
        run_cli_text(&mut command, "zellij", None, fallback_error)
    }
}

impl ZellijTransport for ZellijCli {
    fn sessions(&self) -> Vec<SessionScope> {
        if any_env_set(&["ZELLIJ", "ZELLIJ_SESSION_NAME"]) {
            return vec![SessionScope::Current];
        }
        let Ok(stdout) = Self::run(
            &SessionScope::Current,
            &["list-sessions", "--no-formatting"],
            "",
        ) else {
            return Vec::new();
        };
        parse_sessions(&stdout)
    }

    fn list_panes(&self, session: &SessionScope) -> Vec<ZellijPane> {
        let mut command = Self::command(session, &["action", "list-panes", "--all", "--json"]);
        run_cli_json(&mut command, "zellij")
            .map(|value| panes_from(&value))
            .unwrap_or_default()
    }

    fn send_text(
        &self,
        session: &SessionScope,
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

fn parse_sessions(output: &str) -> Vec<SessionScope> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.contains("(EXITED") {
                return None;
            }
            let name = trimmed.split(" [Created").next().unwrap_or(trimmed).trim();
            (!name.is_empty()).then(|| SessionScope::Named(name.to_string()))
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

/// Resolves a running agent from OSC 7501 `program_status` (when not back in an interactive shell)
/// or falls back to foreground `pane_command` inspection with `AgentState::Unknown`.
fn running_agent(pane: &ZellijPane) -> Option<(u64, AgentStatus)> {
    if pane.is_plugin || pane.exited {
        return None;
    }

    let cmdline_agent = agent_from_cmdline(&pane.command);
    let has_non_shell_cmd = !pane.command.trim().is_empty() && !is_interactive_shell(&pane.command);
    if cmdline_agent.is_some() || has_non_shell_cmd {
        let ownership = cmdline_agent.map_or(
            OscOwnership::NonShellForeground,
            OscOwnership::ForegroundAgent,
        );
        let best_status = pane
            .program_status
            .iter()
            .filter_map(|entry| {
                let status = match_osc_record(&entry.app, &entry.state, ownership)?;
                Some((entry.updated_ms, status))
            })
            .max_by_key(|(updated_ms, status)| (*updated_ms, status.state.urgency()));
        if best_status.is_some() {
            return best_status;
        }
    }

    let agent = cmdline_agent?;
    Some((0, AgentStatus::unknown_known(agent)))
}

fn location_for(session: &SessionScope, pane: &ZellijPane) -> String {
    let session_label = session.as_named().unwrap_or_default();
    let pane_label = if !pane.tab_name.is_empty() {
        pane.tab_name.as_str()
    } else {
        pane.title.as_str()
    };
    join_location(&[session_label, pane_label], &pane.pane_id())
}

fn to_target(session: &SessionScope, pane: ZellijPane) -> Option<(u64, bool, AgentTarget)> {
    let (updated_ms, status) = running_agent(&pane)?;
    let pane_id = pane.pane_id();
    let id = session.encode(&pane_id);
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

pub(super) struct ZellijHost<T = ZellijCli> {
    transport: T,
    current_pane_id: EnvOverride,
}

impl ZellijHost<ZellijCli> {
    pub(super) fn new() -> Self {
        Self {
            transport: ZellijCli,
            current_pane_id: EnvOverride::Env("ZELLIJ_PANE_ID"),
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
            current_pane_id: EnvOverride::Fixed(current_pane_id),
        }
    }

    fn self_pane_id(&self) -> Option<String> {
        self.current_pane_id
            .resolve()
            .and_then(|raw| normalize_pane_id(&raw))
    }
}

fn find_pane(
    transport: &impl ZellijTransport,
    session: &SessionScope,
    pane_id: &str,
) -> Option<ZellijPane> {
    transport
        .list_panes(session)
        .into_iter()
        .find(|pane| !pane.is_plugin && pane.pane_id() == pane_id)
}

impl<T: ZellijTransport> AgentHost for ZellijHost<T> {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        "zellij"
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let self_pane = self.self_pane_id();
        let mut ranked = Vec::new();
        for session in self.transport.sessions() {
            for pane in self.transport.list_panes(&session) {
                if session == SessionScope::Current
                    && self_pane.as_deref() == Some(pane.pane_id().as_str())
                {
                    continue;
                }
                let Some(scope_match) = scope.match_cwd(&pane.cwd) else {
                    continue;
                };
                if let Some((updated_ms, is_focused, target)) = to_target(&session, pane) {
                    ranked.push(((scope_match, updated_ms, is_focused), target));
                }
            }
        }
        rank_targets(ranked)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if target_hint.contains(TARGET_ID_SEP) {
            let (session, raw_pane_id) = SessionScope::decode(target_hint);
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
        let (session, raw_pane_id) = SessionScope::decode(id);
        let pane_id = normalize_pane_id(raw_pane_id)?;
        let pane = find_pane(&self.transport, &session, &pane_id)?;
        running_agent(&pane).map(|(_, status)| status)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let (session, raw_pane_id) = SessionScope::decode(id);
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
    use crate::review::agent::{AgentLink, AgentState};

    struct FakeTransport {
        sessions: Vec<SessionScope>,
        panes: Mutex<HashMap<String, Vec<ZellijPane>>>,
        sent: Mutex<Vec<(String, String, String)>>,
    }

    impl FakeTransport {
        fn current(panes: Vec<ZellijPane>) -> Self {
            Self {
                sessions: vec![SessionScope::Current],
                panes: Mutex::new(HashMap::from([(String::new(), panes)])),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn key(session: &SessionScope) -> &str {
            session.as_named().unwrap_or_default()
        }
    }

    impl ZellijTransport for FakeTransport {
        fn sessions(&self) -> Vec<SessionScope> {
            self.sessions.clone()
        }

        fn list_panes(&self, session: &SessionScope) -> Vec<ZellijPane> {
            self.panes
                .lock()
                .unwrap()
                .get(Self::key(session))
                .cloned()
                .unwrap_or_default()
        }

        fn send_text(
            &self,
            session: &SessionScope,
            pane_id: &str,
            message: &str,
        ) -> Result<(), String> {
            self.sent.lock().unwrap().push((
                Self::key(session).to_string(),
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
        let roots = ReviewScope::direct(vec![PathBuf::from("/work/api"), PathBuf::from("/work")]);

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
        link.attach(
            Some("2"),
            &ReviewScope::direct(vec![PathBuf::from("/work")]),
        );
        assert_eq!(link.attached_id(), Some("terminal_2"));
        assert_eq!(link.label(), "pi blocked");
        assert_eq!(
            link.send_comments("you: check?", false).unwrap_err(),
            "pi is waiting for you"
        );
        assert!(host.transport.sent.lock().unwrap().is_empty());

        // Transition to Idle -> delivers via terminal_2.
        host.transport.panes.lock().unwrap().get_mut("").unwrap()[0].program_status[0].state =
            "Idle".to_string();
        assert_eq!(link.send_comments("you: check?", false), Ok(()));
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);
        assert_eq!(host.transport.sent.lock().unwrap()[0].1, "terminal_2");

        // Agent exits back to zsh while stale program_status remains -> detaches without sending.
        host.transport.panes.lock().unwrap().get_mut("").unwrap()[0].command = "zsh".to_string();
        assert_eq!(
            link.send_comments("you: more?", false).unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);

        // Named external sessions skip non-agent panes with the same ID, encode
        // `<session>\x1fterminal_<id>`, and route prompts back to the matching session.
        let named_transport = FakeTransport {
            sessions: vec![
                SessionScope::Named("idle-shell".to_string()),
                SessionScope::Named("work".to_string()),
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
        named_link.attach(
            Some("terminal_7"),
            &ReviewScope::direct(vec![PathBuf::from("/work")]),
        );
        assert_eq!(
            named_link.known_candidates()[0].picker_label(),
            "claude · work / backend · /work"
        );
        assert_eq!(named_link.send_comments("you: hi", false), Ok(()));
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
                SessionScope::Named("alpha".to_string()),
                SessionScope::Named("my work".to_string()),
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

        // Unified OSC-7501 guards: cross-agent stale record does not contaminate codex,
        // and lingering `done` does not hijack a non-agent foreground process (`vim`).
        let mut codex_with_stale_pi = make_pane(9, "dev", "/work", "codex");
        codex_with_stale_pi
            .program_status
            .push(ZellijProgramStatus {
                app: "pi".to_string(),
                state: "Blocked".to_string(),
                updated_ms: 999,
            });
        assert_eq!(
            running_agent(&codex_with_stale_pi),
            Some((0, AgentStatus::new("codex", AgentState::Unknown)))
        );

        let mut vim_with_stale_done = make_pane(10, "dev", "/work", "vim src/main.rs");
        vim_with_stale_done
            .program_status
            .push(ZellijProgramStatus {
                app: "pi".to_string(),
                state: "Done".to_string(),
                updated_ms: 999,
            });
        assert_eq!(running_agent(&vim_with_stale_done), None);
    }
}
