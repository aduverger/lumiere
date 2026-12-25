<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-wordmark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/light/logo-wordmark.svg" />
    <img src="assets/light/logo-wordmark.svg" width="360" alt="Lumiere" />
  </picture>
</p>

<p align="center">
  <strong>Your agent, inside the diff.</strong>
</p>

<p align="center">
  <a href="https://lumiere.computer"><strong>lumiere.computer</strong></a> ·
  <a href="https://lumiere.computer/docs/">Docs</a> ·
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#comparison">Comparison</a> ·
  <a href="#going-deeper">Reference</a> ·
  <a href="#development">Development</a>
</p>

<p align="center">
  <a href="https://github.com/aduverger/lumiere/releases"><img src="https://img.shields.io/github/v/release/aduverger/lumiere?style=flat-square" alt="Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT License" /></a>
  <a href="https://crates.io/crates/lumiere-cli"><img src="https://img.shields.io/badge/rust-1.97.1%2B-orange?style=flat-square" alt="Rust 1.97.1+" /></a>
</p>

Lumiere is a fast, side-by-side terminal diff viewer for reviewing code with your coding agent. Comment on any line and read the agent's reply in the same thread, right inside the diff.

https://github.com/user-attachments/assets/48b529a3-bca1-42be-812f-800afa171375

```bash
curl -fsSL https://lumiere.computer/install.sh | sh
```

Other install methods (Homebrew, Cargo, mise, Nix) are listed under [Install](#install).

## How it works

1. **Open any diff:** working tree changes, a feature branch (`origin/main...-`), a commit range, a GitHub PR (`--pr 123`), or a multi-repo workspace folder.
2. **Comment right on the code:** focus a hunk (`[` / `]`), select lines with `v` or the mouse, press `i`, and hit `Enter` to send immediately (or `Alt+Enter` / `Ctrl+S` to queue a batch and send together with `s`).
3. **Iterate inside the thread:** Lumiere sends the file, lines, code context, and reply command to your coding agent. When the agent answers with `lumiere thread reply`, its Markdown response appears live inside the open viewer.

### Highlights

- **Two-way review threads:** Inline discussions anchored to selections, hunks, or files with Markdown formatting, syntax-highlighted code blocks, queued batches, resolve/reopen tracking, and a focused modal for long conversations.
- **Hunks-only by default, full file one key away:** Opens focused on changes with three context lines around each hunk, like GitHub PR reviews. Press `z` to expand the full file while keeping your hunk in place.
- **Multi-repository workspaces:** Run `lumiere diff` in a parent folder containing multiple repositories (`api/`, `web/`, and so on), switch with `R`, and send queued feedback across every opened repository in one message.
- **GitHub PRs and stacked commits:** Review PRs with `--pr` or `--detect-pr` with GitHub viewed-file sync, or step commit by commit through a range with `--stacked`.
- **Git and Jujutsu native, built for speed:** Native Git and Jujutsu support with syntax highlighting, ~25 ms startup even on large repositories, and 0% idle watch CPU.
- **Works with your terminal and coding agent:** Auto-detects Rex, Herdr, tmux, Zellij, cmux, Kitty, iTerm2 (macOS), and Seance (Linux), and ships with a native [Herdr plugin](herdr-plugin/) and [`/lumiere`](pi-extension/) extension for [pi](https://github.com/earendil-works/pi).

## Install

### Install script (macOS & Linux)

```bash
curl -fsSL https://lumiere.computer/install.sh | sh
```

### Homebrew (macOS & Linux)

```bash
brew install aduverger/tap/lumiere
```

### Herdr plugin

```bash
herdr plugin install aduverger/lumiere
```

### Cargo (Rust 1.97.1+)

```bash
cargo install lumiere-cli --locked
```

See the [installation guide](https://lumiere.computer/docs/getting-started/installation/) for `cargo-binstall`, `mise`, Nix, pre-built release archives, custom install paths, and building without Jujutsu (`--no-default-features`).

## Quick start

```bash
lumiere diff                    # uncommitted changes
lumiere diff origin/main...-    # everything this branch adds, uncommitted changes included
lumiere diff HEAD~3..HEAD       # a range of commits
lumiere diff --pr 123           # a GitHub pull request (uses gh CLI)
lumiere diff -w                 # watch mode: auto-reload on file changes
```

Inside the viewer: press `[` / `]` to jump between hunks, `i` to comment, `Enter` to send to the attached agent, `z` to toggle full file, `A` to pick an agent, and `?` for every shortcut.

## Comparison

How Lumiere compares to other interactive terminal code-review tools on features and measured performance. See [lumiere.computer](https://lumiere.computer) and [benches/tui/README.md](benches/tui/README.md) for `diffnav`, `lumen`, `difftastic`, `delta`, `diff-so-fancy`, GNU `diff`, methodology, and complete metrics.

### Features

| Capability | **Lumiere** | [codiff](https://github.com/nkzw-tech/codiff) | [revdiff](https://github.com/umputun/revdiff) | [plannotator-tui](https://github.com/plannotator/plannotator-tui) | [hunk](https://github.com/modem-dev/hunk) |
| --- | :---: | :---: | :---: | :---: | :---: |
| Live two-way agent threads in TUI | ✅ | Ask¹ | ❌ | ❌ | ❌ |
| Multi-repo workspace review | ✅ | ❌ | ❌ | ❌ | ❌ |
| Inline review comments / notes | ✅ | ✅ | ✅ | ✅ | ✅ |
| GitHub PR review | ✅ | ✅ | Via stdin | ✅ | ✅ |
| Watch mode (live auto-reload) | ✅ | ❌² | ❌ | ❌ | ✅ |
| Git & Jujutsu (`jj`) support | ✅ | Git only | ✅³ | Git only | ✅³ |
| Hunks-only & full-file toggle | ✅ | ❌ | ✅ | ✅ | ✅ |
| Split & unified / auto layouts | ✅ | ✅ | Unified | ✅ | ✅ |
| Git pager / stdin patch mode | ❌ | ❌ | ✅ | ❌ | ✅ |
| Markdown / plan review & gate | ❌ | App only | ✅ | ✅ | ❌ |

<sup>¹ `codiff` supports one-off Q&A (`a`) and LLM walkthroughs, not persistent two-way agent threads in the diff. ² `codiff` polls for changes and prompts for manual reload (`r`). ³ `revdiff` also supports Mercurial (`hg`); `hunk` also supports Sapling (`sl`).</sup>

### Performance

Median of 5 runs on Linux (`aarch64`, 2 vCPU) using [`benches/tui/bench.py`](benches/tui/bench.py) (`lumiere 0.4.8`, `codiff 1.23.1` TUI, `revdiff 1.15.0`, `plannotator-tui 0.23.0`, `hunk 0.25.0`):

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/benchmarks-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/benchmarks-light.svg" />
    <img src="assets/benchmarks-light.svg" width="840" alt="Lumiere benchmark comparison chart against codiff, revdiff, plannotator-tui, and hunk" />
  </picture>
</p>

<sub>Lumiere also hits <strong>0.0% idle watch CPU</strong>, opens the 360k-line file in <strong>131.2 ms</strong> (200.3× faster than revdiff, skipped by hunk), and toggles full-file view in <strong>89.3 ms</strong> (patch-hunks only in codiff and plannotator-tui). See the full 21-metric breakdown (including <code>diffnav</code> and <code>lumen</code>) and reproduction steps in <a href="benches/tui/README.md#measured-results">benches/tui/README.md</a>.</sub>

---

## Going deeper

Full guides and architecture notes live at **[lumiere.computer](https://lumiere.computer)**. Below is a quick reference for everyday use.

### What to review

| Reference | Shows |
| --- | --- |
| *(none)* | Uncommitted changes |
| `SHA` | One commit |
| `A..B` | From `A` to `B` |
| `A...B` | From the common ancestor of `A` and `B` to `B` |
| `A..-` | From `A` to the working tree |
| `A...-` | From the common ancestor of `A` and `HEAD` to the working tree |

Use `A...-` on a feature branch so you keep seeing only your branch's changes even after `A` moves forward.

| Option | Effect |
| --- | --- |
| `--watch`, `-w` | Reload automatically when files change |
| `--file PATH`, `-f` | Show only matching files |
| `--focus PATH` | Open focused on this file |
| `--stacked` | Step through a commit range one commit at a time (`Ctrl+L` / `Ctrl+H`) |
| `--pr N`, `--detect-pr` | Review a GitHub PR, or auto-detect the current branch's PR |
| `--wrap` | Soft-wrap long diff lines |
| `--view hunks\|full` | Start in hunks-only (default) or full-file view |
| `--layout auto\|split\|unified` | Diff layout: `auto` (default, switches at 160 diff-pane cols), `split`, or `unified` |
| `--theme NAME`, `-t` | Override the color theme |
| `--agent-host HOST` | Terminal or multiplexer host for agent discovery (`auto`, `rex`, `herdr`, `herdr-core`/`hc`, `tmux`, `zellij`, `cmux`, `kitty`, `iterm2`, `seance`, `none`) |
| `--agent-target TARGET` | Target pane or terminal ID of the coding agent (alias: `--agent-block`) |
| `--vcs git\|jj` | Force the VCS backend (passed before `diff`) |

`lumiere diff` works from any subdirectory of a repository. On Linux, `--watch` skips gitignored directories such as `node_modules` and `.venv`. Files over 1 MB highlight visible lines on demand to stay responsive.

<p align="center">
  <img src="assets/screenshots/diff.png" width="760" alt="Full-file side-by-side diff view with file tree sidebar" />
  <br />
  <sub>Full-file view (<code>z</code>) with file tree sidebar, syntax highlighting, and inline word diffs.</sub>
</p>

### Review threads & coding agents

Select lines with `v` or the mouse, or focus a hunk with `[` / `]`. With neither active, `i` opens a file-level thread. Hunk comments attach to the hunk's new lines (or old lines when viewing only the old panel with `0`).

| Key | Effect |
| --- | --- |
| `i` | Start a thread, reply to an open thread, or edit an unsent comment |
| `Enter` | Open the focused thread modal (or save and send the comment when typing) |
| `Option+Enter`, `Ctrl+S` | Save the comment as queued |
| `Shift+Enter`, `Ctrl+J` | Insert a new line |
| `s` | Send all queued comments together as one message |
| `x` | Resolve or reopen a thread (replying to a resolved thread reopens it) |
| `I` | Open the threads inbox (`Open` / `Unread` / `Resolved` tabs, `m` toggles read/unread, `x` resolves) |
| `A` | Pick which coding agent to attach to (or `none`) |

<table>
  <tr>
    <td width="50%" align="center">
      <img src="assets/screenshots/thread-modal.png" alt="Focused Thread View modal with anchored code, Markdown formatting, and reply box" />
      <br />
      <sub>Press <code>Enter</code> on a thread to open the focused Thread View modal with anchored code and full Markdown.</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/screenshots/agents.png" alt="Agents picker modal showing running coding agents and live status" />
      <br />
      <sub>Press <code>A</code> to attach to any coding agent running in the repository or workspace.</sub>
    </td>
  </tr>
</table>

- **Agent discovery:** Lumiere detects your terminal or multiplexer ([Rex](https://rex.dev), [Herdr Core (`hc`)](https://herdr.dev), [Herdr TUI](https://herdr.dev/tui/), [tmux](https://github.com/tmux/tmux), [Zellij](https://zellij.dev), [cmux](https://github.com/manaflow-ai/cmux), [Kitty](https://sw.kovidgoyal.net/kitty/), [iTerm2](https://iterm2.com) on macOS, or [Seance](https://github.com/no1msd/seance) on Linux) and attaches to coding agents such as pi, Claude Code, Codex, and Antigravity working in the reviewed repository or workspace. Over SSH from iTerm2, run `tmux -CC` on the remote host to keep native iTerm2 tabs and splits alongside full agent support.
- **Safety checks:** Lumiere checks that the agent is still running before sending so it never pastes into a shell prompt. On hosts that report waiting-for-input state, it holds comments in the queue instead of submitting into a confirmation prompt.
- **Without an agent:** `Enter` queues comments, and `s` exits and prints the queued review to stdout.
- **Saved per branch or PR:** Threads and viewed marks persist automatically outside your repository and stay separated per branch, PR, or commit. As code changes, threads follow moved lines or become `outdated`.

Agents and reviewers interact with stored threads and reviews via:

```bash
lumiere thread list [--target TARGET | --all] [--awaiting] [--json] [--repo PATH]
lumiere thread show <thread-id> [--json] [--repo PATH]
lumiere thread new [REFERENCE | --pr N|URL [--origin REPO]] --file PATH [--line N[-M]] [--side new|old] (--body TEXT | --stdin) [--author NAME] [--json] [--repo PATH]
lumiere thread reply <thread-id> (--body TEXT | --stdin) [--repo PATH] [--author NAME]
lumiere thread resolve <thread-id>... [--json] [--repo PATH]
lumiere thread reopen <thread-id>... [--json] [--repo PATH]

lumiere review list [--json] [--repo PATH]
lumiere review clear [--target TARGET | --all] [--repo PATH]

lumiere skill setup [--agent AGENT]... [--project]
lumiere skill remove [--agent AGENT]... [--project]
lumiere skill show
```

Run `lumiere skill setup` to install the built-in `lumiere` agent skill into detected coding agents (Claude Code, Codex, OpenCode, Pi, Antigravity, and Mistral Vibe) so agents can use `lumiere thread` and `lumiere review` commands without running `--help`.

### Multi-repository workspaces

Run `lumiere diff` from a parent folder whose immediate subdirectories are repositories:

```bash
cd ~/code/my-workspace      # contains api/, web/, ...
lumiere diff origin/main...-
```

- Opens the first repository (alphabetically) that has changes. Press `R` to switch repositories.
- Each repository keeps its own threads, viewed markers, and scroll position.
- Pressing `s` sends queued comments across every opened repository in one message.
- Symlinks and plain folders are ignored. `--pr` / PR URLs match the corresponding repository in the workspace (pass a PR URL or `--origin <repo>` when multiple repositories are present); `--detect-pr` and standalone `--stacked` require a single repository.

### Herdr plugin

Lumiere is packaged as a native [Herdr](https://herdr.dev) plugin (Herdr >= 0.9.0, macOS and Linux):

```bash
herdr plugin install aduverger/lumiere
```

Bind a key in `~/.config/herdr/config.toml` to toggle Lumiere as a full-width overlay (or use `open-split`, `open-overlay`, `review-pr`, or `close`):

```toml
[[keys.command]]
key = "cmd+r"
type = "plugin_action"
command = "aduverger.lumiere.toggle"
description = "toggle Lumiere diff"
```

When invoked from a Herdr agent pane, Lumiere opens in that pane's working directory and automatically attaches to that agent. See [herdr-plugin/README.md](herdr-plugin/README.md) for all actions and `config.env` options.

### `pi` command (`/lumiere`)

[`@aduverger/pi-lumiere`](pi-extension/) adds `/lumiere` to [pi](https://github.com/earendil-works/pi). Install it from npm:

```bash
pi install npm:@aduverger/pi-lumiere
```

Or install from a local checkout:

```bash
cd pi-extension
npm install
npm run build
pi install .
```

```text
/lumiere                        review working-tree changes with watch mode on
/lumiere diff HEAD~3..-         pass any lumiere arguments
/lumiere display [natural|raw|off]  switch how Lumiere comments & replies appear in the transcript
```

- **Inside a supported terminal or multiplexer:** opens Lumiere in a split pane beside pi (zoomed where supported), pre-attached to that session while pi keeps running.
- **Elsewhere:** suspends pi while Lumiere owns the terminal and attaches over headless Pi RPC for live two-way review threads. In `auto` mode, persisted sessions are reused directly and reloaded automatically on exit if modified (`pi:new` is used when not yet persisted, without switching sessions); in `read-only` mode, Lumiere always uses a separate fork so your interactive session stays untouched.
- **Transcript display (`natural` by default):** strips Lumiere CLI boilerplate from incoming review prompts and renders agent replies via the `lumiere_reply` tool as normal assistant Markdown. Switch anytime with `/lumiere display` (cycles `natural` -> `raw` -> `off`).

Set `LUMIERE_BIN` if `lumiere` is not on `PATH`. Keep both Lumiere and `@aduverger/pi-lumiere` up to date.

### Keybindings & settings

Press `?` inside Lumiere for the full keybinding sheet.

<details>
<summary>Common keybindings</summary>

| Key | Effect |
| --- | --- |
| `j` / `k`, arrows | Scroll down / up, or move in a list |
| `{` / `}`, `Option+Up` / `Option+Down` | Previous / next file |
| `[` / `]` | Previous / next hunk or thread |
| `v` | Select lines (`v` or `J`/`K` for range, `Tab` switches panel) |
| `Ctrl+P` | File picker |
| `/`, `Ctrl+F` | Search in current file, or across every file |
| `Tab` | Toggle the file sidebar |
| `Space` | Mark file as viewed and advance |
| `0` / `-` / `=` | Old side only, new side only, toggle split/unified |
| `w` | Toggle watch mode |
| `z` | Toggle hunks-only / full file |
| `e` | Open current file in `EDITOR` |
| `C` | Compare branches, ranges, or commits |
| `R` | Switch repository in a workspace |
| `q` | Quit |

`Option` is `Alt` on Linux.

</details>

Lumiere reads `~/.config/lumiere/config.toml` (or `--config PATH` passed before `diff`). Every section and field is optional; unknown keys fail fast at startup:

```toml
theme = "catppuccin-mocha"
agent_host = "auto"
watch = false
sidebar = true

[diff]
view = "hunks"
layout = "auto" # "auto", "split", or "unified"
wrap = false
tab_width = 4
hunk_context = 3
sticky_context = true
sticky_context_max_lines = 5
scroll_lines = 3

[annotations]
max_inline_rows = 10
max_anchor_preview_lines = 8

[agent]
headless_permissions = "auto" # or "read-only"
headless_agy = false          # opt-in for headless `agy acp` sessions

[keys]
compare = "C"
next_file = ["}", "alt+down"]
prev_file = ["{", "alt+up"]
```

Theme precedence: `--theme` -> config file -> `LUMIERE_THEME` -> terminal background auto-detection.

Supported themes: `dark`, `light`, `lumiere-dark`, `lumiere-light`, `catppuccin-mocha` (`mocha`), `catppuccin-latte` (`latte`), `dracula`, `nord`, `one-dark` (`onedark`), `gruvbox-dark`, `gruvbox-light`, `solarized-dark`, `solarized-light`, `flexoki-dark`, `flexoki-light`.

### Relation to Lumen

Lumiere started as a fork of [Lumen](https://github.com/jnsahaj/lumen) v2.32.0 by Sahaj Jain and keeps its side-by-side diff foundation. It is now developed independently and restarts versioning at `0.1.0`:

- Replaces Lumen's one-way annotations with live two-way review threads backed by a coding agent.
- Adds hunks-only view by default, multi-repository workspace reviews, the `A...-` reference, and the `pi` extension.
- Removes Lumen's standalone LLM subcommands (`draft`, `explain`, `operate`, `list`, `configure`).
- Uses `lumiere`, `config.toml`, and `LUMIERE_THEME` (Lumen's config and environment variables are not read).

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test --no-default-features
```

Lumiere is organized around five core modules (`vcs`, `diff`, `review`, `search`, `ui`) documented at [lumiere.computer](https://lumiere.computer).

`benches/tui/` measures startup, memory, navigation, and watch latency across changes. See [benches/tui/README.md](benches/tui/README.md).

## License

MIT. Copyright Sahaj Jain (Lumen) and Alexandre Duverger. See [LICENSE](LICENSE).
