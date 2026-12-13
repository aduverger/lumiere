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
            fork_status,
            parent_id: None,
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
    let shell_msg = |path: &str, body: &str, author: Option<&str>, earlier: bool| {
        message_for_agent(Path::new(path), body, author, earlier, PromptMode::ShellCli)
    };
    let first = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?";
    let follow_up = "## Thread 1a2b · a.rs line 2 (RIGHT) · earlier comments: 2\n\nyou: ok";
    assert!(!shell_msg("/work", first, Some("pi"), false).contains("thread show"));
    assert!(shell_msg("/work", first, Some("antigravity"), false).contains("--author agy --body"));
    assert!(
        shell_msg("/work", first, Some("claude-code"), false).contains("--author claude --body")
    );
    assert!(shell_msg("/work", first, Some("grok-build"), false).contains("--author grok --body"));
    assert!(!shell_msg("/work", first, None, false).contains("--author"));
    assert!(shell_msg("/work", follow_up, None, true)
        .contains("thread show <thread-id> --repo '/work'"));

    // Structured flag drives the `thread show` hint rather than sniffing prose.
    assert!(!shell_msg("/work", follow_up, None, false).contains("thread show"));

    // Single quotes in `--repo` and binary paths are shell-escaped, `Earlier comments` sits
    // on its own header line, and the versioned metadata trailer is emitted only for Pi.
    let non_pi_msg = shell_msg("/Users/bob's/repo", follow_up, None, true);
    assert!(non_pi_msg.contains("--repo '/Users/bob'\\''s/repo'"));
    assert!(non_pi_msg.contains("\nEarlier comments of a thread: "));
    assert!(non_pi_msg.contains("thread show <thread-id> --repo '/Users/bob'\\''s/repo'"));
    assert!(!non_pi_msg.contains("<!-- lumiere:v1 "));
    assert!(!shell_msg("/work", first, Some("claude-code"), false).contains("<!-- lumiere:v1 "));

    let pi_msg = shell_msg("/Users/bob's/repo", follow_up, Some("pi"), true);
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
fn test_message_for_agent_pi_tools_prompt_mode() {
    let first = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?";
    let follow_up = "## Thread 1a2b · a.rs line 2 (RIGHT) · earlier comments: 2\n\nyou: ok";

    let with_earlier = message_for_agent(
        Path::new("/Users/bob's/repo"),
        follow_up,
        Some("pi"),
        true,
        PromptMode::PiTools,
    );
    assert!(with_earlier.contains("`lumiere_reply` tool"));
    assert!(with_earlier.contains("`repo` (\"/Users/bob's/repo\")"));
    assert!(with_earlier.contains("`lumiere_thread_show`"));
    assert!(!with_earlier.contains("<!-- lumiere:v1 "));
    assert!(!with_earlier.contains("thread reply"));

    let without_earlier = message_for_agent(
        Path::new("/work"),
        first,
        Some("pi"),
        false,
        PromptMode::PiTools,
    );
    assert!(without_earlier.contains("`lumiere_reply` tool"));
    assert!(!without_earlier.contains("lumiere_thread_show"));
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
    attached: Mutex<Vec<String>>,
    detached: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, String)>>,
    fail_attach: Mutex<Option<String>>,
    active_state: Mutex<AgentState>,
    events: Mutex<Vec<String>>,
    attach_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    detach_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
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
            detach_gate: Mutex::new(None),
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
            .any(|attached_id| format!("{attached_id}-fork") == id || attached_id == id);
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

    fn attach_agent(&self, id: &str, _scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        let gate = self.0.attach_gate.lock().unwrap().take();
        if let Some((entered_tx, release_rx)) = gate {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        }
        if let Some(error) = self.0.fail_attach.lock().unwrap().clone() {
            return Err(error);
        }
        self.0.attached.lock().unwrap().push(id.to_string());
        let fork_id = format!("{id}-fork");
        self.0
            .events
            .lock()
            .unwrap()
            .push(format!("attach:{fork_id}"));
        let mut target = make_session_target(
            &fork_id,
            self.0.name,
            "Forked session",
            "/work",
            ForkStatus::ResumableFork,
        );
        if let AgentTargetKind::Session(ref mut info) = target.kind {
            info.parent_id = Some(id.to_string());
        }
        Ok(Some(target))
    }

    fn detach_agent(&self, id: &str) {
        let gate = self.0.detach_gate.lock().unwrap().take();
        if let Some((entered_tx, release_rx)) = gate {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        }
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
    let forked_pi = composite.attach_agent("pi:s1", &scope).unwrap().unwrap();
    assert_eq!(forked_pi.id, "pi:s1-fork");
    assert_eq!(
        composite.inspect_agent("pi:s1-fork"),
        Some(AgentStatus::new("pi", AgentState::Idle))
    );
    composite.send_message("pi:s1-fork", "hello").unwrap();
    assert_eq!(pi.sent.lock().unwrap().len(), 1);

    // Switching to another headless harness detaches the active pi fork first.
    let forked_claude = composite
        .attach_agent("claude:c1", &scope)
        .unwrap()
        .unwrap();
    assert_eq!(forked_claude.id, "claude:c1-fork");
    assert_eq!(pi.detached.lock().unwrap().as_slice(), &["s1-fork"]);
    assert_eq!(
        claude.attached.lock().unwrap().as_slice(),
        &["c1".to_string()]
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
    link.select_target(Some(session.clone()));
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
    assert_eq!(pi.attached.lock().unwrap().as_slice(), &["s1".to_string()]);

    // Headless session in Error state refuses sends.
    *pi.active_state.lock().unwrap() = AgentState::Error;
    assert_eq!(
        link.send_comments("you: hi", false).unwrap_err(),
        "pi stopped with an error"
    );
    *pi.active_state.lock().unwrap() = AgentState::Idle;

    // Failed attach clears target and surfaces error.
    *pi.fail_attach.lock().unwrap() = Some("pi binary not found".to_string());
    link.select_target(Some(session.clone()));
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
    link.select_target(Some(session.clone()));
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    link.select_target(None);
    link.select_target(Some(session.clone()));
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
    link.select_target(None);
    link.request_candidates();
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    pi.events.lock().unwrap().clear();

    link.select_target(Some(session));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if pi.events.lock().unwrap().as_slice() == ["attach:s1-fork"] {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    link.select_target(None);
    link.request_candidates();
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    assert!(!link.is_attached());
    assert_eq!(
        pi.events.lock().unwrap().as_slice(),
        &["attach:s1-fork", "detach:s1-fork"]
    );
}

#[test]
fn test_agent_link_drop_and_parent_id_reselect_noop() {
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
        host.clone(),
        scope.clone(),
        PathBuf::from("/work"),
        None,
        HeadlessPermissions::Auto,
    );
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    let session = link.known_candidates()[0].clone();

    // Attaching parent `pi:s1` yields `pi:s1-fork` with `parent_id = Some("pi:s1")`.
    // Re-selecting `pi:s1` without `force_new_fork` is a no-op; `force_new_fork` re-attaches.
    link.select_target(Some(session.clone()), false);
    poll_link_until(&mut link, |l, _| l.attached_id() == Some("pi:s1-fork"));
    let count_before = pi.attached.lock().unwrap().len();
    link.select_target(Some(session.clone()), false);
    assert_eq!(pi.attached.lock().unwrap().len(), count_before);

    // Dropping AgentLink while an active session exists detaches synchronously via detach_active.
    drop(link);
    assert_eq!(pi.detached.lock().unwrap().as_slice(), &["s1-fork"]);

    // Dropping AgentLink while an attach is blocked mid-spawn joins the worker and detaches the
    // stale fork before Drop returns.
    pi.events.lock().unwrap().clear();
    let mut link2 = AgentLink::connect(
        host.clone(),
        scope.clone(),
        PathBuf::from("/work"),
        None,
        HeadlessPermissions::Auto,
    );
    poll_link_until(&mut link2, |_, u| u.candidates_changed);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *pi.attach_gate.lock().unwrap() = Some((entered_tx, release_rx));
    link2.select_target(Some(session), false);
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        let _ = release_tx.send(());
    });
    drop(link2);
    assert_eq!(
        pi.events.lock().unwrap().as_slice(),
        &["attach:s1-fork", "detach:s1-fork"]
    );
    releaser.join().unwrap();

    // Dropping AgentLink while DetachActive is in flight waits for teardown to complete before
    // Drop returns (preventing premature exit before subprocess reap / snapshot persist).
    pi.events.lock().unwrap().clear();
    let mut link3 = AgentLink::connect(
        host,
        scope,
        PathBuf::from("/work"),
        None,
        HeadlessPermissions::Auto,
    );
    poll_link_until(&mut link3, |_, u| u.candidates_changed);
    let session3 = link3.known_candidates()[0].clone();
    link3.select_target(Some(session3), false);
    poll_link_until(&mut link3, |l, _| l.attached_id() == Some("pi:s1-fork"));

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *pi.detach_gate.lock().unwrap() = Some((entered_tx, release_rx));
    link3.select_target(None, false);
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        let _ = release_tx.send(());
    });
    drop(link3);
    assert_eq!(
        pi.events.lock().unwrap().as_slice(),
        &["attach:s1-fork", "detach:s1-fork"]
    );
    releaser.join().unwrap();
}

fn make_fork_record(
    parent_id: Option<&str>,
    parent_snapshot: Option<fork_ledger::SessionSnapshot>,
    fork_id: &str,
    fork_path: &Path,
) -> fork_ledger::ForkRecord {
    fork_ledger::ForkRecord {
        harness: "pi".to_string(),
        parent_id: parent_id.map(ToString::to_string),
        parent_snapshot,
        fork_id: fork_id.to_string(),
        fork_path: Some(fork_path.to_path_buf()),
        fork_snapshot: fork_ledger::SessionSnapshot::from_path(fork_path),
        created_at: 0,
        updated_at: 0,
    }
}

#[test]
fn test_fork_ledger_reuse_refork_external_edit_lock_and_prune() {
    use fork_ledger::{AttachPlan, ForkLedger, SessionSnapshot};

    let tmp = tempfile::tempdir().unwrap();
    let ledger = ForkLedger::in_state_dir(tmp.path().join("state"));

    let parent_path = tmp.path().join("parent.jsonl");
    let fork_path = tmp.path().join("fork-1.jsonl");
    std::fs::write(&parent_path, "{\"type\":\"session\",\"id\":\"p1\"}\n").unwrap();
    std::fs::write(&fork_path, "{\"type\":\"session\",\"id\":\"f1\"}\n").unwrap();
    let parent_snap = SessionSnapshot::from_path(&parent_path);

    ledger
        .upsert_record(make_fork_record(Some("p1"), parent_snap, "f1", &fork_path))
        .unwrap();

    // Unchanged parent + unchanged fork + unlocked -> ResumeFork with active lock.
    let snap = ledger.snapshot();
    let (status, rec) = snap.classify_parent("pi", "p1", parent_snap);
    assert_eq!(status, ForkStatus::ResumableFork);
    assert_eq!(rec.unwrap().fork_id, "f1");

    let held_lock = match ledger.plan_attach_session("pi", "p1", parent_snap, false) {
        AttachPlan::ResumeFork { record, lock } => {
            assert_eq!(record.fork_id, "f1");
            lock
        }
        AttachPlan::ForkParent => panic!("expected ResumeFork"),
    };

    // Sibling Lumiere hitting WouldBlock on the same fork falls back to ForkParent.
    assert!(matches!(
        ledger.plan_attach_session("pi", "p1", parent_snap, false),
        AttachPlan::ForkParent
    ));
    drop(held_lock);

    // Explicit force_new_fork bypasses reuse even when unchanged and unlocked.
    assert!(matches!(
        ledger.plan_attach_session("pi", "p1", parent_snap, true),
        AttachPlan::ForkParent
    ));

    // Parent file updated -> ParentUpdated badge and ForkParent plan.
    std::fs::write(
        &parent_path,
        "{\"type\":\"session\",\"id\":\"p1\"}\n{\"type\":\"message\"}\n",
    )
    .unwrap();
    let updated_parent_snap = SessionSnapshot::from_path(&parent_path);
    assert_ne!(updated_parent_snap, parent_snap);
    let (status, _) = ledger
        .snapshot()
        .classify_parent("pi", "p1", updated_parent_snap);
    assert_eq!(status, ForkStatus::ParentUpdated);
    assert!(matches!(
        ledger.plan_attach_session("pi", "p1", updated_parent_snap, false),
        AttachPlan::ForkParent
    ));

    // Fork modified externally (even with original parent_snap) -> ForkParent.
    std::fs::write(
        &fork_path,
        "{\"type\":\"session\",\"id\":\"f1\"}\n{\"external\":true}\n",
    )
    .unwrap();
    assert!(matches!(
        ledger.plan_attach_session("pi", "p1", parent_snap, false),
        AttachPlan::ForkParent
    ));

    // Owned standalone session resumes directly until a child fork exists (e.g. via Ctrl+F
    // or external edit), after which attaching the standalone parent resumes the child fork.
    let owned_path = tmp.path().join("owned.jsonl");
    std::fs::write(&owned_path, "{\"type\":\"session\",\"id\":\"own1\"}\n").unwrap();
    let owned_snap = SessionSnapshot::from_path(&owned_path);
    ledger
        .upsert_record(make_fork_record(None, None, "own1", &owned_path))
        .unwrap();
    assert!(matches!(
        ledger.plan_attach_session("pi", "own1", owned_snap, false),
        AttachPlan::ResumeFork { ref record, .. } if record.fork_id == "own1" && record.parent_id.is_none()
    ));
    assert!(matches!(
        ledger.plan_attach_session("pi", "own1", owned_snap, true),
        AttachPlan::ForkParent
    ));

    let owned_child_path = tmp.path().join("owned-child.jsonl");
    std::fs::write(
        &owned_child_path,
        "{\"type\":\"session\",\"id\":\"own1-c1\"}\n",
    )
    .unwrap();
    ledger
        .upsert_record(make_fork_record(
            Some("own1"),
            owned_snap,
            "own1-c1",
            &owned_child_path,
        ))
        .unwrap();
    assert!(matches!(
        ledger.plan_attach_session("pi", "own1", owned_snap, false),
        AttachPlan::ResumeFork { ref record, .. } if record.fork_id == "own1-c1" && record.parent_id.as_deref() == Some("own1")
    ));

    // Deleting fork_path causes subsequent upsert to prune the dead record.
    std::fs::remove_file(&fork_path).unwrap();
    ledger
        .upsert_record(make_fork_record(None, None, "own1", &owned_path))
        .unwrap();
    let (status_after_prune, _) = ledger.snapshot().classify_parent("pi", "p1", parent_snap);
    assert_eq!(status_after_prune, ForkStatus::None);
}

#[test]
fn test_headless_lf_reader_head_tail_scanner_and_helpers() {
    use std::io::Cursor;

    // U+2028 and U+2029 inside JSON must NOT split records; CRLF and LF strip cleanly.
    let raw = b"{\"text\":\"a\xe2\x80\xa8b\xe2\x80\xa9c\"}\r\n{\"n\":2}\n";
    let mut cursor = Cursor::new(&raw[..]);
    let mut buf = Vec::new();
    let first = headless::read_lf_line(&mut cursor, &mut buf)
        .unwrap()
        .unwrap();
    assert!(first.contains('\u{2028}') && first.contains('\u{2029}'));
    assert_eq!(
        headless::read_lf_line(&mut cursor, &mut buf)
            .unwrap()
            .as_deref(),
        Some("{\"n\":2}")
    );
    assert_eq!(headless::read_lf_line(&mut cursor, &mut buf).unwrap(), None);

    // Head+tail scanner sees line 1 and late rename beyond head_limit.
    let tmp = tempfile::tempdir().unwrap();
    let big_file = tmp.path().join("big.jsonl");
    let mut content = String::from("{\"type\":\"session\",\"id\":\"s1\"}\n");
    for _ in 0..80 {
        content.push_str("{\"type\":\"padding\",\"data\":\"");
        content.push_str(&"x".repeat(64));
        content.push_str("\"}\n");
    }
    content.push_str("{\"type\":\"session_info\",\"name\":\"Late Title\"}\n");
    std::fs::write(&big_file, &content).unwrap();

    let mut lines = Vec::new();
    headless::scan_jsonl_head_and_tail(&big_file, 256, 256, |line| {
        lines.push(line.to_string());
    })
    .unwrap();
    assert!(lines.iter().any(|l| l.contains("\"id\":\"s1\"")));
    assert!(lines.iter().any(|l| l.contains("Late Title")));

    assert_eq!(
        headless::collapse_whitespace("  hello\n\tworld   again ", 12),
        "hello world…"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let non_exec = bin_dir.join("not-exec");
        let exec_bin = bin_dir.join("fake-pi");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        std::fs::write(&exec_bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exec_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path_var = std::env::join_paths([&bin_dir]).unwrap();
        assert_eq!(
            headless::find_binary_in_paths("not-exec", Some(&path_var)),
            None
        );
        assert_eq!(
            headless::find_binary_in_paths("fake-pi", Some(&path_var)),
            Some(exec_bin)
        );
    }
}

fn write_pi_session_file(
    sessions_root: &Path,
    dir_cwd: &Path,
    id: &str,
    extra_lines: &[&str],
) -> PathBuf {
    let dir = sessions_root.join(pi_rpc::encode_pi_cwd(dir_cwd));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("2026-01-01_{id}.jsonl"));
    let mut body = format!(
        "{{\"type\":\"session\",\"version\":3,\"id\":\"{id}\",\"cwd\":\"{}\"}}\n",
        dir_cwd.display()
    );
    for line in extra_lines {
        body.push_str(line);
        body.push('\n');
    }
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn test_pi_session_discovery_encoding_folding_and_scope_ranking() {
    use fork_ledger::{ForkLedger, SessionSnapshot};

    assert_eq!(
        pi_rpc::encode_pi_cwd(Path::new("/home/alice/code/api")),
        "--home-alice-code-api--"
    );

    let tmp = tempfile::tempdir().unwrap();
    let ws_root = tmp.path().join("workspace");
    let api_dir = ws_root.join("api");
    let api_sub = api_dir.join("crates/core");
    let other_dir = ws_root.join("api-other");
    std::fs::create_dir_all(&api_sub).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();

    let agent_dir = tmp.path().join("pi-agent");
    let root = agent_dir.join("sessions");
    let parent_path = write_pi_session_file(
        &root,
        &api_dir,
        "s-parent",
        &["{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"First\\n  prompt text\"}}"],
    );
    let fork_path = write_pi_session_file(&root, &api_dir, "s-fork", &[]);
    write_pi_session_file(
        &root,
        &api_sub,
        "s-sub",
        &["{\"type\":\"session_info\",\"name\":\"Subdir refactor\"}"],
    );
    write_pi_session_file(
        &root,
        &ws_root,
        "s-ws",
        &["{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Workspace chat\"}]}}"],
    );
    write_pi_session_file(&root, &other_dir, "s-other", &[]);

    let state_dir = tmp.path().join("lumiere-state");
    ForkLedger::in_state_dir(state_dir.clone())
        .upsert_record(make_fork_record(
            Some("s-parent"),
            SessionSnapshot::from_path(&parent_path),
            "s-fork",
            &fork_path,
        ))
        .unwrap();

    let host = pi_rpc::PiRpcHost::with_test_paths(
        PathBuf::from("/nonexistent/pi"),
        HeadlessPermissions::Auto,
        state_dir,
        None,
        Some(agent_dir),
    );
    let scope = ReviewScope::for_single_repo(api_dir, None, None);
    let listed = host.list_agents(&scope);
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();

    assert_eq!(ids[0], "new");
    assert!(listed[0].session_info().unwrap().is_new);
    assert!(!ids.contains(&"s-fork"));
    assert!(!ids.contains(&"s-other"));
    assert_eq!(ids.len(), 4);
    assert_eq!(*ids.last().unwrap(), "s-ws");

    let parent_info = listed
        .iter()
        .find(|t| t.id == "s-parent")
        .unwrap()
        .session_info()
        .unwrap();
    assert_eq!(parent_info.summary, "First prompt text");
    assert_eq!(parent_info.fork_status, ForkStatus::ResumableFork);
    assert_eq!(
        parent_info.resume_command.as_deref(),
        Some("pi --session s-fork")
    );
    let sub_info = listed
        .iter()
        .find(|t| t.id == "s-sub")
        .unwrap()
        .session_info()
        .unwrap();
    assert_eq!(sub_info.summary, "Subdir refactor");

    // Once the user resumes and modifies `s-fork` externally (no Lumiere lock held), it must
    // surface in the Sessions picker and `s-parent` must stop claiming `ResumableFork`.
    std::fs::write(
        &fork_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"s-fork\",\"cwd\":\"{}\"}}\n\
             {{\"type\":\"message\",\"message\":{{\"role\":\"user\",\"content\":\"Continued in terminal\"}}}}\n",
            scope.roots[0].display()
        ),
    )
    .unwrap();
    let after_external_edit = host.list_agents(&scope);
    assert!(after_external_edit.iter().any(|t| t.id == "s-fork"));
    let parent_after = after_external_edit
        .iter()
        .find(|t| t.id == "s-parent")
        .unwrap()
        .session_info()
        .unwrap();
    assert_eq!(parent_after.fork_status, ForkStatus::None);
}

#[cfg(unix)]
const MOCK_PI_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys

args = sys.argv[1:]
session_dir = None
fork_arg = None
session_arg = None
i = 0
while i < len(args):
    if args[i] == "--session-dir":
        session_dir = args[i + 1]; i += 2
    elif args[i] == "--fork":
        fork_arg = args[i + 1]; i += 2
    elif args[i] == "--session":
        session_arg = args[i + 1]; i += 2
    else:
        i += 1

log_path = os.path.join(session_dir, "invocations.jsonl")
with open(log_path, "a") as f:
    f.write(json.dumps({"args": args, "lumiere_bin": os.environ.get("LUMIERE_BIN")}) + "\n")

if session_arg:
    fork_path = session_arg
    with open(fork_path, "r") as f:
        header = json.loads(f.readline())
    session_id = header["id"]
elif fork_arg:
    counter_path = os.path.join(session_dir, "fork-counter.txt")
    n = int(open(counter_path).read().strip()) + 1 if os.path.exists(counter_path) else 1
    open(counter_path, "w").write(str(n))
    session_id = f"fork-{n}"
    fork_path = os.path.join(session_dir, f"{session_id}.jsonl")
    with open(fork_path, "w") as f:
        f.write(json.dumps({"type": "session", "version": 3, "id": session_id, "cwd": os.getcwd(), "parentSession": fork_arg}) + "\n")
else:
    session_id = "new-unsaved-1"
    fork_path = os.path.join(session_dir, f"{session_id}.jsonl")

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

pending_ui_id = None
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    cmd = json.loads(line)
    ctype = cmd.get("type")
    if ctype == "get_state":
        emit({
            "id": cmd["id"],
            "type": "response",
            "command": "get_state",
            "success": True,
            "data": {"sessionId": session_id, "sessionFile": fork_path, "isStreaming": False},
        })
    elif ctype == "prompt":
        with open(log_path, "a") as f:
            f.write(json.dumps({"prompt": cmd}) + "\n")
        emit({
            "id": cmd["id"],
            "type": "response",
            "command": "prompt",
            "success": True,
            "data": {"disposition": "started"},
        })
        if "trigger-ui" in cmd.get("message", ""):
            emit({"type": "agent_start"})
            pending_ui_id = "ui-confirm-1"
            emit({
                "type": "extension_ui_request",
                "id": pending_ui_id,
                "method": "confirm",
                "title": "Confirm",
                "message": "Proceed?",
            })
        elif "settle-now" in cmd.get("message", ""):
            with open(fork_path, "a") as f:
                f.write(json.dumps({"type": "message", "message": {"role": "assistant", "content": "done"}}) + "\n")
            emit({"type": "agent_settled"})
        elif "crash-now" in cmd.get("message", ""):
            sys.stderr.write("provider fatal error\n")
            sys.stderr.flush()
            sys.exit(1)
    elif ctype == "extension_ui_response":
        with open(log_path, "a") as f:
            f.write(json.dumps({"ui_response": cmd}) + "\n")
        if cmd.get("id") == pending_ui_id and cmd.get("cancelled") is True:
            pending_ui_id = None
"#;

#[cfg(unix)]
fn write_mock_pi_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("mock-pi");
    std::fs::write(&script, MOCK_PI_SCRIPT).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
fn wait_for_pi_state(host: &pi_rpc::PiRpcHost, id: &str, expected: AgentState) {
    let want = Some(AgentStatus::known(KnownAgent::Pi, expected));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if host.inspect_agent(id) == want {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(host.inspect_agent(id), want);
}

#[cfg(unix)]
fn setup_mock_pi_env() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf, ReviewScope) {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("repo");
    let session_dir = tmp.path().join("sessions");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::write(
        session_dir.join("parent-1.jsonl"),
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"parent-1\",\"cwd\":\"{}\"}}\n\
             {{\"type\":\"message\",\"message\":{{\"role\":\"user\",\"content\":\"Fix parser\"}}}}\n",
            repo_dir.display()
        ),
    )
    .unwrap();
    let mock_pi = write_mock_pi_script(tmp.path());
    let scope = ReviewScope::direct(vec![repo_dir]);
    (tmp, mock_pi, session_dir, state_dir, scope)
}

#[cfg(unix)]
#[test]
fn test_pi_rpc_host_fork_reuse_followup_and_ui_cancel() {
    let (_tmp, mock_pi, session_dir, state_dir, scope) = setup_mock_pi_env();
    let host = pi_rpc::PiRpcHost::with_test_paths(
        mock_pi,
        HeadlessPermissions::Auto,
        state_dir,
        Some(session_dir.clone()),
        None,
    );

    // 1. First attach forks parent-1 -> fork-1, returning parent_id = Some("parent-1").
    let first = host
        .attach_agent("parent-1", &scope, false)
        .unwrap()
        .unwrap();
    assert_eq!(first.id, "fork-1");
    assert_eq!(
        first.session_info().unwrap().parent_id.as_deref(),
        Some("parent-1")
    );
    assert_eq!(first.resume_command(), Some("pi --session fork-1"));

    // 2. Prompt 1 triggers agent_start + extension_ui_request -> auto-cancelled without deadlock.
    host.send_message("fork-1", "trigger-ui").unwrap();
    wait_for_pi_state(&host, "fork-1", AgentState::Working);

    // 3. Prompt 2 while Working sends streamingBehavior=followUp and settles back to Idle.
    host.send_message("fork-1", "settle-now").unwrap();
    wait_for_pi_state(&host, "fork-1", AgentState::Idle);

    // 4. Detach cleanly, then re-attach parent-1 -> resumes fork-1 via `--session` (no new fork).
    host.detach_agent("fork-1");
    assert_eq!(host.inspect_agent("fork-1"), None);
    let resumed = host
        .attach_agent("parent-1", &scope, false)
        .unwrap()
        .unwrap();
    assert_eq!(resumed.id, "fork-1");

    // 5. Force fresh fork -> creates fork-2 via `--fork`.
    let fresh = host
        .attach_agent("parent-1", &scope, true)
        .unwrap()
        .unwrap();
    assert_eq!(fresh.id, "fork-2");

    // 6. Unexpected child exit surfaces AgentState::Error and stderr tail on subsequent send.
    host.send_message("fork-2", "crash-now").unwrap();
    wait_for_pi_state(&host, "fork-2", AgentState::Error);
    let crash_err = host.send_message("fork-2", "after-crash").unwrap_err();
    assert!(crash_err.contains("provider fatal error"));

    // 7. "+ New pi session" without sending any messages removes its empty record on detach.
    let created = host.attach_agent("new", &scope, false).unwrap().unwrap();
    assert_eq!(created.id, "new-unsaved-1");
    host.detach_agent("new-unsaved-1");

    let log_text = std::fs::read_to_string(session_dir.join("invocations.jsonl")).unwrap();
    assert!(log_text.contains("\"cancelled\": true"));
    assert!(log_text.contains("\"streamingBehavior\": \"followUp\""));
    assert!(log_text.contains("\"--session\""));
    assert!(log_text.contains("\"--fork\""));
    assert!(log_text.contains("\"lumiere_bin\": \""));
}

#[cfg(unix)]
#[test]
fn test_pi_rpc_host_readonly_injects_tool_shim_and_uses_tool_prompt() {
    let (tmp, mock_pi, session_dir, state_dir, scope) = setup_mock_pi_env();
    let ro_host = pi_rpc::PiRpcHost::with_test_paths(
        mock_pi,
        HeadlessPermissions::ReadOnly,
        state_dir.clone(),
        Some(session_dir.clone()),
        None,
    );

    // Works out of the box without @aduverger/pi-lumiere installed, injecting Lumiere's
    // zero-dependency read-only tool shim via `-e` and disabling bash/write/MCP tools.
    let composite: Arc<dyn AgentHost> = Arc::new(composite::CompositeHost::headless_only(vec![(
        "pi",
        Box::new(ro_host),
    )]));
    let repo_dir = scope.roots[0].clone();
    let mut link = AgentLink::connect(
        composite,
        scope,
        repo_dir,
        Some("pi:parent-1".to_string()),
        HeadlessPermissions::ReadOnly,
    );
    poll_link_until(&mut link, |l, _| l.attached_id() == Some("pi:fork-1"));
    link.send_comments("you: check this", true).unwrap();
    drop(link);

    let shim_path = state_dir.join("pi-readonly-tools.js");
    let shim_js = std::fs::read_to_string(&shim_path).unwrap();
    assert!(shim_js.contains("lumiere_reply"));
    assert!(shim_js.contains("lumiere_thread_show"));

    let ro_log = std::fs::read_to_string(session_dir.join("invocations.jsonl")).unwrap();
    assert!(ro_log.contains("read,grep,find,ls,lumiere_reply,lumiere_thread_show"));
    assert!(ro_log.contains("--no-mcp"));
    assert!(ro_log.contains(&shim_path.display().to_string()));
    assert!(ro_log.contains("\"lumiere_bin\": \""));
    assert!(ro_log.contains("`lumiere_reply` tool"));
    assert!(ro_log.contains("`lumiere_thread_show`"));

    // Immediate startup crash before `get_state` deterministically surfaces stderr tail.
    let crash_bin = tmp.path().join("crash-pi");
    std::fs::write(
        &crash_bin,
        "#!/bin/sh\necho 'missing API key for anthropic' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        &crash_bin,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let crash_host = pi_rpc::PiRpcHost::with_test_paths(
        crash_bin,
        HeadlessPermissions::Auto,
        state_dir,
        Some(session_dir),
        None,
    );
    let startup_err = crash_host
        .attach_agent(
            "new",
            &ReviewScope::direct(vec![tmp.path().join("repo")]),
            false,
        )
        .unwrap_err();
    assert!(startup_err.contains("missing API key for anthropic"));
}
