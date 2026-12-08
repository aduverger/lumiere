# Review Threads

Review threads let you discuss changes right where they happen instead of copying file paths and line numbers into a separate chat window. Your comments attach to the code, and your coding agent's answers appear in the same thread inside Lumiere.

## What a comment attaches to

When you press <kbd>i</kbd>, Lumiere chooses the target automatically:

1. **Selected lines.** If you selected lines with <kbd>v</kbd> or the mouse, the thread attaches to that line range on the panel you selected (`Old` or `New`).
2. **Focused hunk.** If nothing is selected, the thread attaches to the focused hunk. It targets the `New` side by default, or the `Old` side for deleted blocks and when viewing only the Old panel (<kbd>0</kbd>).
3. **Whole file.** If neither lines nor a hunk are focused, the thread attaches to the top of the file.

If an open thread already covers those lines, pressing <kbd>i</kbd> continues it. If you already have a draft or queued comment there, Lumiere opens it for editing. Clicking an inline thread opens it in the focused Thread View modal.

## Writing, drafting, queueing, and sending comments

Inside the comment box:

| Key | Action |
|---|---|
| <kbd>Enter</kbd> | Save the comment and send it right away to the attached agent |
| <kbd>Alt+Enter</kbd> or <kbd>Ctrl+S</kbd> | Save the comment as **queued** (send later in a batch) |
| <kbd>Esc</kbd> | Save non-empty text as a **draft** (delete if you cleared an existing draft), or cancel & revert when editing a queued comment |
| <kbd>Ctrl+C</kbd> | Discard / revert without saving |
| <kbd>Shift+Enter</kbd> or <kbd>Ctrl+J</kbd> | Insert a new line |
| <kbd>Ctrl+U</kbd> / <kbd>Cmd+Backspace</kbd> | Delete back to the start of the line |

- Clicking outside the comment box matches <kbd>Esc</kbd>: it saves non-empty new or draft text as a **draft** (deleting an emptied draft), and cancels without changing an already-queued comment.
- **Drafts** show `· draft` inside the thread box, `draft` in the Threads inbox (<kbd>I</kbd>), and a count in the footer (`· 1 draft`). They are persisted on disk across restarts, stay private from your agent, and are never sent by <kbd>s</kbd> or prompted on <kbd>q</kbd>. Press <kbd>i</kbd> (or <kbd>Enter</kbd> on a draft-only thread) to resume a draft, <kbd>d</kbd> to discard it, <kbd>Enter</kbd> inside the box to send, or <kbd>Alt+Enter</kbd> / <kbd>Ctrl+S</kbd> to promote it to queued.
- **Queued comments** show `· queued` inside the thread box and a total in the footer (`· 3 queued`). They stay private from your agent until you send them with <kbd>s</kbd>.
- When no agent is attached, <kbd>Enter</kbd> queues the comment instead. Pressing <kbd>s</kbd> then asks whether to exit and print all queued comments to stdout in Markdown, which is useful for piping or running `/lumiere` without a split pane.
- Pressing <kbd>q</kbd> while queued comments remain asks whether to send or export them, quit while keeping them saved for later, or cancel.

## Reading long threads

Inline thread boxes stay compact so the diff remains easy to scan:

- Earlier replies fold into `⋯ N earlier comments (enter to view)`.
- Very long comments fold extra lines into `⋯ N more lines (enter to view)`.
- Press <kbd>Enter</kbd> on a thread (or click it) to open the **Thread View** modal:
  - Shows up to 8 lines of the anchored code at the top.
  - Renders Markdown including headings, bold, italic, strikethrough, lists, task checkboxes, blockquotes, links, inline code, and syntax-highlighted fenced code blocks.
  - Opens scrolled to the latest reply with a reply box docked at the bottom. Scroll with <kbd>j</kbd>/<kbd>k</kbd>, arrow keys, <kbd>PageUp</kbd>/<kbd>PageDown</kbd>, <kbd>Home</kbd>/<kbd>End</kbd>/<kbd>G</kbd>, or the mouse wheel.
  - Press <kbd>[</kbd> / <kbd>]</kbd> to switch directly to the previous or next thread without leaving Thread View.
  - Press <kbd>i</kbd>, <kbd>Enter</kbd>, or click the reply box to start typing while keeping the conversation visible above.

<div class="screenshot-grid">
  <figure class="screenshot-card">
    <img src="../assets/screenshots/thread.png" alt="Inline review thread with live Markdown agent reply" />
    <figcaption>Inline thread anchored to a hunk with live Markdown formatting.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="../assets/screenshots/thread-modal.png" alt="Focused Thread View modal with anchored code and reply box" />
    <figcaption>Focused Thread View (<kbd>Enter</kbd>) showing anchored code, full history, and the reply box.</figcaption>
  </figure>
</div>

## Resolving and browsing threads

- Press <kbd>x</kbd> on a thread (in the diff view, the Thread View modal, or the Threads list) to **resolve** or **reopen** it. Resolved threads collapse to a single muted line (`✓ resolved · author: ...`). Replying to a resolved thread reopens it automatically.
- Press <kbd>I</kbd> to open the **Threads inbox** for the current repository:
  - Updates live as agent replies arrive, ordered by latest activity with `Open`, `Unread`, and `Resolved` tabs (<kbd>Tab</kbd>/<kbd>Shift+Tab</kbd>, <kbd>h</kbd>/<kbd>l</kbd>, arrows, or <kbd>1</kbd>–<kbd>3</kbd>).
  - Each thread card shows your opening question, a short file/line location, and the latest reply colored by agent harness (`pi`, `claude-code`, `antigravity`, `codex`, and so on).
  - Agent replies start unread (`●` in the inbox and a subtle `· N unread` count in the footer) and are marked read automatically when you open the thread in Thread View, reply, or resolve it. Press <kbd>m</kbd> in the inbox to toggle read/unread manually.
  - Press <kbd>Enter</kbd> to open the Thread View modal (closing it returns to the same tab), <kbd>g</kbd> to jump to the thread's lines in the diff, <kbd>e</kbd> to jump and open the comment box, <kbd>x</kbd> to resolve or reopen, or <kbd>d</kbd> to delete.

## How reviews are saved and updated

Lumiere saves threads and viewed marks automatically outside your repository, so `git status` stays clean:

- **Separated by branch or PR.** Each branch, pull request, or commit target gets its own review. Switching branches switches cleanly to that branch's review. Reviewing `main..feat/auth` from `main` shares the same review as checking out `feat/auth`.
- **Shared across worktrees.** Linked `git worktree` checkouts and Jujutsu workspaces share reviews with the main checkout.
- **Live updates.** Replies posted through `lumiere thread reply` and changes from `lumiere review clear` appear automatically in an open Lumiere window, even when watch mode is off.
- **Line tracking across edits.** Whenever the diff reloads, Lumiere follows anchored code as lines move up or down, using nearby lines to tell apart repeated statements like `return None` or `}`. If the anchored code itself changes or disappears, the thread is marked `outdated` while keeping its full history.
- **Manage stored reviews.** Run `lumiere review list` to see saved reviews and `lumiere review clear` to reset the current branch's review (or pass `--target` or `--all`).

For storage file paths, JSON schema, and concurrency details, see [Threads, Storage & Agent Protocol](../architecture/threads-and-agents.md).
