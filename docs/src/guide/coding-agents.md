# Coding Agents & Multiplexers

Lumiere connects directly to coding agents running in nearby terminal panes so you can review code and discuss fixes in one loop. Outside a supported terminal or multiplexer, it still works cleanly through stdout export or the `pi` extension.

## How agent discovery works

When you open `lumiere diff`, Lumiere looks for coding agents in the background without slowing down startup:

1. It detects the terminal or multiplexer you are running inside.
2. It finds coding agents working in the repository or workspace you are reviewing.
3. It attaches to the most recently active agent and displays its name (and live status, when supported) in the footer, such as `· pi idle` or `· claude-code`.
4. While the review stays open, Lumiere keeps the agent's status updated in the background.

Press <kbd>A</kbd> at any time to open the **Agents** picker, switch to another running agent, or select `none` to detach.

### Recognized coding agents

Lumiere recognizes **pi**, **Claude Code** (`claude`), **Codex**, **Antigravity** (`agy`), **OpenCode**, **Hermes**, and **Grok** (`grok` and `grok-build`). Inside Herdr TUI, it also recognizes any additional agents reported by Herdr (such as Gemini and Cursor).

## Supported terminals and multiplexers

| Host | Setup needed | Live status (`idle`/`working`/`blocked`) | Waiting-for-input guard | `/lumiere` in `pi` |
|---|---|---|---|---|
| **[Rex](https://rex.dev)** | None | Yes | Yes | Zoomed split |
| **[Herdr Core (`hc`)](https://herdr.dev)** | None | Yes | Yes | Zoomed split (with `herdr-app`) |
| **[Herdr TUI](https://herdr.dev/tui/)** | None | Yes | Yes | Zoomed split |
| **[tmux](https://github.com/tmux/tmux)** | None | No | No | Zoomed split |
| **[Zellij](https://zellij.dev)** (0.44+) | None | Yes on 0.46+ | Yes on 0.46+ | Zoomed split |
| **[cmux](https://github.com/manaflow-ai/cmux)** | None | No | Yes | Side-by-side split |
| **[Kitty](https://sw.kovidgoyal.net/kitty/)** | Enable remote control socket in `kitty.conf` (see below) | Yes (when agent reports status) | Yes (when agent reports status) | Side-by-side split |
| **[iTerm2](https://iterm2.com)** (macOS) | Approve macOS Automation prompt once | No | No | Side-by-side split |

### Setup notes for specific terminals

- **Kitty:** Add two lines to `kitty.conf` and restart Kitty so Lumiere can talk to Kitty over its socket instead of the active terminal:

  ```conf
  allow_remote_control socket-only
  listen_on unix:/tmp/kitty
  ```

- **iTerm2 (macOS):** macOS prompts once for Automation permission so Lumiere can inspect sessions and open splits. Enabling iTerm2 Shell Integration is optional, and makes working-directory lookup faster.
- **Overriding detection:** If you run nested multiplexers, or want to target a multiplexer from an external terminal, pass `--agent-host <HOST>` (or set `"agent_host"` in [configuration](../reference/configuration.md)). You can also pin a specific pane or agent at startup with `--agent-target <TARGET>`.

## Safety checks before sending

Before Lumiere sends comments to an agent pane, it checks that the pane is ready to receive them:

- **Exited-agent guard:** On every supported host, Lumiere verifies the agent is still running in the foreground before sending. If the agent exited back to your shell, Lumiere detaches and refuses to paste comments into your shell prompt.
- **Waiting-for-input guard:** On hosts that know whether an agent is waiting on a confirmation or permission prompt, Lumiere keeps your comments queued and shows `<agent> is waiting for you` instead of submitting into the prompt. Answer the agent, then press <kbd>s</kbd> to send.
- **Safe multi-line delivery:** Multi-line comments are pasted as one block and submitted once, rather than sending line by line.

## Working over SSH

Local macOS terminals such as iTerm2, cmux, and Kitty run on your laptop rather than on the remote machine, so a remote `lumiere` process cannot inspect or type into their local panes over plain SSH.

When working on a remote machine, run a multiplexer on the remote host:

- **Best option in iTerm2:** Use iTerm2's built-in tmux integration (`tmux -CC`):

  ```bash
  ssh -t your-host 'tmux -CC new -A -s dev'
  ```

  iTerm2 renders remote tmux panes as native iTerm2 tabs and split panes on your Mac, while Lumiere on the remote machine auto-detects `tmux` and works end to end (including `/lumiere` splits).
- **Other remote options:** Plain `tmux`, `zellij`, `herdr`, or `rex` running on the remote host also work natively.

## How agents read and reply to threads

When you send comments, Lumiere delivers a structured message with each thread's ID, file path, line range, anchored code, and the exact command for replying. It instructs the agent to answer in the thread first and wait for your approval before editing code.

Agents interact with review threads through three subcommands:

```bash
# List threads sent to the agent on the current branch
lumiere thread list [--awaiting] [--all] [--json] [--repo PATH]

# View full history and anchored code for one thread
lumiere thread show <thread-id> [--json] [--repo PATH]

# Reply to a thread (shows up live in the open Lumiere window)
lumiere thread reply <thread-id> --body "Agreed, I can extract that helper." [--repo PATH] [--author NAME]
echo "Multiline reply" | lumiere thread reply <thread-id> --stdin [--repo PATH]
```

> **Drafts stay private:** Queued comments you have not sent yet are hidden from `lumiere thread list`, `show`, and `reply`. Resolved threads reject new agent replies until you reopen them.

## Using `/lumiere` in `pi`

After installing `@aduverger/pi-lumiere` (see [Installing the `pi` extension](../getting-started/installation.md#installing-the-pi-extension)):

```text
/lumiere                    # runs: lumiere diff origin/main...- --watch
/lumiere diff HEAD~3..-     # passes any lumiere diff arguments
```

- **Inside a supported terminal or multiplexer:** `/lumiere` opens Lumiere in a split pane beside `pi` (zoomed where supported) and attaches it straight to that `pi` session while `pi` keeps running. Unzoom the pane whenever you want to see both side by side. If macOS Automation permission is denied in iTerm2, `/lumiere` falls back to running in place.
- **Outside a supported split host (including headless `hc attach` without `herdr-app`):** `/lumiere` pauses `pi`'s UI while you review. Leave your comments, then press <kbd>s</kbd> and <kbd>Enter</kbd> to exit and hand the formatted review directly to `pi` as a user message. Press <kbd>q</kbd> to cancel.

Set `LUMIERE_BIN=/path/to/lumiere` if `lumiere` is not on your `PATH`.

For detection order, status protocols, and per-host discovery and delivery internals, see [Threads, Storage & Agent Protocol](../architecture/threads-and-agents.md).
