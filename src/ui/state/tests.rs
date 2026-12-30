use std::collections::BTreeSet;

use tempfile::TempDir;

use super::*;
use crate::diff::{DiffSide, LineStats};
use crate::review::{
    diff_fingerprint, AnnotationTarget, Comment, CommentState, ReviewTarget, ViewedFileState,
    ViewedScope,
};

fn make_file_diff(filename: &str) -> FileDiff {
    FileDiff::from_contents(filename.to_string(), String::new(), "content\n".to_string())
}

fn line_target(line: usize) -> AnnotationTarget {
    AnnotationTarget::LineRange {
        side: DiffSide::New,
        start_line: line,
        end_line: line,
    }
}

#[test]
fn test_focus_selection_and_sidebar_ordering() {
    let diffs = vec![
        make_file_diff("src/main.rs"),
        make_file_diff("src/lib.rs"),
        make_file_diff("README.md"),
    ];
    let focused = AppState::new(diffs, Some("src/lib.rs"));
    assert_eq!(
        focused.session.file_diffs[focused.current_file].filename,
        "src/lib.rs"
    );
    assert!(matches!(
        focused.sidebar_item_at_visible(focused.sidebar_selected),
        Some(SidebarItem::File { file_index, .. }) if *file_index == focused.current_file
    ));

    let sorted = AppState::new(
        vec![make_file_diff("bbb.rs"), make_file_diff("aaa.rs")],
        None,
    );
    assert_eq!(
        sorted.session.file_diffs[sorted.current_file].filename,
        "aaa.rs"
    );

    let fallback = AppState::new(
        vec![make_file_diff("bbb.rs"), make_file_diff("aaa.rs")],
        Some("nonexistent.rs"),
    );
    assert_eq!(
        fallback.session.file_diffs[fallback.current_file].filename,
        "aaa.rs"
    );

    let empty = AppState::new(vec![], Some("any.rs"));
    assert_eq!(empty.current_file, 0);
    assert!(empty.session.file_diffs.is_empty());
}

#[test]
fn test_new_comments_are_queued_until_marked_sent() {
    let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
    let (thread_id, comment_id) =
        state.add_thread("a.rs".to_string(), line_target(1), "first".to_string());
    state.add_thread(
        "a.rs".to_string(),
        AnnotationTarget::File,
        "second".to_string(),
    );
    state.add_thread_with_state(
        "a.rs".to_string(),
        AnnotationTarget::File,
        "unfinished draft".to_string(),
        CommentState::Draft,
    );

    assert_eq!(state.session.queued_count(), 2);
    assert_eq!(state.session.draft_count(), 1);
    assert!(!state.session.threads[0].awaiting_agent());
    assert_eq!(
        state
            .session
            .queued_text_for_agent(Some((&thread_id, &comment_id))),
        (
            format!(
                "## Thread {thread_id} · a.rs line 1 (RIGHT)\n\n```\ncontent\n```\n\nyou: first"
            ),
            false,
        )
    );
    let (all_queued, has_earlier) = state.session.queued_text_for_agent(None);
    assert!(!has_earlier);
    assert_eq!(all_queued.matches("## Thread ").count(), 2);
    assert!(!all_queued.contains("unfinished draft"));

    assert_eq!(state.session.mark_sent(Some((&thread_id, &comment_id))), 1);
    assert_eq!(state.session.queued_count(), 1);

    let follow_up_id = state
        .add_reply(&thread_id, "and this?".to_string())
        .expect("reply");
    assert_eq!(
        state
            .session
            .queued_text_for_agent(Some((&thread_id, &follow_up_id))),
        (
            format!(
                "## Thread {thread_id} · a.rs line 1 (RIGHT) · awaiting your reply · earlier comments: 1\n\nyou: and this?"
            ),
            true,
        )
    );
    assert_eq!(
        state.session.mark_sent(Some((&thread_id, &follow_up_id))),
        1
    );
    assert!(state.session.threads[0].awaiting_agent());
    assert_eq!(
        state.session.format_threads_for_export(true),
        "**a.rs**\n\nsecond"
    );
    assert!(!state
        .session
        .format_threads_for_export(false)
        .contains("unfinished draft"));

    assert_eq!(state.session.mark_sent(None), 1);
    assert_eq!(state.session.mark_sent(None), 0);
    assert_eq!(state.session.draft_count(), 1);
}

#[test]
fn test_promoting_and_sending_older_draft_advances_latest_comment_past_agent_reply() {
    let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
    let (thread_id, _) =
        state.add_thread("a.rs".to_string(), line_target(1), "initial".to_string());
    state.session.mark_sent(None);
    state.session.threads[0].comments[0].created_at = 50;

    let draft_id = state
        .add_reply_with_state(
            &thread_id,
            "draft question".to_string(),
            CommentState::Draft,
        )
        .expect("draft reply");
    state.session.threads[0]
        .comments
        .iter_mut()
        .find(|comment| comment.id == draft_id)
        .expect("draft comment")
        .created_at = 100;

    let mut reply = Comment::agent("earlier answer".to_string(), "agy".to_string());
    reply.created_at = 200;
    state.session.threads[0].add_agent_reply(reply);
    assert_eq!(
        state.session.threads[0]
            .latest_comment()
            .map(|comment| comment.body.as_str()),
        Some("earlier answer")
    );

    state.session.update_comment(
        &thread_id,
        &draft_id,
        "final question",
        CommentState::Queued,
    );
    assert_eq!(state.session.mark_sent(Some((&thread_id, &draft_id))), 1);

    let thread = &state.session.threads[0];
    assert!(thread.awaiting_agent());
    assert_eq!(
        thread.latest_comment().map(|comment| comment.body.as_str()),
        Some("final question")
    );
    assert!(thread.last_activity_at() > 200);
}

#[test]
fn test_hunks_only_view_keeps_thread_lines_and_top_line_when_toggled() {
    let numbered = |changed: usize| -> String {
        (1..=100)
            .map(|line| {
                if line == changed {
                    format!("changed {line}\n")
                } else {
                    format!("line {line}\n")
                }
            })
            .collect()
    };
    let mut state = AppState::new(
        vec![FileDiff::from_contents(
            "a.rs".to_string(),
            numbered(0),
            numbered(50),
        )],
        None,
    );
    let top_line = |state: &AppState| {
        state.session.side_by_side_ref()[state.scroll as usize].line_number(DiffSide::New)
    };

    assert_eq!(state.total_lines(), 9);
    assert_eq!(
        state.session.line_stats(),
        LineStats {
            added: 1,
            removed: 1
        }
    );

    state.set_hunks_only(false, 20);
    assert_eq!((state.total_lines(), top_line(&state)), (100, Some(46)));
    state.set_hunks_only(true, 20);
    assert_eq!((state.total_lines(), state.scroll), (9, 0));

    let (thread_id, _) = state.add_thread("a.rs".to_string(), line_target(90), "why?".to_string());
    assert_eq!(state.total_lines(), 11);
    state.scroll = 9;
    assert_eq!(top_line(&state), Some(90));

    state.set_hunks_only(false, 0);
    assert_eq!(state.total_lines(), 100);
    assert_eq!(top_line(&state), Some(90));
    assert_eq!(state.get_hunks().len(), 1);

    state.set_hunks_only(true, 0);
    assert_eq!(top_line(&state), Some(90));
    assert_eq!(state.get_hunks().len(), 1);

    state.remove_thread(&thread_id);
    assert_eq!(state.total_lines(), 9);
}

#[test]
fn test_replying_reopens_thread_and_open_thread_wins_over_resolved() {
    let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
    let (older_id, _) = state.add_thread("a.rs".to_string(), line_target(1), "first".to_string());
    state.toggle_thread_resolved(&older_id);
    assert!(state.session.threads[0].resolved);

    let (newer_id, _) = state.add_thread("a.rs".to_string(), line_target(1), "second".to_string());
    let found = |state: &AppState| {
        state
            .session
            .thread_at("a.rs", &line_target(1), true)
            .map(|t| t.id.clone())
    };
    assert_eq!(found(&state), Some(newer_id.clone()));

    state.toggle_thread_resolved(&newer_id);
    assert_eq!(found(&state), Some(older_id.clone()));

    state.add_reply(&older_id, "one more thing".to_string());
    assert!(!state.session.threads[0].resolved);
}

#[test]
fn test_threads_persist_and_pick_up_external_replies() {
    let dir = TempDir::new().unwrap();
    let target = ReviewTarget::branch("main");
    let open_state = || {
        let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
        state.open_review_store(
            ReviewStore::for_repository(dir.path(), target.clone()).unwrap(),
            None,
        );
        state
    };
    let mut state = open_state();
    let (thread_id, _) = state.add_thread("a.rs".to_string(), line_target(1), "why?".to_string());
    state.session.mark_sent(None);
    assert_eq!(
        state.session.threads[0].anchor_text.as_deref(),
        Some("content")
    );
    let bodies = |state: &AppState| -> Vec<String> {
        state.session.threads[0]
            .comments
            .iter()
            .map(|c| c.body.clone())
            .collect()
    };
    let reply_as_agent = |body: &str| {
        ReviewStore::for_repository(dir.path(), target.clone())
            .unwrap()
            .update(None, |review| {
                review.threads[0]
                    .add_agent_reply(Comment::agent(body.to_string(), "pi".to_string()));
            })
            .unwrap();
    };

    reply_as_agent("because");
    assert!(state.reload_review_if_changed(None, true));
    assert_eq!(bodies(&state), vec!["why?", "because"]);

    reply_as_agent("and also");
    state.add_reply(&thread_id, "ok".to_string());
    assert_eq!(bodies(&state), vec!["why?", "because", "and also", "ok"]);
    assert_eq!(
        bodies(&open_state()),
        vec!["why?", "because", "and also", "ok"]
    );

    // External viewed update and `clear()` refresh viewed files/hunks when `sync_viewed_files` is true,
    // while `sync_viewed_files = false` (PR mode) preserves in-memory `viewed_files`.
    let mut peer = open_state();
    peer.ensure_cache();
    let hunk0_fp = peer.session.hunk_fingerprint(0).unwrap().clone();
    peer.set_files_viewed(&[0], true, None);
    assert!(peer.session.toggle_hunk_viewed(0, hunk0_fp.clone(), None));

    assert!(state.reload_review_if_changed(None, true));
    assert!(state.session.viewed_files.contains(&0));
    assert!(state
        .session
        .viewed_hunks
        .get("a.rs")
        .is_some_and(|hunks| hunks.contains(&hunk0_fp)));

    ReviewStore::for_repository(dir.path(), target.clone())
        .unwrap()
        .clear()
        .unwrap();
    assert!(state.reload_review_if_changed(None, true));
    assert!(state.session.threads.is_empty());
    assert!(state.session.viewed_files.is_empty());
    assert!(state.session.viewed_hunks.is_empty());

    // With `sync_viewed_files = false` (PR mode), external clear drops hunks but leaves GitHub-synced `viewed_files`.
    let mut peer_pr = open_state();
    peer_pr.set_files_viewed(&[0], true, None);
    assert!(peer_pr.session.toggle_hunk_viewed(0, hunk0_fp, None));
    let mut pr_state = open_state();
    pr_state.session.viewed_files.insert(0);
    ReviewStore::for_repository(dir.path(), target)
        .unwrap()
        .clear()
        .unwrap();
    assert!(pr_state.reload_review_if_changed(None, false));
    assert!(pr_state.session.viewed_files.contains(&0));
    assert!(pr_state.session.viewed_hunks.is_empty());
}

#[test]
fn test_reload_marks_removed_file_threads_outdated() {
    let mut state = AppState::new(vec![make_file_diff("a.rs")], None);
    state.add_thread("a.rs".to_string(), line_target(1), "first".to_string());
    state.reload(vec![make_file_diff("b.rs")], None);
    assert_eq!(state.session.threads.len(), 1);
    assert!(state.session.threads[0].outdated);
}

#[test]
fn test_reload_keeps_sidebar_cursor_on_its_item_until_the_item_is_gone() {
    let selected_path = |state: &AppState| {
        state
            .sidebar_item_at_visible(state.sidebar_selected)
            .map(|item| item.path().to_string())
    };
    let mut state = AppState::new(
        vec![
            make_file_diff("b.rs"),
            make_file_diff("c.rs"),
            make_file_diff("d.rs"),
        ],
        None,
    );
    assert_eq!(selected_path(&state).as_deref(), Some("b.rs"));
    state.sidebar_selected = 2;
    state.sidebar_scroll = 1;

    // A file added above shifts every row: the cursor follows its item and stays on the
    // same screen row.
    state.reload(
        vec![
            make_file_diff("a.rs"),
            make_file_diff("b.rs"),
            make_file_diff("c.rs"),
            make_file_diff("d.rs"),
        ],
        Some(&HashSet::from(["a.rs".to_string()])),
    );
    assert_eq!(selected_path(&state).as_deref(), Some("d.rs"));
    assert_eq!(state.sidebar_scroll, 2);
    assert_eq!(
        state.session.file_diffs[state.current_file].filename,
        "b.rs"
    );

    // Wheel-scrolled past the cursor: a reload that moves no row leaves the scroll alone.
    state.sidebar_selected = 0;
    state.sidebar_scroll = 3;
    state.reload(
        vec![
            make_file_diff("a.rs"),
            make_file_diff("b.rs"),
            make_file_diff("c.rs"),
            make_file_diff("d.rs"),
        ],
        None,
    );
    assert_eq!(selected_path(&state).as_deref(), Some("a.rs"));
    assert_eq!(state.sidebar_scroll, 3);

    state.sidebar_selected = 3;
    state.reload(vec![make_file_diff("a.rs"), make_file_diff("b.rs")], None);
    assert_eq!(selected_path(&state).as_deref(), Some("b.rs"));

    // A file replaced by a directory of the same name yields two rows with one path.
    let file_and_same_named_dir = || {
        vec![
            make_file_diff("config"),
            make_file_diff("config/settings.toml"),
        ]
    };
    state.reload(file_and_same_named_dir(), None);
    let directory_row = state.sidebar_visible_index_for_dir("config").unwrap();
    state.sidebar_selected = directory_row;
    state.reload(file_and_same_named_dir(), None);
    assert_eq!(state.sidebar_selected, directory_row);
}

fn python_file_diff(filename: &str, old_content: &str) -> FileDiff {
    FileDiff::from_contents(
        filename.to_string(),
        old_content.to_string(),
        format!("{old_content}added = True\n"),
    )
}

fn small_python_source() -> String {
    "def f():\n    return 1\n".to_string()
}

fn large_python_source() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for n in 0..60_000 {
        let _ = writeln!(out, "value_{n} = {n}");
    }
    out
}

#[test]
fn test_large_files_skip_whole_file_parsing_and_drop_stale_trees() {
    let mut state = AppState::new(
        vec![
            python_file_diff("a_small.py", &small_python_source()),
            python_file_diff("b_large.py", &large_python_source()),
        ],
        None,
    );

    assert!(!state.session.file_is_too_large_to_parse(state.current_file));
    assert!(!state.get_highlighters().1.is_empty());
    assert!(state.session.syntax_tree(0, DiffSide::New).is_some());

    state.select_file(1);
    assert!(state.session.file_is_too_large_to_parse(state.current_file));
    let (old_hl, new_hl) = state.get_highlighters();
    assert!(old_hl.is_empty() && new_hl.is_empty());
    assert!(state.session.syntax_tree(1, DiffSide::Old).is_none());
    assert!(state.session.syntax_tree(1, DiffSide::New).is_none());

    let mut growing = AppState::new(vec![python_file_diff("a.py", &small_python_source())], None);
    assert!(growing.session.syntax_tree(0, DiffSide::New).is_some());
    growing.reload(vec![python_file_diff("a.py", &large_python_source())], None);
    growing.ensure_cache();
    assert!(growing.session.syntax_tree(0, DiffSide::Old).is_none());
    assert!(growing.session.syntax_tree(0, DiffSide::New).is_none());
}

#[test]
fn test_reload_clamps_focused_hunk_when_hunks_shrink() {
    let two_hunks = FileDiff::from_contents(
        "a.rs".to_string(),
        "a1\n".to_string() + &"same\n".repeat(12) + "b1\n",
        "a2\n".to_string() + &"same\n".repeat(12) + "b2\n",
    );
    let one_hunk = FileDiff::from_contents(
        "a.rs".to_string(),
        "a1\n".to_string() + &"same\n".repeat(12) + "b1\n",
        "a2\n".to_string() + &"same\n".repeat(12) + "b1\n",
    );

    let mut state = AppState::new(vec![two_hunks], None);
    assert_eq!(state.get_hunks().len(), 2);
    state.diff_focus = Some(DiffFocus::Hunk(1));

    state.reload(vec![one_hunk], None);
    assert_eq!(state.get_hunks().len(), 1);
    assert_eq!(state.focused_hunk(), Some(0));

    let no_hunks = FileDiff::from_contents(
        "a.rs".to_string(),
        "same\n".to_string(),
        "same\n".to_string(),
    );
    state.reload(vec![no_hunks], None);
    assert_eq!(state.diff_focus, None);
}

#[test]
fn test_reload_unmarks_changed_files_in_review_store_and_handles_corrupt_store() {
    let state_dir = TempDir::new().unwrap();
    let repo_dir = TempDir::new().unwrap();
    let diff_a = |new: &str| {
        FileDiff::from_contents("a.rs".to_string(), "old a\n".to_string(), new.to_string())
    };
    let diff_b = |new: &str| {
        FileDiff::from_contents("b.rs".to_string(), "old b\n".to_string(), new.to_string())
    };
    let target = ReviewTarget::branch("main");

    let mut state = AppState::new(vec![diff_a("v1\n"), diff_b("v1\n")], None);
    state.open_review_store(
        ReviewStore::in_state_dir(state_dir.path(), repo_dir.path(), target.clone()),
        None,
    );
    state.ensure_cache();
    let hunk0_fp = state.session.hunk_fingerprint(0).unwrap().clone();
    state.set_files_viewed(&[0, 1], true, None);
    assert!(state.session.toggle_hunk_viewed(0, hunk0_fp, None));

    // Watch reload with `a.rs` modified unmarks the file and invalidates the modified hunk.
    state.reload(
        vec![diff_a("v2\n"), diff_b("v1\n")],
        Some(&HashSet::from(["a.rs".to_string()])),
    );
    assert!(!state.session.viewed_files.contains(&0));
    assert!(!state.session.viewed_hunks.contains_key("a.rs"));
    assert!(state.session.viewed_files.contains(&1));

    // Manual reload (`changed_files = None`) detects content change on `b.rs` via fingerprint.
    state.reload(vec![diff_a("v2\n"), diff_b("v2\n")], None);
    assert!(!state.session.viewed_files.contains(&1));

    // Corrupt/newer schema version records error without breaking in-memory toggles.
    let store = ReviewStore::in_state_dir(state_dir.path(), repo_dir.path(), target);
    store
        .update(None, |review| {
            review.viewed.set_file_state(
                ViewedScope::Files,
                "a.rs".to_string(),
                ViewedFileState {
                    fingerprint: diff_fingerprint("old a\n", "v1\n"),
                    viewed: true,
                    hunks: BTreeSet::new(),
                },
            );
        })
        .unwrap();
    let reviews_dir = std::fs::read_dir(state_dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("reviews");
    let review_json = std::fs::read_dir(&reviews_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .unwrap();
    let newer = std::fs::read_to_string(&review_json)
        .unwrap()
        .replace("\"version\": 2", "\"version\": 99");
    std::fs::write(&review_json, &newer).unwrap();

    let mut bad_state = AppState::new(vec![diff_a("v1\n")], None);
    bad_state.open_review_store(store, None);
    assert!(bad_state
        .session
        .review_store_error
        .as_deref()
        .is_some_and(|err| err.contains("schema version 99")));
    bad_state.set_files_viewed(&[0], true, None);
    assert!(bad_state.session.viewed_files.contains(&0));
    assert_eq!(std::fs::read_to_string(&review_json).unwrap(), newer);
}

#[test]
fn test_unviewed_only_filters_viewed_files_and_empty_dirs_preserving_collapsed() {
    let make_diffs = || {
        vec![
            make_file_diff("README.md"),
            make_file_diff("collapsed/x.rs"),
            make_file_diff("nested/deep/file.rs"),
            make_file_diff("src/a.rs"),
            make_file_diff("src/b.rs"),
            make_file_diff("tests/t1.rs"),
            make_file_diff("tests/t2.rs"),
        ]
    };
    let mut state = AppState::new(make_diffs(), None);
    let visible_paths = |state: &AppState| -> Vec<String> {
        state
            .sidebar_visible
            .iter()
            .map(|&idx| state.sidebar_items[idx].path().to_string())
            .collect()
    };
    let file_idx = |state: &AppState, path: &str| {
        state
            .session
            .file_diffs
            .iter()
            .position(|d| d.filename == path)
            .unwrap()
    };

    state.toggle_directory("collapsed");
    let viewed = [
        file_idx(&state, "src/a.rs"),
        file_idx(&state, "tests/t1.rs"),
        file_idx(&state, "tests/t2.rs"),
    ];
    state.set_files_viewed(&viewed, true, None);
    state.sidebar_scroll = 5;
    state.set_unviewed_only(true);
    assert!(state.sidebar_scroll <= state.sidebar_selected);

    assert_eq!(state.session.unviewed_file_count(), 4);
    assert_eq!(
        visible_paths(&state),
        vec![
            "README.md",
            "collapsed",
            "nested/deep",
            "nested/deep/file.rs",
            "src",
            "src/b.rs",
        ]
    );

    let rest = [
        file_idx(&state, "README.md"),
        file_idx(&state, "collapsed/x.rs"),
        file_idx(&state, "nested/deep/file.rs"),
        file_idx(&state, "src/b.rs"),
    ];
    state.set_files_viewed(&rest, true, None);
    assert_eq!(state.session.unviewed_file_count(), 0);
    assert!(state.sidebar_visible.is_empty());
    assert_eq!(state.sidebar_selected, 0);
    assert_eq!(state.sidebar_scroll, 0);

    // Reloading with a changed file unmarks it and makes it reappear in the filtered tree.
    state.reload(
        make_diffs(),
        Some(&HashSet::from(["tests/t1.rs".to_string()])),
    );
    assert_eq!(visible_paths(&state), vec!["tests", "tests/t1.rs"]);

    // Disabling the filter restores all items while keeping manual `collapsed_dirs`.
    state.set_unviewed_only(false);
    assert!(visible_paths(&state).contains(&"tests/t2.rs".to_string()));
    assert!(visible_paths(&state).contains(&"collapsed".to_string()));
    assert!(!visible_paths(&state).contains(&"collapsed/x.rs".to_string()));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end navigation stops scenario across hunks and threads"
)]
fn test_nav_stops_links_single_hunk_thread_and_exposes_standalone_outdated_multi_and_new_file_threads(
) {
    use std::fmt::Write;
    let mut old = String::new();
    for n in 1..=40 {
        let _ = writeln!(old, "line {n}");
    }
    let new = old
        .replace(
            "line 5\nline 6\nline 7\n",
            "changed 5\nchanged 6\nchanged 7\n",
        )
        .replace("line 35\n", "changed 35\n");
    let mut new_file_content = String::new();
    for n in 1..=30 {
        let _ = writeln!(new_file_content, "new line {n}");
    }

    let mut state = AppState::new(
        vec![
            FileDiff::from_contents("mod.rs".to_string(), old, new),
            FileDiff::from_contents("added.rs".to_string(), String::new(), new_file_content),
        ],
        Some("mod.rs"),
    );

    let stop_focuses = |state: &mut AppState| -> Vec<DiffFocus> {
        state
            .get_nav_stops()
            .into_iter()
            .map(|stop| stop.focus)
            .collect()
    };

    // Baseline: 2 hunks, no threads.
    assert_eq!(
        stop_focuses(&mut state),
        vec![DiffFocus::Hunk(0), DiffFocus::Hunk(1)]
    );

    // 1 open thread inside hunk 0 is linked -> no duplicate stop.
    let (hunk0_t1, _) = state.add_thread("mod.rs".to_string(), line_target(5), "hunk 0 a".into());
    assert_eq!(
        stop_focuses(&mut state),
        vec![DiffFocus::Hunk(0), DiffFocus::Hunk(1)]
    );
    assert_eq!(
        state.linked_thread_for_hunk(0).map(|t| t.id.as_str()),
        Some(hunk0_t1.as_str())
    );

    // Adding a 2nd open thread on hunk 0 exposes [Hunk(0), t1, t2] even when t1 starts on hunk 0's first line.
    let (hunk0_t2, _) = state.add_thread("mod.rs".to_string(), line_target(7), "hunk 0 b".into());
    assert_eq!(
        stop_focuses(&mut state),
        vec![
            DiffFocus::Hunk(0),
            DiffFocus::Thread(hunk0_t1.clone()),
            DiffFocus::Thread(hunk0_t2.clone()),
            DiffFocus::Hunk(1),
        ]
    );
    assert!(state.linked_thread_for_hunk(0).is_none());

    // File-level thread sorts first; unchanged-line & displayed outdated threads appear in row order;
    // outdated thread past EOF (not displayed) is excluded.
    let (file_t, _) = state.add_thread(
        "mod.rs".to_string(),
        AnnotationTarget::File,
        "file note".into(),
    );
    let (outdated_shown, _) = state.add_thread(
        "mod.rs".to_string(),
        line_target(20),
        "outdated shown".into(),
    );
    state
        .session
        .threads
        .iter_mut()
        .find(|t| t.id == outdated_shown)
        .unwrap()
        .outdated = true;
    let (outdated_eof, _) =
        state.add_thread("mod.rs".to_string(), line_target(999), "past eof".into());
    state
        .session
        .threads
        .iter_mut()
        .find(|t| t.id == outdated_eof)
        .unwrap()
        .outdated = true;

    assert_eq!(
        stop_focuses(&mut state),
        vec![
            DiffFocus::Thread(file_t.clone()),
            DiffFocus::Hunk(0),
            DiffFocus::Thread(hunk0_t1.clone()),
            DiffFocus::Thread(hunk0_t2.clone()),
            DiffFocus::Thread(outdated_shown.clone()),
            DiffFocus::Hunk(1),
        ]
    );

    // Resolving one of hunk 0's threads hides it from stops and re-links the remaining sole thread.
    state.toggle_thread_resolved(&hunk0_t1);
    assert_eq!(
        stop_focuses(&mut state),
        vec![
            DiffFocus::Thread(file_t),
            DiffFocus::Hunk(0),
            DiffFocus::Thread(outdated_shown),
            DiffFocus::Hunk(1),
        ]
    );

    // New file: without threads, keeps single Hunk(0); with threads, steps directly through threads.
    let added_idx = state
        .session
        .file_diffs
        .iter()
        .position(|d| d.filename == "added.rs")
        .unwrap();
    state.select_file(added_idx);
    assert_eq!(state.diff_focus, Some(DiffFocus::Hunk(0)));
    assert_eq!(stop_focuses(&mut state), vec![DiffFocus::Hunk(0)]);

    let (added_t1, _) = state.add_thread("added.rs".to_string(), line_target(4), "top".into());
    let (added_t2, _) = state.add_thread("added.rs".to_string(), line_target(25), "bottom".into());
    state.select_file(added_idx);
    assert_eq!(state.scroll, 0);
    assert_eq!(state.diff_focus, None);
    assert_eq!(
        stop_focuses(&mut state),
        vec![DiffFocus::Thread(added_t1), DiffFocus::Thread(added_t2)]
    );
}

#[test]
fn test_switching_files_reuses_cache_and_hunks_only_rebuilds_diff_only() {
    let f0_old = "fn a() {\n    let x = 1;\n}\n".to_string() + &"// pad\n".repeat(20);
    let f0_new = "fn a() {\n    let x = 2;\n}\n".to_string() + &"// pad\n".repeat(20);
    let f1_old = "fn b() {\n    let y = 1;\n}\n".to_string() + &"// pad\n".repeat(20);
    let f1_new = "fn b() {\n    let y = 2;\n}\n".to_string() + &"// pad\n".repeat(20);
    let mut state = AppState::new(
        vec![
            FileDiff::from_contents("a.rs".into(), f0_old, f0_new),
            FileDiff::from_contents("b.rs".into(), f1_old, f1_new),
        ],
        None,
    );

    assert!(!state.get_highlighters().1.is_empty());
    assert_eq!(state.session.file_cache_presence(0), (true, true, true));
    let folded_rows_f0 = state.active_rows().len();

    // Switching to file 1 keeps file 0 cached; switching back reuses file 0.
    state.select_file(1);
    assert!(!state.get_highlighters().1.is_empty());
    assert_eq!(state.session.file_cache_presence(0), (true, true, true));
    assert_eq!(state.session.file_cache_presence(1), (true, true, true));

    // Toggle `hunks_only` on file 1: file 0's cached diff now has stale settings,
    // so switching back rebuilds its diff rows while keeping highlighters and trees.
    state.set_hunks_only(false, 20);
    assert!(!state.session.cached_diff_for(0));
    state.select_file(0);
    assert!(state.session.cached_diff_for(0));
    assert!(state.active_rows().len() > folded_rows_f0);
    assert_eq!(state.session.file_cache_presence(0), (true, true, true));
    assert!(state.session.highlighters_ref().is_some());
    assert!(state.session.syntax_tree(0, DiffSide::New).is_some());

    // Reload clears cached entries for all files.
    state.reload(
        vec![FileDiff::from_contents(
            "a.rs".into(),
            "fn a() {}\n".into(),
            "fn a2() {}\n".into(),
        )],
        None,
    );
    assert_eq!(state.session.file_cache_presence(1), (false, false, false));
}

#[test]
fn test_ensure_files_loaded_preserves_cache_for_already_loaded_files() {
    use crate::diff::{load_lazy_file_diffs, DiffQuery};
    use crate::vcs::test_utils::git;
    use crate::vcs::GitBackend;

    let dir = TempDir::new().unwrap();
    let p = dir.path();
    git(p, &["init"]);
    git(p, &["config", "user.email", "test@example.com"]);
    git(p, &["config", "user.name", "Test"]);
    std::fs::write(p.join("a.rs"), "fn a() { let x = 1; }\n").unwrap();
    std::fs::write(p.join("b.rs"), "fn b() { let y = 1; }\n").unwrap();
    git(p, &["add", "."]);
    git(p, &["commit", "-m", "init"]);
    std::fs::write(p.join("a.rs"), "fn a() { let x = 2; }\n").unwrap();
    std::fs::write(p.join("b.rs"), "fn b() { let y = 2; }\n").unwrap();

    let backend = GitBackend::new(p).unwrap();
    let query = DiffQuery::default();
    let (file_diffs, diff_source) = load_lazy_file_diffs(&query, &backend);
    let session = RepoSession::for_repo_lazy(
        query,
        DiffSettings::default(),
        file_diffs,
        diff_source,
        &backend,
    );
    let mut state =
        AppState::from_session_loaded(session, UiSettings::default(), true, None, &backend);
    let loaded_idx = state.current_file;
    let unloaded_idx = 1 - loaded_idx;
    assert!(state.session.file_diffs[loaded_idx].loaded);
    assert!(!state.session.file_diffs[unloaded_idx].loaded);

    assert!(!state.get_highlighters().1.is_empty());
    assert_eq!(
        state.session.file_cache_presence(loaded_idx),
        (true, true, true)
    );

    assert!(state
        .session
        .ensure_files_loaded(&[loaded_idx, unloaded_idx], &backend));
    assert!(state.session.file_diffs[unloaded_idx].loaded);
    assert!(state.session.has_cached_diff());
    assert_eq!(
        state.session.file_cache_presence(loaded_idx),
        (true, true, true)
    );
}
