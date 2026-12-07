# Navigating Diffs

Lumiere splits the screen into a collapsible file tree on the left (`[1] Files`), a side-by-side diff view on the right (`[2] Old` and `New`), and a status bar along the bottom.

## Hunks-only and full-file views

By default, Lumiere opens in **hunks-only** view. Each changed block appears with three lines of context above and below, and unchanged sections collapse into a compact separator row (`⋯ 63 unchanged lines`).

- Press <kbd>z</kbd> at any time to switch between **hunks-only** and **full-file** view. Lumiere keeps your focused hunk (or top visible line) anchored in place so you do not lose your spot.
- Lines attached to a [review thread](review-threads.md) are never folded away, even if they sit far from a change.
- Newly added and deleted files automatically switch to a single-panel layout (`[2] New File` or `[2] Deleted File`).
- To start in full-file view by default, pass `--view full` or set `"view": "full"` in your [config file](../reference/configuration.md).

## Layout and line wrapping

- Press <kbd>Tab</kbd> to show or hide the file sidebar.
- Press <kbd>1</kbd> to focus the sidebar and <kbd>2</kbd> to focus the diff view.
- Press <kbd>0</kbd> to show only the **Old** panel, <kbd>-</kbd> to show only the **New** panel, and <kbd>=</kbd> to return to side-by-side view.
- Pass `--wrap` (or set `"wrap": true` in config) to wrap long lines cleanly with matching indentation instead of scrolling horizontally with <kbd>h</kbd> and <kbd>l</kbd>.

## Moving through files and hunks

- **Switch files:** Press <kbd>{</kbd> / <kbd>}</kbd> or <kbd>Opt+Up</kbd> / <kbd>Opt+Down</kbd> (<kbd>Alt+Up</kbd> / <kbd>Alt+Down</kbd> on Linux).
- **Fuzzy file picker:** Press <kbd>Ctrl+P</kbd> to filter changed files by path.
- **Jump between hunks:** Press <kbd>]</kbd> for the next hunk and <kbd>[</kbd> for the previous hunk. A vertical bar (`▎`) highlights the focused hunk.
- **Track what you have reviewed:**
  - Press <kbd>m</kbd> in the diff view to mark the focused hunk as viewed and move to the next hunk. Viewed hunks dim their highlight tint while keeping their gutter color.
  - Press <kbd>Space</kbd> in the diff view to mark the current file as viewed (`✓`) and jump to the next unviewed file.
  - In the sidebar, <kbd>Space</kbd> toggles viewed status on a file or on every file in a folder. <kbd>Enter</kbd> opens a file or collapses a folder.
  - Press <kbd>u</kbd> from any panel to filter the file tree to unviewed files only. Fully viewed folders hide automatically, and next/previous file navigation (<kbd>{</kbd> / <kbd>}</kbd>) skips viewed files while the filter is active.
  - Viewed progress is saved per branch or PR across restarts. Editing a viewed file unmarks the file checkbox so you see the update, while untouched hunks stay dimmed. Run `lumiere review clear` to reset viewed marks and threads for the current branch.

## Sticky scope headers

As you scroll inside a function, class, impl block, or method in supported languages (Rust, TypeScript, TSX, JavaScript, JSX, Python, Go, and C#), Lumiere pins the enclosing headers at the top of each panel (`12 ~ fn render_diff(...)`).

> **Large files (over 1 MB):** To stay responsive on generated or minified files, Lumiere skips sticky headers and highlights only visible lines on demand. The footer notes `large file: colours are approximate`.

## Searching the diff

| Mode | Shortcut | What it searches | How to navigate |
|---|---|---|---|
| **In-file search** | <kbd>/</kbd> | Visible lines in the current file | <kbd>Enter</kbd> confirms, <kbd>n</kbd> / <kbd>N</kbd> step matches, <kbd>Esc</kbd> clears |
| **Global fuzzy search** | <kbd>Ctrl+F</kbd> | Every line across all changed files | Split list and live syntax-highlighted preview |

In **Global fuzzy search**:

- Type to filter across file paths, line numbers, and code.
- Move with <kbd>Down</kbd> / <kbd>Up</kbd>, <kbd>Ctrl+N</kbd> / <kbd>Ctrl+P</kbd>, <kbd>PageUp</kbd> / <kbd>PageDown</kbd>, or the mouse wheel. Hold <kbd>Shift</kbd> while scrolling to pan horizontally.
- Press <kbd>Enter</kbd> to jump straight to that file and line. If the match was folded in hunks-only view, Lumiere switches to full-file view automatically so the line is visible.

## Selecting lines, copying, and your editor

- **Select lines with the keyboard:** Press <kbd>v</kbd> (or <kbd>V</kbd>) in the diff view to place a movable 1-line cursor (<kbd>j</kbd>/<kbd>k</kbd>, arrows, <kbd>Ctrl+D</kbd>/<kbd>U</kbd>, <kbd>gg</kbd>/<kbd>G</kbd>). Press <kbd>v</kbd> again (or <kbd>J</kbd>/<kbd>K</kbd>, <kbd>Shift+Down</kbd>/<kbd>Up</kbd>) to lock the anchor and extend a multi-line range, and press <kbd>Tab</kbd> (or <kbd>h</kbd>/<kbd>l</kbd>) to switch between Old and New panels.
- **Select characters with the mouse:** Click and drag inside the code area of either panel.
- **Select whole lines with the mouse:** Click and drag inside the line-number gutter.
- **Copy or comment on a selection:** Select lines or text to see the actions in the status bar (`i comment · y copy · esc clear`). Press <kbd>y</kbd> to copy the selected text, or the current filename when nothing is selected.
- **Open in `$EDITOR`:** Press <kbd>e</kbd> to open the current file in `$EDITOR` (default `vim`), jumping to the focused hunk's line number. `$EDITOR` supports arguments such as `code --wait`.
