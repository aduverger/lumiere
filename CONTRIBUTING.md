# Contributing to Lumiere

Thank you for your interest in contributing to Lumiere!

## How contributions work right now

External pull requests are **currently closed**, while **Issues** and **Discussions** are very much open and welcome.

This is intentional and comes down to respecting your time:

- **The codebase is still early and moving fast.** Core primitives are solidifying, refactors still happen, and end-to-end test coverage is still maturing. Asking you to open a PR and then rebase or rewrite it multiple times because of shifting priorities or conflicts isn't a good use of your time.
- **Problem definition is 80% of the work.** With AI-assisted coding, writing an implementation is the cheap part. Clearly scoping a bug, investigating its root cause, or articulating a concrete UX improvement and its edge cases is where the highest leverage is—and review and verification still need to happen by the maintainer(s) either way.
- **You get credit for your work.** When your issue, root-cause analysis, or design input leads to a merged fix or feature, you will be credited as a `Co-authored-by` contributor on the commit.

Once the codebase is more stable and gated by stronger end-to-end tests, Lumiere will open up to external pull requests.

## The best ways to contribute

### 1. Open a focused Issue

Issues are the primary way to contribute right now:

- **[Report a bug](https://github.com/aduverger/lumiere/issues/new?template=bug_report.yml)** — crashes, wrong diffs, broken terminal/agent behavior, or packaging/build issues (Homebrew, Nix, Cargo, etc.).
- **[Propose a feature or improvement](https://github.com/aduverger/lumiere/issues/new?template=feature_request.yml)** — UX friction, missing workflows, or targeted enhancements.

### 2. Join GitHub Discussions

Use **[GitHub Discussions](https://github.com/aduverger/lumiere/discussions)** for open-ended ideas, workflow brainstorming, design trade-offs, usage questions, or sharing how you use Lumiere before scoping a concrete issue.

### 3. Test across environments

Lumiere interacts closely with terminals, multiplexers, VCS backends, and coding agents. Trying it on your setup—different OSes, terminal/multiplexer combinations (Rex, Herdr, tmux, Zellij, cmux, Kitty, iTerm2), Git or Jujutsu repos, or coding agents—and reporting rough edges is hugely valuable.

## What makes a great issue

- **One topic per issue.** Small, self-contained issues are much easier to discuss, prioritize, and ship cleanly than bundled wishlists.
- **Problem first, then desired behavior.** Explain *what broke or felt awkward* before prescribing a specific solution—that makes it easier to weigh design alternatives together.
- **Reproducible details.** Include the command you ran, expected vs. actual behavior, and your environment (OS, terminal/multiplexer, VCS, Lumiere version). Screenshots or short recordings help a lot for TUI issues.
- **Root cause or fork commit (optional, never required).** If you tracked down the bug in the codebase or already prototyped a fix on your own fork, linking the file/lines or commit inside the issue is very welcome as a reference.
- **Search first.** Check open [Issues](https://github.com/aduverger/lumiere/issues) and [Discussions](https://github.com/aduverger/lumiere/discussions) so context stays in one place.

## Running and testing locally

If you're digging into a root cause, verifying behavior on `main`, or experimenting on a fork, here is how to build and test Lumiere locally.

**Prerequisites:** Rust `1.97.1+` (MSRV), optionally [`just`](https://github.com/casey/just), and Node.js 22+ if working on `pi-extension/`.

```bash
# Run formatting, Clippy, and tests across both default (jj + git) and git-only features
just check

# Or with cargo directly
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --no-default-features --all-targets -- -D warnings
cargo test --locked
cargo test --locked --no-default-features

# Check the @aduverger/pi-lumiere extension
just pi-check
```

See [AGENTS.md](AGENTS.md) for the module map, lint/complexity rules, benchmark commands, and testing conventions.

## Community expectations

Be kind, constructive, and patient. Maintainer time is finite—clear, respectful communication helps everyone move faster.
