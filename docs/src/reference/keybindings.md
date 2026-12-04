# Keybindings

Press <kbd>?</kbd> anywhere inside Lumiere to open the interactive shortcut sheet. On Linux and Windows, `Opt` corresponds to `Alt`.

## Global

| Key | Action |
|---|---|
| <kbd>q</kbd> / <kbd>Ctrl+C</kbd> | Quit (prompts if queued comments remain) |
| <kbd>Tab</kbd> | Toggle sidebar visibility |
| <kbd>1</kbd> / <kbd>2</kbd> | Focus sidebar / diff view |
| <kbd>Opt+Down</kbd> / <kbd>Opt+K</kbd> / <kbd>Ctrl+K</kbd> | Next file |
| <kbd>Opt+Up</kbd> / <kbd>Opt+J</kbd> / <kbd>Ctrl+J</kbd> | Previous file |
| <kbd>Ctrl+D</kbd> / <kbd>Ctrl+U</kbd> | Scroll half a page down / up |
| <kbd>Ctrl+P</kbd> | Open fuzzy file picker |
| <kbd>r</kbd> | Refresh diff or reload PR |
| <kbd>R</kbd> | Switch repository (in a workspace folder) |
| <kbd>A</kbd> | Choose coding agent pane (or detach) |
| <kbd>y</kbd> | Copy active text selection, or copy current filename |
| <kbd>e</kbd> | Open current file in `$EDITOR` (at the focused hunk line) |
| <kbd>o</kbd> | Open current file on GitHub (PR mode) |
| <kbd>Ctrl+L</kbd> / <kbd>Ctrl+H</kbd> | Next / previous commit (`--stacked` mode) |
| <kbd>?</kbd> | Show keybindings modal |

## Sidebar

| Key | Action |
|---|---|
| <kbd>j</kbd> / <kbd>Up</kbd> | Move up |
| <kbd>k</kbd> / <kbd>Down</kbd> | Move down |
| <kbd>h</kbd> / <kbd>l</kbd> or <kbd>Left</kbd> / <kbd>Right</kbd> | Scroll horizontally |
| <kbd>Enter</kbd> | Open file in diff view, or collapse and expand a folder |
| <kbd>Space</kbd> | Toggle viewed status for a file or entire folder |
| <kbd>u</kbd> | Toggle unviewed files only / all files (works from any panel) |

## Diff view

| Key | Action |
|---|---|
| <kbd>j</kbd> / <kbd>Up</kbd> | Scroll up (or previous search match with <kbd>Up</kbd> when search is active) |
| <kbd>k</kbd> / <kbd>Down</kbd> | Scroll down (or next search match with <kbd>Down</kbd> when search is active) |
| <kbd>h</kbd> / <kbd>l</kbd> or <kbd>Left</kbd> / <kbd>Right</kbd> | Scroll horizontally (when `--wrap` is off) |
| <kbd>PageUp</kbd> / <kbd>PageDown</kbd> | Scroll 20 lines up / down |
| <kbd>gg</kbd> / <kbd>G</kbd> | Jump to top / bottom of file |
| <kbd>[</kbd> / <kbd>]</kbd> | Focus previous / next hunk |
| <kbd>m</kbd> | Mark focused hunk viewed and move to the next hunk |
| <kbd>Space</kbd> | Mark current file viewed and jump to the next unviewed file |
| <kbd>z</kbd> | Toggle hunks-only / full-file view |
| <kbd>w</kbd> | Toggle watch mode |
| <kbd>0</kbd> | Toggle fullscreen Old panel |
| <kbd>-</kbd> | Toggle fullscreen New panel |
| <kbd>=</kbd> | Return to side-by-side panels |
| <kbd>Esc</kbd> | Clear active selection, or clear active search highlight |

## Search

| Key | Action |
|---|---|
| <kbd>/</kbd> | Start in-file incremental search (<kbd>Opt+Backspace</kbd> or <kbd>Ctrl+W</kbd> erases a word) |
| <kbd>Ctrl+F</kbd> | Open global fuzzy search across all changed files with live preview |
| <kbd>n</kbd> / <kbd>N</kbd> | Jump to next / previous in-file match |
| <kbd>Esc</kbd> / <kbd>Ctrl+C</kbd> | Cancel search |

## Review threads

| Key | Action |
|---|---|
| <kbd>i</kbd> | Comment on selection, hunk, or file, or reply / edit a draft or queued comment |
| <kbd>Enter</kbd> | Open thread at cursor in focused Thread View modal, or resume a draft-only thread inline |
| <kbd>d</kbd> | Discard the draft on the focused thread |
| <kbd>Enter</kbd> *(in editor)* | Save comment and send right away to the attached agent |
| <kbd>Alt+Enter</kbd> / <kbd>Ctrl+S</kbd> *(in editor)* | Save comment as queued |
| <kbd>Esc</kbd> *(in editor)* | Save draft (or delete cleared draft), or cancel edit on a queued comment |
| <kbd>Ctrl+C</kbd> *(in editor)* | Discard / revert comment changes |
| <kbd>Shift+Enter</kbd> / <kbd>Ctrl+J</kbd> *(in editor)* | Insert a new line |
| <kbd>x</kbd> | Resolve or reopen the thread at cursor |
| <kbd>I</kbd> | Open Threads list (<kbd>Enter</kbd> opens, <kbd>g</kbd> jumps, <kbd>e</kbd> edits or replies, <kbd>x</kbd> resolves, <kbd>r</kbd> toggles resolved, <kbd>d</kbd> deletes) |
| <kbd>s</kbd> | Send all queued comments (excludes drafts; exports to stdout when no agent is attached) |
