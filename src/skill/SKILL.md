---
name: lumiere
description: Manage Lumiere code-review threads and persisted reviews with the lumiere CLI. Use when listing, reading, creating, replying to, resolving, or reopening review threads, or leaving anchored code-review or walkthrough comments on a diff.
---

# Lumiere CLI

Use `lumiere thread` and `lumiere review` commands to interact with review threads stored by Lumiere.

## Inspect threads and reviews

```sh
lumiere thread list [--target TARGET | --all] [--awaiting] [--json] [--repo PATH]
lumiere thread show <thread-id> [--json] [--repo PATH]
lumiere review list [--json] [--repo PATH]
```

- `thread list` defaults to the currently checked-out branch/target.
- `--awaiting` shows only open threads whose last comment is the reviewer's.
- `--target TARGET` filters a persisted review target label (branch name, `branch:<name>`, `pr:owner/repo#N`, `#N`, commit SHA prefix, or `detached`). It does **not** take a diff range like `origin/main...branch` — run `lumiere review list` to see stored target labels.
- `--all` lists threads across all stored reviews (mutually exclusive with `--target`).
- `thread show <thread-id>` locates a thread across non-active targets and workspace repositories automatically and prints its anchored code and comments.

## Reply to an existing thread

```sh
lumiere thread reply <thread-id> (--body TEXT | --stdin) [--author NAME] [--json] [--repo PATH]
```

Prefer `--stdin` with a quoted heredoc for multi-line Markdown or replies with backticks/quotes:

```sh
lumiere thread reply <thread-id> --stdin <<'EOF'
Fixed in the latest edit — switched to a single transaction so partial writes cannot happen.
EOF
```

Replying to a resolved thread fails; reopen it first if needed.

## Start a new anchored thread

```sh
lumiere thread new [REFERENCE | --pr N|URL [--origin REPO]] --file PATH [--line N[-M]] [--side new|old] \
  (--body TEXT | --stdin) [--author NAME] [--json] [--repo PATH]
```

- `[REFERENCE]` uses the same diff syntax as `lumiere diff`:
  - omitted: uncommitted working-tree changes
  - `origin/main...-`: merge-base with `origin/main` to working tree (recommended on feature branches)
  - `origin/main...branch`: merge-base to `branch`
  - `A..B` or `SHA`: commit range or single commit
  - GitHub PR URL (`https://github.com/owner/repo/pull/N`), or `--pr N|URL` (with optional `--origin owner/repo` or workspace repo name) to anchor directly on a PR review target (`pr:owner/repo#N`)
- `--file PATH`: must be in the diff for `[REFERENCE]` (repo-relative, cwd-relative, or absolute path).
- `--line N` or `--line N-M`: 1-based line or inclusive range (any valid line in the file, not only `+`/`-` hunk lines). Omit `--line` for a file-level thread (required for binary files).
- `--side new|old`: defaults to `new` (right/target). Use `--side old` for deleted lines or deleted files. Only valid with `--line`.
- New agent threads appear unread in Lumiere and stay excluded from `thread list --awaiting` until the reviewer replies.

Example (line-anchored comment on a feature branch):

```sh
lumiere thread new origin/main...- --file src/auth.rs --line 42-48 --stdin <<'EOF'
Token expiry is checked after decoding, which skips clock-skew tolerance here.
EOF
```

## Resolve and reopen threads

```sh
lumiere thread resolve <thread-id>... [--json] [--repo PATH]
lumiere thread reopen <thread-id>... [--json] [--repo PATH]
```

Both accept multiple thread IDs in one call and are idempotent. With `--json`, they always return a JSON array.

## Practical notes

- **Author:** `--author` is optional — Lumiere auto-detects the calling agent from the process tree.
- **Workspaces:** From a parent directory containing multiple repositories, `list`, `show`, `reply`, `resolve`, `reopen`, and `review list` scan all repos. `thread new` matches the repository automatically for PR URLs and `--pr N --origin <repo>`, and otherwise requires `--repo <path>`.
- **Answering feedback:** Check `lumiere thread list --awaiting` (or `--all --awaiting` when reviewing another target), inspect details with `thread show`, and answer with `thread reply --stdin`. Only resolve threads when asked or clearly appropriate.
- **Agent-initiated review or walkthrough:** Pass the same `[REFERENCE]` the reviewer will open in Lumiere (e.g., `origin/main...-` or omitted for uncommitted changes) so threads land on the matching review target. Keep each thread anchored to the specific lines or file it discusses.
