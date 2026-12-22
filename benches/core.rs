use std::fmt::Write;
use std::hint::black_box;

use gungraun::prelude::*;
use lumiere::bench_support::{
    compute_side_by_side, count_added_removed, hide_unchanged_rows, render_diff, theme, AppState,
    DiffLayout, DiffRenderInput, DiffSettings, FileDiff, FileHighlighter, OverlayCache,
    ReviewStatus, UiSettings, HUNK_CONTEXT_ROWS,
};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

fn python_pair(functions: usize, edit_every: usize) -> (String, String) {
    let mut old = String::from("# benchmark fixture\n");
    let mut new = String::from("# benchmark fixture\n");
    for i in 0..functions {
        let _ = write!(
            old,
            "def compute_item_{i}(value, factor=2):\n    total = value * factor + {i}\n    return total\n\n"
        );
        if i % edit_every == 0 {
            let _ = write!(
                new,
                "def compute_item_{i}(value, factor=3):\n    adjusted = value * factor + {i}\n    # updated calculation\n    return adjusted\n\n"
            );
        } else {
            let _ = write!(
                new,
                "def compute_item_{i}(value, factor=2):\n    total = value * factor + {i}\n    return total\n\n"
            );
        }
    }
    (old, new)
}

fn rust_source(functions: usize) -> String {
    let mut src = String::from("//! Benchmark Rust fixture\nuse std::collections::HashMap;\n\n");
    for i in 0..functions {
        let _ = write!(
            src,
            "/// Computes metric {i}.\npub fn compute_{i}(items: &[u64], map: &HashMap<&str, u64>) -> u64 {{\n    let base = map.get(\"key_{i}\").copied().unwrap_or({i});\n    items.iter().enumerate().map(|(idx, v)| v.wrapping_add(idx as u64 + base)).sum()\n}}\n\n"
        );
    }
    src
}

fn go_source(functions: usize) -> String {
    let mut src = String::from("package bench\n\nimport \"fmt\"\n\n");
    for i in 0..functions {
        let _ = write!(
            src,
            "// Compute{i} processes input values.\nfunc Compute{i}(values []int, label string) string {{\n\tsum := {i}\n\tfor _, v := range values {{\n\t\tsum += v * 2\n\t}}\n\treturn fmt.Sprintf(\"%s:%d\", label, sum)\n}}\n\n"
        );
    }
    src
}

fn js_source(functions: usize) -> String {
    let mut src = String::from("// Benchmark JavaScript fixture\n");
    for i in 0..functions {
        let _ = write!(
            src,
            "export function computeItem{i}(items, factor = 2) {{\n  const label = `item-${{factor}}-{i}`;\n  return items.reduce((acc, value) => acc + value * factor, {i}) + label.length;\n}}\n\n"
        );
    }
    src
}

fn setup_diff_pair() -> (String, String) {
    python_pair(150, 12)
}

fn setup_rust_highlight() -> String {
    theme::init(Some("default-dark"));
    rust_source(80)
}

fn setup_go_highlight() -> String {
    theme::init(Some("default-dark"));
    go_source(80)
}

fn setup_js_highlight() -> String {
    theme::init(Some("default-dark"));
    js_source(80)
}

struct RenderFixture {
    state: AppState,
    old_highlighter: FileHighlighter,
    new_highlighter: FileHighlighter,
    overlay_cache: OverlayCache,
    terminal: Terminal<TestBackend>,
}

fn setup_render_fixture(large: bool) -> RenderFixture {
    theme::init(Some("default-dark"));
    let mut diffs = Vec::new();
    let (old_active, new_active, filename) = if large {
        let (old, new) = python_pair(12_500, 250);
        (old, new, "src/large.py".to_string())
    } else {
        let (old, new) = python_pair(120, 10);
        (old, new, "src/active.py".to_string())
    };
    diffs.push(FileDiff::from_contents(filename, old_active, new_active));
    for i in 0..49 {
        diffs.push(FileDiff::from_contents(
            format!("src/dir{:02}/file{:02}.py", i / 10, i),
            format!("x = {i}\n"),
            format!("x = {}\n", i + 1),
        ));
    }

    let diff_settings = DiffSettings {
        hunks_only: !large,
        ..DiffSettings::default()
    };
    let ui_settings = UiSettings {
        layout: DiffLayout::Split,
        ..UiSettings::default()
    };
    let mut state = AppState::new_with_settings(diffs, None, diff_settings, ui_settings);
    state.ensure_cache();
    if large {
        state.scroll = 500;
    }

    let (old_highlighter, new_highlighter) = if large {
        (FileHighlighter::default(), FileHighlighter::default())
    } else {
        let diff = &state.session.file_diffs[state.current_file];
        (
            FileHighlighter::new(&diff.old_content, &diff.filename),
            FileHighlighter::new(&diff.new_content, &diff.filename),
        )
    };
    let terminal = Terminal::new(TestBackend::new(140, 40)).expect("test terminal");

    RenderFixture {
        state,
        old_highlighter,
        new_highlighter,
        overlay_cache: OverlayCache::default(),
        terminal,
    }
}

#[library_benchmark]
#[bench::medium_python(setup = setup_diff_pair)]
fn bench_diff_side_by_side((old, new): (String, String)) -> usize {
    let rows = compute_side_by_side(black_box(&old), black_box(&new), 4);
    let folded = hide_unchanged_rows(rows, HUNK_CONTEXT_ROWS, |_| false);
    black_box(folded.len())
}

#[library_benchmark]
#[bench::medium_python(setup = setup_diff_pair)]
fn bench_count_added_removed((old, new): (String, String)) -> (usize, usize) {
    black_box(count_added_removed(black_box(&old), black_box(&new)))
}

#[library_benchmark]
#[bench::rust(setup = setup_rust_highlight)]
fn bench_highlight_rust(source: String) -> usize {
    let hl = FileHighlighter::new(black_box(&source), "src/lib.rs");
    black_box(
        theme::get()
            .render_tokens(hl.line_tokens(&source, 10), None)
            .len(),
    )
}

#[library_benchmark]
#[bench::go(setup = setup_go_highlight)]
fn bench_highlight_go(source: String) -> usize {
    let hl = FileHighlighter::new(black_box(&source), "src/main.go");
    black_box(
        theme::get()
            .render_tokens(hl.line_tokens(&source, 10), None)
            .len(),
    )
}

#[library_benchmark]
#[bench::javascript(setup = setup_js_highlight)]
fn bench_highlight_javascript(source: String) -> usize {
    let hl = FileHighlighter::new(black_box(&source), "src/index.js");
    black_box(
        theme::get()
            .render_tokens(hl.line_tokens(&source, 10), None)
            .len(),
    )
}

#[library_benchmark]
#[bench::standard(args = [false], setup = setup_render_fixture)]
#[bench::large_file(args = [true], setup = setup_render_fixture)]
fn bench_render_diff_frame(mut fixture: RenderFixture) -> usize {
    let review = ReviewStatus {
        agent: "",
        queued_comments: 0,
        draft_comments: 0,
        unread_threads: 0,
        notice: None,
    };
    let input = DiffRenderInput {
        state: &fixture.state,
        repo_name: None,
        commit_ref: "HEAD",
        pr_info: None,
        old_highlighter: &fixture.old_highlighter,
        new_highlighter: &fixture.new_highlighter,
        editor: None,
        review: &review,
    };
    let mut rendered_rows = 0usize;
    fixture
        .terminal
        .draw(|frame| {
            let hit_map = render_diff(frame, &input, &mut fixture.overlay_cache);
            rendered_rows = hit_map.visual_rows.len();
        })
        .expect("draw frame");
    black_box(rendered_rows)
}

library_benchmark_group!(
    name = diff_group,
    benchmarks = [bench_diff_side_by_side, bench_count_added_removed]
);

library_benchmark_group!(
    name = highlight_group,
    benchmarks = [
        bench_highlight_rust,
        bench_highlight_go,
        bench_highlight_javascript
    ]
);

library_benchmark_group!(name = render_group, benchmarks = [bench_render_diff_frame]);

main!(library_benchmark_groups = [diff_group, highlight_group, render_group]);
