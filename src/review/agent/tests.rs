use std::sync::Mutex;
use std::time::Duration;

use super::*;

struct FakeHost {
    targets: Mutex<Vec<AgentTarget>>,
    sent: Mutex<Vec<(String, String)>>,
}

impl FakeHost {
    fn with(targets: Vec<AgentTarget>) -> Arc<Self> {
        Arc::new(Self {
            targets: Mutex::new(targets),
            sent: Mutex::new(Vec::new()),
        })
    }
}

impl AgentHost for FakeHost {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn list_agents(&self, review_roots: &[PathBuf]) -> Vec<AgentTarget> {
        self.targets
            .lock()
            .unwrap()
            .iter()
            .filter(|target| review_roots.iter().any(|root| target.cwd.starts_with(root)))
            .cloned()
            .collect()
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

    let target = make_target("t1", "codex", AgentState::Unknown, "/work");
    assert_eq!(target.picker_label(), "codex · work · /work");

    let host = FakeHost::with(vec![target]);
    let mut link = AgentLink::new(host, PathBuf::from("/work"));
    link.attach(None, &[PathBuf::from("/work")]);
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

    link.attach(None, &[PathBuf::from("/work")]);
    assert_eq!(link.label(), "codex idle");

    // Blocked agent refuses send without typing.
    host.targets.lock().unwrap()[0].status.state = AgentState::Blocked;
    assert_eq!(
        link.send_comments("you: why?").unwrap_err(),
        "codex is waiting for you"
    );
    assert!(host.sent.lock().unwrap().is_empty());
    assert_eq!(link.label(), "codex blocked");

    // Unblocked agent receives sanitized message.
    host.targets.lock().unwrap()[0].status.state = AgentState::Idle;
    let comments = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?\x1b[201~";
    assert_eq!(link.send_comments(comments), Ok(()));
    let sent = host.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0]
        .1
        .ends_with("## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?[201~"));
    drop(sent);

    // Exited agent drops link without typing.
    host.targets.lock().unwrap().clear();
    assert_eq!(
        link.send_comments("you: more?").unwrap_err(),
        "the pane no longer runs codex"
    );
    assert!(!link.is_attached());
    assert_eq!(link.label(), "no agent");
}

#[test]
fn test_message_earlier_comments_and_command_resolution() {
    let first = "## Thread 1a2b · a.rs line 2 (RIGHT)\n\nyou: why?";
    let follow_up = "## Thread 1a2b · a.rs line 2 (RIGHT) · earlier comments: 2\n\nyou: ok";
    assert!(!message_for_agent(Path::new("/work"), first).contains("thread show"));
    assert!(message_for_agent(Path::new("/work"), follow_up)
        .contains("thread show <thread-id> --repo '/work'"));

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
}

#[test]
fn test_agent_worker_handles_attach_refresh_and_ignores_stale_target_refresh() {
    let host = FakeHost::with(vec![
        make_target("second", "codex", AgentState::Idle, "/work"),
        make_target("first", "pi", AgentState::Idle, "/work"),
    ]);
    let worker = AgentWorker::spawn(host.clone());
    let mut link = AgentLink::new(host.clone(), PathBuf::from("/work"));

    worker.request(AgentRequest::Attach {
        target: None,
        review_roots: vec![PathBuf::from("/work")],
    });

    let AgentResponse::Attached(candidates) =
        worker.rx.recv_timeout(Duration::from_secs(2)).unwrap()
    else {
        panic!("expected Attached");
    };
    link.apply_attached(candidates);
    assert_eq!(link.attached_id(), Some("second"));

    // Refresh runs asynchronously and detects state transition.
    host.targets.lock().unwrap()[0].status.state = AgentState::Working;
    worker.request(AgentRequest::Refresh {
        id: "second".to_string(),
    });
    let AgentResponse::Refreshed { id, status } =
        worker.rx.recv_timeout(Duration::from_secs(2)).unwrap()
    else {
        panic!("expected Refreshed");
    };
    assert!(link.apply_refresh(&id, status));
    assert_eq!(link.label(), "codex working");

    // A stale refresh for a different target does not overwrite the attached target.
    assert!(!link.apply_refresh("first", None));
    assert_eq!(link.attached_id(), Some("second"));
}

#[test]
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
    assert!(noop.list_agents(&[PathBuf::from("/work")]).is_empty());
    assert!(noop.find_agent("w1:p1").is_none());
    assert!(noop.inspect_agent("w1:p1").is_none());
    assert!(noop.send_message("w1:p1", "hi").is_err());
}

#[test]
fn test_cwd_in_review_roots_and_cli_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let canonical_root = dir.path().canonicalize().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let alias_dir = tempfile::tempdir().unwrap();
    let symlinked_sub = alias_dir.path().join("sub-link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&sub, &symlinked_sub).unwrap();

    assert!(!cwd_in_review_roots(
        Path::new(""),
        std::slice::from_ref(&canonical_root)
    ));
    assert!(cwd_in_review_roots(
        &sub,
        std::slice::from_ref(&canonical_root)
    ));
    #[cfg(unix)]
    assert!(cwd_in_review_roots(
        &symlinked_sub,
        std::slice::from_ref(&canonical_root)
    ));
    assert!(!cwd_in_review_roots(
        Path::new("/elsewhere"),
        &[canonical_root]
    ));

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
