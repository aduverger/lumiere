# Review Targets & References

`lumiere diff` works on local Git and Jujutsu repositories as well as GitHub pull requests. You can run it from any subdirectory of a repository.

## Choosing what to compare

| Reference | What it compares | Common use |
|---|---|---|
| *(none)* | Working tree against your current commit (`HEAD` in Git, `@-` in Jujutsu) | Review uncommitted changes |
| `SHA` or `REF` | One commit against its parent | Inspect a single commit |
| `A..B` | Commit `A` to commit `B` | Compare two commits or branches directly |
| `A...B` | Common ancestor of `A` and `B` to `B` | Compare a branch tip against where it forked |
| `A..-` | Commit `A` to your working tree | Compare from `A` including uncommitted edits |
| `A...-` | Common ancestor of `A` and `HEAD` to your working tree | **Best for feature branches.** Ignores new commits merged into `A` after you branched |

> **Why `origin/main...-`?**
> If teammates merge new commits into `origin/main` while you work on a feature branch, `origin/main..-` starts showing their changes alongside yours. Three dots (`origin/main...-`) measure from where your branch split off and include your uncommitted edits, so you only see your own work.

## Watch mode (`--watch` / `-w`)

Pass `--watch` on the command line, or press <kbd>w</kbd> inside Lumiere, to reload automatically as files change or when you commit or switch branches:

```bash
lumiere diff origin/main...- --watch
```

- Rapid saves or formatter runs are grouped briefly into a single reload.
- When a viewed file changes on disk, Lumiere unmarks the file checkbox so you notice the edit. Untouched hunks inside that file stay dimmed even if lines shift.
- Switching branches while watch mode is on reloads the diff and switches to the new branch's saved review without touching the previous branch's threads or viewed marks.
- On Linux, watch mode skips gitignored folders such as `node_modules/`, `.venv/`, and `target/` so startup stays fast.
- Watch mode is not available in GitHub PR mode.

## Stacked commit review (`--stacked`)

Step through a multi-commit branch one commit at a time:

```bash
lumiere diff main..feature --stacked
lumiere diff main...feature --stacked
```

- A header bar shows the VCS (`git` or `jj`), commit position (`1/6`), commit ID (plus short change ID in Jujutsu), and commit summary.
- Press <kbd>Ctrl+L</kbd> and <kbd>Ctrl+H</kbd> (or click `‹` and `›` in the header) to move forward and backward through commits.
- Empty commits are skipped automatically.
- Viewed-file and viewed-hunk marks are saved independently for each commit and persist across restarts.

## GitHub pull requests (`--pr` / `--detect-pr`)

Review a GitHub PR without checking out its branch locally. This requires an authenticated [GitHub CLI (`gh`)](https://cli.github.com/).

```bash
# By PR number (uses the origin remote, or pass --origin owner/repo)
lumiere diff --pr 123
lumiere diff 123

# By full PR URL
lumiere diff --pr https://github.com/owner/repo/pull/123
lumiere diff https://github.com/owner/repo/pull/123

# Auto-detect the PR for the current branch
lumiere diff --detect-pr
```

- Fork PRs work even if the fork repository has already been deleted.
- Marking a file viewed with <kbd>Space</kbd> syncs both ways with GitHub's "Viewed" checkboxes. Your threads and viewed hunks are saved locally under that PR.
- Press <kbd>o</kbd> to open the current file on GitHub in your browser.

## Filtering and focusing files

Limit the review to specific files, or start with a particular file open:

```bash
# Show only matching paths
lumiere diff -f src/lib.rs -f src/ui/mod.rs

# Open with a specific file selected first
lumiere diff --focus src/ui/mod.rs
```

## Git and Jujutsu (`--vcs`)

Lumiere detects whether you are inside a Jujutsu repository (`.jj`), a colocated Jujutsu and Git repository (defaulting to Jujutsu), or a Git repository (`.git`). To override auto-detection, pass `--vcs` before `diff`:

```bash
lumiere --vcs git diff
lumiere --vcs jj diff @---..@
```

If you accidentally pass a Git-style ref like `HEAD~2` inside a Jujutsu repository, Lumiere suggests the Jujutsu equivalent (`@---`).
