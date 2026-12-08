# Threads, Storage & Agent Protocol

Lumiere's review loop is designed so the interactive TUI (`lumiere diff`) and external CLI commands (`lumiere thread ...`, `lumiere review ...`) can read and update the same review concurrently without clobbering each other.

## Data model (`src/review/thread.rs` and `src/review/store.rs`)

Each review session is stored as a `Review` record scoped to `(repository_common_dir, ReviewTarget)` containing both `threads` and `viewed` state:

- **`ReviewTarget`:** `Branch { name }`, `Pr { owner, repo, number }`, `Commit { sha }`, or `Detached`. Reviewing an explicit range such as `main..feat/auth` from `main` resolves to `Branch { name: "feat/auth" }`, sharing the same review as checking out `feat/auth`.
- **`Thread` records:**
  - **`id`:** 8-hex-character identifier (for example, `1a2b3c4d`).
  - **`file` (`filename`):** Repository-relative path.
  - **`target`:** Either `AnnotationTarget::File` or `AnnotationTarget::LineRange { panel: Old | New, start_line, end_line }` (1-indexed inclusive).
  - **`anchor_text` / `context_before` / `context_after`:** Exact text of the anchored lines plus up to 2 surrounding lines on the same side, used to relocate threads across edits (including disambiguating duplicate lines) and provide context to agents.
  - **`outdated` / `resolved`:** Lifecycle flags.
  - **`comments`:** Ordered list of `Comment { id, author: Human | Agent, author_name, body, created_at, state: Draft | Queued | Sent, unread }`. New agent replies default to `unread: true` (omitted when `false` for v2 compatibility) and carry the calling harness name via `--author` or parent-process detection.
- **`ViewedState`:**
  - **`files` (`BTreeMap<path, ViewedFileState>`):** Stores a length-prefixed SHA-256 `fingerprint` of `(old_content, new_content)`, a `viewed` boolean, and a `BTreeSet<HunkFingerprint>` (`{ change, context }` text-only hashes without line numbers).
  - **`commits`:** Per-commit map used by `--stacked` so each commit SHA tracks its own viewed files and hunks independently inside the branch's review.

### Visibility, turn-taking, and staleness rules

- **Drafts and queued comments (`state: "draft" | "queued"`):** Pressing `Esc` (or clicking outside) while composing saves a persisted `draft` that stays out of `s` and quit prompts; `Alt+Enter` / `Ctrl+S` saves as `queued` for batch sending with `s`; `Enter` sends immediately. All `lumiere thread` subcommands filter out unsent (`draft` and `queued`) comments, and a thread containing no `sent` comments is invisible to agents.
- **Awaiting agent (`thread.awaiting_agent()`):** True when a thread is open (`!resolved`) and its most recent sent comment was written by `Author::Human`.
- **Outdated anchor refresh (`refresh_anchors`):** On every diff reload:
  - File-level threads become outdated only if the file leaves the diff.
  - Line-range threads check whether `start_line..=end_line` still matches `anchor_text`. If not, Lumiere scans the same panel side for `anchor_text`. A unique match shifts `start_line..=end_line`, multiple matches are disambiguated using `context_before` and `context_after`, and zero or still-ambiguous matches set `outdated = true`.
- **Viewed-file and viewed-hunk staleness (`match_viewed_hunks`):**
  - A file stays marked viewed only if its `(old_content, new_content)` fingerprint still matches.
  - Saved `HunkFingerprint` values match in two passes: (1) exact `(change, context)` match to tell apart duplicate hunks in different functions, then (2) unique `change`-only fallback so edits to an adjacent unchanged line do not unmark a unique hunk. Adding lines or editing another hunk unmarks the file checkbox while keeping untouched hunks dimmed.

## Concurrent persistence (`src/review/store.rs`)

Reviews are saved outside the repository working tree so `git status` stays clean:

```text
<state_dir>/lumiere/<sha256(canonical_common_dir)[..16]>/reviews/<sha256(target_key)[..16]>.json
```

`<state_dir>` is `$XDG_STATE_HOME` (default `~/.local/state`) on Linux and `~/Library/Application Support` on macOS. Hashing the shared VCS common directory (`git --git-common-dir` or `.jj/repo`) lets linked `git worktree` checkouts and Jujutsu workspaces share reviews. Empty reviews (zero threads and zero viewed marks) are never written, and are removed if cleared, so untouched branches leave no files on disk.

### Review file schema (v2)

```json
{
  "version": 2,
  "repository": "/path/to/repo/.git",
  "target": {
    "kind": "branch",
    "name": "feat/auth"
  },
  "last_seen_head": "a1b2c3d4...",
  "updated_at": 1764000000,
  "threads": [
    {
      "id": "1a2b3c4d",
      "file": "src/ui/mod.rs",
      "target": {
        "kind": "line_range",
        "side": "new",
        "start_line": 42,
        "end_line": 48
      },
      "anchor_text": "...",
      "context_before": "...",
      "context_after": "...",
      "created_at": 1764000000,
      "resolved": false,
      "outdated": false,
      "comments": [
        {
          "id": "9f8e7d6c",
          "author": "human",
          "author_name": "you",
          "body": "Should this restore flags on panic?",
          "created_at": 1764000000,
          "state": "sent"
        }
      ]
    }
  ],
  "viewed": {
    "files": {
      "src/ui/mod.rs": {
        "fingerprint": "9f86d081884c7d659a2feaa0c55ad015",
        "viewed": true,
        "hunks": [
          { "change": "4b227777d4dd1fc6", "context": "e3b0c44298fc1c14" }
        ]
      }
    }
  }
}
```

### Lock-and-rename write protocol

Every mutation goes through `ReviewStore::update`:

1. Acquire an exclusive OS advisory lock (`File::lock`, Rust 1.89+) on a sibling `<target-hash>.lock` file.
2. Re-read `<target-hash>.json` from disk inside the lock so concurrent replies from an agent or viewed marks from another window are never lost.
3. Reject files whose `version != 2` without overwriting them.
4. Run the mutation closure. If neither `threads` nor `viewed` changed, skip writing.
5. If the review is now empty, delete `<target-hash>.json`. Otherwise serialize to a sibling temp file (`<target-hash>.json.<pid>.tmp`) and atomically `fs::rename` it over `<target-hash>.json`.

### Live TUI pickup without filesystem watches

On each event-loop tick, `AppState::reload_review_if_changed()` compares `StoreStamp` (`(modified_time, len)` from a single `stat()` call) against the last loaded stamp. Whenever `lumiere thread reply`, `lumiere review clear`, or another Lumiere window updates the review, the stamp changes, Lumiere reloads `threads` and `viewed` state (preserving GitHub-synced `viewed_files` in PR mode), and marks the frame `dirty`. This works even when `--watch` is off.

## Agent host architecture (`src/review/agent/`)

Live agent integration is abstracted behind the `AgentHost` trait in `src/review/agent/mod.rs`, following the same boundary pattern as `vcs::VcsBackend`:

- **`AgentHost`** defines four operations: `list_agents(review_roots)`, `find_agent(target_hint)`, `inspect_agent(id)`, and `send_message(id, message)`.
- **`AgentTarget`, `AgentStatus`, and `AgentState`** represent an opaque host-owned ID, human-readable location label, working directory, agent name, and semantic state (`Idle`, `Working`, `Blocked`, `Done`, `Error`, `Other`, `Unknown`).
- **`AgentLink`** owns attachment state, `Blocked` send refusal, prompt formatting, and control-character stripping without importing any host-specific types.
- **Shared host primitives (`mod.rs` and `process.rs`):**
  - `run_cli_output`, `run_cli_text`, and `run_cli_json` enforce a 3-second CLI timeout (`CLI_TIMEOUT`) with concurrent stdout/stderr draining and JSON error extraction.
  - `EnvOverride`, `SessionScope` (`Current` vs. `Named` encoded with `TARGET_ID_SEP = '\x1f'`), `any_env_set`, `join_location`, `cwd_in_review_roots`, and `bracketed_paste` eliminate boilerplate across hosts.
  - `process.rs` holds the canonical `KNOWN_AGENTS` alias/package-dir registry, `ProcessSnapshot` (single `ps -e -ww -o pid=,ppid=,tty=,stat=,args=` snapshot matching foreground `+` processes, native binaries, and Node/Bun/Deno/Python-wrapped CLIs), `is_interactive_shell`, and batched `capture_process_cwds` (`lsof -a -d cwd -Ffn -p <pids>`).

### Host auto-detection and environment variables

`resolve_host()` applies precedence `--agent-host` -> `agent_host` config -> `detect_host_kind_with()` -> `NoopHost`. Auto-detection evaluates environment variables in this order:

| Priority | Host | Environment variables checked | Notes |
|---:|---|---|---|
| 1 | `herdr-core` | `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET` | Checked first unless `HERDR_ENV=1`, because `hc` preserves the outer terminal's `TERM_PROGRAM` |
| 2 | `herdr` / `tmux` | `TERM_PROGRAM=herdr` or `TERM_PROGRAM=tmux` | Explicit inner multiplexer `TERM_PROGRAM` |
| 3 | `zellij` | `ZELLIJ`, `ZELLIJ_SESSION_NAME` | Checked ahead of `TERM_PROGRAM=rex`, because Zellij preserves outer `TERM_PROGRAM` |
| 4 | `rex` | `TERM_PROGRAM=rex` | |
| 5 | `herdr` | `HERDR_ENV=1`, `HERDR_PANE_ID`, `HERDR_SOCKET_PATH`, `HERDR_SESSION` | Also honors `HERDR_BIN_PATH` when invoking `herdr` |
| 6 | `tmux` | `TMUX` | Also reads `TMUX_PANE` to exclude Lumiere's own pane |
| 7 | `cmux` | `CMUX_SURFACE_ID`, `CMUX_SOCKET_PATH`, `CMUX_WORKSPACE_ID` | |
| 8 | `rex` | `REX_SESSION`, `REX_BLOCK` | |
| 9 | `kitty` | `KITTY_LISTEN_ON` | Requires an exported socket so `kitty @` never collides with `/dev/tty`. Also reads `KITTY_WINDOW_ID` |
| 10 | `iterm2` | `ITERM_SESSION_ID`, `TERM_PROGRAM=iTerm.app` | macOS only |

### Non-blocking `AgentWorker`

Shelling out to a terminal or multiplexer CLI can take tens to hundreds of milliseconds. To keep startup and typing responsive, `AgentWorker::spawn` runs a dedicated background thread sharing an `Arc<dyn AgentHost>` over `std::sync::mpsc` channels:

- **`AgentRequest::Attach`:** Dispatched immediately on startup before the first frame and updates the footer as soon as discovery finishes.
- **`AgentRequest::Refresh`:** Dispatched every 3 seconds while an agent is attached without overlapping in-flight refreshes. Stale responses for an older target are dropped by opaque `id` comparison.
- **`AgentRequest::FindCandidates`:** Dispatched when the user presses <kbd>A</kbd>, opening the picker right away with cached candidates and refreshing it live when discovery completes.

### Per-host discovery and delivery internals

#### Rex (`src/review/agent/rex.rs`)

- Discovery runs a Lua script via `rex do -s <session> --json` to read each terminal block's `process` (foreground PID and CWD) and [OSC 7501 Program Status](https://www.superlogical.com/rex/docs/build/program-status) (`program_status`).
- Panes qualify only when a known agent's status `owner.pid == foreground.pid` and its CWD falls inside `review_roots`. Candidates are ranked by `updated_at` descending.
- Delivery (`AgentLink::send_comments`) performs a live `inspect_agent` refresh first, aborts on exit or `AgentState::Blocked`, strips non-newline control characters, wraps the payload in bracketed paste (`\x1b[200~...\x1b[201~`), and submits with `rex send-key ... enter`.

#### Herdr TUI (`src/review/agent/herdr.rs`)

- Discovery calls `herdr api snapshot` in one round-trip (targeting the current session via `HERDR_SOCKET_PATH` / `HERDR_SESSION`, or scanning running sessions from `herdr session list --json` when run from outside Herdr).
- Recognized agents in `snapshot.agents` are filtered to `review_roots`, excluding `HERDR_PANE_ID`, and ordered by `(state_change_seq, revision, focused)` descending.
- `inspect_agent` queries `herdr agent get <pane_id>`. Delivery calls `herdr agent prompt <pane_id> <message>`, which applies bracketed paste plus Enter atomically and enforces server-side `agent_blocked` and foreground-process checks.

#### Herdr Core (`src/review/agent/herdr_core.rs`)

- Discovery calls `hc ls --json` for live terminals reporting a known OSC 7501 agent (excluding `HC_TERMINAL_ID`), then calls `hc get --json -- <address>` for foreground process and CWD details, ranking by `status_ms` descending.
- Because `hc` retains the last OSC 7501 status after a program exits back to a shell, both `list_agents` and `inspect_agent` require `state == "live"` and a non-shell `foreground.name`.
- Delivery runs `hc send --json -- <address> <message>`, which applies bracketed paste plus Enter atomically and refuses `blocked` terminals unless `--force` is passed.

#### tmux (`src/review/agent/tmux.rs`)

- Discovery calls `tmux list-panes -a -F ...`, filters out dead panes, `TMUX_PANE`, and panes outside `review_roots`, and only then captures one `ProcessSnapshot` to match foreground (`+`) coding agents by TTY or PID subtree.
- Candidates rank by `(window_activity, window_active, pane_active)` descending with `AgentState::Unknown`.
- `inspect_agent` re-queries `tmux display-message -p -t <pane_id>` and the live foreground process so exited or suspended agents detach cleanly. Delivery loads a uniquely named buffer via `tmux load-buffer -b <buf> -`, pastes with `tmux paste-buffer -d -p -r -b <buf> -t <pane_id>` (bracketed paste preserving LF newlines and auto-deleting the buffer), and submits with `tmux send-keys -t <pane_id> Enter`.

#### Zellij (`src/review/agent/zellij.rs`)

- Discovery calls `zellij action list-panes --all --json` for the current session (or scans active non-exited sessions from `zellij list-sessions --no-formatting` when outside Zellij), excluding plugins, exited panes, `ZELLIJ_PANE_ID`, and panes outside `review_roots`.
- Uses hybrid detection: when `pane_command` is not an interactive shell, live OSC 7501 `program_status` records (Zellij 0.46+, PascalCase normalized to lowercase) provide full `AgentState` and `blocked` guards. Otherwise `agent_from_cmdline` inspects `pane_command` with `AgentState::Unknown`. Candidates rank by `(updated_ms, is_focused)` descending.
- Delivery pastes with `zellij action paste -p <pane_id> -- <message>` followed by `zellij action write -p <pane_id> 13` (Enter).

#### cmux (`src/review/agent/cmux.rs`)

- Discovery calls `cmux --id-format both tree --all --json` paired with per-window `cmux --id-format both list-workspaces --json` (`current_directory`), filters to terminal surfaces with a TTY (excluding `CMUX_SURFACE_ID`), and then captures one `ProcessSnapshot` to match foreground agents within `review_roots`.
- Candidates rank by `(workspace_selected, focused, selected)` descending with `AgentState::Unknown`. Target hints accept surface UUIDs or refs (such as `surface:2`) and resolve to the canonical UUID. `inspect_agent` queries `tree` only without re-fetching workspace CWDs.
- Delivery pipes the prompt via stdin to `cmux paste --surface <id> --submit -`, using cmux's native bracketed-paste path and server-side Draft/Dialog guard.

#### Kitty (`src/review/agent/kitty.rs`)

- Requires `KITTY_LISTEN_ON` so `kitty @ --to <addr>` talks over its Unix socket rather than racing Lumiere's `/dev/tty`. Parses `kitty @ --to <addr> ls` across OS windows, tabs, and windows, excluding `is_self` and `KITTY_WINDOW_ID`.
- Uses hybrid detection with zero `ps` calls: when `!at_prompt`, live OSC 7501 `program_status` entries (ranking `blocked` > `error` > `done` > `working` > `idle`, ignoring unseen post-exit `done`/`error` records once the foreground process is no longer an agent) provide full `AgentState` and `blocked` guards. Otherwise `agent_from_argv` inspects `foreground_processes[].cmdline` with `AgentState::Unknown`. Effective CWD prefers the matched foreground process's `cwd` over the window's `cwd`.
- Candidates rank by `(os_window_focused || os_window_active, tab_focused || tab_active, is_focused, is_active, last_focused_at_ms)` descending. Targeted lookups (`find_agent` and `inspect_agent`) use `kitty @ --to <addr> ls --match id:<N>`.
- Delivery pipes one `bracketed_paste(message)` payload to `kitty @ --to <addr> send-text --match id:<N> --stdin` (avoiding Kitty's per-1024-byte chunk wrapping in `--bracketed-paste=enable`), followed by a separate `send-text --match id:<N> --stdin` carrying `\r`.

#### iTerm2 (`src/review/agent/iterm2.rs`)

- Discovery runs a JXA script via `osascript -l JavaScript` (checking `app.running()` first so it never launches iTerm2) across windows, tabs, and sessions (`id`, `name`, `tab_title`, `tty`, `variable({ named: "path" })`, `isAtShellPrompt`), paired with one `ProcessSnapshot` to match foreground coding agents by TTY and PID, excluding the normalized `ITERM_SESSION_ID` GUID (`w0t0pN:<UUID>` -> `<UUID>`).
- Sessions missing iTerm2 Shell Integration `path` fall back to one batched `capture_process_cwds` (`lsof`) call restricted to matched agent PIDs. Candidates rank by `(window_active, tab_active, session_active)` descending with `AgentState::Unknown`. `inspect_agent` short-circuits on the matching session ID and skips both `path` lookup and `lsof`.
- Delivery pipes `bracketed_paste(message)` over stdin (read via `NSFileHandle.fileHandleWithStandardInput` to avoid argv limits and script escaping) to `session.write({ text, newline: false })`, followed by a separate write carrying `\r`.

## `pi` extension split lifecycle (`pi-extension/index.ts`)

`pi-extension/index.ts` mirrors Rust host detection precedence (`HC_TERMINAL_ID` first unless `HERDR_ENV=1`, then `BASE_MUX_DETECTORS` with `TERM_PROGRAM` promotion for `herdr`, `tmux`, and `rex`) and picks one of three execution paths:

1. **Rex native wait:** Calls `rex split ... --wait` directly, zooming the new pane and capturing stdout/stderr into temp files.
2. **Shared script-based split (`runScriptSplit`):** Used by Herdr TUI, Herdr Core (`herdr-app`), tmux, Zellij, cmux, Kitty, and iTerm2. Writes a temporary wrapper script (`run.sh`) that runs `lumiere`, redirects stdout/stderr, and atomically writes the exit status to a temp file, then polls for that status file while checking pane liveness so manually closed panes exit cleanly.
3. **In-place fallback (`runInPlace`):** When no split host is available (or macOS Automation permission is denied in iTerm2), suspends `pi`'s TUI, runs `lumiere` with `--agent-host none`, restores `pi`, and sends any comments written to stdout as a user message.
