//! cmux implementation of `AgentHost` using the `cmux` CLI, POSIX foreground-process
//! inspection on surface TTYs, and `cmux paste --submit` (with cmux's built-in Draft/Dialog guard).

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::process::ProcessSnapshot;
use super::{
    join_location, json_str, run_cli_json, run_cli_text, AgentHost, AgentStatus, AgentTarget,
    EnvOverride, ReviewScope,
};

#[derive(Clone, Debug)]
struct CmuxSurface {
    id: String,
    surface_ref: String,
    surface_type: String,
    title: String,
    workspace_title: String,
    workspace_selected: bool,
    cwd: PathBuf,
    tty: Option<String>,
    focused: bool,
    selected: bool,
}

impl CmuxSurface {
    fn canonical_id(&self) -> &str {
        if self.id.is_empty() {
            &self.surface_ref
        } else {
            &self.id
        }
    }

    fn matches_hint(&self, hint: &str) -> bool {
        (!self.id.is_empty() && self.id == hint)
            || (!self.surface_ref.is_empty() && self.surface_ref == hint)
    }
}

trait CmuxTransport: Send + Sync {
    fn list_surfaces(&self, include_cwds: bool) -> Vec<CmuxSurface>;
    fn process_snapshot(&self) -> ProcessSnapshot;
    fn send_text(&self, surface_id: &str, message: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub struct CmuxCli;

impl CmuxCli {
    fn json(args: &[&str]) -> Option<Value> {
        let mut command = Command::new("cmux");
        command.args(["--id-format", "both"]);
        command.args(args);
        run_cli_json(&mut command, "cmux")
    }

    fn workspace_cwds(tree: &Value) -> HashMap<String, PathBuf> {
        let mut cwds = HashMap::new();
        let window_keys: Vec<String> = tree["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|window| {
                first_non_empty(&[json_str(window, "id"), json_str(window, "ref")])
            })
            .collect();

        if window_keys.is_empty() {
            if let Some(value) = Self::json(&["list-workspaces", "--json"]) {
                collect_workspace_cwds(&value, &mut cwds);
            }
            return cwds;
        }

        for window_key in window_keys {
            if let Some(value) = Self::json(&["--window", &window_key, "list-workspaces", "--json"])
            {
                collect_workspace_cwds(&value, &mut cwds);
            }
        }
        cwds
    }
}

impl CmuxTransport for CmuxCli {
    fn list_surfaces(&self, include_cwds: bool) -> Vec<CmuxSurface> {
        let Some(tree) = Self::json(&["tree", "--all", "--json"]) else {
            return Vec::new();
        };
        let cwds = if include_cwds {
            Self::workspace_cwds(&tree)
        } else {
            HashMap::new()
        };
        surfaces_from_tree(&tree, &cwds)
    }

    fn process_snapshot(&self) -> ProcessSnapshot {
        ProcessSnapshot::capture()
    }

    fn send_text(&self, surface_id: &str, message: &str) -> Result<(), String> {
        let mut command = Command::new("cmux");
        command.args(["paste", "--surface", surface_id, "--submit", "-"]);
        run_cli_text(&mut command, "cmux", Some(message), "cmux paste failed").map(|_| ())
    }
}

fn first_non_empty(candidates: &[String]) -> Option<String> {
    candidates.iter().find(|value| !value.is_empty()).cloned()
}

fn collect_workspace_cwds(value: &Value, cwds: &mut HashMap<String, PathBuf>) {
    for workspace in value["workspaces"].as_array().into_iter().flatten() {
        let dir = json_str(workspace, "current_directory");
        if dir.is_empty() {
            continue;
        }
        let path = PathBuf::from(dir);
        for key in [json_str(workspace, "id"), json_str(workspace, "ref")] {
            if !key.is_empty() {
                cwds.insert(key, path.clone());
            }
        }
    }
}

fn parse_surface(
    surface: &Value,
    workspace_title: &str,
    workspace_selected: bool,
    workspace_cwd: &Path,
) -> Option<CmuxSurface> {
    let id = json_str(surface, "id");
    let surface_ref = json_str(surface, "ref");
    if id.is_empty() && surface_ref.is_empty() {
        return None;
    }
    let cwd = [
        json_str(surface, "cwd"),
        json_str(surface, "current_directory"),
    ]
    .into_iter()
    .find(|dir| !dir.is_empty())
    .map_or_else(|| workspace_cwd.to_path_buf(), PathBuf::from);
    let raw_tty = json_str(surface, "tty");
    let tty = (!raw_tty.is_empty()).then_some(raw_tty);
    Some(CmuxSurface {
        id,
        surface_ref,
        surface_type: json_str(surface, "type"),
        title: json_str(surface, "title"),
        workspace_title: workspace_title.to_string(),
        workspace_selected,
        cwd,
        tty,
        focused: surface["focused"].as_bool().unwrap_or(false),
        selected: surface["selected"].as_bool().unwrap_or(false),
    })
}

fn surfaces_from_tree(tree: &Value, workspace_cwds: &HashMap<String, PathBuf>) -> Vec<CmuxSurface> {
    let mut surfaces = Vec::new();
    for window in tree["windows"].as_array().into_iter().flatten() {
        for workspace in window["workspaces"].as_array().into_iter().flatten() {
            let workspace_id = json_str(workspace, "id");
            let workspace_ref = json_str(workspace, "ref");
            let workspace_title = json_str(workspace, "title");
            let workspace_selected = workspace["selected"].as_bool().unwrap_or(false);
            let workspace_cwd = [&workspace_id, &workspace_ref]
                .into_iter()
                .filter(|key| !key.is_empty())
                .find_map(|key| workspace_cwds.get(key).cloned())
                .or_else(|| {
                    let dir = json_str(workspace, "current_directory");
                    (!dir.is_empty()).then(|| PathBuf::from(dir))
                })
                .unwrap_or_default();

            let pane_surfaces = workspace["panes"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|pane| pane["surfaces"].as_array().into_iter().flatten());
            for surface in pane_surfaces {
                if let Some(parsed) = parse_surface(
                    surface,
                    &workspace_title,
                    workspace_selected,
                    &workspace_cwd,
                ) {
                    surfaces.push(parsed);
                }
            }
        }
    }
    surfaces
}

fn running_agent(surface: &CmuxSurface, snapshot: &ProcessSnapshot) -> Option<AgentStatus> {
    if surface.surface_type != "terminal" {
        return None;
    }
    let tty = surface.tty.as_deref()?;
    let app = snapshot.foreground_agent(None, Some(tty))?;
    Some(AgentStatus::unknown(app))
}

fn location_for(surface: &CmuxSurface) -> String {
    let primary = if !surface.workspace_title.is_empty() {
        surface.workspace_title.as_str()
    } else if !surface.surface_ref.is_empty() {
        surface.surface_ref.as_str()
    } else {
        surface.canonical_id()
    };
    join_location(&[primary, &surface.title], "")
}

fn to_target(surface: CmuxSurface, snapshot: &ProcessSnapshot) -> Option<AgentTarget> {
    let status = running_agent(&surface, snapshot)?;
    let id = surface.canonical_id().to_string();
    let location = location_for(&surface);
    Some(AgentTarget {
        id,
        location,
        cwd: surface.cwd,
        status,
    })
}

pub struct CmuxHost<T = CmuxCli> {
    transport: T,
    current_surface_id: EnvOverride,
}

impl CmuxHost<CmuxCli> {
    pub fn new() -> Self {
        Self {
            transport: CmuxCli,
            current_surface_id: EnvOverride::Env("CMUX_SURFACE_ID"),
        }
    }
}

impl Default for CmuxHost<CmuxCli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> CmuxHost<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_surface_id: Option<String>) -> Self {
        Self {
            transport,
            current_surface_id: EnvOverride::Fixed(current_surface_id),
        }
    }
}

impl<T: CmuxTransport> AgentHost for CmuxHost<T> {
    fn name(&self) -> &'static str {
        "cmux"
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let self_id = self.current_surface_id.resolve();
        let candidates: Vec<_> = self
            .transport
            .list_surfaces(true)
            .into_iter()
            .filter_map(|surface| {
                if surface.surface_type != "terminal"
                    || surface.tty.is_none()
                    || self_id
                        .as_deref()
                        .is_some_and(|current| surface.matches_hint(current))
                {
                    return None;
                }
                let scope_match = scope.match_cwd(&surface.cwd)?;
                Some((scope_match, surface))
            })
            .collect();
        if candidates.is_empty() {
            return Vec::new();
        }
        let snapshot = self.transport.process_snapshot();
        let mut ranked = Vec::new();
        for (scope_match, surface) in candidates {
            let rank = (
                scope_match,
                surface.workspace_selected,
                surface.focused,
                surface.selected,
            );
            if let Some(target) = to_target(surface, &snapshot) {
                ranked.push((rank, target));
            }
        }
        ranked.sort_by_key(|item| Reverse(item.0));
        ranked.into_iter().map(|(_, target)| target).collect()
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let surface = self
            .transport
            .list_surfaces(true)
            .into_iter()
            .find(|surface| surface.matches_hint(target_hint))?;
        if surface.surface_type != "terminal" || surface.tty.is_none() {
            return None;
        }
        let snapshot = self.transport.process_snapshot();
        to_target(surface, &snapshot)
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let surface = self
            .transport
            .list_surfaces(false)
            .into_iter()
            .find(|surface| surface.matches_hint(id))?;
        if surface.surface_type != "terminal" || surface.tty.is_none() {
            return None;
        }
        let snapshot = self.transport.process_snapshot();
        running_agent(&surface, &snapshot)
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
        surfaces: Mutex<Vec<CmuxSurface>>,
        ps_output: Mutex<String>,
        sent: Mutex<Vec<(String, String)>>,
        send_error: Mutex<Option<String>>,
        include_cwds_calls: Mutex<Vec<bool>>,
        ps_calls: Mutex<usize>,
    }

    impl FakeTransport {
        fn with(surfaces: Vec<CmuxSurface>, ps_output: &str) -> Self {
            Self {
                surfaces: Mutex::new(surfaces),
                ps_output: Mutex::new(ps_output.to_string()),
                sent: Mutex::new(Vec::new()),
                send_error: Mutex::new(None),
                include_cwds_calls: Mutex::new(Vec::new()),
                ps_calls: Mutex::new(0),
            }
        }
    }

    impl CmuxTransport for FakeTransport {
        fn list_surfaces(&self, include_cwds: bool) -> Vec<CmuxSurface> {
            self.include_cwds_calls.lock().unwrap().push(include_cwds);
            self.surfaces.lock().unwrap().clone()
        }

        fn process_snapshot(&self) -> ProcessSnapshot {
            *self.ps_calls.lock().unwrap() += 1;
            ProcessSnapshot::parse(&self.ps_output.lock().unwrap())
        }

        fn send_text(&self, surface_id: &str, message: &str) -> Result<(), String> {
            if let Some(error) = self.send_error.lock().unwrap().clone() {
                return Err(error);
            }
            self.sent
                .lock()
                .unwrap()
                .push((surface_id.to_string(), message.to_string()));
            Ok(())
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "JSON fixture table covering cmux tree parsing and filtering"
    )]
    fn test_parses_cmux_tree_and_workspace_cwds_and_filters_agents() {
        let tree_json = serde_json::json!({
            "windows": [
                {
                    "id": "win-1",
                    "ref": "window:1",
                    "workspaces": [
                        {
                            "id": "ws-1",
                            "ref": "workspace:1",
                            "title": "lumiere",
                            "selected": true,
                            "panes": [
                                {
                                    "id": "pane-1",
                                    "ref": "pane:1",
                                    "focused": true,
                                    "surfaces": [
                                        {
                                            "id": "surf-self",
                                            "ref": "surface:1",
                                            "type": "terminal",
                                            "title": "lumiere",
                                            "focused": true,
                                            "selected": true,
                                            "tty": "/dev/ttys001"
                                        },
                                        {
                                            "id": "surf-pi",
                                            "ref": "surface:2",
                                            "type": "terminal",
                                            "title": "pi",
                                            "focused": false,
                                            "selected": true,
                                            "tty": "/dev/ttys002"
                                        },
                                        {
                                            "id": "surf-browser",
                                            "ref": "surface:3",
                                            "type": "browser",
                                            "title": "Docs",
                                            "focused": false,
                                            "selected": false,
                                            "tty": null
                                        },
                                        {
                                            "id": "surf-shell",
                                            "ref": "surface:4",
                                            "type": "terminal",
                                            "title": "zsh",
                                            "focused": false,
                                            "selected": false,
                                            "tty": "/dev/ttys003"
                                        }
                                    ]
                                }
                            ]
                        },
                        {
                            "ref": "workspace:2",
                            "title": "api",
                            "selected": false,
                            "panes": [
                                {
                                    "id": "pane-2",
                                    "ref": "pane:2",
                                    "focused": false,
                                    "surfaces": [
                                        {
                                            "ref": "surface:5",
                                            "type": "terminal",
                                            "title": "codex",
                                            "focused": true,
                                            "selected": true,
                                            "tty": "/dev/ttys004"
                                        }
                                    ]
                                }
                            ]
                        },
                        {
                            "id": "ws-other",
                            "ref": "workspace:3",
                            "title": "other",
                            "selected": false,
                            "panes": [
                                {
                                    "id": "pane-3",
                                    "ref": "pane:3",
                                    "focused": false,
                                    "surfaces": [
                                        {
                                            "id": "surf-other",
                                            "ref": "surface:6",
                                            "type": "terminal",
                                            "title": "claude",
                                            "focused": true,
                                            "selected": true,
                                            "tty": "/dev/ttys005"
                                        }
                                    ]
                                }
                            ]
                        }
                    ]
                }
            ]
        });
        let workspaces_json = serde_json::json!({
            "window_id": "win-1",
            "workspaces": [
                {"id": "ws-1", "ref": "workspace:1", "current_directory": "/work"},
                {"ref": "workspace:2", "current_directory": "/work/api"},
                {"id": "ws-other", "ref": "workspace:3", "current_directory": "/elsewhere"}
            ]
        });
        let mut cwds = HashMap::new();
        collect_workspace_cwds(&workspaces_json, &mut cwds);
        let surfaces = surfaces_from_tree(&tree_json, &cwds);

        let ps_output = "\
  100     1 ttys001  Ss+  lumiere diff
  200     1 ttys002  Ss   /bin/zsh
  210   200 ttys002  Sl+  node /usr/local/bin/pi
  300     1 ttys003  Ss+  /bin/zsh
  400     1 ttys004  Ss   /bin/zsh
  410   400 ttys004  S+   /opt/homebrew/bin/codex
  500     1 ttys005  S+   claude
";
        let host = Arc::new(CmuxHost::with_transport(
            FakeTransport::with(surfaces, ps_output),
            Some("surf-self".to_string()),
        ));
        let roots = ReviewScope::direct(vec![PathBuf::from("/work/api"), PathBuf::from("/work")]);

        let mut link = AgentLink::new(host, PathBuf::from("/work"));
        link.attach(None, &roots);

        assert_eq!(link.host_name(), "cmux");
        // Sibling agent in the selected workspace outranks a focused agent in a background workspace,
        // and ref-only workspaces/surfaces still resolve their CWD and ID.
        assert_eq!(link.attached_id(), Some("surf-pi"));
        assert_eq!(link.label(), "pi");
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["surf-pi", "surface:5"]);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "pi · lumiere / pi · /work"
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "codex · api / codex · /work/api"
        );
    }

    #[test]
    fn test_find_by_ref_or_uuid_draft_guard_error_and_exit_guard() {
        let surface = CmuxSurface {
            id: "11111111-2222-3333-4444-555555555555".to_string(),
            surface_ref: "surface:2".to_string(),
            surface_type: "terminal".to_string(),
            title: "pi".to_string(),
            workspace_title: "lumiere".to_string(),
            workspace_selected: true,
            cwd: PathBuf::from("/work"),
            tty: Some("/dev/ttys002".to_string()),
            focused: true,
            selected: true,
        };
        let ps_running = "\
  200     1 ttys002  Ss   /bin/zsh
  210   200 ttys002  Sl+  node /usr/local/bin/pi
";
        let host = Arc::new(CmuxHost::with_transport(
            FakeTransport::with(vec![surface], ps_running),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        // Attach via ref ("surface:2") -> resolves to canonical UUID.
        link.attach(
            Some("surface:2"),
            &ReviewScope::direct(vec![PathBuf::from("/work")]),
        );
        assert_eq!(
            link.attached_id(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(link.label(), "pi");

        // Server-side cmux Draft/Dialog guard error surfaces cleanly without detaching.
        *host.transport.send_error.lock().unwrap() =
            Some("surface:2 has an open permission dialog".to_string());
        assert_eq!(
            link.send_comments("you: check?").unwrap_err(),
            "surface:2 has an open permission dialog"
        );
        assert!(link.is_attached());

        // Clear guard error -> delivery succeeds targeting canonical UUID without re-querying CWDs.
        *host.transport.send_error.lock().unwrap() = None;
        assert_eq!(link.send_comments("you: check?"), Ok(()));
        assert_eq!(
            *host.transport.include_cwds_calls.lock().unwrap(),
            vec![true, false, false]
        );
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);
        assert_eq!(
            host.transport.sent.lock().unwrap()[0].0,
            "11111111-2222-3333-4444-555555555555"
        );

        // Agent exits back to zsh -> detaches and refuses to send.
        *host.transport.ps_output.lock().unwrap() = "  200     1 ttys002  Ss+  /bin/zsh\n".into();
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 1);

        // Missing or non-terminal surfaces skip spawning `ps`.
        let empty_host = CmuxHost::with_transport(FakeTransport::with(Vec::new(), ""), None);
        assert!(empty_host
            .list_agents(&ReviewScope::direct(vec![PathBuf::from("/work")]))
            .is_empty());
        assert!(empty_host.inspect_agent("surface:9").is_none());
        assert_eq!(*empty_host.transport.ps_calls.lock().unwrap(), 0);
    }
}
