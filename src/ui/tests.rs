use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Cell;
use tempfile::TempDir;

use super::*;
use crate::review::agent::{
    AgentError, AgentHost, AgentState, AgentStatus, AgentTarget, ReviewScope,
};
use crate::review::AnnotationTarget;
use crate::ui::views::{ConfirmAction, PickerKind, QuitPickerMode};
use crate::vcs::test_utils::git;
use crate::vcs::GitBackend;

fn numbered_lines(prefix: &str, count: usize) -> String {
    let mut out = String::new();
    for n in 1..=count {
        let _ = writeln!(out, "{prefix} {n}");
    }
    out
}

fn terminal_text(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(Cell::symbol)
        .collect()
}

fn open_session(backend: &GitBackend) -> App<'_> {
    let options = UiLaunchOptions::default();
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
    let source = ReviewSource::vcs(options.query.clone(), None);
    App::new(options, source, file_diffs, diff_source, backend, None)
}

fn open_stacked(backend: &GitBackend) -> App<'_> {
    let entries: Vec<StackedEntry> = backend
        .get_commits_in_range("HEAD~2", "HEAD")
        .unwrap()
        .into_iter()
        .map(StackedEntry::Commit)
        .collect();
    assert_eq!(entries.len(), 2);
    let options = UiLaunchOptions {
        stacked: true,
        ..UiLaunchOptions::default()
    };
    let (file_diffs, diff_source) =
        load_lazy_stacked_entry_diffs(&entries[0], options.query.file_filter.as_deref(), backend);
    let source = ReviewSource::vcs(options.query.clone(), StackedState::new(entries, 0));
    App::new(options, source, file_diffs, diff_source, backend, None)
}

fn open_range(repo_path: &Path, from: &str, to: &str) -> (GitBackend, AppState) {
    let backend = GitBackend::new(repo_path).unwrap();
    let options = UiLaunchOptions {
        query: DiffQuery {
            reference: Some(CommitReference::Range {
                from: Some(from.to_string()),
                to: Some(to.to_string()),
            }),
            ..DiffQuery::default()
        },
        ..UiLaunchOptions::default()
    };
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &backend);
    let session = RepoSession::for_repo_lazy(
        options.query.clone(),
        options.diff_settings,
        file_diffs,
        diff_source,
        &backend,
    );
    let mut state = AppState::from_session_loaded(
        session,
        options.ui_settings,
        options.show_sidebar,
        None,
        &backend,
    );
    state.attach_review_store(
        resolve_review_target(Some(&options.query), None, &backend),
        &backend,
    );
    (backend, state)
}

fn current_name<'a>(app: &'a App<'_>) -> &'a str {
    app.state.session.file_diffs[app.state.current_file]
        .filename
        .as_str()
}

struct StubHost {
    root: PathBuf,
}

impl StubHost {
    fn target(&self, id: &str) -> AgentTarget {
        AgentTarget::live(
            id.to_string(),
            "work".to_string(),
            self.root.clone(),
            AgentStatus::new("pi", AgentState::Idle),
        )
    }
}

impl AgentHost for StubHost {
    fn name(&self) -> &'static str {
        "stub"
    }

    fn list_agents(&self, _scope: &ReviewScope) -> Vec<AgentTarget> {
        vec![self.target("b1")]
    }

    fn find_agent(&self, target_hint: &str) -> Option<AgentTarget> {
        (target_hint == "b1").then(|| self.target("b1"))
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        (id == "b1").then(|| self.target("b1").status)
    }

    fn send_message(&self, _id: &str, _message: &str) -> Result<(), String> {
        Ok(())
    }
}

fn init_repo_with_diff() -> (TempDir, GitBackend) {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    let base = numbered_lines("line", 60);
    std::fs::write(p.join("a.rs"), &base).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    let updated = base.replace("line 5\n", "line 5 edited\n");
    std::fs::write(p.join("a.rs"), updated).unwrap();
    let backend = GitBackend::new(p).unwrap();
    (dir, backend)
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

fn test_app<'a>(backend: &'a GitBackend, host: Arc<dyn AgentHost>, root: &Path) -> App<'a> {
    let options = UiLaunchOptions::default();
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
    let session = RepoSession::for_repo_lazy(
        options.query,
        options.diff_settings,
        file_diffs,
        diff_source,
        backend,
    );
    let state = AppState::from_session_loaded(
        session,
        options.ui_settings,
        options.show_sidebar,
        None,
        backend,
    );
    let review_scope = ReviewScope::direct(vec![root.to_path_buf()]);
    let agent = AgentLink::new_with_worker(host, review_scope, root.to_path_buf());
    let (stats_tx, stats_rx) = mpsc::channel();
    App {
        state,
        keymap: KeyMap::default(),
        backend,
        workspace_session: None,
        active_modal: None,
        annotation_editor: None,
        pending_watch_event: None,
        pending_events: VecDeque::new(),
        send_annotations_on_exit: false,
        watch_handle: None,
        watch_rx: None,
        stats_tx,
        stats_rx,
        stats_generation: 0,
        agent,
        hit_map: FrameHitMap::default(),
        overlay_cache: OverlayCache::default(),
        projections: None,
        notice: None,
        noticed_file: None,
        dirty: true,
    }
}

#[test]
fn test_app_comment_queue_quit_prompt_and_global_search_jump_to_hidden_line() {
    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let screen = Rect::new(0, 0, 120, 30);

    // Open comment editor on focused hunk, type, and queue with Alt+Enter.
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_some());
    for c in "needs test".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Enter, KeyModifiers::ALT), screen);
    assert!(app.annotation_editor.is_none());
    assert_eq!(app.queued_total(), 1);

    // Pressing q with queued comments asks before exiting; Esc cancels.
    assert!(matches!(
        app.handle_event(key(KeyCode::Char('q'), KeyModifiers::NONE), screen),
        LoopAction::Continue
    ));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Select {
                kind: PickerKind::Quit(_),
                ..
            }
        })
    ));
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());

    // Global search jumping to line 55 (folded in hunks-only view) switches to full file.
    assert!(app.state.session.diff_settings.hunks_only);
    app.handle_event(key(KeyCode::Char('f'), KeyModifiers::CONTROL), screen);
    for c in "line 55".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(!app.state.session.diff_settings.hunks_only);
    assert!(app.active_modal.is_none());
    assert!(app
        .notice
        .as_ref()
        .is_some_and(|(m, _)| m.contains("full file")));

    // Pressing s with no attached agent asks to export queued comments on exit.
    assert!(matches!(
        app.handle_event(key(KeyCode::Char('s'), KeyModifiers::NONE), screen),
        LoopAction::Continue
    ));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Confirm {
                action: ConfirmAction::ExportQueuedOnExit,
                ..
            }
        })
    ));
    assert!(matches!(
        app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen),
        LoopAction::Quit
    ));
    assert!(app.send_annotations_on_exit);
}

#[test]
fn test_app_agent_picker_refreshes_asynchronously_and_scroll_coalesces() {
    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let screen = Rect::new(0, 0, 120, 30);

    // `A` opens picker immediately and requests candidates off-thread.
    app.handle_event(key(KeyCode::Char('A'), KeyModifiers::NONE), screen);
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::AgentPicker(_)
        })
    ));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        app.poll_background_updates();
        if !app.agent.known_candidates().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.agent.known_candidates().len(), 1);
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);

    // Switch to full-file view and coalesce multiple queued wheel events into one scroll.
    app.state.set_hunks_only(false, 25);
    app.state.scroll = 0;
    let wheel = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 80,
            row: 10,
            modifiers: KeyModifiers::NONE,
        })
    };
    app.pending_events
        .push_back(wheel(MouseEventKind::ScrollDown));
    app.pending_events
        .push_back(wheel(MouseEventKind::ScrollDown));
    app.handle_event(wheel(MouseEventKind::ScrollDown), screen);
    assert_eq!(app.state.scroll, 9);
    assert!(app.pending_events.is_empty());
}

#[test]
fn test_late_attach_respects_user_choice_and_picker_preserves_highlight() {
    let (dir, backend) = init_repo_with_diff();
    let host = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host.clone(), dir.path());

    // Explicit disconnect before initial attach finishes must not be clobbered.
    app.agent.set_target(None);
    app.agent
        .apply_attached(vec![host.target("b1"), host.target("b2")]);
    assert!(!app.agent.is_attached());

    // Highlighting b2 in the open agent picker survives a reordered candidate list.
    app.active_modal = Some(agent_picker(&app.agent));
    let screen = Rect::new(0, 0, 120, 30);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    app.agent
        .apply_candidates(vec![host.target("b2"), host.target("b1")]);
    if let Some(modal) = app.active_modal.as_mut() {
        modal.update_agent_picker(app.agent.known_candidates(), app.agent.attached_target());
    }
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert_eq!(app.agent.attached_id(), Some("b2"));
}

#[test]
fn test_clicking_inline_thread_opens_modal_and_reply_box_focuses_on_click_or_enter() {
    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let screen = Rect::new(0, 0, 120, 30);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    let (thread_id, _) = app.state.add_thread(
        "a.rs".to_string(),
        AnnotationTarget::File,
        "initial note".to_string(),
    );
    app.state.session.mark_sent(None);
    app.draw(&mut terminal).unwrap();

    let click = |column, row| {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };

    let thread_rect = app.hit_map.annotation_rects[0].area;
    app.handle_event(click(thread_rect.x + 2, thread_rect.y + 1), screen);
    assert!(app.active_modal.as_ref().is_some_and(Modal::is_thread_view));
    assert!(app.annotation_editor.is_none());

    app.draw(&mut terminal).unwrap();
    let reply_rect = match &app.active_modal {
        Some(Modal {
            content: ModalContent::ThreadView(view),
        }) => {
            assert_eq!(view.thread_id, thread_id);
            view.last_reply_box_rect.expect("reply box rect")
        }
        _ => panic!("expected thread modal"),
    };

    app.handle_event(click(0, 0), screen);
    assert!(app.active_modal.as_ref().is_some_and(Modal::is_thread_view));
    assert!(app.annotation_editor.is_none());

    app.handle_event(click(reply_rect.x + 2, reply_rect.y + 1), screen);
    assert!(app.annotation_editor.is_some());

    app.draw(&mut terminal).unwrap();
    let editor_rect = app.hit_map.editor_rect.expect("editor rect");
    app.handle_event(click(editor_rect.x + 2, editor_rect.y - 1), screen);
    assert!(app.annotation_editor.is_none());
    assert!(app.active_modal.as_ref().is_some_and(Modal::is_thread_view));

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_some());

    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_none());
    assert!(app.active_modal.as_ref().is_some_and(Modal::is_thread_view));
}

#[test]
fn test_enter_opens_thread_modal_in_diff_view_and_is_noop_without_thread() {
    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let screen = Rect::new(0, 0, 120, 30);

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert!(app.notice.is_none());

    let (filename, target) = input::target_at_cursor(&mut app.state).unwrap();
    let (thread_id, _) = app
        .state
        .add_thread(filename, target, "check this hunk".to_string());

    app.handle_event(key(KeyCode::Char('t'), KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());

    app.state.focused_panel = state::FocusedPanel::Sidebar;
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert_eq!(app.state.focused_panel, state::FocusedPanel::DiffView);

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    match &app.active_modal {
        Some(Modal {
            content: ModalContent::ThreadView(view),
        }) => assert_eq!(view.thread_id, thread_id),
        _ => panic!("expected thread modal on Enter"),
    }
}

#[test]
fn test_viewed_files_hunks_directory_toggle_and_edit_invalidation_persist() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    std::fs::create_dir_all(p.join("dir")).unwrap();
    std::fs::write(p.join("a.rs"), "a old\n").unwrap();
    std::fs::write(p.join("dir/x.rs"), "x old\n").unwrap();
    std::fs::write(p.join("dir/y.rs"), "y old\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    std::fs::write(p.join("a.rs"), "a new\n").unwrap();
    std::fs::write(p.join("dir/x.rs"), "x new\n").unwrap();
    std::fs::write(p.join("dir/y.rs"), "y new\n").unwrap();

    let screen = Rect::new(0, 0, 120, 30);
    let file_idx = |app: &App<'_>, name: &str| {
        app.state
            .session
            .file_diffs
            .iter()
            .position(|d| d.filename == name)
            .unwrap()
    };
    let is_viewed = |app: &App<'_>, name: &str| {
        app.state
            .session
            .viewed_files
            .contains(&file_idx(app, name))
    };

    let backend = GitBackend::new(p).unwrap();
    {
        let mut app = open_session(&backend);
        // Only `a.rs` is loaded initially; `dir/x.rs` and `dir/y.rs` are still unloaded.
        assert!(!app.state.session.file_diffs[file_idx(&app, "dir/x.rs")].loaded);
        assert!(!app.state.session.file_diffs[file_idx(&app, "dir/y.rs")].loaded);

        // Mark hunk 0 of `a.rs` viewed (`m`), then mark `a.rs` viewed (`Space`, advances to `dir/x.rs`).
        app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
        app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        assert!(is_viewed(&app, "a.rs"));
        assert_eq!(current_name(&app), "dir/x.rs");

        // Focus sidebar, select `dir` directory, press Space to mark both files (with `dir/y.rs` still unloaded).
        assert!(!app.state.session.file_diffs[file_idx(&app, "dir/y.rs")].loaded);
        app.state.focused_panel = state::FocusedPanel::Sidebar;
        app.state.sidebar_selected = app.state.sidebar_visible_index_for_dir("dir").unwrap();
        app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        assert!(is_viewed(&app, "dir/x.rs"));
        assert!(is_viewed(&app, "dir/y.rs"));
    }

    // Reopen with no edits: `a.rs`, `dir/x.rs`, `dir/y.rs`, and `a.rs` hunk 0 all stay viewed.
    {
        let mut reopened = open_session(&backend);
        assert!(is_viewed(&reopened, "a.rs"));
        assert!(is_viewed(&reopened, "dir/x.rs"));
        assert!(is_viewed(&reopened, "dir/y.rs"));
        let a_idx = reopened
            .state
            .session
            .file_diffs
            .iter()
            .position(|d| d.filename == "a.rs")
            .unwrap();
        reopened.state.select_file_loaded(a_idx, &backend);
        reopened.state.ensure_cache();
        let a_hunk0 = reopened.state.session.hunk_fingerprint(0).unwrap().clone();
        assert!(reopened
            .state
            .session
            .viewed_hunks
            .get("a.rs")
            .is_some_and(|hunks| hunks.contains(&a_hunk0)));
    }

    // Edit `dir/x.rs` and `a.rs` while closed; untouched `dir/y.rs` stays viewed.
    std::fs::write(p.join("dir/x.rs"), "x edited again\n").unwrap();
    std::fs::write(p.join("a.rs"), "a edited again\n").unwrap();
    {
        let mut after_edit = open_session(&backend);
        assert!(!is_viewed(&after_edit, "a.rs"));
        assert!(!is_viewed(&after_edit, "dir/x.rs"));
        assert!(!after_edit.state.session.viewed_hunks.contains_key("a.rs"));
        assert!(is_viewed(&after_edit, "dir/y.rs"));

        // Explicitly unmark `dir/y.rs` and verify unmarking persists too.
        after_edit.state.focused_panel = state::FocusedPanel::Sidebar;
        after_edit.state.sidebar_selected = after_edit
            .state
            .sidebar_visible_index_for_file(file_idx(&after_edit, "dir/y.rs"))
            .unwrap();
        after_edit.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        assert!(!is_viewed(&after_edit, "dir/y.rs"));
    }

    let after_unmark = open_session(&backend);
    assert!(after_unmark.state.session.viewed_files.is_empty());
}

#[test]
fn test_stacked_commits_persist_viewed_files_and_hunks_independently() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    std::fs::write(p.join("a.rs"), "base\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "base"]);

    std::fs::write(p.join("a.rs"), "commit 1\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "commit 1"]);

    std::fs::write(p.join("a.rs"), "commit 2\n").unwrap();
    std::fs::write(p.join("b.rs"), "new b\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "commit 2"]);

    let backend = GitBackend::new(p).unwrap();
    let screen = Rect::new(0, 0, 120, 30);

    {
        let mut app = open_stacked(&backend);
        // Commit 1: mark `a.rs` viewed.
        app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        assert!(app.state.session.viewed_files.contains(&0));

        // Switch to commit 2: `a.rs` is unviewed in commit 2.
        app.handle_event(key(KeyCode::Char('l'), KeyModifiers::CONTROL), screen);
        assert_eq!(app.state.session.stacked().map(|s| s.index), Some(1));
        assert!(app.state.session.viewed_files.is_empty());

        // Mark hunk 0 of `a.rs` viewed, then select `b.rs` and mark it viewed.
        app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
        let b_idx = app
            .state
            .session
            .file_diffs
            .iter()
            .position(|d| d.filename == "b.rs")
            .unwrap();
        app.state.select_file_loaded(b_idx, &backend);
        app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        assert!(app.state.session.viewed_files.contains(&b_idx));

        // Switch back to commit 1: `a.rs` is still viewed, without commit 2's hunk.
        app.handle_event(key(KeyCode::Char('h'), KeyModifiers::CONTROL), screen);
        assert_eq!(app.state.session.stacked().map(|s| s.index), Some(0));
        assert!(app.state.session.viewed_files.contains(&0));
        assert!(app.state.session.viewed_hunks.is_empty());
    }

    // Reopen stacked session: both commits retain their own viewed state.
    let mut reopened = open_stacked(&backend);
    assert!(reopened.state.session.viewed_files.contains(&0));
    assert!(reopened.state.session.viewed_hunks.is_empty());

    reopened.handle_event(key(KeyCode::Char('l'), KeyModifiers::CONTROL), screen);
    let b_idx = reopened
        .state
        .session
        .file_diffs
        .iter()
        .position(|d| d.filename == "b.rs")
        .unwrap();
    let a_idx = reopened
        .state
        .session
        .file_diffs
        .iter()
        .position(|d| d.filename == "a.rs")
        .unwrap();
    assert!(reopened.state.session.viewed_files.contains(&b_idx));
    assert!(!reopened.state.session.viewed_files.contains(&a_idx));
    reopened.state.select_file_loaded(a_idx, &backend);
    reopened.state.ensure_cache();
    let a_hunk0 = reopened.state.session.hunk_fingerprint(0).unwrap().clone();
    assert!(reopened
        .state
        .session
        .viewed_hunks
        .get("a.rs")
        .is_some_and(|hunks| hunks.contains(&a_hunk0)));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end multi-branch and worktree persistence scenario"
)]
fn test_alternating_branches_and_worktrees_isolate_and_share_reviews() {
    let parent = TempDir::new().unwrap();
    let main_repo = parent.path().join("repo");
    std::fs::create_dir_all(&main_repo).unwrap();
    git(&main_repo, &["init"]);
    git(&main_repo, &["config", "user.email", "test@example.com"]);
    git(&main_repo, &["config", "user.name", "Test User"]);
    std::fs::write(main_repo.join("shared.rs"), "base\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-m", "base"]);

    let default_branch = GitBackend::new(&main_repo)
        .unwrap()
        .get_current_branch()
        .unwrap()
        .unwrap();

    git(&main_repo, &["checkout", "-b", "branch-a"]);
    std::fs::write(main_repo.join("shared.rs"), "branch a change\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-m", "branch a"]);

    git(&main_repo, &["checkout", &default_branch]);
    git(&main_repo, &["checkout", "-b", "branch-b"]);
    std::fs::write(main_repo.join("shared.rs"), "branch b change\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-m", "branch b"]);

    let screen = Rect::new(0, 0, 120, 30);

    // On `branch-a`: mark `shared.rs` viewed and add a thread.
    git(&main_repo, &["checkout", "branch-a"]);
    {
        let backend = GitBackend::new(&main_repo).unwrap();
        let options = UiLaunchOptions {
            query: DiffQuery {
                reference: Some(CommitReference::Single("HEAD".to_string())),
                ..DiffQuery::default()
            },
            ..UiLaunchOptions::default()
        };
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &backend);
        let source = ReviewSource::vcs(options.query.clone(), None);
        let mut app = App::new(options, source, file_diffs, diff_source, &backend, None);
        app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        app.state.add_thread(
            "shared.rs".to_string(),
            AnnotationTarget::File,
            "branch-a note".to_string(),
        );
    }

    // Switch to `branch-b`: `shared.rs` is unviewed and `branch-a` thread does not leak.
    git(&main_repo, &["checkout", "branch-b"]);
    {
        let backend = GitBackend::new(&main_repo).unwrap();
        let options = UiLaunchOptions {
            query: DiffQuery {
                reference: Some(CommitReference::Single("HEAD".to_string())),
                ..DiffQuery::default()
            },
            ..UiLaunchOptions::default()
        };
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &backend);
        let source = ReviewSource::vcs(options.query.clone(), None);
        let mut app = App::new(options, source, file_diffs, diff_source, &backend, None);
        assert!(app.state.session.viewed_files.is_empty());
        assert!(app.state.session.threads.is_empty());

        app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        app.state.add_thread(
            "shared.rs".to_string(),
            AnnotationTarget::File,
            "branch-b note".to_string(),
        );
    }

    // Switch back to `branch-a`: `shared.rs` is STILL viewed and ONLY `branch-a`'s thread appears.
    // Live branch switch while open (`poll_background_updates` reload) switches review cleanly without corrupting `branch-a`.
    git(&main_repo, &["checkout", "branch-a"]);
    {
        let backend = GitBackend::new(&main_repo).unwrap();
        let options = UiLaunchOptions {
            query: DiffQuery {
                reference: Some(CommitReference::Single("HEAD".to_string())),
                ..DiffQuery::default()
            },
            ..UiLaunchOptions::default()
        };
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &backend);
        let source = ReviewSource::vcs(options.query.clone(), None);
        let mut app = App::new(options, source, file_diffs, diff_source, &backend, None);
        assert!(app.state.session.viewed_files.contains(&0));
        assert_eq!(app.state.session.threads.len(), 1);
        assert_eq!(
            app.state.session.threads[0].comments[0].body,
            "branch-a note"
        );
        assert!(!app.state.session.threads[0].outdated);

        git(&main_repo, &["checkout", "branch-b"]);
        app.state.session.needs_reload = true;
        app.poll_background_updates();
        assert_eq!(
            app.state.session.review_target(),
            Some(&crate::review::ReviewTarget::branch("branch-b"))
        );
        assert!(app.state.session.viewed_files.contains(&0));
        assert_eq!(app.state.session.threads.len(), 1);
        assert_eq!(
            app.state.session.threads[0].comments[0].body,
            "branch-b note"
        );

        let stored_a = crate::review::ReviewStore::for_repository(
            backend.repository_common_dir(),
            crate::review::ReviewTarget::branch("branch-a"),
        )
        .unwrap()
        .load()
        .unwrap();
        assert_eq!(stored_a.threads.len(), 1);
        assert!(!stored_a.threads[0].outdated);
    }
    git(&main_repo, &["checkout", "branch-a"]);

    // Reviewing `<base>..branch-b` while checked out on `branch-a` resolves to `branch-b`'s review!
    let (_, cross_branch) = open_range(&main_repo, &default_branch, "branch-b");
    assert_eq!(
        cross_branch.session.review_target(),
        Some(&crate::review::ReviewTarget::branch("branch-b"))
    );
    assert!(cross_branch.session.viewed_files.contains(&0));
    assert_eq!(cross_branch.session.threads.len(), 1);
    assert_eq!(
        cross_branch.session.threads[0].comments[0].body,
        "branch-b note"
    );

    // Linked git worktree on `branch-b` shares the same repository common dir and sees `branch-b`'s review.
    let wt_dir = parent.path().join("wt-branch-b");
    {
        let repo = git2::Repository::open(&main_repo).unwrap();
        let branch_ref = repo.find_reference("refs/heads/branch-b").unwrap();
        let mut opts = git2::WorktreeAddOptions::new();
        opts.reference(Some(&branch_ref));
        repo.worktree("wt-branch-b", &wt_dir, Some(&opts)).unwrap();
    }
    {
        let backend = GitBackend::new(&wt_dir).unwrap();
        let options = UiLaunchOptions {
            query: DiffQuery {
                reference: Some(CommitReference::Single("HEAD".to_string())),
                ..DiffQuery::default()
            },
            ..UiLaunchOptions::default()
        };
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &backend);
        let source = ReviewSource::vcs(options.query.clone(), None);
        let app = App::new(options, source, file_diffs, diff_source, &backend, None);
        assert!(app.state.session.viewed_files.contains(&0));
        assert_eq!(app.state.session.threads.len(), 1);
        assert_eq!(
            app.state.session.threads[0].comments[0].body,
            "branch-b note"
        );
    }
}

#[test]
fn test_viewed_hunk_survives_edits_and_line_shifts_in_another_hunk() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    let base = "fn top() {\n    top_old();\n}\n".to_string()
        + &"    keep();\n".repeat(12)
        + "fn bottom() {\n    bottom_old();\n}\n";
    std::fs::write(p.join("b.rs"), &base).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    let v1 = "fn top() {\n    top_v1();\n}\n".to_string()
        + &"    keep();\n".repeat(12)
        + "fn bottom() {\n    bottom_new();\n}\n";
    std::fs::write(p.join("b.rs"), &v1).unwrap();

    let screen = Rect::new(0, 0, 120, 30);

    let backend = GitBackend::new(p).unwrap();
    {
        let mut app = open_session(&backend);
        // Move to hunk 1 (bottom), mark it viewed (`m`), then mark the whole file viewed (`Space`).
        app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
        assert_eq!(app.state.focused_hunk(), Some(1));
        let bottom_fp = app.state.session.hunk_fingerprint(1).unwrap().clone();
        app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
        app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
        assert!(app.state.session.viewed_files.contains(&0));
        assert_eq!(
            app.state.session.viewed_hunks.get("b.rs"),
            Some(&HashSet::from([bottom_fp]))
        );
    }

    // Edit top hunk to insert 5 lines above bottom hunk (shifting bottom hunk's line numbers by +5).
    let v2 = "fn top() {\n    top_v2();\n    a();\n    b();\n    c();\n    d();\n    e();\n}\n"
        .to_string()
        + &"    keep();\n".repeat(12)
        + "fn bottom() {\n    bottom_new();\n}\n";
    std::fs::write(p.join("b.rs"), &v2).unwrap();

    let mut reopened = open_session(&backend);
    reopened.state.ensure_cache();
    let reopened_bottom_fp = reopened.state.session.hunk_fingerprint(1).unwrap().clone();
    // Whole file unmarks so reviewer visits the new edit, while untouched bottom hunk stays viewed!
    assert!(!reopened.state.session.viewed_files.contains(&0));
    assert_eq!(
        reopened.state.session.viewed_hunks.get("b.rs"),
        Some(&HashSet::from([reopened_bottom_fp]))
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end unviewed filter navigation scenario"
)]
fn test_u_toggles_unviewed_only_filter_navigation_and_empty_placeholder() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    std::fs::create_dir_all(p.join("dir")).unwrap();
    for path in ["a.rs", "dir/x.rs", "dir/y.rs", "m.rs", "z.rs"] {
        std::fs::write(p.join(path), "old\n").unwrap();
    }
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    for path in ["a.rs", "dir/x.rs", "dir/y.rs", "m.rs", "z.rs"] {
        std::fs::write(p.join(path), "new\n").unwrap();
    }

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    let screen = Rect::new(0, 0, 120, 30);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    let buffer_text = |terminal: &Terminal<TestBackend>| -> String {
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    assert_eq!(current_name(&app), "a.rs");

    // Press `u` from DiffView to enable unviewed-only filter.
    app.handle_event(key(KeyCode::Char('u'), KeyModifiers::NONE), screen);
    assert!(app.state.unviewed_only);
    assert_eq!(
        app.notice.as_ref().map(|(m, _)| m.as_str()),
        Some("unviewed files only")
    );

    // Mark `a.rs` viewed (`Space`): advances to `dir/x.rs` and hides `a.rs`.
    app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
    assert_eq!(current_name(&app), "dir/x.rs");
    app.draw(&mut terminal).unwrap();
    let rendered = buffer_text(&terminal);
    assert!(rendered.contains("· 4/5 "), "{rendered}");
    assert!(!rendered.contains("4/5 unviewed"), "{rendered}");

    // Mark `dir/x.rs` viewed (`Space`): advances to `dir/y.rs` without skipping it.
    app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
    assert_eq!(current_name(&app), "dir/y.rs");

    // Jump via file picker to viewed `dir/x.rs` while filter stays on; `}` goes to `dir/y.rs`, `{` does nothing (`a.rs` is viewed).
    let x_idx = app
        .state
        .session
        .file_diffs
        .iter()
        .position(|d| d.filename == "dir/x.rs")
        .unwrap();
    app.state.select_file_loaded(x_idx, &backend);
    assert!(app.state.unviewed_only);
    app.handle_event(key(KeyCode::Char('{'), KeyModifiers::NONE), screen);
    assert_eq!(current_name(&app), "dir/x.rs");
    app.handle_event(key(KeyCode::Char('}'), KeyModifiers::NONE), screen);
    assert_eq!(current_name(&app), "dir/y.rs");
    app.handle_event(key(KeyCode::Up, KeyModifiers::ALT), screen);
    assert_eq!(current_name(&app), "dir/y.rs");

    // Focus sidebar, mark `dir/y.rs` viewed: `dir` disappears and cursor lands on `m.rs` (does not skip to `z.rs`).
    app.handle_event(key(KeyCode::Char('1'), KeyModifiers::NONE), screen);
    app.state.sidebar_selected = app
        .state
        .sidebar_visible_index_for_file(
            app.state
                .session
                .file_diffs
                .iter()
                .position(|d| d.filename == "dir/y.rs")
                .unwrap(),
        )
        .unwrap();
    app.state.sidebar_h_scroll = 20;
    app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
    assert_eq!(app.state.sidebar_h_scroll, 0);
    assert!(matches!(
        app.state.sidebar_item_at_visible(app.state.sidebar_selected),
        Some(state::SidebarItem::File { path, .. }) if path == "m.rs"
    ));

    // Mark remaining files (`m.rs`, `z.rs`) viewed: sidebar shows placeholder and navigation is safe.
    app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
    app.state.sidebar_h_scroll = 15;
    app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
    assert!(app.state.sidebar_visible.is_empty());
    assert_eq!(app.state.sidebar_h_scroll, 0);
    app.handle_event(key(KeyCode::Char('}'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    let empty_rendered = buffer_text(&terminal);
    assert!(empty_rendered.contains("· 0/5 "), "{empty_rendered}");
    assert!(!empty_rendered.contains("0/5 unviewed"), "{empty_rendered}");
    assert!(
        empty_rendered.contains("All files viewed"),
        "{empty_rendered}"
    );
    assert!(empty_rendered.contains("u to show all"), "{empty_rendered}");

    // Unmarking the current viewed file from DiffView makes it reappear in the filtered sidebar.
    app.handle_event(key(KeyCode::Char('2'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
    assert!(matches!(
        app.state.sidebar_item_at_visible(app.state.sidebar_selected),
        Some(state::SidebarItem::File { path, .. }) if path == "dir/y.rs"
    ));

    // Press `u` again: restores all files and notice.
    app.handle_event(key(KeyCode::Char('u'), KeyModifiers::NONE), screen);
    assert!(!app.state.unviewed_only);
    assert_eq!(
        app.notice.as_ref().map(|(m, _)| m.as_str()),
        Some("all files")
    );
    assert_eq!(app.state.sidebar_visible.len(), 6);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end inline editor scrolling and resize scenario"
)]
fn test_opening_and_growing_inline_editor_scrolls_box_into_view_with_padding() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let base = numbered_lines("line", 60);
    std::fs::write(p.join("a.rs"), &base).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    // One large hunk spanning lines 2..=45 (44 lines > viewport height of 21).
    let updated: String = (1..=60)
        .map(|n| {
            if (2..=45).contains(&n) {
                format!("changed {n}\n")
            } else {
                format!("line {n}\n")
            }
        })
        .collect();
    std::fs::write(p.join("a.rs"), updated).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    app.state.set_diff_layout(DiffLayout::Split);
    let screen = Rect::new(0, 0, 120, 24); // diff inner rows: y = 1..22 (height 21)
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    let diff_inner_bottom = screen.height - 2; // row 22 is bottom border, row 23 is footer

    let buffer_text = |terminal: &Terminal<TestBackend>| -> String {
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // 1. Pressing `i` on the oversized hunk scrolls down so the full editor + 4-row padding fit.
    assert_eq!(app.state.scroll, 0);
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    let initial_height = app.annotation_editor.as_ref().unwrap().desired_height() as u16;
    assert!(app.state.scroll > 0);
    app.draw(&mut terminal).unwrap();
    let rect = app.hit_map.editor_rect.expect("editor must be visible");
    assert_eq!(rect.height, initial_height);
    assert!(
        diff_inner_bottom.saturating_sub(rect.y + rect.height) >= 4,
        "expected >= 4 rows padding below editor, got rect={rect:?}, inner_bottom={diff_inner_bottom}"
    );
    let rendered = buffer_text(&terminal);
    assert!(rendered.contains("changed 45"), "{rendered}");
    assert!(rendered.contains("Enter send"), "{rendered}");

    // 2. Typing newlines past 3 lines grows the editor and scrolls incrementally so it stays unclipped.
    let scroll_before_grow = app.state.scroll;
    for line_idx in 1..=5 {
        for ch in format!("note {line_idx}").chars() {
            app.handle_event(key(KeyCode::Char(ch), KeyModifiers::NONE), screen);
        }
        if line_idx < 5 {
            app.handle_event(key(KeyCode::Enter, KeyModifiers::SHIFT), screen);
        }
    }
    let grown_height = app.annotation_editor.as_ref().unwrap().desired_height() as u16;
    assert_eq!(grown_height, initial_height + 2);
    assert_eq!(app.state.scroll, scroll_before_grow + 2);
    app.draw(&mut terminal).unwrap();
    let grown_rect = app.hit_map.editor_rect.expect("grown editor visible");
    assert_eq!(grown_rect.height, grown_height);
    assert!(diff_inner_bottom.saturating_sub(grown_rect.y + grown_rect.height) >= 4);

    // 3. Save thread, scroll back to top, then reopen the thread inline (`i`): scrolls editor into view.
    app.handle_event(key(KeyCode::Enter, KeyModifiers::ALT), screen);
    assert!(app.annotation_editor.is_none());
    app.state.scroll = 0;
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_some());
    app.draw(&mut terminal).unwrap();
    let edit_rect = app
        .hit_map
        .editor_rect
        .expect("reopened inline editor must be visible");
    assert_eq!(edit_rect.height, grown_height);

    // Cancel edit and clear thread so we can test EOF selection with zero saved threads.
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    app.state.session.threads.clear();

    // 4. Switch to full file, select the very last line (line 60) with no saved threads, press `i`.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.state.scroll = 0;
    let last_idx = app.state.session.side_by_side_ref().len() - 1;
    app.state.start_selection(
        crate::diff::DiffSide::New,
        coordinates::CursorPosition {
            line: last_idx,
            column: 0,
        },
        coordinates::SelectionMode::Line,
    );
    app.state.end_drag();
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    let eof_rect = app
        .hit_map
        .editor_rect
        .expect("EOF editor must be visible even with no prior threads");
    assert_eq!(eof_rect.height, initial_height);
    assert!(diff_inner_bottom.saturating_sub(eof_rect.y + eof_rect.height) >= 4);

    // 5. Select lines 5..=8, scroll down past them, press `i`: scrolls back up to show editor.
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    app.state.start_selection(
        crate::diff::DiffSide::New,
        coordinates::CursorPosition { line: 4, column: 0 },
        coordinates::SelectionMode::Line,
    );
    app.state
        .extend_selection(coordinates::CursorPosition { line: 7, column: 0 });
    app.state.end_drag();
    app.state.scroll = 30;
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert!(app.state.scroll <= 7);
    app.draw(&mut terminal).unwrap();
    let up_rect = app
        .hit_map
        .editor_rect
        .expect("scrolled-up editor must be visible");
    assert_eq!(up_rect.height, initial_height);

    // 6. Shrinking the terminal while an inline editor is open scrolls to keep it unclipped.
    let shorter = Rect::new(0, 0, 120, 14);
    app.handle_event(Event::Resize(shorter.width, shorter.height), shorter);
    let mut shorter_terminal =
        Terminal::new(TestBackend::new(shorter.width, shorter.height)).unwrap();
    app.draw(&mut shorter_terminal).unwrap();
    let resized_rect = app
        .hit_map
        .editor_rect
        .expect("editor must remain visible after terminal shrink");
    assert_eq!(resized_rect.height, initial_height);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end hunk/thread bracket navigation scenario"
)]
fn test_bracket_navigation_selects_outdated_standalone_multi_hunk_and_new_file_threads() {
    use crate::ui::state::DiffFocus;

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let base = numbered_lines("line", 45);
    std::fs::write(p.join("a_mod.rs"), &base).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    // Modify lines 4..=8 (hunk 0), line 22 (will later revert to make a thread outdated), and line 40 (hunk 1).
    let v1 = base
        .replace(
            "line 4\nline 5\nline 6\nline 7\nline 8\n",
            "h0_a\nh0_b\nh0_c\nh0_d\nh0_e\n",
        )
        .replace("line 22\n", "temp_edit_22\n")
        .replace("line 40\n", "h1_changed\n");
    std::fs::write(p.join("a_mod.rs"), &v1).unwrap();
    let new_file_src = numbered_lines("new line", 70);
    std::fs::write(p.join("b_new.rs"), &new_file_src).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    let screen = Rect::new(0, 0, 120, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    let line = |n: usize| AnnotationTarget::LineRange {
        side: crate::diff::DiffSide::New,
        start_line: n,
        end_line: n,
    };

    // Add file-level thread, 2 threads on hunk 0, and 1 thread on temp_edit_22.
    let (file_tid, _) = app.state.add_thread(
        "a_mod.rs".into(),
        AnnotationTarget::File,
        "file note".into(),
    );
    let (h0_t1, _) = app
        .state
        .add_thread("a_mod.rs".into(), line(4), "first on hunk 0".into());
    let (h0_t2, _) = app
        .state
        .add_thread("a_mod.rs".into(), line(8), "second on hunk 0".into());
    let (outdated_tid, _) =
        app.state
            .add_thread("a_mod.rs".into(), line(22), "will become outdated".into());

    // Revert line 22 back to base and reload: thread on line 22 is now outdated & off any hunk,
    // yet still displayed inline in the diff.
    let v2 = v1.replace("temp_edit_22\n", "line 22\n");
    std::fs::write(p.join("a_mod.rs"), &v2).unwrap();
    app.state.session.needs_reload = true;
    app.poll_background_updates();
    assert!(
        app.state
            .session
            .thread_by_id(&outdated_tid)
            .unwrap()
            .outdated
    );

    // Focus starts on Hunk(0): `[` goes up to file-level thread, then `]` visits every stop in order.
    // On a multi-thread hunk, `Hunk(0)` is hunk-only (`Enter`/`x` do not grab `h0_t1`, `i` starts a new comment).
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Hunk(0)));
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    app.handle_event(key(KeyCode::Char('x'), KeyModifiers::NONE), screen);
    assert!(!app.state.session.thread_by_id(&h0_t1).unwrap().resolved);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("no thread here")
    );
    app.notice = None;
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert!(app
        .annotation_editor
        .as_ref()
        .is_some_and(|e| e.thread_id.is_none()));
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);

    app.handle_event(key(KeyCode::Char('['), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.diff_focus,
        Some(DiffFocus::Thread(file_tid.clone()))
    );

    let expected_forward = vec![
        DiffFocus::Hunk(0),
        DiffFocus::Thread(h0_t1.clone()),
        DiffFocus::Thread(h0_t2.clone()),
        DiffFocus::Thread(outdated_tid.clone()),
        DiffFocus::Hunk(1),
    ];
    for expected in expected_forward {
        app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
        assert_eq!(app.state.diff_focus, Some(expected));
    }

    // Step back to the outdated thread and verify Enter (open modal), i (reply), and x (resolve + undo).
    app.handle_event(key(KeyCode::Char('['), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.diff_focus,
        Some(DiffFocus::Thread(outdated_tid.clone()))
    );

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::ThreadView(ref view)
        }) if view.thread_id == outdated_tid
    ));
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());

    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .and_then(|e| e.thread_id.as_deref()),
        Some(outdated_tid.as_str())
    );
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_none());

    // Resolve with `x`: stays focused on the resolved thread for immediate undo, then skips once moved away.
    app.handle_event(key(KeyCode::Char('x'), KeyModifiers::NONE), screen);
    assert!(
        app.state
            .session
            .thread_by_id(&outdated_tid)
            .unwrap()
            .resolved
    );
    assert_eq!(
        app.state.diff_focus,
        Some(DiffFocus::Thread(outdated_tid.clone()))
    );
    app.handle_event(key(KeyCode::Char('x'), KeyModifiers::NONE), screen);
    assert!(
        !app.state
            .session
            .thread_by_id(&outdated_tid)
            .unwrap()
            .resolved
    );

    app.handle_event(key(KeyCode::Char('x'), KeyModifiers::NONE), screen);
    assert!(
        app.state
            .session
            .thread_by_id(&outdated_tid)
            .unwrap()
            .resolved
    );
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Hunk(1)));
    app.handle_event(key(KeyCode::Char('['), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Thread(h0_t2)));

    // Resolving sibling `h0_t1` collapses the remaining focused `h0_t2` into `Hunk(0)` automatically.
    app.state.toggle_thread_resolved(&h0_t1);
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Hunk(0)));

    // Two file-level threads sharing the top slot: resolving the first with `x` and pressing `]`
    // steps to its sibling rather than skipping it.
    let (file_tid_2, _) = app.state.add_thread(
        "a_mod.rs".into(),
        AnnotationTarget::File,
        "second file note".into(),
    );
    app.state.diff_focus = Some(DiffFocus::Thread(file_tid.clone()));
    app.handle_event(key(KeyCode::Char('x'), KeyModifiers::NONE), screen);
    assert!(app.state.session.thread_by_id(&file_tid).unwrap().resolved);
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Thread(file_tid_2)));

    // Switch to the new file `b_new.rs` with 2 threads at lines 10 and 60.
    let (new_t1, _) =
        app.state
            .add_thread("b_new.rs".into(), line(10), "first new-file note".into());
    let (new_t2, _) =
        app.state
            .add_thread("b_new.rs".into(), line(60), "second new-file note".into());
    let new_file_idx = app
        .state
        .session
        .file_diffs
        .iter()
        .position(|d| d.filename == "b_new.rs")
        .unwrap();
    app.state.select_file_loaded(new_file_idx, &backend);
    assert_eq!(app.state.scroll, 0);
    assert_eq!(app.state.diff_focus, None);
    app.draw(&mut terminal).unwrap();
    let initial_buf = terminal_text(&terminal);
    assert!(initial_buf.contains("(2 threads)"), "{initial_buf}");

    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Thread(new_t1)));

    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.diff_focus,
        Some(DiffFocus::Thread(new_t2.clone()))
    );
    assert!(app.state.scroll > 0);
    app.draw(&mut terminal).unwrap();
    let second_buf = terminal_text(&terminal);
    assert!(second_buf.contains("(2/2 threads)"), "{second_buf}");
    assert!(second_buf.contains("second new-file note"), "{second_buf}");

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::ThreadView(ref view)
        }) if view.thread_id == new_t2
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end draft annotation lifecycle scenario"
)]
fn test_draft_annotations_persist_stay_out_of_send_and_follow_github_edit_model() {
    use crate::review::{CommentState, ReviewStore, ReviewTarget};

    let (dir, backend) = init_repo_with_diff();
    let state_dir = TempDir::new().unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    app.agent.set_target(Some(AgentTarget::live(
        "b1".to_string(),
        "work".to_string(),
        dir.path().to_path_buf(),
        AgentStatus::new("pi", AgentState::Idle),
    )));
    let store = ReviewStore::in_state_dir(
        state_dir.path(),
        backend.repository_common_dir(),
        ReviewTarget::branch("test-drafts"),
    );
    app.state.open_review_store(store.clone(), Some(&backend));

    let screen = Rect::new(0, 0, 120, 30);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    let draw_text = |app: &mut App<'_>, terminal: &mut Terminal<TestBackend>| -> String {
        app.draw(terminal).unwrap();
        terminal_text(terminal)
    };

    // 1. Type a new comment and press Esc -> saved as a persisted draft, not queued.
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    for c in "check edge case".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_none());
    assert_eq!(app.draft_total(), 1);
    assert_eq!(app.queued_total(), 0);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("draft saved")
    );
    let persisted = store.load().unwrap();
    assert_eq!(persisted.threads.len(), 1);
    assert_eq!(persisted.threads[0].comments[0].state, CommentState::Draft);
    assert_eq!(persisted.threads[0].comments[0].body, "check edge case");

    // Inline box and footer show draft status; `I` modal tags it `draft`.
    let screen_text = draw_text(&mut app, &mut terminal);
    assert!(screen_text.contains("· draft"), "{screen_text}");
    assert!(screen_text.contains("· 1 draft"), "{screen_text}");
    assert!(!screen_text.contains("queued"), "{screen_text}");

    app.handle_event(key(KeyCode::Char('I'), KeyModifiers::NONE), screen);
    let modal_text = draw_text(&mut app, &mut terminal);
    assert!(modal_text.contains(" draft "), "{modal_text}");
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);

    // 2. `s` does not send drafts, and `q` exits cleanly without a queued-comments prompt.
    app.handle_event(key(KeyCode::Char('s'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("no queued comments (1 draft)")
    );
    assert_eq!(app.draft_total(), 1);
    assert!(matches!(
        app.handle_event(key(KeyCode::Char('q'), KeyModifiers::NONE), screen),
        LoopAction::Quit
    ));
    assert!(app.active_modal.is_none());

    // 3. Enter on a draft-only thread resumes inline editing (no modal); Ctrl+C discards edits;
    // outside click saves draft without queueing.
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_some());
    assert!(app.active_modal.is_none());
    for c in " discarded".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Char('c'), KeyModifiers::CONTROL), screen);
    assert_eq!(
        app.state.session.threads[0].comments[0].body,
        "check edge case"
    );
    assert_eq!(
        app.state.session.threads[0].comments[0].state,
        CommentState::Draft
    );

    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    for c in " v2".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.draw(&mut terminal).unwrap();
    let click_outside = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_event(click_outside.clone(), screen);
    assert!(app.annotation_editor.is_none());
    assert_eq!(
        app.state.session.threads[0].comments[0].body,
        "check edge case v2"
    );
    assert_eq!(
        app.state.session.threads[0].comments[0].state,
        CommentState::Draft
    );
    assert_eq!(app.queued_total(), 0);

    // 4. Promote draft -> queued via Alt+Enter; `d` refuses to delete queued comments;
    // editing queued + Esc or outside-click reverts.
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::ALT), screen);
    assert_eq!(app.draft_total(), 0);
    assert_eq!(app.queued_total(), 1);
    assert_eq!(
        app.state.session.threads[0].comments[0].state,
        CommentState::Queued
    );

    app.handle_event(key(KeyCode::Char('d'), KeyModifiers::NONE), screen);
    assert_eq!(app.queued_total(), 1);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("no draft here")
    );

    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    for c in " oops".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.session.threads[0].comments[0].body,
        "check edge case v2"
    );
    assert_eq!(
        app.state.session.threads[0].comments[0].state,
        CommentState::Queued
    );

    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    for c in " oops2".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.draw(&mut terminal).unwrap();
    app.handle_event(click_outside.clone(), screen);
    assert_eq!(
        app.state.session.threads[0].comments[0].body,
        "check edge case v2"
    );
    assert_eq!(
        app.state.session.threads[0].comments[0].state,
        CommentState::Queued
    );

    // 5. `s` sends the promoted queued comment, and a follow-up draft reply stays unsent until cleared.
    app.handle_event(key(KeyCode::Char('s'), KeyModifiers::NONE), screen);
    assert_eq!(app.queued_total(), 0);
    assert_eq!(
        app.state.session.threads[0].comments[0].state,
        CommentState::Sent
    );

    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    for c in "follow up draft".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert_eq!(app.draft_total(), 1);
    assert_eq!(app.queued_total(), 0);
    assert_eq!(app.state.session.threads[0].comments.len(), 2);
    assert_eq!(
        app.state.session.threads[0].comments[1].state,
        CommentState::Draft
    );

    // Enter on a sent thread with a draft reply still opens ThreadView (not inline editor).
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.as_ref().is_some_and(Modal::is_thread_view));
    assert!(app.annotation_editor.is_none());
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());

    // Pressing `d` on a thread with a draft reply discards only the draft, preserving sent comments.
    app.handle_event(key(KeyCode::Char('d'), KeyModifiers::NONE), screen);
    assert_eq!(app.draft_total(), 0);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("draft discarded")
    );
    assert_eq!(app.state.session.threads.len(), 1);
    assert_eq!(app.state.session.threads[0].comments.len(), 1);
    assert_eq!(
        app.state.session.threads[0].comments[0].state,
        CommentState::Sent
    );

    // Clearing a draft reply and pressing Esc also deletes only the draft.
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    for c in "cleared draft".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert_eq!(app.draft_total(), 1);
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('u'), KeyModifiers::CONTROL), screen);
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert_eq!(app.draft_total(), 0);
    assert_eq!(app.state.session.threads.len(), 1);
    assert_eq!(app.state.session.threads[0].comments.len(), 1);

    // Pressing `d` on a draft-only thread removes the entire draft thread.
    app.handle_event(key(KeyCode::Char('d'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("no draft here")
    );
    app.state
        .remove_thread(&app.state.session.threads[0].id.clone());
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    for c in "ephemeral".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert_eq!(app.state.session.threads.len(), 1);
    app.handle_event(key(KeyCode::Char('d'), KeyModifiers::NONE), screen);
    assert_eq!(app.draft_total(), 0);
    assert!(app.state.session.threads.is_empty());
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("draft discarded")
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end keyboard navigation scenario"
)]
fn test_standard_navigation_bindings_jk_paging_files_and_search() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let base = numbered_lines("line", 80);
    std::fs::write(p.join("a.rs"), &base).unwrap();
    std::fs::write(p.join("b.rs"), "b old\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    let updated = base
        .replace("line 5\n", "needle 5\n")
        .replace("line 70\n", "needle 70\n");
    std::fs::write(p.join("a.rs"), updated).unwrap();
    std::fs::write(p.join("b.rs"), "b new\n").unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    let screen = Rect::new(0, 0, 120, 24); // diff viewport height = 21

    // Full-file view: `j` scrolls down, `k` scrolls up.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.state.scroll = 0;
    app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.scroll, 1);
    app.handle_event(key(KeyCode::Char('k'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.scroll, 0);

    // Ctrl+d/u scroll half page (11 rows), while PageDown/PageUp scroll full page (19 rows).
    app.handle_event(key(KeyCode::Char('d'), KeyModifiers::CONTROL), screen);
    assert_eq!(app.state.scroll, 11);
    app.handle_event(key(KeyCode::Char('u'), KeyModifiers::CONTROL), screen);
    assert_eq!(app.state.scroll, 0);
    app.handle_event(key(KeyCode::PageDown, KeyModifiers::NONE), screen);
    assert_eq!(app.state.scroll, 19);
    app.handle_event(key(KeyCode::PageUp, KeyModifiers::NONE), screen);
    assert_eq!(app.state.scroll, 0);

    // End / Home jump to bottom / top in diff view.
    app.handle_event(key(KeyCode::End, KeyModifiers::NONE), screen);
    assert!(app.state.scroll > 30);
    app.handle_event(key(KeyCode::Home, KeyModifiers::NONE), screen);
    assert_eq!(app.state.scroll, 0);

    // Active `/` search: `n`/`N` step matches, while Down/Up scroll normally without hijacking.
    app.handle_event(key(KeyCode::Char('/'), KeyModifiers::NONE), screen);
    for c in "needle".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.state.update_search_matches();
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    let after_confirm = app.state.scroll;
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    assert_eq!(app.state.scroll, after_confirm + 1);
    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE), screen);
    assert_eq!(app.state.scroll, after_confirm);
    app.handle_event(key(KeyCode::Char('n'), KeyModifiers::NONE), screen);
    assert!(app.state.scroll > 40);
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(!app.state.session.search_state.has_query());

    // File switching: `{`/`}` and Alt+Up/Down switch files; Alt+j/k and Ctrl+j/k neither switch nor scroll.
    assert_eq!(
        app.state.session.file_diffs[app.state.current_file].filename,
        "a.rs"
    );
    let scroll_before_dropped = app.state.scroll;
    for (ch, modifier) in [
        ('k', KeyModifiers::ALT),
        ('j', KeyModifiers::ALT),
        ('k', KeyModifiers::CONTROL),
        ('j', KeyModifiers::CONTROL),
    ] {
        app.handle_event(key(KeyCode::Char(ch), modifier), screen);
        assert_eq!(
            app.state.session.file_diffs[app.state.current_file].filename,
            "a.rs"
        );
        assert_eq!(app.state.scroll, scroll_before_dropped);
    }
    app.handle_event(key(KeyCode::Char('}'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.session.file_diffs[app.state.current_file].filename,
        "b.rs"
    );
    app.handle_event(key(KeyCode::Char('{'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.session.file_diffs[app.state.current_file].filename,
        "a.rs"
    );
    app.handle_event(key(KeyCode::Down, KeyModifiers::ALT), screen);
    assert_eq!(
        app.state.session.file_diffs[app.state.current_file].filename,
        "b.rs"
    );
    app.handle_event(key(KeyCode::Up, KeyModifiers::ALT), screen);
    assert_eq!(
        app.state.session.file_diffs[app.state.current_file].filename,
        "a.rs"
    );

    // Sidebar: `j` moves down, `k` moves up, `End`/`Home` jump to last/first item.
    app.handle_event(key(KeyCode::Char('1'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.sidebar_selected, 0);
    app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.sidebar_selected, 1);
    app.handle_event(key(KeyCode::Char('k'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.sidebar_selected, 0);
    app.handle_event(key(KeyCode::End, KeyModifiers::NONE), screen);
    assert_eq!(app.state.sidebar_selected, 1);
    app.handle_event(key(KeyCode::Home, KeyModifiers::NONE), screen);
    assert_eq!(app.state.sidebar_selected, 0);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end keyboard line-select scenario"
)]
fn test_keyboard_line_select_mode_cursor_range_panel_switch_and_comment() {
    use crate::diff::DiffSide;
    use crate::ui::state::LineSelectMode;

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let base = numbered_lines("line", 30);
    std::fs::write(p.join("a.rs"), &base).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    // Modify line 5, delete line 12 (Old-only row), and leave lines 15..=30 unchanged.
    let updated = base
        .replace("line 5\n", "line 5 edited\n")
        .replace("line 12\n", "");
    std::fs::write(p.join("a.rs"), updated).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    app.state.set_diff_layout(DiffLayout::Split);
    let screen = Rect::new(0, 0, 120, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    // Switch to full-file view and enter `v` line-select mode on the focused hunk (line 5).
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('v'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.line_select, Some(LineSelectMode::Cursor));
    assert_eq!(app.state.selection.side, Some(DiffSide::New));
    assert_eq!(app.state.selection.anchor.line, 4);
    assert_eq!(app.state.selection.head.line, 4);

    app.draw(&mut terminal).unwrap();
    let footer_cursor = terminal_text(&terminal);
    assert!(footer_cursor.contains("v range · tab side · i comment · esc clear"));

    // Move down to unchanged line 18 (skipping the Old-only deleted line 12 row on the New panel).
    for _ in 0..13 {
        app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    }
    assert_eq!(app.state.line_select, Some(LineSelectMode::Cursor));
    let selected_row = app.state.selection.head.line;
    assert_eq!(app.state.selection.anchor.line, selected_row);
    let selected_new_line = app.state.session.side_by_side_ref()[selected_row]
        .line_number(DiffSide::New)
        .unwrap();
    assert_eq!(selected_new_line, 18);

    // Extend range with Shift+J (`J`) across lines 18..=20 and verify footer shows `v single`.
    app.handle_event(key(KeyCode::Char('J'), KeyModifiers::SHIFT), screen);
    app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.line_select, Some(LineSelectMode::Range));
    app.draw(&mut terminal).unwrap();
    let footer_range = terminal_text(&terminal);
    assert!(footer_range.contains("v single · tab side · i comment · esc clear"));

    // Pressing `i` opens comment editor targeting unchanged lines 18..=20 on New and clears selection.
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert!(app.state.line_select.is_none());
    let editor = app.annotation_editor.as_ref().expect("editor open");
    assert_eq!(
        editor.target,
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 18,
            end_line: 20,
        }
    );
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);

    // Re-enter with `V`, toggle range with `v`, collapse back with `v`, switch to Old with `Tab`, cancel with `Esc`.
    app.handle_event(key(KeyCode::Char('V'), KeyModifiers::SHIFT), screen);
    assert_eq!(app.state.line_select, Some(LineSelectMode::Cursor));
    app.handle_event(key(KeyCode::Char('v'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.line_select, Some(LineSelectMode::Range));
    app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    let head_after_extend = app.state.selection.head.line;
    assert_ne!(app.state.selection.anchor.line, head_after_extend);
    app.handle_event(key(KeyCode::Char('v'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.line_select, Some(LineSelectMode::Cursor));
    assert_eq!(app.state.selection.anchor.line, head_after_extend);

    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    assert_eq!(app.state.selection.side, Some(DiffSide::Old));
    app.handle_event(key(KeyCode::Char('l'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.selection.side, Some(DiffSide::New));
    app.handle_event(key(KeyCode::Char('h'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.selection.side, Some(DiffSide::Old));

    // Hiding the selected panel clears selection cleanly.
    app.handle_event(key(KeyCode::Char('-'), KeyModifiers::NONE), screen);
    assert!(app.state.line_select.is_none());
    assert!(!app.state.selection.is_active());
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);

    // In hunks-only view with a folded separator between two hunks, `j` skips the separator row.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('v'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.line_select, Some(LineSelectMode::Cursor));
    let mut visited_rows = Vec::new();
    for _ in 0..25 {
        let row = app.state.selection.head.line;
        assert_eq!(app.state.session.side_by_side_ref()[row].hidden_lines, 0);
        assert!(app.state.session.side_by_side_ref()[row]
            .line_number(DiffSide::New)
            .is_some());
        visited_rows.push(row);
        app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    }
    assert!(visited_rows.len() > 2);

    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.state.line_select.is_none());
    assert!(!app.state.selection.is_active());

    // With a file-level thread reducing available viewport rows, stepping down in `v` mode keeps the selected line on screen.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.state.add_thread(
        "a.rs".to_string(),
        AnnotationTarget::File,
        "top note 1\ntop note 2\ntop note 3".to_string(),
    );
    app.state.scroll = 0;
    app.handle_event(key(KeyCode::Char('v'), KeyModifiers::NONE), screen);
    for _ in 0..16 {
        app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    }
    let cursor_row = app.state.selection.head.line;
    let cursor_text = app.state.session.side_by_side_ref()[cursor_row]
        .new_line
        .as_ref()
        .unwrap()
        .1
        .clone();
    app.draw(&mut terminal).unwrap();
    let with_overlay = terminal_text(&terminal);
    assert!(
        with_overlay.contains(&cursor_text),
        "expected selected line {cursor_text:?} visible below file overlay"
    );
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
}

#[test]
fn test_help_modal_opens_on_context_tab_and_switches_categories() {
    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let screen = Rect::new(0, 0, 120, 30);

    let active_tab_title = |app: &App<'_>| -> &'static str {
        match &app.active_modal {
            Some(Modal {
                content:
                    ModalContent::KeyBindings {
                        sections,
                        active_tab,
                        ..
                    },
            }) => sections[*active_tab].title,
            _ => panic!("expected keybindings modal"),
        }
    };

    // From DiffView: `?` opens on Diff tab.
    app.handle_event(key(KeyCode::Char('?'), KeyModifiers::NONE), screen);
    assert_eq!(active_tab_title(&app), "Diff");

    // Tab / BackTab / 1-5 / l switch categories; `?` closes.
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    assert_eq!(active_tab_title(&app), "Sidebar");
    app.handle_event(key(KeyCode::BackTab, KeyModifiers::SHIFT), screen);
    assert_eq!(active_tab_title(&app), "Diff");
    app.handle_event(key(KeyCode::Char('5'), KeyModifiers::NONE), screen);
    assert_eq!(active_tab_title(&app), "Threads");
    app.handle_event(key(KeyCode::Char('l'), KeyModifiers::NONE), screen);
    assert_eq!(active_tab_title(&app), "General");
    app.handle_event(key(KeyCode::Char('?'), KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());

    // From Sidebar: `?` opens on Sidebar tab.
    app.handle_event(key(KeyCode::Char('1'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('?'), KeyModifiers::NONE), screen);
    assert_eq!(active_tab_title(&app), "Sidebar");
}

#[test]
fn test_threads_inbox_unread_lifecycle_live_updates_and_thread_view_switching() {
    use crate::review::{Comment, CommentState, ReviewStore, ReviewTarget};

    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let state_dir = TempDir::new().unwrap();
    let store = ReviewStore::in_state_dir(
        state_dir.path(),
        backend.repository_common_dir(),
        ReviewTarget::branch("main"),
    );
    app.state.open_review_store(store.clone(), Some(&backend));
    let screen = Rect::new(0, 0, 110, 28);
    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();

    let (t1, _) = app.state.add_thread_with_state(
        "a.rs".into(),
        AnnotationTarget::File,
        "First question".into(),
        CommentState::Sent,
    );
    let (t2, _) = app.state.add_thread_with_state(
        "a.rs".into(),
        AnnotationTarget::LineRange {
            side: crate::diff::DiffSide::New,
            start_line: 5,
            end_line: 5,
        },
        "Second question".into(),
        CommentState::Sent,
    );

    let add_reply = |thread_id: &str, body: &str, author: &str, ts: u64| {
        store
            .update(None, |review| {
                let mut reply = Comment::agent(body.into(), author.into());
                reply.created_at = ts;
                review
                    .threads
                    .iter_mut()
                    .find(|t| t.id == thread_id)
                    .unwrap()
                    .add_agent_reply(reply);
            })
            .unwrap();
    };
    add_reply(&t1, "Reply one", "pi", 2_000_000_000);
    add_reply(&t2, "Reply two", "agy", 2_000_000_100);
    app.poll_background_updates();
    assert_eq!(app.state.session.unread_thread_count(), 2);

    app.draw(&mut terminal).unwrap();
    assert!(terminal_text(&terminal).contains("· 2 unread"));

    app.handle_event(key(KeyCode::Char('I'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    let inbox = terminal_text(&terminal);
    assert!(inbox.contains("Open (2)"));
    assert!(inbox.contains("Unread (2)"));
    assert!(inbox.contains("Second question"));
    assert!(inbox.contains("agy: Reply two"));

    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(matches!(
        &app.active_modal,
        Some(Modal { content: ModalContent::ThreadView(view) }) if view.thread_id == t2
    ));
    assert_eq!(app.state.session.unread_thread_count(), 1);

    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert!(matches!(
        &app.active_modal,
        Some(Modal { content: ModalContent::ThreadView(view) }) if view.thread_id == t1
    ));
    assert_eq!(app.state.session.unread_thread_count(), 0);

    add_reply(&t1, "Follow-up", "claude", 2_000_000_200);
    app.poll_background_updates();
    assert_eq!(app.state.session.unread_thread_count(), 0);

    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(matches!(
        &app.active_modal,
        Some(Modal { content: ModalContent::Annotations(list) })
            if list.active_tab == views::ThreadsTab::Open
                && list.selected_id.as_deref() == Some(t1.as_str())
    ));
    app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.session.unread_thread_count(), 1);
    app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.session.unread_thread_count(), 0);
}

#[test]
fn test_thread_view_from_unread_tab_switches_only_within_unread_batch() {
    use crate::review::{Comment, CommentState, ReviewStore, ReviewTarget};

    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let state_dir = TempDir::new().unwrap();
    let store = ReviewStore::in_state_dir(
        state_dir.path(),
        backend.repository_common_dir(),
        ReviewTarget::branch("main"),
    );
    app.state.open_review_store(store.clone(), Some(&backend));
    let screen = Rect::new(0, 0, 110, 28);

    let (read_thread, _) = app.state.add_thread_with_state(
        "a.rs".into(),
        AnnotationTarget::File,
        "Already read".into(),
        CommentState::Sent,
    );
    let (unread_a, _) = app.state.add_thread_with_state(
        "a.rs".into(),
        AnnotationTarget::File,
        "Unread A".into(),
        CommentState::Sent,
    );
    let (unread_b, _) = app.state.add_thread_with_state(
        "a.rs".into(),
        AnnotationTarget::File,
        "Unread B".into(),
        CommentState::Sent,
    );

    let add_reply = |thread_id: &str, body: &str, ts: u64| {
        store
            .update(None, |review| {
                let mut reply = Comment::agent(body.into(), "pi".into());
                reply.created_at = ts;
                review
                    .threads
                    .iter_mut()
                    .find(|t| t.id == thread_id)
                    .unwrap()
                    .add_agent_reply(reply);
            })
            .unwrap();
    };
    add_reply(&unread_a, "reply a", 2_000_000_000);
    add_reply(&unread_b, "reply b", 2_000_000_100);
    app.poll_background_updates();

    let open_id = |app: &App<'_>| match &app.active_modal {
        Some(Modal {
            content: ModalContent::ThreadView(view),
        }) => view.thread_id.clone(),
        _ => panic!("expected ThreadView"),
    };

    // Open `I` -> switch to Unread tab (`2`) -> Enter opens `unread_b` (newest unread).
    app.handle_event(key(KeyCode::Char('I'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('2'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert_eq!(open_id(&app), unread_b);

    // `]` advances to `unread_a`, skipping `read_thread`; `[` steps back to `unread_b`.
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(open_id(&app), unread_a);
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(open_id(&app), unread_b);
    app.handle_event(key(KeyCode::Char('['), KeyModifiers::NONE), screen);
    assert_eq!(open_id(&app), unread_a);
    assert_ne!(open_id(&app), read_thread);

    // A new reply arriving on `read_thread` mid-session joins the unread batch automatically.
    add_reply(&read_thread, "fresh reply", 2_000_000_200);
    app.poll_background_updates();
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(open_id(&app), read_thread);
    assert_eq!(app.state.session.unread_thread_count(), 0);

    // Resolving one of two remaining open threads still allows `]` to advance to the last one.
    app.handle_event(key(KeyCode::Char('x'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(open_id(&app), unread_b);
    app.handle_event(key(KeyCode::Char('x'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(open_id(&app), unread_a);
}

#[test]
fn test_hunk_and_search_navigation_scroll_past_annotations() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init", "-b", "main"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let base = numbered_lines("line", 50);
    std::fs::write(p.join("a.rs"), &base).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    let updated = base
        .replace("line 3\n", "first_hunk_change\n")
        .replace("line 18\n", "second_hunk_target\n");
    std::fs::write(p.join("a.rs"), updated).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    let screen = Rect::new(0, 0, 120, 32); // viewport_height = 29
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    // Full-file view so row indices match line numbers: without annotations, line 18 fits at scroll 0.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.state.scroll = 0;

    // Add a file-level annotation and an inline annotation on line 3 (20 visual rows total),
    // pushing line 18 (row 17) completely off the bottom of the 29-row viewport at scroll 0.
    let tall_note = "detailed comment\n".repeat(12);
    app.state
        .add_thread("a.rs".into(), AnnotationTarget::File, tall_note.clone());
    app.state.add_thread(
        "a.rs".into(),
        AnnotationTarget::LineRange {
            side: crate::diff::DiffSide::New,
            start_line: 3,
            end_line: 3,
        },
        tall_note,
    );

    app.draw(&mut terminal).unwrap();
    assert!(
        !terminal_text(&terminal).contains("second_hunk_target"),
        "annotations should push second hunk off-screen at scroll 0"
    );

    // Stepping with `]` lands on the second hunk (after stepping past the inline thread) and scrolls it into view.
    while app.state.focused_hunk() != Some(1) {
        app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    }
    assert!(app.state.scroll > 0);
    app.draw(&mut terminal).unwrap();
    assert!(
        terminal_text(&terminal).contains("second_hunk_target"),
        "second hunk must be scrolled onto screen despite annotations"
    );

    // Search with `/` + `Enter` from scroll 0 (without pre-refreshing matches) scrolls match onto screen.
    app.state.scroll = 0;
    app.handle_event(key(KeyCode::Char('/'), KeyModifiers::NONE), screen);
    for c in "second_hunk_target".chars() {
        app.handle_event(key(KeyCode::Char(c), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.state.scroll > 0);
    app.draw(&mut terminal).unwrap();
    assert!(
        terminal_text(&terminal).contains("second_hunk_target"),
        "`/` + Enter must scroll match onto screen despite annotations"
    );

    // `n` stepping from scroll 0 to a match displaced by annotations also scrolls it onto screen.
    app.state.scroll = 0;
    app.handle_event(key(KeyCode::Char('n'), KeyModifiers::NONE), screen);
    assert!(app.state.scroll > 0);
    app.draw(&mut terminal).unwrap();
    assert!(
        terminal_text(&terminal).contains("second_hunk_target"),
        "`n` must scroll match onto screen despite annotations"
    );
}

#[test]
fn test_program_status_tracks_unread_replies_and_clears_on_restore() {
    use crate::review::{Comment, CommentState, ReviewStore, ReviewTarget};

    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let state_dir = TempDir::new().unwrap();
    let store = ReviewStore::in_state_dir(
        state_dir.path(),
        backend.repository_common_dir(),
        ReviewTarget::branch("main"),
    );
    app.state.open_review_store(store.clone(), Some(&backend));
    let screen = Rect::new(0, 0, 110, 28);

    let (thread_id, _) = app.state.add_thread_with_state(
        "a.rs".into(),
        AnnotationTarget::File,
        "Check this".into(),
        CommentState::Sent,
    );

    let mut tracker = ProgramStatusTracker::new();
    let mut tty = Vec::new();

    // Starts idle with no unread replies.
    tracker.sync(&mut tty, app.program_status()).unwrap();
    assert_eq!(tty, b"\x1b]7501;state=idle:id=lumiere:app=lumiere\x1b\\");

    // Agent reply persisted out-of-band flips status to done after background reload.
    let add_reply = |body: &str| {
        store
            .update(None, |review| {
                review
                    .threads
                    .iter_mut()
                    .find(|t| t.id == thread_id)
                    .unwrap()
                    .add_agent_reply(Comment::agent(body.into(), "pi".into()));
            })
            .unwrap();
    };
    add_reply("Looks good");
    app.poll_background_updates();
    tty.clear();
    tracker.sync(&mut tty, app.program_status()).unwrap();
    assert_eq!(
        tty,
        b"\x1b]7501;state=done:id=lumiere:app=lumiere:msg=MSB1bnJlYWQgcmVwbHk=\x1b\\"
    );

    // Opening the thread via `I` -> Enter marks it read and transitions back to idle.
    app.handle_event(key(KeyCode::Char('I'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    tty.clear();
    tracker.sync(&mut tty, app.program_status()).unwrap();
    assert_eq!(tty, b"\x1b]7501;state=idle:id=lumiere:app=lumiere\x1b\\");

    // A follow-up reply while the ThreadView modal is open stays idle (auto-read).
    add_reply("Follow-up note");
    app.poll_background_updates();
    tty.clear();
    tracker.sync(&mut tty, app.program_status()).unwrap();
    assert!(tty.is_empty());

    // Terminal restoration ends any active synchronized update before emitting scoped OSC 7501 clear.
    let mut restored = Vec::new();
    restore_writer(&mut restored);
    let end_sync = b"\x1b[?2026l";
    let osc_clear = b"\x1b]7501;state=clear:id=lumiere\x1b\\";
    let end_sync_pos = restored
        .windows(end_sync.len())
        .position(|window| window == end_sync)
        .expect("expected EndSynchronizedUpdate during terminal restore");
    let osc_clear_pos = restored
        .windows(osc_clear.len())
        .position(|window| window == osc_clear)
        .expect("expected scoped OSC 7501 clear sequence during terminal restore");
    assert!(
        end_sync_pos < osc_clear_pos,
        "EndSynchronizedUpdate must precede OSC 7501 clear on restore"
    );
}

#[test]
fn test_draw_synchronized_brackets_frames_and_closes_on_error() {
    use ratatui::{TerminalOptions, Viewport};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct SharedWriter(Rc<RefCell<Vec<u8>>>);
    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let writer = SharedWriter::default();
    let options = TerminalOptions {
        viewport: Viewport::Fixed(Rect::new(0, 0, 20, 4)),
    };
    let mut terminal =
        Terminal::with_options(CrosstermBackend::new(writer.clone()), options).unwrap();

    draw_synchronized(&mut terminal, |term| {
        term.draw(|frame| {
            frame.render_widget(ratatui::widgets::Paragraph::new("hello"), frame.area());
        })?;
        Ok(())
    })
    .unwrap();

    {
        let output = writer.0.borrow();
        assert!(
            output.starts_with(b"\x1b[?2026h"),
            "expected BeginSynchronizedUpdate prefix, got {:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            output.ends_with(b"\x1b[?2026l"),
            "expected EndSynchronizedUpdate suffix, got {:?}",
            String::from_utf8_lossy(&output)
        );
        assert!(
            output.windows(b"hello".len()).any(|w| w == b"hello"),
            "expected rendered frame content inside synchronized update"
        );
    }

    writer.0.borrow_mut().clear();
    let err = draw_synchronized(&mut terminal, |_term| {
        Err(io::Error::other("simulated draw failure"))
    })
    .unwrap_err();
    assert_eq!(err.to_string(), "simulated draw failure");
    assert_eq!(writer.0.borrow().as_slice(), b"\x1b[?2026h\x1b[?2026l");
}

fn type_text(app: &mut App<'_>, text: &str, screen: Rect) {
    for ch in text.chars() {
        app.handle_event(key(KeyCode::Char(ch), KeyModifiers::NONE), screen);
    }
}

fn init_feature_branch_repo() -> (TempDir, GitBackend) {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    let mut init_opts = git2::RepositoryInitOptions::new();
    init_opts.initial_head("main").unwrap();
    git2::Repository::init_opts(p, &init_opts).unwrap();
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    std::fs::write(p.join("base.rs"), "fn base() {}\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "base"]);

    git(p, &["checkout", "-b", "feat/compare"]);
    std::fs::write(p.join("c1.rs"), "fn one() {}\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "first feature commit"]);

    std::fs::write(p.join("c2.rs"), "fn two() {}\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "second feature commit"]);

    let backend = GitBackend::new(p).unwrap();
    (dir, backend)
}

fn sorted_filenames(app: &App<'_>) -> Vec<String> {
    let mut names: Vec<String> = app
        .state
        .session
        .file_diffs
        .iter()
        .map(|d| d.filename.clone())
        .collect();
    names.sort();
    names
}

#[test]
fn test_compare_modal_switches_branches_and_handles_custom_range_errors() {
    let (_dir, backend) = init_feature_branch_repo();
    let screen = Rect::new(0, 0, 110, 30);
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    let mut app = open_session(&backend);
    assert!(app.state.session.file_diffs.is_empty());

    app.draw(&mut terminal).unwrap();
    assert!(terminal_text(&terminal).contains("Press C to compare branches or commits."));

    // Open Compare modal with `C` from empty working tree and pick `main`.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    let modal_text = terminal_text(&terminal);
    assert!(modal_text.contains("Working tree"));
    assert!(modal_text.contains("main"));

    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert_eq!(
        app.state.session.diff_reference().as_deref(),
        Some("main...-")
    );
    assert_eq!(sorted_filenames(&app), vec!["c1.rs", "c2.rs"]);

    // Invalid custom range keeps modal open with inline error, then valid custom range succeeds.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    type_text(&mut app, "missing_ref..HEAD", screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_some());
    assert_eq!(
        app.state.session.diff_reference().as_deref(),
        Some("main...-")
    );
    app.draw(&mut terminal).unwrap();
    assert!(terminal_text(&terminal).contains("invalid reference"));

    for _ in 0.."missing_ref..HEAD".len() {
        app.handle_event(key(KeyCode::Backspace, KeyModifiers::NONE), screen);
    }
    type_text(&mut app, "HEAD~1..HEAD", screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert_eq!(
        app.state.session.diff_reference().as_deref(),
        Some("HEAD~1..HEAD")
    );
    assert_eq!(sorted_filenames(&app), vec!["c2.rs"]);
}

#[test]
fn test_compare_modal_commits_tab_enters_and_exits_stacked_mode() {
    let (dir, backend) = init_feature_branch_repo();
    std::fs::write(dir.path().join("wip.rs"), "fn wip() {}\n").unwrap();

    let screen = Rect::new(0, 0, 110, 30);
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    let mut app = open_session(&backend);
    app.apply_compare_reference(Some(CommitReference::MergeBaseToWorkingTree {
        from: Some("main".to_string()),
    }))
    .unwrap();

    // Open `C` -> `Tab` to `Commits` tab: 2 commits + trailing working tree.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    let commits_text = terminal_text(&terminal);
    assert!(commits_text.contains("Commits (3)"));
    assert!(commits_text.contains("All changes"));
    assert!(commits_text.contains("first feature commit"));
    assert!(commits_text.contains("Uncommitted changes"));

    // Select first commit (`Down`, `Enter`) -> enters stacked mode at 1/3.
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert!(app.state.session.is_stacked());
    assert_eq!(app.state.session.stacked().map(|s| s.index), Some(0));
    assert_eq!(sorted_filenames(&app), vec!["c1.rs"]);

    // Step twice with `ctrl+l` to reach the trailing working tree entry (3/3).
    app.handle_event(key(KeyCode::Char('l'), KeyModifiers::CONTROL), screen);
    assert_eq!(app.state.session.stacked().map(|s| s.index), Some(1));
    assert_eq!(sorted_filenames(&app), vec!["c2.rs"]);

    app.handle_event(key(KeyCode::Char('l'), KeyModifiers::CONTROL), screen);
    assert_eq!(app.state.session.stacked().map(|s| s.index), Some(2));
    assert!(app
        .state
        .session
        .current_stacked_entry()
        .is_some_and(StackedEntry::is_working_tree));
    assert_eq!(sorted_filenames(&app), vec!["wip.rs"]);

    // Opening `C` while stacked defaults to `Commits` tab; `g` + `Enter` returns to `All changes`
    // (on the `Compare` tab, `g` would type into the filter box instead of jumping to row 0).
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('g'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(!app.state.session.is_stacked());
    assert_eq!(sorted_filenames(&app), vec!["c1.rs", "c2.rs", "wip.rs"]);
}

#[test]
fn test_compare_preserves_threads_on_same_target_and_isolates_other_targets() {
    use crate::review::{ReviewStore, ReviewTarget};

    let (_dir, backend) = init_feature_branch_repo();
    let state_dir = TempDir::new().unwrap();
    let mut app = open_session(&backend);
    let feat_store = ReviewStore::in_state_dir(
        state_dir.path(),
        backend.repository_common_dir(),
        ReviewTarget::branch("feat/compare"),
    );
    app.state.open_review_store(feat_store, Some(&backend));
    app.state.add_thread(
        "c1.rs".to_string(),
        AnnotationTarget::File,
        "keep this thread".to_string(),
    );

    // Switching Working tree -> `main...-` keeps the same review target (`branch:feat/compare`).
    app.apply_compare_reference(Some(CommitReference::MergeBaseToWorkingTree {
        from: Some("main".to_string()),
    }))
    .unwrap();
    assert_eq!(app.state.session.threads.len(), 1);
    assert_eq!(
        app.state.session.threads[0].comments[0].body,
        "keep this thread"
    );

    // Switching to another target (`main`) detaches `feat/compare`'s threads cleanly.
    app.apply_compare_reference(Some(CommitReference::Single("main".to_string())))
        .unwrap();
    assert_eq!(
        app.state.session.review_target(),
        Some(&ReviewTarget::branch("main"))
    );
    assert!(app.state.session.threads.is_empty());
}

#[test]
fn test_compare_filter_ranks_exact_branch_supports_triple_dot_and_does_not_hijack_head() {
    let (dir, _backend) = init_feature_branch_repo();
    let repo = git2::Repository::open(dir.path()).unwrap();
    let main_oid = repo.revparse_single("main").unwrap().id();
    repo.reference("refs/remotes/origin/main", main_oid, true, "remote main")
        .unwrap();
    repo.reference_symbolic(
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
        true,
        "origin HEAD",
    )
    .unwrap();
    drop(repo);

    let backend = GitBackend::new(dir.path()).unwrap();
    let screen = Rect::new(0, 0, 110, 30);
    let mut app = open_session(&backend);

    // Exact `main` ranks ahead of `origin/main`.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    type_text(&mut app, "main", screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert_eq!(
        app.state.session.diff_reference().as_deref(),
        Some("main...-")
    );

    // Canonical `<branch>...-` query matches its preset and submits on Enter.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    type_text(&mut app, "origin/main...-", screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert_eq!(
        app.state.session.diff_reference().as_deref(),
        Some("origin/main...-")
    );

    // Typing `HEAD` applies single commit `HEAD`, not `Working tree`.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    type_text(&mut app, "HEAD", screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert_eq!(app.state.session.diff_reference().as_deref(), Some("HEAD"));
}

#[test]
fn test_commits_tab_renders_stale_entry_error_and_stacked_reload_switches_review_target() {
    use crate::review::ReviewTarget;

    let (dir, backend) = init_feature_branch_repo();
    let wip_path = dir.path().join("wip.rs");
    std::fs::write(&wip_path, "fn wip() {}\n").unwrap();

    let screen = Rect::new(0, 0, 110, 30);
    let mut terminal = Terminal::new(TestBackend::new(110, 30)).unwrap();
    let mut app = open_session(&backend);
    app.apply_compare_reference(Some(CommitReference::MergeBaseToWorkingTree {
        from: Some("main".to_string()),
    }))
    .unwrap();

    // Open `Commits` tab with dirty working tree, remove the file externally, then select stale `workdir`.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    std::fs::remove_file(&wip_path).unwrap();
    app.handle_event(key(KeyCode::Char('G'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_some());
    app.draw(&mut terminal).unwrap();
    assert!(terminal_text(&terminal).contains("commit is no longer in the active range"));

    // Select commit 1 (`g` -> `j` -> `Enter`) to enter stacked mode, then switch branch and reload.
    app.handle_event(key(KeyCode::Char('g'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.state.session.is_stacked());
    assert_eq!(
        app.state.session.review_target(),
        Some(&ReviewTarget::branch("feat/compare"))
    );

    git(dir.path(), &["checkout", "-b", "feat/switched"]);
    app.handle_event(key(KeyCode::Char('r'), KeyModifiers::NONE), screen);
    app.poll_background_updates();
    assert_eq!(
        app.state.session.review_target(),
        Some(&ReviewTarget::branch("feat/switched"))
    );
}

#[test]
fn test_compare_key_in_pr_mode_opens_compare_modal_and_switching_clears_pr() {
    let (_dir, backend) = init_feature_branch_repo();
    let base_oid = backend.resolve_ref("main").unwrap();
    let head_oid = backend.resolve_ref("feat/compare").unwrap();
    let pr_info = PrInfo {
        number: 42,
        node_id: "PR_42".to_string(),
        repo_owner: "owner".to_string(),
        repo_name: "repo".to_string(),
        base_ref: "main".to_string(),
        head_ref: "feat/compare".to_string(),
        base_oid,
        head_oid,
        base_repo_owner: "owner".to_string(),
        head_repo_owner: Some("owner".to_string()),
    };
    let query = DiffQuery {
        reference: Some(pr_info.commit_reference()),
        file_filter: None,
    };
    let mut app = open_session(&backend);
    app.state.session.source = ReviewSource::pr(query, None, pr_info);
    app.reload_diff(None, false);

    assert_eq!(
        app.state.session.review_target(),
        Some(&crate::review::ReviewTarget::Pr {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            number: 42,
        })
    );

    app.handle_event(
        key(KeyCode::Char('C'), KeyModifiers::NONE),
        Rect::new(0, 0, 100, 24),
    );
    assert!(app.active_modal.is_some());

    // Confirming the default active PR preset in Compare keeps PR mode and ReviewTarget::Pr.
    app.handle_event(
        key(KeyCode::Enter, KeyModifiers::NONE),
        Rect::new(0, 0, 100, 24),
    );
    assert!(app.active_modal.is_none());
    assert!(app.state.session.is_pr());
    assert_eq!(
        app.state.session.review_target(),
        Some(&crate::review::ReviewTarget::Pr {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            number: 42,
        })
    );

    // Stepping into a stacked PR commit keeps PR mode and ReviewTarget::Pr.
    app.apply_commit_selection(Some(0)).unwrap();
    assert!(app.state.session.is_pr());
    assert!(app.state.session.is_stacked());
    assert_eq!(
        app.state.session.review_target(),
        Some(&crate::review::ReviewTarget::Pr {
            owner: "owner".to_string(),
            repo: "repo".to_string(),
            number: 42,
        })
    );

    // Switching to working tree exits PR mode and switches review target to the current branch.
    app.apply_compare_reference(None).unwrap();
    assert!(!app.state.session.is_pr());
    assert_eq!(
        app.state.session.review_target(),
        Some(&crate::review::ReviewTarget::branch("feat/compare"))
    );
}

#[test]
fn test_custom_toml_config_applies_settings_keybindings_and_branches_tab() {
    let (_dir, backend) = init_feature_branch_repo();
    let core = CoreConfig::parse_toml(
        r#"
sidebar = false

[diff]
hunk_context = 1
scroll_lines = 5

[annotations]
max_anchor_preview_lines = 2

[keys]
compare = "B"
toggle_sidebar = ""
"#,
    )
    .expect("valid config");
    let tui = TuiConfig::from_core(&core, false).expect("valid tui config");

    let options = UiLaunchOptions {
        show_sidebar: core.sidebar,
        diff_settings: core.diff_settings(None),
        ui_settings: tui.ui_settings,
        ..UiLaunchOptions::default()
    };
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &backend);
    let source = ReviewSource::vcs(options.query.clone(), None);
    let mut app =
        App::new(options, source, file_diffs, diff_source, &backend, None).with_keymap(tui.keymap);
    assert!(!app.state.show_sidebar);

    let screen = Rect::new(0, 0, 100, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    app.draw(&mut terminal).unwrap();
    assert!(terminal_text(&terminal).contains("Press B to compare branches or commits."));

    // Default `C` is unbound now; custom `B` opens Compare modal with the `Branches` tab.
    app.handle_event(key(KeyCode::Char('C'), KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());

    app.handle_event(key(KeyCode::Char('B'), KeyModifiers::SHIFT), screen);
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Compare(_)
        })
    ));
    app.draw(&mut terminal).unwrap();
    let compare_screen = terminal_text(&terminal);
    assert!(compare_screen.contains(" Branches "));
    assert!(!compare_screen.contains(" Compare  Commits"));

    // Dismiss Compare, open `?` help modal, switch to General tab (1), and verify custom & unbound keys.
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('?'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('1'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    let help_screen = terminal_text(&terminal);
    assert!(help_screen.contains("B   Compare branches / commits"));
    assert!(help_screen.contains("(unbound)   Toggle sidebar"));
}

#[test]
fn test_diff_settings_hunk_context_scroll_lines_and_anchor_preview_cap() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    let old = numbered_lines("row", 40);
    let new = old.replace("row 20\n", "row 20 changed\n");
    std::fs::write(p.join("big.txt"), &old).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    std::fs::write(p.join("big.txt"), &new).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let core = CoreConfig::parse_toml(
        r#"
[diff]
view = "full"
hunk_context = 1
scroll_lines = 5

[annotations]
max_anchor_preview_lines = 2
"#,
    )
    .expect("valid config");
    let tui = TuiConfig::from_core(&core, false).expect("valid tui config");

    let options = UiLaunchOptions {
        diff_settings: core.diff_settings(None),
        ui_settings: tui.ui_settings,
        ..UiLaunchOptions::default()
    };
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &backend);
    let source = ReviewSource::vcs(options.query.clone(), None);
    let mut app = App::new(options, source, file_diffs, diff_source, &backend, None);
    let screen = Rect::new(0, 0, 100, 20);

    // Mouse wheel scrolls by configured `scroll_lines = 5`.
    app.state.scroll = 0;
    app.handle_event(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 50,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }),
        screen,
    );
    assert_eq!(app.state.scroll, 5);

    // Switching to hunks-only folds with `hunk_context = 1`: 1 context row above + 1 changed + 1 below + 2 separators = 5 rows.
    app.state.set_hunks_only(true, 17);
    assert_eq!(app.state.session.side_by_side_ref().len(), 5);

    // Thread modal respects `max_anchor_preview_lines = 2`.
    let (thread_id, _) = app.state.add_thread(
        "big.txt".to_string(),
        AnnotationTarget::LineRange {
            side: crate::diff::DiffSide::New,
            start_line: 1,
            end_line: 5,
        },
        "note".to_string(),
    );
    let thread = app.state.session.thread_by_id(&thread_id).unwrap().clone();
    let mut modal = Modal::thread_view(
        thread_id.clone(),
        app.state.session.diff_settings.tab_width,
        &app.state.ui_settings,
        None,
    );
    let mut terminal = Terminal::new(TestBackend::new(90, 20)).unwrap();
    terminal
        .draw(|frame| modal.render(frame, &[], std::slice::from_ref(&thread), None))
        .unwrap();
    let text = terminal_text(&terminal);
    assert!(text.contains("row 1"));
    assert!(text.contains("row 2"));
    assert!(!text.contains("row 3"));
    assert!(text.contains("⋯ 3 more anchored lines"));

    // `max_anchor_preview_lines = 0` hides the anchored snippet entirely.
    app.state.ui_settings.max_anchor_preview_lines = 0;
    let mut hidden_anchor_modal = Modal::thread_view(
        thread_id,
        app.state.session.diff_settings.tab_width,
        &app.state.ui_settings,
        None,
    );
    terminal
        .draw(|frame| hidden_anchor_modal.render(frame, &[], std::slice::from_ref(&thread), None))
        .unwrap();
    let hidden_text = terminal_text(&terminal);
    assert!(!hidden_text.contains("row 1"));
    assert!(!hidden_text.contains("more anchored"));
    assert!(hidden_text.contains("note"));
}

fn init_wrap_repo() -> (TempDir, GitBackend) {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    let old = "alpha beta superlongwordthatwrapsbeforeitfits\nshort_second\nthird_line\n";
    let new = "alpha beta superlongwordthatwrapsbeforeitfits\nshort_second_new\nthird_line\n";
    std::fs::write(p.join("wrap.rs"), old).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    std::fs::write(p.join("wrap.rs"), new).unwrap();
    let backend = GitBackend::new(p).unwrap();
    (dir, backend)
}

#[test]
fn test_wrapped_mouse_hit_testing_and_shared_overlay_cache() {
    use crate::diff::{DiffFullscreen, DiffSide};
    use crate::ui::coordinates::{SelectionMode, VisualRow};
    use crate::ui::views::DiffPaneGeometry;

    let (dir, backend) = init_wrap_repo();
    let p = dir.path();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    app.state.set_diff_layout(DiffLayout::Split);
    app.state.show_sidebar = false;
    app.state.ui_settings.wrap = true;
    app.state.session.diff_settings.hunks_only = false;
    app.state.session.invalidate_cache();
    app.state.ensure_cache();
    app.state.scroll = 0;
    app.state.add_thread(
        "wrap.rs".to_string(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 1,
            end_line: 1,
        },
        "inline **markdown** note".to_string(),
    );

    let screen = Rect::new(0, 0, 70, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    let geom = DiffPaneGeometry::calculate(
        screen,
        false,
        false,
        None,
        DiffFullscreen::None,
        DiffLayout::Split,
    );
    let new_inner = geom.panel_inner_rect(DiffSide::New).unwrap();
    let new_code_x = new_inner.x + geom.panel_prefix_width(DiffSide::New) + 2;

    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(app.overlay_cache.render_count(), 1);
    app.draw(&mut terminal).unwrap();
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.overlay_cache.render_count(), 1);

    let top_y = app.hit_map.diff_content_top_y;
    let line0_rows: Vec<usize> = app
        .hit_map
        .visual_rows
        .iter()
        .enumerate()
        .filter_map(|(v, r)| matches!(r, VisualRow::Diff { line_idx: 0, .. }).then_some(v))
        .collect();
    let line1_visual = app
        .hit_map
        .visual_rows
        .iter()
        .position(|r| matches!(r, VisualRow::Diff { line_idx: 1, .. }))
        .unwrap();
    assert!(line0_rows.len() >= 2 && line1_visual > line0_rows.len());

    let send_mouse = |app: &mut App<'_>, kind, column, row| {
        let ev = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_event(Event::Mouse(ev), screen);
    };
    let (down, drag, up) = (
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    );

    // Trailing blank cells on word-wrapped row 0 clamp to row 0's end ("alpha beta"), not row 1.
    let row0_right_x = new_inner.x + new_inner.width - 1;
    send_mouse(&mut app, down, new_code_x, top_y);
    send_mouse(&mut app, drag, row0_right_x, top_y);
    send_mouse(&mut app, up, row0_right_x, top_y);
    let (start, end) = app.state.selection.normalized_range();
    assert_eq!(
        (start.line, start.column, end.line, end.column),
        (0, 2, 0, 10)
    );

    send_mouse(&mut app, down, new_code_x, top_y + line0_rows[1] as u16);
    assert_eq!(app.state.selection.side, Some(DiffSide::New));
    assert_eq!(app.state.selection.mode, SelectionMode::Character);
    assert_eq!(app.state.selection.anchor.line, 0);
    assert!(app.state.selection.anchor.column > 0);

    let ann_y = app.hit_map.annotation_rects[0].area.y;
    let line1_y = top_y + line1_visual as u16;
    send_mouse(&mut app, drag, new_code_x, ann_y);
    assert_eq!(app.state.selection.head.line, 0);
    assert_eq!(app.state.selection.head.column, usize::MAX);
    send_mouse(&mut app, drag, new_code_x, line1_y);
    assert_eq!(app.state.selection.head.line, 1);
    send_mouse(&mut app, up, new_code_x, line1_y);

    send_mouse(&mut app, down, new_inner.x, line1_y);
    assert_eq!(app.state.selection.mode, SelectionMode::Line);
    assert_eq!(app.state.selection.anchor.line, 1);

    let shared_border_x = geom.old.unwrap().x + geom.old.unwrap().width - 1;
    send_mouse(&mut app, down, shared_border_x, top_y);
    assert!(!app.state.selection.is_active());
}

#[test]
fn test_tui_config_validates_theme_and_keybindings() {
    let valid_core = CoreConfig::parse_toml(
        r#"
theme = "nord"

[diff]
wrap = false
sticky_context = false
sticky_context_max_lines = 8
scroll_lines = 6

[annotations]
max_inline_rows = 16
max_anchor_preview_lines = 4

[keys]
compare = "B"
next_file = ["}", "alt+down"]
"#,
    )
    .expect("valid core config");
    let tui = TuiConfig::from_core(&valid_core, true).expect("valid tui config");
    assert!(tui.ui_settings.wrap);
    assert!(!tui.ui_settings.context.enabled);
    assert_eq!(tui.ui_settings.context.max_lines, 8);
    assert_eq!(tui.ui_settings.scroll_lines, 6);
    assert_eq!(tui.ui_settings.max_inline_thread_rows, 16);
    assert_eq!(tui.ui_settings.max_anchor_preview_lines, 4);
    let mut pending = None;
    assert_eq!(
        tui.keymap.resolve(
            &mut pending,
            KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT)
        ),
        Some(Action::Compare)
    );

    for bad in [
        "theme = \"nonexistent\"",
        "[keys]\nnonexistent_action = \"x\"",
        "[keys]\ncompare = \"not-a-key\"",
        "[keys]\ntoggle_viewed = \" \"",
        "[keys]\ncompare = \"b\"\nrefresh = \"b\"",
    ] {
        let core = CoreConfig::parse_toml(bad).expect("core parses raw keys/theme");
        assert!(
            matches!(
                TuiConfig::from_core(&core, false),
                Err(LumiereError::InvalidConfiguration(_))
            ),
            "expected InvalidConfiguration for:\n{bad}"
        );
    }
}

fn init_two_repo_workspace(root: &Path) -> Workspace {
    for name in ["api", "web"] {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test User"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "init"]);
        std::fs::write(dir.join(format!("{name}.txt")), format!("{name} change\n")).unwrap();
    }
    Workspace::discover(root, None).expect("workspace")
}

fn open_workspace_app(workspace: &Workspace) -> App<'_> {
    let options = UiLaunchOptions::default();
    let backend = workspace.backend(0).expect("api backend");
    let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
    let session = WorkspaceSession::new(workspace, 0, options.query.clone());
    let source = ReviewSource::vcs(options.query.clone(), None);
    App::new(
        options,
        source,
        file_diffs,
        diff_source,
        backend,
        Some(session),
    )
}

#[test]
fn test_workspace_picker_switches_repos_rebuilds_sidebar_and_keeps_filters() {
    let root = TempDir::new().unwrap();
    let workspace = init_two_repo_workspace(root.path());
    let mut app = open_workspace_app(&workspace);
    let screen = Rect::new(0, 0, 120, 30);

    app.state.add_thread(
        "api.txt".to_string(),
        AnnotationTarget::File,
        "api note".to_string(),
    );
    app.handle_event(key(KeyCode::Char('u'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    assert!(app.state.unviewed_only);
    assert!(!app.state.session.diff_settings.hunks_only);

    // Confirming the already-active repo is a no-op that preserves view state.
    app.state.scroll = 4;
    app.state.collapsed_dirs.insert("src".to_string());
    let stats_gen_before = app.stats_generation;
    app.handle_event(key(KeyCode::Char('R'), KeyModifiers::SHIFT), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());
    assert_eq!(app.state.scroll, 4);
    assert!(app.state.collapsed_dirs.contains("src"));
    assert_eq!(app.stats_generation, stats_gen_before);

    // Open repository picker (`R`) and switch from `api` to `web`.
    app.handle_event(key(KeyCode::Char('R'), KeyModifiers::SHIFT), screen);
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Select {
                kind: PickerKind::Repository,
                ..
            }
        })
    ));
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);

    assert!(app.active_modal.is_none());
    assert_eq!(current_name(&app), "web.txt");
    assert!(app.state.session.file_diffs[0].loaded);
    assert_eq!(app.state.sidebar_items.len(), 1);
    assert_eq!(app.state.sidebar_items[0].path(), "web.txt");
    assert!(app.state.unviewed_only);
    assert!(!app.state.session.diff_settings.hunks_only);
    assert!(app.state.session.threads.is_empty());
    assert_eq!(app.queued_total(), 1);

    // Switch back to `api` and verify sidebar and parked thread restore cleanly.
    app.handle_event(key(KeyCode::Char('R'), KeyModifiers::SHIFT), screen);
    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert_eq!(current_name(&app), "api.txt");
    assert_eq!(app.state.sidebar_items[0].path(), "api.txt");
    assert_eq!(app.state.session.threads.len(), 1);
    assert_eq!(app.state.session.threads[0].comments[0].body, "api note");
}

#[test]
fn test_workspace_switch_to_stale_parked_repo_reloads_before_sync_and_stats() {
    let root = TempDir::new().unwrap();
    let workspace = init_two_repo_workspace(root.path());
    let mut app = open_workspace_app(&workspace);
    let screen = Rect::new(0, 0, 120, 30);

    // Switch `api` -> `web`, then mutate `api`'s branch & files while parked so `target_changed`
    // triggers `needs_reload = true` on switch-back.
    app.handle_event(key(KeyCode::Char('R'), KeyModifiers::SHIFT), screen);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert_eq!(current_name(&app), "web.txt");

    let api_dir = root.path().join("api");
    git(&api_dir, &["checkout", "-b", "feat/fresh"]);
    std::fs::remove_file(api_dir.join("api.txt")).unwrap();
    std::fs::write(api_dir.join("fresh.txt"), "fresh content\n").unwrap();

    let stats_gen_before = app.stats_generation;
    app.handle_event(key(KeyCode::Char('R'), KeyModifiers::SHIFT), screen);
    app.handle_event(key(KeyCode::Up, KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);

    assert!(!app.state.session.needs_reload);
    assert_eq!(sorted_filenames(&app), vec!["fresh.txt"]);
    assert_eq!(current_name(&app), "fresh.txt");
    assert!(app.state.session.file_diffs[0].loaded);
    assert_eq!(app.stats_generation, stats_gen_before + 1);
}

struct HeadlessStubHost {
    root: PathBuf,
    state: std::sync::Mutex<AgentState>,
    error: std::sync::Mutex<Option<AgentError>>,
}

impl HeadlessStubHost {
    fn new(root: PathBuf, state: AgentState) -> Self {
        Self {
            root,
            state: std::sync::Mutex::new(state),
            error: std::sync::Mutex::new(None),
        }
    }

    fn current_status(&self) -> AgentStatus {
        AgentStatus::new("pi", self.state.lock().unwrap().clone())
            .with_error(self.error.lock().unwrap().clone())
    }
}

impl AgentHost for HeadlessStubHost {
    fn name(&self) -> &'static str {
        "headless-stub"
    }

    fn list_agents(&self, _scope: &ReviewScope) -> Vec<AgentTarget> {
        Vec::new()
    }

    fn find_agent(&self, _target_hint: &str) -> Option<AgentTarget> {
        None
    }

    fn inspect_agent(&self, id: &str) -> Option<AgentStatus> {
        (id == "pi:s1-fork").then(|| self.current_status())
    }

    fn send_message(&self, _id: &str, _message: &str) -> Result<(), String> {
        Ok(())
    }

    fn attach_agent(&self, _id: &str, _scope: &ReviewScope) -> Result<Option<AgentTarget>, String> {
        use crate::review::agent::{AgentTargetKind, ForkStatus, SessionTargetInfo};

        Ok(Some(AgentTarget {
            id: "pi:s1-fork".to_string(),
            location: "Forked".to_string(),
            cwd: self.root.clone(),
            status: self.current_status(),
            kind: AgentTargetKind::Session(SessionTargetInfo {
                summary: "Forked".to_string(),
                updated_at: None,
                is_new: false,
                fork_status: ForkStatus::ResumableFork,
                parent_id: Some("pi:s1".to_string()),
            }),
        }))
    }
}

fn attach_stub_headless_session(app: &mut App<'_>, root: &Path) {
    use crate::review::agent::{AgentTargetKind, SessionTargetInfo};

    app.agent.select_target(Some(AgentTarget {
        id: "pi:s1".to_string(),
        location: "Review".to_string(),
        cwd: root.to_path_buf(),
        status: AgentStatus::new("pi", AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo::default()),
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        app.poll_background_updates();
        if app.agent.attached_id() == Some("pi:s1-fork") {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out attaching stub headless session");
}

#[test]
fn test_quit_guard_protects_working_headless_agent_and_queued_session_comments() {
    let (dir, backend) = init_repo_with_diff();
    let host = Arc::new(HeadlessStubHost::new(
        dir.path().to_path_buf(),
        AgentState::Working,
    ));
    let mut app = test_app(&backend, host.clone(), dir.path());
    let screen = Rect::new(0, 0, 120, 30);

    attach_stub_headless_session(&mut app, dir.path());
    assert!(app.agent.is_working_headless());

    // Pressing `q` while a headless agent is working prompts before exiting.
    assert!(matches!(
        app.handle_event(key(KeyCode::Char('q'), KeyModifiers::NONE), screen),
        LoopAction::Continue
    ));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Confirm {
                action: ConfirmAction::QuitWhileHeadlessWorking,
                ..
            }
        })
    ));
    // Esc cancels quit.
    assert!(matches!(
        app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen),
        LoopAction::Continue
    ));
    assert!(app.active_modal.is_none());

    // With queued comments on a headless session, the quit modal omits "Send and exit"
    // and only offers keeping comments queued or cancelling.
    *host.state.lock().unwrap() = AgentState::Idle;
    app.state.add_thread_with_state(
        "a.rs".to_string(),
        AnnotationTarget::File,
        "please check".to_string(),
        crate::review::CommentState::Queued,
    );
    assert!(matches!(
        app.handle_event(key(KeyCode::Char('q'), KeyModifiers::NONE), screen),
        LoopAction::Continue
    ));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Select {
                kind: PickerKind::Quit(QuitPickerMode::KeepOnly),
                ref items,
                ..
            }
        }) if items.len() == 2
            && !items[0].contains("Send")
            && items[0].contains("1 queued comment")
            && items[1] == "Cancel"
    ));
    // Even if the headless session disconnects while the modal is open, Cancel still cancels
    // and row 0 still exits without exporting to stdout.
    app.agent.set_target(None);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    assert!(matches!(
        app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen),
        LoopAction::Continue
    ));
    assert_eq!(app.queued_total(), 1);
    assert!(!app.send_annotations_on_exit);

    attach_stub_headless_session(&mut app, dir.path());
    app.handle_event(key(KeyCode::Char('q'), KeyModifiers::NONE), screen);
    app.agent.set_target(None);
    assert!(matches!(
        app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen),
        LoopAction::Quit
    ));
    assert!(!app.send_annotations_on_exit);
    assert_eq!(app.queued_total(), 1);
}

fn wait_for_app_notice(app: &mut App<'_>, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        app.poll_background_updates();
        if app.notice.as_ref().map(|(msg, _)| msg.as_str()) == Some(expected) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some(expected)
    );
}

#[test]
fn test_headless_async_error_surfaces_notice_without_modal_and_allows_recoverable_retry() {
    let (dir, backend) = init_repo_with_diff();
    let host = Arc::new(HeadlessStubHost::new(
        dir.path().to_path_buf(),
        AgentState::Idle,
    ));
    let mut app = test_app(&backend, host.clone(), dir.path());
    let screen = Rect::new(0, 0, 120, 30);

    attach_stub_headless_session(&mut app, dir.path());
    app.notice = None;

    // 1. Recoverable async turn error surfaces a footer notice without interrupting via modal.
    *host.state.lock().unwrap() = AgentState::Error;
    *host.error.lock().unwrap() = Some(AgentError::Recoverable("rate limit hit".to_string()));
    wait_for_app_notice(&mut app, "pi error: rate limit hit");
    assert!(app.active_modal.is_none());

    // Pressing `s` retries cleanly while recoverable and marks the queued comment sent.
    app.state.add_thread_with_state(
        "a.rs".to_string(),
        AnnotationTarget::File,
        "retry this".to_string(),
        crate::review::CommentState::Queued,
    );
    app.handle_event(key(KeyCode::Char('s'), KeyModifiers::NONE), screen);
    assert_eq!(app.queued_total(), 0);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("sent 1 comment to the agent")
    );

    // 2. Fatal process exit surfaces its crash detail in a notice and keeps retries queued.
    *host.state.lock().unwrap() = AgentState::Error;
    *host.error.lock().unwrap() = Some(AgentError::Fatal("pi exited: segfault".to_string()));
    wait_for_app_notice(&mut app, "pi exited: segfault");
    assert!(app.active_modal.is_none());

    app.state.add_thread_with_state(
        "a.rs".to_string(),
        AnnotationTarget::File,
        "after crash".to_string(),
        crate::review::CommentState::Queued,
    );
    app.handle_event(key(KeyCode::Char('s'), KeyModifiers::NONE), screen);
    assert_eq!(app.queued_total(), 1);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("pi exited: segfault: still queued")
    );
}

#[test]
fn test_reset_terminal_for_redraw_avoids_cursor_query_and_repaints_full_frame() {
    use ratatui::backend::{Backend, ClearType, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use ratatui::widgets::Paragraph;

    fn ok<T>(res: Result<T, std::convert::Infallible>) -> io::Result<T> {
        res.map_err(|err| match err {})
    }
    struct NoCursorQueryBackend(TestBackend);

    impl Backend for NoCursorQueryBackend {
        type Error = io::Error;

        fn draw<'a, I: Iterator<Item = (u16, u16, &'a Cell)>>(&mut self, c: I) -> io::Result<()> {
            ok(self.0.draw(c))
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            ok(self.0.hide_cursor())
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            ok(self.0.show_cursor())
        }
        fn get_cursor_position(&mut self) -> io::Result<Position> {
            Err(io::Error::other(
                "The cursor position could not be read within a normal duration",
            ))
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, pos: P) -> io::Result<()> {
            ok(self.0.set_cursor_position(pos))
        }
        fn clear(&mut self) -> io::Result<()> {
            ok(self.0.clear())
        }
        fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
            ok(self.0.clear_region(clear_type))
        }
        fn size(&self) -> io::Result<Size> {
            ok(self.0.size())
        }
        fn window_size(&mut self) -> io::Result<WindowSize> {
            ok(self.0.window_size())
        }
        fn flush(&mut self) -> io::Result<()> {
            ok(self.0.flush())
        }
    }

    let mut terminal = Terminal::new(NoCursorQueryBackend(TestBackend::new(12, 2))).unwrap();

    terminal
        .draw(|frame| frame.render_widget(Paragraph::new("hello"), frame.area()))
        .unwrap();
    terminal
        .backend()
        .0
        .assert_buffer_lines(["hello       ", "            "]);

    // Resuming after $EDITOR clears the backend and forces a full repaint without querying cursor.
    reset_terminal_for_redraw(&mut terminal).unwrap();
    terminal
        .backend()
        .0
        .assert_buffer_lines(["            ", "            "]);

    terminal
        .draw(|frame| frame.render_widget(Paragraph::new("hello"), frame.area()))
        .unwrap();
    terminal
        .backend()
        .0
        .assert_buffer_lines(["hello       ", "            "]);

    // Also adapts to a resize that happened while the external editor owned the terminal.
    terminal.backend_mut().0.resize(6, 1);
    reset_terminal_for_redraw(&mut terminal).unwrap();
    terminal
        .draw(|frame| frame.render_widget(Paragraph::new("world"), frame.area()))
        .unwrap();
    terminal.backend().0.assert_buffer_lines(["world "]);
}

#[test]
fn test_markdown_diff_renders_styles_modifiers_and_fenced_code() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    std::fs::write(
        p.join("README.md"),
        "# Title\n\nReview **code** and *docs* with `git`.\n\n```rust\nfn main() {}\n```\n",
    )
    .unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    std::fs::write(
        p.join("README.md"),
        "# Title\n\nReview **code** and *markdown* with `git`.\n\n```rust\nfn main() {}\n```\n",
    )
    .unwrap();

    let backend = GitBackend::new(p).unwrap();
    let mut app = open_session(&backend);
    app.state.set_hunks_only(false, 25);
    let mut terminal = Terminal::new(TestBackend::new(140, 20)).unwrap();
    app.draw(&mut terminal).unwrap();

    let t = theme::get();
    let buf = terminal.backend().buffer();
    let find_word_cell = |needle: &str| {
        let chars: Vec<char> = needle.chars().collect();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width.saturating_sub(chars.len() as u16) {
                let matches = chars
                    .iter()
                    .enumerate()
                    .all(|(i, ch)| buf[(x + i as u16, y)].symbol() == ch.to_string());
                if matches {
                    return Some(&buf[(x, y)]);
                }
            }
        }
        None
    };

    let title_cell = find_word_cell("Title").expect("H1 title rendered");
    assert_eq!(title_cell.fg, t.ui.accent);
    assert!(title_cell.modifier.contains(Modifier::BOLD));
    assert!(title_cell.modifier.contains(Modifier::UNDERLINED));

    let bold_cell = find_word_cell("code").expect("bold word rendered");
    assert!(bold_cell.modifier.contains(Modifier::BOLD));

    // Word-diff emphasis on `*markdown*` preserves ITALIC modifier.
    let italic_cell = find_word_cell("markdown").expect("modified italic word rendered");
    assert!(italic_cell.modifier.contains(Modifier::ITALIC));
    assert_eq!(italic_cell.bg, t.diff.added_word_bg);

    let inline_code_cell = find_word_cell("git").expect("inline code rendered");
    assert_eq!(inline_code_cell.fg, t.ui.inline_code_fg);

    let rust_fn_cell = find_word_cell("fn ").expect("fenced Rust keyword rendered");
    assert_eq!(rust_fn_cell.fg, t.syntax.keyword);
}

#[test]
fn test_footer_clicks_open_repo_compare_agent_threads_and_help_modals() {
    let root = TempDir::new().unwrap();
    let workspace = init_two_repo_workspace(root.path());
    let mut app = open_workspace_app(&workspace);
    app.state.add_thread(
        "api.txt".to_string(),
        AnnotationTarget::File,
        "review note".to_string(),
    );

    let screen = Rect::new(0, 0, 140, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    app.draw(&mut terminal).unwrap();

    let footer_y = screen.height - 1;
    let footer_row: String = (0..screen.width)
        .map(|x| terminal.backend().buffer()[(x, footer_y)].symbol())
        .collect();
    let col_of = |needle: &str| -> u16 {
        let byte = footer_row
            .find(needle)
            .unwrap_or_else(|| panic!("expected {needle:?} in footer: {footer_row:?}"));
        footer_row[..byte].chars().count() as u16
    };

    let click_footer = |app: &mut App<'_>, column: u16| {
        app.handle_event(
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row: footer_y,
                modifiers: KeyModifiers::NONE,
            }),
            screen,
        );
    };

    // Clicking the separator between repo and ref is a no-op.
    click_footer(&mut app, col_of(" · ") + 1);
    assert!(app.active_modal.is_none());

    // Repo name -> Repositories picker (`R`).
    click_footer(&mut app, col_of("api"));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Select {
                kind: PickerKind::Repository,
                ..
            }
        })
    ));
    app.active_modal = None;

    // Source / compare ref -> Compare modal (`C`).
    let branch = app.state.session.current_branch.clone();
    click_footer(&mut app, col_of(&branch));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Compare(_)
        })
    ));
    app.active_modal = None;

    // Agent label -> Agent picker (`A`).
    let agent_label = app.agent.label();
    click_footer(&mut app, col_of(&agent_label));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::AgentPicker(_)
        })
    ));
    app.active_modal = None;

    // Thread counter (`1 queued`) -> Threads inbox (`I`).
    click_footer(&mut app, col_of("1 queued"));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Annotations(_)
        })
    ));
    app.active_modal = None;

    // `? help` -> Keybindings modal (`?`).
    click_footer(&mut app, col_of("? help"));
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::KeyBindings { .. }
        })
    ));
}

#[test]
fn test_sidebar_drag_resize_clamps_bounds_and_updates_layout() {
    use crate::diff::DiffFullscreen;
    use crate::ui::views::DiffPaneGeometry;

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    std::fs::write(p.join("a.rs"), "fn a() {}\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    std::fs::write(p.join("a.rs"), "fn b() {}\n").unwrap();

    let backend = GitBackend::new(p).unwrap();
    let mut app = open_session(&backend);
    let screen = Rect::new(0, 0, 120, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    app.draw(&mut terminal).unwrap();

    let initial_border = DiffPaneGeometry::sidebar_width_for(screen.width, true, None);
    let send_mouse = |app: &mut App<'_>, kind, column, row| {
        app.handle_event(
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            screen,
        );
    };

    send_mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        initial_border,
        5,
    );
    send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 45, 5);
    assert_eq!(app.state.sidebar_width, Some(45));
    app.draw(&mut terminal).unwrap();
    assert_eq!(terminal.backend().buffer()[(45, 0)].symbol(), "┬");

    // Clamps to minimum (12) and maximum (term_width / 2 = 60).
    send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 2, 5);
    assert_eq!(
        app.state.sidebar_width,
        Some(DiffPaneGeometry::MIN_SIDEBAR_WIDTH)
    );

    send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 110, 5);
    assert_eq!(app.state.sidebar_width, Some(60));

    send_mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 5);

    // Dragging after mouse up does not resize the sidebar.
    send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 25, 5);
    assert_eq!(app.state.sidebar_width, Some(60));

    // Narrowing the terminal clamps the rendered sidebar width cleanly.
    let narrow_geom = DiffPaneGeometry::calculate(
        Rect::new(0, 0, 30, 12),
        false,
        true,
        app.state.sidebar_width,
        DiffFullscreen::None,
        DiffLayout::Auto,
    );
    assert_eq!(narrow_geom.sidebar.unwrap().width, 15);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end unified layout, auto threshold, sidebar resize, search, and selection scenario"
)]
fn test_unified_layout_auto_resize_toggle_selection_and_search() {
    use crate::diff::{ActiveDiffLayout, DiffFullscreen, DiffSide};
    use crate::ui::state::LineSelectMode;

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let base = numbered_lines("alpha line", 40);
    std::fs::write(p.join("a.rs"), &base).unwrap();
    std::fs::write(p.join("b.rs"), "one\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    let updated = base
        .replace("alpha line 5\n", "alpha line 5 edited\n")
        .replace("alpha line 12\n", "alpha line 12 edited\n");
    std::fs::write(p.join("a.rs"), updated).unwrap();
    std::fs::write(p.join("b.rs"), "two\n").unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    assert_eq!(app.state.diff_layout, DiffLayout::Auto);

    // 190 cols with default 35-col sidebar -> diff pane is 155 (< 160) -> auto picks Unified.
    let screen = Rect::new(0, 0, 190, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);
    assert!(terminal_text(&terminal).contains("[2] Diff"));

    // Toggling sidebar off expands diff pane to 190 (>= 160) -> auto flips to Split.
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    app.draw(&mut terminal).unwrap();
    assert!(terminal_text(&terminal).contains("[2] Old"));

    // Re-opening sidebar shrinks diff pane back to 155 -> auto flips back to Unified.
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);

    // Dragging the sidebar border to 25 cols makes diff pane 165 (>= 160) -> auto flips to Split.
    let send_mouse = |app: &mut App<'_>, kind, column, row| {
        app.handle_event(
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            screen,
        );
    };
    let border_x = DiffPaneGeometry::sidebar_width_for(screen.width, true, app.state.sidebar_width);
    send_mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        border_x,
        5,
    );
    send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 25, 5);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 40, 5);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);
    send_mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 40, 5);

    // Pressing `=` toggles to an explicit Split override that persists across file switches.
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_layout, DiffLayout::Split);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    app.handle_event(key(KeyCode::Char('}'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_layout, DiffLayout::Split);
    app.handle_event(key(KeyCode::Char('{'), KeyModifiers::NONE), screen);

    // Pressing `0` enters OldOnly; pressing `=` exits fullscreen back to Split without flipping.
    app.handle_event(key(KeyCode::Char('0'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_fullscreen, DiffFullscreen::OldOnly);
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_fullscreen, DiffFullscreen::None);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);

    // Pressing `=` again returns to Unified (what `auto` picks at this width) and restores Auto.
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_layout, DiffLayout::Auto);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);
    assert_eq!(
        app.notice.as_ref().map(|(msg, _)| msg.as_str()),
        Some("unified view (auto)")
    );
    // Auto responsiveness is active again: hiding the sidebar widens past 160 -> Split, showing restores Unified.
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    app.handle_event(key(KeyCode::Tab, KeyModifiers::NONE), screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);

    // When configured explicitly (not `auto`), `=` stays a strict Split <-> Unified toggle.
    app.state.ui_settings.layout = DiffLayout::Split;
    app.state.set_diff_layout(DiffLayout::Split);
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_layout, DiffLayout::Unified);
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    assert_eq!(app.state.diff_layout, DiffLayout::Split);
    app.state.ui_settings.layout = DiffLayout::Auto;
    app.state.diff_layout = DiffLayout::Auto;
    app.sync_after_layout_change(screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);

    // Full-file unified keyboard line-select walks across `-`, `+`, and context lines.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.state.scroll = 0;
    app.handle_event(key(KeyCode::Char('v'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.line_select, Some(LineSelectMode::Cursor));
    app.draw(&mut terminal).unwrap();
    let footer = terminal_text(&terminal);
    assert!(footer.contains("v range · i comment"));
    assert!(!footer.contains("tab side"));

    // Focused hunk 0 starts at unified row 4 (`- alpha line 5` -> Old), next row 5 (`+ alpha line 5 edited` -> New).
    assert_eq!(app.state.selection.head.line, 4);
    assert_eq!(app.state.selection.side, Some(DiffSide::Old));
    app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), screen);
    assert_eq!(app.state.selection.head.line, 5);
    assert_eq!(app.state.selection.side, Some(DiffSide::New));

    // Extending range on New includes `+ alpha line 5 edited` (line 5) and unchanged line 6.
    app.handle_event(key(KeyCode::Char('J'), KeyModifiers::SHIFT), screen);
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    let editor = app.annotation_editor.as_ref().expect("editor open");
    assert_eq!(
        editor.target,
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 5,
            end_line: 6,
        }
    );
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);

    // Mouse gutter click on `-` row (row 4) selects Old; dragging down across `+` (row 5) to context (row 6)
    // stays on Old (lines 5..=6 in old file).
    app.state.scroll = 0;
    app.draw(&mut terminal).unwrap();
    let geom = DiffPaneGeometry::calculate(
        screen,
        false,
        app.state.show_sidebar,
        app.state.sidebar_width,
        DiffFullscreen::None,
        app.state.diff_layout,
    );
    let gutter_x = geom.unified_inner_rect().x + 2;
    let top_y = app.hit_map.diff_content_top_y;
    send_mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        gutter_x,
        top_y + 4,
    );
    assert_eq!(app.state.selection.side, Some(DiffSide::Old));
    send_mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        gutter_x,
        top_y + 6,
    );
    send_mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        gutter_x,
        top_y + 6,
    );
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    let old_editor = app.annotation_editor.as_ref().expect("old editor open");
    assert_eq!(
        old_editor.target,
        AnnotationTarget::LineRange {
            side: DiffSide::Old,
            start_line: 5,
            end_line: 6,
        }
    );
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);

    // Unified search counts each unchanged line once plus deleted and inserted lines (38 + 2 + 2 = 42).
    app.state.session.search_state.set_query("alpha");
    app.state.update_search_matches();
    assert_eq!(app.state.session.search_state.match_count(), 42);

    // Marking a hunk viewed in unified mode stays viewed in split mode, and toggling `=` from
    // mid-file preserves the top visible source line across split/unified row count shifts.
    app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
    let top_line_before = 15usize;
    let unified_row_for_15 = app
        .state
        .active_rows()
        .iter()
        .position(|r| r.line_number(DiffSide::New) == Some(top_line_before))
        .unwrap();
    app.state.scroll = unified_row_for_15 as u16;
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    assert_eq!(
        app.state
            .active_rows()
            .get(app.state.scroll as usize)
            .and_then(|r| r.line_number(DiffSide::New)),
        Some(top_line_before)
    );
    let hunk0_fp = app.state.session.hunk_fingerprint(0).unwrap().clone();
    assert!(app
        .state
        .session
        .viewed_hunks
        .get("a.rs")
        .is_some_and(|set| set.contains(&hunk0_fp)));
}

#[test]
fn test_layout_transitions_clamp_vertical_and_horizontal_scroll() {
    use crate::diff::{ActiveDiffLayout, DiffLayout};

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let long_suffix = "x".repeat(110);
    let old = numbered_lines(&format!("old {long_suffix}"), 15);
    let new = numbered_lines(&format!("new {long_suffix}"), 15);
    std::fs::write(p.join("a.rs"), &old).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    std::fs::write(p.join("a.rs"), &new).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);

    // 1. Jumping to bottom (`G`) on a 15-line modified file in Unified (30 rows) and toggling `=`
    //    to Split (15 rows, fits inside 24-row screen) clamps `scroll` to 0 instead of leaving 14.
    let screen = Rect::new(0, 0, 180, 24);
    app.state.set_diff_layout(DiffLayout::Unified);
    app.handle_event(key(KeyCode::Char('G'), KeyModifiers::SHIFT), screen);
    assert!(app.state.scroll > 0);
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    assert_eq!(app.state.scroll, 0);

    // 2. In `Auto` mode with hidden sidebar on 180-col screen (Split -> ~89 cols/panel), scrolling
    //    horizontally and pressing `1` (`FocusSidebar`) opens the sidebar (diff pane = 145 < 160),
    //    switches to Unified, and clamps `h_scroll` so the unified gutter isn't clipped.
    app.state.diff_layout = DiffLayout::Auto;
    app.state.show_sidebar = false;
    app.sync_layout(screen);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    for _ in 0..8 {
        app.handle_event(key(KeyCode::Char('l'), KeyModifiers::NONE), screen);
    }
    assert!(app.state.h_scroll > 0);
    app.handle_event(key(KeyCode::Char('1'), KeyModifiers::NONE), screen);
    assert!(app.state.show_sidebar);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);
    assert_eq!(app.state.h_scroll, 0);

    // 3. A layout flip first detected inside `App::draw` (e.g. terminal resized while in `$EDITOR`
    //    without a queued `Event::Resize`) clamps both `scroll` and `h_scroll`.
    app.state.focused_panel = state::FocusedPanel::DiffView;
    app.state.show_sidebar = false;
    app.state.diff_layout = DiffLayout::Auto;
    let narrow = Rect::new(0, 0, 140, 24);
    app.sync_after_layout_change(narrow);
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Unified);
    app.handle_event(key(KeyCode::Char('G'), KeyModifiers::SHIFT), narrow);
    assert!(app.state.scroll > 0);
    let mut wide_term = Terminal::new(TestBackend::new(180, 24)).unwrap();
    app.draw(&mut wide_term).unwrap();
    assert_eq!(app.state.active_layout, ActiveDiffLayout::Split);
    assert_eq!(app.state.scroll, 0);
}

#[test]
fn test_terminal_modes_toggle_bracketed_paste() {
    let contains = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    };

    let mut enable_paste = Vec::new();
    execute!(&mut enable_paste, EnableBracketedPaste).unwrap();
    let mut disable_paste = Vec::new();
    execute!(&mut disable_paste, DisableBracketedPaste).unwrap();

    let mut entered = Vec::new();
    activate_terminal_modes(&mut entered).unwrap();
    assert!(contains(&entered, &enable_paste));

    let mut restored = Vec::new();
    restore_writer(&mut restored);
    assert!(contains(&restored, &disable_paste));
}

#[test]
fn test_bracketed_paste_routes_safely_across_modes() {
    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);
    std::fs::write(p.join("a.rs"), "alpha\nbeta\n").unwrap();
    std::fs::write(p.join("b.rs"), "one\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    std::fs::write(p.join("a.rs"), "alpha\ngamma\n").unwrap();
    std::fs::write(p.join("b.rs"), "two\n").unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    let screen = Rect::new(0, 0, 140, 30);

    // Normal mode ignores pasted shortcuts and clears any pending chord.
    app.handle_event(key(KeyCode::Char('g'), KeyModifiers::NONE), screen);
    assert!(app.state.pending_key.is_some());
    app.dirty = false;
    let action = app.handle_event(Event::Paste("q\nd\ns\nv\n".to_string()), screen);
    assert!(matches!(action, LoopAction::Continue));
    assert!(app.state.pending_key.is_none());
    assert!(!app.dirty);
    assert!(app.state.session.threads.is_empty());

    // In-file search receives single-line sanitized paste without auto-confirming.
    app.handle_event(key(KeyCode::Char('/'), KeyModifiers::NONE), screen);
    assert!(app.state.session.search_state.is_active());
    app.dirty = false;
    app.handle_event(Event::Paste("gam\r\nma\n".to_string()), screen);
    assert!(app.dirty);
    assert!(app.state.session.search_state.is_active());
    assert_eq!(app.state.session.search_state.query(), "gamma");
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);

    // Inline comment editor receives multi-line paste without submitting on embedded newlines.
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_some());
    app.handle_event(
        Event::Paste("first line\r\nsecond line\rq".to_string()),
        screen,
    );
    let editor = app.annotation_editor.as_ref().expect("editor still open");
    assert_eq!(editor.content(), "first line\nsecond line\nq");
    assert!(app.state.session.threads.is_empty());
    app.handle_event(key(KeyCode::Enter, KeyModifiers::ALT), screen);
    assert!(app.annotation_editor.is_none());
    assert_eq!(app.state.session.threads.len(), 1);

    // Reply editor docked inside ThreadView modal also receives multi-line paste.
    let thread_id = app.state.session.threads[0].id.clone();
    app.open_thread_view(thread_id, None);
    app.handle_event(key(KeyCode::Char('i'), KeyModifiers::NONE), screen);
    assert!(app.annotation_editor.is_some());
    app.handle_event(Event::Paste("\nreply line 2".to_string()), screen);
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .expect("reply editor")
            .content(),
        "first line\nsecond line\nq\nreply line 2"
    );
    app.handle_event(key(KeyCode::Char('c'), KeyModifiers::CONTROL), screen);
    app.handle_event(key(KeyCode::Esc, KeyModifiers::NONE), screen);
    assert!(app.active_modal.is_none());

    // File picker modal filters via paste.
    app.handle_event(key(KeyCode::Char('p'), KeyModifiers::CONTROL), screen);
    app.handle_event(Event::Paste("b.rs\n".to_string()), screen);
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert_eq!(current_name(&app), "b.rs");
}

#[test]
fn test_hunk_filter_marks_canonical_hunk_preserves_cache_and_toggles_full_file() {
    use crate::diff::DiffSide;

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    let base = numbered_lines("fn line", 40);
    std::fs::write(p.join("a.rs"), &base).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    let updated = base
        .replace("fn line 4\n", "fn line 4 edited\n")
        .replace("fn line 20\n", "fn line 20 edited\n")
        .replace("fn line 36\n", "fn line 36 edited\n");
    std::fs::write(p.join("a.rs"), updated).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let mut app = open_session(&backend);
    let screen = Rect::new(0, 0, 140, 24);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    // Prime diff, highlighters, and syntax trees.
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.session.file_cache_presence(0), (true, true, true));
    assert_eq!(app.state.active_hunks().len(), 3);
    let hunk1_fp = app.state.session.hunk_fingerprint(1).unwrap().clone();

    // An open thread anchored on hunk 0 (line 4) must NOT leak hunk 0 into a DiffScope::Filtered
    // targeting hunk 1 (line 20).
    app.state.add_thread(
        "a.rs".to_string(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 4,
            end_line: 4,
        },
        "comment on hunk 0".to_string(),
    );

    // Filter to hunk 1 (line 20): only diff is invalidated; highlighters & ASTs stay cached.
    assert!(app.state.session.set_diff_scope(Some((
        0,
        DiffScope::Filtered(vec![(DiffSide::New, 19..=21)]),
    ))));
    assert_eq!(
        app.state.session.file_cache_presence(0),
        (false, true, true)
    );
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_hunks().len(), 1);
    assert_eq!(app.state.session.hunk_fingerprint(0), Some(&hunk1_fp));
    let rendered = terminal_text(&terminal);
    assert!(rendered.contains("lines hidden"));
    assert!(!rendered.contains("z full file"));
    assert!(!rendered.contains("fn line 4 edited"));

    // Pressing `m` marks hunk 1 by its content+context HunkFingerprint (not displayed index 0)
    // and persists so reopening the review restores hunk 1 rather than dropping it.
    app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.session.viewed_hunks.get("a.rs"),
        Some(&HashSet::from([hunk1_fp.clone()]))
    );
    let reopened = open_session(&backend);
    assert_eq!(
        reopened.state.session.viewed_hunks.get("a.rs"),
        Some(&HashSet::from([hunk1_fp.clone()]))
    );

    // Pressing `z` switches to full file: all 3 hunks visible, focus follows hunk 1 by fingerprint,
    // and pressing `m` in full-file view toggles hunk 1 (not hunk 0).
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_hunks().len(), 3);
    assert_eq!(app.state.focused_hunk(), Some(1));
    assert_eq!(
        app.state.session.viewed_hunks.get("a.rs"),
        Some(&HashSet::from([hunk1_fp.clone()]))
    );
    app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
    assert!(!app.state.session.viewed_hunks.contains_key("a.rs"));
    assert_eq!(app.state.focused_hunk(), Some(1));

    // Pressing `z` again restores the filtered hunk view with focus mapped back to displayed hunk 0
    // (same HunkFingerprint), and `m` re-marks hunk 1.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_hunks().len(), 1);
    assert_eq!(app.state.focused_hunk(), Some(0));
    assert_eq!(app.state.session.hunk_fingerprint(0), Some(&hunk1_fp));
    app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.session.viewed_hunks.get("a.rs"),
        Some(&HashSet::from([hunk1_fp]))
    );
}

#[test]
fn test_projections_disabled_makes_p_d_comma_dot_complete_noops() {
    let (dir, backend) = init_repo_with_diff();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: dir.path().to_path_buf(),
    });
    let mut app = test_app(&backend, host, dir.path());
    let screen = Rect::new(0, 0, 120, 30);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    assert!(!app.projections_enabled());
    for ch in ['P', 'D', ',', '.'] {
        app.handle_event(key(KeyCode::Char(ch), KeyModifiers::NONE), screen);
        assert!(
            app.active_modal.is_none(),
            "key {ch} must not open a modal when projections are disabled"
        );
        assert!(
            app.notice.is_none(),
            "key {ch} must not emit a notice when projections are disabled"
        );
    }

    app.draw(&mut terminal).unwrap();
    let rendered = terminal_text(&terminal);
    assert!(!rendered.contains("P Code Diff"));
    assert!(!rendered.contains("P Impact"));

    // Help modal omits the Projections tab when projections are disabled.
    app.handle_event(key(KeyCode::Char('?'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    assert!(!terminal_text(&terminal).contains("Projections"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end TestBackend integration test covering Impact view switching, D filtered code diff, navigator isolation, and watch refresh"
)]
fn test_impact_projection_visual_and_filtered_code_diff_workflow() {
    use crate::diff::DiffSide;
    use crate::projection::{
        ChangeKind, EdgeKind, GraphErosion, ImpactEdge, ImpactModel, ImpactSymbol, ImpactTier,
        SymbolKind, SymbolQuality, TierFileSlice,
    };

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test User"]);

    std::fs::create_dir_all(p.join("payments")).unwrap();
    std::fs::create_dir_all(p.join("orders")).unwrap();
    let base_pay = numbered_lines("pay", 40);
    let base_ord = numbered_lines("ord", 15);
    std::fs::write(p.join("payments/mod.rs"), &base_pay).unwrap();
    std::fs::write(p.join("orders/mod.rs"), &base_ord).unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);

    let new_pay = base_pay
        .replace("pay 4\n", "pay 4 changed_charge\n")
        .replace("pay 30\n", "pay 30 changed_helper\n");
    let new_ord = base_ord.replace("ord 5\n", "ord 5 changed_order\n");
    std::fs::write(p.join("payments/mod.rs"), &new_pay).unwrap();
    std::fs::write(p.join("orders/mod.rs"), &new_ord).unwrap();

    let backend = GitBackend::new(p).unwrap();
    let host: Arc<dyn AgentHost> = Arc::new(StubHost {
        root: p.to_path_buf(),
    });
    let mut app = test_app(&backend, host, p);
    app.projections = init_projections(
        ProjectionLaunchConfig {
            enabled: true,
            ..ProjectionLaunchConfig::default()
        },
        &mut app.state,
        &backend,
    );

    let screen = Rect::new(0, 0, 140, 32);
    let mut terminal = Terminal::new(TestBackend::new(screen.width, screen.height)).unwrap();

    // 1. Starts in clean Code Diff view (no bottom-right P pill) while eagerly pre-indexing Impact in background.
    app.draw(&mut terminal).unwrap();
    let initial_txt = terminal_text(&terminal);
    assert!(!initial_txt.contains("P Code Diff"));
    assert!(!initial_txt.contains("P Impact"));
    assert!(!app.is_impact_active());
    assert!(app.projections.as_ref().unwrap().has_requested_impact());

    // 2. Pressing P opens Projections modal showing "(indexing…)" while indexing;
    // syncing once indexing finishes refreshes items in place without resetting selection.
    app.handle_event(key(KeyCode::Char('P'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Down, KeyModifiers::NONE), screen);
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Select {
                kind: PickerKind::Projection,
                ref title,
                ref items,
                selected: 1,
            }
        }) if title == "Projections" && items[1].contains("indexing…")
    ));
    app.projections.as_mut().unwrap().indexing = false;
    app.sync_projection_picker_modal();
    assert!(matches!(
        app.active_modal,
        Some(Modal {
            content: ModalContent::Select {
                kind: PickerKind::Projection,
                ref items,
                selected: 1,
                ..
            }
        }) if items[1] == "Impact"
    ));
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(app.is_impact_active());
    assert!(app.is_impact_visual());

    // Inject deterministic multi-tier ImpactModel (payments/mod.rs appears in High impact & Deep helpers).
    let mut symbols = BTreeMap::new();
    symbols.insert(
        "sym:charge".to_owned(),
        ImpactSymbol {
            id: "sym:charge".to_owned(),
            label: "payments::charge".to_owned(),
            kind: SymbolKind::Function,
            path: "payments/mod.rs".to_owned(),
            start_line: 4,
            end_line: 4,
            signature: "pub fn charge(amount: u64)".to_owned(),
            exported: true,
            fan_in: 4,
            fan_out: 1,
            depth: 1,
            quality: SymbolQuality::default(),
            change: Some(crate::projection::SymbolChange {
                change_kind: ChangeKind::Modified,
                edit_kind: crate::projection::EditKind::Contract,
                priority: 72,
                tier: ImpactTier::HighBlastRadius,
                added_lines: 1,
                deleted_lines: 1,
                flags: vec!["sig".to_owned()],
                hunk_spans: vec![(DiffSide::New, 4..=4), (DiffSide::Old, 4..=4)],
            }),
        },
    );
    symbols.insert(
        "sym:order".to_owned(),
        ImpactSymbol {
            id: "sym:order".to_owned(),
            label: "orders::submit".to_owned(),
            kind: SymbolKind::Function,
            path: "orders/mod.rs".to_owned(),
            start_line: 5,
            end_line: 5,
            signature: "pub fn submit()".to_owned(),
            exported: true,
            fan_in: 0,
            fan_out: 1,
            depth: 0,
            quality: SymbolQuality::default(),
            change: Some(crate::projection::SymbolChange {
                change_kind: ChangeKind::Modified,
                edit_kind: crate::projection::EditKind::Modify,
                priority: 44,
                tier: ImpactTier::Entrypoint,
                added_lines: 1,
                deleted_lines: 1,
                flags: Vec::new(),
                hunk_spans: vec![(DiffSide::New, 5..=5), (DiffSide::Old, 5..=5)],
            }),
        },
    );
    symbols.insert(
        "sym:helper".to_owned(),
        ImpactSymbol {
            id: "sym:helper".to_owned(),
            label: "payments::format_cents".to_owned(),
            kind: SymbolKind::Function,
            path: "payments/mod.rs".to_owned(),
            start_line: 30,
            end_line: 30,
            signature: "fn format_cents(v: u64)".to_owned(),
            exported: false,
            fan_in: 1,
            fan_out: 0,
            depth: 3,
            quality: SymbolQuality::default(),
            change: Some(crate::projection::SymbolChange {
                change_kind: ChangeKind::Modified,
                edit_kind: crate::projection::EditKind::Modify,
                priority: 18,
                tier: ImpactTier::DeepHelper,
                added_lines: 1,
                deleted_lines: 1,
                flags: Vec::new(),
                hunk_spans: vec![(DiffSide::New, 30..=30), (DiffSide::Old, 30..=30)],
            }),
        },
    );
    let model = ImpactModel {
        symbols,
        edges: vec![ImpactEdge {
            from: "sym:order".to_owned(),
            to: "sym:charge".to_owned(),
            kind: EdgeKind::Calls,
            path: "orders/mod.rs".to_owned(),
            line: 5,
            change_kind: None,
        }],
        tiers: vec![
            crate::projection::TierGroup {
                tier: ImpactTier::HighBlastRadius,
                files: vec![TierFileSlice {
                    tier: ImpactTier::HighBlastRadius,
                    path: "payments/mod.rs".to_owned(),
                    max_priority: 72,
                    symbol_ids: vec!["sym:charge".to_owned()],
                    hunk_spans: vec![(DiffSide::New, 4..=4), (DiffSide::Old, 4..=4)],
                }],
            },
            crate::projection::TierGroup {
                tier: ImpactTier::Entrypoint,
                files: vec![TierFileSlice {
                    tier: ImpactTier::Entrypoint,
                    path: "orders/mod.rs".to_owned(),
                    max_priority: 44,
                    symbol_ids: vec!["sym:order".to_owned()],
                    hunk_spans: vec![(DiffSide::New, 5..=5), (DiffSide::Old, 5..=5)],
                }],
            },
            crate::projection::TierGroup {
                tier: ImpactTier::DeepHelper,
                files: vec![TierFileSlice {
                    tier: ImpactTier::DeepHelper,
                    path: "payments/mod.rs".to_owned(),
                    max_priority: 18,
                    symbol_ids: vec!["sym:helper".to_owned()],
                    hunk_spans: vec![(DiffSide::New, 30..=30), (DiffSide::Old, 30..=30)],
                }],
            },
        ],
        before_erosion: GraphErosion::default(),
        after_erosion: GraphErosion::default(),
    };

    app.state.add_thread(
        "payments/mod.rs".to_owned(),
        AnnotationTarget::File,
        "review note".to_owned(),
    );
    app.projections
        .as_mut()
        .unwrap()
        .set_model_for_test(model.clone());

    // 3. Visual mode renders [1] Impact (disambiguated basenames, no thread dot) and [2] Call Graph text fallback.
    // Two consecutive Visual renders at the same terminal size must hit `scene_cache` (only 1 build).
    app.draw(&mut terminal).unwrap();
    let builds_after_first = app.projections.as_ref().unwrap().scene_build_count();
    app.draw(&mut terminal).unwrap();
    assert_eq!(
        app.projections.as_ref().unwrap().scene_build_count(),
        builds_after_first,
        "consecutive Visual redraws must reuse scene_cache"
    );
    let visual_txt = terminal_text(&terminal);
    assert!(visual_txt.contains("[1] Impact"));
    assert!(visual_txt.contains("[2] Call Graph"));
    assert!(visual_txt.contains("High impact"));
    assert!(visual_txt.contains("payments/mod.rs"));
    assert!(visual_txt.contains("orders/mod.rs"));
    assert!(!visual_txt.contains("●"));
    assert!(visual_txt.contains("payments::charge"));
    assert!(visual_txt.contains("P72"));
    assert!(visual_txt.contains("orders::submit"));
    assert!(!visual_txt.contains("P Impact"));
    assert!(!visual_txt.contains("High impact ›"));

    // 4. `]` advances card focus in Visual mode; `e`/`o` target the active Impact slice (not stale `current_file`).
    // Switching to Code Diff (`,`) while focused on neighbor card `orders::submit` jumps directly to `orders/mod.rs`.
    assert_eq!(
        app.active_external_target(),
        Some(("payments/mod.rs".to_owned(), Some(4)))
    );
    assert!(matches!(
        app.handle_event(key(KeyCode::Char('e'), KeyModifiers::NONE), screen),
        LoopAction::OpenExternalEditor
    ));
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), screen);
    assert_eq!(app.projections.as_ref().unwrap().focused_card, 1);
    app.handle_event(key(KeyCode::Char(','), KeyModifiers::NONE), screen);
    assert!(!app.is_impact_active());
    assert_eq!(
        app.state.session.file_diffs[app.state.current_file].filename,
        "orders/mod.rs"
    );
    app.handle_event(key(KeyCode::Char('.'), KeyModifiers::NONE), screen);
    assert!(app.is_impact_active());
    // Returning from `orders/mod.rs` keeps card 1 (`orders::submit`) focused; `[` steps back to card 0.
    assert_eq!(app.projections.as_ref().unwrap().focused_card, 1);
    app.handle_event(key(KeyCode::Char('['), KeyModifiers::NONE), screen);
    assert_eq!(app.projections.as_ref().unwrap().focused_card, 0);

    // 4b. Panning clamps to content bounds and focus stepping brings off-screen cards into view.
    let short_rect = Rect::new(0, 0, 120, 8);
    let mut short_terminal =
        Terminal::new(TestBackend::new(short_rect.width, short_rect.height)).unwrap();
    app.draw(&mut short_terminal).unwrap();
    for _ in 0..20 {
        app.handle_event(key(KeyCode::Char('j'), KeyModifiers::NONE), short_rect);
    }
    let proj_ref = app.projections.as_ref().unwrap();
    assert!(proj_ref.visual_max_scroll_y > 0);
    assert!(proj_ref.visual_scroll_y <= proj_ref.visual_max_scroll_y);
    app.projections.as_mut().unwrap().visual_scroll_y = 0;
    app.projections.as_mut().unwrap().focused_card = 0;
    app.handle_event(key(KeyCode::Char(']'), KeyModifiers::NONE), short_rect);
    app.draw(&mut short_terminal).unwrap();
    assert!(app.projections.as_ref().unwrap().visual_scroll_y > 0);
    app.draw(&mut terminal).unwrap();

    // 5. `D` toggles [2] to Tier-Filtered Code Diff while keeping [1] Impact untouched (no top scope bar).
    app.handle_event(key(KeyCode::Char('D'), KeyModifiers::NONE), screen);
    assert!(!app.is_impact_visual());
    app.draw(&mut terminal).unwrap();
    let diff_txt = terminal_text(&terminal);
    assert!(!diff_txt.contains("High impact ›"));
    assert!(!diff_txt.contains("D visual ›"));
    assert!(diff_txt.contains("lines hidden"));
    assert!(!diff_txt.contains("z full file"));
    assert_eq!(app.state.active_hunks().len(), 1);

    // 5b. `--watch` reload leaving the active Impact slice intact preserves scroll and hunk focus.
    app.state.scroll = 2;
    app.state.h_scroll = 4;
    app.reload_diff(None, false);
    assert_eq!(app.state.scroll, 2);
    assert_eq!(app.state.h_scroll, 4);
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Hunk(0)));

    // 6. `z` toggles full file (both hunks visible) and back to tier hunks.
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_hunks().len(), 2);
    app.handle_event(key(KeyCode::Char('z'), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_hunks().len(), 1);

    // 7. `=` switches filtered diff to Unified layout seamlessly.
    app.handle_event(key(KeyCode::Char('='), KeyModifiers::NONE), screen);
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_hunks().len(), 1);

    // 8. `Space` marks the active (tier, file) slice viewed and advances to next unviewed slice
    // WITHOUT touching `state.session.viewed_files`.
    app.handle_event(key(KeyCode::Char(' '), KeyModifiers::NONE), screen);
    assert!(app.state.session.viewed_files.is_empty());
    assert_eq!(
        app.projections.as_ref().unwrap().navigator.active_slice,
        Some((ImpactTier::Entrypoint, "orders/mod.rs".to_owned()))
    );

    // 9. `u` filters unviewed slices inside ImpactNavigator WITHOUT touching `state.unviewed_only`.
    app.handle_event(key(KeyCode::Char('u'), KeyModifiers::NONE), screen);
    assert!(!app.state.unviewed_only);
    assert!(app.projections.as_ref().unwrap().navigator.unviewed_only);

    // 10. `Ctrl+P` opens Impact slice picker and jumps directly to `format_cents` in Deep helpers.
    app.handle_event(key(KeyCode::Char('p'), KeyModifiers::CONTROL), screen);
    for ch in "format_cents".chars() {
        app.handle_event(key(KeyCode::Char(ch), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert_eq!(
        app.projections.as_ref().unwrap().navigator.active_slice,
        Some((ImpactTier::DeepHelper, "payments/mod.rs".to_owned()))
    );

    // 10b. Pressing `m` in the DeepHelper slice (line 30 -> displayed hunk 0)
    // marks that hunk by its HunkFingerprint so it stays viewed when returning to full Code Diff.
    app.draw(&mut terminal).unwrap();
    assert_eq!(app.state.active_hunks().len(), 1);
    let deep_fp = app.state.session.hunk_fingerprint(0).unwrap().clone();
    app.handle_event(key(KeyCode::Char('m'), KeyModifiers::NONE), screen);
    assert_eq!(
        app.state.session.viewed_hunks.get("payments/mod.rs"),
        Some(&HashSet::from([deep_fp]))
    );

    // 10c. Clicking a tier header row in [1] Impact collapses and re-expands that tier.
    let rows_before_collapse = app.projections.as_ref().unwrap().navigator.rows.len();
    let click_tier = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 3,
        row: 1,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_event(click_tier.clone(), screen);
    assert!(app.projections.as_ref().unwrap().navigator.rows.len() < rows_before_collapse);
    app.handle_event(click_tier, screen);
    assert_eq!(
        app.projections.as_ref().unwrap().navigator.rows.len(),
        rows_before_collapse
    );

    // 11. Simulating a `--watch` model rebuild preserves the active `(DeepHelper, payments/mod.rs)` scope.
    app.projections
        .as_mut()
        .unwrap()
        .set_model_for_test(model.clone());
    assert_eq!(
        app.projections.as_ref().unwrap().navigator.active_slice,
        Some((ImpactTier::DeepHelper, "payments/mod.rs".to_owned()))
    );

    // 12. `,` cycles back to Code Diff, clears hunk_filter, and preserves focus on canonical hunk 1 (`format_cents`).
    app.handle_event(key(KeyCode::Char(','), KeyModifiers::NONE), screen);
    assert!(!app.is_impact_active());
    assert_eq!(app.state.active_hunks().len(), 2);
    assert_eq!(app.state.diff_focus, Some(DiffFocus::Hunk(1)));

    // 12b. Entering `v` line-select in Code Diff and switching to Impact Visual clears line_select.
    app.handle_event(key(KeyCode::Char('2'), KeyModifiers::NONE), screen);
    app.handle_event(key(KeyCode::Char('v'), KeyModifiers::NONE), screen);
    assert!(app.state.line_select.is_some());
    app.handle_event(key(KeyCode::Char('.'), KeyModifiers::NONE), screen);
    assert!(app.is_impact_active());
    assert!(app.state.line_select.is_none());

    // 12c. Global search (`Ctrl+F`) jumping to another file exits Impact cleanly so the scope bar never desyncs.
    app.handle_event(key(KeyCode::Char('f'), KeyModifiers::CONTROL), screen);
    for ch in "changed_order".chars() {
        app.handle_event(key(KeyCode::Char(ch), KeyModifiers::NONE), screen);
    }
    app.handle_event(key(KeyCode::Enter, KeyModifiers::NONE), screen);
    assert!(!app.is_impact_active());
    assert_eq!(
        app.state.session.file_diffs[app.state.current_file].filename,
        "orders/mod.rs"
    );

    // 12d. Switching compare reference while in Impact enqueues at most one new job and advances min_generation.
    app.handle_event(key(KeyCode::Char('.'), KeyModifiers::NONE), screen);
    let gen_before_compare = app.projections.as_ref().unwrap().latest_worker_generation();
    app.apply_compare_reference(None).unwrap();
    let gen_after_compare = app.projections.as_ref().unwrap().latest_worker_generation();
    assert_eq!(gen_after_compare, gen_before_compare + 1);
    assert_eq!(
        app.projections.as_ref().unwrap().min_accepted_generation(),
        gen_after_compare
    );

    // 12e. Reverting all edits clears Impact state, subsequent non-empty reload restarts indexing
    // even after `requested_once` was cleared, and `r` in Visual mode triggers VCS reload.
    std::fs::write(p.join("payments/mod.rs"), &base_pay).unwrap();
    std::fs::write(p.join("orders/mod.rs"), &base_ord).unwrap();
    app.reload_diff(None, false);
    assert!(app.state.session.file_diffs.is_empty());
    assert!(!app.projections.as_ref().unwrap().has_requested_impact());
    assert!(app.projections.as_ref().unwrap().model.is_none());

    std::fs::write(p.join("payments/mod.rs"), &new_pay).unwrap();
    let gen_before_recover = app.projections.as_ref().unwrap().latest_worker_generation();
    app.reload_diff(None, false);
    assert!(app.projections.as_ref().unwrap().has_requested_impact());
    assert_eq!(
        app.projections.as_ref().unwrap().latest_worker_generation(),
        gen_before_recover + 1
    );

    app.state.session.needs_reload = false;
    app.handle_event(key(KeyCode::Char('r'), KeyModifiers::NONE), screen);
    assert!(app.state.session.needs_reload);

    // 12e2. Burst of `--watch` reloads debounces Impact indexing (0 jobs during burst, 1 after quiet),
    // while switching from Code Diff to Impact flushes a pending watch refresh immediately.
    let gen_before_burst = app.projections.as_ref().unwrap().latest_worker_generation();
    let watched = HashSet::from(["payments/mod.rs".to_owned()]);
    app.reload_diff(Some(&watched), false);
    app.reload_diff(Some(&watched), false);
    assert_eq!(
        app.projections.as_ref().unwrap().latest_worker_generation(),
        gen_before_burst
    );
    assert!(app.projections.as_ref().unwrap().is_indexing_or_pending());
    assert!(!app.projections.as_mut().unwrap().flush_due_watch_refresh(
        Instant::now(),
        &mut app.state,
        app.backend,
    ));
    assert_eq!(
        app.projections.as_ref().unwrap().latest_worker_generation(),
        gen_before_burst
    );
    let flushed = app.projections.as_mut().unwrap().flush_due_watch_refresh(
        Instant::now() + projection::IMPACT_WATCH_DEBOUNCE,
        &mut app.state,
        app.backend,
    );
    assert!(flushed);
    assert_eq!(
        app.projections.as_ref().unwrap().latest_worker_generation(),
        gen_before_burst + 1
    );

    // Watch reload while in Code Diff queues a pending refresh; returning to Impact flushes immediately.
    app.handle_event(key(KeyCode::Char(','), KeyModifiers::NONE), screen);
    assert!(!app.is_impact_active());
    let gen_in_code_diff = app.projections.as_ref().unwrap().latest_worker_generation();
    app.reload_diff(Some(&watched), false);
    assert!(app
        .projections
        .as_ref()
        .unwrap()
        .has_pending_watch_refresh());
    assert_eq!(
        app.projections.as_ref().unwrap().latest_worker_generation(),
        gen_in_code_diff
    );
    app.handle_event(key(KeyCode::Char('.'), KeyModifiers::NONE), screen);
    assert!(app.is_impact_active());
    assert!(!app
        .projections
        .as_ref()
        .unwrap()
        .has_pending_watch_refresh());
    assert_eq!(
        app.projections.as_ref().unwrap().latest_worker_generation(),
        gen_in_code_diff + 1
    );

    // 12f. Stepping stacked commits via `navigate_stacked_commit` resets Impact state and enqueues one job.
    let head_sha = backend.resolve_ref("HEAD").unwrap();
    app.state.session.enter_stacked_mode(
        vec![
            StackedEntry::Commit(crate::vcs::StackedCommitInfo {
                commit_id: head_sha.clone(),
                short_id: head_sha[..7].to_owned(),
                change_id: None,
                summary: "init".to_owned(),
            }),
            StackedEntry::WorkingTree,
        ],
        0,
    );
    app.projections
        .as_mut()
        .unwrap()
        .navigator
        .viewed_slices
        .insert((ImpactTier::HighBlastRadius, "payments/mod.rs".to_owned()));
    let gen_before_step = app.projections.as_ref().unwrap().latest_worker_generation();
    assert!(app.navigate_stacked_commit(1));
    assert!(app
        .projections
        .as_ref()
        .unwrap()
        .navigator
        .viewed_slices
        .is_empty());
    assert_eq!(
        app.projections.as_ref().unwrap().latest_worker_generation(),
        gen_before_step + 1
    );
    app.state.session.exit_stacked_mode();

    // 12g. Refresh failure while a model is already loaded keeps the loaded model and view intact.
    app.projections.as_mut().unwrap().set_model_for_test(model);
    app.projections
        .as_mut()
        .unwrap()
        .set_refresh_error_for_test("syntax error mid-edit");
    app.draw(&mut terminal).unwrap();
    let refresh_err_txt = terminal_text(&terminal);
    assert!(refresh_err_txt.contains("[1] Impact"));
    assert!(refresh_err_txt.contains("payments/mod.rs"));
    assert!(!refresh_err_txt.contains("Impact analysis unavailable"));

    // 13. Missing-indexer error state displays gracefully in Visual mode and disables `e` when no slice is active.
    app.projections
        .as_mut()
        .unwrap()
        .set_error_for_test("Impact analysis needs `rust-analyzer` for Rust. Install it with: `rustup component add rust-analyzer`");
    assert_eq!(app.active_external_filename(), None);
    assert!(matches!(
        app.handle_event(key(KeyCode::Char('e'), KeyModifiers::NONE), screen),
        LoopAction::Continue
    ));
    app.draw(&mut terminal).unwrap();
    let err_txt = terminal_text(&terminal);
    assert!(err_txt.contains("Impact analysis unavailable"));
    assert!(err_txt.contains("rustup component add rust-analyzer"));
}

#[test]
fn test_impact_job_resolves_empty_before_for_unborn_git_head() {
    use crate::vcs::test_utils::git;
    use crate::vcs::{GitBackend, TreeRef};

    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init"]);
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();

    let backend = GitBackend::new(dir.path()).expect("git backend");
    let query = DiffQuery::default();
    let (diffs, source) = load_lazy_file_diffs(&query, &backend);
    let session =
        RepoSession::for_repo_lazy(query, DiffSettings::default(), diffs, source, &backend);
    let mut state = AppState::from_session(session, UiSettings::default(), true, None);
    let proj = ProjectionSession::new(ProjectionLaunchConfig {
        enabled: true,
        ..ProjectionLaunchConfig::default()
    });
    let job = proj.build_impact_job(&mut state, &backend);
    assert_eq!(job.before_ref, TreeRef::Empty);
    assert_eq!(job.after_ref, TreeRef::WorkingTree);
}

#[cfg(feature = "jj")]
#[test]
fn test_impact_job_resolves_real_endpoints_for_jj_eager_diffs() {
    use crate::vcs::test_utils::{jj, JjRepoGuard};
    use crate::vcs::{JjBackend, TreeRef};

    let Some(repo) = JjRepoGuard::new() else {
        return;
    };
    let proj = ProjectionSession::new(ProjectionLaunchConfig {
        enabled: true,
        ..ProjectionLaunchConfig::default()
    });

    // Fresh jj repo before any commit: `@-` resolves to jj's all-zero virtual root(),
    // which must map to `TreeRef::Empty` rather than being passed to Git.
    std::fs::create_dir_all(repo.dir.join("src")).unwrap();
    std::fs::write(repo.dir.join("src/lib.rs"), "pub fn f() -> i32 { 1 }\n").unwrap();
    assert!(jj(&repo.dir, &["status"]));
    let fresh_backend = JjBackend::new(&repo.dir).expect("jj backend");
    let fresh_query = DiffQuery::default();
    let (fresh_diffs, fresh_source) = load_lazy_file_diffs(&fresh_query, &fresh_backend);
    let fresh_session = RepoSession::for_repo_lazy(
        fresh_query,
        DiffSettings::default(),
        fresh_diffs,
        fresh_source,
        &fresh_backend,
    );
    let mut fresh_state = AppState::from_session(fresh_session, UiSettings::default(), true, None);
    let fresh_job = proj.build_impact_job(&mut fresh_state, &fresh_backend);
    assert_eq!(fresh_job.before_ref, TreeRef::Empty);
    assert_eq!(fresh_job.after_ref, TreeRef::WorkingTree);

    // After committing, `@-` resolves to a real Git commit OID.
    assert!(jj(&repo.dir, &["commit", "-m", "init"]));
    std::fs::write(repo.dir.join("src/lib.rs"), "pub fn f() -> i32 { 2 }\n").unwrap();
    assert!(jj(&repo.dir, &["status"]));

    let backend = JjBackend::new(&repo.dir).expect("jj backend");
    let expected_parent = backend.resolve_ref("@-").expect("resolve @-");
    let query = DiffQuery::default();
    let (diffs, source) = load_lazy_file_diffs(&query, &backend);
    let session =
        RepoSession::for_repo_lazy(query, DiffSettings::default(), diffs, source, &backend);
    let mut state = AppState::from_session(session, UiSettings::default(), true, None);
    assert!(matches!(state.session.diff_source, DiffSource::Eager));

    let job = proj.build_impact_job(&mut state, &backend);
    assert_eq!(job.before_ref, TreeRef::Commit(expected_parent));
    assert_eq!(job.after_ref, TreeRef::WorkingTree);
}
