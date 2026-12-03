# CLI Reference

```text
lumiere [GLOBAL OPTIONS] <COMMAND>
```

## Global options

Pass global options **before** the subcommand (`diff`, `thread`, or `review`):

| Flag | Description |
|---|---|
| `--config <PATH>` | Path to a JSON config file (overrides `~/.config/lumiere/lumiere.config.json`) |
| `--vcs <git\|jj>` | Force the version control backend instead of auto-detecting |
| `-h`, `--help` | Print help |
| `-V`, `--version` | Print version |

---

## `lumiere diff`

Launch the interactive side-by-side diff viewer.

```text
lumiere diff [OPTIONS] [REFERENCE]
```

### Positional argument

| Argument | Description |
|---|---|
| `[REFERENCE]` | Revision or range (`SHA`, `A..B`, `A...B`, `A..-`, `A...-`), or a GitHub PR number or URL. Omit to review uncommitted working-tree changes. |

### Options

| Option | Description |
|---|---|
| `--pr <PR>` | Review a GitHub pull request by number or URL (cannot be combined with `--detect-pr`) |
| `--detect-pr` | Auto-detect the GitHub PR for the current branch |
| `-f`, `--file <PATH>` | Limit the diff to specific file paths (repeatable) |
| `-w`, `--watch` | Watch the repository and reload automatically on file or VCS changes |
| `-t`, `--theme <NAME>` | Override the color theme (see [Configuration & Themes](configuration.md)) |
| `--stacked` | Step through a commit range (`A..B` or `A...B`) one commit at a time |
| `--focus <PATH>` | Open with the specified file selected first |
| `--origin <OWNER/REPO>` | GitHub `owner/repo` override when `--pr` is given as a number |
| `--wrap` | Soft-wrap long diff lines instead of horizontal scrolling |
| `--view <hunks\|full>` | Initial view mode (`hunks` by default, or `full` for whole files) |
| `--agent-host <HOST>` | Terminal or multiplexer host for agent discovery (`auto`, `rex`, `herdr`, `herdr-core`, `hc`, `tmux`, `zellij`, `cmux`, `kitty`, `iterm2`, `none`) [default: `auto`] |
| `--agent-target <TARGET>` | Specific target pane ID, terminal ID, or agent name to attach to (alias: `--agent-block`) |

---

## `lumiere thread`

Read and answer review threads created in `lumiere diff`. Works from a single repository or from a multi-repository workspace folder.

All `lumiere thread` subcommands hide unsent queued drafts so work-in-progress comments stay private until you send them.

### `lumiere thread list`

```text
lumiere thread list [--awaiting] [--all] [--json] [--repo <PATH>]
```

Lists threads for the active branch's review by default.

| Option | Description |
|---|---|
| `--awaiting` | Show only open threads whose last sent comment is the reviewer's |
| `--all` | Include threads from all stored reviews in the repository, not just the active branch |
| `--json` | Emit structured JSON instead of plain text |
| `--repo <PATH>` | Repository or workspace folder path (default: current directory) |

### `lumiere thread show`

```text
lumiere thread show <THREAD_ID> [--json] [--repo <PATH>]
```

Displays metadata, anchored code, and all sent comments for one thread. Checks the active branch's review first, then searches other stored reviews in the repository.

| Option | Description |
|---|---|
| `--json` | Emit structured JSON instead of plain text |
| `--repo <PATH>` | Repository or workspace folder path (default: current directory) |

### `lumiere thread reply`

```text
lumiere thread reply <THREAD_ID> (--body <TEXT> | --stdin) [--repo <PATH>] [--author <NAME>]
```

Appends a reply to an open thread. If Lumiere is open, the reply appears live in the UI.

| Option | Description |
|---|---|
| `--body <TEXT>` | Reply body text (cannot be combined with `--stdin`) |
| `--stdin` | Read reply body from standard input |
| `--repo <PATH>` | Repository or workspace folder path (default: current directory) |
| `--author <NAME>` | Author name recorded on the reply (default: `agent`) |

Returns an error for unknown thread IDs, resolved threads, empty replies, or threads that only contain unsent drafts.

### Thread JSON format

`lumiere thread list --json` returns a JSON array of thread objects. `lumiere thread show --json` returns a single thread object:

```json
{
  "id": "1a2b3c4d",
  "repository": "api",
  "repository_path": "/path/to/api",
  "review_target": "branch:feat/auth",
  "file": "src/api.rs",
  "side": "new",
  "start_line": 42,
  "end_line": 48,
  "anchored_code": "    run();",
  "resolved": false,
  "outdated": false,
  "awaiting_agent": true,
  "comments": [
    {
      "author": "human",
      "author_name": "you",
      "body": "Why not make this async?",
      "created_at": 1764000000
    }
  ]
}
```

For file-level threads, `side`, `start_line`, `end_line`, and `anchored_code` are `null`.

---

## `lumiere review`

Inspect and clear saved reviews (threads and viewed file or hunk marks). Works from a single repository or from a multi-repository workspace folder.

### `lumiere review list`

```text
lumiere review list [--json] [--repo <PATH>]
```

Lists stored reviews for the repository (or every child repository in a workspace), marking `(current)` on the active target and showing thread and viewed-file counts.

| Option | Description |
|---|---|
| `--json` | Emit structured JSON instead of plain text |
| `--repo <PATH>` | Repository or workspace folder path (default: current directory) |

With `--json`, returns an array of review summary objects:

```json
[
  {
    "repository": "api",
    "repository_path": "/path/to/api",
    "target": "branch:feat/auth",
    "current": true,
    "threads": 2,
    "open_threads": 1,
    "awaiting_agent": 1,
    "viewed_files": 4,
    "last_seen_head": "a1b2c3d4...",
    "updated_at": 1764000000
  }
]
```

### `lumiere review clear`

```text
lumiere review clear [--target <TARGET> | --all] [--repo <PATH>]
```

Clears saved threads and viewed marks for the current branch's review by default.

| Option | Description |
|---|---|
| `--target <TARGET>` | Clear a specific review target, such as `feat/auth`, `branch:feat/auth`, `pr:owner/repo#42`, or a commit SHA prefix (cannot be combined with `--all`) |
| `--all` | Clear all saved reviews in the repository or workspace |
| `--repo <PATH>` | Repository or workspace folder path (default: current directory) |
