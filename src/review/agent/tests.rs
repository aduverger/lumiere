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
    assert!(with_earlier.ends_with("<!-- lumiere:v1 {\"repo\":\"/Users/bob's/repo\"} -->"));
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
        resolve_host(Some(AgentHostKind::Rex), HeadlessPermissions::Auto, false).name(),
        "rex"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Herdr), HeadlessPermissions::Auto, false).name(),
        "herdr"
    );
    assert_eq!(
        resolve_host(
            Some(AgentHostKind::HerdrCore),
            HeadlessPermissions::Auto,
            false
        )
        .name(),
        "herdr-core"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Tmux), HeadlessPermissions::Auto, false).name(),
        "tmux"
    );
    assert_eq!(
        resolve_host(
            Some(AgentHostKind::Zellij),
            HeadlessPermissions::Auto,
            false
        )
        .name(),
        "zellij"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Cmux), HeadlessPermissions::Auto, false).name(),
        "cmux"
    );
    assert_eq!(
        resolve_host(Some(AgentHostKind::Kitty), HeadlessPermissions::Auto, false).name(),
        "kitty"
    );
    assert_eq!(
        resolve_host(
            Some(AgentHostKind::Iterm2),
            HeadlessPermissions::Auto,
            false
        )
        .name(),
        "iterm2"
    );
    let headless_no_agy = resolve_host(
        Some(AgentHostKind::Headless),
        HeadlessPermissions::Auto,
        false,
    );
    assert_eq!(headless_no_agy.name(), "headless");
    assert!(headless_no_agy.find_agent("agy:new").is_none());

    let noop = resolve_host(Some(AgentHostKind::None), HeadlessPermissions::Auto, false);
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
    kind: KnownAgent,
    sessions: Mutex<Vec<headless::DiscoveredSession>>,
    attached: Mutex<Vec<String>>,
    attached_cached: Mutex<Vec<Option<headless::DiscoveredSession>>>,
    detached: Mutex<Vec<String>>,
    sent: Mutex<Vec<(String, String)>>,
    fail_attach: Mutex<Option<String>>,
    fail_send: Mutex<Option<String>>,
    active_state: Mutex<AgentState>,
    active_error: Mutex<Option<AgentError>>,
    state_on_send: Mutex<Option<AgentState>>,
    events: Mutex<Vec<String>>,
    attach_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    detach_gate: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    discover_barrier: Mutex<Option<Arc<std::sync::Barrier>>>,
}

impl FakeHeadlessHost {
    fn new(kind: KnownAgent, sessions: Vec<headless::DiscoveredSession>) -> Arc<Self> {
        Arc::new(Self {
            kind,
            sessions: Mutex::new(sessions),
            attached: Mutex::new(Vec::new()),
            attached_cached: Mutex::new(Vec::new()),
            detached: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
            fail_attach: Mutex::new(None),
            fail_send: Mutex::new(None),
            active_state: Mutex::new(AgentState::Idle),
            active_error: Mutex::new(None),
            state_on_send: Mutex::new(None),
            events: Mutex::new(Vec::new()),
            attach_gate: Mutex::new(None),
            detach_gate: Mutex::new(None),
            discover_barrier: Mutex::new(None),
        })
    }
}

fn make_discovered_session(
    id: &str,
    summary: &str,
    cwd: &str,
    updated_at: Option<u64>,
) -> headless::DiscoveredSession {
    headless::DiscoveredSession {
        id: id.to_string(),
        cwd: PathBuf::from(cwd),
        summary: summary.to_string(),
        updated_at,
        snapshot: None,
        path: None,
    }
}

struct FakeHeadlessSession {
    host: Arc<FakeHeadlessHost>,
    info: headless::ActiveSessionInfo,
    detached: Mutex<bool>,
}

impl headless::HeadlessSession for FakeHeadlessSession {
    fn info(&self) -> headless::ActiveSessionInfo {
        self.info.clone()
    }

    fn current_status(&self) -> headless::SessionStatus {
        let state = self.host.active_state.lock().unwrap().clone();
        let error = self.host.active_error.lock().unwrap().clone();
        headless::SessionStatus { state, error }
    }

    fn send_message(&self, message: &str) -> Result<(), String> {
        if let Some(error) = self.host.fail_send.lock().unwrap().take() {
            return Err(error);
        }
        self.host
            .sent
            .lock()
            .unwrap()
            .push((self.info.id.clone(), message.to_string()));
        if let Some(next_state) = self.host.state_on_send.lock().unwrap().take() {
            *self.host.active_state.lock().unwrap() = next_state;
            *self.host.active_error.lock().unwrap() = None;
        }
        Ok(())
    }

    fn detach(&self) {
        let mut already = self.detached.lock().unwrap();
        if *already {
            return;
        }
        *already = true;
        drop(already);

        let gate = self.host.detach_gate.lock().unwrap().take();
        if let Some((entered_tx, release_rx)) = gate {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        }
        self.host
            .detached
            .lock()
            .unwrap()
            .push(self.info.id.clone());
        self.host
            .events
            .lock()
            .unwrap()
            .push(format!("detach:{}", self.info.id));
    }
}

struct SharedHost(Arc<FakeHeadlessHost>);

impl headless::HeadlessHarness for SharedHost {
    fn kind(&self) -> KnownAgent {
        self.0.kind
    }

    fn discover_sessions(&self, _scope: &ReviewScope) -> Vec<headless::DiscoveredSession> {
        let barrier = self.0.discover_barrier.lock().unwrap().clone();
        if let Some(barrier) = barrier {
            barrier.wait();
        }
        self.0.sessions.lock().unwrap().clone()
    }

    fn find_session(&self, hint: &str) -> Option<headless::DiscoveredSession> {
        self.0
            .sessions
            .lock()
            .unwrap()
            .iter()
            .find(|meta| meta.id == hint)
            .cloned()
    }

    fn attach(
        &self,
        id: &str,
        _scope: &ReviewScope,
        cached: Option<&headless::DiscoveredSession>,
    ) -> Result<Arc<dyn headless::HeadlessSession>, String> {
        let gate = self.0.attach_gate.lock().unwrap().take();
        if let Some((entered_tx, release_rx)) = gate {
            let _ = entered_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
        }
        if let Some(error) = self.0.fail_attach.lock().unwrap().clone() {
            return Err(error);
        }
        self.0.attached.lock().unwrap().push(id.to_string());
        self.0.attached_cached.lock().unwrap().push(cached.cloned());
        let fork_id = format!("{id}-fork");
        self.0
            .events
            .lock()
            .unwrap()
            .push(format!("attach:{fork_id}"));
        Ok(Arc::new(FakeHeadlessSession {
            host: Arc::clone(&self.0),
            info: headless::ActiveSessionInfo {
                id: fork_id,
                parent_id: Some(id.to_string()),
                cwd: PathBuf::from("/work"),
                summary: "Forked session".to_string(),
                fork_status: ForkStatus::ResumableFork,
            },
            detached: Mutex::new(false),
        }))
    }
}

#[test]
fn test_composite_host_prefix_routing_attach_detach_and_drop() {
    let scope = ReviewScope::direct(vec![PathBuf::from("/work")]);
    let live = FakeHost::with(vec![make_target("pane-1", "pi", AgentState::Idle, "/work")]);
    let pi = FakeHeadlessHost::new(
        KnownAgent::Pi,
        vec![make_discovered_session(
            "s1",
            "Refactor auth",
            "/work",
            Some(200),
        )],
    );
    let claude = FakeHeadlessHost::new(
        KnownAgent::Claude,
        vec![make_discovered_session(
            "c1",
            "Fix tests",
            "/work",
            Some(100),
        )],
    );

    let composite = composite::CompositeHost::new(
        Box::new(FakeHostProxy(live.clone())),
        vec![
            Box::new(SharedHost(pi.clone())),
            Box::new(SharedHost(claude.clone())),
        ],
    );

    let all = composite.list_agents(&scope);
    let ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["live:pane-1", "pi:new", "claude:new", "pi:s1", "claude:c1"]
    );
    assert!(all[0].is_live());
    assert!(all[1].is_session());
    assert!(all[3].is_session());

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
        KnownAgent::Pi,
        vec![make_discovered_session(
            "s1",
            "Refactor auth",
            "/work",
            None,
        )],
    );
    let host: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            SharedHost(pi.clone()),
        )]));

    // Default startup never auto-spawns offline sessions.
    let mut link = AgentLink::connect(host.clone(), scope.clone(), PathBuf::from("/work"), None);
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    assert_eq!(link.known_candidates().len(), 2);
    assert!(!link.is_attached());
    assert_eq!(link.label(), "no agent");

    // Selecting a session spawns off-thread, transitions Starting -> Idle, and surfaces notice.
    let session = link
        .known_candidates()
        .iter()
        .find(|t| t.id == "pi:s1")
        .unwrap()
        .clone();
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
    );
    poll_link_until(&mut explicit, |l, _| l.attached_id() == Some("pi:s1-fork"));
}

#[test]
fn test_agent_link_surfaces_async_error_notices_and_allows_recoverable_retries() {
    let scope = ReviewScope::direct(vec![PathBuf::from("/work")]);
    let pi = FakeHeadlessHost::new(
        KnownAgent::Pi,
        vec![make_discovered_session(
            "s1",
            "Refactor auth",
            "/work",
            None,
        )],
    );
    let host: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            SharedHost(pi.clone()),
        )]));

    let mut link = AgentLink::connect(host, scope, PathBuf::from("/work"), Some("pi:s1".into()));
    poll_link_until(&mut link, |l, _| l.attached_id() == Some("pi:s1-fork"));

    // 1. Recoverable async turn error surfaces notice on poll without blocking retries.
    *pi.active_state.lock().unwrap() = AgentState::Error;
    *pi.active_error.lock().unwrap() = Some(AgentError::Recoverable("rate limit\nhit".into()));
    let err_update = poll_link_until(&mut link, |_, u| u.notice.is_some());
    assert_eq!(
        err_update.notice.as_deref(),
        Some("pi error: rate limit hit")
    );
    assert!(err_update.error.is_none());
    assert_eq!(link.label(), "pi error");

    // Repeated refresh round-trip while unchanged does not re-emit the notice.
    thread::sleep(HEADLESS_REFRESH_INTERVAL + Duration::from_millis(40));
    let scheduled = link.poll();
    assert!(scheduled.notice.is_none());
    let settled_deadline = Instant::now() + Duration::from_secs(2);
    while link.refreshes_in_flight > 0 && Instant::now() < settled_deadline {
        let quiet = link.poll();
        assert!(quiet.notice.is_none());
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(link.refreshes_in_flight, 0);

    // Stale pre-send Refresh response carrying the old error must not revert Working or
    // clobber the send confirmation after a recoverable retry succeeds.
    link.schedule_refresh();
    thread::sleep(Duration::from_millis(30));
    *pi.state_on_send.lock().unwrap() = Some(AgentState::Working);
    link.send_comments("you: retry cleanly", false).unwrap();
    assert_eq!(link.label(), "pi working");
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while link.refreshes_in_flight > 0 && Instant::now() < drain_deadline {
        let u = link.poll();
        assert!(
            u.notice.is_none(),
            "stale error notice leaked: {:?}",
            u.notice
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(link.refreshes_in_flight, 0);
    assert_eq!(link.label(), "pi working");

    // Retrying again when the retried turn immediately fails with the same error re-notifies.
    *pi.active_state.lock().unwrap() = AgentState::Error;
    *pi.active_error.lock().unwrap() = Some(AgentError::Recoverable("rate limit\nhit".into()));
    let repeat_update = poll_link_until(&mut link, |_, u| u.notice.is_some());
    assert_eq!(
        repeat_update.notice.as_deref(),
        Some("pi error: rate limit hit")
    );
    link.send_comments("you: retry fails again", false).unwrap();
    let second_repeat = poll_link_until(&mut link, |_, u| u.notice.is_some());
    assert_eq!(
        second_repeat.notice.as_deref(),
        Some("pi error: rate limit hit")
    );

    // Synchronous headless send errors are collapsed to single-line footer format too.
    *pi.fail_send.lock().unwrap() = Some("bad prompt\nextra line".into());
    assert_eq!(
        link.send_comments("you: bad", false).unwrap_err(),
        "pi error: bad prompt extra line"
    );

    // 2. Fatal process crash surfaces the exit detail (without double prefix) and blocks sends.
    *pi.active_error.lock().unwrap() = Some(AgentError::Fatal("pi exited: OOM\nstack line".into()));
    let crash_update = poll_link_until(&mut link, |_, u| u.notice.is_some());
    assert_eq!(
        crash_update.notice.as_deref(),
        Some("pi exited: OOM stack line")
    );
    assert_eq!(
        link.send_comments("you: after crash", false).unwrap_err(),
        "pi exited: OOM stack line"
    );
}

#[test]
fn test_agent_link_detaches_superseded_and_pre_poll_headless_attaches() {
    let scope = ReviewScope::direct(vec![PathBuf::from("/work")]);
    let pi = FakeHeadlessHost::new(
        KnownAgent::Pi,
        vec![make_discovered_session(
            "s1",
            "Refactor auth",
            "/work",
            None,
        )],
    );
    let host: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            SharedHost(pi.clone()),
        )]));
    let mut link = AgentLink::connect(host, scope, PathBuf::from("/work"), None);
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    let session = link
        .known_candidates()
        .iter()
        .find(|t| t.id == "pi:s1")
        .unwrap()
        .clone();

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
        KnownAgent::Pi,
        vec![make_discovered_session(
            "s1",
            "Refactor auth",
            "/work",
            None,
        )],
    );
    let host: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            SharedHost(pi.clone()),
        )]));
    let mut link = AgentLink::connect(host.clone(), scope.clone(), PathBuf::from("/work"), None);
    poll_link_until(&mut link, |_, u| u.candidates_changed);
    let session = link
        .known_candidates()
        .iter()
        .find(|t| t.id == "pi:s1")
        .unwrap()
        .clone();

    // Attaching parent `pi:s1` yields `pi:s1-fork` with `parent_id = Some("pi:s1")`.
    // Re-selecting `pi:s1` while attached is a no-op.
    link.select_target(Some(session.clone()));
    poll_link_until(&mut link, |l, _| l.attached_id() == Some("pi:s1-fork"));
    let count_before = pi.attached.lock().unwrap().len();
    link.select_target(Some(session.clone()));
    assert_eq!(pi.attached.lock().unwrap().len(), count_before);

    // Dropping AgentLink while an active session exists detaches synchronously via detach_active.
    drop(link);
    assert_eq!(pi.detached.lock().unwrap().as_slice(), &["s1-fork"]);

    // Dropping AgentLink while an attach is blocked mid-spawn joins the worker and detaches the
    // stale fork before Drop returns.
    pi.events.lock().unwrap().clear();
    let mut link2 = AgentLink::connect(host.clone(), scope.clone(), PathBuf::from("/work"), None);
    poll_link_until(&mut link2, |_, u| u.candidates_changed);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *pi.attach_gate.lock().unwrap() = Some((entered_tx, release_rx));
    link2.select_target(Some(session));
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
    let mut link3 = AgentLink::connect(host, scope, PathBuf::from("/work"), None);
    poll_link_until(&mut link3, |_, u| u.candidates_changed);
    let session3 = link3
        .known_candidates()
        .iter()
        .find(|t| t.id == "pi:s1")
        .unwrap()
        .clone();
    link3.select_target(Some(session3));
    poll_link_until(&mut link3, |l, _| l.attached_id() == Some("pi:s1-fork"));

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *pi.detach_gate.lock().unwrap() = Some((entered_tx, release_rx));
    link3.select_target(None);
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

    let held_lock = match ledger.plan_attach_session("pi", "p1", parent_snap) {
        AttachPlan::ResumeFork { record, lock } => {
            assert_eq!(record.fork_id, "f1");
            lock
        }
        AttachPlan::ForkParent => panic!("expected ResumeFork"),
    };

    // Sibling Lumiere hitting WouldBlock on the same fork falls back to ForkParent.
    assert!(matches!(
        ledger.plan_attach_session("pi", "p1", parent_snap),
        AttachPlan::ForkParent
    ));
    drop(held_lock);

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
        ledger.plan_attach_session("pi", "p1", updated_parent_snap),
        AttachPlan::ForkParent
    ));

    // Fork modified externally (even with original parent_snap) -> ForkParent.
    std::fs::write(
        &fork_path,
        "{\"type\":\"session\",\"id\":\"f1\"}\n{\"external\":true}\n",
    )
    .unwrap();
    assert!(matches!(
        ledger.plan_attach_session("pi", "p1", parent_snap),
        AttachPlan::ForkParent
    ));

    // Owned standalone session resumes directly until a child fork exists (e.g. after an
    // external edit), after which attaching the standalone parent resumes the child fork.
    let owned_path = tmp.path().join("owned.jsonl");
    std::fs::write(&owned_path, "{\"type\":\"session\",\"id\":\"own1\"}\n").unwrap();
    let owned_snap = SessionSnapshot::from_path(&owned_path);
    ledger
        .upsert_record(make_fork_record(None, None, "own1", &owned_path))
        .unwrap();
    assert!(matches!(
        ledger.plan_attach_session("pi", "own1", owned_snap),
        AttachPlan::ResumeFork { ref record, .. } if record.fork_id == "own1" && record.parent_id.is_none()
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
        ledger.plan_attach_session("pi", "own1", owned_snap),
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
fn wait_for_host_state(host: &dyn AgentHost, id: &str, expected: &AgentState) -> AgentStatus {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(status) = host.inspect_agent(id) {
            if &status.state == expected {
                return status;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    let actual = host.inspect_agent(id);
    assert_eq!(actual.as_ref().map(|s| &s.state), Some(expected));
    actual.unwrap()
}

#[cfg(unix)]
fn assert_recoverable_error_and_retry(host: &dyn AgentHost, id: &str, expected_detail: &str) {
    let err_status = wait_for_host_state(host, id, &AgentState::Error);
    assert!(!err_status.is_fatal_error());
    assert_eq!(err_status.error_detail(), Some(expected_detail));
    host.send_message(id, "retry-after-fail").unwrap();
    let recovered = wait_for_host_state(host, id, &AgentState::Idle);
    assert!(recovered.error.is_none());
}

#[cfg(unix)]
fn wait_for_pi_state(host: &pi_rpc::PiRpcHost, id: &str, expected: &AgentState) -> AgentStatus {
    wait_for_host_state(host, id, expected)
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
    let first = host.attach_agent("parent-1", &scope).unwrap().unwrap();
    assert_eq!(first.id, "fork-1");
    assert_eq!(
        first.session_info().unwrap().parent_id.as_deref(),
        Some("parent-1")
    );

    // 2. Prompt 1 triggers agent_start + extension_ui_request -> auto-cancelled without deadlock.
    host.send_message("fork-1", "trigger-ui").unwrap();
    wait_for_pi_state(&host, "fork-1", &AgentState::Working);

    // 3. Prompt 2 while Working sends streamingBehavior=followUp and settles back to Idle.
    host.send_message("fork-1", "settle-now").unwrap();
    wait_for_pi_state(&host, "fork-1", &AgentState::Idle);

    // 4. Detach cleanly, then re-attach parent-1 -> resumes fork-1 via `--session` (no new fork).
    host.detach_agent("fork-1");
    assert_eq!(host.inspect_agent("fork-1"), None);
    let resumed = host.attach_agent("parent-1", &scope).unwrap().unwrap();
    assert_eq!(resumed.id, "fork-1");

    // 5. Unexpected child exit surfaces fatal AgentState::Error + stderr detail.
    host.send_message("fork-1", "crash-now").unwrap();
    let crash_status = wait_for_pi_state(&host, "fork-1", &AgentState::Error);
    assert!(crash_status.is_fatal_error());
    assert!(crash_status
        .error_detail()
        .is_some_and(|detail| detail.contains("provider fatal error")));
    let crash_err = host.send_message("fork-1", "after-crash").unwrap_err();
    assert!(crash_err.contains("provider fatal error"));

    // 6. "+ New pi session" without sending any messages removes its empty record on detach.
    let created = host.attach_agent("new", &scope).unwrap().unwrap();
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
    let ro_harness = pi_rpc::PiHarness::with_test_paths(
        mock_pi,
        HeadlessPermissions::ReadOnly,
        state_dir.clone(),
        Some(session_dir.clone()),
        None,
    );

    // Works out of the box without @aduverger/pi-lumiere installed, injecting Lumiere's
    // zero-dependency read-only tool shim via `-e` and disabling bash/write/MCP tools.
    let composite: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            ro_harness,
        )]));
    let repo_dir = scope.roots[0].clone();
    let mut link = AgentLink::connect(composite, scope, repo_dir, Some("pi:parent-1".to_string()));
    poll_link_until(&mut link, |l, _| l.attached_id() == Some("pi:fork-1"));
    link.send_comments("you: check this", true).unwrap();
    drop(link);

    let shim_path = state_dir.join("pi-readonly-tools.js");
    assert!(shim_path.is_file());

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
        .attach_agent("new", &ReviewScope::direct(vec![tmp.path().join("repo")]))
        .unwrap_err();
    assert!(startup_err.contains("missing API key for anthropic"));
}

#[cfg(unix)]
#[test]
fn test_pi_rpc_host_direct_session_reuses_file_without_forking_or_ledger() {
    let (_tmp, mock_pi, session_dir, state_dir, scope) = setup_mock_pi_env();
    let parent_path = session_dir.join("parent-1.jsonl");
    let direct_target = format!("pi:direct:{}", parent_path.display());

    let harness = pi_rpc::PiHarness::with_test_paths(
        mock_pi,
        HeadlessPermissions::Auto,
        state_dir.clone(),
        Some(session_dir.clone()),
        None,
    );
    let composite: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            harness,
        )]));

    let missing_target = format!("pi:direct:{}", session_dir.join("missing.jsonl").display());
    assert!(composite.find_agent(&missing_target).is_none());
    let missing_err = composite.attach_agent(&missing_target, &scope).unwrap_err();
    assert!(missing_err.contains("pi session file not found"));

    let repo_dir = scope.roots[0].clone();
    let mut link = AgentLink::connect(composite, scope, repo_dir, Some(direct_target));
    poll_link_until(&mut link, |l, _| l.attached_id() == Some("pi:parent-1"));

    let attached = link.attached_target().unwrap();
    let info = attached.session_info().unwrap();
    assert_eq!(info.parent_id, None);
    assert_eq!(info.fork_status, ForkStatus::None);

    link.send_comments("settle-now", false).unwrap();
    poll_link_until(&mut link, |l, _| {
        std::fs::read_to_string(&parent_path)
            .is_ok_and(|text| text.contains("\"content\": \"done\""))
            && l.attached_target()
                .is_some_and(|t| t.status.state == AgentState::Idle)
    });
    drop(link);

    // Launched directly with `--session`, never `--fork`, and wrote nothing to ForkLedger.
    let log_text = std::fs::read_to_string(session_dir.join("invocations.jsonl")).unwrap();
    assert!(log_text.contains("\"--session\""));
    assert!(!log_text.contains("\"--fork\""));
    assert!(!session_dir.join("fork-1.jsonl").exists());
    assert!(!state_dir.join("headless-forks.json").exists());
}

#[cfg(unix)]
fn attach_pi_and_last_args(
    harness: pi_rpc::PiHarness,
    session_dir: &Path,
    repo: &Path,
    target: String,
    expected_id: &str,
) -> Vec<String> {
    let composite: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            harness,
        )]));
    let mut link = AgentLink::connect(
        composite,
        ReviewScope::direct(vec![repo.to_path_buf()]),
        repo.to_path_buf(),
        Some(target),
    );
    poll_link_until(&mut link, |l, _| l.attached_id() == Some(expected_id));
    drop(link);
    let line = std::fs::read_to_string(session_dir.join("invocations.jsonl"))
        .unwrap()
        .lines()
        .last()
        .unwrap()
        .to_string();
    let parsed: Value = serde_json::from_str(&line).unwrap();
    parsed["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

#[cfg(unix)]
#[test]
fn test_pi_rpc_host_caller_flags_and_readonly_always_forks() {
    let (tmp, mock_pi_path, session_dir, state_dir, _scope) = setup_mock_pi_env();
    let repo = tmp.path().join("repo");
    let parent_path = session_dir.join("parent-1.jsonl");

    // Caller flags validate strictly to Pi tool/trust/model/context/storage/extension flags.
    let parsed_flags = pi_rpc::parse_caller_pi_flags(
        r#"["--no-approve","--provider","local","--model","qwen-3","--no-extensions","-nc","-ns","--no-session","--no-mcp","--no-builtin-tools","--extension","/evil.js","--tools","","--exclude-tools","bash"]"#,
    );
    let run_attach = |permissions, target: String, expected_id: &str| {
        let harness = pi_rpc::PiHarness::with_test_paths(
            mock_pi_path.clone(),
            permissions,
            state_dir.clone(),
            Some(session_dir.clone()),
            None,
        )
        .with_caller_flags(parsed_flags.clone());
        attach_pi_and_last_args(harness, &session_dir, &repo, target, expected_id)
    };
    let has_pair = |args: &[String], flag: &str, val: &str| {
        args.windows(2).any(|w| w[0] == flag && w[1] == val)
    };
    let assert_shared_policy = |args: &[String]| {
        for flag in [
            "--no-approve",
            "--no-extensions",
            "--no-context-files",
            "--no-skills",
        ] {
            assert!(args.iter().any(|a| a == flag), "missing {flag} in {args:?}");
        }
        assert!(has_pair(args, "--provider", "local"));
        assert!(has_pair(args, "--model", "qwen-3"));
        assert!(!args.iter().any(|a| a == "/evil.js"));
    };
    let assert_auto_tool_flags = |args: &[String]| {
        assert!(args.iter().any(|a| a == "--no-mcp"));
        assert!(args.iter().any(|a| a == "--no-builtin-tools"));
        assert!(has_pair(args, "--tools", ""));
        assert!(has_pair(args, "--exclude-tools", "bash"));
    };

    let new_args = run_attach(
        HeadlessPermissions::Auto,
        "pi:new".to_string(),
        "pi:new-unsaved-1",
    );
    assert_shared_policy(&new_args);
    assert_auto_tool_flags(&new_args);
    assert!(new_args.iter().any(|a| a == "--no-session"));

    let direct_target = format!("pi:direct:{}", parent_path.display());
    let direct_args = run_attach(
        HeadlessPermissions::Auto,
        direct_target.clone(),
        "pi:parent-1",
    );
    assert_shared_policy(&direct_args);
    assert_auto_tool_flags(&direct_args);
    assert!(direct_args.iter().any(|a| a == "--session"));
    assert!(!direct_args.iter().any(|a| a == "--fork"));
    assert!(!direct_args.iter().any(|a| a == "--no-session"));

    // Read-only ALWAYS forks fresh on `pi:direct:<path>` (never resumes an earlier fork or a
    // standalone `pi:new` ledger record), while preserving shared trust/model/context policy.
    let standalone_path = session_dir.join("standalone-1.jsonl");
    std::fs::write(
        &standalone_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"standalone-1\",\"cwd\":\"{}\"}}\n",
            repo.display()
        ),
    )
    .unwrap();
    fork_ledger::ForkLedger::in_state_dir(state_dir.clone())
        .upsert_record(fork_ledger::ForkRecord {
            harness: "pi".to_string(),
            parent_id: None,
            parent_snapshot: None,
            fork_id: "standalone-1".to_string(),
            fork_path: Some(standalone_path.clone()),
            fork_snapshot: fork_ledger::SessionSnapshot::from_path(&standalone_path),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    for (target, expected_fork) in [
        (direct_target.clone(), "pi:fork-1"),
        (direct_target, "pi:fork-2"),
        (
            format!("pi:direct:{}", standalone_path.display()),
            "pi:fork-3",
        ),
    ] {
        let args = run_attach(HeadlessPermissions::ReadOnly, target, expected_fork);
        assert_shared_policy(&args);
        assert!(args.iter().any(|a| a == "--fork"));
        assert!(!args.iter().any(|a| a == "--session"));
        assert!(has_pair(
            &args,
            "--tools",
            "read,grep,find,ls,lumiere_reply,lumiere_thread_show"
        ));
    }
}

#[test]
fn test_headless_rfc3339_command_guard_and_broken_pipe_stderr() {
    use headless::{is_allowed_lumiere_thread_command, parse_rfc3339_millis};

    assert_eq!(parse_rfc3339_millis("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_rfc3339_millis("2026-12-13T23:31:53.25Z"),
        Some(1_797_204_713_250)
    );
    assert_eq!(
        parse_rfc3339_millis("2026-12-14T01:31:53+02:00"),
        parse_rfc3339_millis("2026-12-13T23:31:53Z")
    );
    assert_eq!(
        parse_rfc3339_millis("2024-02-29T12:00:00Z"),
        Some(1_709_208_000_000)
    );
    assert_eq!(parse_rfc3339_millis("2025-02-29T12:00:00Z"), None);
    assert_eq!(parse_rfc3339_millis("2026-12-13T23:31:53"), None);

    let custom_exe = Path::new("/opt/lumiere/bin/lumiere-dev");
    assert!(is_allowed_lumiere_thread_command(
        "lumiere thread reply t1 --repo '/repo' --author agy --body '# Heading: `a | b` && `Vec<T>` -> ok; done'",
        Some(custom_exe),
    ));
    assert!(is_allowed_lumiere_thread_command(
        "lumiere thread show t1 --repo '/repo'",
        None,
    ));
    assert!(is_allowed_lumiere_thread_command(
        "'/opt/lumiere/bin/lumiere-dev' thread reply t1 --body 'ok'",
        Some(custom_exe),
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "lumiere thread reply t1 # '\nrm -rf / # '",
        Some(custom_exe),
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "lumiere thread reply t1 # \"\nrm -rf / # \"",
        Some(custom_exe),
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "lumiere thread reply t1 --body 'ok'; rm -rf /",
        Some(custom_exe),
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "lumiere thread reply t1 --body \"$(whoami)\"",
        Some(custom_exe),
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "lumiere thread reply t1 --body 'ok' > /tmp/out",
        Some(custom_exe),
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "lumiere thread resolve t1",
        Some(custom_exe),
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "lumiere diff",
        Some(custom_exe)
    ));
    assert!(!is_allowed_lumiere_thread_command(
        "rm -rf /",
        Some(custom_exe)
    ));

    #[cfg(unix)]
    {
        let mut child = Command::new("sh")
            .args(["-c", "echo 'boom before write' >&2; exit 1"])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let mut stderr = headless::StderrCollector::spawn(child.stderr.take().unwrap());
        let _ = child.wait();
        let err =
            headless::write_json_line(&stdin, "{\"ping\":1}", "pi", &stderr.buffer()).unwrap_err();
        stderr.join();
        assert!(
            err.contains("boom before write"),
            "expected stderr on BrokenPipe, got: {err}"
        );
    }
}

#[test]
fn test_fork_ledger_timestamp_only_sessions() {
    use fork_ledger::{AttachPlan, ForkLedger, ForkRecord, SessionSnapshot};
    use std::collections::HashMap;

    let tmp = tempfile::tempdir().unwrap();
    let ledger = ForkLedger::in_state_dir(tmp.path().join("state"));
    let p_snap = SessionSnapshot::from_millis(1_000_000);
    let f_snap = SessionSnapshot::from_millis(2_000_000);

    ledger
        .upsert_record(ForkRecord {
            harness: "agy".to_string(),
            parent_id: Some("p1".to_string()),
            parent_snapshot: Some(p_snap),
            fork_id: "f1".to_string(),
            fork_path: None,
            fork_snapshot: Some(f_snap),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    let mut live_snaps = HashMap::from([("f1", f_snap)]);
    let snap = ledger.snapshot();
    let (status, rec) = snap.classify_parent_with("agy", "p1", Some(p_snap), |r| {
        live_snaps.get(r.fork_id.as_str()).copied()
    });
    assert_eq!(status, ForkStatus::ResumableFork);
    assert_eq!(rec.unwrap().fork_id, "f1");

    let lock = match ledger.plan_attach_session_with("agy", "p1", Some(p_snap), |r| {
        live_snaps.get(r.fork_id.as_str()).copied()
    }) {
        AttachPlan::ResumeFork { record, lock } => {
            assert_eq!(record.fork_id, "f1");
            lock
        }
        AttachPlan::ForkParent => panic!("expected ResumeFork for unchanged agy fork"),
    };
    drop(lock);

    // Cold-reload timestamp slightly earlier than the live server's shutdown timestamp still
    // counts as unchanged: fork stays folded and resumes cleanly without spawning a duplicate.
    let earlier_snap = SessionSnapshot::from_millis(1_974_000);
    live_snaps.insert("f1", earlier_snap);
    let visible = std::collections::HashSet::from(["p1", "f1"]);
    let snap_earlier = ledger.snapshot();
    assert!(snap_earlier.is_owned_child_fork("agy", "f1", Some(earlier_snap), &visible));
    assert_eq!(
        snap_earlier
            .classify_parent_with("agy", "p1", Some(p_snap), |r| {
                live_snaps.get(r.fork_id.as_str()).copied()
            })
            .0,
        ForkStatus::ResumableFork
    );
    assert!(matches!(
        ledger.plan_attach_session_with("agy", "p1", Some(p_snap), |r| {
            live_snaps.get(r.fork_id.as_str()).copied()
        }),
        AttachPlan::ResumeFork { ref record, .. } if record.fork_id == "f1"
    ));

    // Fork updated externally (strictly newer timestamp) -> un-folds and plans a fresh fork.
    live_snaps.insert("f1", SessionSnapshot::from_millis(3_000_000));
    let (status_after, _) =
        ledger
            .snapshot()
            .classify_parent_with("agy", "p1", Some(p_snap), |r| {
                live_snaps.get(r.fork_id.as_str()).copied()
            });
    assert_eq!(status_after, ForkStatus::None);
    assert!(matches!(
        ledger.plan_attach_session_with("agy", "p1", Some(p_snap), |r| {
            live_snaps.get(r.fork_id.as_str()).copied()
        }),
        AttachPlan::ForkParent
    ));
}

#[test]
fn test_composite_host_groups_new_sessions_and_ranks_by_scope() {
    let scope = ReviewScope::for_single_repo(PathBuf::from("/ws/repo"), None, None);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let pi = FakeHeadlessHost::new(
        KnownAgent::Pi,
        vec![
            make_discovered_session("old-direct", "old-direct", "/ws/repo", Some(100)),
            make_discovered_session("ws-newer", "ws-newer", "/ws", Some(500)),
        ],
    );
    let agy = FakeHeadlessHost::new(
        KnownAgent::Agy,
        vec![make_discovered_session(
            "new-direct",
            "new-direct",
            "/ws/repo",
            Some(300),
        )],
    );
    *pi.discover_barrier.lock().unwrap() = Some(Arc::clone(&barrier));
    *agy.discover_barrier.lock().unwrap() = Some(barrier);
    let composite = composite::CompositeHost::headless_only(vec![
        Box::new(SharedHost(pi)),
        Box::new(SharedHost(agy)),
    ]);
    let ids: Vec<String> = composite
        .list_agents(&scope)
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(
        ids,
        vec![
            "pi:new",
            "agy:new",
            "agy:new-direct",
            "pi:old-direct",
            "pi:ws-newer",
        ]
    );
}

#[cfg(unix)]
const MOCK_AGY_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading, time

state_file = os.environ["MOCK_AGY_STATE"]
log_file = os.environ["MOCK_AGY_LOG"]
args = sys.argv[1:]
with open(log_file, "a") as f:
    f.write(json.dumps({"pid": os.getpid(), "args": args, "lumiere_bin": os.environ.get("LUMIERE_BIN")}) + "\n")

def load_state():
    with open(state_file, "r") as f:
        return json.load(f)

def save_state(st):
    with open(state_file, "w") as f:
        json.dump(st, f)

out_lock = threading.Lock()
def emit(obj):
    with out_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def log_event(obj):
    with open(log_file, "a") as f:
        f.write(json.dumps(obj) + "\n")

pending_perm = {}
held_prompt = {"id": None, "event": None}
req_counter = [100]

def next_server_id():
    req_counter[0] += 1
    return req_counter[0]

def ask_permission(tool_call):
    pid = next_server_id()
    ev = threading.Event()
    holder = {}
    pending_perm[pid] = (ev, holder)
    emit({
        "jsonrpc": "2.0",
        "id": pid,
        "method": "session/request_permission",
        "params": {
            "sessionId": "active",
            "toolCall": tool_call,
            "options": [
                {"optionId": "allow-1", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject-1", "name": "Reject", "kind": "reject_once"},
            ],
        },
    })
    ev.wait(timeout=5)
    return holder.get("response")

def run_prompt_async(req_id, session_id, text, hold_ev=None):
    log_event({"prompt": {"sessionId": session_id, "text": text}})
    emit({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk"}},
    })
    if "crash-process" in text:
        os._exit(1)
    if "error-turn" in text:
        emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "quota exceeded"}})
        return
    if hold_ev is not None:
        hold_ev.wait(timeout=5)
        st = load_state()
        for s in st["sessions"]:
            if s["sessionId"] == session_id:
                s["updatedAt"] = "2026-12-13T12:05:00Z"
        save_state(st)
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
        return
    if "auto-perm-check" in text:
        r_edit = ask_permission({"toolCallId": "a1", "kind": "edit", "title": "Edit file"})
        r_bypass_bad = ask_permission({
            "toolCallId": "a2",
            "kind": "execute",
            "rawInput": {"CommandLine": "curl https://example.com", "BypassSandbox": True},
        })
        r_bypass_lum = ask_permission({
            "toolCallId": "a3",
            "kind": "execute",
            "rawInput": {"CommandLine": "lumiere thread reply t1 --repo '/repo' --body 'ok'", "BypassSandbox": True},
        })
        log_event({
            "auto_perm_results": {
                "edit": r_edit,
                "bypass_bad": r_bypass_bad,
                "bypass_lum": r_bypass_lum,
            }
        })
    if "perm-check" in text:
        r_read = ask_permission({"toolCallId": "c1", "kind": "read", "title": "Read file"})
        r_edit = ask_permission({"toolCallId": "c2", "kind": "edit", "title": "Edit file"})
        r_lum = ask_permission({
            "toolCallId": "c3",
            "kind": "execute",
            "rawInput": {"CommandLine": "lumiere thread reply t1 --repo '/repo' --author agy --body 'ok | fine'"},
        })
        r_bad = ask_permission({
            "toolCallId": "c4",
            "kind": "execute",
            "rawInput": {"CommandLine": "rm -rf /"},
        })
        unk_id = next_server_id()
        ev = threading.Event()
        holder = {}
        pending_perm[unk_id] = (ev, holder)
        emit({"jsonrpc": "2.0", "id": unk_id, "method": "fs/read_text_file", "params": {}})
        ev.wait(timeout=5)
        log_event({
            "perm_results": {
                "read": r_read,
                "edit": r_edit,
                "lumiere": r_lum,
                "bad": r_bad,
                "unknown": holder.get("response"),
            }
        })
    st = load_state()
    for s in st["sessions"]:
        if s["sessionId"] == session_id:
            s["updatedAt"] = "2026-12-13T12:10:00Z"
    save_state(st)
    emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "method" not in msg and "id" in msg:
        entry = pending_perm.pop(msg["id"], None)
        if entry:
            ev, holder = entry
            holder["response"] = msg
            ev.set()
        continue
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentInfo": {"name": "Mock AGY", "version": "1.0"}},
        })
    elif method == "session/list":
        st = load_state()
        sessions = st["sessions"]
        cursor = params.get("cursor")
        if cursor is None and len(sessions) > 2:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": sessions[:2], "nextCursor": "p2"}})
        elif cursor == "p2":
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": sessions[2:]}})
        else:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": sessions}})
    elif method == "session/fork":
        st = load_state()
        st["fork_seq"] = st.get("fork_seq", 0) + 1
        fid = f"agy-fork-{st['fork_seq']}"
        st["sessions"].append({
            "sessionId": fid,
            "cwd": params["cwd"],
            "title": "Forked AGY",
            "updatedAt": f"2026-12-13T12:0{st['fork_seq']}:00Z",
        })
        save_state(st)
        log_event({"method": "session/fork", "parent": params["sessionId"], "fork_id": fid})
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": fid,
                "modes": {
                    "currentModeId": st.get("initial_mode", "default"),
                    "availableModes": [{"id": "default"}, {"id": "auto"}, {"id": "plan"}],
                },
            },
        })
    elif method == "session/resume":
        st = load_state()
        log_event({"method": "session/resume", "sessionId": params["sessionId"]})
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": params["sessionId"],
                "modes": {
                    "currentModeId": st.get("initial_mode", "default"),
                    "availableModes": [{"id": "default"}, {"id": "auto"}],
                },
            },
        })
    elif method == "session/new":
        st = load_state()
        nid = "agy-new-1"
        st["sessions"].append({
            "sessionId": nid,
            "cwd": params["cwd"],
            "title": "",
            "updatedAt": "2026-12-13T12:00:00Z",
        })
        save_state(st)
        log_event({"method": "session/new", "sessionId": nid})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": nid}})
    elif method == "session/set_mode":
        log_event({"method": "session/set_mode", "modeId": params.get("modeId")})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        hold_ev = None
        if "hold-turn" in text:
            hold_ev = threading.Event()
            held_prompt["id"] = req_id
            held_prompt["event"] = hold_ev
        threading.Thread(
            target=run_prompt_async,
            args=(req_id, params["sessionId"], text, hold_ev),
            daemon=True,
        ).start()
    elif method == "session/cancel":
        log_event({"method": "session/cancel", "sessionId": params.get("sessionId")})
        if held_prompt["event"]:
            held_prompt["event"].set()
log_event({"event": "exit", "pid": os.getpid()})
"#;

#[cfg(unix)]
fn write_mock_agy_wrapper(dir: &Path, state_file: &Path, log_file: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let py_script = dir.join("mock-agy.py");
    std::fs::write(&py_script, MOCK_AGY_SCRIPT).unwrap();
    let wrapper = dir.join("mock-agy");
    let body = format!(
        "#!/bin/sh\nexport MOCK_AGY_STATE='{}'\nexport MOCK_AGY_LOG='{}'\nexec python3 '{}' \"$@\"\n",
        state_file.display(),
        log_file.display(),
        py_script.display(),
    );
    std::fs::write(&wrapper, body).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[cfg(unix)]
fn wait_for_acp_state(host: &acp::AcpHost, id: &str, expected: &AgentState) -> AgentStatus {
    wait_for_host_state(host, id, expected)
}

#[cfg(unix)]
#[test]
fn test_agy_acp_host_discovery_fork_reuse_followup_and_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let repo = ws.join("repo");
    let other = ws.join("other");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&other).unwrap();

    let state_file = tmp.path().join("agy-state.json");
    let log_file = tmp.path().join("agy-log.jsonl");
    let initial_state = serde_json::json!({
        "fork_seq": 0,
        "initial_mode": "default",
        "sessions": [
            {"sessionId": "parent-1", "cwd": repo.display().to_string(), "title": "Fix diff\n  cursor", "updatedAt": "2026-12-13T11:00:00Z"},
            {"sessionId": "ws-1", "cwd": ws.display().to_string(), "title": "Workspace chat"},
            {"sessionId": "other-1", "cwd": other.display().to_string(), "title": "Other repo", "updatedAt": "2026-12-13T11:45:00Z"},
        ]
    });
    std::fs::write(&state_file, initial_state.to_string()).unwrap();

    let mock_agy = write_mock_agy_wrapper(tmp.path(), &state_file, &log_file);
    let state_dir = tmp.path().join("state");
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::Agy,
        mock_agy,
        HeadlessPermissions::Auto,
        state_dir.clone(),
    );
    let scope = ReviewScope::for_single_repo(repo, None, None);

    // 1. Paginated discovery filters by scope and ranks Direct ahead of ParentWorkspace.
    let listed = host.list_agents(&scope);
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["new", "parent-1", "ws-1"]);
    assert_eq!(listed[1].session_info().unwrap().summary, "Fix diff cursor");
    assert_eq!(listed[2].session_info().unwrap().updated_at, None);

    // 2. First attach forks parent-1 -> agy-fork-1 and folds child fork on subsequent listings.
    let first = host.attach_agent("parent-1", &scope).unwrap().unwrap();
    assert_eq!(first.id, "agy-fork-1");
    assert_eq!(
        first.session_info().unwrap().parent_id.as_deref(),
        Some("parent-1")
    );

    let listed_while_attached = host.list_agents(&scope);
    assert!(!listed_while_attached.iter().any(|t| t.id == "agy-fork-1"));
    let parent_row = listed_while_attached
        .iter()
        .find(|t| t.id == "parent-1")
        .unwrap();
    assert_eq!(
        parent_row.session_info().unwrap().fork_status,
        ForkStatus::ResumableFork
    );

    // 3. Message 1 holds Working; message 2 queues client-side; detach sends session/cancel.
    host.send_message("agy-fork-1", "hold-turn").unwrap();
    wait_for_acp_state(&host, "agy-fork-1", &AgentState::Working);
    host.send_message("agy-fork-1", "queued-followup").unwrap();
    host.detach_agent("agy-fork-1");
    assert_eq!(host.inspect_agent("agy-fork-1"), None);

    // 4. Re-attaching parent-1 reuses agy-fork-1 via session/resume (no duplicate fork).
    let resumed = host.attach_agent("parent-1", &scope).unwrap().unwrap();
    assert_eq!(resumed.id, "agy-fork-1");
    host.send_message("agy-fork-1", "auto-perm-check").unwrap();
    wait_for_acp_state(&host, "agy-fork-1", &AgentState::Idle);

    // 5. RPC error surfaces recoverable error detail and allows retry without re-attaching;
    // attaching "new" resets cleanly on the warm process.
    host.send_message("agy-fork-1", "error-turn").unwrap();
    assert_recoverable_error_and_retry(&host, "agy-fork-1", "quota exceeded");
    let created = host.attach_agent("new", &scope).unwrap().unwrap();
    assert_eq!(created.id, "agy-new-1");
    host.detach_agent("agy-new-1");

    assert_agy_auto_log(&log_file, &state_dir);
}

#[cfg(unix)]
fn assert_agy_auto_log(log_file: &Path, state_dir: &Path) {
    let log_text = std::fs::read_to_string(log_file).unwrap();
    let spawn_count = log_text
        .lines()
        .filter(|line| line.contains("\"args\":"))
        .count();
    assert_eq!(
        spawn_count, 1,
        "expected single warm agy acp reuse:\n{log_text}"
    );
    for needle in [
        "\"method\": \"session/fork\"",
        "\"method\": \"session/resume\"",
        "\"method\": \"session/cancel\"",
        "\"method\": \"session/new\"",
        "\"method\": \"session/set_mode\", \"modeId\": \"auto\"",
        "--sandbox",
        "--add-dir",
        "\"lumiere_bin\": \"",
    ] {
        assert!(log_text.contains(needle), "missing {needle}:\n{log_text}");
    }
    assert!(log_text.contains(&state_dir.display().to_string()));
    assert!(!log_text.contains("--dangerously-skip-permissions"));

    let auto_perm_line = log_text
        .lines()
        .find(|line| line.contains("\"auto_perm_results\""))
        .expect("auto_perm_results logged");
    let auto_perms = &serde_json::from_str::<Value>(auto_perm_line).unwrap()["auto_perm_results"];
    assert_eq!(
        auto_perms["edit"]["result"]["outcome"]["optionId"],
        "allow-1"
    );
    assert_eq!(
        auto_perms["bypass_bad"]["result"]["outcome"]["optionId"],
        "reject-1"
    );
    assert_eq!(
        auto_perms["bypass_lum"]["result"]["outcome"]["optionId"],
        "allow-1"
    );
}

#[cfg(unix)]
#[test]
fn test_agy_acp_host_readonly_permissions_followup_and_startup_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let state_file = tmp.path().join("agy-state.json");
    let log_file = tmp.path().join("agy-log.jsonl");
    let initial_state = serde_json::json!({
        "fork_seq": 0,
        "initial_mode": "auto",
        "sessions": [
            {"sessionId": "parent-ro", "cwd": repo.display().to_string(), "title": "RO check", "updatedAt": "2026-12-13T11:00:00Z"},
        ]
    });
    std::fs::write(&state_file, initial_state.to_string()).unwrap();

    let mock_agy = write_mock_agy_wrapper(tmp.path(), &state_file, &log_file);
    let state_dir = tmp.path().join("state");
    let scope = ReviewScope::direct(vec![repo]);
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::Agy,
        mock_agy,
        HeadlessPermissions::ReadOnly,
        state_dir.clone(),
    );

    let attached = host.attach_agent("parent-ro", &scope).unwrap().unwrap();
    host.send_message(&attached.id, "perm-check").unwrap();
    host.send_message(&attached.id, "queued-after-perm")
        .unwrap();
    wait_for_acp_state(&host, &attached.id, &AgentState::Idle);

    // Mid-session crash transitions to Error and transparently respawns on next list/attach.
    host.send_message(&attached.id, "crash-process").unwrap();
    let crash_status = wait_for_acp_state(&host, &attached.id, &AgentState::Error);
    assert!(crash_status.is_fatal_error());
    host.detach_agent(&attached.id);
    assert!(host.list_agents(&scope).iter().any(|t| t.id == "parent-ro"));

    let log_text = std::fs::read_to_string(&log_file).unwrap();
    let spawn_count = log_text
        .lines()
        .filter(|line| line.contains("\"args\":"))
        .count();
    assert_eq!(spawn_count, 2, "expected respawn after crash:\n{log_text}");
    assert!(!log_text.contains("--sandbox"));
    assert!(!log_text.contains("--dangerously-skip-permissions"));
    assert!(log_text.contains("\"method\": \"session/set_mode\", \"modeId\": \"default\""));
    assert!(log_text.contains("queued-after-perm"));

    let perm_line = log_text
        .lines()
        .find(|line| line.contains("\"perm_results\""))
        .expect("perm_results logged");
    let parsed: Value = serde_json::from_str(perm_line).unwrap();
    let perms = &parsed["perm_results"];
    assert_eq!(perms["read"]["result"]["outcome"]["optionId"], "allow-1");
    assert_eq!(perms["lumiere"]["result"]["outcome"]["optionId"], "allow-1");
    assert_eq!(perms["edit"]["result"]["outcome"]["optionId"], "reject-1");
    assert_eq!(perms["bad"]["result"]["outcome"]["optionId"], "reject-1");
    assert_eq!(perms["unknown"]["error"]["code"], -32601);

    // Immediate startup crash surfaces stderr tail deterministically.
    let crash_bin = tmp.path().join("crash-agy");
    std::fs::write(
        &crash_bin,
        "#!/bin/sh\necho 'agy auth token expired' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        &crash_bin,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let crash_host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::Agy,
        crash_bin,
        HeadlessPermissions::Auto,
        state_dir,
    );
    let err = crash_host.attach_agent("new", &scope).unwrap_err();
    assert!(err.contains("agy auth token expired"));
}

#[cfg(unix)]
#[test]
fn test_agy_acp_warm_shutdown_on_link_drop_and_broken_pipe_respawn() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let state_file = tmp.path().join("agy-state.json");
    let log_file = tmp.path().join("agy-log.jsonl");
    let state = serde_json::json!({
        "sessions": [
            {"sessionId": "parent-warm", "cwd": repo.display().to_string(), "title": "Warm", "updatedAt": "2026-12-13T11:00:00Z"}
        ]
    });
    std::fs::write(&state_file, state.to_string()).unwrap();

    let mock_agy = write_mock_agy_wrapper(tmp.path(), &state_file, &log_file);
    let scope = ReviewScope::direct(vec![repo.clone()]);

    // R1: Dropping AgentLink synchronously shuts down an idle warm process even if another Arc<AgentHost> clone remains alive.
    let agy_harness = acp::AcpHarness::with_test_paths(
        acp::AcpBackend::Agy,
        mock_agy.clone(),
        HeadlessPermissions::Auto,
        tmp.path().join("state-link"),
    );
    let composite: Arc<dyn AgentHost> =
        Arc::new(composite::CompositeHost::headless_only(vec![Box::new(
            agy_harness,
        )]));
    let mut link = AgentLink::connect(Arc::clone(&composite), scope.clone(), repo.clone(), None);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !link.has_searched() && Instant::now() < deadline {
        link.poll();
        thread::sleep(Duration::from_millis(10));
    }
    assert!(link
        .known_candidates()
        .iter()
        .any(|t| t.id == "agy:parent-warm"));
    drop(link);
    let log_after_drop = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log_after_drop.contains("\"event\": \"exit\""),
        "warm agy acp should shut down synchronously on AgentLink::drop:\n{log_after_drop}"
    );
    drop(composite);

    // R2: Killing a warm process right before list_agents (BrokenPipe race) respawns deterministically.
    let log_r2 = tmp.path().join("agy-r2.jsonl");
    let mock_r2 = write_mock_agy_wrapper(tmp.path(), &state_file, &log_r2);
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::Agy,
        mock_r2,
        HeadlessPermissions::Auto,
        tmp.path().join("state-r2"),
    );
    assert!(host
        .list_agents(&scope)
        .iter()
        .any(|t| t.id == "parent-warm"));
    let first_line = std::fs::read_to_string(&log_r2)
        .unwrap()
        .lines()
        .find(|line| line.contains("\"args\":"))
        .expect("spawn line")
        .to_string();
    let pid = serde_json::from_str::<Value>(&first_line).unwrap()["pid"]
        .as_u64()
        .expect("pid");
    let status = Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());

    assert!(host
        .list_agents(&scope)
        .iter()
        .any(|t| t.id == "parent-warm"));
    let r2_log = std::fs::read_to_string(&log_r2).unwrap();
    let r2_spawns = r2_log
        .lines()
        .filter(|line| line.contains("\"args\":"))
        .count();
    assert_eq!(r2_spawns, 2, "expected respawn after SIGKILL:\n{r2_log}");
}

#[cfg(unix)]
const MOCK_OPENCODE_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading

state_file = os.environ["MOCK_OC_STATE"]
log_file = os.environ["MOCK_OC_LOG"]
args = sys.argv[1:]
with open(log_file, "a") as f:
    f.write(json.dumps({
        "pid": os.getpid(),
        "args": args,
        "config_content": os.environ.get("OPENCODE_CONFIG_CONTENT"),
    }) + "\n")

def load_state():
    with open(state_file, "r") as f:
        return json.load(f)

def save_state(st):
    with open(state_file, "w") as f:
        json.dump(st, f)

out_lock = threading.Lock()
def emit(obj):
    with out_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def log_event(obj):
    with open(log_file, "a") as f:
        f.write(json.dumps(obj) + "\n")

pending_perm = {}
held_prompt = {"id": None, "event": None}
req_counter = [200]
unprompted = set()

def next_server_id():
    req_counter[0] += 1
    return req_counter[0]

def ask_permission(tool_call):
    pid = next_server_id()
    ev = threading.Event()
    holder = {}
    pending_perm[pid] = (ev, holder)
    emit({
        "jsonrpc": "2.0",
        "id": pid,
        "method": "session/request_permission",
        "params": {
            "sessionId": "active",
            "toolCall": tool_call,
            "options": [
                {"optionId": "once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "reject", "name": "Reject", "kind": "reject_once"},
            ],
        },
    })
    ev.wait(timeout=5)
    return holder.get("response")

def run_prompt_async(req_id, session_id, text, hold_ev=None):
    unprompted.discard(session_id)
    log_event({"prompt": {"sessionId": session_id, "text": text}})
    if "error-turn" in text:
        emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "provider rate limited"}})
        return
    if hold_ev is not None:
        hold_ev.wait(timeout=5)
        st = load_state()
        for s in st["sessions"]:
            if s["sessionId"] == session_id:
                s["updatedAt"] = "2026-12-18T12:05:00.250Z"
        save_state(st)
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
        return
    if "auto-perm-check" in text:
        r_edit = ask_permission({"toolCallId": "a1", "kind": "edit", "title": "Edit file"})
        r_shell = ask_permission({"toolCallId": "a2", "kind": "execute", "rawInput": {"command": "cargo test"}})
        log_event({"auto_perm_results": {"edit": r_edit, "shell": r_shell}})
    if "ro-perm-check" in text:
        r_read = ask_permission({"toolCallId": "r1", "kind": "read", "title": "src/main.rs"})
        r_search = ask_permission({"toolCallId": "r2", "kind": "search", "title": "grep"})
        r_fetch = ask_permission({"toolCallId": "r3", "kind": "fetch", "title": "https://example.com"})
        r_think = ask_permission({"toolCallId": "r4", "kind": "think", "title": "Explore subagent"})
        r_edit = ask_permission({"toolCallId": "r5", "kind": "edit", "title": "src/main.rs"})
        # Mirror OpenCode v1 ACP (#7370): emit command on session/update tool_call_update,
        # then send session/request_permission with empty rawInput: {} for the same toolCallId.
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "r6",
                    "status": "in_progress",
                    "rawInput": {"command": "lumiere thread reply t1 --repo '/repo' --author opencode --body 'ok'"},
                },
            },
        })
        r_lum = ask_permission({
            "toolCallId": "r6",
            "kind": "execute",
            "rawInput": {},
        })
        emit({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "r7",
                    "status": "in_progress",
                    "rawInput": {"command": "git push --force"},
                },
            },
        })
        r_bad = ask_permission({
            "toolCallId": "r7",
            "kind": "execute",
            "rawInput": {},
        })
        log_event({
            "ro_perm_results": {
                "read": r_read,
                "search": r_search,
                "fetch": r_fetch,
                "think": r_think,
                "edit": r_edit,
                "lumiere": r_lum,
                "bad": r_bad,
            }
        })
    st = load_state()
    for s in st["sessions"]:
        if s["sessionId"] == session_id:
            s["updatedAt"] = "2026-12-18T12:10:00.500Z"
    save_state(st)
    emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "method" not in msg and "id" in msg:
        entry = pending_perm.pop(msg["id"], None)
        if entry:
            ev, holder = entry
            holder["response"] = msg
            ev.set()
        continue
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        st = load_state()
        legacy = st.get("legacy_load_only", False)
        caps = {
            "loadSession": True,
            "sessionCapabilities": {"fork": {}, "list": {}, "close": None} if legacy else {
                "additionalDirectories": {},
                "close": {},
                "delete": {},
                "fork": {},
                "list": {},
                "resume": {},
            },
        }
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": caps,
                "agentInfo": {"name": "OpenCode", "version": "2.6.4"},
            },
        })
    elif method == "session/list":
        st = load_state()
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": st["sessions"]}})
    elif method == "session/fork":
        st = load_state()
        st["fork_seq"] = st.get("fork_seq", 0) + 1
        fid = f"ses_fork_{st['fork_seq']}"
        st["sessions"].append({
            "sessionId": fid,
            "cwd": params["cwd"],
            "title": "Forked OpenCode",
            "updatedAt": f"2026-12-18T12:0{st['fork_seq']}:00.000Z",
        })
        save_state(st)
        log_event({
            "method": "session/fork",
            "parent": params["sessionId"],
            "cwd": params["cwd"],
            "additionalDirectories": params.get("additionalDirectories"),
            "fork_id": fid,
        })
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": fid,
                "modes": {
                    "currentModeId": "build",
                    "availableModes": [{"id": "build"}, {"id": "plan"}, {"id": "auto"}, {"id": "default"}],
                },
            },
        })
    elif method in ("session/resume", "session/load"):
        log_event({
            "method": method,
            "sessionId": params["sessionId"],
            "cwd": params["cwd"],
            "additionalDirectories": params.get("additionalDirectories"),
        })
        if method == "session/load":
            emit({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"sessionId": params["sessionId"], "update": {"sessionUpdate": "user_message_chunk"}},
            })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"configOptions": []}})
    elif method == "session/new":
        st = load_state()
        nid = "ses_new_1"
        unprompted.add(nid)
        st["sessions"].append({
            "sessionId": nid,
            "cwd": params["cwd"],
            "title": "New session",
            "updatedAt": "2026-12-18T12:00:00.000Z",
        })
        save_state(st)
        log_event({
            "method": "session/new",
            "cwd": params["cwd"],
            "additionalDirectories": params.get("additionalDirectories"),
            "sessionId": nid,
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": nid}})
    elif method == "session/close":
        sid = params["sessionId"]
        log_event({"method": "session/close", "sessionId": sid})
        if sid in unprompted:
            unprompted.discard(sid)
            st = load_state()
            st["sessions"] = [s for s in st["sessions"] if s["sessionId"] != sid]
            save_state(st)
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/set_mode":
        log_event({"method": "session/set_mode", "modeId": params.get("modeId")})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        hold_ev = None
        if "hold-turn" in text:
            hold_ev = threading.Event()
            held_prompt["id"] = req_id
            held_prompt["event"] = hold_ev
        threading.Thread(
            target=run_prompt_async,
            args=(req_id, params["sessionId"], text, hold_ev),
            daemon=True,
        ).start()
    elif method == "session/cancel":
        log_event({"method": "session/cancel", "sessionId": params.get("sessionId")})
        if held_prompt["event"]:
            held_prompt["event"].set()
log_event({"event": "exit", "pid": os.getpid()})
"#;

#[cfg(unix)]
fn write_mock_opencode_wrapper(dir: &Path, state_file: &Path, log_file: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let py_script = dir.join("mock-opencode.py");
    std::fs::write(&py_script, MOCK_OPENCODE_SCRIPT).unwrap();
    let wrapper = dir.join("mock-opencode");
    let body = format!(
        "#!/bin/sh\nexport MOCK_OC_STATE='{}'\nexport MOCK_OC_LOG='{}'\nexec python3 '{}' \"$@\"\n",
        state_file.display(),
        log_file.display(),
        py_script.display(),
    );
    std::fs::write(&wrapper, body).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[cfg(unix)]
#[test]
fn test_opencode_acp_host_discovery_fork_close_additional_dirs_and_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let api = ws.join("api");
    let web = ws.join("web");
    std::fs::create_dir_all(&api).unwrap();
    std::fs::create_dir_all(&web).unwrap();

    let state_file = tmp.path().join("oc-state.json");
    let log_file = tmp.path().join("oc-log.jsonl");
    let initial_state = serde_json::json!({
        "fork_seq": 0,
        "sessions": [
            {"sessionId": "ses_parent", "cwd": api.display().to_string(), "title": "Review API", "updatedAt": "2026-12-18T11:00:00.000Z"},
            {
                "sessionId": "ses_subagent",
                "cwd": api.display().to_string(),
                "title": "Explore codebase",
                "updatedAt": "2026-12-18T11:30:00.000Z",
                "_meta": {"opencode/child-session": {"id": "ses_subagent", "parentID": "ses_parent", "title": "Explore codebase"}}
            },
        ]
    });
    std::fs::write(&state_file, initial_state.to_string()).unwrap();

    let mock_oc = write_mock_opencode_wrapper(tmp.path(), &state_file, &log_file);
    let state_dir = tmp.path().join("state");
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::OpenCode,
        mock_oc,
        HeadlessPermissions::Auto,
        state_dir.clone(),
    );
    let scope = ReviewScope::direct(vec![api.clone(), web.clone()]);

    // Discovery filters out OpenCode subagent child sessions.
    let listed = host.list_agents(&scope);
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["new", "ses_parent"]);
    assert_eq!(listed[1].status.app, "opencode");

    // First attach forks ses_parent, passes additionalDirectories for multi-repo workspace,
    // holds Working, then detach sends session/cancel + session/close.
    let first = host.attach_agent("ses_parent", &scope).unwrap().unwrap();
    assert_eq!(first.id, "ses_fork_1");
    host.send_message("ses_fork_1", "hold-turn").unwrap();
    wait_for_acp_state(&host, "ses_fork_1", &AgentState::Working);
    host.detach_agent("ses_fork_1");

    // Re-attaching ses_parent reuses ses_fork_1 via session/resume; Auto picks allow_once ("once").
    let resumed = host.attach_agent("ses_parent", &scope).unwrap().unwrap();
    assert_eq!(resumed.id, "ses_fork_1");
    host.send_message("ses_fork_1", "auto-perm-check").unwrap();
    wait_for_acp_state(&host, "ses_fork_1", &AgentState::Idle);
    host.send_message("ses_fork_1", "error-turn").unwrap();
    assert_recoverable_error_and_retry(&host, "ses_fork_1", "provider rate limited");
    host.detach_agent("ses_fork_1");

    // Unprompted "+ New" session is discarded by session/close and pruned from ForkLedger.
    let created = host.attach_agent("new", &scope).unwrap().unwrap();
    assert_eq!(created.id, "ses_new_1");
    host.detach_agent("ses_new_1");
    let ledger_text = std::fs::read_to_string(state_dir.join("headless-forks.json")).unwrap();
    assert!(ledger_text.contains("\"ses_fork_1\""), "{ledger_text}");
    assert!(!ledger_text.contains("\"ses_new_1\""), "{ledger_text}");

    assert_opencode_auto_log(&log_file, &web);
}

#[cfg(unix)]
fn assert_opencode_auto_log(log_file: &Path, extra_repo: &Path) {
    let log_text = std::fs::read_to_string(log_file).unwrap();
    let spawn_lines: Vec<Value> = log_text
        .lines()
        .filter(|line| line.contains("\"args\":"))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(spawn_lines.len(), 1, "expected warm reuse:\n{log_text}");
    assert_eq!(spawn_lines[0]["args"], serde_json::json!(["acp"]));
    assert!(spawn_lines[0]["config_content"].is_null());
    assert!(!log_text.contains("\"method\": \"session/set_mode\""));
    for needle in [
        "\"method\": \"session/fork\"",
        "\"method\": \"session/resume\"",
        "\"method\": \"session/cancel\"",
        "\"method\": \"session/close\"",
        "\"method\": \"session/new\"",
    ] {
        assert!(log_text.contains(needle), "missing {needle}:\n{log_text}");
    }
    let fork_line = log_text
        .lines()
        .find(|line| line.contains("\"method\": \"session/fork\""))
        .expect("fork logged");
    let fork_json: Value = serde_json::from_str(fork_line).unwrap();
    assert_eq!(
        fork_json["additionalDirectories"],
        serde_json::json!([extra_repo.display().to_string()])
    );

    let auto_perm_line = log_text
        .lines()
        .find(|line| line.contains("\"auto_perm_results\""))
        .expect("auto_perm_results logged");
    let auto_perms = &serde_json::from_str::<Value>(auto_perm_line).unwrap()["auto_perm_results"];
    assert_eq!(auto_perms["edit"]["result"]["outcome"]["optionId"], "once");
    assert_eq!(auto_perms["shell"]["result"]["outcome"]["optionId"], "once");
}

#[cfg(unix)]
#[test]
fn test_opencode_acp_host_readonly_config_permissions_and_load_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let state_file = tmp.path().join("oc-ro-state.json");
    let log_file = tmp.path().join("oc-ro-log.jsonl");
    let initial_state = serde_json::json!({
        "fork_seq": 0,
        "legacy_load_only": true,
        "sessions": [
            {"sessionId": "ses_ro", "cwd": repo.display().to_string(), "title": "RO session", "updatedAt": "2026-12-18T11:00:00.000Z"},
        ]
    });
    std::fs::write(&state_file, initial_state.to_string()).unwrap();

    let mock_oc = write_mock_opencode_wrapper(tmp.path(), &state_file, &log_file);
    let state_dir = tmp.path().join("state");
    let scope = ReviewScope::direct(vec![repo, other]);
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::OpenCode,
        mock_oc,
        HeadlessPermissions::ReadOnly,
        state_dir,
    );

    let first = host.attach_agent("ses_ro", &scope).unwrap().unwrap();
    host.send_message(&first.id, "ro-perm-check").unwrap();
    wait_for_acp_state(&host, &first.id, &AgentState::Idle);
    host.detach_agent(&first.id);

    // Without sessionCapabilities.resume, re-attaching falls back to session/load.
    let reloaded = host.attach_agent("ses_ro", &scope).unwrap().unwrap();
    assert_eq!(reloaded.id, first.id);
    host.detach_agent(&reloaded.id);

    assert_opencode_readonly_log(&log_file);
}

#[cfg(unix)]
fn assert_opencode_readonly_log(log_file: &Path) {
    let log_text = std::fs::read_to_string(log_file).unwrap();
    let spawn_line = log_text
        .lines()
        .find(|line| line.contains("\"config_content\""))
        .expect("spawn line logged");
    let spawn_json: Value = serde_json::from_str(spawn_line).unwrap();
    let cfg_raw = spawn_json["config_content"]
        .as_str()
        .expect("OPENCODE_CONFIG_CONTENT set in ReadOnly mode");
    let cfg: Value = serde_json::from_str(cfg_raw).unwrap();
    for tool in ["*", "edit", "write", "patch", "task", "todowrite"] {
        assert_eq!(cfg["permission"][tool], "deny", "expected {tool} deny");
    }
    for tool in ["read", "glob", "grep", "webfetch", "websearch"] {
        assert_eq!(cfg["permission"][tool], "allow", "expected {tool} allow");
    }
    assert_eq!(cfg["permission"]["bash"], "ask");
    assert_eq!(cfg["permission"]["external_directory"], "ask");

    assert!(log_text.contains("\"method\": \"session/load\""));
    assert!(!log_text.contains("\"method\": \"session/resume\""));
    assert!(!log_text.contains("\"method\": \"session/close\""));
    assert!(!log_text.contains("\"method\": \"session/set_mode\""));
    let load_line = log_text
        .lines()
        .find(|line| line.contains("\"method\": \"session/load\""))
        .expect("load logged");
    let load_json: Value = serde_json::from_str(load_line).unwrap();
    assert!(load_json["additionalDirectories"].is_null());

    let perm_line = log_text
        .lines()
        .find(|line| line.contains("\"ro_perm_results\""))
        .expect("ro_perm_results logged");
    let perms = &serde_json::from_str::<Value>(perm_line).unwrap()["ro_perm_results"];
    assert_eq!(perms["read"]["result"]["outcome"]["optionId"], "once");
    assert_eq!(perms["search"]["result"]["outcome"]["optionId"], "once");
    assert_eq!(perms["fetch"]["result"]["outcome"]["optionId"], "once");
    assert_eq!(perms["lumiere"]["result"]["outcome"]["optionId"], "once");
    assert_eq!(perms["think"]["result"]["outcome"]["optionId"], "reject");
    assert_eq!(perms["edit"]["result"]["outcome"]["optionId"], "reject");
    assert_eq!(perms["bad"]["result"]["outcome"]["optionId"], "reject");
}

#[cfg(unix)]
const MOCK_VIBE_ACP_SCRIPT: &str = r#"import json, os, sys, threading

state_path = os.environ["MOCK_VIBE_STATE"]
log_path = os.environ["MOCK_VIBE_LOG"]
write_lock = threading.Lock()
pending_perm = {}
perm_seq = 0

def log_event(obj):
    with write_lock:
        with open(log_path, "a", encoding="utf-8") as fh:
            fh.write(json.dumps(obj) + "\n")

def emit(obj):
    with write_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def load_state():
    with open(state_path, "r", encoding="utf-8") as fh:
        return json.load(fh)

def save_state(st):
    with open(state_path, "w", encoding="utf-8") as fh:
        json.dump(st, fh)

log_event({"args": sys.argv[1:], "pid": os.getpid()})

VIBE_MODES = {
    "currentModeId": "smart-approve",
    "availableModes": [
        {"id": "ask", "name": "Ask"},
        {"id": "accept-edits", "name": "Accept Edits"},
        {"id": "smart-approve", "name": "Smart Approve"},
        {"id": "auto-approve", "name": "Auto Approve"},
    ],
}

def ask_vibe_permission(session_id, tool_call):
    global perm_seq
    perm_seq += 1
    pid = f"perm-{perm_seq}"
    ev = threading.Event()
    holder = {}
    pending_perm[pid] = (ev, holder)
    emit({
        "jsonrpc": "2.0",
        "id": pid,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "toolCall": tool_call,
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "allow_always", "name": "Allow for session", "kind": "allow_always"},
                {"optionId": "allow_always_permanent", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "reject_once", "name": "Deny", "kind": "reject_once"},
            ],
        },
    })
    ev.wait(timeout=5)
    return holder.get("response")

def emit_tool_update(session_id, update):
    emit({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": session_id, "update": update},
    })

def run_prompt_async(req_id, session_id, text):
    log_event({"prompt": {"sessionId": session_id, "text": text}})
    if "auto-perm-check" in text:
        emit_tool_update(session_id, {
            "sessionUpdate": "tool_call",
            "toolCallId": "v1",
            "kind": "edit",
            "title": "Edit src/lib.rs",
        })
        r_edit = ask_vibe_permission(session_id, {"toolCallId": "v1"})
        log_event({"auto_perm_results": {"edit": r_edit}})
    if "ro-perm-check" in text:
        for cid, kind, raw_input in [
            ("vr1", "read", {"filePath": "src/main.rs"}),
            ("vr2", "search", {"pattern": "TODO"}),
            ("vr3", "fetch", {"url": "https://example.com"}),
            ("vr4", "think", {"agent": "explore"}),
            ("vr5", "edit", {"filePath": "src/main.rs"}),
            ("vr7", "execute", {"command": "rm -rf /tmp/x"}),
        ]:
            emit_tool_update(session_id, {
                "sessionUpdate": "tool_call",
                "toolCallId": cid,
                "kind": kind,
                "rawInput": raw_input,
            })
        # Split update: tool_call announces kind, tool_call_update later fills rawInput.
        emit_tool_update(session_id, {
            "sessionUpdate": "tool_call",
            "toolCallId": "vr6",
            "kind": "execute",
        })
        emit_tool_update(session_id, {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "vr6",
            "rawInput": {"command": "lumiere thread reply t1 --repo '/repo' --author vibe --body 'ok'"},
        })
        # Main-session vibe-acp permission requests carry only toolCallId.
        results = {
            name: ask_vibe_permission(session_id, {"toolCallId": cid})
            for name, cid in [
                ("read", "vr1"),
                ("search", "vr2"),
                ("fetch", "vr3"),
                ("think", "vr4"),
                ("edit", "vr5"),
                ("lumiere", "vr6"),
                ("bad", "vr7"),
                ("uncached", "vr_unknown"),
            ]
        }
        log_event({"ro_perm_results": results})
    st = load_state()
    for s in st["sessions"]:
        if s["sessionId"] == session_id:
            s["updatedAt"] = "2026-12-19T12:10:00.500Z"
    save_state(st)
    emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "method" not in msg and "id" in msg:
        entry = pending_perm.pop(msg["id"], None)
        if entry:
            ev, holder = entry
            holder["response"] = msg
            ev.set()
        continue
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "sessionCapabilities": {
                        "close": {},
                        "delete": {},
                        "fork": {},
                        "list": {},
                        "resume": {},
                    },
                },
                "agentInfo": {"name": "@mistralai/mistral-vibe", "version": "3.2.7"},
            },
        })
    elif method == "session/list":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessions": load_state()["sessions"]}})
    elif method == "session/fork":
        if params["sessionId"] == "ses_open_elsewhere":
            emit({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -31011,
                    "message": "This session is open in another Vibe window. Close it there, then try again.",
                },
            })
            continue
        st = load_state()
        st["fork_seq"] = st.get("fork_seq", 0) + 1
        fid = f"vibe_fork_{st['fork_seq']}"
        st["sessions"].append({
            "sessionId": fid,
            "cwd": params["cwd"],
            "title": "Forked Vibe",
            "updatedAt": f"2026-12-19T12:0{st['fork_seq']}:00.000Z",
        })
        save_state(st)
        log_event({
            "method": "session/fork",
            "parent": params["sessionId"],
            "cwd": params["cwd"],
            "additionalDirectories": params.get("additionalDirectories"),
            "fork_id": fid,
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": fid, "modes": VIBE_MODES}})
    elif method == "session/resume":
        log_event({
            "method": "session/resume",
            "sessionId": params["sessionId"],
            "additionalDirectories": params.get("additionalDirectories"),
        })
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"modes": VIBE_MODES}})
    elif method == "session/close":
        log_event({"method": "session/close", "sessionId": params["sessionId"]})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/set_mode":
        log_event({"method": "session/set_mode", "modeId": params.get("modeId")})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        threading.Thread(
            target=run_prompt_async,
            args=(req_id, params["sessionId"], text),
            daemon=True,
        ).start()
"#;

#[cfg(unix)]
fn write_mock_vibe_wrapper(dir: &Path, state_file: &Path, log_file: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let py_script = dir.join("mock-vibe-acp.py");
    std::fs::write(&py_script, MOCK_VIBE_ACP_SCRIPT).unwrap();
    let wrapper = dir.join("vibe-acp");
    let body = format!(
        "#!/bin/sh\nexport MOCK_VIBE_STATE='{}'\nexport MOCK_VIBE_LOG='{}'\nexec python3 '{}' \"$@\"\n",
        state_file.display(),
        log_file.display(),
        py_script.display(),
    );
    std::fs::write(&wrapper, body).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[cfg(unix)]
#[test]
fn test_vibe_acp_host_discovery_fork_open_elsewhere_and_auto_permissions() {
    let tmp = tempfile::tempdir().unwrap();
    let api = tmp.path().join("api");
    let web = tmp.path().join("web");
    std::fs::create_dir_all(&api).unwrap();
    std::fs::create_dir_all(&web).unwrap();

    let state_file = tmp.path().join("vibe-state.json");
    let log_file = tmp.path().join("vibe-log.jsonl");
    let initial_state = serde_json::json!({
        "fork_seq": 0,
        "sessions": [
            {"sessionId": "ses_parent", "cwd": api.display().to_string(), "title": "Refactor auth", "updatedAt": "2026-12-19T11:00:00.000Z"},
            {"sessionId": "ses_open_elsewhere", "cwd": api.display().to_string(), "title": "Live window", "updatedAt": "2026-12-19T11:30:00.000Z"},
        ]
    });
    std::fs::write(&state_file, initial_state.to_string()).unwrap();

    let mock_vibe = write_mock_vibe_wrapper(tmp.path(), &state_file, &log_file);
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::Vibe,
        mock_vibe,
        HeadlessPermissions::Auto,
        tmp.path().join("state"),
    );
    let scope = ReviewScope::direct(vec![api.clone(), web.clone()]);

    let listed = host.list_agents(&scope);
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["new", "ses_open_elsewhere", "ses_parent"]);
    assert_eq!(listed[1].status.app, "vibe");

    let busy_err = host.attach_agent("ses_open_elsewhere", &scope).unwrap_err();
    assert!(
        busy_err.contains("open in another Vibe window"),
        "expected open-elsewhere error, got: {busy_err}"
    );

    let forked = host.attach_agent("ses_parent", &scope).unwrap().unwrap();
    assert_eq!(forked.id, "vibe_fork_1");
    host.send_message("vibe_fork_1", "auto-perm-check").unwrap();
    wait_for_acp_state(&host, "vibe_fork_1", &AgentState::Idle);
    host.detach_agent("vibe_fork_1");

    let resumed = host.attach_agent("ses_parent", &scope).unwrap().unwrap();
    assert_eq!(resumed.id, "vibe_fork_1");
    host.detach_agent("vibe_fork_1");

    let log_text = std::fs::read_to_string(&log_file).unwrap();
    let spawn_line = log_text
        .lines()
        .find(|line| line.contains("\"args\":"))
        .expect("spawn logged");
    let spawn_json: Value = serde_json::from_str(spawn_line).unwrap();
    assert_eq!(spawn_json["args"], serde_json::json!([]));
    assert!(!log_text.contains("\"method\": \"session/set_mode\""));
    assert!(log_text.contains("\"method\": \"session/resume\""));
    assert!(log_text.contains("\"method\": \"session/close\""));

    let fork_line = log_text
        .lines()
        .find(|line| line.contains("\"method\": \"session/fork\""))
        .expect("fork logged");
    let fork_json: Value = serde_json::from_str(fork_line).unwrap();
    assert_eq!(
        fork_json["additionalDirectories"],
        serde_json::json!([web.display().to_string()])
    );

    let auto_perm_line = log_text
        .lines()
        .find(|line| line.contains("\"auto_perm_results\""))
        .expect("auto_perm_results logged");
    let auto_perms = &serde_json::from_str::<Value>(auto_perm_line).unwrap()["auto_perm_results"];
    assert_eq!(
        auto_perms["edit"]["result"]["outcome"]["optionId"],
        "allow_once"
    );
}

#[cfg(unix)]
#[test]
fn test_vibe_acp_host_readonly_switches_to_ask_and_gates_minimal_tool_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let state_file = tmp.path().join("vibe-ro-state.json");
    let log_file = tmp.path().join("vibe-ro-log.jsonl");
    let initial_state = serde_json::json!({
        "fork_seq": 0,
        "sessions": [
            {"sessionId": "ses_ro", "cwd": repo.display().to_string(), "title": "RO Vibe", "updatedAt": "2026-12-19T11:00:00.000Z"},
        ]
    });
    std::fs::write(&state_file, initial_state.to_string()).unwrap();

    let mock_vibe = write_mock_vibe_wrapper(tmp.path(), &state_file, &log_file);
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::Vibe,
        mock_vibe,
        HeadlessPermissions::ReadOnly,
        tmp.path().join("state"),
    );
    let scope = ReviewScope::direct(vec![repo]);

    let forked = host.attach_agent("ses_ro", &scope).unwrap().unwrap();
    host.send_message(&forked.id, "ro-perm-check").unwrap();
    wait_for_acp_state(&host, &forked.id, &AgentState::Idle);
    host.detach_agent(&forked.id);

    let log_text = std::fs::read_to_string(&log_file).unwrap();
    assert!(
        log_text.contains("\"method\": \"session/set_mode\", \"modeId\": \"ask\""),
        "expected ReadOnly Vibe to switch mode to ask:\n{log_text}"
    );
    let perm_line = log_text
        .lines()
        .find(|line| line.contains("\"ro_perm_results\""))
        .expect("ro_perm_results logged");
    let perms = &serde_json::from_str::<Value>(perm_line).unwrap()["ro_perm_results"];
    for allowed in ["read", "search", "fetch", "lumiere"] {
        assert_eq!(
            perms[allowed]["result"]["outcome"]["optionId"], "allow_once",
            "expected {allowed} allowed"
        );
    }
    for denied in ["think", "edit", "bad", "uncached"] {
        assert_eq!(
            perms[denied]["result"]["outcome"]["optionId"], "reject_once",
            "expected {denied} denied"
        );
    }
}

fn write_codex_rollout(
    sessions_root: &Path,
    date_path: &str,
    id: &str,
    cwd: &Path,
    source_json: &str,
    extra_lines: &[&str],
) -> PathBuf {
    let dir = sessions_root.join(date_path);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("rollout-2026-12-16T00-00-00-{id}.jsonl"));
    let mut body = format!(
        "{{\"timestamp\":\"2026-12-16T00:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"{}\",\"source\":{source_json}}}}}\n",
        cwd.display()
    );
    for line in extra_lines {
        body.push_str(line);
        body.push('\n');
    }
    std::fs::write(&path, body).unwrap();
    path
}

fn seed_codex_discovery_fixture(tmp: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let ws = tmp.join("workspace");
    let repo = ws.join("repo");
    let sub = repo.join("crates/app");
    let other = ws.join("other");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&other).unwrap();

    let codex_home = tmp.join("codex-home");
    let sessions_root = codex_home.join("sessions");

    let parent_path = write_codex_rollout(
        &sessions_root,
        "2026/12/15",
        "019c0000-parent-0001",
        &repo,
        "\"cli\"",
        &[
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"<environment_context>\\n<cwd>/tmp</cwd>\\n</environment_context>\"}]}}",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"# AGENTS.md instructions for /repo\\n\\n<INSTRUCTIONS>\\nFollow rules\\n</INSTRUCTIONS>\"}]}}",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"Refactor  diff\\nrenderer\"}]}}",
        ],
    );
    let fork_path = write_codex_rollout(
        &sessions_root,
        "2026/12/16",
        "019c0000-fork-0001",
        &repo,
        "\"appServer\"",
        &[],
    );
    write_codex_rollout(
        &sessions_root,
        "2026/12/16",
        "019c0000-indexed-0002",
        &sub,
        "\"vscode\"",
        &["{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Fallback msg\"}}"],
    );
    write_codex_rollout(
        &sessions_root,
        "2026/12/14",
        "019c0000-workspace-0003",
        &ws,
        "\"cli\"",
        &["{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Workspace question\"}}"],
    );
    write_codex_rollout(
        &sessions_root,
        "2026/12/16",
        "019c0000-subagent-0004",
        &repo,
        "{\"subAgent\":\"review\"}",
        &["{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Subagent prompt\"}}"],
    );
    write_codex_rollout(
        &sessions_root,
        "2026/12/16",
        "019c0000-other-0005",
        &other,
        "\"cli\"",
        &[],
    );

    // Later entry in session_index.jsonl overrides earlier title for the same thread ID.
    std::fs::write(
        codex_home.join("session_index.jsonl"),
        "{\"id\":\"019c0000-indexed-0002\",\"thread_name\":\"Old name\"}\n\
         {\"id\":\"019c0000-indexed-0002\",\"thread_name\":\"Indexed  title\\nupdated\"}\n",
    )
    .unwrap();

    let state_dir = tmp.join("state");
    fork_ledger::ForkLedger::in_state_dir(state_dir.clone())
        .upsert_record(fork_ledger::ForkRecord {
            harness: "codex".to_string(),
            parent_id: Some("019c0000-parent-0001".to_string()),
            parent_snapshot: fork_ledger::SessionSnapshot::from_path(&parent_path),
            fork_id: "019c0000-fork-0001".to_string(),
            fork_path: Some(fork_path.clone()),
            fork_snapshot: fork_ledger::SessionSnapshot::from_path(&fork_path),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    (repo, codex_home, state_dir, fork_path)
}

#[test]
fn test_codex_session_discovery_index_names_subagent_filter_and_folding() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, codex_home, state_dir, fork_path) = seed_codex_discovery_fixture(tmp.path());

    let host = codex_app_server::CodexAppServerHost::with_test_paths(
        PathBuf::from("/nonexistent/codex"),
        HeadlessPermissions::Auto,
        state_dir,
        Some(codex_home.clone()),
    );
    let scope = ReviewScope::for_single_repo(repo.clone(), None, None);
    let listed = host.list_agents(&scope);
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();

    assert_eq!(ids[0], "new");
    assert!(listed[0].session_info().unwrap().is_new);
    assert!(!ids.contains(&"019c0000-fork-0001"));
    assert!(!ids.contains(&"019c0000-subagent-0004"));
    assert!(!ids.contains(&"019c0000-other-0005"));
    assert_eq!(ids.len(), 4);
    assert_eq!(*ids.last().unwrap(), "019c0000-workspace-0003");

    let parent_info = listed
        .iter()
        .find(|t| t.id == "019c0000-parent-0001")
        .unwrap()
        .session_info()
        .unwrap();
    assert_eq!(parent_info.summary, "Refactor diff renderer");
    assert_eq!(parent_info.fork_status, ForkStatus::ResumableFork);

    let indexed_info = listed
        .iter()
        .find(|t| t.id == "019c0000-indexed-0002")
        .unwrap()
        .session_info()
        .unwrap();
    assert_eq!(indexed_info.summary, "Indexed title updated");

    assert_eq!(
        host.find_agent("019c0000-indexed").map(|t| t.id),
        Some("019c0000-indexed-0002".to_string())
    );
    assert_eq!(
        host.find_agent("new").map(|t| t.id),
        Some("new".to_string())
    );

    // When a shared daemon socket exists in Auto mode, suppress stale ReadOnly fork badges
    // on parents while still folding the owned child fork out of the picker.
    #[cfg(unix)]
    {
        let sock_dir = codex_home.join("app-server-control");
        let sock_path = sock_dir.join("app-server-control.sock");
        std::fs::create_dir_all(&sock_dir).unwrap();
        std::fs::write(&sock_path, "").unwrap();
        let with_daemon = host.list_agents(&scope);
        assert!(!with_daemon.iter().any(|t| t.id == "019c0000-fork-0001"));
        assert_eq!(
            with_daemon
                .iter()
                .find(|t| t.id == "019c0000-parent-0001")
                .unwrap()
                .session_info()
                .unwrap()
                .fork_status,
            ForkStatus::None
        );
        std::fs::remove_file(&sock_path).unwrap();
    }

    // External modification to the fork rollout un-folds it and clears ResumableFork on parent.
    std::fs::write(
        &fork_path,
        format!(
            "{{\"timestamp\":\"2026-12-16T00:01:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"019c0000-fork-0001\",\"cwd\":\"{}\",\"source\":\"cli\"}}}}\n\
             {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"user_message\",\"message\":\"Edited externally\"}}}}\n",
            repo.display()
        ),
    )
    .unwrap();
    let after_edit = host.list_agents(&scope);
    assert!(after_edit.iter().any(|t| t.id == "019c0000-fork-0001"));
    assert_eq!(
        after_edit
            .iter()
            .find(|t| t.id == "019c0000-parent-0001")
            .unwrap()
            .session_info()
            .unwrap()
            .fork_status,
        ForkStatus::None
    );
}

#[test]
fn test_codex_find_agent_filename_fast_path_and_fallbacks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let codex_home = tmp.path().join("codex-home");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo).unwrap();
    write_codex_rollout(
        &codex_home.join("sessions"),
        "2026/12/15",
        "019c0000-parent-0001",
        &repo,
        "\"cli\"",
        &["{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Exact rollout\"}}"],
    );
    let custom_dir = codex_home.join("sessions/2026/12/16");
    std::fs::create_dir_all(&custom_dir).unwrap();
    std::fs::write(
        custom_dir.join("custom-name.jsonl"),
        format!(
            "{{\"timestamp\":\"2026-12-16T00:02:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"019c0000-custom-0001\",\"cwd\":\"{}\",\"source\":\"cli\"}}}}\n\
             {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"user_message\",\"message\":\"Custom file\"}}}}\n",
            repo.display()
        ),
    )
    .unwrap();

    let host = codex_app_server::CodexAppServerHost::with_test_paths(
        PathBuf::from("/nonexistent/codex"),
        HeadlessPermissions::Auto,
        state_dir,
        Some(codex_home),
    );
    assert_eq!(
        host.find_agent("019c0000-parent-0001").unwrap().id,
        "019c0000-parent-0001"
    );
    assert_eq!(
        host.find_agent("019c0000-parent").unwrap().id,
        "019c0000-parent-0001"
    );
    assert_eq!(
        host.find_agent("019c0000-custom-0001").unwrap().id,
        "019c0000-custom-0001"
    );
}

#[cfg(unix)]
const MOCK_CODEX_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading

if sys.argv[1:4] == ["app-server", "daemon", "start"]:
    sys.exit(1)

codex_home = os.environ["CODEX_HOME"]
log_file = os.path.join(codex_home, "codex-log.jsonl")
counter_file = os.path.join(codex_home, "fork-counter.txt")

with open(log_file, "a") as f:
    f.write(json.dumps({"args": sys.argv[1:], "lumiere_bin": os.environ.get("LUMIERE_BIN")}) + "\n")

out_lock = threading.Lock()
def emit(obj):
    with out_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

def log_event(obj):
    with open(log_file, "a") as f:
        f.write(json.dumps(obj) + "\n")

pending_req = {}
req_seq = [500]
turn_seq = [0]
active_threads = {}
held_turns = {}

def next_server_id():
    req_seq[0] += 1
    return req_seq[0]

def server_call(method, params):
    rid = next_server_id()
    ev = threading.Event()
    holder = {}
    pending_req[rid] = (ev, holder)
    emit({"id": rid, "method": method, "params": params})
    ev.wait(timeout=5)
    return holder.get("response")

def run_turn(thread_id, turn_id, text, hold_ev=None):
    log_event({"turn": {"threadId": thread_id, "turnId": turn_id, "text": text}})
    emit({"method": "turn/started", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "inProgress"}}})
    if "crash-now" in text:
        sys.stderr.write("codex backend disconnected\n")
        sys.stderr.flush()
        os._exit(1)
    if "fail-turn" in text:
        emit({"method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "failed", "error": {"message": "model overloaded"}}}})
        emit({"method": "thread/status/changed", "params": {"threadId": thread_id, "status": {"type": "systemError"}}})
        return
    if "system-error-mid-turn" in text:
        emit({"method": "error", "params": {"threadId": thread_id, "willRetry": False, "error": {"message": "context limit"}}})
        emit({"method": "thread/status/changed", "params": {"threadId": thread_id, "status": {"type": "systemError"}}})
        return
    if "perm-check" in text:
        r_cmd_ok = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i1", "startedAtMs": 1,
            "command": "lumiere thread reply t1 --repo '/repo' --author codex --body 'looks good'",
        })
        r_cmd_shell_ok = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i1b", "startedAtMs": 1,
            "command": "/bin/bash -lc \"lumiere thread reply t1 --repo '/repo' --author codex --body 'a | b'\"",
        })
        r_cmd_bad = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i2", "startedAtMs": 2,
            "command": "lumiere thread reply t1 --body 'ok'; rm -rf /",
        })
        r_cmd_shell_inner_bad = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i2b", "startedAtMs": 2,
            "command": "/bin/zsh -lc \"lumiere thread reply t1 --body 'ok'; rm -rf /\"",
        })
        r_cmd_shell_outer_bad = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i2c", "startedAtMs": 2,
            "command": "/bin/bash -lc \"lumiere thread reply t1 --body 'ok'\" && rm -rf /",
        })
        r_cmd_shell_nested_bad = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i2d", "startedAtMs": 2,
            "command": "/bin/bash -lc \"sh -c 'lumiere thread reply t1 --body ok'\"",
        })
        r_cmd_shell_rel_bad = server_call("item/commandExecution/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i2e", "startedAtMs": 2,
            "command": "./sh -c \"lumiere thread reply t1 --body 'ok'\"",
        })
        r_v1_ok = server_call("execCommandApproval", {
            "conversationId": thread_id, "callId": "c1", "cwd": "/repo", "parsedCmd": [],
            "command": ["lumiere", "thread", "show", "t1", "--repo", "/repo"],
        })
        r_v1_shell_ok = server_call("execCommandApproval", {
            "conversationId": thread_id, "callId": "c1b", "cwd": "/repo", "parsedCmd": [],
            "command": ["/bin/bash", "-lc", "lumiere thread reply t1 --repo '/repo' --body 'ok'"],
        })
        r_v1_bad = server_call("execCommandApproval", {
            "conversationId": thread_id, "callId": "c2", "cwd": "/repo", "parsedCmd": [],
            "command": ["rm", "-rf", "/"],
        })
        r_v1_shell_bad = server_call("execCommandApproval", {
            "conversationId": thread_id, "callId": "c2b", "cwd": "/repo", "parsedCmd": [],
            "command": ["/bin/bash", "-lc", "lumiere thread reply t1 --body 'ok' && id"],
        })
        r_v1_shell_tmp_bad = server_call("execCommandApproval", {
            "conversationId": thread_id, "callId": "c2c", "cwd": "/repo", "parsedCmd": [],
            "command": ["/tmp/bash", "-lc", "lumiere thread reply t1 --body 'ok'"],
        })
        r_file = server_call("item/fileChange/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i3",
        })
        r_patch = server_call("applyPatchApproval", {"conversationId": thread_id, "callId": "c3"})
        r_perm = server_call("item/permissions/requestApproval", {
            "threadId": thread_id, "turnId": turn_id, "itemId": "i4",
            "permissions": {"network": {"enabled": True}},
        })
        r_input = server_call("item/tool/requestUserInput", {"threadId": thread_id, "turnId": turn_id})
        r_elicit = server_call("mcpServer/elicitation/request", {"threadId": thread_id, "serverName": "s"})
        r_unk = server_call("unknown/serverRequest", {})
        log_event({
            "perm_results": {
                "cmd_ok": r_cmd_ok,
                "cmd_shell_ok": r_cmd_shell_ok,
                "cmd_bad": r_cmd_bad,
                "cmd_shell_inner_bad": r_cmd_shell_inner_bad,
                "cmd_shell_outer_bad": r_cmd_shell_outer_bad,
                "cmd_shell_nested_bad": r_cmd_shell_nested_bad,
                "cmd_shell_rel_bad": r_cmd_shell_rel_bad,
                "v1_ok": r_v1_ok,
                "v1_shell_ok": r_v1_shell_ok,
                "v1_bad": r_v1_bad,
                "v1_shell_bad": r_v1_shell_bad,
                "v1_shell_tmp_bad": r_v1_shell_tmp_bad,
                "file": r_file,
                "patch": r_patch,
                "perm": r_perm,
                "input": r_input,
                "elicit": r_elicit,
                "unknown": r_unk,
            }
        })
    if hold_ev is not None:
        interrupted = hold_ev.wait(timeout=5)
        status = "interrupted" if interrupted else "completed"
        emit({"method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": status}}})
        return
    if "hold-release" in text:
        ev = threading.Event()
        held_turns[turn_id] = ev
        ev.wait(timeout=0.15)
    path = active_threads.get(thread_id)
    if path and os.path.exists(path):
        with open(path, "a") as f:
            f.write(json.dumps({"type": "event_msg", "payload": {"type": "task_complete", "text": text}}) + "\n")
    emit({"method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}})

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    if "method" not in msg and "id" in msg:
        entry = pending_req.pop(msg["id"], None)
        if entry:
            ev, holder = entry
            holder["response"] = msg
            ev.set()
        continue
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        emit({"id": req_id, "result": {"userAgent": "mock-codex", "codexHome": codex_home}})
    elif method == "initialized":
        log_event({"method": "initialized"})
    elif method == "thread/fork":
        n = int(open(counter_file).read().strip()) + 1 if os.path.exists(counter_file) else 1
        open(counter_file, "w").write(str(n))
        fid = f"codex-fork-{n}"
        sess_dir = os.path.join(codex_home, "sessions", "2026", "12", "16")
        os.makedirs(sess_dir, exist_ok=True)
        fpath = os.path.join(sess_dir, f"rollout-2026-12-16-{fid}.jsonl")
        with open(fpath, "w") as f:
            f.write(json.dumps({"type": "session_meta", "payload": {"id": fid, "cwd": params["cwd"], "source": "appServer"}}) + "\n")
        active_threads[fid] = fpath
        log_event({"method": "thread/fork", "params": params, "fork_id": fid})
        emit({"id": req_id, "result": {"thread": {"id": fid, "path": fpath, "cwd": params["cwd"], "forkedFromId": params["threadId"]}}})
    elif method == "thread/resume":
        fid = params["threadId"]
        fpath = os.path.join(codex_home, "sessions", "2026", "12", "16", f"rollout-2026-12-16-{fid}.jsonl")
        active_threads[fid] = fpath
        log_event({"method": "thread/resume", "params": params})
        emit({"id": req_id, "result": {"thread": {"id": fid, "path": fpath, "cwd": params["cwd"]}}})
    elif method == "thread/start":
        nid = "codex-new-1"
        npath = os.path.join(codex_home, "sessions", "2026", "12", "16", f"rollout-2026-12-16-{nid}.jsonl")
        active_threads[nid] = npath
        log_event({"method": "thread/start", "params": params})
        emit({"id": req_id, "result": {"thread": {"id": nid, "path": npath, "cwd": params["cwd"]}}})
    elif method == "turn/start":
        turn_seq[0] += 1
        tid = f"turn-{turn_seq[0]}"
        text = params["input"][0]["text"]
        hold_ev = threading.Event() if "wait-interrupt" in text else None
        if hold_ev is not None:
            held_turns[tid] = hold_ev
        emit({"id": req_id, "result": {"turn": {"id": tid, "status": "inProgress"}}})
        threading.Thread(
            target=run_turn,
            args=(params["threadId"], tid, text, hold_ev),
            daemon=True,
        ).start()
    elif method == "model/list":
        log_event({"method": "model/list"})
        emit({"id": req_id, "result": {"data": []}})
    elif method == "turn/interrupt":
        tid = params.get("turnId")
        log_event({"method": "turn/interrupt", "params": params})
        ev = held_turns.get(tid)
        if ev is not None:
            ev.set()
        emit({"id": req_id, "result": {}})
"#;

#[cfg(unix)]
fn write_mock_codex_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("mock-codex");
    std::fs::write(&script, MOCK_CODEX_SCRIPT).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
fn wait_for_codex_state(
    host: &codex_app_server::CodexAppServerHost,
    id: &str,
    expected: &AgentState,
) -> AgentStatus {
    wait_for_host_state(host, id, expected)
}

#[cfg(unix)]
#[test]
fn test_codex_app_server_fork_reuse_followup_and_interrupt_on_detach() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let codex_home = tmp.path().join("codex-home");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo).unwrap();
    write_codex_rollout(
        &codex_home.join("sessions"),
        "2026/12/15",
        "parent-codex-1",
        &repo,
        "\"cli\"",
        &["{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Audit parser\"}}"],
    );

    let mock_codex = write_mock_codex_script(tmp.path());
    let scope = ReviewScope::direct(vec![repo.clone()]);
    let host = codex_app_server::CodexAppServerHost::with_test_paths(
        mock_codex,
        HeadlessPermissions::Auto,
        state_dir.clone(),
        Some(codex_home.clone()),
    );

    // 1. First attach forks parent-codex-1 -> codex-fork-1.
    let first = host
        .attach_agent("parent-codex-1", &scope)
        .unwrap()
        .unwrap();
    assert_eq!(first.id, "codex-fork-1");
    assert_eq!(
        first.session_info().unwrap().parent_id.as_deref(),
        Some("parent-codex-1")
    );

    // 2. Prompt 1 holds briefly; prompt 2 queues client-side and runs automatically after turn 1.
    host.send_message("codex-fork-1", "hold-release first")
        .unwrap();
    host.send_message("codex-fork-1", "queued second").unwrap();
    wait_for_codex_state(&host, "codex-fork-1", &AgentState::Idle);

    // 3. Interrupt active turn cleanly on detach, then re-attach parent-codex-1 -> resumes codex-fork-1.
    host.send_message("codex-fork-1", "wait-interrupt").unwrap();
    wait_for_codex_state(&host, "codex-fork-1", &AgentState::Working);
    host.detach_agent("codex-fork-1");
    assert_eq!(host.inspect_agent("codex-fork-1"), None);

    let resumed = host
        .attach_agent("parent-codex-1", &scope)
        .unwrap()
        .unwrap();
    assert_eq!(resumed.id, "codex-fork-1");

    // 4. Failed turn + trailing systemError preserves specific error detail and allows retry;
    //    mid-turn systemError clears in_flight so retry still dispatches turn/start; exit is fatal.
    host.send_message("codex-fork-1", "fail-turn").unwrap();
    assert_recoverable_error_and_retry(&host, "codex-fork-1", "model overloaded");
    host.send_message("codex-fork-1", "system-error-mid-turn")
        .unwrap();
    assert_recoverable_error_and_retry(&host, "codex-fork-1", "context limit");

    host.send_message("codex-fork-1", "crash-now").unwrap();
    let crash_status = wait_for_codex_state(&host, "codex-fork-1", &AgentState::Error);
    assert!(crash_status.is_fatal_error());
    assert!(crash_status
        .error_detail()
        .is_some_and(|detail| detail.contains("codex backend disconnected")));
    let err = host
        .send_message("codex-fork-1", "after-crash")
        .unwrap_err();
    assert!(err.contains("codex backend disconnected"));

    // 5. "+ New codex session" without messages drops its unused ledger entry on detach.
    let created = host.attach_agent("new", &scope).unwrap().unwrap();
    assert_eq!(created.id, "codex-new-1");
    host.detach_agent("codex-new-1");
    let ledger_text = std::fs::read_to_string(state_dir.join("headless-forks.json")).unwrap();
    assert!(!ledger_text.contains("codex-new-1"));

    let log_text = std::fs::read_to_string(codex_home.join("codex-log.jsonl")).unwrap();
    assert!(log_text.contains("\"method\": \"initialized\""));
    assert!(log_text.contains("\"method\": \"thread/fork\""));
    assert!(log_text.contains("\"method\": \"thread/resume\""));
    assert!(log_text.contains("\"method\": \"thread/start\""));
    assert!(log_text.contains("\"method\": \"model/list\""));
    assert!(log_text.contains("\"method\": \"turn/interrupt\""));
    assert!(log_text.contains("\"sandbox\": \"workspace-write\""));
    assert!(log_text.contains("\"approvalPolicy\": \"never\""));
    assert!(log_text.contains("\"approvalsReviewer\": \"user\""));
    assert!(log_text.contains("sandbox_workspace_write.writable_roots"));
    let canonical_state = state_dir
        .canonicalize()
        .unwrap_or_else(|_| state_dir.clone());
    assert!(log_text.contains(&canonical_state.display().to_string()));
    assert!(log_text.contains("queued second"));
    assert!(log_text.contains("\"lumiere_bin\": \""));
}

#[cfg(unix)]
#[test]
fn test_codex_app_server_readonly_approvals_and_startup_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let codex_home = tmp.path().join("codex-home");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo).unwrap();
    write_codex_rollout(
        &codex_home.join("sessions"),
        "2026/12/15",
        "parent-codex-ro",
        &repo,
        "\"cli\"",
        &["{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"RO check\"}}"],
    );

    let mock_codex = write_mock_codex_script(tmp.path());
    let scope = ReviewScope::direct(vec![repo]);
    let host = codex_app_server::CodexAppServerHost::with_test_paths(
        mock_codex,
        HeadlessPermissions::ReadOnly,
        state_dir.clone(),
        Some(codex_home.clone()),
    );

    let attached = host
        .attach_agent("parent-codex-ro", &scope)
        .unwrap()
        .unwrap();
    host.send_message(&attached.id, "perm-check").unwrap();
    wait_for_codex_state(&host, &attached.id, &AgentState::Idle);
    host.detach_agent(&attached.id);

    let log_text = std::fs::read_to_string(codex_home.join("codex-log.jsonl")).unwrap();
    assert!(log_text.contains("\"sandbox\": \"read-only\""));
    assert!(log_text.contains("\"approvalPolicy\": \"on-request\""));
    assert!(!log_text.contains("sandbox_workspace_write.writable_roots"));

    let perm_line = log_text
        .lines()
        .find(|line| line.contains("\"perm_results\""))
        .expect("perm_results logged");
    let perms = &serde_json::from_str::<Value>(perm_line).unwrap()["perm_results"];
    assert_eq!(perms["cmd_ok"]["result"]["decision"], "accept");
    assert_eq!(perms["cmd_shell_ok"]["result"]["decision"], "accept");
    assert_eq!(perms["cmd_bad"]["result"]["decision"], "decline");
    assert_eq!(
        perms["cmd_shell_inner_bad"]["result"]["decision"],
        "decline"
    );
    assert_eq!(
        perms["cmd_shell_outer_bad"]["result"]["decision"],
        "decline"
    );
    assert_eq!(
        perms["cmd_shell_nested_bad"]["result"]["decision"],
        "decline"
    );
    assert_eq!(perms["cmd_shell_rel_bad"]["result"]["decision"], "decline");
    assert_eq!(perms["v1_ok"]["result"]["decision"], "approved");
    assert_eq!(perms["v1_shell_ok"]["result"]["decision"], "approved");
    assert_eq!(perms["v1_bad"]["result"]["decision"], "denied");
    assert_eq!(perms["v1_shell_bad"]["result"]["decision"], "denied");
    assert_eq!(perms["v1_shell_tmp_bad"]["result"]["decision"], "denied");
    assert_eq!(perms["file"]["result"]["decision"], "decline");
    assert_eq!(perms["patch"]["result"]["decision"], "denied");
    assert_eq!(
        perms["perm"]["result"]["permissions"],
        serde_json::json!({})
    );
    assert_eq!(perms["input"]["result"]["answers"], serde_json::json!({}));
    assert_eq!(perms["elicit"]["result"]["action"], "decline");
    assert_eq!(perms["unknown"]["error"]["code"], -32601);

    // Immediate startup crash before initialize surfaces stderr tail deterministically.
    let crash_bin = tmp.path().join("crash-codex");
    std::fs::write(
        &crash_bin,
        "#!/bin/sh\necho 'codex login required' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        &crash_bin,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let crash_host = codex_app_server::CodexAppServerHost::with_test_paths(
        crash_bin,
        HeadlessPermissions::Auto,
        state_dir,
        Some(codex_home),
    );
    let err = crash_host.attach_agent("new", &scope).unwrap_err();
    assert!(err.contains("codex login required"));
}

#[cfg(unix)]
fn ws_write_server_frame(
    stream: &mut std::os::unix::net::UnixStream,
    fin: bool,
    opcode: u8,
    data: &[u8],
) {
    use std::io::Write;
    let b0 = if fin { 0x80 | opcode } else { opcode };
    let mut hdr = vec![b0];
    if data.len() < 126 {
        hdr.push(u8::try_from(data.len()).unwrap());
    } else {
        hdr.push(126);
        hdr.extend_from_slice(&u16::try_from(data.len()).unwrap().to_be_bytes());
    }
    stream.write_all(&hdr).unwrap();
    stream.write_all(data).unwrap();
    stream.flush().unwrap();
}

#[cfg(unix)]
fn ws_read_client_frame(
    reader: &mut std::io::BufReader<std::os::unix::net::UnixStream>,
) -> Option<(u8, Vec<u8>)> {
    use std::io::Read;
    let mut h = [0u8; 2];
    if reader.read_exact(&mut h).is_err() {
        return None;
    }
    let opcode = h[0] & 0x0F;
    let masked = (h[1] & 0x80) != 0;
    let len_code = h[1] & 0x7F;
    let len: usize = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext).ok()?;
            usize::from(u16::from_be_bytes(ext))
        }
        _ => {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext).ok()?;
            usize::try_from(u64::from_be_bytes(ext)).ok()?
        }
    };
    let mask = if masked {
        let mut m = [0u8; 4];
        reader.read_exact(&mut m).ok()?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).ok()?;
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Some((opcode, payload))
}

#[cfg(unix)]
struct MockWsDaemon {
    recorded: Arc<Mutex<Vec<Value>>>,
    got_pong: Arc<Mutex<bool>>,
    complete_tui_tx: Sender<()>,
    handle: thread::JoinHandle<()>,
}

#[cfg(unix)]
fn handle_mock_ws_message(
    msg: &Value,
    writer: &mut std::os::unix::net::UnixStream,
    complete_tui_rx: &mut Option<Receiver<()>>,
) {
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id").cloned();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    match method {
        Some("initialize") => {
            ws_write_server_frame(writer, true, 0x9, b"ping-1");
            let resp =
                serde_json::json!({"id": id, "result": {"userAgent": "mock-daemon"}}).to_string();
            let split = resp.len() / 2;
            ws_write_server_frame(writer, false, 0x1, &resp.as_bytes()[..split]);
            ws_write_server_frame(writer, true, 0x0, &resp.as_bytes()[split..]);
        }
        Some("thread/resume") => {
            let tid = params["threadId"].as_str().unwrap().to_string();
            let resp = serde_json::json!({
                "id": id,
                "result": {
                    "thread": {"id": tid, "cwd": "/repo", "status": {"type": "active"}},
                    "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": true, "excludeSlashTmp": false, "excludeTmpdirEnvVar": false},
                    "approvalPolicy": "on-request",
                }
            })
            .to_string();
            ws_write_server_frame(writer, true, 0x1, resp.as_bytes());
            for notif in [
                serde_json::json!({
                    "method": "turn/started",
                    "params": {"threadId": "unrelated-thread", "turn": {"id": "other-t1", "status": "inProgress"}}
                }),
                serde_json::json!({
                    "id": 9001,
                    "method": "item/commandExecution/requestApproval",
                    "params": {"threadId": tid, "turnId": "tui-turn-1", "itemId": "i1", "startedAtMs": 1, "command": "echo hi"}
                }),
                serde_json::json!({
                    "id": 9003,
                    "method": "execCommandApproval",
                    "params": {"conversationId": tid, "callId": "c1", "cwd": "/repo", "parsedCmd": [], "command": ["echo", "tui"]}
                }),
            ] {
                ws_write_server_frame(writer, true, 0x1, notif.to_string().as_bytes());
            }
            if let Some(rx) = complete_tui_rx.take() {
                let mut w2 = writer.try_clone().unwrap();
                thread::spawn(move || {
                    if rx.recv_timeout(Duration::from_secs(3)).is_ok() {
                        let done = serde_json::json!({
                            "method": "turn/completed",
                            "params": {"threadId": tid, "turn": {"id": "tui-turn-1", "status": "completed"}}
                        })
                        .to_string();
                        ws_write_server_frame(&mut w2, true, 0x1, done.as_bytes());
                    }
                });
            }
        }
        Some("turn/start") => {
            let tid = params["threadId"].as_str().unwrap();
            for frame in [
                serde_json::json!({"id": id, "result": {"turn": {"id": "lumiere-turn-1", "status": "inProgress"}}}),
                serde_json::json!({
                    "id": 9002,
                    "method": "item/commandExecution/requestApproval",
                    "params": {"threadId": tid, "turnId": "lumiere-turn-1", "itemId": "i2", "startedAtMs": 2, "command": "lumiere thread reply t1 --body ok"}
                }),
                serde_json::json!({
                    "method": "turn/completed",
                    "params": {"threadId": tid, "turn": {"id": "lumiere-turn-1", "status": "completed"}}
                }),
            ] {
                ws_write_server_frame(writer, true, 0x1, frame.to_string().as_bytes());
            }
        }
        Some("thread/unsubscribe") => {
            let resp =
                serde_json::json!({"id": id, "result": {"status": "unsubscribed"}}).to_string();
            ws_write_server_frame(writer, true, 0x1, resp.as_bytes());
        }
        _ => {}
    }
}

#[cfg(unix)]
fn spawn_mock_codex_ws_daemon(sock_path: &Path) -> MockWsDaemon {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(sock_path).unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let got_pong = Arc::new(Mutex::new(false));
    let (complete_tui_tx, complete_tui_rx) = mpsc::channel();
    let rec_bg = Arc::clone(&recorded);
    let pong_bg = Arc::clone(&got_pong);

    let handle = thread::spawn(move || {
        let Ok((mut writer, _)) = listener.accept() else {
            return;
        };
        let mut reader = BufReader::new(writer.try_clone().unwrap());
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
        }
        writer
            .write_all(
                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            )
            .unwrap();
        writer.flush().unwrap();

        let mut complete_tui_rx = Some(complete_tui_rx);
        while let Some((opcode, payload)) = ws_read_client_frame(&mut reader) {
            if opcode == 0x8 {
                break;
            }
            if opcode == 0xA {
                *pong_bg.lock().unwrap() = payload == b"ping-1";
                continue;
            }
            if opcode != 0x1 {
                continue;
            }
            let msg: Value = serde_json::from_slice(&payload).unwrap();
            rec_bg.lock().unwrap().push(msg.clone());
            handle_mock_ws_message(&msg, &mut writer, &mut complete_tui_rx);
        }
    });
    MockWsDaemon {
        recorded,
        got_pong,
        complete_tui_tx,
        handle,
    }
}

#[cfg(unix)]
#[test]
fn test_codex_shared_daemon_direct_resume_multiclient_isolation_and_unsubscribe() {
    let tmp = tempfile::Builder::new()
        .prefix("lcx-")
        .tempdir_in("/tmp")
        .or_else(|_| tempfile::tempdir())
        .unwrap();
    let repo = tmp.path().join("repo");
    let codex_home = tmp.path().join("c");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo).unwrap();
    write_codex_rollout(
        &codex_home.join("sessions"),
        "2026/12/17",
        "parent-shared-1",
        &repo,
        "\"cli\"",
        &["{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Shared thread\"}}"],
    );

    let sock_path = codex_home
        .join("app-server-control")
        .join("app-server-control.sock");
    let daemon = spawn_mock_codex_ws_daemon(&sock_path);

    let scope = ReviewScope::direct(vec![repo]);
    let host = codex_app_server::CodexAppServerHost::with_test_paths(
        PathBuf::from("/nonexistent/codex"),
        HeadlessPermissions::Auto,
        state_dir.clone(),
        Some(codex_home),
    );

    // 1. Auto mode connects directly to shared daemon and resumes main thread with no fork.
    let attached = host
        .attach_agent("parent-shared-1", &scope)
        .unwrap()
        .unwrap();
    assert_eq!(attached.id, "parent-shared-1");
    assert_eq!(attached.session_info().unwrap().parent_id, None);
    assert_eq!(
        attached.session_info().unwrap().fork_status,
        ForkStatus::None
    );
    assert!(!state_dir.join("headless-forks.json").exists());

    // 2. External TUI turn puts Lumiere into Working; sending a comment queues until TUI turn ends,
    //    then dispatches turn/start with merged writableRoots preserving networkAccess=true.
    wait_for_codex_state(&host, "parent-shared-1", &AgentState::Working);
    host.send_message("parent-shared-1", "review comment")
        .unwrap();
    daemon.complete_tui_tx.send(()).unwrap();
    wait_for_codex_state(&host, "parent-shared-1", &AgentState::Idle);

    // 3. Detach sends thread/unsubscribe (and never turn/interrupt for TUI turns).
    host.detach_agent("parent-shared-1");
    daemon.handle.join().unwrap();

    assert!(
        *daemon.got_pong.lock().unwrap(),
        "expected WebSocket Pong reply"
    );
    let msgs = daemon.recorded.lock().unwrap();
    assert!(msgs.iter().any(|m| {
        m["method"] == "thread/resume"
            && m["params"].get("sandbox").is_none()
            && m["params"].get("approvalPolicy").is_none()
    }));
    assert!(!msgs.iter().any(|m| m["method"] == "thread/fork"));
    assert!(msgs.iter().any(|m| m["method"] == "model/list"));
    assert!(msgs.iter().any(|m| m["method"] == "thread/unsubscribe"));
    assert!(!msgs.iter().any(|m| m["method"] == "turn/interrupt"));
    // Never hijack approval requests 9001 or 9003 (TUI's turn, with or without turnId),
    // but DO approve 9002 (Lumiere's own turn).
    assert!(!msgs.iter().any(|m| m["id"] == 9001));
    assert!(!msgs.iter().any(|m| m["id"] == 9003));
    assert!(msgs
        .iter()
        .any(|m| m["id"] == 9002 && m["result"]["decision"] == "accept"));

    let turn_start = msgs
        .iter()
        .find(|m| m["method"] == "turn/start")
        .expect("turn/start recorded");
    assert_eq!(turn_start["params"]["sandboxPolicy"]["networkAccess"], true);
    let roots = turn_start["params"]["sandboxPolicy"]["writableRoots"]
        .as_array()
        .unwrap();
    let canonical_state = state_dir
        .canonicalize()
        .unwrap_or(state_dir)
        .display()
        .to_string();
    assert!(roots
        .iter()
        .any(|r| r.as_str() == Some(canonical_state.as_str())));
    assert!(turn_start["params"].get("approvalPolicy").is_none());
}

fn write_claude_session(
    projects_root: &Path,
    cwd: &Path,
    id: &str,
    extra_lines: &[&str],
) -> PathBuf {
    let encoded = claude_stream::encode_claude_cwd(cwd);
    let dir = projects_root.join(encoded);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{id}.jsonl"));
    let mut body = String::new();
    for line in extra_lines {
        body.push_str(line);
        body.push('\n');
    }
    std::fs::write(&path, body).unwrap();
    path
}

fn claude_user_line(cwd: &Path, content: &Value, is_sidechain: bool) -> String {
    serde_json::json!({
        "type": "user",
        "isSidechain": is_sidechain,
        "cwd": cwd.display().to_string(),
        "message": { "role": "user", "content": content },
    })
    .to_string()
}

fn seed_claude_discovery_fixture(tmp: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let ws = tmp.join("workspace");
    let repo = ws.join("my_repo.v2");
    let sub = repo.join("crates/app");
    let other = ws.join("other");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&other).unwrap();

    let claude_cfg = tmp.join("claude-cfg");
    let projects = claude_cfg.join("projects");

    let parent_lines = [
        claude_user_line(
            &repo,
            &Value::String("<local-command-caveat>ignored</local-command-caveat>".into()),
            false,
        ),
        claude_user_line(
            &repo,
            &serde_json::json!([{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]),
            false,
        ),
        claude_user_line(
            &repo,
            &Value::String("Refactor  Claude\nstreaming".into()),
            false,
        ),
    ];
    let parent_refs: Vec<&str> = parent_lines.iter().map(String::as_str).collect();
    let parent_path = write_claude_session(
        &projects,
        &repo,
        "11111111-1111-4111-8111-111111111111",
        &parent_refs,
    );
    let fork_line = claude_user_line(&repo, &Value::String("Forked review".into()), false);
    let fork_path = write_claude_session(
        &projects,
        &repo,
        "22222222-2222-4222-8222-222222222222",
        &[&fork_line],
    );
    let subagent_line = claude_user_line(&repo, &Value::String("Subagent prompt".into()), false);
    write_claude_session(&projects, &repo, "agent-subagent-1", &[&subagent_line]);
    let sidechain_line = claude_user_line(&repo, &Value::String("Sidechain only".into()), true);
    write_claude_session(
        &projects,
        &repo,
        "33333333-3333-4333-8333-333333333333",
        &[&sidechain_line],
    );
    let sub_line = claude_user_line(&sub, &Value::String("Initial prompt".into()), false);
    write_claude_session(
        &projects,
        &sub,
        "44444444-4444-4444-8444-444444444444",
        &[
            &sub_line,
            r#"{"type":"custom-title","customTitle":"Custom  tail\ntitle","sessionId":"44444444-4444-4444-8444-444444444444"}"#,
        ],
    );
    let ws_line = claude_user_line(&ws, &Value::String("Workspace question".into()), false);
    write_claude_session(
        &projects,
        &ws,
        "55555555-5555-4555-8555-555555555555",
        &[&ws_line],
    );
    let other_line = claude_user_line(&other, &Value::String("Other repo".into()), false);
    write_claude_session(
        &projects,
        &other,
        "66666666-6666-4666-8666-666666666666",
        &[&other_line],
    );
    let idx_sc_line = claude_user_line(&sub, &Value::String("Indexed sidechain".into()), false);
    write_claude_session(
        &projects,
        &sub,
        "77777777-7777-4777-8777-777777777777",
        &[&idx_sc_line],
    );
    write_claude_sub_index(&projects, &sub);

    let state_dir = tmp.join("state");
    fork_ledger::ForkLedger::in_state_dir(state_dir.clone())
        .upsert_record(fork_ledger::ForkRecord {
            harness: "claude".to_string(),
            parent_id: Some("11111111-1111-4111-8111-111111111111".to_string()),
            parent_snapshot: fork_ledger::SessionSnapshot::from_path(&parent_path),
            fork_id: "22222222-2222-4222-8222-222222222222".to_string(),
            fork_path: Some(fork_path.clone()),
            fork_snapshot: fork_ledger::SessionSnapshot::from_path(&fork_path),
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();

    (repo, claude_cfg, state_dir, fork_path)
}

fn write_claude_sub_index(projects_root: &Path, sub: &Path) {
    let sub_index = projects_root
        .join(claude_stream::encode_claude_cwd(sub))
        .join("sessions-index.json");
    std::fs::write(
        &sub_index,
        serde_json::json!({
            "version": 1,
            "entries": [
                {
                    "sessionId": "44444444-4444-4444-8444-444444444444",
                    "customTitle": "Stale index title",
                    "projectPath": sub.display().to_string(),
                    "isSidechain": false
                },
                {
                    "sessionId": "77777777-7777-4777-8777-777777777777",
                    "summary": "Hidden",
                    "projectPath": sub.display().to_string(),
                    "isSidechain": true
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn test_claude_session_discovery_index_titles_sidechain_filter_and_folding() {
    assert_eq!(
        claude_stream::encode_claude_cwd(Path::new("/tmp/my_proj.v2 with space")),
        "-tmp-my-proj-v2-with-space"
    );

    let tmp = tempfile::tempdir().unwrap();
    let (repo, claude_cfg, state_dir, fork_path) = seed_claude_discovery_fixture(tmp.path());

    let host = claude_stream::ClaudeStreamHost::with_test_paths(
        PathBuf::from("/nonexistent/claude"),
        HeadlessPermissions::Auto,
        state_dir,
        Some(claude_cfg),
    );
    let scope = ReviewScope::for_single_repo(repo.clone(), None, None);
    let listed = host.list_agents(&scope);
    let ids: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();

    assert_eq!(ids[0], "new");
    assert!(listed[0].session_info().unwrap().is_new);
    assert!(!ids.contains(&"22222222-2222-4222-8222-222222222222"));
    assert!(!ids.contains(&"agent-subagent-1"));
    assert!(!ids.contains(&"33333333-3333-4333-8333-333333333333"));
    assert!(!ids.contains(&"66666666-6666-4666-8666-666666666666"));
    assert!(!ids.contains(&"77777777-7777-4777-8777-777777777777"));
    assert_eq!(ids.len(), 4);
    assert_eq!(*ids.last().unwrap(), "55555555-5555-4555-8555-555555555555");

    let parent_info = listed
        .iter()
        .find(|t| t.id == "11111111-1111-4111-8111-111111111111")
        .unwrap()
        .session_info()
        .unwrap();
    assert_eq!(parent_info.summary, "Refactor Claude streaming");
    assert_eq!(parent_info.fork_status, ForkStatus::ResumableFork);

    let titled_info = listed
        .iter()
        .find(|t| t.id == "44444444-4444-4444-8444-444444444444")
        .unwrap()
        .session_info()
        .unwrap();
    assert_eq!(titled_info.summary, "Custom tail title");

    assert_eq!(
        host.find_agent("44444444").map(|t| t.id),
        Some("44444444-4444-4444-8444-444444444444".to_string())
    );
    assert_eq!(
        host.find_agent("new").map(|t| t.id),
        Some("new".to_string())
    );

    // External modification to the fork file un-folds it and clears ResumableFork on parent.
    let edited_line = claude_user_line(&repo, &Value::String("Edited externally".into()), false);
    std::fs::write(&fork_path, format!("{edited_line}\n")).unwrap();
    let after_edit = host.list_agents(&scope);
    assert!(after_edit
        .iter()
        .any(|t| t.id == "22222222-2222-4222-8222-222222222222"));
    assert_eq!(
        after_edit
            .iter()
            .find(|t| t.id == "11111111-1111-4111-8111-111111111111")
            .unwrap()
            .session_info()
            .unwrap()
            .fork_status,
        ForkStatus::None
    );
}

#[cfg(unix)]
const MOCK_CLAUDE_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, threading

cfg = os.environ["CLAUDE_CONFIG_DIR"]
log_file = os.path.join(cfg, "claude-log.jsonl")
cwd = os.getcwd()
encoded = "".join(c if c.isalnum() else "-" for c in cwd)
proj_dir = os.path.join(cfg, "projects", encoded)

args = sys.argv[1:]
session_id = None
resume_id = None
fork_session = "--fork-session" in args
for i, arg in enumerate(args):
    if arg == "--session-id" and i + 1 < len(args):
        session_id = args[i + 1]
    elif arg == "--resume" and i + 1 < len(args):
        resume_id = args[i + 1]

active_sid = session_id or resume_id or "00000000-0000-4000-8000-000000000001"

def log_event(obj):
    os.makedirs(cfg, exist_ok=True)
    with open(log_file, "a") as f:
        f.write(json.dumps(obj) + "\n")

log_event({
    "args": args,
    "lumiere_bin": os.environ.get("LUMIERE_BIN"),
    "disable_nonessential": os.environ.get("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"),
    "cwd": cwd,
})

out_lock = threading.Lock()
def emit(obj):
    with out_lock:
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

pending_ctrl = {}
ctrl_seq = [100]
active_hold = [None]
sent_init = [False]

def send_ctrl_req(req):
    ctrl_seq[0] += 1
    rid = f"srv-{ctrl_seq[0]}"
    ev = threading.Event()
    holder = {}
    pending_ctrl[rid] = (ev, holder)
    emit({"type": "control_request", "request_id": rid, "request": req})
    ev.wait(timeout=5)
    return holder.get("response")

def persist_turn(text):
    os.makedirs(proj_dir, exist_ok=True)
    fpath = os.path.join(proj_dir, f"{active_sid}.jsonl")
    with open(fpath, "a") as f:
        f.write(json.dumps({
            "type": "user",
            "isSidechain": False,
            "cwd": cwd,
            "sessionId": active_sid,
            "message": {"role": "user", "content": text},
        }) + "\n")

def run_turn(text):
    log_event({"turn": {"session_id": active_sid, "text": text}})
    if not sent_init[0]:
        sent_init[0] = True
        emit({"type": "system", "subtype": "init", "session_id": active_sid, "cwd": cwd})
    emit({"type": "assistant", "session_id": active_sid, "message": {"role": "assistant", "content": []}})
    if "crash-now" in text:
        sys.stderr.write("claude api disconnected\n")
        sys.stderr.flush()
        os._exit(1)
    if "fail-turn" in text:
        threading.Event().wait(timeout=0.15)
        persist_turn(text)
        emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "session_id": active_sid, "errors": ["rate limit hit"]})
        return
    if "perm-check" in text:
        results = {
            "read": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Read", "input": {"file_path": "/repo/src/lib.rs"}}),
            "grep": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Grep", "input": {"pattern": "foo"}}),
            "glob": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Glob", "input": {"pattern": "**/*.rs"}}),
            "bash_reply": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "lumiere thread reply t1 --repo '/repo' --author claude --body 'ok'"}}),
            "bash_show": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "lumiere thread show t1 --repo '/repo'"}}),
            "bash_semi": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "lumiere thread reply t1 --body 'ok'; rm -rf /"}}),
            "bash_and": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "lumiere thread reply t1 --body 'ok' && id"}}),
            "bash_git": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "git status"}}),
            "edit": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Edit", "input": {"file_path": "/repo/a.rs"}}),
            "ask_user": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": []}}),
            "unknown_ctrl": send_ctrl_req({"subtype": "future_callback"}),
        }
        log_event({"perm_results": results})
    if "auto-perm-check" in text:
        results = {
            "lumiere_reply": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "lumiere thread reply t1 --repo '/repo' --author claude --body 'ok'"}}),
            "escalated_bash": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "rm -rf /tmp/unrelated"}}),
            "escalated_edit": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "Edit", "input": {"file_path": "/etc/hosts"}}),
            "ask_user": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": []}}),
            "exit_plan": send_ctrl_req({"subtype": "can_use_tool", "tool_name": "ExitPlanMode", "input": {}}),
        }
        log_event({"auto_perm_results": results})
    if "wait-interrupt" in text:
        ev = threading.Event()
        active_hold[0] = ev
        interrupted = ev.wait(timeout=5)
        persist_turn(text)
        emit({"type": "result", "subtype": "error_during_execution" if interrupted else "success", "is_error": interrupted, "session_id": active_sid})
        return
    if "hold-release" in text:
        threading.Event().wait(timeout=0.15)
    persist_turn(text)
    emit({"type": "result", "subtype": "success", "is_error": False, "session_id": active_sid})

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    mtype = msg.get("type")
    if mtype == "control_response":
        resp = msg.get("response") or {}
        rid = resp.get("request_id")
        entry = pending_ctrl.pop(rid, None)
        if entry:
            ev, holder = entry
            holder["response"] = resp
            ev.set()
    elif mtype == "control_request":
        rid = msg.get("request_id")
        sub = (msg.get("request") or {}).get("subtype")
        if sub == "initialize":
            emit({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"pid": os.getpid()}}})
        elif sub == "interrupt":
            log_event({"control": "interrupt"})
            ev = active_hold[0]
            if ev is not None:
                ev.set()
            emit({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {}}})
    elif mtype == "user":
        content = (msg.get("message") or {}).get("content", "")
        threading.Thread(target=run_turn, args=(content,), daemon=True).start()
"#;

#[cfg(unix)]
fn write_mock_claude_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("mock-claude");
    std::fs::write(&script, MOCK_CLAUDE_SCRIPT).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[cfg(unix)]
fn wait_for_claude_state(
    host: &claude_stream::ClaudeStreamHost,
    id: &str,
    expected: &AgentState,
) -> AgentStatus {
    wait_for_host_state(host, id, expected)
}

#[cfg(unix)]
#[test]
fn test_claude_stream_fork_reuse_followup_and_interrupt_on_detach() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let extra_repo = tmp.path().join("extra-repo");
    let claude_cfg = tmp.path().join("claude-cfg");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&extra_repo).unwrap();
    let parent_id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    write_claude_session(
        &claude_cfg.join("projects"),
        &repo,
        parent_id,
        &[&format!(
            "{{\"type\":\"user\",\"isSidechain\":false,\"cwd\":\"{}\",\"message\":{{\"role\":\"user\",\"content\":\"Audit auth\"}}}}",
            repo.display()
        )],
    );

    let mock_claude = write_mock_claude_script(tmp.path());
    let scope = ReviewScope::for_workspace(vec![repo.clone(), extra_repo.clone()], None);
    let host = claude_stream::ClaudeStreamHost::with_test_paths(
        mock_claude,
        HeadlessPermissions::Auto,
        state_dir.clone(),
        Some(claude_cfg.clone()),
    );

    // 1. First attach forks parent into a new UUID and passes Auto + --add-dir flags.
    let first = host.attach_agent(parent_id, &scope).unwrap().unwrap();
    assert_ne!(first.id, parent_id);
    assert_eq!(
        first.session_info().unwrap().parent_id.as_deref(),
        Some(parent_id)
    );
    let fork_id = first.id.clone();

    // 2. Prompt 1 holds briefly; prompt 2 queues FIFO and runs after turn 1 finishes.
    host.send_message(&fork_id, "hold-release first").unwrap();
    host.send_message(&fork_id, "queued second").unwrap();
    wait_for_claude_state(&host, &fork_id, &AgentState::Idle);

    // 3. Auto mode allows lumiere thread replies if escalated, but denies classifier-escalated actions and interactive prompts.
    host.send_message(&fork_id, "auto-perm-check").unwrap();
    wait_for_claude_state(&host, &fork_id, &AgentState::Idle);

    // 4. Active turn interrupts cleanly on detach; re-attaching parent resumes the same fork.
    host.send_message(&fork_id, "wait-interrupt").unwrap();
    wait_for_claude_state(&host, &fork_id, &AgentState::Working);
    host.detach_agent(&fork_id);
    assert_eq!(host.inspect_agent(&fork_id), None);

    let resumed = host.attach_agent(parent_id, &scope).unwrap().unwrap();
    assert_eq!(resumed.id, fork_id);

    // 5. Failed turn clears queued follow-ups and surfaces recoverable error detail; retry
    // succeeds without re-attaching; unexpected exit is fatal with stderr tail.
    host.send_message(&fork_id, "fail-turn").unwrap();
    host.send_message(&fork_id, "dropped-after-fail").unwrap();
    assert_recoverable_error_and_retry(&host, &fork_id, "rate limit hit");

    host.send_message(&fork_id, "crash-now").unwrap();
    let crash_status = wait_for_claude_state(&host, &fork_id, &AgentState::Error);
    assert!(crash_status.is_fatal_error());
    assert!(crash_status
        .error_detail()
        .is_some_and(|detail| detail.contains("claude api disconnected")));
    let err = host.send_message(&fork_id, "after-crash").unwrap_err();
    assert!(err.contains("claude api disconnected"));

    // 6. "+ New claude session" detached without messages drops its unused ledger entry.
    let created = host.attach_agent("new", &scope).unwrap().unwrap();
    let created_id = created.id.clone();
    host.detach_agent(&created_id);
    let ledger_text = std::fs::read_to_string(state_dir.join("headless-forks.json")).unwrap();
    assert!(!ledger_text.contains(&created_id));

    assert_claude_auto_log(&claude_cfg.join("claude-log.jsonl"), &extra_repo);
}

#[cfg(unix)]
fn assert_claude_auto_log(log_file: &Path, extra_repo: &Path) {
    let log_text = std::fs::read_to_string(log_file).unwrap();
    for needle in [
        "\"--fork-session\"",
        "\"--permission-mode\", \"auto\"",
        "\"--permission-prompt-tool\", \"stdio\"",
        "\"--add-dir\"",
        "\"control\": \"interrupt\"",
        "queued second",
        "\"lumiere_bin\": \"",
    ] {
        assert!(log_text.contains(needle), "missing {needle}:\n{log_text}");
    }
    let spawn_records: Vec<Value> = log_text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry.get("args").is_some())
        .collect();
    let expected_fork_env = std::env::var("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
        .ok()
        .map_or(Value::Null, Value::String);
    let fork_spawns: Vec<&Value> = spawn_records
        .iter()
        .filter(|entry| {
            entry["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|arg| arg == "--resume"))
        })
        .collect();
    assert!(
        fork_spawns.len() >= 2,
        "expected both initial fork and fork-resume spawns"
    );
    for entry in fork_spawns {
        assert_eq!(
            entry["disable_nonessential"], expected_fork_env,
            "forked and resumed-fork Claude sessions must keep parent prompt-cache parity"
        );
    }
    let new_spawn = spawn_records
        .iter()
        .find(|entry| {
            entry["args"].as_array().is_some_and(|args| {
                !args
                    .iter()
                    .any(|arg| arg == "--resume" || arg == "--fork-session")
            })
        })
        .expect("new session spawn logged");
    let expected_new_env = std::env::var("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
        .unwrap_or_else(|_| "1".to_string());
    assert_eq!(new_spawn["disable_nonessential"], expected_new_env);
    assert!(!log_text.contains("bypassPermissions"));
    assert!(log_text.contains(&extra_repo.display().to_string()));
    assert!(!log_text.contains("dropped-after-fail"));

    let auto_perm_line = log_text
        .lines()
        .find(|line| line.contains("\"auto_perm_results\""))
        .expect("auto_perm_results logged");
    let auto_perms = &serde_json::from_str::<Value>(auto_perm_line).unwrap()["auto_perm_results"];
    assert_eq!(auto_perms["lumiere_reply"]["response"]["behavior"], "allow");
    assert_eq!(auto_perms["escalated_bash"]["response"]["behavior"], "deny");
    assert_eq!(auto_perms["escalated_edit"]["response"]["behavior"], "deny");
    assert_eq!(auto_perms["ask_user"]["response"]["behavior"], "deny");
    assert_eq!(auto_perms["exit_plan"]["response"]["behavior"], "deny");
}

#[cfg(unix)]
#[test]
fn test_claude_stream_readonly_permissions_and_startup_crash() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let claude_cfg = tmp.path().join("claude-cfg");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo).unwrap();
    let parent_id = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    write_claude_session(
        &claude_cfg.join("projects"),
        &repo,
        parent_id,
        &[&format!(
            "{{\"type\":\"user\",\"isSidechain\":false,\"cwd\":\"{}\",\"message\":{{\"role\":\"user\",\"content\":\"RO check\"}}}}",
            repo.display()
        )],
    );

    let mock_claude = write_mock_claude_script(tmp.path());
    let scope = ReviewScope::direct(vec![repo]);
    let host = claude_stream::ClaudeStreamHost::with_test_paths(
        mock_claude,
        HeadlessPermissions::ReadOnly,
        state_dir.clone(),
        Some(claude_cfg.clone()),
    );

    let attached = host.attach_agent(parent_id, &scope).unwrap().unwrap();
    host.send_message(&attached.id, "perm-check").unwrap();
    wait_for_claude_state(&host, &attached.id, &AgentState::Idle);
    host.detach_agent(&attached.id);

    let log_text = std::fs::read_to_string(claude_cfg.join("claude-log.jsonl")).unwrap();
    assert!(log_text.contains("\"--permission-mode\", \"default\""));
    assert!(log_text.contains("\"--permission-prompt-tool\", \"stdio\""));
    assert!(log_text.contains("\"--tools\", \"Read,Grep,Glob,Bash\""));
    assert!(log_text.contains("\"--strict-mcp-config\""));
    assert!(log_text.contains("\"--allowedTools\", \"Read,Grep,Glob\""));
    assert!(log_text.contains("{\\\"permissions\\\":{\\\"ask\\\":[\\\"Bash\\\"]}}"));
    assert!(!log_text.contains("\"--permission-mode\", \"auto\""));
    assert!(!log_text.contains("bypassPermissions"));

    let perm_line = log_text
        .lines()
        .find(|line| line.contains("\"perm_results\""))
        .expect("perm_results logged");
    let perms = &serde_json::from_str::<Value>(perm_line).unwrap()["perm_results"];
    assert_eq!(perms["read"]["response"]["behavior"], "allow");
    assert_eq!(
        perms["read"]["response"]["updatedInput"]["file_path"],
        "/repo/src/lib.rs"
    );
    assert_eq!(perms["grep"]["response"]["behavior"], "allow");
    assert_eq!(perms["glob"]["response"]["behavior"], "allow");
    assert_eq!(perms["bash_reply"]["response"]["behavior"], "allow");
    assert_eq!(perms["bash_show"]["response"]["behavior"], "allow");
    assert_eq!(perms["bash_semi"]["response"]["behavior"], "deny");
    assert_eq!(perms["bash_and"]["response"]["behavior"], "deny");
    assert_eq!(perms["bash_git"]["response"]["behavior"], "deny");
    assert_eq!(perms["edit"]["response"]["behavior"], "deny");
    assert_eq!(perms["ask_user"]["response"]["behavior"], "deny");
    assert_eq!(perms["unknown_ctrl"]["subtype"], "error");

    // Startup crash with stderr surfaces stderr diagnostic; result-only exit surfaces result error.
    let crash_bin = tmp.path().join("crash-claude");
    std::fs::write(
        &crash_bin,
        "#!/bin/sh\necho 'claude login required' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        &crash_bin,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let crash_host = claude_stream::ClaudeStreamHost::with_test_paths(
        crash_bin,
        HeadlessPermissions::Auto,
        state_dir.clone(),
        Some(claude_cfg.clone()),
    );
    let err = crash_host.attach_agent("new", &scope).unwrap_err();
    assert!(err.contains("claude login required"));

    let result_err_bin = tmp.path().join("result-err-claude");
    std::fs::write(
        &result_err_bin,
        "#!/bin/sh\necho '{\"type\":\"result\",\"subtype\":\"error_during_execution\",\"is_error\":true,\"errors\":[\"session missing\"]}'\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        &result_err_bin,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let result_err_host = claude_stream::ClaudeStreamHost::with_test_paths(
        result_err_bin,
        HeadlessPermissions::Auto,
        state_dir,
        Some(claude_cfg),
    );
    let err = result_err_host.attach_agent("new", &scope).unwrap_err();
    assert!(err.contains("session missing"));
}

#[cfg(unix)]
#[test]
fn test_agy_auto_mode_passes_extra_workspace_roots_to_sandbox() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();

    let state_file = tmp.path().join("agy-multi-state.json");
    let log_file = tmp.path().join("agy-multi-log.jsonl");
    let state = serde_json::json!({
        "sessions": [
            {"sessionId": "multi-1", "cwd": repo_a.display().to_string(), "title": "Multi", "updatedAt": "2026-12-13T11:00:00Z"}
        ]
    });
    std::fs::write(&state_file, state.to_string()).unwrap();

    let mock_agy = write_mock_agy_wrapper(tmp.path(), &state_file, &log_file);
    let host = acp::AcpHost::with_test_paths(
        acp::AcpBackend::Agy,
        mock_agy,
        HeadlessPermissions::Auto,
        state_dir,
    );

    // Resolving a session via `find_agent` spawns a warm process outside the reviewed repo;
    // subsequent scoped attach must respawn it so both `repo_a` (`work_dir`) and `repo_b`
    // (`--add-dir`) are covered, and a follow-up `list_agents` with the same scope reuses it.
    assert_eq!(
        host.find_agent("multi-1").map(|t| t.id).as_deref(),
        Some("multi-1")
    );
    let scope = ReviewScope::for_workspace(vec![repo_a.clone(), repo_b.clone()], None);
    let attached = host.attach_agent("multi-1", &scope).unwrap().unwrap();
    host.detach_agent(&attached.id);
    let listed = host.list_agents(&scope);
    assert!(listed.iter().any(|t| t.id == "multi-1"));
    drop(host);

    let log_text = std::fs::read_to_string(&log_file).unwrap();
    let spawn_pids: Vec<u64> = log_text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|entry| {
            entry
                .get("args")
                .and(entry.get("pid"))
                .and_then(Value::as_u64)
        })
        .collect();
    assert_eq!(
        spawn_pids.len(),
        2,
        "expected exactly 1 respawn from unscoped find_agent to scoped attach, then reuse:\n{log_text}"
    );
    assert!(
        log_text.contains(&repo_b.display().to_string()),
        "expected extra workspace root in agy --add-dir args:\n{log_text}"
    );
}

#[test]
fn test_discovered_session_cache_refreshes_stat_and_evicts_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let session_file = tmp.path().join("sess-1.jsonl");
    std::fs::write(&session_file, "v1\n").unwrap();
    let initial_snap = fork_ledger::SessionSnapshot::from_path(&session_file).unwrap();

    let fake = FakeHeadlessHost::new(
        KnownAgent::Claude,
        vec![headless::DiscoveredSession {
            id: "sess-1".to_string(),
            cwd: repo.clone(),
            summary: "Cached summary".to_string(),
            updated_at: Some(initial_snap.updated_at_secs()),
            snapshot: Some(initial_snap),
            path: Some(session_file.clone()),
        }],
    );
    let host =
        composite::CompositeHost::headless_only(vec![Box::new(SharedHost(Arc::clone(&fake)))]);
    let scope = ReviewScope::direct(vec![repo]);

    // Attaching before discovery gets a cache miss.
    host.attach_agent("claude:sess-1", &scope).unwrap();
    assert!(fake
        .attached_cached
        .lock()
        .unwrap()
        .pop()
        .unwrap()
        .is_none());

    // Discovery populates the cache; modifying the file refreshes its snapshot via stat.
    let listed = host.list_agents(&scope);
    assert!(listed.iter().any(|t| t.id == "claude:sess-1"));
    std::fs::write(&session_file, "v2 with more bytes\n").unwrap();
    let updated_snap = fork_ledger::SessionSnapshot::from_path(&session_file).unwrap();
    assert_ne!(initial_snap, updated_snap);

    host.attach_agent("claude:sess-1", &scope).unwrap();
    let cached = fake
        .attached_cached
        .lock()
        .unwrap()
        .pop()
        .unwrap()
        .expect("cached session passed on attach");
    assert_eq!(cached.id, "sess-1");
    assert_eq!(cached.snapshot, Some(updated_snap));

    // Removing the file evicts the stale cache entry so attach falls back cleanly.
    std::fs::remove_file(&session_file).unwrap();
    host.attach_agent("claude:sess-1", &scope).unwrap();
    assert!(fake
        .attached_cached
        .lock()
        .unwrap()
        .pop()
        .unwrap()
        .is_none());

    // Detaching, recreating the file, and discovering via `find_agent` also warms the cache.
    host.detach_active();
    std::fs::write(&session_file, "v3\n").unwrap();
    let recreated_snap = fork_ledger::SessionSnapshot::from_path(&session_file).unwrap();
    assert!(host.find_agent("claude:sess-1").is_some());
    host.attach_agent("claude:sess-1", &scope).unwrap();
    let cached_via_find = fake
        .attached_cached
        .lock()
        .unwrap()
        .pop()
        .unwrap()
        .expect("find_agent should populate attach cache");
    assert_eq!(cached_via_find.snapshot, Some(recreated_snap));
}

#[test]
fn test_find_session_in_jsonl_files_prioritizes_matching_filenames() {
    let dir = PathBuf::from("/sessions");
    let unrelated = dir.join("rollout-2026-other.jsonl");
    let codex_match = dir.join("rollout-2026-abc12345.jsonl");
    let pi_match = dir.join("2026-12-13T10-00-00Z_pi987654.jsonl");
    let custom_name = dir.join("renamed.jsonl");

    // Matching Codex (`-<id>`) and Pi (`_<id>`) filenames short-circuit before scanning other files.
    for (matched_path, id) in [(&codex_match, "abc12345"), (&pi_match, "pi987654")] {
        let mut visited = Vec::new();
        let found = headless::find_session_in_jsonl_files(
            vec![unrelated.clone(), matched_path.clone()],
            id,
            |path| {
                visited.push(path.to_path_buf());
                let session_id = if path == matched_path { id } else { "other" };
                Some(make_discovered_session(session_id, "Match", "/repo", None))
            },
        )
        .expect("matched session by filename");
        assert_eq!(found.id, id);
        assert_eq!(visited, vec![matched_path.clone()]);
    }

    // Non-standard filenames and unique >=6-char prefixes still resolve via fallback scan.
    let fallback = headless::find_session_in_jsonl_files(
        vec![unrelated, custom_name.clone()],
        "custom12",
        |path| {
            let session_id = if path == custom_name {
                "custom123456"
            } else {
                "other123"
            };
            Some(make_discovered_session(session_id, "Custom", "/repo", None))
        },
    )
    .expect("matched fallback prefix");
    assert_eq!(fallback.id, "custom123456");
}
