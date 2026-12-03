# Contributing & Testing

Lumiere aims for clear primitives, direct control flow, zero `unsafe` code, and fast, durable tests.

## Local development workflow

```bash
# Check formatting (configured in rustfmt.toml)
cargo fmt --all -- --check

# Lint with warnings denied across both feature sets
cargo clippy --all-targets -- -D warnings
cargo clippy --no-default-features --all-targets -- -D warnings

# Run the full test suite (Git + Jujutsu, and Git-only)
cargo test
cargo test --no-default-features

# Check Rust API documentation builds cleanly
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps

# Build an optimized release binary
cargo build --release
```

## Testing philosophy

Lumiere's tests verify user-visible behavior and real invariants rather than internal implementation details:

- **Isolated temporary repositories:** VCS, diff loading, watcher, workspace, and review-store tests use `tempfile::TempDir` and pass explicit paths instead of mutating global working directories.
- **Headless TUI rendering with `ratatui::backend::TestBackend`:** Diff rendering (side-by-side, added/deleted single-panel, binary files, hunks-only folding, inline thread overlays, stacked headers, narrow footers, and Thread View modals) is asserted directly against rendered terminal cell buffers.
- **Headless event-loop tests:** `App::handle_event` returns `LoopAction` without needing a TTY, letting tests drive full keyboard and mouse flows (commenting, queueing, global search jumping into hidden lines, async `AgentWorker` picker updates, and scroll coalescing).
- **Host transport mocks:** Every `AgentHost` adapter separates its CLI transport behind a small trait so discovery, ranking, exit guards, and message delivery run deterministically in unit tests without spawning real multiplexers.
- **Concurrency and UTF-8 coverage:** Multi-threaded `ReviewStore` lock/rename stress tests, Unicode char-boundary tests for search/selection/truncation, and `serde` GraphQL fixture tests guard subtle edge cases.
- **Jujutsu integration tests:** Tests requiring the external `jj` binary skip automatically when `jj` is not installed on `PATH`.

## Previewing the documentation website

This documentation site is built with [mdBook](https://rust-lang.github.io/mdBook/):

```bash
# Install mdBook once
cargo install mdbook

# Serve locally with live reload
mdbook serve docs --open

# Build static HTML into docs/book/
mdbook build docs
```

Merging changes to `docs/**` on `main` automatically builds and deploys the site to GitHub Pages via `.github/workflows/docs.yml`.

## Continuous integration and releases

- **`.github/workflows/ci.yml`** runs `cargo fmt --check`, `cargo clippy -- -D warnings` (default and `--no-default-features`), `cargo test` on both `ubuntu-latest` and `macos-latest`, and an MSRV check on Rust `1.97.1`.
- **`.github/workflows/bench.yml`** runs end-to-end PTY benchmarks and Valgrind/Callgrind instruction-count microbenchmarks on pull requests.
- **`.github/workflows/dependency-review.yml`** runs GitHub Dependency Review on pull requests and fails on moderate or higher advisories.
- **`.github/workflows/security-audit.yml`** runs a daily RustSec audit (`cargo-audit`) across `Cargo.lock` and opens issues on new advisories.
- **`.github/workflows/lint-pr-title.yml`** enforces Conventional Commit PR titles so `release-plz` can determine version bumps and generate changelogs.
- **`.github/workflows/docs.yml`** builds the mdBook site on PRs and deploys to GitHub Pages on `main`.
- **`.github/workflows/release.yml`** (configured in `release-plz.toml`) uses [`release-plz`](https://release-plz.dev/) to maintain a Release PR bumping `Cargo.toml`, `Cargo.lock`, and `CHANGELOG.md`. Merging a Release PR publishes `lumiere-cli` to crates.io via Trusted Publishing, tags and creates the GitHub Release, builds Linux (`x86_64`, `aarch64`) and macOS (`aarch64`, `x86_64`) binaries with SHA-256 checksums, uploads them to the release, and updates `Formula/lumiere.rb` in `aduverger/homebrew-tap`. It can also be triggered via `workflow_dispatch` with an existing tag to rebuild release assets and update the Homebrew formula.
