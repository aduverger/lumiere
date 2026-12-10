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
    AgentTarget {
        id: id.to_string(),
        location: "work".to_string(),
        cwd: PathBuf::from(cwd),
        status: AgentStatus::new(app, state),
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

    assert_eq!(resolve_host(Some(AgentHostKind::Rex)).name(), "rex");
    assert_eq!(resolve_host(Some(AgentHostKind::Herdr)).name(), "herdr");
    assert_eq!(
        resolve_host(Some(AgentHostKind::HerdrCore)).name(),
        "herdr-core"
    );
    assert_eq!(resolve_host(Some(AgentHostKind::Tmux)).name(), "tmux");
    assert_eq!(resolve_host(Some(AgentHostKind::Zellij)).name(), "zellij");
    assert_eq!(resolve_host(Some(AgentHostKind::Cmux)).name(), "cmux");
    assert_eq!(resolve_host(Some(AgentHostKind::Kitty)).name(), "kitty");
    assert_eq!(resolve_host(Some(AgentHostKind::Iterm2)).name(), "iterm2");

    let noop = resolve_host(Some(AgentHostKind::None));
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
