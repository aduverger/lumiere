use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::*;
use crate::review::Comment;
use crate::ui::coordinates::VisualRow;

fn render_state(state: &mut AppState, width: u16, height: u16) -> (String, FrameHitMap) {
    state.update_search_matches();
    state.get_highlighters();
    let (old_hl, new_hl) = state.session.highlighters_ref().unwrap();
    let review = ReviewStatus {
        agent: "pi idle",
        queued_comments: state.session.queued_count(),
        draft_comments: state.session.draft_count(),
        unread_threads: state.session.unread_thread_count(),
        notice: None,
    };
    let mut output = FrameHitMap::default();
    let mut overlay_cache = OverlayCache::default();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            output = render_diff(
                frame,
                &DiffRenderInput {
                    state,
                    repo_name: None,
                    commit_ref: "main",
                    old_highlighter: old_hl,
                    new_highlighter: new_hl,
                    editor: None,
                    review: &review,
                },
                &mut overlay_cache,
            );
        })
        .unwrap();
    let screen: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(buffer::Cell::symbol)
        .collect();
    (screen, output)
}

fn numbered_lines(count: usize) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for n in 1..=count {
        let _ = writeln!(out, "line {n}");
    }
    out
}

#[test]
fn test_render_diff_side_by_side_hunks_only_and_inline_thread_hit_rect() {
    let old = numbered_lines(30);
    let new = old.replace("line 15\n", "line 15 café updated\n");
    let mut state = AppState::new(
        vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
        None,
    );
    state.set_diff_layout(crate::diff::DiffLayout::Split);
    let (thread_id, _) = state.add_thread(
        "src/lib.rs".into(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 15,
            end_line: 15,
        },
        "check unicode café handling".into(),
    );
    state.session.search_state.set_query("café");

    let (screen, output) = render_state(&mut state, 120, 30);
    assert!(screen.contains("[1] Files"));
    assert!(screen.contains("[2] Old"));
    assert!(screen.contains("New"));
    assert!(screen.contains("unchanged lines"));
    assert!(screen.contains("line 15 café updated"));
    assert!(screen.contains("check unicode café handling"));
    assert!(screen.contains("1 queued"));
    assert_eq!(output.annotation_rects.len(), 1);
    assert_eq!(output.annotation_rects[0].thread_id, thread_id);

    state.set_hunks_only(false, 25);
    let (full_screen, _) = render_state(&mut state, 120, 30);
    assert!(!full_screen.contains("unchanged lines"));
}

#[test]
fn test_render_diff_unified_gutter_threads_and_new_deleted_files() {
    let old = numbered_lines(20);
    let new = old.replace("line 10\n", "line 10 updated\n");
    let mut state = AppState::new(
        vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
        None,
    );
    state.set_diff_layout(crate::diff::DiffLayout::Unified);
    let (thread_id, _) = state.add_thread(
        "src/lib.rs".into(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 10,
            end_line: 10,
        },
        "unified inline thread".into(),
    );

    let (screen, output) = render_state(&mut state, 120, 30);
    assert!(screen.contains("[2] Diff"));
    assert!(!screen.contains("[2] Old"));
    assert!(screen.contains("10      - line 10"));
    assert!(screen.contains("     10 + line 10 updated"));
    assert!(screen.contains("unified inline thread"));
    assert_eq!(output.annotation_rects.len(), 1);
    assert_eq!(output.annotation_rects[0].thread_id, thread_id);

    // Wrapping emits multiple `VisualRow::UnifiedDiff` spans for a single long unified line.
    let long_new = format!("let long_value = \"{}\";\n", "word ".repeat(30));
    let mut wrapped = AppState::new(
        vec![FileDiff::from_contents(
            "src/wrap.rs".into(),
            "let long_value = \"short\";\n".into(),
            long_new,
        )],
        None,
    );
    wrapped.set_diff_layout(crate::diff::DiffLayout::Unified);
    wrapped.show_sidebar = false;
    wrapped.ui_settings.wrap = true;
    let (_, wrap_hit) = render_state(&mut wrapped, 50, 12);
    let insert_spans: Vec<usize> = wrap_hit
        .visual_rows
        .iter()
        .filter_map(|row| match row {
            VisualRow::UnifiedDiff {
                line_idx: 1,
                side: DiffSide::New,
                col_span,
            } => Some(col_span.col_start),
            _ => None,
        })
        .collect();
    assert!(insert_spans.len() >= 2);
    assert_eq!(insert_spans[0], 0);
    assert!(insert_spans[1] > 0);

    // Brand-new files still use the clean single-column `[2] New File` view.
    let mut added = AppState::new(
        vec![FileDiff::from_contents(
            "new.rs".into(),
            String::new(),
            "fn hello() {}\n".into(),
        )],
        None,
    );
    added.set_diff_layout(crate::diff::DiffLayout::Unified);
    let (added_screen, _) = render_state(&mut added, 100, 18);
    assert!(added_screen.contains("[2] New File"));
    assert!(!added_screen.contains("[2] Diff"));
}

#[test]
fn test_render_diff_unified_editor_gutter_matches_focused_hunk_bar() {
    let t = theme::get();
    let mut edited = AppState::new(
        vec![FileDiff::from_contents(
            "src/lib.rs".into(),
            "fn a() {}\nold();\n".into(),
            "fn a() {}\nnew();\n".into(),
        )],
        None,
    );
    edited.set_diff_layout(crate::diff::DiffLayout::Unified);
    edited.show_sidebar = false;
    let editor = AnnotationEditor::new(
        "src/lib.rs".into(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 2,
            end_line: 2,
        },
    );
    let buf = render_buffer_with_editor(&mut edited, Some(&editor), 80, 14);
    // Row 1 = equal line 1, row 2 = `- old()`, row 3 = `+ new()`, row 4 = editor top border.
    let hunk_bar = buf.cell((1, 3)).unwrap();
    let editor_bar = buf.cell((1, 4)).unwrap();
    assert_eq!(hunk_bar.symbol(), "▎");
    assert_eq!(hunk_bar.fg, t.ui.accent);
    assert_eq!(editor_bar.symbol(), "▎");
    assert_eq!(editor_bar.fg, t.ui.accent);
}

#[test]
fn test_render_diff_added_deleted_binary_and_empty_states() {
    let mut added = AppState::new(
        vec![FileDiff::from_contents(
            "new.rs".into(),
            String::new(),
            "fn hello() {}\n".into(),
        )],
        None,
    );
    let (added_screen, _) = render_state(&mut added, 100, 18);
    assert!(added_screen.contains("[2] New File"));
    assert!(added_screen.contains("fn hello()"));

    let mut deleted = AppState::new(
        vec![FileDiff::from_contents(
            "old.rs".into(),
            "fn goodbye() {}\n".into(),
            String::new(),
        )],
        None,
    );
    let (deleted_screen, _) = render_state(&mut deleted, 100, 18);
    assert!(deleted_screen.contains("[2] Deleted File"));
    assert!(deleted_screen.contains("fn goodbye()"));

    let mut binary = AppState::new(
        vec![FileDiff::from_contents(
            "image.png".into(),
            "\0PNG".into(),
            "\0PNG2".into(),
        )],
        None,
    );
    let (binary_screen, _) = render_state(&mut binary, 100, 18);
    assert!(binary_screen.contains("Binary file - not displayed"));

    let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
    terminal
        .draw(|frame| render_empty_state(frame, true, Some("api"), None, Some("C")))
        .unwrap();
    let empty_screen: String = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(buffer::Cell::symbol)
        .collect();
    assert!(empty_screen.contains("Git Review · api"));
    assert!(empty_screen.contains("No changes detected. (watching for changes...)"));
}

#[test]
fn test_render_diff_long_inline_thread_records_hit_rect() {
    let mut state = AppState::new(
        vec![FileDiff::from_contents(
            "a.rs".into(),
            "a\n".into(),
            "b\n".into(),
        )],
        None,
    );
    let (id, _) = state.add_thread("a.rs".into(), AnnotationTarget::File, "one".into());
    for i in 0..8 {
        state.session.threads[0]
            .comments
            .push(Comment::agent(format!("reply {i}"), "pi".into()));
    }
    let (screen, output) = render_state(&mut state, 100, 22);
    assert!(screen.contains("earlier comment"));
    assert_eq!(output.annotation_rects.len(), 1);
    assert_eq!(output.annotation_rects[0].thread_id, id);
    assert!(output.annotation_rects[0].area.height >= 3);
}

fn render_buffer(state: &mut AppState, width: u16, height: u16) -> Buffer {
    render_buffer_with_editor(state, None, width, height)
}

fn render_buffer_with_editor(
    state: &mut AppState,
    editor: Option<&AnnotationEditor>,
    width: u16,
    height: u16,
) -> Buffer {
    state.ensure_cache();
    state.get_highlighters();
    let (old_hl, new_hl) = state.session.highlighters_ref().unwrap();
    let review = ReviewStatus {
        agent: "none",
        queued_comments: 0,
        draft_comments: 0,
        unread_threads: 0,
        notice: None,
    };
    let mut overlay_cache = OverlayCache::default();
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            render_diff(
                frame,
                &DiffRenderInput {
                    state,
                    repo_name: None,
                    commit_ref: "main",
                    old_highlighter: old_hl,
                    new_highlighter: new_hl,
                    editor,
                    review: &review,
                },
                &mut overlay_cache,
            );
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

#[test]
fn test_render_single_panel_uses_colored_gutter_and_neutral_background() {
    let t = theme::get();

    let mut added = AppState::new(
        vec![FileDiff::from_contents(
            "new.rs".into(),
            String::new(),
            "fn hello() {}\nlet x = 1;\n".into(),
        )],
        None,
    );
    added.show_sidebar = false;
    added.add_thread(
        "new.rs".into(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 2,
            end_line: 2,
        },
        "note".into(),
    );
    let buf = render_buffer(&mut added, 80, 10);
    assert_eq!(buf.cell((1, 1)).unwrap().symbol(), " ");
    let line_num = buf.cell((5, 1)).unwrap();
    assert_eq!(line_num.symbol(), "1");
    assert_eq!(line_num.fg, t.diff.added_gutter_fg);
    assert_eq!(line_num.bg, t.diff.added_gutter_bg);
    assert_eq!(buf.cell((7, 1)).unwrap().bg, t.ui.bg);
    let thread_bar = buf.cell((1, 2)).unwrap();
    assert_eq!(thread_bar.symbol(), "▍");
    assert_eq!(thread_bar.fg, t.ui.accent_muted);

    let mut deleted = AppState::new(
        vec![FileDiff::from_contents(
            "old.rs".into(),
            "fn goodbye() {}\n".into(),
            String::new(),
        )],
        None,
    );
    deleted.show_sidebar = false;
    let del_buf = render_buffer(&mut deleted, 80, 10);
    assert_eq!(del_buf.cell((1, 1)).unwrap().symbol(), " ");
    let del_num = del_buf.cell((5, 1)).unwrap();
    assert_eq!(del_num.symbol(), "1");
    assert_eq!(del_num.fg, t.diff.deleted_gutter_fg);
    assert_eq!(del_num.bg, t.diff.deleted_gutter_bg);
    assert_eq!(del_buf.cell((7, 1)).unwrap().bg, t.ui.bg);
}

#[test]
fn test_focused_and_inactive_pane_borders_and_shared_divider() {
    let width = 100u16;
    let height = 12u16;
    let sidebar_w = (width / 4).clamp(20, 35);
    let right_x = width - 1;
    let bottom_y = height - 2;

    let render_with_focus = |focused: FocusedPanel| {
        let mut state = AppState::new(
            vec![FileDiff::from_contents(
                "src/lib.rs".into(),
                "fn old() {}\n".into(),
                "fn new() {}\n".into(),
            )],
            None,
        );
        state.focused_panel = focused;
        state.show_sidebar = true;
        render_buffer(&mut state, width, height)
    };

    let t = theme::get();

    let diff_buf = render_with_focus(FocusedPanel::DiffView);
    assert_eq!(diff_buf.cell((0, 0)).unwrap().fg, t.ui.border);
    assert_eq!(diff_buf.cell((0, 5)).unwrap().fg, t.ui.border);
    assert_eq!(diff_buf.cell((sidebar_w, 0)).unwrap().symbol(), "┬");
    assert_eq!(
        diff_buf.cell((sidebar_w, 0)).unwrap().fg,
        t.ui.border_focused
    );
    assert_eq!(
        diff_buf.cell((sidebar_w, 5)).unwrap().fg,
        t.ui.border_focused
    );
    assert_eq!(diff_buf.cell((sidebar_w, bottom_y)).unwrap().symbol(), "┴");
    assert_eq!(
        diff_buf.cell((sidebar_w, bottom_y)).unwrap().fg,
        t.ui.border_focused
    );
    assert_eq!(diff_buf.cell((right_x, 5)).unwrap().fg, t.ui.border_focused);

    let sidebar_buf = render_with_focus(FocusedPanel::Sidebar);
    assert_eq!(sidebar_buf.cell((0, 0)).unwrap().fg, t.ui.border_focused);
    assert_eq!(sidebar_buf.cell((0, 5)).unwrap().fg, t.ui.border_focused);
    assert_eq!(sidebar_buf.cell((sidebar_w, 0)).unwrap().symbol(), "┬");
    assert_eq!(
        sidebar_buf.cell((sidebar_w, 0)).unwrap().fg,
        t.ui.border_focused
    );
    assert_eq!(
        sidebar_buf.cell((sidebar_w, 5)).unwrap().fg,
        t.ui.border_focused
    );
    assert_eq!(
        sidebar_buf.cell((sidebar_w, bottom_y)).unwrap().symbol(),
        "┴"
    );
    assert_eq!(
        sidebar_buf.cell((sidebar_w, bottom_y)).unwrap().fg,
        t.ui.border_focused
    );
    assert_eq!(sidebar_buf.cell((right_x, 5)).unwrap().fg, t.ui.border);
}

#[test]
fn test_render_diff_shows_selection_hint_in_footer_only_for_visible_selection() {
    use crate::ui::coordinates::{CursorPosition, SelectionMode};

    let mut state = AppState::new(
        vec![FileDiff::from_contents(
            "src/lib.rs".into(),
            "fn old() {}\nfn keep() {}\n".into(),
            "fn new() {}\nfn keep() {}\n".into(),
        )],
        None,
    );

    let pos = CursorPosition { line: 0, column: 2 };
    state.start_selection(DiffSide::New, pos, SelectionMode::Character);
    state.end_drag();
    let (click_screen, _) = render_state(&mut state, 120, 12);
    assert!(!click_screen.contains("i comment · esc clear"));

    state.start_selection(DiffSide::New, pos, SelectionMode::Line);
    state.end_drag();
    let (line_screen, _) = render_state(&mut state, 120, 12);
    assert!(line_screen.contains("i comment · esc clear"));
    assert!(line_screen.contains("fn keep() {}"));
}

#[test]
fn test_render_diff_highlights_focused_thread_and_updates_footer_label() {
    let t = theme::get();
    let old = numbered_lines(20);
    let new = old.replace("line 2\n", "changed 2\n");
    let mut state = AppState::new(
        vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
        None,
    );
    state.show_sidebar = false;
    let (outdated_id, _) = state.add_thread(
        "src/lib.rs".into(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 15,
            end_line: 15,
        },
        "outdated check".into(),
    );
    state.session.threads[0].outdated = true;

    // Focused on hunk in mixed file (1 hunk + 1 standalone thread): unified counter shows `(1/2 · hunk)`.
    let (hunk_screen, hunk_out) = render_state(&mut state, 100, 24);
    assert!(hunk_screen.contains("(1/2 · hunk)"));
    let box_rect = hunk_out.annotation_rects[0].area;
    let unfocused_buf = render_buffer(&mut state, 100, 24);
    assert_eq!(
        unfocused_buf.cell((box_rect.x + 1, box_rect.y)).unwrap().fg,
        t.ui.border
    );

    // Focused on outdated thread: unified counter advances to `(2/2 · thread)`, border highlights in accent.
    state.diff_focus = Some(DiffFocus::Thread(outdated_id.clone()));
    let (thread_screen, _) = render_state(&mut state, 100, 24);
    assert!(thread_screen.contains("(2/2 · thread)"));
    let focused_buf = render_buffer(&mut state, 100, 24);
    assert_eq!(
        focused_buf.cell((box_rect.x + 1, box_rect.y)).unwrap().fg,
        t.ui.accent
    );

    // Resolving while focused shows `(resolved thread)` and highlights the summary row.
    state.toggle_thread_resolved(&outdated_id);
    let (resolved_screen, resolved_out) = render_state(&mut state, 100, 24);
    assert!(resolved_screen.contains("(resolved thread)"));
    let res_rect = resolved_out.annotation_rects[0].area;
    let resolved_buf = render_buffer(&mut state, 100, 24);
    assert_eq!(
        resolved_buf.cell((res_rect.x + 2, res_rect.y)).unwrap().bg,
        t.ui.selection_bg
    );

    // Single-panel new file: focusing a thread switches its line indicator from muted to accent.
    let mut added = AppState::new(
        vec![FileDiff::from_contents(
            "new.rs".into(),
            String::new(),
            "fn hello() {}\nlet x = 1;\n".into(),
        )],
        None,
    );
    added.show_sidebar = false;
    let (new_tid, _) = added.add_thread(
        "new.rs".into(),
        AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 2,
            end_line: 2,
        },
        "note".into(),
    );
    added.diff_focus = Some(DiffFocus::Thread(new_tid));
    let added_buf = render_buffer(&mut added, 80, 12);
    let focused_bar = added_buf.cell((1, 2)).unwrap();
    assert_eq!(focused_bar.symbol(), "▎");
    assert_eq!(focused_bar.fg, t.ui.accent);
}

#[test]
fn test_render_filtered_hunks_and_main_top_inset_across_split_and_unified() {
    use crate::diff::DiffLayout;
    use std::fmt::Write;

    let mut old = String::new();
    let mut new = String::new();
    for line in 1..=35 {
        let _ = writeln!(old, "line {line}");
        if matches!(line, 4 | 18 | 32) {
            let _ = writeln!(new, "edited {line}");
        } else {
            let _ = writeln!(new, "line {line}");
        }
    }
    let mut state = AppState::new(
        vec![FileDiff::from_contents("src/lib.rs".into(), old, new)],
        None,
    );
    state.set_diff_layout(DiffLayout::Split);
    state.ensure_cache();
    let full_hunk1_fp = state.session.hunk_fingerprint(1).unwrap().clone();
    state.session.set_diff_scope(Some((
        0,
        crate::diff::DiffScope::Filtered(vec![(DiffSide::New, 17..=19)]),
    )));
    state.ensure_cache();

    assert_eq!(state.active_hunks().len(), 1);
    assert_eq!(state.session.hunk_fingerprint(0), Some(&full_hunk1_fp));

    // Split view renders the honest filtered separator label.
    let (split_screen, _) = render_state(&mut state, 140, 24);
    assert!(split_screen.contains("lines hidden"));
    assert!(!split_screen.contains("z full file"));
    assert!(!split_screen.contains("unchanged lines"));
    assert!(split_screen.contains("edited 18"));
    assert!(!split_screen.contains("edited 4"));

    // Unified view automatically shares the same filtered rows and separator label.
    state.set_diff_layout(DiffLayout::Unified);
    let (unified_screen, _) = render_state(&mut state, 100, 24);
    assert!(unified_screen.contains("lines hidden"));
    assert!(!unified_screen.contains("z full file"));
    assert!(unified_screen.contains("edited 18"));
    assert!(!unified_screen.contains("edited 4"));

    // render_diff_main_and_footer with a 1-row top inset draws '├' on the shared sidebar border
    // and reflects the caller-supplied footer_viewed flag independently of session.viewed_files.
    state.show_sidebar = true;
    state.set_diff_layout(DiffLayout::Split);
    let area = Rect::new(0, 0, 140, 20);
    let inset_geom = DiffPaneGeometry::for_state(&state, area).with_main_top_inset(1);
    let mut overlay_cache = OverlayCache::default();
    let mut terminal = Terminal::new(TestBackend::new(area.width, area.height)).unwrap();
    let review = ReviewStatus {
        agent: "no agent",
        queued_comments: 0,
        draft_comments: 0,
        unread_threads: 0,
        notice: None,
    };
    terminal
        .draw(|frame| {
            let (old_hl, new_hl) = (FileHighlighter::default(), FileHighlighter::default());
            let input = DiffRenderInput {
                state: &state,
                repo_name: None,
                commit_ref: "main",
                old_highlighter: &old_hl,
                new_highlighter: &new_hl,
                editor: None,
                review: &review,
            };
            render_diff_main_and_footer(frame, &input, &inset_geom, true, &mut overlay_cache);
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    assert_eq!(
        buf.cell((inset_geom.main.x, inset_geom.main.y))
            .unwrap()
            .symbol(),
        "├"
    );
    let footer_row: String = (0..area.width)
        .map(|x| buf.cell((x, inset_geom.footer.y)).unwrap().symbol())
        .collect();
    assert!(footer_row.contains('✓'));
}
