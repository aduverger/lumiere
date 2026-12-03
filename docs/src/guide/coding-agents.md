# Coding Agents & Multiplexers

Lumiere turns code review into a live back-and-forth loop with coding agents running alongside it in supported terminal multiplexers — and still works seamlessly outside any multiplexer via stdout export or the `pi` extension.

## Supported multiplexers

| Host | Auto-detected via | Live status (`idle`/`working`/`blocked`) | Exited-agent guard | Waiting-for-input (`blocked`) guard | `/lumiere` zoomed split |
|---|---|---|---|---|---|
| **[Rex](https://rex.dev)** | `TERM_PROGRAM=rex`, `REX_SESSION`, `REX_BLOCK` | Yes (OSC 7501) | Yes | Yes | Yes |
| **[Herdr Core (`hc`)](https://herdr.dev)** | `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET` | Yes (OSC 7501) | Yes | Yes | Yes (via `herdr-app`) |
| **[Herdr TUI](https://herdr.dev/tui/)** | `TERM_PROGRAM=herdr`, `HERDR_ENV=1`, `HERDR_PANE_ID`, `HERDR_SOCKET_PATH`, `HERDR_SESSION` | Yes (native + OSC 7501) | Yes | Yes | Yes |
| **[tmux](https://github.com/tmux/tmux)** | `TERM_PROGRAM=tmux`, `TMUX` | No (omitted) | Yes (foreground process) | No | Yes |
| **[Zellij](https://zellij.dev)** (0.44+) | `ZELLIJ`, `ZELLIJ_SESSION_NAME` | Yes on 0.46+ (OSC 7501); omitted otherwise | Yes (foreground command) | Yes on 0.46+ (OSC 7501) | Yes |
| **[cmux](https://github.com/manaflow-ai/cmux)** | `CMUX_SURFACE_ID`, `CMUX_SOCKET_PATH`, `CMUX_WORKSPACE_ID` | No (omitted) | Yes (foreground process) | Yes (server-side Draft/Dialog guard on send) | Split (unzoomed) |
| **[Kitty](https://sw.kovidgoyal.net/kitty/)** | `KITTY_LISTEN_ON` (`listen_on` + `allow_remote_control`) | Yes (OSC 7501 `program_status`); omitted otherwise | Yes (`foreground_processes`) | Yes (when OSC 7501 `program_status` is reported) | Split (unzoomed) |
| **[iTerm2](https://iterm2.com)** (macOS) | `ITERM_SESSION_ID`, `TERM_PROGRAM=iTerm.app` | No (omitted) | Yes (foreground process + `isAtShellPrompt`) | No | Split (unzoomed) |

When running outside a detected multiplexer or terminal, Lumiere skips discovery (`no agent`) so startup stays instant. Use `--agent-host <auto|rex|herdr|herdr-core|hc|tmux|zellij|cmux|kitty|iterm2|none>` (or `"agent_host"` in `lumiere.config.json`) to override detection — for example, to target a running Rex, Herdr Core, Herdr TUI, tmux, Zellij, cmux, Kitty, or iTerm2 session from an external terminal or to disambiguate nested multiplexers.

## How live agent discovery works

When you open `lumiere diff`, Lumiere discovers running agents in the background:

1. It resolves the active multiplexer host (auto-detected from environment variables, or overridden via `--agent-host` / `agent_host`).
2. It scans sessions, workspaces, and terminal panes for recognized coding agents whose working directory is at or inside the reviewed repository (or workspace root).
3. It attaches to the most recently active matching agent pane and shows its name and state in the footer (for example, `· pi idle`, `· claude working`, or `· codex idle`).
4. The attached agent's status refreshes automatically in the footer.

### Recognized agents

- **Rex & Herdr Core (`hc`):** coding agents reporting [OSC 7501 Program Status](https://www.superlogical.com/rex/docs/build/program-status) — tested with `pi`, `claude-code`, `codex` (0.163+), and `antigravity`, and also matching `claude`, `agy`, `opencode`, `hermes`, `grok`, and `grok-build`. Works regardless of frontend (`herdr-app` desktop client, `hc attach` over SSH, etc.).
- **Herdr TUI:** any coding agent recognized by Herdr's agent detection (`herdr agent list`, including `pi`, `claude`, `codex`, `agy`, `opencode`, `gemini`, `cursor`, `hermes`, `grok`, and others).
- **tmux:** foreground processes matching `pi`, `claude` / `claude-code`, `codex`, `opencode`, `agy` / `antigravity`, `hermes`, `grok`, or `grok-build` (both native binaries and Node/Bun/Deno/Python-wrapped CLIs). Because tmux does not expose OSC 7501 agent states, the footer omits the status word (showing e.g. `· claude-code`) and does not enforce a `blocked` waiting-for-input guard, while still checking the live foreground process before sending so exited agents never receive input in your shell.
- **Zellij (0.44+):** hybrid detection using native [OSC 7501 Program Status](https://www.superlogical.com/rex/docs/build/program-status) records (`program_status`, available in Zellij 0.46+) for live `idle`/`working`/`blocked` states and waiting-for-input guards, falling back to foreground `pane_command` inspection (`pi`, `claude`/`claude-code`, `codex`, `opencode`, `agy`/`antigravity`, `hermes`, `grok`, `grok-build`, including runtime-wrapped CLIs) when an agent does not emit OSC 7501 or on Zellij 0.44–0.45. Stale OSC 7501 records are ignored once the pane returns to an interactive shell.
- **cmux:** terminal surfaces whose TTY foreground process matches `pi`, `claude`/`claude-code`, `codex`, `opencode`, `agy`/`antigravity`, `hermes`, `grok`, or `grok-build` (both native binaries and runtime-wrapped CLIs) within matching workspace directories. Footer status words are omitted (`AgentState::Unknown`), while delivery uses `cmux paste --submit`, which preserves multi-line bracketed paste and enforces cmux's server-side Draft and Dialog guard so open prompts or permission dialogs refuse input cleanly.
- **Kitty:** requires a remote-control socket in `kitty.conf` (`allow_remote_control socket-only` or `yes`, plus `listen_on unix:/tmp/kitty`, which exports `KITTY_LISTEN_ON`) so background polling never contends with Lumiere's `/dev/tty`. Uses hybrid detection: native [OSC 7501 Program Status](https://www.superlogical.com/rex/docs/build/program-status) (`program_status` in `kitty @ ls`) provides live `idle`/`working`/`blocked` states and waiting-for-input guards, falling back to Kitty's native `foreground_processes[].cmdline` (`pi`, `claude`/`claude-code`, `codex`, `opencode`, `agy`/`antigravity`, `hermes`, `grok`, `grok-build`, including runtime-wrapped CLIs) without spawning `ps`. Unseen post-exit `done`/`error` records and shell prompts (`at_prompt`) are filtered so exited agents detach cleanly.
- **iTerm2 (macOS):** uses `osascript` (JXA) to enumerate running iTerm2 sessions without launching iTerm2 if it is closed, paired with POSIX TTY foreground-process inspection (`pi`, `claude`/`claude-code`, `codex`, `opencode`, `agy`/`antigravity`, `hermes`, `grok`, `grok-build`, including runtime-wrapped CLIs). Working directories come from iTerm2's `path` variable (when Shell Integration or OSC 7 is enabled) and fall back to a batched `lsof` lookup on matched agent PIDs when absent. macOS prompts once for Automation permission to control iTerm2. Footer status words are omitted (`AgentState::Unknown`) and no `blocked` guard is enforced, while the live foreground process and `isAtShellPrompt` guard ensure exited agents detach cleanly.

Press <kbd>A</kbd> at any time to open the **Agents** picker, switch to another running agent pane, or choose `none` to detach. You can also target an explicit pane ID or agent name at startup with `--agent-target <TARGET>` (or the `--agent-block` alias for Rex).

## Safety guards before sending

Before sending comments to a terminal pane, Lumiere checks that delivery is safe:

- **Active-agent check:** If the attached agent exits back to your shell (or is no longer the foreground process), Lumiere detaches automatically and refuses to paste comments into your shell.
- **Waiting-for-input guard:** On hosts that report agent state (`rex`, `herdr-core`, `herdr`, and `zellij` 0.46+ / `kitty` with OSC 7501 agents), if the agent is paused on a permission or confirmation prompt (`blocked`), Lumiere keeps your comments queued and notifies `<agent> is waiting for you` instead of submitting into its prompt. On `cmux`, `cmux paste --submit` enforces a server-side Draft/Dialog guard on send and keeps comments queued if an agent prompt draft or confirmation dialog is open.
- **Safe multi-line pasting:** Multi-line comments are delivered via bracketed paste followed by Enter rather than triggering premature submission line by line.

## What the agent receives and how it replies

When you send one or more comments, Lumiere delivers a structured prompt containing:

- Each thread's ID, file path, line range, side (`LEFT` / `RIGHT`), and (for the first comment on a thread) the anchored code snippet.
- Instructions asking the agent to reply inside the thread first (and wait for your approval before editing code).
- The exact `lumiere thread reply` command to run (plus `lumiere thread show` when continuing a thread with earlier comments).

Agents interact with review threads using three CLI subcommands:

```bash
# List threads sent to the agent for the active branch (--awaiting filters to ones waiting for a reply; --all includes every stored review)
lumiere thread list [--awaiting] [--all] [--json] [--repo PATH]

# Inspect full history and anchored code for one thread
lumiere thread show <thread-id> [--json] [--repo PATH]

# Post a reply into the thread (immediately reflected in the open Lumiere UI)
lumiere thread reply <thread-id> --body "Agreed — I can extract that helper." [--repo PATH] [--author NAME]
echo "Multiline reply" | lumiere thread reply <thread-id> --stdin [--repo PATH]
```

> **Privacy of drafts:** Queued comments that you have not sent yet are invisible to `lumiere thread list`, `show`, and `reply`. Resolved threads reject new agent replies until you reopen them.

## Using `/lumiere` inside `pi`

After symlinking `pi-extension/` into `~/.pi/agent/extensions/lumiere` and running `/reload`:

```text
/lumiere                    # runs: lumiere diff origin/main...- --watch
/lumiere diff HEAD~3..-     # passes any custom lumiere arguments
```

- **Inside Rex, Herdr TUI, `herdr-app` (Herdr Core), tmux, Zellij, cmux, Kitty (with `KITTY_LISTEN_ON`), or iTerm2 (macOS):** `/lumiere` opens Lumiere in a split pane beside `pi` (zoomed where supported; side-by-side in `cmux`, `kitty`, and `iterm2`), passing `--agent-host` and `--agent-target` automatically so comments flow straight to that `pi` session while `pi` stays active. Unzoom the pane to view both side by side. If macOS Automation permission is denied in iTerm2, `/lumiere` falls back to running in place.
- **Elsewhere (including headless `hc attach` without `herdr-app`):** `/lumiere` temporarily suspends `pi`'s TUI while you review. Leave comments, then press <kbd>s</kbd> and <kbd>Enter</kbd> to exit and hand the formatted review directly to `pi` as a user message. Pressing <kbd>q</kbd> discards sending.

Set `LUMIERE_BIN=/path/to/lumiere` if your `lumiere` binary is not on `PATH`.
