# Threads, Storage & Agent Protocol

Lumiere's review loop is designed so the interactive TUI (`lumiere diff`) and external agent commands (`lumiere thread ...`) can safely read and mutate the same conversation concurrently.

## Data model (`src/review/thread.rs` & `src/review/store.rs`)

Each review session is stored as a `Review` record scoped to `(repository_common_dir, ReviewTarget)` holding both `threads` and `viewed` state:

- **`ReviewTarget`:** `Branch { name }`, `Pr { owner, repo, number }`, `Commit { sha }`, or `Detached`. Reviewing an explicit range such as `main..feat/auth` from `main` resolves to `Branch { name: "feat/auth" }`, sharing the same review as checking out `feat/auth`.
- **`Thread` records:**
  - **`id`:** 8-hex-character identifier (e.g. `1a2b3c4d`).
  - **`file` (`filename`):** Repository-relative path.
  - **`target`:** Either `AnnotationTarget::File` or `AnnotationTarget::LineRange { side: Old | New, start_line, end_line }` (1-indexed inclusive).
  - **`anchor_text` / `context_before` / `context_after`:** Exact text of the anchored lines plus up to 2 surrounding lines on the same side, used for relocating threads across edits (including disambiguating duplicate lines) and showing context to agents.
  - **`outdated` / `resolved`:** Lifecycle flags.
  - **`comments`:** Ordered list of `Comment { id, author: Human | Agent, author_name, body, created_at, queued }`.
- **`ViewedState`:**
  - **`files` (`BTreeMap<path, ViewedFileState>`):** Stores a length-prefixed SHA-256 `fingerprint` of `(old_content, new_content)`, a `viewed` boolean, and a `BTreeSet<HunkFingerprint>` (`{ change, context }` text-only hashes without line numbers).
  - **`commits`:** Per-commit map used by `--stacked` so each commit SHA tracks its own viewed files and hunks independently inside the branch's review.

### Visibility, turn-taking, and staleness semantics

- **Queued drafts (`queued: true`):** Newly created reviewer comments start queued until sent via `Enter` or `s`. All `lumiere thread` subcommands ignore queued comments, and a thread containing only queued comments is invisible to agents.
- **Awaiting agent (`thread.awaiting_agent()`):** True when a thread is open (`!resolved`) and its most recent non-queued comment was written by `Author::Human`.
- **Outdated anchor refresh (`refresh_anchors`):** On every diff reload:
  - File-level threads are outdated only if the file left the diff.
  - Line-range threads check if the lines at `start_line..=end_line` still match `anchor_text`. If not, Lumiere searches the same panel side for `anchor_text`: a unique match shifts `start_line..=end_line`; multiple matches are disambiguated with `context_before` and `context_after`; zero or still-ambiguous matches flag `outdated = true`.
- **Viewed-file & viewed-hunk staleness (`match_viewed_hunks`):**
  - A file remains marked viewed iff its `(old_content, new_content)` fingerprint still matches.
  - Saved `HunkFingerprint`s match in two passes: (1) exact `(change, context)` match to distinguish duplicate hunks in different functions; (2) unique `change`-only fallback so edits to an adjacent unchanged line do not invalidate a unique hunk. Adding lines or editing another hunk unmarks the file checkbox while keeping untouched hunks dimmed.

## Concurrent persistence (`src/review/store.rs`)

Reviews are stored outside the repository working tree so Git status stays completely clean:

```text
<state_dir>/lumiere/<sha256(canonical_common_dir)[..16]>/reviews/<sha256(target_key)[..16]>.json
```

Where `<state_dir>` is `$XDG_STATE_HOME` (default `~/.local/state`) on Linux and `~/Library/Application Support` on macOS. Hashing the shared VCS common directory (`git --git-common-dir` or `.jj/repo`) lets linked `git worktree` checkouts and Jujutsu workspaces share the same repository reviews. Empty reviews (zero threads and zero viewed marks) are never written — and are deleted if cleared — so untouched branches leave no files on disk.

### Schema (v1)

```json
{
  "version": 1,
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
          "queued": false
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

### Lock-and-rename concurrency protocol

Every write goes through `ReviewStore::update`:

1. Acquire an exclusive OS advisory lock (`File::lock`, Rust 1.89+) on a sibling `<target-hash>.lock` file.
2. Re-read the latest `<target-hash>.json` from disk inside the lock (so concurrent replies written by an agent or viewed marks toggled in another window are never clobbered).
3. Reject files whose `version != 1` without overwriting them (forward-compatibility safety).
4. Apply the mutation closure. If neither `threads` nor `viewed` changed, skip writing.
5. If the review is now empty, remove `<target-hash>.json`; otherwise write serialized JSON to a sibling temp file (`<target-hash>.json.<pid>.tmp`) and atomically `fs::rename` it over `<target-hash>.json`.

### Live TUI pickup without filesystem watches

On every loop tick, `AppState::reload_review_if_changed()` compares `StoreStamp` (`(modified_time, len)` from a single `stat()` call) against the last loaded stamp. Whenever an agent runs `lumiere thread reply`, a user runs `lumiere review clear`, or another Lumiere window updates the same review, the stamp changes and Lumiere reloads `threads` and `viewed` state (preserving GitHub-synced `viewed_files` in PR mode) and marks the frame `dirty` — even when `--watch` is off.

## Agent host architecture (`src/review/agent/`)

Live coding-agent integration is decoupled from any single terminal or multiplexer via the `AgentHost` trait in `src/review/agent/mod.rs` (mirroring how `vcs::VcsBackend` abstracts Git and Jujutsu):

- **`AgentHost`** exposes four host operations: `list_agents(review_roots)`, `find_agent(target_hint)`, `inspect_agent(id)`, and `send_message(id, message)`.
- **`AgentTarget` / `AgentStatus` / `AgentState`** represent an opaque host-owned target ID, human-readable location label, working directory, app name, and semantic state (`Idle`, `Working`, `Blocked`, `Done`, `Error`, `Other`, `Unknown`).
- **`AgentLink`** owns attachment state, `Blocked` send refusal, prompt formatting, and control-character stripping without importing any host-specific types.
- **`AgentHostKind` & `resolve_host()`** select the active host with precedence `--agent-host` CLI flag → `agent_host` config → environment auto-detection (`HC_TERMINAL_ID`/`HC_TERMINAL_SOCKET` first unless `HERDR_ENV=1`, then `TERM_PROGRAM` for `herdr`/`tmux`, then `ZELLIJ`/`ZELLIJ_SESSION_NAME` ahead of inherited `TERM_PROGRAM=rex`, then remaining mux-specific env vars) → `NoopHost`.
- **Built-in hosts:** `RexHost` (`src/review/agent/rex.rs`), `HerdrHost` (`src/review/agent/herdr.rs`), `HerdrCoreHost` (`src/review/agent/herdr_core.rs`), `TmuxHost` (`src/review/agent/tmux.rs`), `ZellijHost` (`src/review/agent/zellij.rs`), `CmuxHost` (`src/review/agent/cmux.rs`), `KittyHost` (`src/review/agent/kitty.rs`), and `Iterm2Host` (`src/review/agent/iterm2.rs`) share bounded-timeout CLI execution, CWD root matching, JSON error extraction, bracketed-paste helpers (`src/review/agent/mod.rs`), and foreground-process/command helpers (`src/review/agent/process.rs`).

### Non-blocking `AgentWorker`

Shelling out to a multiplexer CLI takes tens to hundreds of milliseconds. To keep startup and typing completely stall-free, `AgentWorker::spawn` runs a dedicated background thread sharing an `Arc<dyn AgentHost>` over `std::sync::mpsc` channels:

- **`AgentRequest::Attach`** — dispatched immediately on startup before the first frame; updates the footer as soon as the host responds.
- **`AgentRequest::Refresh`** — dispatched every 3 seconds while an agent target is attached (never overlapping an in-flight refresh; stale responses for a previously attached target are ignored by opaque `id` comparison).
- **`AgentRequest::FindCandidates`** — dispatched when the user presses <kbd>A</kbd>, opening the picker immediately with cached candidates and refreshing it live when discovery finishes.

### Rex host discovery & delivery (`src/review/agent/rex.rs`)

- Discovery executes a single Lua script via `rex do -s <session> --json` to read each terminal block's `process` (foreground PID and CWD) and `program_status` (OSC 7501 records).
- Only panes where a recognized coding agent's status `owner.pid == foreground.pid` and whose CWD is inside one of the `review_roots` qualify.
- Delivery (`AgentLink::send_comments`) performs a live `inspect_agent` refresh first, aborts if the agent exited or its state is `AgentState::Blocked`, strips non-newline control characters, and delegates to `RexHost::send_message`, which wraps the prompt in bracketed paste (`\x1b[200~...\x1b[201~`) and submits with `rex send-key ... enter`.

### Herdr host discovery & delivery (`src/review/agent/herdr.rs`)

- Discovery calls `herdr api snapshot` in a single round-trip (using `HERDR_BIN_PATH` when present and targeting the current session via `HERDR_SOCKET_PATH` / `HERDR_SESSION`, or scanning running sessions from `herdr session list --json` when invoked from outside Herdr).
- Recognized agents in `snapshot.agents` are filtered to `review_roots`, excluding Lumiere's own `HERDR_PANE_ID`, and ordered by `(state_change_seq, revision, focused)` descending.
- Refresh (`inspect_agent`) queries `herdr agent get <pane_id>` (returning `None` once the agent exits), and delivery submits via `herdr agent prompt <pane_id> <message>`, which applies bracketed paste + Enter atomically and enforces server-side `agent_blocked` and foreground-process checks.

### Herdr Core (`hc`) host discovery & delivery (`src/review/agent/herdr_core.rs`)

- Discovery calls `hc ls --json` for live terminals reporting a known OSC 7501 agent (skipping `HC_TERMINAL_ID`), then queries `hc get --json -- <address>` for full foreground-process and CWD details, ordering candidates by `status_ms` descending.
- Because `hc` preserves the last OSC 7501 status after a program exits back to an interactive shell, `inspect_agent` and `list_agents` require both `state == "live"` and a non-shell `foreground.name`.
- Delivery submits via `hc send --json -- <address> <message>`, which applies bracketed paste + Enter atomically and refuses `blocked` terminals unless `--force` is passed.

### tmux host discovery & delivery (`src/review/agent/tmux.rs`)

- Discovery runs `tmux list-panes -a -F ...` together with one POSIX `ps -e -ww -o pid=,ppid=,tty=,stat=,args=` snapshot (`src/review/agent/process.rs`) to identify non-dead panes (excluding `TMUX_PANE`) whose foreground process group (`+` in `stat`) matches a known coding agent — handling native binaries as well as Node/Bun/Deno/Python-wrapped CLIs — and whose CWD is inside `review_roots`.
- Candidates are ordered by `(window_activity, window_active, pane_active)` descending and carry `AgentState::Unknown` (status word omitted from the footer; no `blocked` guard).
- Refresh (`inspect_agent`) re-queries `tmux display-message -p -t <pane_id>` and the live foreground process so exited or suspended agents detach automatically. Delivery loads a uniquely named temporary buffer via `tmux load-buffer -b <buf> -`, pastes with `tmux paste-buffer -d -p -r -b <buf> -t <pane_id>` (bracketed paste preserving LF newlines, then auto-deleting the buffer), and submits with `tmux send-keys -t <pane_id> Enter`.

### Zellij host discovery & delivery (`src/review/agent/zellij.rs`)

- Discovery calls `zellij action list-panes --all --json` for the active session (or iterates active non-exited sessions from `zellij list-sessions --no-formatting` when invoked from outside Zellij), skipping plugins, exited panes, Lumiere's own `ZELLIJ_PANE_ID`, and panes outside `review_roots`.
- Each pane uses hybrid detection: when `pane_command` is not an interactive shell, live OSC 7501 `program_status` entries (Zellij 0.46+, PascalCase states normalized to lowercase) provide full `AgentState` and `blocked` guards; otherwise `agent_from_cmdline` inspects `pane_command` directly with `AgentState::Unknown`. Candidates are ordered by `(updated_ms, is_focused)` descending.
- Delivery pastes via `zellij action paste -p <pane_id> -- <message>` (native bracketed paste preserving newlines) followed by `zellij action write -p <pane_id> 13` (Enter).

### cmux host discovery & delivery (`src/review/agent/cmux.rs`)

- Discovery runs `cmux --id-format both tree --all --json` paired with per-window `cmux --id-format both list-workspaces --json` (`current_directory`) and one POSIX `ps` snapshot (`src/review/agent/process.rs`) to match terminal surfaces (`type == "terminal"`) whose TTY foreground process is a recognized coding agent and whose workspace directory falls inside `review_roots`, excluding `CMUX_SURFACE_ID`.
- Candidates are ordered by `(workspace_selected, focused, selected)` descending and carry `AgentState::Unknown`. Target hints accept either surface UUIDs or refs (e.g. `surface:2`) and resolve to the canonical surface UUID. Refresh (`inspect_agent`) queries `tree` only without re-fetching workspace CWDs.
- Delivery pipes the review prompt via stdin to `cmux paste --surface <id> --submit -`, using cmux's native Cmd+V bracketed-paste path and server-side Draft/Dialog guard.

### Kitty host discovery & delivery (`src/review/agent/kitty.rs`)

- Discovery requires `KITTY_LISTEN_ON` (so `kitty @ --to <addr>` talks strictly over its Unix socket without racing Lumiere's `/dev/tty`) and parses `kitty @ --to <addr> ls` across OS windows, tabs, and windows, excluding `is_self` and `KITTY_WINDOW_ID`.
- Detection is hybrid with zero `ps` calls: when `!at_prompt`, live OSC 7501 `program_status` entries (ranking `blocked` > `error` > `done` > `working` > `idle`, ignoring unseen post-exit `done`/`error` records when the foreground process is no longer an agent) provide full `AgentState` and `blocked` guards; otherwise `agent_from_argv` inspects `foreground_processes[].cmdline` directly with `AgentState::Unknown`. Effective CWD prefers the matched foreground process's `cwd` over the window's `cwd`.
- Candidates are ordered by `(os_window_focused || os_window_active, tab_focused || tab_active, is_focused, is_active, last_focused_at_ms)` descending. Targeted lookup (`find_agent` and `inspect_agent`) queries `kitty @ --to <addr> ls --match id:<N>`.
- Delivery pipes a single `bracketed_paste(message)` payload to `kitty @ --to <addr> send-text --match id:<N> --stdin` (avoiding Kitty's per-1024-byte chunk wrapping of `--bracketed-paste=enable`) followed by a separate `send-text --match id:<N> --stdin` carrying `\r`.

### iTerm2 host discovery & delivery (`src/review/agent/iterm2.rs`)

- Discovery runs a JXA script via `osascript -l JavaScript` (checking `app.running()` first so it never launches iTerm2) across windows, tabs, and sessions (`id`, `name`, `tab_title`, `tty`, `variable({ named: "path" })`, `isAtShellPrompt`), paired with one POSIX `ps` snapshot (`src/review/agent/process.rs`) to detect foreground coding agents by TTY and PID, excluding the normalized `ITERM_SESSION_ID` GUID (`w0t0pN:<UUID>` → `<UUID>`).
- Sessions without iTerm2 Shell Integration `path` fall back to a single batched `lsof -a -d cwd -Ffn -p <pids>` call restricted to matched agent PIDs. Candidates are ordered by `(window_active, tab_active, session_active)` descending and carry `AgentState::Unknown`. Targeted lookup (`inspect_agent`) short-circuits on the matching session ID and skips both `variable({ named: "path" })` and `lsof`.
- Delivery pipes `bracketed_paste(message)` via stdin (read with `NSFileHandle.fileHandleWithStandardInput` so payloads avoid argv limits and script escaping) to `session.write({ text, newline: false })`, followed by a separate write carrying `\r`.
