//! Herdr multiplexer implementation of `AgentHost` using the `herdr` CLI socket API.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use super::{
    cwd_in_review_roots, json_str, run_cli_output, AgentHost, AgentState, AgentStatus, AgentTarget,
    CLI_TIMEOUT,
};

const TARGET_ID_SEP: char = '\x1f';

#[derive(Clone, Debug, PartialEq, Eq)]
enum HerdrSession {
    Current,
    Named(String),
}

#[derive(Clone, Debug)]
struct HerdrAgent {
    pane_id: String,
    workspace_id: String,
    agent: String,
    name: String,
    state: String,
    cwd: PathBuf,
    state_change_seq: u64,
    revision: u64,
    focused: bool,
}

#[derive(Clone, Debug, Default)]
struct HerdrSnapshot {
    workspace_labels: HashMap<String, String>,
    agents: Vec<HerdrAgent>,
}

trait HerdrTransport: Send + Sync {
    fn sessions(&self) -> Vec<HerdrSession>;
    fn snapshot(&self, session: &HerdrSession) -> Option<HerdrSnapshot>;
    fn get_agent(&self, session: &HerdrSession, target: &str) -> Option<HerdrAgent>;
    fn prompt_agent(
        &self,
        session: &HerdrSession,
        target: &str,
        message: &str,
    ) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub struct HerdrCli;

impl HerdrCli {
    fn program() -> OsString {
        std::env::var_os("HERDR_BIN_PATH")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| OsString::from("herdr"))
    }

    fn command(session: &HerdrSession, args: &[&str]) -> Command {
        let mut command = Command::new(Self::program());
        if let HerdrSession::Named(name) = session {
            command.args(["--session", name]);
        }
        command.args(args);
        command
    }

    fn json(session: &HerdrSession, args: &[&str]) -> Option<Value> {
        let mut command = Self::command(session, args);
        let output = run_cli_output(&mut command, "herdr", None, CLI_TIMEOUT).ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice(&output.stdout).ok()
    }

    fn has_current_session_env() -> bool {
        ["HERDR_SOCKET_PATH", "HERDR_SESSION"]
            .into_iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
    }
}

impl HerdrTransport for HerdrCli {
    fn sessions(&self) -> Vec<HerdrSession> {
        if Self::has_current_session_env() {
            return vec![HerdrSession::Current];
        }
        let Some(json) = Self::json(&HerdrSession::Current, &["session", "list", "--json"]) else {
            return Vec::new();
        };
        sessions_from(&json)
    }

    fn snapshot(&self, session: &HerdrSession) -> Option<HerdrSnapshot> {
        let json = Self::json(session, &["api", "snapshot"])?;
        snapshot_from(&json)
    }

    fn get_agent(&self, session: &HerdrSession, target: &str) -> Option<HerdrAgent> {
        let json = Self::json(session, &["agent", "get", target])?;
        agent_from(&json["result"]["agent"])
    }

    fn prompt_agent(
        &self,
        session: &HerdrSession,
        target: &str,
        message: &str,
    ) -> Result<(), String> {
        // `herdr agent prompt` treats a leading `-` in `<TEXT>` as a CLI option flag.
        let text_arg: Cow<'_, str> = if message.starts_with('-') {
            Cow::Owned(format!(" {message}"))
        } else {
            Cow::Borrowed(message)
        };
        let mut command = Self::command(session, &["agent", "prompt", target, text_arg.as_ref()]);
        let output = run_cli_output(&mut command, "herdr", None, CLI_TIMEOUT)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(error_message_from(&output.stderr))
        }
    }
}

fn sessions_from(value: &Value) -> Vec<HerdrSession> {
    value["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|session| session["running"].as_bool() == Some(true))
        .map(|session| json_str(session, "name"))
        .filter(|name| !name.is_empty())
        .map(HerdrSession::Named)
        .collect()
}

fn agent_from(value: &Value) -> Option<HerdrAgent> {
    let pane_id = json_str(value, "pane_id");
    let agent = json_str(value, "agent");
    if pane_id.is_empty() || agent.is_empty() {
        return None;
    }
    let cwd = [json_str(value, "foreground_cwd"), json_str(value, "cwd")]
        .into_iter()
        .find(|path| !path.is_empty())
        .unwrap_or_default();
    Some(HerdrAgent {
        pane_id,
        workspace_id: json_str(value, "workspace_id"),
        agent,
        name: json_str(value, "name"),
        state: json_str(value, "agent_status"),
        cwd: PathBuf::from(cwd),
        state_change_seq: value["state_change_seq"].as_u64().unwrap_or(0),
        revision: value["revision"].as_u64().unwrap_or(0),
        focused: value["focused"].as_bool().unwrap_or(false),
    })
}

fn snapshot_from(value: &Value) -> Option<HerdrSnapshot> {
    let snapshot = value.get("result")?.get("snapshot")?;
    let workspace_labels = snapshot["workspaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|workspace| {
            let id = json_str(workspace, "workspace_id");
            let label = json_str(workspace, "label");
            (!id.is_empty() && !label.is_empty()).then_some((id, label))
        })
        .collect();
    let agents = snapshot["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(agent_from)
        .collect();
    Some(HerdrSnapshot {
        workspace_labels,
        agents,
    })
}

fn error_message_from(stderr: &[u8]) -> String {
    if let Ok(json) = serde_json::from_slice::<Value>(stderr) {
        let message = json_str(&json["error"], "message");
        if !message.is_empty() {
            return message;
        }
    }
    let raw = String::from_utf8_lossy(stderr).trim().to_string();
    if raw.is_empty() {
        "herdr agent prompt failed".to_string()
    } else {
        raw
    }
}

fn parse_herdr_state(raw: &str) -> AgentState {
    match raw {
        "" | "unknown" => AgentState::Unknown,
        other => AgentState::parse(other),
    }
}

fn encode_target_id(session: &HerdrSession, pane_id: &str) -> String {
    match session {
        HerdrSession::Current => pane_id.to_string(),
        HerdrSession::Named(name) => format!("{name}{TARGET_ID_SEP}{pane_id}"),
    }
}

fn decode_target_id(id: &str) -> (HerdrSession, &str) {
    match id.split_once(TARGET_ID_SEP) {
        Some((session, pane_id)) if !session.is_empty() => {
            (HerdrSession::Named(session.to_string()), pane_id)
        }
        _ => (HerdrSession::Current, id),
    }
}

fn location_for(session: &HerdrSession, workspace_label: Option<&str>, agent_name: &str) -> String {
    let session_label = match session {
        HerdrSession::Named(name) if name != "default" => name.as_str(),
        _ => "",
    };
    [
        session_label,
        workspace_label.unwrap_or_default(),
        agent_name,
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" / ")
}

fn to_status(agent: &HerdrAgent) -> AgentStatus {
    AgentStatus {
        app: agent.agent.clone(),
        state: parse_herdr_state(&agent.state),
        updated_at: String::new(),
    }
}

fn to_target(
    session: &HerdrSession,
    agent: HerdrAgent,
    workspace_label: Option<&str>,
) -> AgentTarget {
    let id = encode_target_id(session, &agent.pane_id);
    let location = location_for(session, workspace_label, &agent.name);
    let status = to_status(&agent);
    AgentTarget {
        id,
        location,
        cwd: agent.cwd,
        status,
    }
}

pub struct HerdrHost<T = HerdrCli> {
    transport: T,
    current_pane_id: Option<Option<String>>,
}

impl HerdrHost<HerdrCli> {
    pub fn new() -> Self {
        Self {
            transport: HerdrCli,
            current_pane_id: None,
        }
    }
}

impl Default for HerdrHost<HerdrCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> HerdrHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_pane_id: Option<String>) -> Self {
        Self {
            transport,
            current_pane_id: Some(current_pane_id),
        }
    }

    fn self_pane_id(&self) -> Option<String> {
        match &self.current_pane_id {
            Some(configured) => configured.clone(),
            None => std::env::var("HERDR_PANE_ID")
                .ok()
                .filter(|value| !value.is_empty()),
        }
    }
}

impl<T: HerdrTransport> AgentHost for HerdrHost<T> {
    fn name(&self) -> &'static str {
        "herdr"
    }

    fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget> {
        let self_pane = self.self_pane_id();
        let mut ranked = Vec::new();
        for session in self.transport.sessions() {
            let Some(snapshot) = self.transport.snapshot(&session) else {
                continue;
            };
            for agent in snapshot.agents {
                if self_pane.as_deref() == Some(agent.pane_id.as_str()) {
                    continue;
                }
                if !cwd_in_review_roots(&agent.cwd, review_roots) {
                    continue;
                }
                let rank = (agent.state_change_seq, agent.revision, agent.focused);
                let workspace_label = snapshot
                    .workspace_labels
                    .get(&agent.workspace_id)
                    .map(String::as_str);
                ranked.push((rank, to_target(&session, agent, workspace_label)));
            }
        }
        ranked.sort_by_key(|item| std::cmp::Reverse(item.0));
        ranked.into_iter().map(|(_, target)| target).collect()
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        if target_hint.contains(TARGET_ID_SEP) {
            let (session, target) = decode_target_id(target_hint);
            return self
                .transport
                .get_agent(&session, target)
                .map(|agent| to_target(&session, agent, None));
        }
        for session in self.transport.sessions() {
            if let Some(agent) = self.transport.get_agent(&session, target_hint) {
                return Some(to_target(&session, agent, None));
            }
        }
        None
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let (session, pane_id) = decode_target_id(id);
        let agent = self.transport.get_agent(&session, pane_id)?;
        Some(to_status(&agent))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let (session, pane_id) = decode_target_id(id);
        self.transport.prompt_agent(&session, pane_id, message)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::review::agent::AgentLink;

    struct FakeTransport {
        sessions: Vec<HerdrSession>,
        snapshots: Mutex<HashMap<String, HerdrSnapshot>>,
        sent: Mutex<Vec<(String, String, String)>>,
    }

    impl FakeTransport {
        fn current(snapshot: HerdrSnapshot) -> Self {
            let mut snapshots = HashMap::new();
            snapshots.insert(String::new(), snapshot);
            Self {
                sessions: vec![HerdrSession::Current],
                snapshots: Mutex::new(snapshots),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn key(session: &HerdrSession) -> String {
            match session {
                HerdrSession::Current => String::new(),
                HerdrSession::Named(name) => name.clone(),
            }
        }
    }

    impl HerdrTransport for FakeTransport {
        fn sessions(&self) -> Vec<HerdrSession> {
            self.sessions.clone()
        }

        fn snapshot(&self, session: &HerdrSession) -> Option<HerdrSnapshot> {
            self.snapshots
                .lock()
                .unwrap()
                .get(&Self::key(session))
                .cloned()
        }

        fn get_agent(&self, session: &HerdrSession, target: &str) -> Option<HerdrAgent> {
            self.snapshots
                .lock()
                .unwrap()
                .get(&Self::key(session))?
                .agents
                .iter()
                .find(|agent| {
                    agent.pane_id == target || (!agent.name.is_empty() && agent.name == target)
                })
                .cloned()
        }

        fn prompt_agent(
            &self,
            session: &HerdrSession,
            target: &str,
            message: &str,
        ) -> Result<(), String> {
            self.sent.lock().unwrap().push((
                Self::key(session),
                target.to_string(),
                message.to_string(),
            ));
            Ok(())
        }
    }

    fn make_agent(
        pane_id: &str,
        workspace_id: &str,
        agent: &str,
        state: &str,
        cwd: &str,
        seq: u64,
    ) -> HerdrAgent {
        HerdrAgent {
            pane_id: pane_id.to_string(),
            workspace_id: workspace_id.to_string(),
            agent: agent.to_string(),
            name: String::new(),
            state: state.to_string(),
            cwd: PathBuf::from(cwd),
            state_change_seq: seq,
            revision: seq,
            focused: false,
        }
    }

    #[test]
    fn test_lists_orders_and_filters_herdr_agents_skipping_own_pane() {
        let mut reviewer = make_agent("w1:p2", "w1", "claude", "idle", "/work/api/src", 5);
        reviewer.name = "reviewer".to_string();
        let snapshot = HerdrSnapshot {
            workspace_labels: HashMap::from([
                ("w1".to_string(), "api".to_string()),
                ("w2".to_string(), "web".to_string()),
            ]),
            agents: vec![
                make_agent("w1:p1", "w1", "pi", "idle", "/work/api", 10),
                reviewer,
                make_agent("w2:p1", "w2", "codex", "working", "/work", 2),
                make_agent("w2:p2", "w2", "pi", "idle", "/other", 99),
                make_agent("w2:p3", "w2", "pi", "unknown", "/work/api", 1),
            ],
        };
        let host = Arc::new(HerdrHost::with_transport(
            FakeTransport::current(snapshot),
            Some("w1:p1".to_string()),
        ));
        let roots = vec![PathBuf::from("/work/api"), PathBuf::from("/work")];

        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots);

        assert_eq!(link.host_name(), "herdr");
        assert_eq!(link.attached_id(), Some("w1:p2"));
        assert_eq!(link.label(), "claude idle");
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["w1:p2", "w2:p1", "w2:p3"]);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "claude · api / reviewer · idle · /work/api/src"
        );
        // Herdr's `"unknown"` status maps to AgentState::Unknown and is omitted from labels.
        assert_eq!(link.known_candidates()[2].status.state, AgentState::Unknown);
        assert_eq!(
            link.known_candidates()[2].picker_label(),
            "pi · web · /work/api"
        );
    }

    #[test]
    fn test_find_agent_by_name_or_pane_and_blocked_or_exited_guards() {
        let mut named = make_agent("w1:p1", "w1", "claude", "blocked", "/work", 3);
        named.name = "reviewer".to_string();
        let transport = FakeTransport::current(HerdrSnapshot {
            workspace_labels: HashMap::new(),
            agents: vec![named],
        });
        let host = Arc::new(HerdrHost::with_transport(transport, None));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        link.attach(Some("reviewer"), &[PathBuf::from("/work")]);
        assert_eq!(link.attached_id(), Some("w1:p1"));
        assert_eq!(link.label(), "claude blocked");
        assert_eq!(
            link.send_comments("you: fix?").unwrap_err(),
            "claude is waiting for you"
        );
        assert!(host.transport.sent.lock().unwrap().is_empty());

        // Transition to idle -> delivers prompt to canonical pane_id.
        host.transport
            .snapshots
            .lock()
            .unwrap()
            .get_mut("")
            .unwrap()
            .agents[0]
            .state = "idle".to_string();
        assert_eq!(link.send_comments("you: fix?"), Ok(()));
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);
        assert_eq!(host.transport.sent.lock().unwrap()[0].1, "w1:p1");

        // Agent exits -> detaches without sending.
        host.transport
            .snapshots
            .lock()
            .unwrap()
            .get_mut("")
            .unwrap()
            .agents
            .clear();
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs claude"
        );
        assert!(!link.is_attached());

        // Named sessions encode `<session>\x1f<pane_id>` and route prompts back to that session.
        let named_transport = FakeTransport {
            sessions: vec![HerdrSession::Named("work".to_string())],
            snapshots: Mutex::new(HashMap::from([(
                "work".to_string(),
                HerdrSnapshot {
                    workspace_labels: HashMap::from([("w1".to_string(), "repo".to_string())]),
                    agents: vec![make_agent("w1:p9", "w1", "pi", "idle", "/work", 1)],
                },
            )])),
            sent: Mutex::new(Vec::new()),
        };
        let named_host = Arc::new(HerdrHost::with_transport(named_transport, None));
        let mut named_link = AgentLink::new(named_host.clone(), PathBuf::from("/work"));
        named_link.attach(None, &[PathBuf::from("/work")]);
        assert_eq!(
            named_link.known_candidates()[0].picker_label(),
            "pi · work / repo · idle · /work"
        );
        assert_eq!(named_link.send_comments("you: hi"), Ok(()));
        let sent = named_host.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].0.as_str(), sent[0].1.as_str()), ("work", "w1:p9"));
    }

    #[test]
    fn test_parses_live_herdr_json_fixtures() {
        let sessions_json = serde_json::json!({
            "sessions": [
                {"default": true, "name": "default", "running": false},
                {"default": false, "name": "work", "running": true}
            ]
        });
        assert_eq!(
            sessions_from(&sessions_json),
            vec![HerdrSession::Named("work".to_string())]
        );

        let snapshot_json = serde_json::json!({
            "id": "cli:api:snapshot",
            "result": {
                "type": "session_snapshot",
                "snapshot": {
                    "workspaces": [
                        {"workspace_id": "w1", "label": "lumiere"}
                    ],
                    "agents": [
                        {
                            "agent": "claude",
                            "agent_status": "idle",
                            "cwd": "/work",
                            "foreground_cwd": "/work/sub",
                            "focused": true,
                            "pane_id": "w1:p1",
                            "revision": 2,
                            "state_change_seq": 4,
                            "workspace_id": "w1"
                        }
                    ]
                }
            }
        });
        let snap = snapshot_from(&snapshot_json).expect("snapshot");
        assert_eq!(
            snap.workspace_labels.get("w1").map(String::as_str),
            Some("lumiere")
        );
        assert_eq!(snap.agents.len(), 1);
        assert_eq!(snap.agents[0].cwd, PathBuf::from("/work/sub"));
        assert_eq!(parse_herdr_state(&snap.agents[0].state), AgentState::Idle);

        let err_stderr = br#"{"error":{"code":"agent_blocked","message":"agent w1:p1 is blocked and requires interactive input"}}"#;
        assert_eq!(
            error_message_from(err_stderr),
            "agent w1:p1 is blocked and requires interactive input"
        );
        assert_eq!(error_message_from(b"plain failure\n"), "plain failure");
    }
}
