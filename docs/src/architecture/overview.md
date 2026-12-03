# Architecture & Core Primitives

Lumiere is built as a library crate (`src/lib.rs`) with a thin CLI entrypoint (`src/main.rs`). The codebase is organized around **five core modules** with strict one-way dependencies.

## Module layout

```text
                       ┌─────────────────────┐
                       │   main.rs / lib.rs  │   CLI dispatch & error boundary
                       │  cli.rs · config.rs │
                       └──────────┬──────────┘
                                  │
                                  ▼
                       ┌─────────────────────┐
                       │         ui/         │   Model-Update-View Ratatui TUI
                       │  App · State · View │   TerminalGuard · Event Loop
                       └──┬───────┬───────┬──┘
                          │       │       │
            ┌─────────────┘       │       └─────────────┐
            ▼                     ▼                     ▼
  ┌──────────────────┐  ┌──────────────────┐  ┌──────────────────┐
  │     search/      │  │     review/      │  │      diff/       │
  │ SearchState      │  │ Thread · Store   │  │ FileDiff         │
  │ GlobalSearch     │  │ AgentLink/Worker │  │ ComputedDiff     │
  └────────┬─────────┘  │ Workspace · CLI  │  │ Highlight · PR   │
           │            └────────┬─────────┘  │ Context · Watch  │
           └──────────────┐      │            └────────┬─────────┘
                          ▼      ▼                     │
                       ┌─────────────────────┐         │
                       │        diff/        │◄────────┘
                       └──────────┬──────────┘
                                  │
                                  ▼
                       ┌─────────────────────┐
                       │        vcs/         │   GitBackend (libgit2)
                       │  VcsBackend trait   │   JjBackend (jj-lib)
                       │  CommitReference    │   Repository detection
                       └─────────────────────┘
```

### 1. `vcs`: Version control layer (`src/vcs/`)

Defines the `VcsBackend` trait and `CommitReference` parser, abstracting Git (`libgit2`) and Jujutsu (`jj-lib`, feature-gated behind `jj`). All repository queries (changed file lists, file contents at a revision, merge bases, parent resolution, and commit ranges for `--stacked`) flow through this boundary. No module above `vcs` touches `git2` or `jj-lib` directly.

### 2. `diff`: Diff computation and enrichment (`src/diff/`)

Turns VCS revisions (or GitHub PRs via `diff::github`) into `FileDiff` values and `ComputedDiff` views:

- `FileDiff` holds old and new text, `FileStatus`, and binary detection.
- `ComputedDiff` caches side-by-side paired `DiffLine` rows, hunk start offsets, `LineStats` (`+added`/`-removed`), maximum line widths, and thread-pinned ranges so rendering and scrolling stay O(1) even on 360k-line files.
- `diff::algo` handles side-by-side pairing, word-level emphasis via `similar`, hunk boundary detection, content-based `HunkFingerprint` matching, and hunks-only folding.
- `diff::highlight` and `diff::context` provide lazy per-language Tree-sitter syntax highlighting (mapped directly to the active `ui::theme` palette) and enclosing scope headers.
- `diff::watcher` debounces filesystem and VCS events, skipping gitignored directories on Linux.

### 3. `review`: Threads, persistence, and agent bridge (`src/review/`)

Owns all review state independent of the terminal UI:

- `Thread`, `Comment`, `Author`, and `AnnotationTarget` model line-range and file-level discussions plus context-aware anchor re-matching.
- `ReviewStore` reads and writes versioned per-target `Review` JSON files (`threads` and `viewed` state) safely across concurrent processes (`lumiere diff`, `lumiere thread reply`, and `lumiere review clear`) using OS advisory file locks and atomic temp-file renames.
- `review::cli` implements `lumiere thread {list, show, reply}` and `lumiere review {list, clear}` directly on top of `ReviewStore` and `Workspace`.
- `review::agent` defines the `AgentHost` trait (`AgentTarget`, `AgentStatus`, `AgentState`), `AgentHostKind` resolution, `AgentLink`, non-blocking `AgentWorker`, shared CLI/session/process helpers, and adapters for all eight supported hosts: `rex`, `herdr`, `herdr_core`, `tmux`, `zellij`, `cmux`, `kitty`, and `iterm2`.
- `review::workspace` discovers sibling repositories under a workspace directory without importing any UI types.

### 4. `search`: In-file and global fuzzy search (`src/search/`)

- `SearchState` performs case-insensitive, UTF-8-safe match scanning over visible diff rows, with an ASCII fast path and full Unicode char-boundary mapping for expanding case folds.
- `GlobalSearchState` indexes every non-blank line across all diff files with `nucleo-matcher` and caches syntax highlighters lazily for the preview pane.

### 5. `ui`: Model-Update-View Ratatui frontend (`src/ui/`)

Separates terminal lifecycle, application state, input transitions, and stateless rendering:

- **`ui/mod.rs`:** `TerminalGuard` (RAII `Drop` plus panic hook that restores raw mode, alternate screen, mouse capture, and kitty keyboard enhancement flags on exit or unwind), `App` runtime container, non-blocking `AgentWorker` polling, and event-driven `dirty` redraw loop.
- **`ui/state/` and `ui/workspace.rs`:** `AppState` (split across `mod`, `sidebar`, `diff`, and `review` submodules, owning `ComputedDiff`, cached branch name, sidebar tree, selection, and `ReviewStore` handle) and `WorkspaceSession` (parks and swaps `AppState` per repository).
- **`ui/input.rs`:** Pure keyboard and mouse handlers returning `LoopAction` (`Continue`, `Quit`, `OpenExternalEditor`), decoupled from terminal I/O so full user flows can be tested headlessly.
- **`ui/views/`:** Stateless Ratatui rendering modules (`diff`, `diff_lines`, `overlays`, `sidebar`, `footer`, `header`, `modal/{mod, thread, global_search}`) driven by explicit input structs (`DiffRenderInput` -> `DiffRenderOutput`).

## Design invariants

- **Zero `unsafe` code:** Enforced crate-wide via `[lints.rust] unsafe_code = "deny"`.
- **Zero `process::exit` in library code:** All failures bubble up as `LumiereError` to `src/main.rs`.
- **UTF-8 safety everywhere:** Every text truncation, path abbreviation, search scan, selection slice, and span split operates on char or grapheme boundaries, never raw byte slicing.
- **No external I/O on the render thread:** Host discovery, 3-second agent status refreshes, and `A` picker scans run on the background `AgentWorker` thread over `mpsc` channels.
