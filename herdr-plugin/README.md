# Lumiere Herdr Plugin

Open [Lumiere](https://lumiere.computer) inside [Herdr](https://herdr.dev) with one keybinding to review diffs and discuss code in live two-way threads with your Herdr coding agents (Claude Code, Codex, OpenCode, Pi, and others).

## Install

Requires **Herdr >= 0.9.0** on macOS or Linux.

```bash
herdr plugin install aduverger/lumiere
```

Installing downloads the latest pre-built `lumiere` release binary into the plugin directory and verifies its SHA-256 checksum.

To update later:

```bash
herdr plugin update aduverger.lumiere
```

## Keybindings

Add a shortcut to `~/.config/herdr/config.toml` and choose **reload config** in Herdr's menu:

```toml
[[keys.command]]
key = "cmd+r"          # or "prefix+r" on terminals that swallow cmd+
type = "plugin_action"
command = "aduverger.lumiere.toggle"
description = "toggle Lumiere diff"
```

### Available actions

| Action ID | Description |
| --- | --- |
| `aduverger.lumiere.toggle` | Toggle Lumiere open/closed in the current workspace (default: full-width `overlay`). |
| `aduverger.lumiere.open-overlay` | Open or focus Lumiere as a full-width overlay. |
| `aduverger.lumiere.open-split` | Open or focus Lumiere in a split pane beside the current pane. |
| `aduverger.lumiere.review-pr` | Open Lumiere on the GitHub pull request for the current branch (`--detect-pr`). |
| `aduverger.lumiere.close` | Close the Lumiere pane in the current workspace. |

When invoked from a Herdr coding-agent pane, Lumiere opens in that pane's working directory and automatically attaches to that agent (`--agent-target`). When invoked from a regular shell pane, Lumiere auto-attaches to the most recently active agent in the repository.

## Configuration

Find the plugin config directory with:

```bash
herdr plugin config-dir aduverger.lumiere
```

Create `config.env` inside that directory to override defaults (every key is optional):

```env
# Placement used by `toggle`: overlay | split | zoomed | popup | tab
LUMIERE_PLACEMENT=overlay

# Split direction when using `split` placement: right | down
LUMIERE_DIRECTION=right

# Extra arguments passed to `lumiere diff` (default: -w)
LUMIERE_ARGS="-w"

# Placement override for `review-pr` (defaults to LUMIERE_PLACEMENT)
LUMIERE_PR_PLACEMENT=overlay

# Extra arguments passed to `lumiere diff --detect-pr`
LUMIERE_PR_ARGS=""

# Optional popup size when LUMIERE_PLACEMENT=popup
# LUMIERE_POPUP_WIDTH=85%
# LUMIERE_POPUP_HEIGHT=85%
```

## Local development

Link a local checkout without running the release downloader (`[[build]]` is skipped by `plugin link`):

```bash
cargo build --release
herdr plugin link /path/to/lumiere
```

`herdr-plugin/run.sh` resolves the binary in order: `$LUMIERE_BIN`, `<plugin-root>/bin/lumiere`, `lumiere` on `PATH`, then `target/release/lumiere` / `target/debug/lumiere`.
