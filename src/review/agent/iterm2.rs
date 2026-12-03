//! iTerm2 (macOS) implementation of `AgentHost` using `osascript -l JavaScript` (JXA),
//! POSIX foreground-process inspection on session TTYs, and bracketed-paste delivery via
//! `session.write({ text, newline: false })`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use super::process::ProcessSnapshot;
use super::{
    bracketed_paste, cwd_in_review_roots, json_error_message, json_str, run_cli_output, AgentHost,
    AgentState, AgentStatus, AgentTarget, CLI_TIMEOUT,
};

const LIST_SESSIONS_JXA: &str = r#"
function run(argv) {
  var includeMetadata = argv.length === 0 || argv[0] !== "0";
  var targetId = argv.length > 1 ? String(argv[1] || "") : "";
  var app;
  try {
    app = Application("iTerm2");
  } catch (e) {
    try {
      app = Application("com.googlecode.iterm2");
    } catch (_) {
      return "[]";
    }
  }
  if (!app.running()) return "[]";
  var currentWindowId = null;
  if (!targetId) {
    try {
      var cw = app.currentWindow();
      if (cw) currentWindowId = cw.id();
    } catch (_) {}
  }
  var out = [];
  var windows = [];
  try { windows = app.windows(); } catch (_) {}
  for (var wi = 0; wi < windows.length; wi++) {
    var win = windows[wi];
    var winActive = false;
    var currentTabIndex = null;
    if (!targetId) {
      try {
        if (currentWindowId !== null) {
          winActive = win.id() === currentWindowId;
        } else {
          winActive = Boolean(win.frontmost());
        }
      } catch (_) {}
      try {
        var ct = win.currentTab();
        if (ct) currentTabIndex = ct.index();
      } catch (_) {}
    }
    var tabs = [];
    try { tabs = win.tabs(); } catch (_) {}
    for (var ti = 0; ti < tabs.length; ti++) {
      var tab = tabs[ti];
      var tabTitle = "";
      var tabActive = false;
      var currentSessionId = null;
      if (includeMetadata) {
        try { tabTitle = String(tab.title() || ""); } catch (_) {}
      }
      if (!targetId) {
        var tabIndex = null;
        try { tabIndex = tab.index(); } catch (_) {}
        tabActive = currentTabIndex !== null && tabIndex === currentTabIndex;
        try {
          var cs = tab.currentSession();
          if (cs) currentSessionId = String(cs.id() || "");
        } catch (_) {}
      }
      var sessions = [];
      try { sessions = tab.sessions(); } catch (_) {}
      for (var si = 0; si < sessions.length; si++) {
        var s = sessions[si];
        var sid = "";
        try { sid = String(s.id() || ""); } catch (_) {}
        if (!sid) continue;
        if (targetId && sid !== targetId) continue;
        var name = "";
        var tty = "";
        var path = "";
        var resolvedTabTitle = tabTitle;
        var atPrompt = false;
        try { tty = String(s.tty() || ""); } catch (_) {}
        try { atPrompt = Boolean(s.isAtShellPrompt()); } catch (_) {}
        if (includeMetadata) {
          try { name = String(s.name() || ""); } catch (_) {}
          try {
            var p = s.variable({ named: "path" });
            if (p) path = String(p);
          } catch (_) {}
          if (!resolvedTabTitle) {
            try {
              var t = s.variable({ named: "tab.title" });
              if (t) resolvedTabTitle = String(t);
            } catch (_) {}
          }
        }
        out.push({
          id: sid,
          name: name,
          tab_title: resolvedTabTitle,
          tty: tty,
          path: path,
          window_active: winActive,
          tab_active: tabActive,
          session_active: currentSessionId !== null && sid === currentSessionId,
          at_prompt: atPrompt
        });
        if (targetId) return JSON.stringify(out);
      }
    }
  }
  return JSON.stringify(out);
}
"#;

const SEND_TEXT_JXA: &str = r#"
function run(argv) {
  ObjC.import("Foundation");
  var targetId = argv.length > 0 ? String(argv[0] || "") : "";
  if (!targetId) throw new Error("missing iTerm2 session id");
  var app;
  try {
    app = Application("iTerm2");
  } catch (e) {
    app = Application("com.googlecode.iterm2");
  }
  if (!app.running()) throw new Error("iTerm2 is not running");
  var data = $.NSFileHandle.fileHandleWithStandardInput.readDataToEndOfFile;
  var nsText = $.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding);
  var text = nsText && !nsText.isNil() ? ObjC.unwrap(nsText) : "";
  var windows = app.windows();
  for (var wi = 0; wi < windows.length; wi++) {
    var tabs = [];
    try { tabs = windows[wi].tabs(); } catch (_) {}
    for (var ti = 0; ti < tabs.length; ti++) {
      var sessions = [];
      try { sessions = tabs[ti].sessions(); } catch (_) {}
      for (var si = 0; si < sessions.length; si++) {
        var s = sessions[si];
        var sid = "";
        try { sid = String(s.id() || ""); } catch (_) {}
        if (sid === targetId) {
          s.write({ text: text, newline: false });
          return "ok";
        }
      }
    }
  }
  throw new Error("iTerm2 session not found: " + targetId);
}
"#;

#[derive(Clone, Debug)]
struct Iterm2Session {
    id: String,
    name: String,
    tab_title: String,
    tty: Option<String>,
    path: PathBuf,
    window_active: bool,
    tab_active: bool,
    session_active: bool,
    at_prompt: bool,
}

trait Iterm2Transport: Send + Sync {
    fn list_sessions(&self, include_paths: bool, target_id: Option<&str>) -> Vec<Iterm2Session>;
    fn process_snapshot(&self) -> ProcessSnapshot;
    fn process_cwds(&self, pids: &[u32]) -> HashMap<u32, PathBuf>;
    fn send_text(&self, session_id: &str, payload: &str) -> Result<(), String>;
}

#[derive(Clone, Copy, Default)]
pub struct Iterm2Cli;

impl Iterm2Cli {
    fn run_jxa(
        script: &str,
        args: &[&str],
        stdin_data: Option<&str>,
    ) -> Result<std::process::Output, String> {
        let mut command = Command::new("osascript");
        command.args(["-l", "JavaScript", "-e", script, "--"]);
        command.args(args);
        run_cli_output(&mut command, "osascript", stdin_data, CLI_TIMEOUT)
    }
}

impl Iterm2Transport for Iterm2Cli {
    fn list_sessions(&self, include_paths: bool, target_id: Option<&str>) -> Vec<Iterm2Session> {
        let include_flag = if include_paths { "1" } else { "0" };
        let args: Vec<&str> = match target_id {
            Some(id) => vec![include_flag, id],
            None => vec![include_flag],
        };
        let Ok(output) = Self::run_jxa(LIST_SESSIONS_JXA, &args, None) else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) else {
            return Vec::new();
        };
        sessions_from_json(&value)
    }

    fn process_snapshot(&self) -> ProcessSnapshot {
        ProcessSnapshot::capture()
    }

    fn process_cwds(&self, pids: &[u32]) -> HashMap<u32, PathBuf> {
        if pids.is_empty() {
            return HashMap::new();
        }
        let pid_list = pids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut command = Command::new("lsof");
        command.args(["-a", "-d", "cwd", "-Ffn", "-p", &pid_list]);
        let Ok(output) = run_cli_output(&mut command, "lsof", None, CLI_TIMEOUT) else {
            return HashMap::new();
        };
        if output.stdout.is_empty() {
            return HashMap::new();
        }
        parse_lsof_cwds(&String::from_utf8_lossy(&output.stdout))
    }

    fn send_text(&self, session_id: &str, payload: &str) -> Result<(), String> {
        let output = Self::run_jxa(SEND_TEXT_JXA, &[session_id], Some(payload))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(json_error_message(
                &output.stderr,
                "osascript iTerm2 write failed",
            ))
        }
    }
}

fn normalize_session_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let guid = match trimmed.rsplit_once(':') {
        Some((_, suffix)) => suffix.trim(),
        None => trimmed,
    };
    (!guid.is_empty()).then_some(guid)
}

fn sessions_from_json(value: &Value) -> Vec<Iterm2Session> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let raw_id = json_str(entry, "id");
            let id = normalize_session_id(&raw_id)?.to_string();
            let tty = {
                let raw = json_str(entry, "tty");
                (!raw.is_empty()).then_some(raw)
            };
            Some(Iterm2Session {
                id,
                name: json_str(entry, "name"),
                tab_title: json_str(entry, "tab_title"),
                tty,
                path: PathBuf::from(json_str(entry, "path")),
                window_active: entry["window_active"].as_bool().unwrap_or(false),
                tab_active: entry["tab_active"].as_bool().unwrap_or(false),
                session_active: entry["session_active"].as_bool().unwrap_or(false),
                at_prompt: entry["at_prompt"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

fn parse_lsof_cwds(output: &str) -> HashMap<u32, PathBuf> {
    let mut cwds = HashMap::new();
    let mut current_pid: Option<u32> = None;
    let mut in_cwd = false;

    for line in output.lines() {
        if let Some(pid_str) = line.strip_prefix('p') {
            current_pid = pid_str.trim().parse::<u32>().ok();
            in_cwd = false;
        } else if let Some(fd) = line.strip_prefix('f') {
            in_cwd = fd.trim() == "cwd";
        } else if let Some(path) = line.strip_prefix('n') {
            if in_cwd && !path.is_empty() {
                if let Some(pid) = current_pid {
                    cwds.insert(pid, PathBuf::from(path));
                }
            }
            in_cwd = false;
        }
    }
    cwds
}

fn running_agent(
    session: &Iterm2Session,
    snapshot: &ProcessSnapshot,
) -> Option<(AgentStatus, u32)> {
    if session.at_prompt {
        return None;
    }
    let tty = session.tty.as_deref()?;
    let (app, pid) = snapshot.foreground_agent_with_pid(None, Some(tty))?;
    Some((
        AgentStatus {
            app: app.to_string(),
            state: AgentState::Unknown,
            updated_at: String::new(),
        },
        pid,
    ))
}

fn location_for(session: &Iterm2Session) -> String {
    let primary = if !session.tab_title.is_empty() {
        session.tab_title.as_str()
    } else if !session.name.is_empty() {
        session.name.as_str()
    } else {
        session.id.as_str()
    };
    if !session.name.is_empty() && session.name != primary {
        format!("{primary} / {}", session.name)
    } else {
        primary.to_string()
    }
}

pub struct Iterm2Host<T = Iterm2Cli> {
    transport: T,
    current_session_id: Option<Option<String>>,
}

impl Iterm2Host<Iterm2Cli> {
    pub fn new() -> Self {
        Self {
            transport: Iterm2Cli,
            current_session_id: None,
        }
    }
}

impl Default for Iterm2Host<Iterm2Cli> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Iterm2Host<T> {
    #[cfg(test)]
    fn with_transport(transport: T, current_session_id: Option<String>) -> Self {
        Self {
            transport,
            current_session_id: Some(current_session_id),
        }
    }

    fn self_session_id(&self) -> Option<String> {
        let raw = match &self.current_session_id {
            Some(configured) => configured.clone(),
            None => std::env::var("ITERM_SESSION_ID").ok(),
        }?;
        normalize_session_id(&raw).map(str::to_string)
    }
}

impl<T: Iterm2Transport> AgentHost for Iterm2Host<T> {
    fn name(&self) -> &'static str {
        "iterm2"
    }

    fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget> {
        let self_id = self.self_session_id();
        let sessions: Vec<Iterm2Session> = self
            .transport
            .list_sessions(true, None)
            .into_iter()
            .filter(|session| {
                self_id.as_deref() != Some(session.id.as_str())
                    && !session.at_prompt
                    && session.tty.is_some()
            })
            .collect();
        if sessions.is_empty() {
            return Vec::new();
        }
        let snapshot = self.transport.process_snapshot();

        let mut matched = Vec::new();
        let mut missing_cwd_pids = Vec::new();
        let mut seen_pids = HashSet::new();

        for session in sessions {
            let Some((status, pid)) = running_agent(&session, &snapshot) else {
                continue;
            };
            if session.path.as_os_str().is_empty() && seen_pids.insert(pid) {
                missing_cwd_pids.push(pid);
            }
            matched.push((session, status, pid));
        }

        let fallback_cwds = if missing_cwd_pids.is_empty() {
            HashMap::new()
        } else {
            self.transport.process_cwds(&missing_cwd_pids)
        };

        let mut ranked = Vec::new();
        for (session, status, pid) in matched {
            let cwd = if !session.path.as_os_str().is_empty() {
                session.path.clone()
            } else {
                fallback_cwds.get(&pid).cloned().unwrap_or_default()
            };
            if !cwd_in_review_roots(&cwd, review_roots) {
                continue;
            }
            let rank = (
                session.window_active,
                session.tab_active,
                session.session_active,
            );
            let location = location_for(&session);
            ranked.push((
                rank,
                AgentTarget {
                    id: session.id,
                    location,
                    cwd,
                    status,
                },
            ));
        }

        ranked.sort_by_key(|item| Reverse(item.0));
        ranked.into_iter().map(|(_, target)| target).collect()
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        let target_id = normalize_session_id(target_hint)?;
        let session = self
            .transport
            .list_sessions(true, Some(target_id))
            .into_iter()
            .find(|session| session.id == target_id)?;
        if session.at_prompt || session.tty.is_none() {
            return None;
        }
        let snapshot = self.transport.process_snapshot();
        let (status, pid) = running_agent(&session, &snapshot)?;
        let cwd = if !session.path.as_os_str().is_empty() {
            session.path.clone()
        } else {
            self.transport
                .process_cwds(&[pid])
                .remove(&pid)
                .unwrap_or_default()
        };
        let location = location_for(&session);
        Some(AgentTarget {
            id: session.id,
            location,
            cwd,
            status,
        })
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let target_id = normalize_session_id(id)?;
        let session = self
            .transport
            .list_sessions(false, Some(target_id))
            .into_iter()
            .find(|session| session.id == target_id)?;
        if session.at_prompt || session.tty.is_none() {
            return None;
        }
        let snapshot = self.transport.process_snapshot();
        running_agent(&session, &snapshot).map(|(status, _)| status)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        let session_id =
            normalize_session_id(id).ok_or_else(|| format!("invalid iTerm2 session id: {id}"))?;
        self.transport
            .send_text(session_id, &bracketed_paste(message))?;
        self.transport.send_text(session_id, "\r")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::review::agent::AgentLink;

    struct FakeTransport {
        sessions: Mutex<Vec<Iterm2Session>>,
        ps_output: Mutex<String>,
        lsof_cwds: Mutex<HashMap<u32, PathBuf>>,
        sent: Mutex<Vec<(String, String)>>,
        send_error: Mutex<Option<String>>,
        list_calls: Mutex<Vec<(bool, Option<String>)>>,
        ps_calls: Mutex<usize>,
        cwd_calls: Mutex<Vec<Vec<u32>>>,
    }

    impl FakeTransport {
        fn with(
            sessions: Vec<Iterm2Session>,
            ps_output: &str,
            lsof_cwds: HashMap<u32, PathBuf>,
        ) -> Self {
            Self {
                sessions: Mutex::new(sessions),
                ps_output: Mutex::new(ps_output.to_string()),
                lsof_cwds: Mutex::new(lsof_cwds),
                sent: Mutex::new(Vec::new()),
                send_error: Mutex::new(None),
                list_calls: Mutex::new(Vec::new()),
                ps_calls: Mutex::new(0),
                cwd_calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl Iterm2Transport for FakeTransport {
        fn list_sessions(
            &self,
            include_paths: bool,
            target_id: Option<&str>,
        ) -> Vec<Iterm2Session> {
            self.list_calls
                .lock()
                .unwrap()
                .push((include_paths, target_id.map(str::to_string)));
            let all = self.sessions.lock().unwrap().clone();
            match target_id {
                Some(target) => all
                    .into_iter()
                    .filter(|session| session.id == target)
                    .collect(),
                None => all,
            }
        }

        fn process_snapshot(&self) -> ProcessSnapshot {
            *self.ps_calls.lock().unwrap() += 1;
            ProcessSnapshot::parse(&self.ps_output.lock().unwrap())
        }

        fn process_cwds(&self, pids: &[u32]) -> HashMap<u32, PathBuf> {
            self.cwd_calls.lock().unwrap().push(pids.to_vec());
            let map = self.lsof_cwds.lock().unwrap();
            pids.iter()
                .filter_map(|pid| map.get(pid).map(|cwd| (*pid, cwd.clone())))
                .collect()
        }

        fn send_text(&self, session_id: &str, payload: &str) -> Result<(), String> {
            if let Some(error) = self.send_error.lock().unwrap().clone() {
                return Err(error);
            }
            self.sent
                .lock()
                .unwrap()
                .push((session_id.to_string(), payload.to_string()));
            Ok(())
        }
    }

    #[test]
    fn test_normalizes_iterm_session_ids_and_parses_lsof_cwds() {
        assert_eq!(
            normalize_session_id("w0t0p1:11111111-2222-3333-4444-555555555555"),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(
            normalize_session_id("11111111-2222-3333-4444-555555555555"),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(normalize_session_id("w0t0p1:"), None);
        assert_eq!(normalize_session_id("   "), None);

        let lsof_output = "\
p210
fcwd
n/Users/alice/my repo/work
p410
ftxt
n/usr/bin/codex
fcwd
n/Users/alice/my repo/work/api
";
        let cwds = parse_lsof_cwds(lsof_output);
        assert_eq!(
            cwds.get(&210),
            Some(&PathBuf::from("/Users/alice/my repo/work"))
        );
        assert_eq!(
            cwds.get(&410),
            Some(&PathBuf::from("/Users/alice/my repo/work/api"))
        );
    }

    #[test]
    fn test_parses_iterm2_sessions_ranks_active_tab_and_falls_back_to_lsof_cwd() {
        let sessions_json = serde_json::json!([
            {
                "id": "AAAA-SELF",
                "name": "lumiere",
                "tab_title": "lumiere",
                "tty": "/dev/ttys001",
                "path": "/work",
                "window_active": true,
                "tab_active": true,
                "session_active": true,
                "at_prompt": false
            },
            {
                "id": "BBBB-PI",
                "name": "pi",
                "tab_title": "lumiere",
                "tty": "/dev/ttys002",
                "path": "/work",
                "window_active": true,
                "tab_active": true,
                "session_active": false,
                "at_prompt": false
            },
            {
                "id": "CCCC-SHELL",
                "name": "zsh",
                "tab_title": "lumiere",
                "tty": "/dev/ttys003",
                "path": "/work",
                "window_active": true,
                "tab_active": true,
                "session_active": false,
                "at_prompt": true
            },
            {
                "id": "DDDD-CODEX",
                "name": "codex",
                "tab_title": "api",
                "tty": "/dev/ttys004",
                "path": "",
                "window_active": true,
                "tab_active": false,
                "session_active": true,
                "at_prompt": false
            },
            {
                "id": "EEEE-OTHER",
                "name": "claude",
                "tab_title": "other",
                "tty": "/dev/ttys005",
                "path": "",
                "window_active": false,
                "tab_active": true,
                "session_active": true,
                "at_prompt": false
            }
        ]);

        let sessions = sessions_from_json(&sessions_json);
        let ps_output = "\
  100     1 ttys001  Ss+  lumiere diff
  200     1 ttys002  Ss   /bin/zsh
  210   200 ttys002  Sl+  node /usr/local/bin/pi
  300     1 ttys003  Ss+  /bin/zsh
  400     1 ttys004  Ss   /bin/zsh
  410   400 ttys004  S+   /opt/homebrew/bin/codex
  500     1 ttys005  S+   claude
";
        let lsof_cwds = HashMap::from([
            (410, PathBuf::from("/work/api")),
            (500, PathBuf::from("/elsewhere")),
        ]);
        let host = Arc::new(Iterm2Host::with_transport(
            FakeTransport::with(sessions, ps_output, lsof_cwds),
            Some("w0t0p0:AAAA-SELF".to_string()),
        ));
        let roots = vec![PathBuf::from("/work/api"), PathBuf::from("/work")];

        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));
        link.attach(None, &roots);

        assert_eq!(link.host_name(), "iterm2");
        // Sibling agent in the active tab outranks an active session in a background tab,
        // and only sessions missing iTerm2's `path` variable trigger `lsof`.
        assert_eq!(link.attached_id(), Some("BBBB-PI"));
        assert_eq!(link.label(), "pi");
        let ids: Vec<&str> = link
            .known_candidates()
            .iter()
            .map(|target| target.id.as_str())
            .collect();
        assert_eq!(ids, vec!["BBBB-PI", "DDDD-CODEX"]);
        assert_eq!(
            link.known_candidates()[0].picker_label(),
            "pi · lumiere / pi · /work"
        );
        assert_eq!(
            link.known_candidates()[1].picker_label(),
            "codex · api / codex · /work/api"
        );
        // Only PIDs 410 and 500 lacked `path`; PID 210 used iTerm2's Shell Integration path.
        assert_eq!(
            *host.transport.cwd_calls.lock().unwrap(),
            vec![vec![410, 500]]
        );
    }

    #[test]
    fn test_find_by_prefixed_session_id_bracketed_paste_and_exit_guards() {
        let session = Iterm2Session {
            id: "11111111-2222-3333-4444-555555555555".to_string(),
            name: "pi".to_string(),
            tab_title: "lumiere".to_string(),
            tty: Some("/dev/ttys002".to_string()),
            path: PathBuf::new(),
            window_active: true,
            tab_active: true,
            session_active: true,
            at_prompt: false,
        };
        let ps_running = "\
  200     1 ttys002  Ss   /bin/zsh
  210   200 ttys002  Sl+  node /usr/local/bin/pi
";
        let lsof_cwds = HashMap::from([(210, PathBuf::from("/work"))]);
        let host = Arc::new(Iterm2Host::with_transport(
            FakeTransport::with(vec![session], ps_running, lsof_cwds),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

        // Accepts full `w0t0p1:<UUID>` env format and normalizes to bare UUID.
        link.attach(
            Some("w0t0p1:11111111-2222-3333-4444-555555555555"),
            &[PathBuf::from("/work")],
        );
        assert_eq!(
            link.attached_id(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(link.label(), "pi");
        assert_eq!(link.known_candidates()[0].cwd, PathBuf::from("/work"));

        // Delivery wraps multiline text in bracketed paste followed by separate Enter (`\r`),
        // and inspect_agent skips both iTerm2 path queries and lsof.
        assert_eq!(link.send_comments("you: line 1\nline 2"), Ok(()));
        let sent = host.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, "11111111-2222-3333-4444-555555555555");
        assert!(sent[0].1.starts_with("\x1b[200~"));
        assert!(sent[0].1.ends_with("you: line 1\nline 2\x1b[201~"));
        assert_eq!(
            sent[1],
            (
                "11111111-2222-3333-4444-555555555555".to_string(),
                "\r".to_string()
            )
        );
        drop(sent);

        // Shell Integration `at_prompt = true` detaches even if ps output hasn't refreshed yet.
        host.transport.sessions.lock().unwrap()[0].at_prompt = true;
        assert_eq!(
            link.send_comments("you: more?").unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 2);

        // Re-attach with `at_prompt = false`, then exit process back to zsh -> detaches.
        host.transport.sessions.lock().unwrap()[0].at_prompt = false;
        let mut link2 = AgentLink::new(host.clone(), PathBuf::from("/work"));
        link2.attach(
            Some("11111111-2222-3333-4444-555555555555"),
            &[PathBuf::from("/work")],
        );
        assert!(link2.is_attached());
        *host.transport.ps_output.lock().unwrap() = "  200     1 ttys002  Ss+  /bin/zsh\n".into();
        assert_eq!(
            link2.send_comments("you: still there?").unwrap_err(),
            "the pane no longer runs pi"
        );
        assert!(!link2.is_attached());
        assert_eq!(host.transport.sent.lock().unwrap().len(), 2);

        // Only the two `find_agent` calls queried paths/lsof; all three `inspect_agent` refreshes skipped them.
        assert_eq!(
            *host.transport.list_calls.lock().unwrap(),
            vec![
                (
                    true,
                    Some("11111111-2222-3333-4444-555555555555".to_string())
                ),
                (
                    false,
                    Some("11111111-2222-3333-4444-555555555555".to_string())
                ),
                (
                    false,
                    Some("11111111-2222-3333-4444-555555555555".to_string())
                ),
                (
                    true,
                    Some("11111111-2222-3333-4444-555555555555".to_string())
                ),
                (
                    false,
                    Some("11111111-2222-3333-4444-555555555555".to_string())
                ),
            ]
        );
        assert_eq!(
            *host.transport.cwd_calls.lock().unwrap(),
            vec![vec![210], vec![210]]
        );
        // `at_prompt = true` short-circuited before spawning `ps` (4 `ps` calls across 5 lookups).
        assert_eq!(*host.transport.ps_calls.lock().unwrap(), 4);
    }

    #[test]
    fn test_send_failure_aborts_enter_and_empty_sessions_or_lsof_skip_extra_work() {
        let session = Iterm2Session {
            id: "AAAA-1".to_string(),
            name: "pi".to_string(),
            tab_title: "work".to_string(),
            tty: Some("/dev/ttys002".to_string()),
            path: PathBuf::new(),
            window_active: true,
            tab_active: true,
            session_active: true,
            at_prompt: false,
        };
        let ps_running = "  210   200 ttys002  Sl+  node /usr/local/bin/pi\n";

        // Missing `path` and empty `lsof` result filters the session out cleanly.
        let no_cwd_host = Iterm2Host::with_transport(
            FakeTransport::with(vec![session.clone()], ps_running, HashMap::new()),
            None,
        );
        assert!(no_cwd_host
            .list_agents(&[PathBuf::from("/work")])
            .is_empty());

        // Empty session list (e.g. iTerm2 closed or TCC denied) skips `ps`.
        let closed_host = Iterm2Host::with_transport(
            FakeTransport::with(Vec::new(), ps_running, HashMap::new()),
            None,
        );
        assert!(closed_host
            .list_agents(&[PathBuf::from("/work")])
            .is_empty());
        assert_eq!(*closed_host.transport.ps_calls.lock().unwrap(), 0);

        // Failed bracketed-paste write returns the error without sending `\r` or detaching.
        let mut with_path = session;
        with_path.path = PathBuf::from("/work");
        let host = Arc::new(Iterm2Host::with_transport(
            FakeTransport::with(vec![with_path], ps_running, HashMap::new()),
            None,
        ));
        let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));
        link.attach(Some("AAAA-1"), &[PathBuf::from("/work")]);
        assert!(link.is_attached());

        *host.transport.send_error.lock().unwrap() =
            Some("Not authorized to send Apple events to iTerm2".to_string());
        assert_eq!(
            link.send_comments("you: hi").unwrap_err(),
            "Not authorized to send Apple events to iTerm2"
        );
        assert!(link.is_attached());
        assert!(host.transport.sent.lock().unwrap().is_empty());
    }
}
