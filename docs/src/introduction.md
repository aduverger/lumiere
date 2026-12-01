<div class="hero">
  <h1 class="sr-only">Lumiere</h1>
  <img class="hero-logo hero-logo-dark" src="assets/logo-wordmark.svg" alt="Lumiere" />
  <img class="hero-logo hero-logo-light" src="assets/light/logo-wordmark.svg" alt="Lumiere" />
  <p>Review diffs in the terminal and discuss them live with your agent.</p>
  <div class="install-tabs" data-install-tabs>
    <div class="install-tabs-bar" role="tablist" aria-label="Install method">
      <button type="button" class="install-tab" role="tab" aria-selected="true" data-tab="curl" data-cmd="curl -fsSL https://lumiere.computer/install.sh | sh">curl</button>
      <button type="button" class="install-tab" role="tab" aria-selected="false" data-tab="homebrew" data-cmd="brew install aduverger/tap/lumiere">homebrew</button>
      <button type="button" class="install-tab" role="tab" aria-selected="false" data-tab="cargo" data-cmd="cargo install lumiere-cli --locked">cargo</button>
      <button type="button" class="install-tab" role="tab" aria-selected="false" data-tab="mise" data-cmd="mise use -g github:aduverger/lumiere">mise</button>
      <button type="button" class="install-tab" role="tab" aria-selected="false" data-tab="nix" data-cmd="nix profile install github:aduverger/lumiere">nix</button>
    </div>
    <div class="install-tabs-body">
      <span class="install-tabs-prompt" aria-hidden="true">$</span>
      <code class="install-tabs-cmd">curl -fsSL https://lumiere.computer/install.sh | sh</code>
      <button type="button" class="install-tabs-copy" aria-label="Copy install command" title="Copy">
        <svg class="icon-copy" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="5" y="5" width="9" height="9" rx="1.5"/><path d="M11 5V3.5A1.5 1.5 0 0 0 9.5 2h-6A1.5 1.5 0 0 0 2 3.5v6A1.5 1.5 0 0 0 3.5 11H5"/></svg>
        <svg class="icon-check" viewBox="0 0 16 16" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 8.5 6.5 12 13 4.5"/></svg>
      </button>
    </div>
  </div>
</div>

**Lumiere** is a high-performance, side-by-side terminal diff viewer written in Rust. It is built for the modern code-review loop with coding agents: inspect uncommitted changes, feature branches, commit ranges, or GitHub pull requests, leave inline threaded comments directly on hunks or line selections, and converse with your agent inside the same thread without ever leaving the review.

<div class="screenshot-grid">
  <figure class="screenshot-card">
    <img src="assets/screenshots/hunks-only.png" alt="Hunks-only view folding unchanged code with the file tree hidden" />
    <figcaption>Hunks-only view by default — press <kbd>Tab</kbd> to hide the file tree and <kbd>z</kbd> to unfold the full file.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="assets/screenshots/diff.png" alt="Side-by-side diff view in full-file mode with file tree sidebar" />
    <figcaption>Full-file side-by-side diff with file tree sidebar, Tree-sitter highlighting, and word-level emphasis.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="assets/screenshots/thread-modal.png" alt="Focused Thread View modal with anchored code and Markdown agent reply" />
    <figcaption>Press <kbd>Enter</kbd> on any thread for a focused view with anchored code, Markdown, and live agent replies.</figcaption>
  </figure>
  <figure class="screenshot-card">
    <img src="assets/screenshots/agents.png" alt="Agent picker listing coding agents running in Rex" />
    <figcaption>Press <kbd>A</kbd> to discover and attach to coding agents running in the repository.</figcaption>
  </figure>
</div>

## What makes Lumiere different

- **Built around review threads, not one-way notes.** Start a thread on a mouse selection, a focused hunk, or an entire file. Send comments immediately (<kbd>Enter</kbd>) or queue a batch (<kbd>Alt+Enter</kbd> / <kbd>Ctrl+S</kbd>) and dispatch them together (<kbd>s</kbd>). Your agent replies via `lumiere thread reply`, and its response appears live inside the open TUI.
- **Hunks-only by default, full file one key away.** Just like GitHub PR reviews, Lumiere opens focused on changes with three context lines around every hunk. Lines anchored by review threads remain visible even when far from a diff hunk.
- **Multi-repository workspaces.** Run `lumiere diff` in a folder containing several repositories (such as `api/` and `web/`). Switch between them with <kbd>R</kbd> while preserving each repository's threads, viewed markers, and scroll position, and send queued feedback across all repositories in one message.
- **Git and Jujutsu native.** Reads Git and Jujutsu repositories directly via `libgit2` and `jj-lib`.
- **Fast startup, zero idle overhead.** Opens in ~25 ms even on large repositories and uses 0% CPU while idle in watch mode.

## Where to go next

- New to Lumiere? Start with [Installation](getting-started/installation.md), the [Quick Start](getting-started/quick-start.md), or see how it compares to other tools in [Comparison](comparison.md).
- Want to connect your coding agent? Read [Review Threads](guide/review-threads.md) and [Coding Agents & Rex Integration](guide/coding-agents.md).
- Looking for flags, themes, or keys? Jump to the [CLI Reference](reference/cli.md), [Configuration & Themes](reference/configuration.md), or [Keybindings](reference/keybindings.md).
- Curious how it is built? Read [Architecture & Core Primitives](architecture/overview.md).

## Origin & License

Lumiere started as a fork of [Lumen](https://github.com/jnsahaj/lumen) v2.32.0 by Sahaj Jain and is now independently developed and architected around threaded agent reviews, workspace reviews, and high-performance TUI primitives. Licensed under the MIT License.
