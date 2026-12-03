//! Kitty implementation of `AgentHost` using `kitty @ --to <KITTY_LISTEN_ON>` remote control,
//! hybrid OSC 7501 `program_status` + native `foreground_processes[].cmdline` detection,
//! and bracketed-paste delivery via `send-text --stdin`.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

use super::process::{agent_from_argv, canonical_agent_name, is_interactive_shell};
use super::{
    bracketed_paste, cwd_in_review_roots, is_known_agent, json_error_message, json_str,
    run_cli_output, AgentHost, AgentState, AgentStatus, AgentTarget, CLI_TIMEOUT,
};

#[derive(Clone, Debug)]
struct KittyForegroundProcess {
    cmdline: Vec<String>,
    cwd: PathBuf,
}

#[derive(Clone, Debug)]
struct KittyProgramStatus {
    app: String,
    state: String,
}

#[derive(Clone, Debug)]
struct KittyWindow {
    id: u64,
    title: String,
    tab_title: String,
    cwd: PathBuf,
    is_self: bool,
    is_focused: bool,
    is_active: bool,
    tab_focused: bool,
    tab_active: bool,
    os_window_focused: bool,
    os_window_active: bool,
    at_prompt: bool,
    last_focused_at_ms: u64,
    foreground_processes: Vec<KittyForegroundProcess>,
    program_status: Vec<KittyProgramStatus>,
}

trait KittyTransport: Send + Sync {
    fn list_windows(&self, match_expr: Option<&str>) -> Vec<KittyWindow>;
    fn send_text(&self, window_id: u64, payload: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub struct KittyCli;

impl KittyCli {
    fn listen_on() -> Option<String> {
        std::env::var("KITTY_LISTEN_ON")
            .ok()
            .filter(|value| !value.is_empty())
    }

    fn run(listen_on: &str, args: &[&str], stdin_data: Option<&str>) -> Result<Output, String> {
        let mut command = Command::new("kitty");
        command.args(["@", "--to", listen_on]);
        command.args(args);
        run_cli_output(&mut command, "kitty", stdin_data, CLI_TIMEOUT)
    }
}

impl KittyTransport for KittyCli {
    fn list_windows(&self, match_expr: Option<&str>) -> Vec<KittyWindow> {
        let Some(listen_on) = Self::listen_on() else {
            return Vec::new();
        };
        let args: Vec<&str> = match match_expr {
            Some(expr) => vec!["ls", "--match", expr],
            None => vec!["ls"],
        };
        let Ok(output) = Self::run(&listen_on, &args, None) else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) else {
            return Vec::new();
        };
        windows_from_json(&value)
    }

    fn send_text(&self, window_id: u64, payload: &str) -> Result<(), String> {
        let Some(listen_on) = Self::listen_on() else {
            return Err(
                "KITTY_LISTEN_ON is not set (enable listen_on and allow_remote_control in kitty.conf)"
                    .to_string(),
            );
        };
        let match_expr = format!("id:{window_id}");
        let output = Self::run(
            &listen_on,
            &["send-text", "--match", &match_expr, "--stdin"],
            Some(payload),
        )?;
        if output.status.success() {
            Ok(())
        } else {
            Err(json_error_message(
                &output.stderr,
                "kitty @ send-text failed",
            ))
        }
    }
}

fn parse_window_id(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let numeric = trimmed.strip_prefix("id:").unwrap_or(trimmed);
    numeric.parse::<u64>().ok().filter(|id| *id > 0)
}

fn parse_foreground_processes(value: &Value) -> Vec<KittyForegroundProcess> {
    value["foreground_processes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let cmdline = entry["cmdline"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|arg| arg.as_str().map(str::to_string))
                .collect();
            let cwd = PathBuf::from(json_str(entry, "cwd"));
            KittyForegroundProcess { cmdline, cwd }
        })
        .collect()
}

fn parse_program_status(value: &Value) -> Vec<KittyProgramStatus> {
    value["program_status"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| KittyProgramStatus {
            app: json_str(entry, "app"),
            state: json_str(entry, "state"),
        })
        .collect()
}

fn windows_from_json(value: &Value) -> Vec<KittyWindow> {
    let mut windows = Vec::new();
    for os_window in value.as_array().into_iter().flatten() {
        let os_window_focused = os_window["is_focused"].as_bool().unwrap_or(false);
        let os_window_active = os_window["is_active"].as_bool().unwrap_or(false);

        for tab in os_window["tabs"].as_array().into_iter().flatten() {
            let tab_title = json_str(tab, "title");
            let tab_focused = tab["is_focused"].as_bool().unwrap_or(false);
            let tab_active = tab["is_active"].as_bool().unwrap_or(false);

            for window in tab["windows"].as_array().into_iter().flatten() {
                let Some(id) = window["id"].as_u64().filter(|id| *id > 0) else {
                    continue;
                };
                let last_focused_at_ms = window["last_focused_at"]
                    .as_f64()
                    .filter(|ts| ts.is_finite() && *ts > 0.0)
                    .map(|ts| (ts * 1000.0) as u64)
                    .unwrap_or(0);

                windows.push(KittyWindow {
                    id,
                    title: json_str(window, "title"),
                    tab_title: tab_title.clone(),
                    cwd: PathBuf::from(json_str(window, "cwd")),
                    is_self: window["is_self"].as_bool().unwrap_or(false),
                    is_focused: window["is_focused"].as_bool().unwrap_or(false),
                    is_active: window["is_active"].as_bool().unwrap_or(false),
                    tab_focused,
                    tab_active,
                    os_window_focused,
                    os_window_active,
                    at_prompt: window["at_prompt"].as_bool().unwrap_or(false),
                    last_focused_at_ms,
                    foreground_processes: parse_foreground_processes(window),
                    program_status: parse_program_status(window),
                });
            }
        }
    }
    windows
}

fn foreground_agent(window: &KittyWindow) -> Option<(&'static str, Option<&Path>)> {
    window.foreground_processes.iter().find_map(|proc| {
        let argv: Vec<&str> = proc.cmdline.iter().map(String::as_str).collect();
        let app = agent_from_argv(&argv)?;
        let cwd = (!proc.cwd.as_os_str().is_empty()).then_some(proc.cwd.as_path());
        Some((app, cwd))
    })
}

fn has_non_shell_foreground_process(window: &KittyWindow) -> bool {
    window.foreground_processes.iter().any(|proc| {
        proc.cmdline
            .first()
            .is_some_and(|cmd| !cmd.trim().is_empty() && !is_interactive_shell(cmd))
    })
}

fn status_urgency(state: &AgentState) -> u8 {
    match state {
        AgentState::Blocked => 4,
        AgentState::Error => 3,
        AgentState::Done => 2,
        AgentState::Working => 1,
        AgentState::Idle | AgentState::Other(_) | AgentState::Unknown => 0,
    }
}

fn best_program_status(window: &KittyWindow, fg_app: Option<&'static str>) -> Option<AgentStatus> {
    window
        .program_status
        .iter()
        .enumerate()
        .filter_map(|(index, record)| {
            let raw_app = record.app.trim();
            let state = AgentState::parse(&record.state.trim().to_ascii_lowercase());
            let resolved_app = match fg_app {
                Some(fg_name) => {
                    if raw_app.is_empty() {
                        fg_name
                    } else if canonical_agent_name(raw_app) == Some(fg_name) {
                        raw_app
                    } else {
                        return None;
                    }
                }
                None => {
                    // Kitty retains `done` / `error` OSC 7501 records until the user views the
                    // window, so filter unseen terminal states before ranking when no foreground
                    // process directly names an agent.
                    if raw_app.is_empty()
                        || !is_known_agent(raw_app)
                        || matches!(
                            state,
                            AgentState::Done | AgentState::Error | AgentState::Unknown
                        )
                    {
                        return None;
                    }
                    raw_app
                }
            };
            Some(((status_urgency(&state), index), resolved_app, state))
        })
        .max_by_key(|(rank, _, _)| *rank)
        .map(|(_, app, state)| AgentStatus {
            app: app.to_string(),
            state,
            updated_at: String::new(),
        })
}

fn running_agent(window: &KittyWindow) -> Option<AgentStatus> {
    let fg_app = foreground_agent(window).map(|(app, _)| app);
    if !window.at_prompt && (fg_app.is_some() || has_non_shell_foreground_process(window)) {
        if let Some(status) = best_program_status(window, fg_app) {
            return Some(status);
        }
    }
    let app = fg_app?;
    Some(AgentStatus {
        app: app.to_string(),
        state: AgentState::Unknown,
        updated_at: String::new(),
    })
}

fn effective_cwd(window: &KittyWindow) -> PathBuf {
    if let Some((_, Some(cwd))) = foreground_agent(window) {
        return cwd.to_path_buf();
    }
    if let Some(proc) = window
        .foreground_processes
        .iter()
        .find(|proc| !proc.cwd.as_os_str().is_empty())
    {
        return proc.cwd.clone();
    }
    window.cwd.clone()
}

fn location_for(window: &KittyWindow) -> String {
    let fallback = format!("window:{}", window.id);
    let primary = if !window.tab_title.is_empty() {
        window.tab_title.as_str()
    } else {
        fallback.as_str()
    };
    if !window.title.is_empty() && window.title != primary {
        format!("{primary} / {}", window.title)
    } else {
        primary.to_string()
    }
}

fn to_target(window: KittyWindow, cwd: PathBuf) -> Option<AgentTarget> {
    let status = running_agent(&window)?;
    let location = location_for(&window);
    Some(AgentTarget {
        id: window.id.to_string(),
        location,
        cwd,
        status,
    })
}

pub struct KittyHost<T = KittyCli> {
    transport: T,
    current_window_id: Option<Option<u64>>,
}

impl KittyHost<KittyCli> {
    pub fn new() -> Self {
        Self {
            transport: KittyCli,
            current_window_id: None,
        }
    }
}

impl Default for KittyHost<KittyCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> KittyHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_window_id: Option<u64>) -> Self {
        Self {
            transport,
            current_window_id: Some(current_window_id),
        }
    }

    fn self_window_id(&self) -> Option<u64> {
        match &self.current_window_id {
            Some(configured) => *configured,
            None => std::env::var("KITTY_WINDOW_ID")
                .ok()
                .and_then(|value| parse_window_id(&value)),
        }
    }
}

impl<T: KittyTransport> AgentHost for KittyHost<T> {
    fn name(&self) -> &'static str {
        "kitty"
    }

    fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget> {
        let self_id = self.self_window_id();
        let mut ranked = Vec::new();
        for window in self.transport.list_windows(None) {
            if window.is_self || self_id == Some(window.id) {
                continue;
            }
            let cwd = effective_cwd(&window);
            if !cwd_in_review_roots(&cwd, review_roots) {
                continue;
            }
            let rank = (
                window.os_window_focused || window.os_window_active,
                window.tab_focused || window.tab_active,
                window.is_focused,
                window.is_active,
                window.last_focused_at_ms,
            );
            if let Some(target) = to_target(window, cwd) {
                ranked.push((rank, target));
            }
        }
        ranked.sort_by_key(|item| Reverse(item.0));
        ranked.into_iter().map(|(_, target)| target).collect()
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let window_id = parse_window_id(target_hint)?;
        let match_expr = format!("id:{window_id}");
        self.transport
            .list_windows(Some(&match_expr))
            .into_iter()
            .find(|window| window.id == window_id)
            .and_then(|window| {
                let cwd = effective_cwd(&window);
                to_target(window, cwd)
            })
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let window_id = parse_window_id(id)?;
        let match_expr = format!("id:{window_id}");
        self.transport
            .list_windows(Some(&match_expr))
            .into_iter()
            .find(|window| window.id == window_id)
            .and_then(|window| running_agent(&window))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let window_id =
            parse_window_id(id).ok_or_else(|| format!("invalid kitty window id: {id}"))?;
        // Wrap once ourselves instead of passing `--bracketed-paste=enable`, because
        // kitty chunks `--stdin` every 1024 bytes and wraps each chunk independently.
        self.transport
            .send_text(window_id, &bracketed_paste(message))?;
        self.transport.send_text(window_id, "\r")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::review::agent::AgentLink;

    struct FakeTransport {
        windows: Mutex<Vec<KittyWindow>>,
        sent: Mutex<Vec<(u64, String)>>,
        match_queries: Mutex<Vec<Option<String>>>,
    }

    impl FakeTransport {
        fn with(windows: Vec<KittyWindow>) -> Self {
            Self {
                windows: Mutex::new(windows),
                sent: Mutex::new(Vec::new()),
                match_queries: Mutex::new(Vec::new()),
            }
        }
    }

    impl KittyTransport for FakeTransport {
        fn list_windows(&self, match_expr: Option<&str>) -> Vec<KittyWindow> {
            self.match_queries
                .lock()
                .unwrap()
                .push(match_expr.map(str::to_string));
            let all = self.windows.lock().unwrap().clone();
            match match_expr.and_then(parse_window_id) {
                Some(id) => all.into_iter().filter(|win| win.id == id).collect(),
                None => all,
            }
        }

        fn send_text(&self, window_id: u64, payload: &str) -> Result<(), String> {
            self.sent
                .lock()
                .unwrap()
                .push((window_id, payload.to_string()));
            Ok(())
        }
    }

    #[test]
    fn test_parses_kitty_ls_ranks_active_tab_first_and_uses_foreground_cwd() {
        let ls_json = serde_json::json!([
            {
                "id": 1,
                "is_active": true,
                "is_focused": true,
                "tabs": [
                    {
                        "id": 10,
                        "title": "lumiere",
                        "is_active": true,
                        "is_focused": true,
                        "windows": [
                            {
                                "id": 1,
                                "title": "lumiere",
                                "cwd": "/work",
                                "is_self": true,
                                "is_active": true,
                                "is_focused": true,
                                "at_prompt": false,
                                "last_focused_at": 1700000010.0,
                                "foreground_processes": [
                                    {"pid": 100, "cwd": "/work", "cmdline": ["lumiere", "diff"]}
                                ],
                                "program_status": []
                            },
                            {
                                "id": 2,
                                "title": "pi",
                                "cwd": "/home/user",
                                "is_self": false,
                                "is_active": false,
                                "is_focused": false,
                                "at_prompt": false,
                                "last_focused_at": 1700000005.0,
                                "foreground_processes": [
                                    {"pid": 200, "cwd": "/work", "cmdline": ["node", "/usr/local/bin/pi"]}
                                ],
                                "program_status": [
                                    {"id": "", "state": "idle", "app": "pi"},
                                    {"id": "sub", "state": "working", "app": "pi"}
                                ]
                            },
                            {
                                "id": 3,
                                "title": "zsh",
                                "cwd": "/work",
                                "is_self": false,
                                "is_active": false,
                                "is_focused": false,
                                "at_prompt": true,
                                "last_focused_at": 1700000009.0,
                                "foreground_processes": [
                                    {"pid": 300, "cwd": "/work", "cmdline": ["-zsh"]}
                                ],
                                "program_status": [
                                    {"id": "", "state": "done", "app": "pi"}
                                ]
                            }
                        ]
                    },
                    {
                        "id": 11,
                        "title": "api",
                        "is_active": false,
                        "is_focused": false,
                        "windows": [
                            {
                                "id": 4,
                                "title": "codex",
                                "cwd": "/work/api",
                                "is_self": false,
                                "is_active": true,
                                "is_focused": false,
                                "at_prompt": false,
                                "last_focused_at": 1700000020.0,
                                "foreground_processes": [
                                    {"pid": 400, "cwd": "/work/api", "cmdline": ["/opt/homebrew/bin/codex"]}
                                ]
                            }
                        ]
                    },
                    {
                        "id": 12,
                        "title": "other",
                        "is_active": false,
                        "is_focused": false,
                        "windows": [
                            {
                                "id": 5,
                                "title": "claude",
                                "cwd": "/elsewhere",
                                "is_self": false,
                                "is_active": true,
                                "is_focused": false,
                                "at_prompt": false,
                                "last_focused_at": 1700000030.0,
                                "foreground_processes": [
                                    {"pid": 500, "cwd": "/elsewhere", "cmdline": ["claude"]}
                                ]
                            }
                        ]
                    }
                ]
            }
        ]);

        let windows = windows_from_json(&ls_json);
        let host = Arc::new(KittyHost::with_transport(
            FakeTransport::with(windows),
            Some(1),
        ));
        let roots = vec![PathBuf::from("/work/api"), PathBuf::from("/work")];

        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots);

        assert_eq!(link.host_name(), "kitty");
        // Sibling agent in the active tab outranks a more-recently-focused agent in a background tab,
        // uses foreground process CWD over the window's stale initial CWD, and picks the most urgent
        // OSC 7501 program_status record (`working` over `idle`).
        assert_eq!(link.attached_id(), Some("2"));
        assert_eq!(link.label(), "pi working");

        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["2", "4"]);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "pi · lumiere / pi · working · /work"
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "codex · api / codex · /work/api"
        );
    }

    #[test]
    fn test_find_by_hint_blocked_guard_bracketed_paste_and_exit_guards() {
        let window = KittyWindow {
            id: 42,
            title: "pi".to_string(),
            tab_title: "lumiere".to_string(),
            cwd: PathBuf::from("/work"),
            is_self: false,
            is_focused: true,
            is_active: true,
            tab_focused: true,
            tab_active: true,
            os_window_focused: true,
            os_window_active: true,
            at_prompt: false,
            last_focused_at_ms: 1_700_000_000_000,
            foreground_processes: vec![KittyForegroundProcess {
                cmdline: vec!["node".to_string(), "/usr/local/bin/pi".to_string()],
                cwd: PathBuf::from("/work"),
            }],
            program_status: vec![KittyProgramStatus {
                app: "pi".to_string(),
                state: "blocked".to_string(),
            }],
        };

        let host = Arc::new(KittyHost::with_transport(
            FakeTransport::with(vec![window]),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        // Accepts `id:42` prefix and normalizes to `"42"`.
        link.attach(Some("id:42"), &[PathBuf::from("/work")]);
        assert_eq!(link.attached_id(), Some("42"));
        assert_eq!(link.label(), "pi blocked");

        // Blocked OSC 7501 status refuses send without typing.
        assert_eq!(
            link.send_comments("you: check?").unwrap_err(),
            "pi is waiting for you"
        );
        assert!(host.transport.sent.lock().unwrap().is_empty());

        // Clear blocked state -> delivers bracketed paste followed by separate Enter (`\r`).
        host.transport.windows.lock().unwrap()[0].program_status[0].state = "idle".to_string();
        assert_eq!(link.send_comments("you: line 1\nline 2"), Ok(()));
        assert_eq!(link.label(), "pi idle");
        let sent = host.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, 42);
        assert!(sent[0].1.starts_with("\x1b[200~"));
        assert!(sent[0].1.ends_with("you: line 1\nline 2\x1b[201~"));
        assert_eq!(sent[1], (42, "\r".to_string()));
        drop(sent);

        // Agent exits with lingering unseen `done` status and user starts vim -> exit guard fires.
        {
            let mut windows = host.transport.windows.lock().unwrap();
            windows[0].foreground_processes = vec![KittyForegroundProcess {
                cmdline: vec!["vim".to_string(), "src/main.rs".to_string()],
                cwd: PathBuf::from("/work"),
            }];
            windows[0].program_status = vec![KittyProgramStatus {
                app: "pi".to_string(),
                state: "done".to_string(),
            }];
        }
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 2);

        // Targeted `--match id:42` was used on find and every refresh.
        assert_eq!(
            *host.transport.match_queries.lock().unwrap(),
            vec![
                Some("id:42".to_string()),
                Some("id:42".to_string()),
                Some("id:42".to_string()),
                Some("id:42".to_string()),
            ]
        );
    }

    #[test]
    fn test_self_window_id_env_excludes_caller_even_when_is_self_is_false() {
        let windows = vec![
            KittyWindow {
                id: 7,
                title: "lumiere".to_string(),
                tab_title: "work".to_string(),
                cwd: PathBuf::from("/work"),
                is_self: false,
                is_focused: true,
                is_active: true,
                tab_focused: true,
                tab_active: true,
                os_window_focused: true,
                os_window_active: true,
                at_prompt: false,
                last_focused_at_ms: 20,
                foreground_processes: vec![KittyForegroundProcess {
                    cmdline: vec!["claude".to_string()],
                    cwd: PathBuf::from("/work"),
                }],
                program_status: Vec::new(),
            },
            KittyWindow {
                id: 8,
                title: "claude".to_string(),
                tab_title: "work".to_string(),
                cwd: PathBuf::from("/work"),
                is_self: false,
                is_focused: false,
                is_active: false,
                tab_focused: true,
                tab_active: true,
                os_window_focused: true,
                os_window_active: true,
                at_prompt: false,
                last_focused_at_ms: 10,
                foreground_processes: vec![KittyForegroundProcess {
                    cmdline: vec!["claude".to_string()],
                    cwd: PathBuf::from("/work"),
                }],
                program_status: Vec::new(),
            },
        ];

        let host = KittyHost::with_transport(FakeTransport::with(windows), Some(7));
        let found = host.list_agents(&[PathBuf::from("/work")]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "8");
        assert_eq!(found[0].status.app, "claude-code");
        assert_eq!(found[0].status.state, AgentState::Unknown);
    }

    #[test]
    fn test_program_status_edge_cases_and_multi_window_tie_breaking() {
        let base_window = |id: u64| KittyWindow {
            id,
            title: format!("win-{id}"),
            tab_title: "work".to_string(),
            cwd: PathBuf::from("/work"),
            is_self: false,
            is_focused: false,
            is_active: false,
            tab_focused: true,
            tab_active: true,
            os_window_focused: true,
            os_window_active: true,
            at_prompt: false,
            last_focused_at_ms: 0,
            foreground_processes: Vec::new(),
            program_status: Vec::new(),
        };

        // 1. Cross-agent stale OSC 7501 record from `pi` must not contaminate `codex`.
        let mut codex_with_stale_pi = base_window(10);
        codex_with_stale_pi.foreground_processes = vec![KittyForegroundProcess {
            cmdline: vec!["codex".to_string()],
            cwd: PathBuf::from("/work"),
        }];
        codex_with_stale_pi.program_status = vec![KittyProgramStatus {
            app: "pi".to_string(),
            state: "blocked".to_string(),
        }];
        assert_eq!(
            running_agent(&codex_with_stale_pi),
            Some(AgentStatus {
                app: "codex".to_string(),
                state: AgentState::Unknown,
                updated_at: String::new(),
            })
        );

        // 2. Omitted OSC 7501 `app` still applies to a recognized foreground agent (`blocked` guard).
        let mut omitted_app = base_window(11);
        omitted_app.foreground_processes = vec![KittyForegroundProcess {
            cmdline: vec!["claude".to_string()],
            cwd: PathBuf::from("/work"),
        }];
        omitted_app.program_status = vec![KittyProgramStatus {
            app: String::new(),
            state: "blocked".to_string(),
        }];
        assert_eq!(
            running_agent(&omitted_app),
            Some(AgentStatus {
                app: "claude-code".to_string(),
                state: AgentState::Blocked,
                updated_at: String::new(),
            })
        );

        // 3. Wrapped/SSH agent (`fg == None`) with coexisting live `working` and unseen `done`:
        // `done` must not shadow `working`.
        let mut ssh_agent = base_window(12);
        ssh_agent.foreground_processes = vec![KittyForegroundProcess {
            cmdline: vec!["ssh".to_string(), "devbox".to_string()],
            cwd: PathBuf::from("/work"),
        }];
        ssh_agent.program_status = vec![
            KittyProgramStatus {
                app: "pi".to_string(),
                state: "working".to_string(),
            },
            KittyProgramStatus {
                app: "pi".to_string(),
                state: "done".to_string(),
            },
        ];
        assert_eq!(
            running_agent(&ssh_agent),
            Some(AgentStatus {
                app: "pi".to_string(),
                state: AgentState::Working,
                updated_at: String::new(),
            })
        );

        // 4. Shell exit guard when `at_prompt == false` and an empty `cmdline` accompanies `-zsh`.
        let mut shell_with_empty_proc = base_window(13);
        shell_with_empty_proc.at_prompt = false;
        shell_with_empty_proc.foreground_processes = vec![
            KittyForegroundProcess {
                cmdline: vec!["-zsh".to_string()],
                cwd: PathBuf::from("/work"),
            },
            KittyForegroundProcess {
                cmdline: Vec::new(),
                cwd: PathBuf::new(),
            },
        ];
        shell_with_empty_proc.program_status = vec![KittyProgramStatus {
            app: "pi".to_string(),
            state: "working".to_string(),
        }];
        assert_eq!(running_agent(&shell_with_empty_proc), None);

        // 5. Multi-OS-window ranking and `last_focused_at_ms` tie-breaking inside active tab.
        let mut older_sibling = base_window(20);
        older_sibling.last_focused_at_ms = 1_000;
        older_sibling.foreground_processes = vec![KittyForegroundProcess {
            cmdline: vec!["pi".to_string()],
            cwd: PathBuf::from("/work"),
        }];

        let mut newer_sibling = base_window(21);
        newer_sibling.last_focused_at_ms = 2_000;
        newer_sibling.foreground_processes = vec![KittyForegroundProcess {
            cmdline: vec!["codex".to_string()],
            cwd: PathBuf::from("/work"),
        }];

        let mut other_os_window = base_window(22);
        other_os_window.os_window_focused = false;
        other_os_window.os_window_active = false;
        other_os_window.is_active = true;
        other_os_window.last_focused_at_ms = 9_000;
        other_os_window.foreground_processes = vec![KittyForegroundProcess {
            cmdline: vec!["claude".to_string()],
            cwd: PathBuf::from("/work"),
        }];

        let host = KittyHost::with_transport(
            FakeTransport::with(vec![other_os_window, older_sibling, newer_sibling]),
            None,
        );
        let ids: Vec<String> = host
            .list_agents(&[PathBuf::from("/work")])
            .into_iter()
            .map(|target| target.id)
            .collect();
        assert_eq!(ids, vec!["21", "20", "22"]);
    }
}
