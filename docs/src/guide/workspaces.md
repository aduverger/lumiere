# Multi-Repository Workspaces

When a change spans several repositories, such as an `api/` backend and a `web/` frontend under one parent folder, you can review them together in a single Lumiere session.

## Opening a workspace

Run `lumiere diff` from a parent folder that is **not** itself a Git or Jujutsu repository, but holds repositories as immediate subdirectories:

```bash
cd ~/code/my-project     # contains api/, web/, shared/
lumiere diff origin/main...- --watch
```

### How repositories are found

- Lumiere discovers immediate subdirectories that contain `.git` or `.jj`, sorted alphabetically.
- Regular folders without version control and symlinked directories are ignored.
- Lumiere opens the first repository that has changes for your requested reference, or the first reviewable repository if all are clean.
- If one repository does not have the requested reference (for example, `origin/main` does not exist there), it still appears in the repository picker and shows the error if selected.

## Switching repositories

- Press <kbd>R</kbd> to open the **Repositories** picker. It marks the current repository, shows thread counts for each opened repository, and flags any repository that could not be opened.
- The footer prefixes the current branch or reference with the repository name (`api · origin/main...-`).
- Switching repositories keeps each repository's threads, viewed files, viewed hunks, collapsed folders, and scroll position intact.
- Watch mode (<kbd>w</kbd>) tracks the repository currently on screen. Returning to another repository while watch mode is on, or after its checked-out branch changed, reloads the diff and switches to the new branch's review.

## Threads and coding agents across a workspace

- **Standard per-repository storage:** Each repository saves its own review state independently. Opening a single repository directly with `lumiere diff` later shows the exact same threads and viewed marks from your workspace session.
- **One message across all repositories:** Pressing <kbd>s</kbd> sends (or exports) queued comments across every repository you opened in the session, grouped under `# Repository: <name> (<path>)` headings.
- **Workspace-wide agent discovery:** Lumiere finds coding agents running in the workspace folder or inside any discovered child repository.
- **Workspace-aware CLI commands:** `lumiere thread` and `lumiere review` commands accept the workspace folder (via `--repo ~/code/my-project` or from inside it) and list or reply across all child repositories.

## Limitations

- `--pr`, `--detect-pr`, and `--stacked` apply to a single repository and return an error if run from a workspace folder.
- The threads list (<kbd>I</kbd>) shows threads for the repository currently on screen.
