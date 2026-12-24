//! Seance implementation of `AgentHost` using `seance ctl`, title + `shell_state`
//! inspection, and `surface.paste_text` when supported by the running Seance instance.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};

use serde_json::Value;

use super::process::KnownAgent;
use super::{
    join_location, json_str, rank_targets, run_cli_json, run_cli_text, AgentHost, AgentStatus,
    AgentTarget, EnvOverride, ReviewScope,
};

const MAX_SEND_BYTES: usize = 4096;
const PASTE_UNSUPPORTED: u8 = 1;
const PASTE_SUPPORTED: u8 = 2;

const BRAND_TITLE_AGENTS: &[(&str, KnownAgent)] = &[
    ("mistral vibe", KnownAgent::Vibe),
    ("openai codex", KnownAgent::Codex),
];

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum SeanceShellState {
    Prompt,
    Running,
    #[default]
    Unknown,
}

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
    fn shell_state(&self, surface_id: &str) -> SeanceShellState;
    fn send_message(&self, surface_id: &str, message: &str) -> Result<(), String>;
}

#[derive(Default)]
pub(super) struct SeanceCli {
    paste_support: AtomicU8,
}

impl SeanceCli {
    fn supports_paste(&self) -> bool {
        match self.paste_support.load(Ordering::Relaxed) {
            PASTE_SUPPORTED => return true,
            PASTE_UNSUPPORTED => return false,
            _ => {}
        }

        let mut capabilities = Command::new("seance");
        capabilities.args(["ctl", "--json", "capabilities"]);
        let Some(json) = run_cli_json(&mut capabilities, "seance") else {
            return false;
        };
        if !has_paste_capability(&json) {
            self.paste_support
                .store(PASTE_UNSUPPORTED, Ordering::Relaxed);
            return false;
        }

        let mut help = Command::new("seance");
        help.args(["ctl", "--help"]);
        let Ok(help_text) = run_cli_text(&mut help, "seance", None, "seance help failed") else {
            return false;
        };
        let supported = cli_supports_paste(&help_text);
        self.paste_support.store(
            if supported {
                PASTE_SUPPORTED
            } else {
                PASTE_UNSUPPORTED
            },
            Ordering::Relaxed,
        );
        supported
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
        for (index, line) in message.split('\n').enumerate() {
            if index > 0 {
                Self::send_key(surface_id, "shift+enter")?;
            }
            for chunk in split_utf8_chunks(line, MAX_SEND_BYTES) {
                Self::send_text(surface_id, chunk)?;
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

    fn shell_state(&self, surface_id: &str) -> SeanceShellState {
        let mut command = Command::new("seance");
        command.args([
            "ctl",
            "--json",
            "--surface",
            surface_id,
            "read-screen",
            "--lines",
            "1",
        ]);
        run_cli_json(&mut command, "seance").map_or(SeanceShellState::Unknown, |value| {
            shell_state_from_json(&value)
        })
    }

    fn send_message(&self, surface_id: &str, message: &str) -> Result<(), String> {
        if !self.supports_paste() {
            return Self::send_with_keys(surface_id, message);
        }

        let mut command = Command::new("seance");
        command.args(["ctl", "--surface", surface_id, "paste"]);
        run_cli_text(&mut command, "seance", Some(message), "seance paste failed")?;
        Self::send_key(surface_id, "enter")
    }
}

fn parse_surface_id(raw: &str) -> Option<String> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
}

fn json_surface_id(value: &Value, key: &str) -> Option<String> {
    match &value[key] {
        Value::Number(number) => number
            .as_u64()
            .filter(|id| *id > 0)
            .map(|id| id.to_string()),
        Value::String(string) => parse_surface_id(string),
        _ => None,
    }
}

fn has_paste_capability(value: &Value) -> bool {
    value["methods"]
        .as_array()
        .is_some_and(|methods| methods.iter().any(|item| item == "surface.paste_text"))
}

fn cli_supports_paste(help_text: &str) -> bool {
    help_text
        .lines()
        .any(|line| line.trim_start().starts_with("paste "))
}

fn shell_state_from_json(value: &Value) -> SeanceShellState {
    match json_str(value, "shell_state").as_str() {
        "prompt" => SeanceShellState::Prompt,
        "running" => SeanceShellState::Running,
        _ => SeanceShellState::Unknown,
    }
}

fn split_utf8_chunks(mut text: &str, max_bytes: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    while !text.is_empty() {
        let mut end = text.len().min(max_bytes);
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            end = text.chars().next().map_or(text.len(), char::len_utf8);
        }
        chunks.push(&text[..end]);
        text = &text[end..];
    }
    chunks
}

fn append_workspace_surfaces(workspace: &Value, surfaces: &mut Vec<SeanceSurface>) {
    let workspace_title = json_str(workspace, "title");
    let workspace_active = workspace["active"].as_bool().unwrap_or(false);
    for group in workspace["pane_groups"].as_array().into_iter().flatten() {
        for surface in group["surfaces"].as_array().into_iter().flatten() {
            let Some(id) = json_surface_id(surface, "id") else {
                continue;
            };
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

fn is_title_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, ':' | '|' | '·' | '—' | '–')
}

fn agent_from_title(title: &str) -> Option<KnownAgent> {
    let trimmed = title.trim();
    if let Some(rest) = trimmed.strip_prefix('π') {
        if rest.is_empty() || rest.starts_with(|ch: char| ch == '-' || is_title_delimiter(ch)) {
            return Some(KnownAgent::Pi);
        }
    }

    // Strip leading Unicode status glyphs/spinners (e.g. Claude Code's `✳ ` or braille),
    // while keeping ASCII path prefixes (`~`, `/`, `.`) intact so shell paths never match.
    let cleaned = trimmed.trim_start_matches(|ch: char| {
        ch.is_whitespace() || (!ch.is_ascii() && !ch.is_alphanumeric())
    });
    let first_token = cleaned.split(is_title_delimiter).next().unwrap_or_default();
    if let Some(agent) = KnownAgent::parse_alias(first_token) {
        return Some(agent);
    }

    let lowered = cleaned.to_ascii_lowercase();
    BRAND_TITLE_AGENTS.iter().find_map(|(phrase, agent)| {
        let rest = lowered.strip_prefix(phrase)?;
        (rest.is_empty() || rest.starts_with(|ch: char| ch == '-' || is_title_delimiter(ch)))
            .then_some(*agent)
    })
}

fn location_for(surface: &SeanceSurface) -> String {
    join_location(
        &[surface.workspace_title.as_str(), surface.title.as_str()],
        &surface.id,
    )
}

fn to_target(surface: SeanceSurface, status: AgentStatus) -> AgentTarget {
    let location = location_for(&surface);
    AgentTarget::live(surface.id, location, surface.cwd, status)
}

pub(super) struct SeanceHost<T = SeanceCli> {
    transport: T,
    current_surface_id: EnvOverride,
    current_panel_id: EnvOverride,
}

impl SeanceHost<SeanceCli> {
    pub(super) fn new() -> Self {
        Self {
            transport: SeanceCli::default(),
            current_surface_id: EnvOverride::Env("SEANCE_SURFACE_ID"),
            current_panel_id: EnvOverride::Env("SEANCE_PANEL_ID"),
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
            current_panel_id: EnvOverride::Fixed(None),
        }
    }

    fn self_surface_id(&self) -> Option<String> {
        self.current_surface_id
            .resolve()
            .or_else(|| self.current_panel_id.resolve())
            .and_then(|raw| parse_surface_id(&raw))
    }
}

fn running_agent(transport: &impl SeanceTransport, surface: &SeanceSurface) -> Option<AgentStatus> {
    let agent = agent_from_title(&surface.title)?;
    if transport.shell_state(&surface.id) == SeanceShellState::Prompt {
        return None;
    }
    Some(AgentStatus::unknown_known(agent))
}

impl<T: SeanceTransport> AgentHost for SeanceHost<T> {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        "seance"
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let self_id = self.self_surface_id();
        let mut ranked = Vec::new();
        for surface in self.transport.surfaces() {
            if self_id.as_deref() == Some(surface.id.as_str()) {
                continue;
            }
            let Some(scope_match) = scope.match_cwd(&surface.cwd) else {
                continue;
            };
            let Some(status) = running_agent(&self.transport, &surface) else {
                continue;
            };
            let rank = (
                scope_match,
                surface.workspace_active,
                surface.focused,
                surface.selected,
            );
            ranked.push((rank, to_target(surface, status)));
        }
        rank_targets(ranked)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let wanted_id = parse_surface_id(target_hint)?;
        let surface = self
            .transport
            .surfaces()
            .into_iter()
            .find(|surface| surface.id == wanted_id)?;
        let status = running_agent(&self.transport, &surface)?;
        Some(to_target(surface, status))
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let wanted_id = parse_surface_id(id)?;
        let surface = self
            .transport
            .surfaces()
            .into_iter()
            .find(|surface| surface.id == wanted_id)?;
        running_agent(&self.transport, &surface)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let surface_id =
            parse_surface_id(id).ok_or_else(|| format!("invalid seance surface id: {id}"))?;
        self.transport.send_message(&surface_id, message)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::review::agent::{AgentLink, AgentState};

    struct FakeTransport {
        surfaces: Mutex<Vec<SeanceSurface>>,
        shell_states: Mutex<HashMap<String, SeanceShellState>>,
        shell_state_queries: Mutex<Vec<String>>,
        sent: Mutex<Vec<(String, String)>>,
    }

    impl FakeTransport {
        fn with(surfaces: Vec<SeanceSurface>) -> Self {
            Self {
                surfaces: Mutex::new(surfaces),
                shell_states: Mutex::new(HashMap::new()),
                shell_state_queries: Mutex::new(Vec::new()),
                sent: Mutex::new(Vec::new()),
            }
        }
    }

    impl SeanceTransport for FakeTransport {
        fn surfaces(&self) -> Vec<SeanceSurface> {
            self.surfaces.lock().unwrap().clone()
        }

        fn shell_state(&self, surface_id: &str) -> SeanceShellState {
            self.shell_state_queries
                .lock()
                .unwrap()
                .push(surface_id.to_string());
            self.shell_states
                .lock()
                .unwrap()
                .get(surface_id)
                .copied()
                .unwrap_or(SeanceShellState::Unknown)
        }

        fn send_message(&self, surface_id: &str, message: &str) -> Result<(), String> {
            self.sent
                .lock()
                .unwrap()
                .push((surface_id.to_string(), message.to_string()));
            Ok(())
        }
    }

    #[test]
    fn test_parses_seance_tree_ranks_candidates_and_filters_self_and_shell_prompts() {
        let tree = serde_json::json!({
            "windows": [{
                "workspaces": [
                    {
                        "id": 1,
                        "title": "lumiere",
                        "active": true,
                        "pane_groups": [{
                            "surfaces": [
                                {"id": 1, "title": "π - lumiere", "cwd": "/work", "focused": true, "selected": true},
                                {"id": 2, "title": "π - lumiere", "cwd": "/work", "focused": false, "selected": true},
                                {"id": 3, "title": "Claude Code", "cwd": "/work", "focused": false, "selected": false},
                                {"id": 4, "title": "zsh: ~/code/claude-skills", "cwd": "/work", "focused": false, "selected": false},
                                {"id": 0, "title": "codex", "cwd": "/work", "focused": false, "selected": false}
                            ]
                        }]
                    },
                    {
                        "id": 2,
                        "title": "api",
                        "active": false,
                        "pane_groups": [{
                            "surfaces": [
                                {"id": "5", "title": "OpenAI Codex", "cwd": "/work/api", "focused": true, "selected": true},
                                {"id": 6, "title": "✳ Claude Code", "cwd": "/elsewhere", "focused": true, "selected": true}
                            ]
                        }]
                    }
                ]
            }]
        });

        let surfaces = surfaces_from_tree(&tree);
        let transport = FakeTransport::with(surfaces);
        // Surface 3 has a stale Claude title after exiting back to a shell prompt.
        transport
            .shell_states
            .lock()
            .unwrap()
            .insert("3".to_string(), SeanceShellState::Prompt);

        let host = Arc::new(SeanceHost::with_transport(transport, Some("1".to_string())));
        let scope = ReviewScope::direct(vec![PathBuf::from("/work/api"), PathBuf::from("/work")]);

        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));
        link.attach(None, &scope);

        assert_eq!(link.host_name(), "seance");
        // Active workspace outranks a focused pane in an inactive workspace,
        // self surface ("1"), stale shell prompt ("3"), shell path title ("4"),
        // invalid ID ("0"), and out-of-scope surface ("6") are all excluded.
        assert_eq!(link.attached_id(), Some("2"));
        assert_eq!(link.label(), "pi");
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["2", "5"]);
        assert_eq!(link.known_candidates()[0].status.state, AgentState::Unknown);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "pi · lumiere / π - lumiere · /work"
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "codex · api / OpenAI Codex · /work/api"
        );
        // Non-agent surface "4" never triggered a read-screen shell_state query.
        assert!(!host
            .transport
            .shell_state_queries
            .lock()
            .unwrap()
            .contains(&"4".to_string()));
    }

    #[test]
    fn test_attach_send_and_detach_when_agent_exits_to_prompt() {
        let surface = SeanceSurface {
            id: "42".to_string(),
            workspace_title: "work".to_string(),
            workspace_active: true,
            title: "π - qemu".to_string(),
            cwd: PathBuf::from("/work/qemu"),
            focused: true,
            selected: true,
        };
        let host = Arc::new(SeanceHost::with_transport(
            FakeTransport::with(vec![surface]),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work/qemu"));
        let scope = ReviewScope::direct(vec![PathBuf::from("/work/qemu")]);

        link.attach(Some(" 42 "), &scope);
        assert_eq!(link.attached_id(), Some("42"));
        assert_eq!(link.label(), "pi");
        assert_eq!(link.send_comments("you: check?", false), Ok(()));
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);
        assert_eq!(host.transport.sent.lock().unwrap()[0].0, "42");

        // Agent exits back to shell prompt while OSC title remains stale -> refuses send & detaches.
        host.transport
            .shell_states
            .lock()
            .unwrap()
            .insert("42".to_string(), SeanceShellState::Prompt);
        assert_eq!(
            link.send_comments("you: more?", false).unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);

        // Invalid surface IDs fail cleanly instead of being passed to CLI flags.
        assert!(host.find_agent("--socket").is_none());
        assert!(host.inspect_agent("0").is_none());
        assert!(host.send_message("--socket", "hi").is_err());
    }

    #[test]
    fn test_title_matching_and_protocol_helpers() {
        for (title, expected) in [
            ("π", Some(KnownAgent::Pi)),
            ("π - qemu", Some(KnownAgent::Pi)),
            ("pi", Some(KnownAgent::Pi)),
            ("pi - repo", Some(KnownAgent::Pi)),
            ("pi: repo", Some(KnownAgent::Pi)),
            ("pi-coding-agent", Some(KnownAgent::Pi)),
            ("Claude Code", Some(KnownAgent::Claude)),
            ("✳ Claude Code", Some(KnownAgent::Claude)),
            ("⠋ claude — repo", Some(KnownAgent::Claude)),
            ("claude-code", Some(KnownAgent::Claude)),
            ("OpenAI Codex", Some(KnownAgent::Codex)),
            ("codex", Some(KnownAgent::Codex)),
            ("OpenCode — lumiere", Some(KnownAgent::OpenCode)),
            ("Antigravity", Some(KnownAgent::Agy)),
            ("Mistral Vibe", Some(KnownAgent::Vibe)),
            ("hermes", Some(KnownAgent::Hermes)),
            ("grok-build", Some(KnownAgent::Grok)),
            // Shell prompts, paths, editors, and unrelated project names must never match.
            ("bash", None),
            ("~/code/claude-skills", None),
            ("/home/u/codex", None),
            ("user@host: ~/code/vibe", None),
            ("vim src/claude.rs", None),
            ("nvim ~/code/agy/README.md", None),
            ("pi-hole", None),
            ("claude-skills", None),
            ("vibe-coding", None),
        ] {
            assert_eq!(agent_from_title(title), expected, "title: {title}");
        }

        assert!(has_paste_capability(&serde_json::json!({
            "methods": ["surface.send_text", "surface.paste_text"]
        })));
        assert!(!has_paste_capability(&serde_json::json!({
            "methods": ["surface.send_text"]
        })));
        assert!(cli_supports_paste(
            "  send TEXT\n  paste  Paste stdin text\n"
        ));
        assert!(!cli_supports_paste("  send TEXT\n  send-key KEY\n"));
        assert_eq!(
            shell_state_from_json(&serde_json::json!({"shell_state": "prompt"})),
            SeanceShellState::Prompt
        );
        assert_eq!(
            shell_state_from_json(&serde_json::json!({"shell_state": "running"})),
            SeanceShellState::Running
        );
        assert_eq!(
            shell_state_from_json(&serde_json::json!({})),
            SeanceShellState::Unknown
        );
        assert_eq!(split_utf8_chunks("aé🚀b", 4), vec!["aé", "🚀", "b"]);
    }
}
