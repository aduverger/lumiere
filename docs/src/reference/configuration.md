# Configuration & Themes

## Configuration file

Lumiere reads `~/.config/lumiere/lumiere.config.json` by default, or the path supplied with `--config <PATH>` before `diff`.

```json
{
  "theme": "catppuccin-mocha",
  "wrap": false,
  "view": "hunks"
}
```

### Supported keys

| Key | Type | Default | Description |
|---|---|---|---|
| `theme` | `string` | auto-detected | Color theme name (see table below) |
| `wrap` | `boolean` | `false` | Soft-wrap long diff lines instead of horizontal scrolling |
| `view` | `"hunks" \| "full"` | `"hunks"` | Default diff view mode (`z` toggles interactively) |
| `agent_host` | `"auto" \| "rex" \| "herdr" \| "herdr-core" \| "hc" \| "tmux" \| "zellij" \| "cmux" \| "kitty" \| "iterm2" \| "none"` | `"auto"` | Multiplexer or terminal host used for live coding-agent integration |

A missing default config file is silently ignored. A malformed JSON file or a missing explicit `--config` path is reported as a clear error on startup.

## Precedence rules

- **Theme:** `--theme` CLI flag → `theme` in config file → `LUMIERE_THEME` environment variable → terminal light/dark background auto-detection.
- **Wrap:** `--wrap` CLI flag OR `wrap: true` in config file.
- **View mode:** `--view` CLI flag → `view` in config file → `"hunks"`.
- **Agent host:** `--agent-host` CLI flag → `agent_host` in config file → environment auto-detection → `"none"`.

## Built-in themes

Theme names are matched case-insensitively (hyphens and underscores are interchangeable for most variants):

| Family | Theme name(s) | Mode |
|---|---|---|
| Default | `dark` (`default-dark`), `light` (`default-light`) — inherits terminal background and text | Dark / Light |
| Lumiere | `lumiere-dark`, `lumiere-light` — Carbon / Warm Ivory & Warm Paper palette | Dark / Light |
| Catppuccin | `catppuccin-mocha` (alias `catppuccin`), `catppuccin-latte` | Dark / Light |
| Dracula | `dracula` | Dark |
| Nord | `nord` | Dark |
| One Dark | `one-dark` (alias `onedark`) | Dark |
| Gruvbox | `gruvbox-dark` (alias `gruvbox`), `gruvbox-light` | Dark / Light |
| Solarized | `solarized-dark` (alias `solarized`), `solarized-light` | Dark / Light |
| Flexoki | `flexoki-dark` (alias `flexoki`), `flexoki-light` | Dark / Light |

## Environment variables

| Variable | Effect |
|---|---|
| `LUMIERE_THEME` | Default theme when neither `--theme` nor `config.theme` is set |
| `EDITOR` | External editor launched by <kbd>e</kbd> (supports arguments, e.g. `code --wait`; defaults to `vim`) |
| `XDG_STATE_HOME` | Base directory for persisted review files (`reviews/*.json`) on Linux (defaults to `~/.local/state`) |
| `REX_SESSION`, `REX_BLOCK` | Active Rex session and block IDs for auto-detection and `--agent-block` |
| `HERDR_ENV`, `HERDR_PANE_ID`, `HERDR_SOCKET_PATH`, `HERDR_SESSION`, `HERDR_BIN_PATH` | Active Herdr TUI pane, session, socket, and binary path for auto-detection and `/lumiere` splits |
| `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET` | Active Herdr Core (`hc`) terminal address and socket for auto-detection and `herdr-app` `/lumiere` splits |
| `TMUX`, `TMUX_PANE` | Active tmux server socket and pane ID for auto-detection and `/lumiere` splits |
| `ZELLIJ`, `ZELLIJ_SESSION_NAME`, `ZELLIJ_PANE_ID` | Active Zellij session and pane ID for auto-detection and `/lumiere` splits |
| `CMUX_SURFACE_ID`, `CMUX_SOCKET_PATH`, `CMUX_WORKSPACE_ID` | Active cmux surface, socket, and workspace IDs for auto-detection and `/lumiere` splits |
| `KITTY_LISTEN_ON`, `KITTY_WINDOW_ID` | Active Kitty remote-control socket and window ID for auto-detection and `/lumiere` splits |
| `ITERM_SESSION_ID`, `TERM_PROGRAM` | Active iTerm2 session ID (`w0t0pN:<UUID>`) and terminal identifier (`iTerm.app`) for auto-detection and `/lumiere` splits on macOS |
| `LUMIERE_BIN` | Override binary path used by the `pi-extension/` `/lumiere` command |
