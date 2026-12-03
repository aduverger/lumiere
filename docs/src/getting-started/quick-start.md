# Quick Start

Run `lumiere diff` from anywhere inside a Git or Jujutsu repository, or from a folder that contains several repositories.

## Everyday commands

```bash
# Uncommitted changes in your working tree
lumiere diff

# Everything added on your feature branch, including uncommitted edits
lumiere diff origin/main...-

# Reload automatically whenever you or an agent edits a file
lumiere diff origin/main...- --watch

# Step through a branch one commit at a time
lumiere diff main..feature --stacked

# Review a GitHub pull request (uses gh)
lumiere diff --pr 123
lumiere diff --detect-pr
```

## Your first review in 60 seconds

1. **Move through files and changes.**
   - Press <kbd>Opt+Down</kbd> / <kbd>Opt+Up</kbd> (or <kbd>Alt+Down</kbd> / <kbd>Alt+Up</kbd> on Linux) to switch files, or press <kbd>Ctrl+P</kbd> to open the fuzzy file picker.
   - Press <kbd>]</kbd> and <kbd>[</kbd> to jump between hunks. Press <kbd>m</kbd> to mark the focused hunk as reviewed and move to the next one.
   - Press <kbd>z</kbd> at any time to switch between **hunks-only** view and the **full file**.

2. **Search the diff.**
   - Press <kbd>/</kbd> to search the current file. Use <kbd>n</kbd> and <kbd>N</kbd> to move between matches.
   - Press <kbd>Ctrl+F</kbd> to fuzzy-search across every changed file with a live preview.

3. **Leave a comment.**
   - Focus a hunk with <kbd>]</kbd> or <kbd>[</kbd>, or click and drag with the mouse to select specific lines.
   - Press <kbd>i</kbd> to open the comment box.
   - Press <kbd>Enter</kbd> to send immediately to the attached coding agent, or press <kbd>Alt+Enter</kbd> (<kbd>Ctrl+S</kbd>) to queue comments and send them together later.

4. **Discuss live in the thread.**
   - When your agent answers with `lumiere thread reply`, the reply appears live inside Lumiere.
   - Press <kbd>Enter</kbd> on any thread to open the full scrollable thread view with Markdown formatting and syntax-highlighted code blocks.
   - Press <kbd>x</kbd> to resolve a thread when you are done with it.

5. **Mark files viewed and wrap up.**
   - Press <kbd>Space</kbd> in the diff view to mark the current file as viewed and jump to the next unviewed file.
   - Press <kbd>s</kbd> to send all queued comments as one message, or to print them to stdout when no agent is attached.
   - Press <kbd>q</kbd> to quit, or <kbd>?</kbd> at any time to open the shortcut sheet.
