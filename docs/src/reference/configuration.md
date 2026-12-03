# Configuration & Themes

## Configuration file

Lumiere reads `~/.config/lumiere/lumiere.config.json` by default. You can load a different file by passing `--config <PATH>` before `diff`.

```json
{
  "theme": "catppuccin-mocha",
  "wrap": false,
  "view": "hunks",
  "agent_host": "auto"
}
```

### Supported keys

| Key | Type | Default | Description |
|---|---|---|---|
| `theme` | `string` | auto-detected | Color theme name (see [Built-in themes](#built-in-themes)) |
| `wrap` | `boolean` | `false` | Soft-wrap long diff lines instead of horizontal scrolling |
| `view` | `"hunks" \| "full"` | `"hunks"` | Default diff view mode (`z` toggles inside the viewer) |
| `agent_host` | `"auto" \| "rex" \| "herdr" \| "herdr-core" \| "hc" \| "tmux" \| "zellij" \| "cmux" \| "kitty" \| "iterm2" \| "none"` | `"auto"` | Terminal or multiplexer host used for live coding-agent integration |

If the default config file does not exist, Lumiere starts with defaults. Invalid JSON or a missing file passed to `--config` is reported as an error on startup.

## Precedence rules

Command-line flags always win over the config file:

- **Theme:** `--theme` -> `theme` in config -> `LUMIERE_THEME` -> automatic light or dark terminal detection.
- **Wrap:** `--wrap` flag or `"wrap": true` in config.
- **View mode:** `--view` -> `view` in config -> `"hunks"`.
- **Agent host:** `--agent-host` -> `agent_host` in config -> automatic host detection -> `"none"`.

## Built-in themes

Theme names are case-insensitive, and hyphens and underscores are interchangeable (for example, `catppuccin_mocha` and `catppuccin-mocha` both work):

| Family | Theme names (and aliases) | Mode |
|---|---|---|
| Default | `dark` (`default-dark`), `light` (`default-light`). Inherits your terminal background and foreground | Dark / Light |
| Lumiere | `lumiere-dark`, `lumiere-light` | Dark / Light |
| Catppuccin | `catppuccin-mocha` (`mocha`), `catppuccin-latte` (`latte`) | Dark / Light |
| Dracula | `dracula` | Dark |
| Nord | `nord` | Dark |
| One Dark | `one-dark` (`onedark`) | Dark |
| Gruvbox | `gruvbox-dark`, `gruvbox-light` | Dark / Light |
| Solarized | `solarized-dark`, `solarized-light` | Dark / Light |
| Flexoki | `flexoki-dark`, `flexoki-light` | Dark / Light |

## Environment variables

| Variable | Effect |
|---|---|
| `LUMIERE_THEME` | Default theme when neither `--theme` nor `config.theme` is set |
| `EDITOR` | External editor opened by <kbd>e</kbd>. Supports arguments such as `code --wait` (default: `vim`) |
| `XDG_STATE_HOME` | Base directory for saved review files on Linux (default: `~/.local/state`) |
| `LUMIERE_BIN` | Override the `lumiere` binary path used by the `/lumiere` command in `pi` |

Lumiere also reads standard terminal and multiplexer environment variables for automatic agent host detection. See [Threads, Storage & Agent Protocol](../architecture/threads-and-agents.md#host-auto-detection-and-environment-variables) for the full detection list and precedence order.
