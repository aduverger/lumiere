use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::*;
use crate::diff::{DiffSide, DEFAULT_TAB_WIDTH};
use crate::review::{AnnotationTarget, Comment, CommentState};
use crate::ui::keybindings::KeyBind;
use crate::ui::UiSettings;
use crate::vcs::{BranchRef, CommitReference};

fn drawn_with_editor(
    modal: &mut Modal,
    threads: &[Thread],
    editor: Option<&AnnotationEditor>,
    columns: u16,
    rows: u16,
) -> String {
    let mut terminal = Terminal::new(TestBackend::new(columns, rows)).expect("terminal");
    terminal
        .draw(|frame| modal.render(frame, &[], threads, editor))
        .expect("draw");
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(buffer::Cell::symbol)
        .collect::<Vec<_>>()
        .join("")
}

#[test]
fn test_the_help_shows_its_longest_row_in_full_when_the_terminal_has_room() {
    let description = "Comment on the selection, the hunk or the file, or reply to a thread";
    let sections = vec![
        KeyBindSection {
            title: "General",
            bindings: vec![KeyBind {
                key: "q".to_string(),
                description: "Quit",
            }],
        },
        KeyBindSection {
            title: "Threads",
            bindings: vec![
                KeyBind {
                    key: "{ / } or opt+up/down".to_string(),
                    description,
                },
                KeyBind {
                    key: "i".to_string(),
                    description: "Reply",
                },
            ],
        },
    ];
    let mut help = Modal::keybindings("Keybindings", sections, 0);
    let general_screen = drawn_with_editor(&mut help, &[], None, 120, 20);
    assert!(general_screen.contains("General"));
    assert!(general_screen.contains("Threads"));
    assert!(general_screen.contains("Quit"));
    assert!(!general_screen.contains(description));

    help.handle_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 20, &[]);
    let threads_screen = drawn_with_editor(&mut help, &[], None, 120, 20);
    assert!(threads_screen.contains(description));
    assert!(!threads_screen.contains("Quit"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    reason = "exercises j/k navigation across all modal variants"
)]
fn test_modals_use_standard_jk_navigation_and_thread_full_page_scrolling() {
    let mut select = Modal::select(
        PickerKind::Repository,
        "Pick",
        vec!["a".into(), "b".into(), "c".into()],
        0,
    );
    select.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        20,
        &[],
    );
    assert!(matches!(
        select.content,
        ModalContent::Select { selected: 1, .. }
    ));
    select.handle_input(
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        20,
        &[],
    );
    assert!(matches!(
        select.content,
        ModalContent::Select { selected: 0, .. }
    ));
    assert!(matches!(
        select.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::Selected {
            kind: PickerKind::Repository,
            index: 0,
        })
    ));

    let mut picker = Modal::file_picker(
        "Find File",
        vec![
            FilePickerItem {
                name: "a_b.rs".into(),
                file_index: 0,
                status: FileStatus::Modified,
                viewed: false,
            },
            FilePickerItem {
                name: "b.rs".into(),
                file_index: 1,
                status: FileStatus::Modified,
                viewed: false,
            },
        ],
    );
    picker.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        20,
        &[],
    );
    assert!(matches!(
        picker.content,
        ModalContent::FilePicker { selected: 1, .. }
    ));
    picker.handle_input(
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
        20,
        &[],
    );
    assert!(matches!(
        picker.content,
        ModalContent::FilePicker { selected: 0, .. }
    ));
    picker.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        20,
        &[],
    );
    picker.handle_input(
        KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE),
        20,
        &[],
    );
    assert!(matches!(
        picker.content,
        ModalContent::FilePicker { selected: 0, .. }
    ));
    assert!(matches!(
        picker.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::FileSelected(1))
    ));

    let t1 = Thread::new(
        "src/a.rs".into(),
        AnnotationTarget::File,
        None,
        Comment::human("first".into(), CommentState::Sent),
    );
    let t2 = Thread::new(
        "src/b.rs".into(),
        AnnotationTarget::File,
        None,
        Comment::human("second".into(), CommentState::Sent),
    );
    let list_threads = vec![t1.clone(), t2.clone()];
    let mut list = Modal::annotations(ThreadsTab::Open, None);
    list.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        20,
        &list_threads,
    );
    assert!(matches!(
        &list.content,
        ModalContent::Annotations(state) if state.selected_id.as_deref() == Some(t1.id.as_str())
    ));
    list.handle_input(
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        20,
        &list_threads,
    );
    assert!(matches!(
        &list.content,
        ModalContent::Annotations(state) if state.selected_id.as_deref() == Some(t2.id.as_str())
    ));

    let mut gs_lines = String::new();
    for n in 1..=40 {
        use std::fmt::Write;
        let _ = writeln!(gs_lines, "item {n}");
    }
    let gs = GlobalSearchModalState::new(
        &[FileDiff::from_contents(
            "a.rs".into(),
            String::new(),
            gs_lines,
        )],
        DEFAULT_TAB_WIDTH,
    );
    let mut search = Modal::global_search("Search", gs);
    search.handle_input(
        KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
        24,
        &[],
    );
    search.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        24,
        &[],
    );
    assert!(matches!(
        &search.content,
        ModalContent::GlobalSearch { state, .. } if state.selected == 1
    ));
    search.handle_input(
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL),
        24,
        &[],
    );
    assert!(matches!(
        &search.content,
        ModalContent::GlobalSearch { state, .. } if state.selected == 0
    ));
    search.handle_input(
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        24,
        &[],
    );
    let gs_half = match &search.content {
        ModalContent::GlobalSearch { state, .. } => state.selected,
        _ => unreachable!(),
    };
    search.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24, &[]);
    search.handle_input(
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        24,
        &[],
    );
    let gs_full = match &search.content {
        ModalContent::GlobalSearch { state, .. } => state.selected,
        _ => unreachable!(),
    };
    assert!(
        gs_full > gs_half,
        "GlobalSearch PageDown ({gs_full}) should exceed Ctrl+d ({gs_half})"
    );

    let mut thread = Thread::new(
        "src/app.rs".into(),
        AnnotationTarget::File,
        None,
        Comment::human(
            (1..=40)
                .map(|n| format!("row {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
            CommentState::Sent,
        ),
    );
    thread
        .comments
        .push(Comment::agent("end".into(), "pi".into()));
    let mut modal = Modal::thread_view(
        thread.id.clone(),
        DEFAULT_TAB_WIDTH,
        &UiSettings::default(),
        None,
    );
    drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 24);
    modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24, &[]);
    modal.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        24,
        &[],
    );
    let after_j = match &modal.content {
        ModalContent::ThreadView(v) => v.scroll,
        _ => unreachable!(),
    };
    assert_eq!(after_j, 1);
    modal.handle_input(
        KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        24,
        &[],
    );
    modal.handle_input(
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
        24,
        &[],
    );
    let after_half = match &modal.content {
        ModalContent::ThreadView(v) => v.scroll,
        _ => unreachable!(),
    };
    modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 24, &[]);
    modal.handle_input(
        KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        24,
        &[],
    );
    let after_full = match &modal.content {
        ModalContent::ThreadView(v) => v.scroll,
        _ => unreachable!(),
    };
    assert!(
        after_full > after_half,
        "PageDown ({after_full}) should exceed Ctrl+d ({after_half})"
    );
}

fn thread_view_fixture() -> Thread {
    let anchor = (1..=10)
        .map(|n| format!("let v{n} = {n};"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut thread = Thread::new(
        "src/app.rs".to_string(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 10,
            end_line: 19,
        },
        Some(anchor),
        Comment::human("comment-01 opening".to_string(), CommentState::Sent),
    );
    for i in 2..=8 {
        thread.comments.push(Comment::agent(
            format!("comment-{i:02} body line\nsecond line {i}"),
            "pi".to_string(),
        ));
    }
    thread
}

#[test]
#[expect(
    clippy::cognitive_complexity,
    reason = "exercises thread modal scrolling and editor docking lifecycle"
)]
fn test_thread_view_opens_at_bottom_scrolls_and_docks_editor() {
    let mut thread = thread_view_fixture();

    let mut modal = Modal::thread_view(
        thread.id.clone(),
        DEFAULT_TAB_WIDTH,
        &UiSettings::default(),
        None,
    );

    let initial = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 20);
    assert!(initial.contains("src/app.rs:L10-19 [new] · 8 comments"));
    assert!(initial.contains("comment-08 body line"));
    assert!(!initial.contains("comment-01 opening"));
    assert!(initial.contains("Reply... (i / enter)"));
    assert!(modal.editor_rect().is_none());
    let reply_rect = match &modal.content {
        ModalContent::ThreadView(view) => view.last_reply_box_rect.expect("reply rect"),
        _ => unreachable!(),
    };
    assert_eq!(
        modal.thread_reply_hit(reply_rect.x + 2, reply_rect.y + 1),
        Some(thread.id.as_str())
    );
    assert_eq!(modal.thread_reply_hit(0, 0), None);

    modal.handle_input(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE), 20, &[]);
    let at_top = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 20);
    assert!(at_top.contains("let v1 = 1;"));
    assert!(at_top.contains("let v8 = 8;"));
    assert!(!at_top.contains("let v9 = 9;"));
    assert!(at_top.contains("⋯ 2 more anchored lines (z)"));

    modal.handle_input(
        KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE),
        20,
        &[],
    );
    let back_at_bottom = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 20);
    assert!(back_at_bottom.contains("comment-08 body line"));

    let wheel_up = MouseEvent {
        kind: MouseEventKind::ScrollUp,
        column: 45,
        row: 10,
        modifiers: KeyModifiers::NONE,
    };
    assert!(modal.handle_mouse(wheel_up, 90, 20));
    let scrolled_up = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 20);
    assert!(!scrolled_up.contains("second line 8"));

    let press =
        |m: &mut Modal, code| m.handle_input(KeyEvent::new(code, KeyModifiers::NONE), 20, &[]);
    assert!(
        matches!(press(&mut modal, KeyCode::Char('i')), Some(ModalResult::ThreadReply { ref thread_id }) if thread_id == &thread.id)
    );
    assert!(
        matches!(press(&mut modal, KeyCode::Enter), Some(ModalResult::ThreadReply { ref thread_id }) if thread_id == &thread.id)
    );
    assert!(
        matches!(press(&mut modal, KeyCode::Char('x')), Some(ModalResult::ThreadToggleResolved { ref thread_id }) if thread_id == &thread.id)
    );
    assert!(
        matches!(press(&mut modal, KeyCode::Char('g')), Some(ModalResult::AnnotationJump { ref annotation_id }) if annotation_id == &thread.id)
    );
    assert!(matches!(
        press(&mut modal, KeyCode::Esc),
        Some(ModalResult::Dismissed)
    ));

    thread.comments.push(Comment::human(
        "unsent draft text".to_string(),
        CommentState::Draft,
    ));
    modal.pin_thread_to_bottom();
    let live_reply = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 24);
    assert!(live_reply.contains("unsent draft text"));
    assert!(live_reply.contains("Continue draft... (i / enter)"));

    thread.comments.last_mut().unwrap().state = CommentState::Queued;
    let queued_reply = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 24);
    assert!(queued_reply.contains("Edit queued comment... (i / enter)"));

    let editor = AnnotationEditor::for_thread(&thread);
    let with_editor = drawn_with_editor(
        &mut modal,
        std::slice::from_ref(&thread),
        Some(&editor),
        90,
        24,
    );
    assert!(modal.editor_rect().is_some());
    assert_eq!(
        modal.thread_reply_hit(reply_rect.x + 2, reply_rect.y + 1),
        None
    );
    assert!(with_editor.contains("Enter send"));
    assert!(with_editor.contains("comment-08 body line"));
    assert_eq!(with_editor.matches("unsent draft text").count(), 1);
}

#[test]
fn test_thread_modal_z_toggles_full_anchor_and_restores_scroll() {
    let thread = thread_view_fixture();
    let mut modal = Modal::thread_view(
        thread.id.clone(),
        DEFAULT_TAB_WIDTH,
        &UiSettings::default(),
        None,
    );

    let initial = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 20);
    assert!(initial.contains("comment-08 body line"));
    assert!(!initial.contains("let v10 = 10;"));

    let z = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE);
    assert!(modal
        .handle_input(z, 20, std::slice::from_ref(&thread))
        .is_none());
    let expanded = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 20);
    assert!(expanded.contains("let v1 = 1;"));
    assert!(expanded.contains("let v10 = 10;"));
    assert!(!expanded.contains("more anchored"));

    assert!(modal
        .handle_input(z, 20, std::slice::from_ref(&thread))
        .is_none());
    let collapsed = drawn_with_editor(&mut modal, std::slice::from_ref(&thread), None, 90, 20);
    assert!(collapsed.contains("comment-08 body line"));
    assert!(!collapsed.contains("let v10 = 10;"));

    // No-op when the anchor is not truncated (e.g. file-level thread).
    let mut file_thread = thread_view_fixture();
    file_thread.target = AnnotationTarget::File;
    file_thread.anchor_text = None;
    let mut file_modal = Modal::thread_view(
        file_thread.id.clone(),
        DEFAULT_TAB_WIDTH,
        &UiSettings::default(),
        None,
    );
    let before = drawn_with_editor(
        &mut file_modal,
        std::slice::from_ref(&file_thread),
        None,
        90,
        20,
    );
    assert!(before.contains("comment-08 body line"));
    assert!(file_modal
        .handle_input(z, 20, std::slice::from_ref(&file_thread))
        .is_none());
    let after = drawn_with_editor(
        &mut file_modal,
        std::slice::from_ref(&file_thread),
        None,
        90,
        20,
    );
    assert!(after.contains("comment-08 body line"));
}

#[test]
fn test_floating_modal_dims_backdrop_and_pads_thread_top() {
    let t = theme::get();
    let thread = Thread::new(
        "src/app.rs".to_string(),
        AnnotationTarget::File,
        None,
        Comment::human("hello".to_string(), CommentState::Sent),
    );
    let mut modal = Modal::thread_view(
        thread.id.clone(),
        DEFAULT_TAB_WIDTH,
        &UiSettings::default(),
        None,
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            frame.render_widget(
                Paragraph::new("bg")
                    .style(Style::default().fg(t.ui.added).bg(t.diff.added_bg).bold()),
                area,
            );
            modal.render(frame, &[], std::slice::from_ref(&thread), None);
        })
        .expect("draw");

    let buf = terminal.backend().buffer();
    let outside = buf.cell((0, 0)).unwrap();
    assert_eq!(outside.fg, t.ui.text_muted);
    assert_eq!(outside.bg, t.ui.bg);
    assert_eq!(outside.modifier, Modifier::DIM);

    let (modal_x, modal_y) = (0..20u16)
        .find_map(|y| {
            (0..80u16).find_map(|x| (buf.cell((x, y))?.symbol() == "╭").then_some((x, y)))
        })
        .expect("modal top-left border");
    let modal_right = (modal_x..80u16)
        .find(|&x| buf.cell((x, modal_y)).is_some_and(|c| c.symbol() == "╮"))
        .expect("modal top-right border");
    let top_pad_row = modal_y + 1;
    for x in (modal_x + 1)..modal_right {
        assert_eq!(buf.cell((x, top_pad_row)).unwrap().symbol(), " ");
    }
}

#[test]
fn test_thread_modal_colors_status_badges_separates_comments_and_pads_horizontally() {
    let t = theme::get();
    let mut thread = Thread::new(
        "src/app.rs".to_string(),
        AnnotationTarget::File,
        None,
        Comment::human("first turn".to_string(), CommentState::Sent),
    );
    thread.outdated = true;
    thread.resolved = true;
    thread
        .comments
        .push(Comment::agent("second turn".to_string(), "pi".to_string()));

    let mut modal = Modal::thread_view(
        thread.id.clone(),
        DEFAULT_TAB_WIDTH,
        &UiSettings::default(),
        None,
    );
    let mut terminal = Terminal::new(TestBackend::new(90, 20)).expect("terminal");
    terminal
        .draw(|frame| modal.render(frame, &[], std::slice::from_ref(&thread), None))
        .expect("draw");
    let buf = terminal.backend().buffer();

    let (modal_x, modal_y) = (0..20u16)
        .find_map(|y| {
            (0..90u16).find_map(|x| (buf.cell((x, y))?.symbol() == "╭").then_some((x, y)))
        })
        .expect("modal top-left");
    let title_row: String = (0..90u16)
        .map(|x| buf.cell((x, modal_y)).unwrap().symbol())
        .collect();
    let col_of = |needle: &str| {
        let byte_offset = title_row.find(needle).expect("badge in title");
        title_row[..byte_offset].chars().count() as u16
    };
    let outdated_x = col_of("outdated");
    let resolved_x = col_of("resolved");
    assert_eq!(buf.cell((outdated_x, modal_y)).unwrap().symbol(), "o");
    assert_eq!(buf.cell((outdated_x, modal_y)).unwrap().fg, t.ui.modified);
    assert_eq!(buf.cell((resolved_x, modal_y)).unwrap().symbol(), "r");
    assert_eq!(buf.cell((resolved_x, modal_y)).unwrap().fg, t.ui.added);

    let rows: Vec<String> = (0..20u16)
        .map(|y| {
            (0..90u16)
                .map(|x| buf.cell((x, y)).unwrap().symbol())
                .collect()
        })
        .collect();
    let first_turn_y = rows
        .iter()
        .position(|row| row.contains("first turn"))
        .expect("first turn row") as u16;
    assert_eq!(buf.cell((modal_x + 1, first_turn_y)).unwrap().symbol(), " ");
    assert_eq!(buf.cell((modal_x + 2, first_turn_y)).unwrap().symbol(), " ");
    assert_eq!(buf.cell((modal_x + 3, first_turn_y)).unwrap().symbol(), "f");

    let divider_y = first_turn_y + 1;
    assert_eq!(buf.cell((modal_x + 3, divider_y)).unwrap().symbol(), "─");
    assert_eq!(buf.cell((modal_x + 3, divider_y)).unwrap().fg, t.ui.border);

    let mut narrow = Terminal::new(TestBackend::new(20, 12)).expect("narrow terminal");
    narrow
        .draw(|frame| modal.render(frame, &[], std::slice::from_ref(&thread), None))
        .expect("narrow draw");
}

fn sample_inbox_threads() -> Vec<Thread> {
    let mut first = Thread::new(
        "src/ui/mod.rs".to_string(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 10,
            end_line: 14,
        },
        Some("fn render_card()".to_string()),
        Comment::human("Normalize unit conversion?".to_string(), CommentState::Sent),
    );
    first.created_at = 100;
    first.comments[0].created_at = 100;
    let mut reply = Comment::agent(
        "Converted to MWh before summing.".to_string(),
        "agy".to_string(),
    );
    reply.created_at = 300;
    first.add_agent_reply(reply);

    let mut second = Thread::new(
        "src/diff/mod.rs".to_string(),
        AnnotationTarget::LineRange {
            side: DiffSide::Old,
            start_line: 4,
            end_line: 4,
        },
        Some("let stale = true;".to_string()),
        Comment::human("Remove old flag".to_string(), CommentState::Sent),
    );
    second.created_at = 200;
    second.comments[0].created_at = 200;

    let mut resolved = Thread::new(
        "a/b/c/manufacturing.py".to_string(),
        AnnotationTarget::File,
        None,
        Comment::human("Done item".to_string(), CommentState::Sent),
    );
    resolved.resolved = true;

    vec![second, first, resolved]
}

#[test]
fn test_threads_inbox_renders_two_line_cards_disambiguated_paths_and_harness_colors() {
    let t = theme::get();
    let threads = sample_inbox_threads();
    let mut modal = Modal::annotations(ThreadsTab::Open, None);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("terminal");
    terminal
        .draw(|frame| modal.render(frame, &[], &threads, None))
        .expect("draw");
    let buf = terminal.backend().buffer();
    let screen: String = buf.content.iter().map(buffer::Cell::symbol).collect();

    assert!(screen.contains("Open (2)"));
    assert!(screen.contains("Unread (1)"));
    assert!(screen.contains("Resolved (1)"));
    assert!(screen.contains("Normalize unit conversion?"));
    assert!(screen.contains("ui/mod.rs:L10-14"));
    assert!(!screen.contains("[new]"));
    assert!(screen.contains("2 msgs"));
    assert!(screen.contains("agy: Converted to MWh"));
    assert!(screen.contains("diff/mod.rs:L4 [old]"));
    assert!(screen.contains("let stale = true;"));

    let (sel_x, sel_y) = (0..20u16)
        .find_map(|y| {
            (0..100u16).find_map(|x| (buf.cell((x, y))?.symbol() == "▌").then_some((x, y)))
        })
        .expect("selected card accent bar");
    let bar = buf.cell((sel_x, sel_y)).unwrap();
    assert_eq!(bar.fg, t.ui.accent);
    assert_eq!(bar.bg, t.ui.selection_bg);
    assert_eq!(buf.cell((sel_x - 1, sel_y)).unwrap().symbol(), " ");
    let dot = buf.cell((sel_x + 1, sel_y)).unwrap();
    assert_eq!(dot.symbol(), "●");
    assert_eq!(dot.fg, t.ui.accent);

    assert_eq!(buf.cell((sel_x, sel_y - 1)).unwrap().symbol(), " ");
    let open_tab_cell = buf.cell((sel_x + 1, sel_y - 3)).unwrap();
    assert_eq!(open_tab_cell.symbol(), "O");
    assert_eq!(open_tab_cell.fg, t.ui.text_primary);
    assert_eq!(open_tab_cell.bg, t.ui.selection_bg);

    let bottom_row: String = (0..100u16)
        .map(|x| buf.cell((x, sel_y + 1)).unwrap().symbol())
        .collect();
    let agy_col = bottom_row[..bottom_row.find("agy").expect("agent label")]
        .chars()
        .count() as u16;
    assert_eq!(
        buf.cell((agy_col, sel_y + 1)).unwrap().fg,
        t.agent_color("agy")
    );
}

#[test]
fn test_threads_inbox_tab_filtering_switches_between_unread_and_resolved() {
    let threads = sample_inbox_threads();
    let mut modal = Modal::annotations(ThreadsTab::Open, None);

    modal.handle_input(
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        20,
        &threads,
    );
    let unread_screen = drawn_with_editor(&mut modal, &threads, None, 100, 20);
    assert!(unread_screen.contains("Normalize unit conversion?"));
    assert!(!unread_screen.contains("Remove old flag"));

    modal.handle_input(
        KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE),
        20,
        &threads,
    );
    let resolved_screen = drawn_with_editor(&mut modal, &threads, None, 100, 20);
    assert!(resolved_screen.contains("Done item"));
    assert!(resolved_screen.contains("manufacturing.py [file]"));
    assert!(!resolved_screen.contains("a/b/c/"));
}

#[test]
fn test_threads_inbox_mouse_scroll_persists_and_draft_does_not_mask_newer_reply() {
    let mut threads: Vec<Thread> = (0..6)
        .map(|i| {
            let mut t = Thread::new(
                format!("src/f{i}.rs"),
                AnnotationTarget::File,
                None,
                Comment::human(format!("Topic {i:02}"), CommentState::Sent),
            );
            t.created_at = 100 + i as u64;
            t.comments[0].created_at = 100 + i as u64;
            t
        })
        .collect();

    // Thread 5 has an older trailing draft and a newer unread agent reply inserted before it.
    let mut draft = Comment::human("wip draft".to_string(), CommentState::Draft);
    draft.created_at = 200;
    threads[5].comments.push(draft);
    let mut reply = Comment::agent("fresh answer".to_string(), "pi".to_string());
    reply.created_at = 500;
    threads[5].add_agent_reply(reply);

    let mut modal = Modal::annotations(ThreadsTab::Open, None);
    let initial = drawn_with_editor(&mut modal, &threads, None, 100, 14);
    assert!(initial.contains("Topic 05"));
    assert!(initial.contains("pi: fresh answer"));
    assert!(!initial.contains("you: wip draft"));
    assert!(!initial.contains("Topic 00"));

    let wheel = |kind| MouseEvent {
        kind,
        column: 50,
        row: 7,
        modifiers: KeyModifiers::NONE,
    };
    for _ in 0..4 {
        assert!(modal.handle_mouse(wheel(MouseEventKind::ScrollDown), 100, 14));
    }
    let scrolled = drawn_with_editor(&mut modal, &threads, None, 100, 14);
    assert!(scrolled.contains("Topic 00"));
    assert!(!scrolled.contains("Topic 05"));

    // Keyboard navigation resumes following selection back into view.
    modal.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        14,
        &threads,
    );
    let after_key = drawn_with_editor(&mut modal, &threads, None, 100, 14);
    assert!(after_key.contains("Topic 04"));
}

fn long_preview_thread(
    line: usize,
    created_at: u64,
    outdated: bool,
    title: &str,
    reply_body: &str,
    reply_at: u64,
) -> Thread {
    let mut thread = Thread::new(
        "src/concrete.py".to_string(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: line,
            end_line: line,
        },
        None,
        Comment::human(title.to_string(), CommentState::Sent),
    );
    thread.created_at = created_at;
    thread.comments[0].created_at = created_at;
    thread.outdated = outdated;
    let mut reply = Comment::agent(reply_body.to_string(), "agy".to_string());
    reply.created_at = reply_at;
    thread.add_agent_reply(reply);
    thread
}

#[test]
fn test_threads_inbox_caps_titles_aligns_bottom_margin_and_strips_markdown() {
    let threads = vec![
        long_preview_thread(
            33,
            200,
            true,
            "**First** I thought these 3 sub-categories were already defined somewhere as they are the only ones",
            "In EMI-2874, generic `\"crane\"` scenario forms are hardcoded per element and should remain explicit.",
            400,
        ),
        long_preview_thread(
            71,
            100,
            false,
            "Why do we need a `\"crane\"` default here when every caller already provides an explicit fallback value?",
            "We need the `\"crane\"` default for two distinct backwards-compatibility reasons across legacy payloads.",
            300,
        ),
    ];

    let mut modal = Modal::annotations(ThreadsTab::Open, None);
    let mut terminal = Terminal::new(TestBackend::new(120, 20)).expect("terminal");
    terminal
        .draw(|frame| modal.render(frame, &[], &threads, None))
        .expect("draw");
    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..20u16)
        .map(|y| {
            (0..120u16)
                .map(|x| buf.cell((x, y)).unwrap().symbol())
                .collect()
        })
        .collect();

    let first_title_y = rows
        .iter()
        .position(|row| row.contains("First I thought these 3 sub-categories"))
        .expect("first card title row");
    let second_title_y = rows
        .iter()
        .position(|row| row.contains("Why do we need a \"crane\" default"))
        .expect("second card title row");

    let screen = rows.join("\n");
    assert!(!screen.contains("**First**"));
    assert!(!screen.contains("`\"crane\"`"));

    let first_top = &rows[first_title_y];
    let first_ellipsis_x = first_top.chars().position(|c| c == '…').expect("title cap");
    let outdated_x = first_top[..first_top.find("outdated").expect("outdated tag")]
        .chars()
        .count();

    let second_ellipsis_x = rows[second_title_y]
        .chars()
        .position(|c| c == '…')
        .expect("second title cap");
    assert_eq!(first_ellipsis_x, second_ellipsis_x);

    let first_bottom_ellipsis_x = rows[first_title_y + 1]
        .chars()
        .position(|c| c == '…')
        .expect("first bottom ellipsis");
    let second_bottom_ellipsis_x = rows[second_title_y + 1]
        .chars()
        .position(|c| c == '…')
        .expect("second bottom ellipsis");
    assert_eq!(first_bottom_ellipsis_x, second_bottom_ellipsis_x);
    assert!(first_ellipsis_x < first_bottom_ellipsis_x);
    assert!(first_bottom_ellipsis_x + 3 < outdated_x);

    let mut narrow = Terminal::new(TestBackend::new(44, 16)).expect("narrow terminal");
    narrow
        .draw(|frame| modal.render(frame, &[], &threads, None))
        .expect("narrow draw");
}

#[test]
fn test_compare_modal_query_deletion_resets_selection_to_top() {
    let mut modal = Modal::compare(CompareModalInput {
        current_reference: None,
        active_label: None,
        stacked_mode: false,
        current_commit_index: 0,
        working_copy_spec_label: "HEAD..-",
        branches: vec![
            BranchRef {
                name: "main".into(),
                is_current: false,
                is_remote: false,
            },
            BranchRef {
                name: "feat/alpha".into(),
                is_current: false,
                is_remote: false,
            },
            BranchRef {
                name: "feat/beta".into(),
                is_current: false,
                is_remote: false,
            },
        ],
        default_base: Some("main".into()),
        commits: Vec::new(),
    });

    for ch in "feat/".chars() {
        modal.handle_input(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            20,
            &[],
        );
    }
    modal.handle_input(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), 20, &[]);
    modal.handle_input(
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        20,
        &[],
    );
    assert!(matches!(
        modal.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::CompareSelect {
            reference: Some(CommitReference::MergeBaseToWorkingTree { ref from })
        }) if from.as_deref() == Some("feat/alpha")
    ));

    modal.handle_input(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), 20, &[]);
    modal.handle_input(
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::ALT),
        20,
        &[],
    );
    assert!(matches!(
        modal.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::CompareSelect { reference: None })
    ));

    for ch in "feat/".chars() {
        modal.handle_input(
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
            20,
            &[],
        );
    }
    modal.handle_input(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE), 20, &[]);
    modal.handle_input(
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
        20,
        &[],
    );
    assert!(matches!(
        modal.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::CompareSelect {
            reference: Some(CommitReference::MergeBaseToWorkingTree { ref from })
        }) if from.as_deref() == Some("feat/alpha")
    ));
}

#[test]
fn test_agent_picker_tabs_filter_fork_and_resume_copy() {
    use std::path::PathBuf;

    use crate::review::agent::{
        AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus, SessionTargetInfo,
    };
    use crate::ui::views::modal::agent::AgentPickerTab;

    let live = AgentTarget::live(
        "live:p1".to_string(),
        "main".to_string(),
        PathBuf::from("/work"),
        AgentStatus::new("pi", AgentState::Idle),
    );
    let s1 = AgentTarget {
        id: "pi:s1".to_string(),
        location: "Refactor query planner".to_string(),
        cwd: PathBuf::from("/work"),
        status: AgentStatus::new("pi", AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "Refactor query planner".to_string(),
            updated_at: Some(1_700_000_000),
            is_new: false,
            fork_status: ForkStatus::ResumableFork,
            parent_id: None,
        }),
    };
    let s2 = AgentTarget {
        id: "claude:c1".to_string(),
        location: "Fix auth redirect".to_string(),
        cwd: PathBuf::from("/work"),
        status: AgentStatus::new("claude", AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "Fix auth redirect".to_string(),
            updated_at: Some(1_700_000_100),
            is_new: false,
            fork_status: ForkStatus::ParentUpdated,
            parent_id: None,
        }),
    };

    // Opens on Live tab when a live agent exists and no session is attached.
    let mut modal = Modal::agent_picker(&[live, s1.clone(), s2], None);
    assert!(matches!(
        modal.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::Live
    ));

    // Switch to Sessions tab and verify rendered badges without a footer bar.
    modal.handle_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 24, &[]);
    assert!(matches!(
        modal.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::Sessions
    ));
    let rendered = drawn_with_editor(&mut modal, &[], None, 92, 18);
    assert!(rendered.contains("Live (1)"));
    assert!(rendered.contains("Sessions (2)"));
    assert!(rendered.contains("Refactor query planner"));
    assert!(rendered.contains("fork"));
    assert!(rendered.contains("updated"));
    assert!(!rendered.contains("mode:"));
    assert!(!rendered.contains("fresh fork"));

    // Typing `q` filters the Sessions tab rather than dismissing it.
    assert!(modal
        .handle_input(
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            24,
            &[]
        )
        .is_none());

    // Enter selects the filtered session (`pi:s1`).
    assert!(matches!(
        modal.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 24, &[]),
        Some(ModalResult::AgentSelect { target: Some(ref target) }) if target.id == "pi:s1"
    ));

    // Opens directly on Sessions tab when no live agents exist.
    let sessions_only = Modal::agent_picker(&[s1], None);
    assert!(matches!(
        sessions_only.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::Sessions
    ));
}

#[test]
fn test_agent_picker_highlights_parent_row_for_attached_fork() {
    use std::path::PathBuf;

    use crate::review::agent::{
        AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus, SessionTargetInfo,
    };
    use crate::ui::views::modal::agent::AgentPickerTab;

    let parent = AgentTarget {
        id: "pi:s1".to_string(),
        location: "Refactor query planner".to_string(),
        cwd: PathBuf::from("/work"),
        status: AgentStatus::new("pi", AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "Refactor query planner".to_string(),
            updated_at: Some(1_700_000_000),
            is_new: false,
            fork_status: ForkStatus::ResumableFork,
            parent_id: None,
        }),
    };
    let attached_fork = AgentTarget {
        id: "pi:s1-fork".to_string(),
        location: "Refactor query planner".to_string(),
        cwd: PathBuf::from("/work"),
        status: AgentStatus::new("pi", AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "Refactor query planner".to_string(),
            updated_at: None,
            is_new: false,
            fork_status: ForkStatus::ResumableFork,
            parent_id: Some("pi:s1".to_string()),
        }),
    };
    let mut modal = Modal::agent_picker(&[parent], Some(&attached_fork));
    assert!(matches!(
        modal.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::Sessions
    ));
    let rendered = drawn_with_editor(&mut modal, &[], None, 92, 18);
    assert!(rendered.contains("● pi  Refactor query planner"));
    assert!(rendered.contains("none (detach)"));
}

fn new_harness_target(harness: &str) -> AgentTarget {
    use std::path::PathBuf;

    use crate::review::agent::{
        AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus, SessionTargetInfo,
    };

    AgentTarget {
        id: format!("{harness}:new"),
        location: format!("+ New {harness} session"),
        cwd: PathBuf::from("/work"),
        status: AgentStatus::new(harness, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: format!("+ New {harness} session"),
            updated_at: None,
            is_new: true,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    }
}

fn type_modal_query(modal: &mut Modal, text: &str) {
    for ch in text.chars() {
        assert!(modal
            .handle_input(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                24,
                &[],
            )
            .is_none());
    }
}

fn select_modal_agent_id(modal: &mut Modal) -> Option<String> {
    match modal.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 24, &[]) {
        Some(ModalResult::AgentSelect { target }) => target.map(|t| t.id),
        _ => None,
    }
}

#[test]
fn test_agent_picker_new_tab_separates_harnesses_and_filters_on_query() {
    use std::path::PathBuf;

    use crate::review::agent::{
        AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus, SessionTargetInfo,
    };
    use crate::ui::views::modal::agent::AgentPickerTab;

    let existing = AgentTarget {
        id: "pi:s1".to_string(),
        location: "Refactor query planner".to_string(),
        cwd: PathBuf::from("/work"),
        status: AgentStatus::new("pi", AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: "Refactor query planner".to_string(),
            updated_at: Some(1_700_000_000),
            is_new: false,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    };
    let mut modal = Modal::agent_picker(
        &[
            new_harness_target("pi"),
            new_harness_target("claude"),
            new_harness_target("opencode"),
            existing,
        ],
        None,
    );
    assert!(matches!(
        modal.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::Sessions
    ));
    let sessions_view = drawn_with_editor(&mut modal, &[], None, 92, 18);
    assert!(sessions_view.contains("Sessions (1)"));
    assert!(sessions_view.contains("+ New"));
    assert!(sessions_view.contains("Refactor query planner"));
    assert!(!sessions_view.contains("+ New pi session"));
    assert!(!sessions_view.contains("+ New opencode session"));

    modal.handle_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 24, &[]);
    assert!(matches!(
        modal.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::New
    ));
    let new_view = drawn_with_editor(&mut modal, &[], None, 92, 18);
    assert!(new_view.contains("+ pi"));
    assert!(new_view.contains("+ claude"));
    assert!(new_view.contains("+ opencode"));

    modal.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        24,
        &[],
    );
    assert_eq!(
        select_modal_agent_id(&mut modal).as_deref(),
        Some("claude:new")
    );

    modal.handle_input(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE), 24, &[]);
    type_modal_query(&mut modal, "pi");
    assert_eq!(select_modal_agent_id(&mut modal).as_deref(), Some("pi:s1"));

    modal.handle_input(
        KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
        24,
        &[],
    );
    type_modal_query(&mut modal, "opencode");
    let filtered_view = drawn_with_editor(&mut modal, &[], None, 92, 18);
    assert!(filtered_view.contains("+ New opencode session"));
    assert_eq!(
        select_modal_agent_id(&mut modal).as_deref(),
        Some("opencode:new")
    );
}

#[test]
fn test_agent_picker_new_tab_defaults_and_empty_states() {
    use crate::ui::views::modal::agent::AgentPickerTab;

    let mut fresh_repo = Modal::agent_picker(
        &[new_harness_target("pi"), new_harness_target("opencode")],
        None,
    );
    assert!(matches!(
        fresh_repo.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::New
    ));
    fresh_repo.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        24,
        &[],
    );
    fresh_repo.update_agent_picker(
        &[
            new_harness_target("claude"),
            new_harness_target("pi"),
            new_harness_target("opencode"),
        ],
        None,
    );
    assert!(matches!(
        fresh_repo.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 24, &[]),
        Some(ModalResult::AgentSelect { target: Some(ref target) }) if target.id == "opencode:new"
    ));
    fresh_repo.handle_input(
        KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE),
        24,
        &[],
    );
    let empty_sessions = drawn_with_editor(&mut fresh_repo, &[], None, 92, 18);
    assert!(empty_sessions.contains("press Tab to start a new one"));

    let mut no_harnesses = Modal::agent_picker(&[], None);
    no_harnesses.handle_input(
        KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE),
        24,
        &[],
    );
    assert!(matches!(
        no_harnesses.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::New
    ));
    assert!(no_harnesses
        .handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 24, &[])
        .is_none());
    let empty_new = drawn_with_editor(&mut no_harnesses, &[], None, 92, 18);
    assert!(empty_new.contains("No supported headless agent harnesses found"));
}

fn find_text_in_buffer(buf: &Buffer, needle: &str) -> (u16, u16) {
    for y in 0..buf.area.height {
        let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        if let Some(byte) = row.find(needle) {
            return (row[..byte].chars().count() as u16, y);
        }
    }
    panic!("expected {needle:?} in modal buffer");
}

fn left_click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn test_clicking_modal_tabs_switches_tabs_in_all_tabbed_modals() {
    use crate::ui::views::modal::agent::AgentPickerTab;
    use crate::ui::views::modal::compare::CompareTab;

    // 1. KeyBindings modal: clicking another tab switches tab and resets scroll.
    let sections = vec![
        KeyBindSection {
            title: "General",
            bindings: (0..20)
                .map(|i| KeyBind {
                    key: format!("{i}"),
                    description: "Action",
                })
                .collect(),
        },
        KeyBindSection {
            title: "Diff",
            bindings: vec![KeyBind {
                key: "j".to_string(),
                description: "Down",
            }],
        },
    ];
    let mut help = Modal::keybindings("Keybindings", sections, 0);
    let mut term = Terminal::new(TestBackend::new(90, 14)).unwrap();
    term.draw(|f| help.render(f, &[], &[], None)).unwrap();
    help.handle_input(
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
        14,
        &[],
    );
    let (diff_x, diff_y) = find_text_in_buffer(term.backend().buffer(), "Diff");
    assert!(help.handle_mouse(left_click(diff_x, diff_y), 90, 14));
    assert!(matches!(
        help.content,
        ModalContent::KeyBindings {
            active_tab: 1,
            scroll: 0,
            ..
        }
    ));

    // 2. Threads modal: clicking Unread and Resolved tabs switches active_tab.
    let threads = sample_inbox_threads();
    let mut inbox = Modal::annotations(ThreadsTab::Open, None);
    let mut term = Terminal::new(TestBackend::new(100, 20)).unwrap();
    term.draw(|f| inbox.render(f, &[], &threads, None)).unwrap();
    let (unread_x, tab_y) = find_text_in_buffer(term.backend().buffer(), "Unread (1)");
    assert!(inbox.handle_mouse(left_click(unread_x, tab_y), 100, 20));
    assert!(matches!(
        inbox.content,
        ModalContent::Annotations(ref state) if state.active_tab == ThreadsTab::Unread
    ));
    let (resolved_x, _) = find_text_in_buffer(term.backend().buffer(), "Resolved (1)");
    assert!(inbox.handle_mouse(left_click(resolved_x, tab_y), 100, 20));
    assert!(matches!(
        inbox.content,
        ModalContent::Annotations(ref state) if state.active_tab == ThreadsTab::Resolved
    ));

    // 3. Compare modal: clicking Commits switches tab and clears error.
    let mut compare = Modal::compare(CompareModalInput {
        current_reference: None,
        active_label: None,
        stacked_mode: false,
        current_commit_index: 0,
        working_copy_spec_label: "HEAD",
        branches: vec![BranchRef {
            name: "main".to_string(),
            is_current: false,
            is_remote: false,
        }],
        default_base: Some("main".to_string()),
        commits: Vec::new(),
    });
    compare.set_compare_error("bad ref".to_string());
    let mut term = Terminal::new(TestBackend::new(90, 18)).unwrap();
    term.draw(|f| compare.render(f, &[], &[], None)).unwrap();
    let (commits_x, cmp_y) = find_text_in_buffer(term.backend().buffer(), "Commits");
    assert!(compare.handle_mouse(left_click(commits_x, cmp_y), 90, 18));
    assert!(matches!(
        compare.content,
        ModalContent::Compare(ref state) if state.active_tab == CompareTab::Commits
    ));
    let after_switch = drawn_with_editor(&mut compare, &[], None, 90, 18);
    assert!(!after_switch.contains("bad ref"));

    // 4. AgentPicker modal: clicking Live and Sessions switches active_tab.
    let mut agents = Modal::agent_picker(&[new_harness_target("pi")], None);
    let mut term = Terminal::new(TestBackend::new(92, 18)).unwrap();
    term.draw(|f| agents.render(f, &[], &[], None)).unwrap();
    let (live_x, ag_y) = find_text_in_buffer(term.backend().buffer(), "Live");
    assert!(agents.handle_mouse(left_click(live_x, ag_y), 92, 18));
    assert!(matches!(
        agents.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::Live
    ));
    let (sessions_x, _) = find_text_in_buffer(term.backend().buffer(), "Sessions");
    assert!(agents.handle_mouse(left_click(sessions_x, ag_y), 92, 18));
    assert!(matches!(
        agents.content,
        ModalContent::AgentPicker(ref state) if state.active_tab == AgentPickerTab::Sessions
    ));
}

#[test]
fn test_modal_handle_paste_routes_only_to_active_query_inputs() {
    let mut picker = Modal::file_picker(
        "Find File",
        vec![
            FilePickerItem {
                name: "alpha.rs".into(),
                file_index: 0,
                status: FileStatus::Modified,
                viewed: false,
            },
            FilePickerItem {
                name: "beta.rs".into(),
                file_index: 1,
                status: FileStatus::Modified,
                viewed: false,
            },
        ],
    );
    assert!(picker.handle_paste("beta\r\n"));
    assert!(matches!(
        picker.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::FileSelected(1))
    ));

    let gs = GlobalSearchModalState::new(
        &[FileDiff::from_contents(
            "a.rs".into(),
            String::new(),
            "first_line\nneedle_match\n".into(),
        )],
        DEFAULT_TAB_WIDTH,
    );
    let mut global = Modal::global_search("Search", gs);
    assert!(global.handle_paste("needle\n"));
    assert!(matches!(
        global.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 24, &[]),
        Some(ModalResult::JumpToLine {
            file_index: 0,
            line_no: 2,
            side: DiffSide::New,
        })
    ));

    let mut compare = Modal::compare(CompareModalInput {
        current_reference: None,
        active_label: None,
        stacked_mode: false,
        current_commit_index: 0,
        working_copy_spec_label: "HEAD",
        branches: vec![BranchRef {
            name: "main".to_string(),
            is_current: false,
            is_remote: false,
        }],
        default_base: Some("main".to_string()),
        commits: Vec::new(),
    });
    compare.set_compare_error("bad ref".to_string());
    assert!(!compare.handle_paste("\r\n"));
    assert!(drawn_with_editor(&mut compare, &[], None, 90, 18).contains("bad ref"));
    assert!(compare.handle_paste("main..HEAD\n"));
    assert!(matches!(
        compare.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::CompareSelect {
            reference: Some(CommitReference::Range {
                from: Some(ref from),
                to: Some(ref to),
            })
        }) if from == "main" && to == "HEAD"
    ));

    compare.handle_input(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), 20, &[]);
    assert!(!compare.handle_paste("ignored"));

    let mut agents = Modal::agent_picker(
        &[new_harness_target("claude"), new_harness_target("pi")],
        None,
    );
    assert!(!agents.handle_paste("ignored-on-new-tab"));
    agents.handle_input(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE), 20, &[]);
    assert!(!agents.handle_paste("\r\n"));
    assert!(agents.handle_paste("pi\n"));
    assert_eq!(
        select_modal_agent_id(&mut agents).as_deref(),
        Some("pi:new")
    );

    let mut info = Modal::info("Notice", "body");
    assert!(!info.handle_paste("ignored"));
}

#[test]
fn test_left_right_arrows_switch_tabs_from_filter_inputs_in_agent_and_compare_modals() {
    use std::path::PathBuf;

    use crate::review::agent::{
        AgentState, AgentStatus, AgentTarget, AgentTargetKind, ForkStatus, SessionTargetInfo,
    };
    use crate::ui::views::modal::agent::AgentPickerTab;
    use crate::ui::views::modal::compare::CompareTab;

    let session = |id: &str, app: &str, summary: &str| AgentTarget {
        id: id.to_string(),
        location: summary.to_string(),
        cwd: PathBuf::from("/work"),
        status: AgentStatus::new(app, AgentState::Idle),
        kind: AgentTargetKind::Session(SessionTargetInfo {
            summary: summary.to_string(),
            updated_at: Some(1_700_000_000),
            is_new: false,
            fork_status: ForkStatus::None,
            parent_id: None,
        }),
    };
    let mut agents = Modal::agent_picker(
        &[
            session("claude:c1", "claude", "Fix auth redirect"),
            session("pi:s1", "pi", "Refactor query planner"),
            new_harness_target("pi"),
        ],
        None,
    );
    let agent_tab = |m: &Modal| match &m.content {
        ModalContent::AgentPicker(state) => state.active_tab,
        _ => unreachable!(),
    };
    assert_eq!(agent_tab(&agents), AgentPickerTab::Sessions);

    type_modal_query(&mut agents, "pi");
    agents.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL), 24, &[]);
    agents.handle_input(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT), 24, &[]);
    assert_eq!(agent_tab(&agents), AgentPickerTab::Sessions);

    agents.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), 24, &[]);
    assert_eq!(agent_tab(&agents), AgentPickerTab::Live);
    agents.handle_input(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), 24, &[]);
    assert_eq!(agent_tab(&agents), AgentPickerTab::Sessions);
    agents.handle_input(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), 24, &[]);
    assert_eq!(agent_tab(&agents), AgentPickerTab::New);
    agents.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), 24, &[]);
    assert_eq!(agent_tab(&agents), AgentPickerTab::Sessions);
    assert_eq!(select_modal_agent_id(&mut agents).as_deref(), Some("pi:s1"));

    let mut compare = Modal::compare(CompareModalInput {
        current_reference: None,
        active_label: None,
        stacked_mode: false,
        current_commit_index: 0,
        working_copy_spec_label: "HEAD",
        branches: vec![BranchRef {
            name: "main".to_string(),
            is_current: false,
            is_remote: false,
        }],
        default_base: Some("main".to_string()),
        commits: Vec::new(),
    });
    let compare_tab = |m: &Modal| match &m.content {
        ModalContent::Compare(state) => state.active_tab,
        _ => unreachable!(),
    };
    assert_eq!(compare_tab(&compare), CompareTab::Branches);

    type_modal_query(&mut compare, "main");
    compare.set_compare_error("bad ref".to_string());
    compare.handle_input(
        KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL),
        20,
        &[],
    );
    compare.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT), 20, &[]);
    assert_eq!(compare_tab(&compare), CompareTab::Branches);

    compare.handle_input(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE), 20, &[]);
    assert_eq!(compare_tab(&compare), CompareTab::Commits);
    assert!(!drawn_with_editor(&mut compare, &[], None, 90, 18).contains("bad ref"));

    compare.handle_input(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), 20, &[]);
    assert_eq!(compare_tab(&compare), CompareTab::Branches);
    assert!(matches!(
        compare.handle_input(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), 20, &[]),
        Some(ModalResult::CompareSelect {
            reference: Some(CommitReference::MergeBaseToWorkingTree { ref from })
        }) if from.as_deref() == Some("main")
    ));
}
