# AGENTS.md

Guidelines for coding agents and contributors working on `lumiere`, a high-performance Ratatui terminal diff viewer with coding-agent review threads.

## Verification

Run the canonical gate before finishing any task:

```bash
just check
```

`just check` runs `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked` across **both** feature sets:
1. Default features (`jj` + `git`)
2. Git-only (`--no-default-features`)

Every change must compile and pass lints and tests under both feature sets. MSRV is `1.97.1` (checked in `.github/workflows/ci.yml`).

Other useful commands:
- `just fmt` — format all Rust files
- `just lint` — Clippy across both feature sets
- `just test` — tests across both feature sets (uses `cargo-nextest` when installed)
- `just machete` — detect unused dependencies (also enforced in CI)
- `just bench` — run Gungraun benchmarks (`benches/core.rs`)

## Architecture

- `src/main.rs`, `src/lib.rs` — CLI argument parsing (`clap`), thread subcommands, and app startup
- `src/vcs/` — VCS backend trait (`VcsBackend`) with `git2` (`git.rs`) and optional `jj-lib` (`jj.rs`, gated by `#[cfg(feature = "jj")]`)
- `src/diff/` — side-by-side diff engine (`algo.rs`), tree-sitter syntax highlighting (`highlight/`), sticky function context (`context.rs`), GitHub PR diff loading (`github.rs`), file watcher (`watcher.rs`)
- `src/review/` — persistent review thread storage (`store.rs`), thread model (`thread.rs`), CLI formatting (`cli.rs`), and coding-agent integrations (`agent/` for `tmux`, `kitty`, `cmux`, `rex`)
- `src/search/` — in-file search (`mod.rs`) and workspace-wide fuzzy/content search (`global.rs`)
- `src/ui/` — Ratatui event loop (`mod.rs`), key/mouse handling (`input.rs`), state (`state/`), rendering views and modals (`views/`), themes (`theme.rs`), markdown rendering (`markdown.rs`), inline annotation editor (`editor.rs`)
- `benches/core.rs` — deterministic Gungraun instruction-count benchmarks for diffing, highlighting, and frame rendering

## Lints, Complexity, and Anti-Suppression Rules

Strict lints are configured in `Cargo.toml` (`[lints.rust]`, `[lints.clippy]`) and `clippy.toml`:
- `unsafe_code = "deny"` and `clippy::dbg_macro = "deny"`
- `clippy::all` + `clippy::pedantic` (with a small curated set of TUI/app-crate allows in `Cargo.toml`)
- Complexity bounds:
  - `cognitive_complexity <= 25`
  - `too_many_lines <= 100`
  - `excessive_nesting <= 5`
  - `too_many_arguments <= 7`
- Panic & output hygiene in production code (`#[cfg(test)]` is exempted via `clippy.toml`):
  - No `unwrap()`, `expect()`, `panic!()`, `todo!()`, `unimplemented!()`
  - No `println!()` / `eprintln!()`

Anti-suppression rules (`clippy::allow_attributes` + `clippy::allow_attributes_without_reason`):
- **Never** write `#[allow(...)]`.
- Prefer fixing or decomposing code over suppressing lints.
- Only when an exemption is genuinely unavoidable (for example, CLI stdout/stderr output outside the TUI loop), use `#[expect(lint_name, reason = "concise justification")]`. For `print_stdout`/`print_stderr` on a macro call, wrap the macro in a block so the attribute applies cleanly:
  ```rust
  #[expect(clippy::print_stderr, reason = "...")]
  {
      eprintln!("...");
  }
  ```

## Performance and TUI Invariants

- **Hot paths**: Diff computation, tree-sitter highlighting, and `render_diff_frame` are benchmarked in `.github/workflows/bench.yml` via Gungraun (instruction count threshold `+2.5%`) and A/B TUI frame benchmarks. Avoid extra allocations (`format!`, cloning, intermediate `Vec`s) inside per-line or per-frame rendering loops.
- **Terminal ownership**: Never print to `stdout` or `stderr` while Ratatui owns the terminal; surface recoverable warnings and errors through `AppState` status messages instead.
- **Dependency hygiene**: Keep `Cargo.toml` free of unused dependencies (`cargo machete` runs in CI) and keep `Cargo.lock` in sync.

## Testing Conventions

- Add unit/integration UI tests using `ratatui::backend::TestBackend` in `src/ui/tests.rs` and `src/ui/state/tests.rs`.
- Reuse temporary repository fixtures in `src/vcs/test_utils.rs` (`RepoGuard`, `JjRepoGuard`) for VCS tests.
- Gate `jj`-specific code and tests with `#[cfg(feature = "jj")]`.

## Pull Requests

- For any change with user-visible UI updates (layout, colors, modals, status indicators, etc.), include screenshot(s) of the change in the PR description, captured from the compiled `lumiere` binary running in a real PTY.
