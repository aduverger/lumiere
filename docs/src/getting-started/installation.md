# Installation

Lumiere runs on **Linux** and **macOS**. Building from source requires **Rust 1.97.1 or later**.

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

## Install script (macOS and Linux)

Download the latest release binary into `~/.local/bin` with SHA-256 verification:

```bash
curl -fsSL https://lumiere.computer/install.sh | sh
```

You can pin a version or choose another install directory with environment variables:

```bash
curl -fsSL https://lumiere.computer/install.sh \
  | LUMIERE_VERSION=v0.2.2 LUMIERE_INSTALL_DIR=/usr/local/bin sh
```

## Homebrew (macOS and Linux)

```bash
brew install aduverger/tap/lumiere
```

## Cargo

Install from [crates.io](https://crates.io/crates/lumiere-cli):

```bash
cargo install lumiere-cli --locked
```

Or install a pre-built binary with [`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall):

```bash
cargo binstall lumiere-cli
```

Or install from a local clone:

```bash
git clone https://github.com/aduverger/lumiere.git
cd lumiere
cargo install --path . --locked
```

Cargo installs the `lumiere` binary into `~/.cargo/bin`.

### Building without Jujutsu support

Jujutsu (`jj`) support is enabled by default. If you only use Git and want a smaller binary and faster build, disable default features:

```bash
cargo install lumiere-cli --locked --no-default-features
```

## mise

Install a pre-built release with [mise](https://mise.jdx.dev):

```bash
mise use -g github:aduverger/lumiere
```

## Nix

Run Lumiere directly with Nix flakes:

```bash
nix run github:aduverger/lumiere -- diff
```

Or add it to your profile:

```bash
nix profile install github:aduverger/lumiere
```

## Pre-built release archives

Each tagged release publishes archives and SHA-256 checksums on [GitHub Releases](https://github.com/aduverger/lumiere/releases) for:

- `x86_64-unknown-linux-gnu`
- `aarch64-unknown-linux-gnu`
- `aarch64-apple-darwin` (Apple Silicon)
- `x86_64-apple-darwin` (Intel macOS)

## Optional tools

Lumiere works standalone on local repositories. Installing any of the tools below unlocks extra features:

| Tool | What it enables |
|---|---|
| [GitHub CLI (`gh`)](https://cli.github.com/) | Reviewing GitHub PRs with `--pr` or `--detect-pr`, and syncing GitHub's "Viewed" checkboxes |
| A supported terminal or multiplexer ([Rex](https://rex.dev), [Herdr](https://herdr.dev), [tmux](https://github.com/tmux/tmux), [Zellij](https://zellij.dev), [cmux](https://github.com/manaflow-ai/cmux), [Kitty](https://sw.kovidgoyal.net/kitty/), or [iTerm2](https://iterm2.com)) | Automatic discovery and live two-way review threads with coding agents in sibling panes |
| [pi](https://github.com/earendil-works/pi) | The `/lumiere` slash command inside pi |

## Installing the `pi` extension

If you use [pi](https://github.com/earendil-works/pi), install [`@aduverger/pi-lumiere`](https://www.npmjs.com/package/@aduverger/pi-lumiere) from npm:

```bash
pi install npm:@aduverger/pi-lumiere
```

Or install from a local Lumiere checkout:

```bash
cd pi-extension
npm install
npm run build
pi install .
```

See [Coding Agents & Multiplexers](../guide/coding-agents.md) to learn how `/lumiere` opens split panes or runs in place.
