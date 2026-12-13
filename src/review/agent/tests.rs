use std::sync::Mutex;
use std::time::Duration;

use super::*;

struct FakeHost {
    targets: Mutex<Vec<AgentTarget>>,
    sent: Mutex<Vec<(String, String)>>,
    state_after_send: Mutex<Option<AgentState>>,
}

impl FakeHost {
    fn with(targets: Vec<AgentTarget>) -> Arc<Self> {
        Arc::new(Self {
            targets: Mutex::new(targets),
            sent: Mutex::new(Vec::new()),
            state_after_send: Mutex::new(None),
        })
    }
}

impl AgentHost for FakeHost {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let targets = self.targets.lock().unwrap();
        let matched = targets
            .iter()
            .filter_map(|target| Some((scope.match_cwd(&target.cwd)?, target.clone())));
        rank_targets(matched)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        self.targets
            .lock()
            .unwrap()
            .iter()
            .find(|target| target.id == target_hint)
            .cloned()
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        self.targets
            .lock()
            .unwrap()
            .iter()
            .find(|target| target.id == id)
            .map(|target| target.status.clone())
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        self.sent
            .lock()
            .unwrap()
            .push((id.to_string(), message.to_string()));
        if let Some(next_state) = self.state_after_send.lock().unwrap().clone() {
            if let Some(target) = self
                .targets
                .lock()
                .unwrap()
                .iter_mut()
                .find(|target| target.id == id)
            {
                target.status.state = next_state;
            }
        }
        Ok(())
    }
}

fn make_target(id: &str, app: &str, state: AgentState, cwd: &str) -> AgentTarget {
    AgentTarget::live(
        id.to_string(),
        "work".to_string(),
        PathBuf::from(cwd),
        AgentStatus::new(app, state),
    )
}

fn make_session_target(
    id: &str,
    app: &str,
    summary: &str,
    cwd: &str,
    fork_status: ForkStatus,
    resume_command: Option<&str>,
) -> AgentTarget {
    AgentTarget {
        id: id.to_string(),
        location: summary.to_string(),
        cwd: PathBuf::from(cwd),
        status: AgentStatus::new(app, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: summary.to_string(),
            updated_at: Some(1_700_000_000),
            is_new: false,
            resume_command: resume_command.map(ToString::to_string),
            fork_status,
        }),
    }
}

#[test]
fn test_agent_state_roundtrip_and_unknown_label_omission() {
    for (raw, expected) in [
        ("idle", AgentState::Idle),
        ("working", AgentState::Working),
        ("blocked", AgentState::Blocked),
        ("done", AgentState::Done),
        ("error", AgentState::Error),
        ("", AgentState::Unknown),
        ("custom", AgentState::Other("custom".to_string())),
    ] {
        let parsed = AgentState::parse(raw);
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_str(), raw);
    }

    assert_eq!(AgentState::parse(" Working "), AgentState::Working);
    assert_eq!(AgentState::parse("BLOCKED"), AgentState::Blocked);
    assert_eq!(AgentState::parse("unknown"), AgentState::Unknown);
    assert_eq!(AgentState::parse(" Unknown "), AgentState::Unknown);
    assert_eq!(
        AgentState::parse(" Custom "),
        AgentState::Other("custom".to_string())
    );

    let target = make_target("t1", "codex", AgentState::Unknown, "/work");
    assert_eq!(target.picker_label(), "codex · work · /work");

    let host = FakeHost::with(vec![target]);
    let mut link = AgentLink::new(host, PathBuf::from("/work"));
    link.attach(None, &ReviewScope::direct(vec![PathBuf::from("/work")]));
    assert_eq!(link.host_name(), "fake");
    assert_eq!(link.label(), "codex");
}

#[test]
fn test_label_lifecycle_and_send_safety() {
    let host = FakeHost::with(vec![make_target(
        "agent",
        "codex",
        AgentState::Idle,
        "/work",
    )]);
    let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));
    assert!(!link.has_searched());
    assert_eq!(link.label(), "finding agent");

    link.attach(None, &ReviewScope::direct(vec![PathBuf::from("/work")]));
    assert_eq!(link.label(), "codex idle");

    // Blocked agent refuses send without typing.
    host.targets.lock().unwrap()[0].status.state = AgentState::Blocked;
    assert_eq!(
        link.send_comments("you: why?", false).unwrap_err(),
        "codex is waiting for you"
    );
    assert!(host.sent.lock().unwrap().is_empty());
    assert_eq!(link.label(), "codex blocked");

    // Unblocked agent receives sanitized message.
    host.targets.lock().unwrap()[0].status.state = AgentState::Idle;
    let comments = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?\x1b[201~";
    assert_eq!(link.send_comments(comments, false), Ok(()));
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1.contains("--author codex --body"));
    assert!(sent[0]
        .1
        .ends_with("## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?[201~"));
    assert!(!sent[0].1.contains("<!-- lumiere:v1 "));
    drop(sent);

    // Live agent in Error state (e.g. OSC 7501 after a failed turn) still accepts comments.
    host.targets.lock().unwrap()[0].status.state = AgentState::Error;
    assert_eq!(link.send_comments("you: retry?", false), Ok(()));
    assert_eq!(host.sent.lock().unwrap().len(), 2);

    // Exited agent drops link without typing.
    host.targets.lock().unwrap().clear();
    assert_eq!(
        link.send_comments("you: more?", false).unwrap_err(),
        "the pane no longer runs codex"
    );
    assert!(!link.is_attached());
    assert_eq!(link.label(), "no agent");
}

#[test]
fn test_message_earlier_comments_shell_quoting_and_command_resolution() {
    let first = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?";
    let follow_up = "## Thread 1a2b · a.rs line 2 (RIGHT) · earlier comments: 2\n\nyou: ok";
    assert!(
        !message_for_agent(Path::new("/work"), first, Some("pi"), false).contains("thread show")
    );
    assert!(
        message_for_agent(Path::new("/work"), first, Some("antigravity"), false)
            .contains("--author agy --body")
    );
    assert!(
        message_for_agent(Path::new("/work"), first, Some("claude-code"), false)
            .contains("--author claude --body")
    );
    assert!(
        message_for_agent(Path::new("/work"), first, Some("grok-build"), false)
            .contains("--author grok --body")
    );
    assert!(!message_for_agent(Path::new("/work"), first, None, false).contains("--author"));
    assert!(message_for_agent(Path::new("/work"), follow_up, None, true)
        .contains("thread show <thread-id> --repo '/work'"));

    // Structured flag drives the `thread show` hint rather than sniffing prose.
    assert!(!message_for_agent(Path::new("/work"), follow_up, None, false).contains("thread show"));

    // Single quotes in `--repo` and binary paths are shell-escaped, `Earlier comments` sits
    // on its own header line, and the versioned metadata trailer is emitted only for Pi.
    let non_pi_msg = message_for_agent(Path::new("/Users/bob's/repo"), follow_up, None, true);
    assert!(non_pi_msg.contains("--repo '/Users/bob'\\''s/repo'"));
    assert!(non_pi_msg.contains("\nEarlier comments of a thread: "));
    assert!(non_pi_msg.contains("thread show <thread-id> --repo '/Users/bob'\\''s/repo'"));
    assert!(!non_pi_msg.contains("<!-- lumiere:v1 "));
    assert!(
        !message_for_agent(Path::new("/work"), first, Some("claude-code"), false)
            .contains("<!-- lumiere:v1 ")
    );

    let pi_msg = message_for_agent(Path::new("/Users/bob's/repo"), follow_up, Some("pi"), true);
    let trailer_line = pi_msg.lines().last().unwrap();
    let trailer_json = trailer_line
        .strip_prefix("<!-- lumiere:v1 ")
        .and_then(|rest| rest.strip_suffix(" -->"))
        .expect("versioned lumiere trailer for Pi");
    let parsed: Value = serde_json::from_str(trailer_json).unwrap();
    assert_eq!(parsed, serde_json::json!({ "repo": "/Users/bob's/repo" }));

    let installed = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let executable = installed.path().join("lumiere");
    std::fs::write(&executable, "").unwrap();
    std::fs::write(elsewhere.path().join("lumiere"), "").unwrap();
    let on_path = std::env::join_paths([installed.path(), elsewhere.path()]).unwrap();
    let shadowed = std::env::join_paths([elsewhere.path(), installed.path()]).unwrap();

    assert_eq!(command_for(&executable, Some(&on_path)), "lumiere");
    assert_eq!(
        command_for(&executable, Some(&shadowed)),
        format!("'{}'", executable.display())
    );
    assert_eq!(
        command_for(&executable, None),
        format!("'{}'", executable.display())
    );
    assert_eq!(
        command_for(Path::new("/opt/bob's/lumiere"), None),
        "'/opt/bob'\\''s/lumiere'"
    );
}

#[test]
fn test_match_osc_record_enforces_ownership_and_stale_state_guards() {
    assert_eq!(
        match_osc_record(
            " Claude-Code ",
            " Done ",
            OscOwnership::ConfirmedForegroundProcess
        ),
        Some(AgentStatus::known(KnownAgent::Claude, AgentState::Done))
    );
    assert_eq!(
        match_osc_record("cargo", "working", OscOwnership::ConfirmedForegroundProcess),
        None
    );

    assert_eq!(
        match_osc_record("", "BLOCKED", OscOwnership::ForegroundAgent(KnownAgent::Pi)),
        Some(AgentStatus::known(KnownAgent::Pi, AgentState::Blocked))
    );
    assert_eq!(
        match_osc_record(
            "pi",
            "blocked",
            OscOwnership::ForegroundAgent(KnownAgent::Codex)
        ),
        None
    );

    assert_eq!(
        match_osc_record("Pi", "Working", OscOwnership::NonShellForeground),
        Some(AgentStatus::known(KnownAgent::Pi, AgentState::Working))
    );
    assert_eq!(
        match_osc_record("pi", "done", OscOwnership::NonShellForeground),
        None
    );
    assert_eq!(
        match_osc_record("pi", "error", OscOwnership::NonShellForeground),
        None
    );
    assert_eq!(
        match_osc_record("pi", "unknown", OscOwnership::NonShellForeground),
        None
    );
}

#[test]
fn test_agent_link_connect_polls_attach_refresh_and_ignores_stale_target_refresh() {
    let host = FakeHost::with(vec![
        make_target("second", "codex", AgentState::Idle, "/work"),
        make_target("first", "pi", AgentState::Idle, "/work"),
    ]);
    let mut link = AgentLink::connect(
        host.clone(),
        ReviewScope::direct(vec![PathBuf::from("/work")]),
        PathBuf::from("/work"),
        None,
        HeadlessPermissions::Auto,
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut attached = AgentPollUpdate::default();
    while Instant::now() < deadline {
        attached = link.poll();
        if attached.status_changed {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(attached.status_changed);
    assert!(attached.candidates_changed);
    assert_eq!(link.attached_id(), Some("second"));

    // Async refresh triggered by send_comments observes subsequent state transition.
    *host.state_after_send.lock().unwrap() = Some(AgentState::Working);
    assert_eq!(link.send_comments("you: check?", false), Ok(()));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut refreshed = AgentPollUpdate::default();
    while Instant::now() < deadline {
        refreshed = link.poll();
        if refreshed.status_changed {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(refreshed.status_changed);
    assert!(!refreshed.candidates_changed);
    assert_eq!(link.label(), "codex working");

    // A stale refresh for a different target does not overwrite the attached target.
    assert!(!link.apply_refresh("first", None));
    assert_eq!(link.attached_id(), Some("second"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "exhaustive host detection precedence matrix"
)]
fn test_host_detection_precedence_and_noop_host() {
    let detect = |pairs: &[(&str, &str)]| {
        detect_host_kind_with(|key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_string())
        })
    };

    assert_eq!(detect(&[]), None);
    assert_eq!(detect(&[("REX_SESSION", ""), ("HERDR_ENV", "0")]), None);
    assert_eq!(detect(&[("REX_SESSION", "s1")]), Some(AgentHostKind::Rex));
    assert_eq!(detect(&[("REX_BLOCK", "b1")]), Some(AgentHostKind::Rex));
    assert_eq!(detect(&[("HERDR_ENV", "1")]), Some(AgentHostKind::Herdr));
    assert_eq!(
        detect(&[("HERDR_PANE_ID", "w1:p1")]),
        Some(AgentHostKind::Herdr)
    );
    assert_eq!(
        detect(&[("HERDR_SOCKET_PATH", "/tmp/herdr.sock")]),
        Some(AgentHostKind::Herdr)
    );
    // Nested mux: inner TERM_PROGRAM wins, and HERDR_* takes precedence if TERM_PROGRAM is unset.
    assert_eq!(
        detect(&[("REX_BLOCK", "b1"), ("TERM_PROGRAM", "herdr")]),
        Some(AgentHostKind::Herdr)
    );
    assert_eq!(
        detect(&[("REX_BLOCK", "b1"), ("HERDR_ENV", "1")]),
        Some(AgentHostKind::Herdr)
    );
    assert_eq!(
        detect(&[("HERDR_ENV", "1"), ("TERM_PROGRAM", "rex")]),
        Some(AgentHostKind::Rex)
    );
    // `hc` preserves the outer terminal's TERM_PROGRAM, so HC_* wins unless inside Herdr TUI.
    assert_eq!(
        detect(&[("HC_TERMINAL_ID", "t1")]),
        Some(AgentHostKind::HerdrCore)
    );
    assert_eq!(
        detect(&[
            ("HC_TERMINAL_ID", "t1"),
            ("REX_BLOCK", "b1"),
            ("TERM_PROGRAM", "rex")
        ]),
        Some(AgentHostKind::HerdrCore)
    );
    assert_eq!(
        detect(&[
            ("HC_TERMINAL_ID", "t1"),
            ("HERDR_ENV", "1"),
            ("TERM_PROGRAM", "herdr")
        ]),
        Some(AgentHostKind::Herdr)
    );

    assert_eq!(
        detect(&[("TMUX", "/tmp/tmux-1000/default,12,0")]),
        Some(AgentHostKind::Tmux)
    );
    assert_eq!(
        detect(&[
            ("REX_BLOCK", "b1"),
            ("TMUX", "/tmp/tmux-1000/default,12,0"),
            ("TERM_PROGRAM", "tmux")
        ]),
        Some(AgentHostKind::Tmux)
    );
    assert_eq!(
        detect(&[
            ("REX_BLOCK", "b1"),
            ("TMUX", "/tmp/tmux-1000/default,12,0"),
            ("TERM_PROGRAM", "rex")
        ]),
        Some(AgentHostKind::Rex)
    );
    assert_eq!(
        detect(&[
            ("HC_TERMINAL_ID", "t1"),
            ("TMUX", "/tmp/tmux-1000/default,12,0"),
            ("TERM_PROGRAM", "tmux")
        ]),
        Some(AgentHostKind::HerdrCore)
    );

    assert_eq!(detect(&[("ZELLIJ", "0")]), Some(AgentHostKind::Zellij));
    assert_eq!(
        detect(&[("ZELLIJ_SESSION_NAME", "work")]),
        Some(AgentHostKind::Zellij)
    );
    // Zellij preserves outer TERM_PROGRAM=rex, so ZELLIJ wins inside Rex.
    assert_eq!(
        detect(&[
            ("REX_BLOCK", "b1"),
            ("TERM_PROGRAM", "rex"),
            ("ZELLIJ", "0")
        ]),
        Some(AgentHostKind::Zellij)
    );
    // Inner tmux/herdr inside Zellij sets TERM_PROGRAM and wins over ZELLIJ.
    assert_eq!(
        detect(&[
            ("ZELLIJ", "0"),
            ("TMUX", "/tmp/tmux-1000/default,12,0"),
            ("TERM_PROGRAM", "tmux")
        ]),
        Some(AgentHostKind::Tmux)
    );
    assert_eq!(
        detect(&[
            ("ZELLIJ", "0"),
            ("HERDR_ENV", "1"),
            ("TERM_PROGRAM", "herdr")
        ]),
        Some(AgentHostKind::Herdr)
    );

    assert_eq!(
        detect(&[
            ("CMUX_SURFACE_ID", "surface:1"),
            ("TERM_PROGRAM", "ghostty")
        ]),
        Some(AgentHostKind::Cmux)
    );
    assert_eq!(
        detect(&[("CMUX_SOCKET_PATH", "/tmp/cmux.sock")]),
        Some(AgentHostKind::Cmux)
    );
    // Inner muxes nested inside cmux win over inherited CMUX_* variables.
    assert_eq!(
        detect(&[
            ("CMUX_SURFACE_ID", "surface:1"),
            ("TMUX", "/tmp/tmux-1000/default,12,0"),
            ("TERM_PROGRAM", "tmux")
        ]),
        Some(AgentHostKind::Tmux)
    );
    assert_eq!(
        detect(&[("CMUX_SURFACE_ID", "surface:1"), ("ZELLIJ", "0")]),
        Some(AgentHostKind::Zellij)
    );

    // Bare KITTY_WINDOW_ID without a remote-control socket does not auto-detect Kitty.
    assert_eq!(detect(&[("KITTY_WINDOW_ID", "1")]), None);
    assert_eq!(
        detect(&[
            ("KITTY_WINDOW_ID", "1"),
            ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123")
        ]),
        Some(AgentHostKind::Kitty)
    );
    // Inner muxes nested inside Kitty win over inherited KITTY_LISTEN_ON.
    assert_eq!(
        detect(&[
            ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123"),
            ("TMUX", "/tmp/tmux-1000/default,12,0"),
            ("TERM_PROGRAM", "tmux")
        ]),
        Some(AgentHostKind::Tmux)
    );
    assert_eq!(
        detect(&[("KITTY_LISTEN_ON", "unix:/tmp/kitty-123"), ("ZELLIJ", "0")]),
        Some(AgentHostKind::Zellij)
    );
    assert_eq!(
        detect(&[
            ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123"),
            ("REX_SESSION", "s1")
        ]),
        Some(AgentHostKind::Rex)
    );

    assert_eq!(
        detect(&[(
            "ITERM_SESSION_ID",
            "w0t0p0:11111111-2222-3333-4444-555555555555"
        )]),
        Some(AgentHostKind::Iterm2)
    );
    assert_eq!(
        detect(&[("TERM_PROGRAM", "iTerm.app")]),
        Some(AgentHostKind::Iterm2)
    );
    // Inner muxes nested inside iTerm2 win over inherited ITERM_SESSION_ID / TERM_PROGRAM.
    assert_eq!(
        detect(&[
            ("ITERM_SESSION_ID", "w0t0p0:uuid"),
            ("TERM_PROGRAM", "iTerm.app"),
            ("ZELLIJ", "0")
        ]),
        Some(AgentHostKind::Zellij)
    );
    assert_eq!(
        detect(&[
            ("ITERM_SESSION_ID", "w0t0p0:uuid"),
            ("TMUX", "/tmp/tmux-501/default,12,0"),
            ("TERM_PROGRAM", "tmux")
        ]),
        Some(AgentHostKind::Tmux)
    );
    assert_eq!(
        detect(&[
            ("ITERM_SESSION_ID", "w0t0p0:uuid"),
            ("TERM_PROGRAM", "iTerm.app"),
            ("HC_TERMINAL_ID", "t1")
        ]),
        Some(AgentHostKind::HerdrCore)
    );
    assert_eq!(
        detect(&[
            ("ITERM_SESSION_ID", "w0t0p0:uuid"),
            ("REX_SESSION", "s1"),
            ("TERM_PROGRAM", "rex")
        ]),
        Some(AgentHostKind::Rex)
    );
    assert_eq!(
        detect(&[
            ("ITERM_SESSION_ID", "w0t0p0:uuid"),
            ("CMUX_SURFACE_ID", "surface:1")
        ]),
        Some(AgentHostKind::Cmux)
    );
    assert_eq!(
        detect(&[
            ("ITERM_SESSION_ID", "w0t0p0:uuid"),
            ("KITTY_LISTEN_ON", "unix:/tmp/kitty-123")
        ]),
        Some(AgentHostKind::Kitty)
    );

    assert_eq!(
        resolve_host(Some(AgentHostKind::Rex), HeadlessPermissions::Auto).name(),
        "rex"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Herdr), HeadlessPermissions::Auto).name(),
        "herdr"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::HerdrCore), HeadlessPermissions::Auto).name(),
        "herdr-core"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Tmux), HeadlessPermissions::Auto).name(),
        "tmux"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Zellij), HeadlessPermissions::Auto).name(),
        "zellij"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Cmux), HeadlessPermissions::Auto).name(),
        "cmux"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Kitty), HeadlessPermissions::Auto).name(),
        "kitty"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Iterm2), HeadlessPermissions::Auto).name(),
        "iterm2"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Headless), HeadlessPermissions::Auto).name(),
        "headless"
    );

    let noop = resolve_host(Some(AgentHostKind::None), HeadlessPermissions::Auto);
    assert_eq!(noop.name(), "none");
    assert!(noop
        .list_agents(&ReviewScope::direct(vec![PathBuf::from("/work")]))
        .is_empty());
    assert!(noop.find_agent("w1:p1").is_none());
    assert!(noop.inspect_agent("w1:p1").is_none());
    assert!(noop.send_message("w1:p1", "hi").is_err());
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "end-to-end review scope matching and CLI timeout scenario"
)]
fn test_review_scope_matching_and_cli_timeout() {
    let workspace_dir = tempfile::tempdir().unwrap();
    let canonical_ws = workspace_dir.path().canonicalize().unwrap();
    let api_dir = canonical_ws.join("api");
    let api_sub = api_dir.join("sub");
    let web_dir = canonical_ws.join("web");
    std::fs::create_dir_all(&api_sub).unwrap();
    std::fs::create_dir_all(&web_dir).unwrap();

    let alias_dir = tempfile::tempdir().unwrap();
    let symlinked_sub = alias_dir.path().join("sub-link");
    let symlinked_ws = alias_dir.path().join("ws-link");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&api_sub, &symlinked_sub).unwrap();
        std::os::unix::fs::symlink(&canonical_ws, &symlinked_ws).unwrap();
    }

    // Single-repo mode: direct subtree matches outrank exact immediate-parent workspace matches,
    // while sibling repos and ancestors above the parent are rejected.
    let single_scope = ReviewScope::for_single_repo(
        api_dir.clone(),
        Some(api_sub.clone()),
        Some(Path::new("/home/alice")),
    );
    assert_eq!(single_scope.match_cwd(Path::new("")), None);
    assert_eq!(single_scope.match_cwd(&api_dir), Some(ScopeMatch::Direct));
    assert_eq!(single_scope.match_cwd(&api_sub), Some(ScopeMatch::Direct));
    assert_eq!(
        single_scope.match_cwd(&canonical_ws),
        Some(ScopeMatch::ParentWorkspace)
    );
    assert_eq!(
        single_scope.match_cwd(&PathBuf::from(format!("{}/", canonical_ws.display()))),
        Some(ScopeMatch::ParentWorkspace)
    );
    assert_eq!(single_scope.match_cwd(&web_dir), None);
    assert_eq!(single_scope.match_cwd(canonical_ws.parent().unwrap()), None);
    assert_eq!(single_scope.match_cwd(Path::new("/elsewhere")), None);
    #[cfg(unix)]
    {
        assert_eq!(
            single_scope.match_cwd(&symlinked_sub),
            Some(ScopeMatch::Direct)
        );
        assert_eq!(
            single_scope.match_cwd(&symlinked_ws),
            Some(ScopeMatch::ParentWorkspace)
        );
    }

    // Repos directly under `$HOME` (including symlinked `$HOME`) or `/` must never treat them
    // as a workspace.
    let under_home = ReviewScope::for_single_repo(
        PathBuf::from("/home/alice/my-repo"),
        None,
        Some(Path::new("/home/alice")),
    );
    assert_eq!(under_home.match_cwd(Path::new("/home/alice")), None);
    #[cfg(unix)]
    {
        let under_symlinked_home =
            ReviewScope::for_single_repo(api_dir.clone(), None, Some(&symlinked_ws));
        assert_eq!(under_symlinked_home.match_cwd(&canonical_ws), None);
    }

    let under_root = ReviewScope::for_single_repo(
        PathBuf::from("/my-repo"),
        None,
        Some(Path::new("/home/alice")),
    );
    assert_eq!(under_root.match_cwd(Path::new("/")), None);

    // Workspace mode: matches workspace root and child repos directly, never its own parent.
    let workspace_scope = ReviewScope::for_workspace(
        vec![api_dir.clone(), web_dir.clone()],
        Some(canonical_ws.clone()),
    );
    assert_eq!(
        workspace_scope.match_cwd(&canonical_ws),
        Some(ScopeMatch::Direct)
    );
    assert_eq!(
        workspace_scope.match_cwd(&api_dir),
        Some(ScopeMatch::Direct)
    );
    assert_eq!(
        workspace_scope.match_cwd(&api_sub),
        Some(ScopeMatch::Direct)
    );
    assert_eq!(
        workspace_scope.match_cwd(canonical_ws.parent().unwrap()),
        None
    );

    let mut ok_cmd = Command::new("cat");
    let output = run_cli_output(&mut ok_cmd, "cat", Some("hello"), Duration::from_secs(2))
        .expect("cat succeeds");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"hello");

    let mut slow_cmd = Command::new("sleep");
    slow_cmd.arg("5");
    let err = run_cli_output(&mut slow_cmd, "sleep", None, Duration::from_millis(60))
        .expect_err("slow command times out");
    assert_eq!(err, "sleep timed out");

    // Early child exit with large stdin preserves stderr instead of failing with EPIPE.
    let big_input = "x".repeat(128 * 1024);
    let mut early_exit = Command::new("sh");
    early_exit.args(["-c", "echo closed >&2; exit 1"]);
    let output = run_cli_output(
        &mut early_exit,
        "sh",
        Some(&big_input),
        Duration::from_secs(2),
    )
    .expect("early exit returns stderr output");
    assert!(!output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "closed");

    // Stalled child that ignores a large stdin payload still respects timeout.
    let mut stalled_stdin = Command::new("sleep");
    stalled_stdin.arg("5");
    let err = run_cli_output(
        &mut stalled_stdin,
        "sleep",
        Some(&big_input),
        Duration::from_millis(60),
    )
    .expect_err("stalled stdin times out");
    assert_eq!(err, "sleep timed out");

    // Shared target/location helpers.
    assert_eq!(SessionScope::Current.encode("p1"), "p1");
    assert_eq!(
        SessionScope::Named("work".to_string()).encode("p1"),
        "work\x1fp1"
    );
    assert_eq!(SessionScope::decode("p1"), (SessionScope::Current, "p1"));
    assert_eq!(
        SessionScope::decode("work\x1fp1"),
        (SessionScope::Named("work".to_string()), "p1")
    );
    assert_eq!(join_location(&["tab", "tab", "pane"], "fb"), "tab / pane");
    assert_eq!(join_location(&["", ""], "fb"), "fb");
}

struct FakeHeadlessHost {
    name: &'static str,
    sessions: Mutex<Vec<AgentTarget>>,
    attached: Mutex<Vec<(String, bool)>>,
    detached: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, String)>>,
    fail_attach: Mutex<Option<String>>,
    active_state: Mutex<AgentState>,
    events: Mutex<Vec<String>>,
    attach_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

impl FakeHeadlessHost {
    fn new(name: &'static str, sessions: Vec<AgentTarget>) -> Arc<Self> {
        Arc::new(Self {
            name,
            sessions: Mutex::new(sessions),
            attached: Mutex::new(Vec::new()),
            detached: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
            fail_attach: Mutex::new(None),
            active_state: Mutex::new(AgentState::Idle),
            events: Mutex::new(Vec::new()),
            attach_gate: Mutex::new(None),
        })
    }
}

struct SharedHost(Arc<FakeHeadlessHost>);

impl AgentHost for SharedHost {
    fn name(&self) -> &'static str {
        self.0.name
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        let targets = self.0.sessions.lock().unwrap();
        let matched = targets
            .iter()
            .filter_map(|target| Some((scope.match_cwd(&target.cwd)?, target.clone())));
        rank_targets(matched)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        self.0
            .sessions
            .lock()
            .unwrap()
            .iter()
            .find(|target| target.id == target_hint)
            .cloned()
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        let attached = self.0.attached.lock().unwrap();
        let active = attached
            .iter()
            .any(|(attached_id, _)| format!("{attached_id}-fork") == id || attached_id == id);
        if !active {
            return None;
        }
        Some(AgentStatus::new(
            self.0.name,
            self.0.active_state.lock().unwrap().clone(),
        ))
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        self.0
            .sent
            .lock()
            .unwrap()
            .push((id.to_string(), message.to_string()));
        Ok(())
    }

    fn attach_agent(
        &self,
        id: &str,
        _scope: &ReviewScope,
        force_new_fork: bool,
    ) -> Result<Option<AgentTarget>, String> {
        let gate = self.0.attach_gate.lock().unwrap().take();
        if let Some((entered_tx, release_rx)) = gate {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        }
        if let Some(error) = self.0.fail_attach.lock().unwrap().clone() {
            return Err(error);
        }
        self.0
            .attached
            .lock()
            .unwrap()
            .push((id.to_string(), force_new_fork));
        let fork_id = format!("{id}-fork");
        self.0
            .events
            .lock()
            .unwrap()
            .push(format!("attach:{fork_id}"));
        let resume = format!("{} --session {fork_id}", self.0.name);
        Ok(Some(make_session_target(
            &fork_id,
            self.0.name,
            "Forked session",
            "/work",
            ForkStatus::ResumableFork,
            Some(&resume),
        )))
    }

    fn detach_agent(&self, id: &str) {
        self.0.detached.lock().unwrap().push(id.to_string());
        self.0.events.lock().unwrap().push(format!("detach:{id}"));
    }
}

#[test]
fn test_composite_host_prefix_routing_attach_detach_and_drop() {
    let scope = ReviewScope::direct(vec![PathBuf::from("/work")]);
    let live = FakeHost::with(vec![make_target("pane-1", "pi", AgentState::Idle, "/work")]);
    let pi = FakeHeadlessHost::new(
        "pi",
        vec![make_session_target(
            "s1",
            "pi",
            "Refactor auth",
            "/work",
            ForkStatus::ResumableFork,
            None,
        )],
    );
    let claude = FakeHeadlessHost::new(
        "claude",
        vec![make_session_target(
            "c1",
            "claude",
            "Fix tests",
            "/work",
            ForkStatus::ParentUpdated,
            None,
        )],
    );

    let composite = composite::CompositeHost::new(
        Box::new(FakeHostProxy(live.clone())),
        vec![
            ("pi", Box::new(SharedHost(pi.clone()))),
            ("claude", Box::new(SharedHost(claude.clone()))),
        ],
    );

    let all = composite.list_agents(&scope);
    let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["live:pane-1", "pi:s1", "claude:c1"]);
    assert!(all[0].is_live());
    assert!(all[1].is_session());
    assert!(all[2].is_session());

    // Explicit harness prefix routes directly; bare hint prefers live, falls back to headless.
    assert_eq!(composite.find_agent("pi:s1").unwrap().id, "pi:s1");
    assert_eq!(composite.find_agent("pane-1").unwrap().id, "live:pane-1");
    assert_eq!(composite.find_agent("c1").unwrap().id, "claude:c1");

    // Attaching a headless target prefixes the returned fork target and detaches prior ones.
    let forked_pi = composite
        .attach_agent("pi:s1", &scope, false)
        .unwrap()
        .unwrap();
    assert_eq!(forked_pi.id, "pi:s1-fork");
    assert_eq!(forked_pi.resume_command(), Some("pi --session s1-fork"));
    assert_eq!(
        composite.inspect_agent("pi:s1-fork"),
        Some(AgentStatus::new("pi", AgentState::Idle))
    );
    composite.send_message("pi:s1-fork", "hello").unwrap();
    assert_eq!(pi.sent.lock().unwrap().len(), 1);

    // Switching to another headless harness detaches the active pi fork first.
    let forked_claude = composite
        .attach_agent("claude:c1", &scope, true)
        .unwrap()
        .unwrap();
    assert_eq!(forked_claude.id, "claude:c1-fork");
    assert_eq!(pi.detached.lock().unwrap().as_slice(), &["s1-fork"]);
    assert_eq!(
        claude.attached.lock().unwrap().as_slice(),
        &[("c1".to_string(), true)]
    );

    // Dropping CompositeHost detaches the still-active claude fork.
    drop(composite);
    assert_eq!(claude.detached.lock().unwrap().as_slice(), &["c1-fork"]);
}

struct FakeHostProxy(Arc<FakeHost>);

impl AgentHost for FakeHostProxy {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn list_agents(&self, scope: &ReviewScope) -> Vec<AgentTarget> {
        self.0.list_agents(scope)
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        self.0.find_agent(target_hint)
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        self.0.inspect_agent(id)
    }

    fn send_message(&self, id: &str, message: &str) -> Result<(), String> {
        self.0.send_message(id, message)
    }
}

fn poll_link_until(
    link: &mut AgentLink,
    mut predicate: impl FnMut(&AgentLink, &AgentPollUpdate) -> bool,
) -> AgentPollUpdate {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let update = link.poll();
        if predicate(link, &update) {
            return update;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for AgentLink poll condition");
}

#[test]
fn test_agent_link_skips_auto_attach_for_sessions_and_handles_async_session_lifecycle() {
    let scope = ReviewScope::direct(vec![PathBuf::from("/work")]);
    let pi = FakeHeadlessHost::new(
        "pi",
        vec![make_session_target(
            "s1",
            "pi",
            "Refactor auth",
            "/work",
            ForkStatus::ResumableFork,
            None,
        )],
    );
    let host: Arc<dyn AgentHost> = Arc::new(composite::CompositeHost::headless_only(vec![(
        "pi",
        Box::new(SharedHost(pi.clone())),
    )]));

    // Default startup never auto-spawns offline sessions.
    let mut link = AgentLink::connect(
        host.clone(),
        scope.clone(),
        PathBuf::from("/work"),
        None,
        HeadlessPermissions::ReadOnly,
    );
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    assert_eq!(link.known_candidates().len(), 1);
    assert!(!link.is_attached());
    assert_eq!(link.label(), "no agent");

    // Selecting a session spawns off-thread, transitions Starting -> Idle, and surfaces notice.
    let session = link.known_candidates()[0].clone();
    link.select_target(Some(session.clone()), true);
    assert_eq!(link.label(), "pi starting");
    assert!(link.is_working_headless());
    assert_eq!(
        link.send_comments("you: hi", false).unwrap_err(),
        "pi is still starting"
    );

    let attached_update = poll_link_until(&mut link, |_, u| u.notice.is_some());
    assert_eq!(
        attached_update.notice.as_deref(),
        Some("attached to pi session")
    );
    assert_eq!(link.attached_id(), Some("pi:s1-fork"));
    assert!(link.is_attached_session());
    assert_eq!(link.label(), "pi idle");
    assert_eq!(
        link.attached_target().and_then(AgentTarget::resume_command),
        Some("pi --session s1-fork")
    );
    assert_eq!(
        pi.attached.lock().unwrap().as_slice(),
        &[("s1".to_string(), true)]
    );

    // Headless session in Error state refuses sends.
    *pi.active_state.lock().unwrap() = AgentState::Error;
    assert_eq!(
        link.send_comments("you: hi", false).unwrap_err(),
        "pi stopped with an error"
    );
    *pi.active_state.lock().unwrap() = AgentState::Idle;

    // Failed attach clears target and surfaces error.
    *pi.fail_attach.lock().unwrap() = Some("pi binary not found".to_string());
    link.select_target(Some(session.clone()), true);
    let err_update = poll_link_until(&mut link, |_, u| u.error.is_some());
    assert_eq!(err_update.error.as_deref(), Some("pi binary not found"));
    assert!(!link.is_attached());

    // Explicit `--agent-target` for a session auto-attaches it on startup.
    *pi.fail_attach.lock().unwrap() = None;
    let mut explicit = AgentLink::connect(
        host,
        scope,
        PathBuf::from("/work"),
        Some("pi:s1".to_string()),
        HeadlessPermissions::Auto,
    );
    poll_link_until(&mut explicit, |l, _| l.attached_id() == Some("pi:s1-fork"));
}

#[test]
fn test_agent_link_detaches_superseded_and_pre_poll_headless_attaches() {
    let scope = ReviewScope::direct(vec![PathBuf::from("/work")]);
    let pi = FakeHeadlessHost::new(
        "pi",
        vec![make_session_target(
            "s1",
            "pi",
            "Refactor auth",
            "/work",
            ForkStatus::ResumableFork,
            None,
        )],
    );
    let host: Arc<dyn AgentHost> = Arc::new(composite::CompositeHost::headless_only(vec![(
        "pi",
        Box::new(SharedHost(pi.clone())),
    )]));
    let mut link = AgentLink::connect(
        host,
        scope,
        PathBuf::from("/work"),
        None,
        HeadlessPermissions::Auto,
    );
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    let session = link.known_candidates()[0].clone();

    // Gen-1 attach superseded mid-spawn by None + gen-2 of the same fork detaches gen 1
    // synchronously on the worker before gen 2 attaches (never killing gen 2 afterwards).
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *pi.attach_gate.lock().unwrap() = Some((entered_tx, release_rx));
    link.select_target(Some(session.clone()), false);
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    link.select_target(None, false);
    link.select_target(Some(session.clone()), false);
    let _ = release_tx.send(());

    poll_link_until(&mut link, |l, u| {
        u.notice.is_some() && l.attached_id() == Some("pi:s1-fork")
    });
    link.request_candidates();
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    assert_eq!(
        pi.events.lock().unwrap().as_slice(),
        &["attach:s1-fork", "detach:s1-fork", "attach:s1-fork"]
    );
    assert_eq!(link.attached_id(), Some("pi:s1-fork"));

    // Post-spawn/pre-poll detach: if attach_agent completes and queues SessionAttached
    // before the UI selects None prior to poll(), DetachActive still detaches the spawned fork.
    link.select_target(None, false);
    link.request_candidates();
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    pi.events.lock().unwrap().clear();

    link.select_target(Some(session), false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if pi.events.lock().unwrap().as_slice() == ["attach:s1-fork"] {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    link.select_target(None, false);
    link.request_candidates();
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    assert!(!link.is_attached());
    assert_eq!(
        pi.events.lock().unwrap().as_slice(),
        &["attach:s1-fork", "detach:s1-fork"]
    );
}
