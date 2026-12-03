# Diff Engine, Syntax & Rendering

This page explains how Lumiere turns raw file revisions into a syntax-highlighted, word-emphasized, thread-annotated side-by-side frame in milliseconds.

## 1. Loading diffs (`src/diff/mod.rs` and `src/diff/github.rs`)

`DiffRefs::from_options` resolves any `CommitReference` variant into one of four strategies:

- `WorkingTree` (`parent -> disk`)
- `Single(sha)` (`sha^ -> sha`)
- `Range { from, to }` (`from -> to`, with `A...B` resolved to `merge-base(A, B) -> B`)
- `RangeToWorkingTree { from }` (`from -> disk`, with `A...-` resolved to `merge-base(A, parent) -> disk`)

For GitHub PRs (`diff::github`), Lumiere fetches metadata via parameterized GraphQL queries (`gh api graphql -f ... -F ...`) deserialized into typed `serde` structs. Base and head file contents are fetched by a bounded pool of 8 worker threads (`PR_FETCH_CONCURRENCY = 8`).

## 2. Side-by-side pairing and word diff (`src/diff/algo.rs`)

`compute_side_by_side` diffs `old_content` against `new_content` using `similar::TextDiff::from_lines`:

1. Consecutive `Delete` and `Insert` runs within a replace block are aligned using order-preserving similarity-based DP pairing (`find_best_line_pairs` with `MIN_PAIR_SIMILARITY = 0.40`, `MAX_PAIRING_OFFSET = 16`, up to `MAX_PAIRING_BLOCK = 128` lines), falling back to positional pairing (`push_positional_rows`) between matched pairs and for larger blocks. Unpaired leftovers become standalone `Delete` or `Insert` rows with diagonal stripe placeholders on the opposite side.
2. Each `Modified` pair runs `TextDiff::configure().diff_unicode_words` to emit `InlineSegment { text, emphasized }` slices for intra-line word highlighting, suppressing word emphasis when less than 20% of non-whitespace content is unchanged.
3. Tabs are expanded consistently according to `settings.tab_width` (default 4).

### Hunks-only folding

When `settings.hunks_only` is enabled, `hide_unchanged_rows` scans paired rows and keeps:

- Every non-`Equal` row plus `HUNK_CONTEXT_ROWS` (`3`) lines above and below each change.
- Any row pinned by a review thread (`thread.target` covers that row's line number on the thread's panel).

Contiguous hidden runs of two or more rows collapse into a single `DiffLine::separator(hidden_lines)` row (`⋯ N unchanged lines`). A single hidden row is shown directly because a separator takes the same space.

## 3. Caching in `ComputedDiff`

`AppState` stores the active file's computed data in a single `ComputedDiff` struct:

```rust
pub struct ComputedDiff {
    pub file_index: usize,
    pub rows: Vec<DiffLine>,
    pub hunks: Vec<usize>,
    pub stats: LineStats,
    pub max_old_width: usize,
    pub max_new_width: usize,
    pub pinned_ranges: Vec<(DiffPanelFocus, RangeInclusive<usize>)>,
}
```

- Recomputing runs only when switching files, reloading, toggling hunks-only/full-file view, or adding or removing a thread on the active file.
- Per-frame footer stats (`+added -removed`) and horizontal scroll bounds (`max_h_scroll`) are O(1) field reads rather than full-file scans.
- Switching between `hunks_only` and `full` anchors either the focused hunk (when visible) or the top visible line number so the viewport stays steady.

## 4. Lazy Tree-sitter highlighting and sticky scope context

### Syntax highlighting (`src/diff/highlight/`)

Lumiere bundles 18 languages across 19 Tree-sitter grammar configurations (Rust, TypeScript, TSX, JavaScript/JSX, Python, Go, C, C++, C#, Java, Zig, Ruby, Elixir, Bash, JSON, TOML, HTML, CSS, and Markdown):

- **Lazy per-language initialization:** Each language's `HighlightConfiguration` compiles once on first use via `std::sync::OnceLock`, instead of compiling all grammars at startup.
- **Whole-file `FileHighlighter`:** Files up to 1 MB (`WHOLE_FILE_PARSE_LIMIT = 1024 * 1024`) are highlighted once into per-line byte-range token spans using a scope stack so nested captures (such as string interpolations) restore the enclosing color on `HighlightEvent::HighlightEnd`.
- **Large-file fallback:** Files over 1 MB skip whole-file parsing and highlight only the visible rows on demand using a thread-local `tree_sitter_highlight::Highlighter` (`SNIPPET_HIGHLIGHTER`), avoiding per-line parser allocations.

### Sticky scope headers (`src/diff/context.rs`)

- Scope queries for 6 context-enabled languages (7 extension rules: Rust, TypeScript, TSX, JavaScript/JSX, Python, Go, and C#) compile lazily per language via `OnceLock`.
- Given the top visible line of each panel, `compute_context_lines` queries the cached Tree-sitter AST for enclosing scopes (`fn`, `impl`, `class`, `method`, and similar nodes) and slices each header line directly via O(line length) byte scanning (`line_at_byte`) without allocating a `Vec` of every line in the file.

## 5. Rendering pipeline (`src/ui/views/`)

`render_diff(frame, &DiffRenderInput)` returns a `DiffRenderOutput` with layout geometry for mouse hit-testing (`content_row_offset`, `overlay_gaps`, `annotation_rects`, `editor_rect`):

1. **Unified panel paths:** Added and deleted files share `render_single_panel`. Side-by-side Old and New panels share `render_panel_row`.
2. **Single-pass line styling (`highlight_diff_line`):** Combines base syntax tokens, word-level diff emphasis (boosting luminance and saturation on low-contrast tokens), search match highlights, and blended mouse-selection tint in one UTF-8-safe pass.
3. **Inline overlays (`overlays.rs`):** File-level threads reserve placeholder rows at the top. Line-range threads inject synchronized placeholder gaps into both panels after `end_line`, draw bordered Markdown thread boxes (or the inline `AnnotationEditor`) over those slots, and extend the shared center-border marker (`▎`) for New-panel threads.
4. **Event-driven redraws:** The event loop tracks `app.dirty: bool` and only calls `terminal.draw` when input arrives, the terminal resizes, a file watcher fires, a review file changes on disk, an agent status changes, or a status notice expires.
