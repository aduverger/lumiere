//! Seance implementation of `AgentHost` using `seance ctl` and the
//! `surface.paste_text` API when available.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::Value;

use super::process::KnownAgent;
use super::{
    join_location, json_error_message, json_str, rank_targets, run_cli_json, run_cli_output,
    run_cli_text, AgentHost, AgentState, AgentStatus, AgentTarget, EnvOverride, ReviewScope,
};

#[derive(Clone, Debug)]
struct SeanceSurface {
    id: String,
    workspace_title: String,
    workspace_active: bool,
    title: String,
    cwd: PathBuf,
    focused: bool,
    selected: bool,
}

trait SeanceTransport: Send + Sync {
    fn surfaces(&self) -> Vec<SeanceSurface>;
    fn send_message(&self, surface_id: &str, message: &str) -> Result<(), String>;
}

#[derive(Default)]
pub(super) struct SeanceCli {
    paste: OnceLock<bool>,
}

impl SeanceCli {
    fn supports_paste(&self) -> bool {
        *self.paste.get_or_init(|| {
            let mut help = Command::new("seance");
            help.args(["ctl", "--help"]);
            let cli_has_paste = run_cli_text(&mut help, "seance", None, "seance help failed")
                .is_ok_and(|text| {
                    text.lines()
                        .any(|line| line.trim_start().starts_with("paste "))
                });
            if !cli_has_paste {
                return false;
            }

            let mut capabilities = Command::new("seance");
            capabilities.args(["ctl", "capabilities"]);
            run_cli_text(
                &mut capabilities,
                "seance",
                None,
                "seance capabilities failed",
            )
            .is_ok_and(|methods| {
                methods
                    .lines()
                    .any(|line| line.trim() == "surface.paste_text")
            })
        })
    }

    fn send_key(surface_id: &str, key: &str) -> Result<(), String> {
        let mut command = Command::new("seance");
        command.args(["ctl", "--surface", surface_id, "send-key", key]);
        run_cli_text(&mut command, "seance", None, "seance send-key failed").map(|_| ())
    }

    fn send_text(surface_id: &str, text: &str) -> Result<(), String> {
        let mut command = Command::new("seance");
        command.args(["ctl", "--surface", surface_id, "send", text]);
        run_cli_text(&mut command, "seance", None, "seance send failed").map(|_| ())
    }

    fn send_with_keys(surface_id: &str, message: &str) -> Result<(), String> {
        let mut first_line = true;
        for line in message.split('\n') {
            if !first_line {
                Self::send_key(surface_id, "shift+enter")?;
            }
            first_line = false;

            let mut rest = line;
            while !rest.is_empty() {
                let mut end = rest.len().min(4096);
                while !rest.is_char_boundary(end) {
                    end -= 1;
                }
                Self::send_text(surface_id, &rest[..end])?;
                rest = &rest[end..];
            }
        }
        Self::send_key(surface_id, "enter")
    }
}

impl SeanceTransport for SeanceCli {
    fn surfaces(&self) -> Vec<SeanceSurface> {
        let mut command = Command::new("seance");
        command.args(["ctl", "--json", "tree"]);
        run_cli_json(&mut command, "seance")
            .map(|tree| surfaces_from_tree(&tree))
            .unwrap_or_default()
    }

    fn send_message(&self, surface_id: &str, message: &str) -> Result<(), String> {
        if !self.supports_paste() {
            return Self::send_with_keys(surface_id, message);
        }

        let mut command = Command::new("seance");
        command.args(["ctl", "--surface", surface_id, "paste"]);
        let output = run_cli_output(
            &mut command,
            "seance",
            Some(message),
            Duration::from_secs(30),
        )?;
        if !output.status.success() {
            return Err(json_error_message(&output.stderr, "seance paste failed"));
        }
        Self::send_key(surface_id, "enter")
    }
}

fn json_id(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::Number(number) => number.to_string(),
        Value::String(string) => string.clone(),
        _ => String::new(),
    }
}

fn append_workspace_surfaces(workspace: &Value, surfaces: &mut Vec<SeanceSurface>) {
    let workspace_title = json_str(workspace, "title");
    let workspace_active = workspace["active"].as_bool().unwrap_or(false);
    for group in workspace["pane_groups"].as_array().into_iter().flatten() {
        for surface in group["surfaces"].as_array().into_iter().flatten() {
            let id = json_id(surface, "id");
            if id.is_empty() {
                continue;
            }
            surfaces.push(SeanceSurface {
                id,
                workspace_title: workspace_title.clone(),
                workspace_active,
                title: json_str(surface, "title"),
                cwd: PathBuf::from(json_str(surface, "cwd")),
                focused: surface["focused"].as_bool().unwrap_or(false),
                selected: surface["selected"].as_bool().unwrap_or(false),
            });
        }
    }
}

fn surfaces_from_tree(tree: &Value) -> Vec<SeanceSurface> {
    let mut surfaces = Vec::new();
    for window in tree["windows"].as_array().into_iter().flatten() {
        for workspace in window["workspaces"].as_array().into_iter().flatten() {
            append_workspace_surfaces(workspace, &mut surfaces);
        }
    }
    surfaces
}

const TITLE_AGENTS: &[(&str, KnownAgent)] = &[
    ("claude", KnownAgent::Claude),
    ("codex", KnownAgent::Codex),
    ("opencode", KnownAgent::OpenCode),
    ("antigravity", KnownAgent::Agy),
    ("agy", KnownAgent::Agy),
    ("vibe", KnownAgent::Vibe),
    ("hermes", KnownAgent::Hermes),
    ("grok", KnownAgent::Grok),
];

fn agent_from_title(title: &str) -> Option<KnownAgent> {
    let title = title.trim();
    if title.starts_with('π') {
        return Some(KnownAgent::Pi);
    }

    let lowered = title.to_ascii_lowercase();
    if lowered == "pi"
        || lowered.starts_with("pi ")
        || lowered.starts_with("pi-")
        || lowered.starts_with("pi:")
    {
        return Some(KnownAgent::Pi);
    }

    TITLE_AGENTS
        .iter()
        .find_map(|(needle, agent)| lowered.contains(needle).then_some(*agent))
}

fn location_for(surface: &SeanceSurface) -> String {
    join_location(
        &[surface.workspace_title.as_str(), surface.title.as_str()],
        &surface.id,
    )
}

fn to_target(surface: SeanceSurface, agent: KnownAgent) -> AgentTarget {
    AgentTarget::live(
        surface.id.clone(),
        location_for(&surface),
        surface.cwd,
        AgentStatus::known(agent, AgentState::Idle),
    )
}

pub(super) struct SeanceHost<T = SeanceCli> {
    transport: T,
    current_surface_id: EnvOverride,
}

impl SeanceHost<SeanceCli> {
    pub(super) fn new() -> Self {
        Self {
            transport: SeanceCli::default(),
            current_surface_id: EnvOverride::Env("SEANCE_SURFACE_ID"),
        }
    }
}

impl Default for SeanceHost<SeanceCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SeanceHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_surface_id: Option<String>) -> Self {
        Self {
            transport,
            current_surface_id: EnvOverride::Fixed(current_surface_id),
        }
    }
}

impl<T: SeanceTransport> AgentHost for SeanceHost<T> {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        "seance"
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let self_id = self.current_surface_id.resolve();
        let candidates: Vec<_> = self
            .transport
            .surfaces()
            .into_iter()
            .filter_map(|surface| {
                if self_id.as_deref() == Some(surface.id.as_str()) {
                    return None;
                }
                let agent = agent_from_title(&surface.title)?;
                let scope_match = scope.match_cwd(&surface.cwd)?;
                Some((scope_match, surface, agent))
            })
            .collect();

        let mut ranked = Vec::new();
        for (scope_match, surface, agent) in candidates {
            let rank = (
                scope_match,
                surface.workspace_active,
                surface.focused,
                surface.selected,
            );
            ranked.push((rank, to_target(surface, agent)));
        }
        rank_targets(ranked)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let surface = self
            .transport
            .surfaces()
            .into_iter()
            .find(|surface| surface.id == target_hint)?;
        let agent = agent_from_title(&surface.title)?;
        Some(to_target(surface, agent))
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let surface = self
            .transport
            .surfaces()
            .into_iter()
            .find(|surface| surface.id == id)?;
        agent_from_title(&surface.title).map(|agent| AgentStatus::known(agent, AgentState::Idle))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        self.transport.send_message(id, message)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    struct FakeTransport {
        surfaces: Vec<SeanceSurface>,
        sent: Arc<Mutex<Vec<(String, String)>>>,
        fail: bool,
    }

    impl SeanceTransport for FakeTransport {
        fn surfaces(&self) -> Vec<SeanceSurface> {
            self.surfaces.clone()
        }

        fn send_message(&self, surface_id: &str, message: &str) -> Result<(), String> {
            if self.fail {
                return Err("send failed".to_string());
            }
            self.sent
                .lock()
                .unwrap()
                .push((surface_id.to_string(), message.to_string()));
            Ok(())
        }
    }

    fn surface(id: &str, title: &str, cwd: &str) -> SeanceSurface {
        SeanceSurface {
            id: id.to_string(),
            workspace_title: "work".to_string(),
            workspace_active: true,
            title: title.to_string(),
            cwd: PathBuf::from(cwd),
            focused: true,
            selected: true,
        }
    }

    #[test]
    fn test_seance_discovers_and_sends_to_pi_surface() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let host = SeanceHost::with_transport(
            FakeTransport {
                surfaces: vec![
                    surface("1", "π - qemu", "/work/qemu"),
                    surface("2", "bash", "/work/qemu"),
                ],
                sent: Arc::clone(&sent),
                fail: false,
            },
            Some("3".to_string()),
        );

        let scope = ReviewScope::direct(vec![PathBuf::from("/work/qemu")]);
        let agents = host.list_agents(&scope);
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].id, "1");
        assert_eq!(agents[0].status.app, "pi");

        assert_eq!(
            host.find_agent("1").map(|target| target.id),
            Some("1".to_string())
        );
        assert!(host.find_agent("2").is_none());
        assert_eq!(
            host.inspect_agent("1").map(|status| status.app),
            Some("pi".to_string())
        );
        assert!(host.inspect_agent("2").is_none());

        host.send_message("1", "hello\nworld").unwrap();
        assert_eq!(
            sent.lock().unwrap().as_slice(),
            &[("1".to_string(), "hello\nworld".to_string())]
        );
    }

    #[test]
    fn test_seance_tree_parsing_and_title_detection() {
        let tree = serde_json::json!({
            "windows": [{
                "workspaces": [{
                    "id": 7,
                    "title": "work",
                    "active": true,
                    "pane_groups": [{
                        "surfaces": [
                            {"id": 42, "title": "π - qemu", "cwd": "/work/qemu", "focused": true},
                            {"id": 43, "title": "shell", "cwd": "/work/qemu"}
                        ]
                    }]
                }]
            }]
        });
        let surfaces = surfaces_from_tree(&tree);
        assert_eq!(surfaces.len(), 2);
        assert_eq!(surfaces[0].id, "42");
        assert_eq!(surfaces[0].workspace_title, "work");
        assert!(surfaces[0].workspace_active);
        assert!(surfaces[0].focused);
        assert_eq!(agent_from_title(&surfaces[0].title), Some(KnownAgent::Pi));
        assert_eq!(agent_from_title("Claude Code"), Some(KnownAgent::Claude));
        assert_eq!(agent_from_title("bash"), None);
    }
}
