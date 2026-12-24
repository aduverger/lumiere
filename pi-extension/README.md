# @aduverger/pi-lumiere

[Pi coding agent](https://pi.dev) extension for [Lumiere](https://github.com/aduverger/lumiere) — open interactive diff reviews right next to Pi with `/lumiere`, answer review threads via the `lumiere_reply` tool, and render review conversations cleanly in the transcript.

## Requirements

- [Pi](https://pi.dev) 0.84 or newer
- Matching [Lumiere](https://github.com/aduverger/lumiere) binary on `PATH` (or pointed to via `LUMIERE_BIN`) supporting the v1 prompt contract and `lumiere thread reply --json` — keep Lumiere and `@aduverger/pi-lumiere` updated together

## Install

From npm:

```sh
pi install npm:@aduverger/pi-lumiere
```

From a local checkout of `lumiere`:

```sh
cd pi-extension
npm install
npm run build
pi install .
```

For a one-off development run:

```sh
pi -e ./pi-extension/dist/index.js
```

## Usage

```text
/lumiere                            review working-tree changes with watch mode on
/lumiere diff HEAD~3..-             pass any lumiere arguments
/lumiere display [natural|raw|off]  switch how Lumiere comments & replies appear in the transcript
```

- **Inside a supported terminal or multiplexer** (Rex, Herdr, Herdr Core, tmux, Zellij, cmux, Kitty, iTerm2, Seance): opens Lumiere in a split pane beside Pi (zoomed where supported), pre-attached to that session while Pi keeps running.
- **Elsewhere**: suspends Pi while Lumiere owns the terminal and attaches over headless Pi RPC for live two-way review threads. In `auto` mode, persisted sessions are reused directly and reloaded automatically on exit if modified (`pi:new` is used when not yet persisted, without switching sessions); in `read-only` mode, Lumiere always uses a separate fork so your interactive session stays untouched.
- **Transcript display (`natural` by default)**: strips Lumiere CLI boilerplate from incoming review prompts and renders `lumiere_reply` tool calls as normal assistant Markdown. Switch anytime with `/lumiere display` (cycles `natural` -> `raw` -> `off`).

Set `LUMIERE_BIN` if `lumiere` is not on `PATH`.

## Development & Release

Run quality and packaging checks from `pi-extension/`:

```sh
npm run check
npm run pack:check
```

Or from the repository root with `just`:

```sh
just pi-check
just pi-pack-check
```

### Independent npm release

Release a stable version from a clean, synchronized `main` branch:

```sh
just pi-release 0.1.1
```

For a prerelease, pass a non-`latest` npm dist-tag:

```sh
just pi-release 0.2.0-rc.1 next
```

The release script validates Git and npm state, updates `pi-extension/package.json` and `pi-extension/package-lock.json`, runs all quality and packaging gates, commits `chore(pi-extension): release <version>`, pushes `main`, publishes `@aduverger/pi-lumiere` to npm, verifies registry visibility, and pushes the `pi-v<version>` Git tag.

`.github/workflows/publish-pi.yml` also supports npm trusted publishing with provenance. Configure the npm trusted publisher on npmjs.com for `@aduverger/pi-lumiere` with repository `aduverger/lumiere`, workflow `publish-pi.yml`, and GitHub environment `npm`; dispatch with `dry_run: true` to verify release gates before publishing.

## License

MIT. See [LICENSE](LICENSE).
