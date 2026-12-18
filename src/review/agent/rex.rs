//! Rex multiplexer implementation of `AgentHost` using `rex` CLI and OSC 7501 status records.

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use super::{
    bracketed_paste, json_str, match_osc_record, rank_targets, run_cli_json, run_cli_text,
    AgentHost, AgentStatus, AgentTarget, EnvOverride, OscOwnership, ReviewScope, SessionScope,
};

const PANES_SCRIPT: &str = r#"
local session = rex.session_id
local blocks
if rex.args.only_block then
  blocks = { { block_id = rex.block_id, creator_name = "com.superlogical.terminal" } }
else
  blocks = (rex.call("session.list_blocks", { session_id = session }) or {}).blocks or {}
end
local panes = {}
for _, block in ipairs(blocks) do
  if block.creator_name == "com.superlogical.terminal" then
    local function ask(method)
      local ok, answer = pcall(rex.call, "block.method",
        { session_id = session, block_id = block.block_id, method = method })
      return ok and answer or nil
    end
    panes[#panes + 1] =
      { session = session, block = block.block_id, process = ask("process"), status = ask("program_status") }
  end
end
return panes
"#;

struct RexSession {
    id: String,
    label: String,
}

struct RexStatusRecord {
    app: String,
    state: String,
    updated_at: String,
    owner_pid: Option<u64>,
}

struct RexPane {
    session: String,
    block: String,
    cwd: PathBuf,
    foreground_pid: Option<u64>,
    statuses: Vec<RexStatusRecord>,
}

trait RexTransport: Send + Sync {
    fn sessions(&self) -> Vec<RexSession>;
    fn terminal_panes(&self, session: &str) -> Vec<RexPane>;
    fn terminal_pane(&self, session: Option<&str>, block: &str) -> Option<RexPane>;
    fn submit_message(&self, session: &str, block: &str, message: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub(super) struct RexCli;

impl RexCli {
    fn command(args: &[&str]) -> Command {
        let mut command = Command::new("rex");
        command
            .args(["--autostart=false", "--timeout", "3s"])
            .args(args);
        command
    }

    fn json(args: &[&str]) -> Option<Value> {
        let mut command = Self::command(args);
        command.arg("--json");
        run_cli_json(&mut command, "rex")
    }

    fn panes_args<'a>(session: Option<&'a str>, only_block: Option<&'a str>) -> Vec<&'a str> {
        let mut args = vec!["do"];
        // Rex 1.0+ no longer sets REX_SESSION; passing a full `block:<uuid>` ID to `-s`
        // resolves its owning session even when REX_BLOCK points at a different session.
        let session_arg =
            session.or_else(|| only_block.filter(|block| block.starts_with("block:")));
        if let Some(session_arg) = session_arg {
            args.extend(["-s", session_arg]);
        }
        if let Some(block) = only_block {
            args.extend(["-b", block, "--args", r#"{"only_block":true}"#]);
        }
        args.extend(["-e", PANES_SCRIPT]);
        args
    }

    fn panes(session: Option<&str>, only_block: Option<&str>) -> Vec<RexPane> {
        let args = Self::panes_args(session, only_block);
        Self::json(&args)
            .map(|panes| panes_from(&panes))
            .unwrap_or_default()
    }

    fn run(args: &[&str], input: Option<&str>) -> Result<(), String> {
        let mut command = Self::command(args);
        run_cli_text(&mut command, "rex", input, "rex failed").map(|_| ())
    }
}

impl RexTransport for RexCli {
    fn sessions(&self) -> Vec<RexSession> {
        let Some(json) = Self::json(&["ls"]) else {
            return Vec::new();
        };
        json["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|session| RexSession {
                id: json_str(session, "session_id"),
                label: json_str(session, "label"),
            })
            .collect()
    }

    fn terminal_panes(&self, session: &str) -> Vec<RexPane> {
        Self::panes(Some(session), None)
    }

    fn terminal_pane(&self, session: Option<&str>, block: &str) -> Option<RexPane> {
        Self::panes(session, Some(block)).into_iter().next()
    }

    fn submit_message(&self, session: &str, block: &str, message: &str) -> Result<(), String> {
        // Bracketed paste delivers newlines as prompt text rather than submitting early.
        let paste = bracketed_paste(message);
        Self::run(&["send", "-s", session, "-b", block], Some(&paste))?;
        Self::run(&["send-key", "-s", session, "-b", block, "enter"], None)
    }
}

fn panes_from(panes: &Value) -> Vec<RexPane> {
    let pane_from = |pane: &Value| {
        let foreground = &pane["process"]["foreground"];
        let first_program = &pane["process"]["child"];
        let cwd = [foreground, first_program]
            .into_iter()
            .map(|program| json_str(program, "cwd"))
            .find(|cwd| !cwd.is_empty())
            .unwrap_or_default();
        let status_from = |record: &Value| RexStatusRecord {
            app: json_str(record, "app"),
            state: json_str(record, "state"),
            updated_at: json_str(record, "updated_at"),
            owner_pid: record["owner"]["pid"].as_u64(),
        };
        let records = pane["status"]["records"].as_array();
        RexPane {
            session: json_str(pane, "session"),
            block: json_str(pane, "block"),
            cwd: PathBuf::from(cwd),
            foreground_pid: foreground["pid"].as_u64(),
            statuses: records.into_iter().flatten().map(status_from).collect(),
        }
    };
    panes
        .as_array()
        .into_iter()
        .flatten()
        .map(pane_from)
        .collect()
}

fn decode_rex_target(id: &str) -> Option<(String, &str)> {
    let (SessionScope::Named(session), block) = SessionScope::decode(id) else {
        return None;
    };
    (!block.is_empty()).then_some((session, block))
}

/// Only statuses reported by the current foreground PID count so exited agents never
/// let comments get pasted into an interactive shell.
fn running_agent(pane: &RexPane) -> Option<(String, AgentStatus)> {
    pane.statuses
        .iter()
        .filter(|status| status.owner_pid.is_some() && status.owner_pid == pane.foreground_pid)
        .filter_map(|record| {
            let status = match_osc_record(
                &record.app,
                &record.state,
                OscOwnership::ConfirmedForegroundProcess,
            )?;
            Some((record.updated_at.clone(), status))
        })
        .max_by(|(a_time, a_status), (b_time, b_status)| {
            a_time
                .cmp(b_time)
                .then_with(|| a_status.state.urgency().cmp(&b_status.state.urgency()))
        })
}

fn to_target(session: &RexSession, pane: RexPane) -> Option<(String, AgentTarget)> {
    let (updated_at, status) = running_agent(&pane)?;
    let session_id = if pane.session.is_empty() {
        session.id.as_str()
    } else {
        pane.session.as_str()
    };
    if session_id.is_empty() {
        return None;
    }
    Some((
        updated_at,
        AgentTarget::live(
            SessionScope::Named(session_id.to_string()).encode(&pane.block),
            session.label.clone(),
            pane.cwd,
            status,
        ),
    ))
}

pub(super) struct RexHost<T = RexCli> {
    transport: T,
    current_session: EnvOverride,
}

impl RexHost<RexCli> {
    pub(super) fn new() -> Self {
        Self {
            transport: RexCli,
            current_session: EnvOverride::Env("REX_SESSION"),
        }
    }
}

impl Default for RexHost<RexCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> RexHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_session: Option<String>) -> Self {
        Self {
            transport,
            current_session: EnvOverride::Fixed(current_session),
        }
    }
}

impl<T: RexTransport> AgentHost for RexHost<T> {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        "rex"
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let mut ranked = Vec::new();
        for session in self.transport.sessions() {
            for pane in self.transport.terminal_panes(&session.id) {
                let Some((updated_at, target)) = to_target(&session, pane) else {
                    continue;
                };
                if let Some(scope_match) = scope.match_cwd(&target.cwd) {
                    ranked.push(((scope_match, updated_at), target));
                }
            }
        }
        rank_targets(ranked)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let (scope, block) = SessionScope::decode(target_hint);
        if block.is_empty() {
            return None;
        }
        let session_hint = match scope {
            SessionScope::Named(session) => Some(session),
            SessionScope::Current => self.current_session.resolve(),
        };
        let pane = self
            .transport
            .terminal_pane(session_hint.as_deref(), block)?;
        let fallback_session = RexSession {
            id: session_hint.unwrap_or_default(),
            label: String::new(),
        };
        to_target(&fallback_session, pane).map(|(_, target)| target)
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let (session, block) = decode_rex_target(id)?;
        self.transport
            .terminal_pane(Some(&session), block)
            .as_ref()
            .and_then(running_agent)
            .map(|(_, status)| status)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let Some((session, block)) = decode_rex_target(id) else {
            return Err("invalid rex target".to_string());
        };
        self.transport.submit_message(&session, block, message)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::review::agent::{AgentLink, AgentState};

    const AGENT_PID: u64 = 7;
    const SHELL_PID: u64 = 1;

    #[derive(Clone)]
    struct FakePane {
        session: &'static str,
        block: &'static str,
        app: &'static str,
        state: &'static str,
        cwd: &'static str,
        updated_at: &'static str,
        foreground_pid: u64,
    }

    struct FakeTransport {
        panes: Mutex<Vec<FakePane>>,
        typed: Mutex<Vec<(String, String)>>,
    }

    impl FakeTransport {
        fn with(panes: Vec<FakePane>) -> Self {
            Self {
                panes: Mutex::new(panes),
                typed: Mutex::new(Vec::new()),
            }
        }
    }

    fn described(pane: &FakePane) -> RexPane {
        let status = RexStatusRecord {
            app: pane.app.to_string(),
            state: pane.state.to_string(),
            updated_at: pane.updated_at.to_string(),
            owner_pid: Some(AGENT_PID),
        };
        RexPane {
            session: pane.session.to_string(),
            block: pane.block.to_string(),
            cwd: PathBuf::from(pane.cwd),
            foreground_pid: Some(pane.foreground_pid),
            statuses: if pane.app.is_empty() {
                Vec::new()
            } else {
                vec![status]
            },
        }
    }

    impl RexTransport for FakeTransport {
        fn sessions(&self) -> Vec<RexSession> {
            let panes = self.panes.lock().unwrap();
            let mut ids: Vec<&str> = panes.iter().map(|pane| pane.session).collect();
            ids.dedup();
            ids.into_iter()
                .map(|id| RexSession {
                    id: id.to_string(),
                    label: format!("label of {id}"),
                })
                .collect()
        }

        fn terminal_panes(&self, session: &str) -> Vec<RexPane> {
            self.panes
                .lock()
                .unwrap()
                .iter()
                .filter(|pane| pane.session == session)
                .map(described)
                .collect()
        }

        fn terminal_pane(&self, session: Option<&str>, block: &str) -> Option<RexPane> {
            self.panes
                .lock()
                .unwrap()
                .iter()
                .find(|pane| {
                    pane.block == block && session.is_none_or(|expected| pane.session == expected)
                })
                .map(described)
        }

        fn submit_message(&self, _session: &str, block: &str, message: &str) -> Result<(), String> {
            self.typed
                .lock()
                .unwrap()
                .push((block.to_string(), message.to_string()));
            Ok(())
        }
    }

    fn pane(
        session: &'static str,
        block: &'static str,
        app: &'static str,
        cwd: &'static str,
        updated_at: &'static str,
    ) -> FakePane {
        FakePane {
            session,
            block,
            app,
            state: "idle",
            cwd,
            updated_at,
            foreground_pid: AGENT_PID,
        }
    }

    fn roots() -> ReviewScope {
        ReviewScope::direct(vec![PathBuf::from("/work/api"), PathBuf::from("/work")])
    }

    fn blocks(targets: &[AgentTarget]) -> Vec<&str> {
        targets
            .iter()
            .filter_map(|target| decode_rex_target(&target.id).map(|(_, block)| block))
            .collect()
    }

    #[test]
    fn test_attaches_to_the_latest_agent_pane_in_or_under_a_review_root() {
        let host = Arc::new(RexHost::with_transport(
            FakeTransport::with(vec![
                pane("s1", "older", "pi", "/work/api", "2026-11-18T10:00:00Z"),
                pane("s1", "shell", "", "/work", "2026-11-18T13:00:00Z"),
                pane("s1", "build", "cargo", "/work", "2026-11-18T13:00:00Z"),
                pane(
                    "s1",
                    "subdirectory",
                    "codex",
                    "/work/api/src",
                    "2026-11-18T12:00:00Z",
                ),
                pane("s2", "elsewhere", "pi", "/other", "2026-11-18T13:00:00Z"),
                pane("s2", "sibling", "pi", "/workshop", "2026-11-18T13:00:00Z"),
                pane(
                    "s2",
                    "at-the-root",
                    "claude-code",
                    "/work",
                    "2026-11-18T11:00:00Z",
                ),
            ]),
            Some("s1".to_string()),
        ));

        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots());

        assert_eq!(link.host_name(), "rex");
        assert_eq!(
            link.attached_id().and_then(decode_rex_target),
            Some(("s1".to_string(), "subdirectory"))
        );
        assert_eq!(link.label(), "codex idle");
        assert_eq!(
            blocks(link.known_candidates()),
            vec!["subdirectory", "at-the-root", "older"]
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "claude · label of s2 · idle · /work"
        );
    }

    #[test]
    fn test_single_repo_ranks_repo_local_ahead_of_parent_workspace_and_excludes_siblings() {
        let scope = ReviewScope::for_single_repo(
            PathBuf::from("/home/u/ws/api"),
            None,
            Some(std::path::Path::new("/home/u")),
        );

        let host = Arc::new(RexHost::with_transport(
            FakeTransport::with(vec![
                pane(
                    "s1",
                    "local-older",
                    "pi",
                    "/home/u/ws/api",
                    "2026-11-18T10:00:00Z",
                ),
                pane(
                    "s1",
                    "parent-newer",
                    "claude-code",
                    "/home/u/ws",
                    "2026-11-18T13:00:00Z",
                ),
                pane(
                    "s1",
                    "sibling",
                    "codex",
                    "/home/u/ws/web",
                    "2026-11-18T14:00:00Z",
                ),
                pane("s1", "home", "pi", "/home/u", "2026-11-18T15:00:00Z"),
            ]),
            Some("s1".to_string()),
        ));

        let mut link = AgentLink::new(host, PathBuf::from("/home/u/ws/api"));
        link.attach(None, &scope);
        assert_eq!(
            link.attached_id().and_then(decode_rex_target),
            Some(("s1".to_string(), "local-older"))
        );
        assert_eq!(
            blocks(link.known_candidates()),
            vec!["local-older", "parent-newer"]
        );

        // When no repo-local agent exists, auto-attaches to the parent-workspace agent.
        let parent_only_host = Arc::new(RexHost::with_transport(
            FakeTransport::with(vec![
                pane(
                    "s1",
                    "parent",
                    "claude-code",
                    "/home/u/ws",
                    "2026-11-18T13:00:00Z",
                ),
                pane(
                    "s1",
                    "sibling",
                    "codex",
                    "/home/u/ws/web",
                    "2026-11-18T14:00:00Z",
                ),
            ]),
            Some("s1".to_string()),
        ));
        let mut parent_link = AgentLink::new(parent_only_host, PathBuf::from("/home/u/ws/api"));
        parent_link.attach(None, &scope);
        assert_eq!(
            parent_link.attached_id().and_then(decode_rex_target),
            Some(("s1".to_string(), "parent"))
        );
        assert_eq!(blocks(parent_link.known_candidates()), vec!["parent"]);
    }

    #[test]
    fn test_exited_agent_and_target_hint_guards() {
        let mut back_at_shell = pane("s1", "quit", "pi", "/work", "2026-11-18T12:00:00Z");
        back_at_shell.state = "done";
        back_at_shell.foreground_pid = SHELL_PID;
        let host = Arc::new(RexHost::with_transport(
            FakeTransport::with(vec![back_at_shell]),
            Some("s1".to_string()),
        ));
        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots());
        assert!(!link.is_attached());

        let make_host = |session: Option<&str>| {
            Arc::new(RexHost::with_transport(
                FakeTransport::with(vec![
                    pane(
                        "s1",
                        "given",
                        "pi",
                        "/somewhere/else",
                        "2026-11-18T10:00:00Z",
                    ),
                    pane("s1", "shell", "", "/work", "2026-11-18T10:00:00Z"),
                    pane("s1", "matching", "pi", "/work", "2026-11-18T12:00:00Z"),
                ]),
                session.map(str::to_string),
            ))
        };

        let mut given_link = AgentLink::new(make_host(Some("s1")), PathBuf::from("/work"));
        given_link.attach(Some("given"), &roots());
        assert_eq!(
            given_link.attached_id().and_then(decode_rex_target),
            Some(("s1".to_string(), "given"))
        );

        let mut shell_link = AgentLink::new(make_host(Some("s1")), PathBuf::from("/work"));
        shell_link.attach(Some("shell"), &roots());
        assert_eq!(shell_link.attached_id(), None);

        let mut no_session_link = AgentLink::new(make_host(None), PathBuf::from("/work"));
        no_session_link.attach(Some("given"), &roots());
        assert_eq!(
            no_session_link.attached_id().and_then(decode_rex_target),
            Some(("s1".to_string(), "given"))
        );

        let mut missing_link = AgentLink::new(make_host(None), PathBuf::from("/work"));
        missing_link.attach(Some("missing"), &roots());
        assert_eq!(missing_link.attached_id(), None);

        let sessionless_host = Arc::new(RexHost::with_transport(
            FakeTransport::with(vec![pane(
                "",
                "orphaned",
                "pi",
                "/work",
                "2026-11-18T10:00:00Z",
            )]),
            None,
        ));
        let mut sessionless_link = AgentLink::new(sessionless_host, PathBuf::from("/work"));
        sessionless_link.attach(Some("orphaned"), &roots());
        assert_eq!(sessionless_link.attached_id(), None);
    }

    #[test]
    fn test_panes_args_resolves_session_from_full_block_id_without_rex_session() {
        assert_eq!(
            RexCli::panes_args(Some("session:s1"), None),
            vec!["do", "-s", "session:s1", "-e", PANES_SCRIPT]
        );
        assert_eq!(
            RexCli::panes_args(Some("session:s1"), Some("block:b1")),
            vec![
                "do",
                "-s",
                "session:s1",
                "-b",
                "block:b1",
                "--args",
                r#"{"only_block":true}"#,
                "-e",
                PANES_SCRIPT,
            ]
        );
        assert_eq!(
            RexCli::panes_args(None, Some("block:b1")),
            vec![
                "do",
                "-s",
                "block:b1",
                "-b",
                "block:b1",
                "--args",
                r#"{"only_block":true}"#,
                "-e",
                PANES_SCRIPT,
            ]
        );
        assert_eq!(
            RexCli::panes_args(None, Some("my-pane")),
            vec![
                "do",
                "-b",
                "my-pane",
                "--args",
                r#"{"only_block":true}"#,
                "-e",
                PANES_SCRIPT,
            ]
        );
    }

    #[test]
    fn test_panes_are_read_from_what_rex_returns() {
        let panes = serde_json::json!([
            {
                "session": "session:s1",
                "block": "block:agent",
                "process": {
                    "child": { "pid": 1, "argv0": "zsh", "cwd": "/work" },
                    "foreground": { "pid": 7, "argv0": "pi", "cwd": "/work/api" }
                },
                "status": { "records": [ {
                    "state": "working", "app": "pi", "updated_at": "2026-11-23T16:18:13Z",
                    "owner": { "pid": 7, "name": "node" }
                } ] }
            },
            {
                "session": "session:s1",
                "block": "block:wrapped",
                "process": {
                    "child": { "pid": 1, "argv0": "zsh", "cwd": "/work" },
                    "foreground": { "pid": 9, "argv0": "bash" }
                },
                "status": { "records": {} }
            }
        ]);

        let panes = panes_from(&panes);
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].session, "session:s1");
        assert_eq!(panes[0].cwd, PathBuf::from("/work/api"));
        let (updated_at, agent) = running_agent(&panes[0]).unwrap();
        assert_eq!(updated_at, "2026-11-23T16:18:13Z");
        assert_eq!(
            (agent.app.as_str(), agent.state),
            ("pi", AgentState::Working)
        );
        assert_eq!(panes[1].cwd, PathBuf::from("/work"));
        assert!(running_agent(&panes[1]).is_none());
        assert!(panes_from(&serde_json::json!({})).is_empty());
    }
}
