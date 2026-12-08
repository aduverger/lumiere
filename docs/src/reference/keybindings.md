# Keybindings

Press <kbd>?</kbd> anywhere inside Lumiere to open the tabbed interactive shortcut sheet (<kbd>Tab</kbd>/<kbd>Shift+Tab</kbd>, <kbd>h</kbd>/<kbd>l</kbd>, arrows, or <kbd>1</kbd>–<kbd>5</kbd> switch categories). On Linux and Windows, `Opt` corresponds to `Alt`.

## General

| Key | Action |
|---|---|
| <kbd>q</kbd> / <kbd>Ctrl+C</kbd> | Quit (prompts if queued comments remain) |
| <kbd>Tab</kbd> | Toggle sidebar visibility |
| <kbd>1</kbd> / <kbd>2</kbd> | Focus sidebar / diff view |
| <kbd>{</kbd> / <kbd>}</kbd> or <kbd>Opt+Up</kbd> / <kbd>Opt+Down</kbd> | Previous / next file |
| <kbd>Ctrl+P</kbd> | Open fuzzy file picker |
| <kbd>u</kbd> | Toggle unviewed files only / all files |
| <kbd>r</kbd> | Refresh diff or reload PR |
| <kbd>R</kbd> | Switch repository (in a workspace folder) |
| <kbd>A</kbd> | Choose coding agent pane (or detach) |
| <kbd>e</kbd> | Open current file in `$EDITOR` (at the focused hunk line) |
| <kbd>o</kbd> | Open current file on GitHub (PR mode) |
| <kbd>Ctrl+H</kbd> / <kbd>Ctrl+L</kbd> | Previous / next commit (`--stacked` mode) |
| <kbd>?</kbd> | Show keybindings modal |

## Diff

| Key | Action |
|---|---|
| <kbd>j</kbd> / <kbd>Down</kbd> | Scroll down |
| <kbd>k</kbd> / <kbd>Up</kbd> | Scroll up |
| <kbd>h</kbd> / <kbd>l</kbd> or <kbd>Left</kbd> / <kbd>Right</kbd> | Scroll horizontally (when `--wrap` is off) |
| <kbd>Ctrl+D</kbd> / <kbd>Ctrl+U</kbd> | Scroll half a page down / up |
| <kbd>PageDown</kbd> / <kbd>PageUp</kbd> | Scroll a full page down / up |
| <kbd>gg</kbd> / <kbd>G</kbd> or <kbd>Home</kbd> / <kbd>End</kbd> | Jump to top / bottom of file |
| <kbd>[</kbd> / <kbd>]</kbd> | Focus previous / next hunk or thread |
| <kbd>v</kbd> / <kbd>V</kbd> | Enter line selection (<kbd>j</kbd>/<kbd>k</kbd> move, <kbd>v</kbd> or <kbd>J</kbd>/<kbd>K</kbd> extend range, <kbd>Tab</kbd> switch side) |
| <kbd>y</kbd> | Copy active text selection, or copy current filename |
| <kbd>m</kbd> | Mark focused hunk viewed and move to the next hunk |
| <kbd>Space</kbd> | Mark current file viewed and jump to the next unviewed file |
| <kbd>z</kbd> | Toggle hunks-only / full-file view |
| <kbd>w</kbd> | Toggle watch mode |
| <kbd>0</kbd> | Toggle fullscreen Old panel |
| <kbd>-</kbd> | Toggle fullscreen New panel |
| <kbd>=</kbd> | Return to side-by-side panels |
| <kbd>Esc</kbd> | Clear active selection, or clear active search highlight |

## Sidebar

| Key | Action |
|---|---|
| <kbd>j</kbd> / <kbd>Down</kbd> | Move down |
| <kbd>k</kbd> / <kbd>Up</kbd> | Move up |
| <kbd>h</kbd> / <kbd>l</kbd> or <kbd>Left</kbd> / <kbd>Right</kbd> | Scroll horizontally |
| <kbd>gg</kbd> / <kbd>G</kbd> or <kbd>Home</kbd> / <kbd>End</kbd> | Jump to first / last item |
| <kbd>Enter</kbd> | Open file in diff view, or collapse and expand a folder |
| <kbd>Space</kbd> | Toggle viewed status for a file or entire folder |
| <kbd>u</kbd> | Toggle unviewed files only / all files |

## Search

| Key | Action |
|---|---|
| <kbd>/</kbd> | Start in-file incremental search (<kbd>Opt+Backspace</kbd> or <kbd>Ctrl+W</kbd> erases a word) |
| <kbd>Ctrl+F</kbd> | Open global fuzzy search across all changed files with live preview |
| <kbd>n</kbd> / <kbd>N</kbd> | Jump to next / previous in-file match |
| <kbd>Esc</kbd> / <kbd>Ctrl+C</kbd> | Cancel or clear search |

## Threads

| Key | Action |
|---|---|
| <kbd>i</kbd> | Comment on selection, hunk, or file, or reply / edit a draft or queued comment |
| <kbd>Enter</kbd> | Open thread at cursor in focused Thread View modal (<kbd>[</kbd>/<kbd>]</kbd> switches threads), or resume a draft-only thread inline |
| <kbd>d</kbd> | Discard the draft on the focused thread |
| <kbd>x</kbd> | Resolve or reopen the thread at cursor |
| <kbd>I</kbd> | Open Threads inbox (<kbd>Tab</kbd>/<kbd>h</kbd>/<kbd>l</kbd>/<kbd>1</kbd>–<kbd>3</kbd> switch Open / Unread / Resolved, <kbd>Enter</kbd> opens, <kbd>g</kbd> jumps, <kbd>e</kbd> replies, <kbd>x</kbd> resolves, <kbd>m</kbd> toggles read/unread, <kbd>d</kbd> deletes) |
| <kbd>s</kbd> | Send all queued comments (excludes drafts; exports to stdout when no agent is attached) |
| <kbd>Enter</kbd> *(in editor)* | Save comment and send right away to the attached agent |
| <kbd>Alt+Enter</kbd> / <kbd>Ctrl+S</kbd> *(in editor)* | Save comment as queued |
| <kbd>Shift+Enter</kbd> / <kbd>Ctrl+J</kbd> *(in editor)* | Insert a new line |
| <kbd>Esc</kbd> *(in editor)* | Save draft (or delete cleared draft), or cancel edit on a queued comment |
| <kbd>Ctrl+C</kbd> *(in editor)* | Discard / revert comment changes |
