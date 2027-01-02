# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.12](https://github.com/aduverger/lumiere/compare/v0.4.11...v0.4.12) - 2027-01-02

### Added

- *(highlight)* add Kotlin and Swift syntax highlighting and sticky context ([#248](https://github.com/aduverger/lumiere/pull/248))
- *(highlight)* adopt tree-sitter-c-sharp 0.25 queries and sticky contexts ([#247](https://github.com/aduverger/lumiere/pull/247))
- *(herdr)* add native Herdr plugin ([#237](https://github.com/aduverger/lumiere/pull/237))

### Other

- *(deps)* bump tree-sitter-c-sharp from 0.24.0 to 0.25.0 in the tree-sitter group ([#242](https://github.com/aduverger/lumiere/pull/242))
- *(deps)* bump notify from 9.0.0 to 9.0.1 in the minor-and-patch group ([#243](https://github.com/aduverger/lumiere/pull/243))
- Update README.md

## [0.4.11](https://github.com/aduverger/lumiere/compare/v0.4.10...v0.4.11) - 2026-12-25

### Added

- *(agent)* add Seance terminal support ([#234](https://github.com/aduverger/lumiere/pull/234))

### Other

- remove unfulfilled cognitive_complexity expectations for Rust 1.101 ([#236](https://github.com/aduverger/lumiere/pull/236))

## [0.4.10](https://github.com/aduverger/lumiere/compare/v0.4.9...v0.4.10) - 2026-12-23

### Added

- *(cli)* support --pr and PR URLs in thread new ([#232](https://github.com/aduverger/lumiere/pull/232))
- *(cli)* add built-in lumiere agent skill setup, remove, and show ([#231](https://github.com/aduverger/lumiere/pull/231))
- *(pr)* load PRs via local git fetch and unify onto VCS pipeline ([#230](https://github.com/aduverger/lumiere/pull/230))
- *(ui)* toggle full anchored lines with z in thread view ([#229](https://github.com/aduverger/lumiere/pull/229))
- *(cli)* add thread new command for agent-initiated threads ([#228](https://github.com/aduverger/lumiere/pull/228))
- *(review)* include non-working-tree diff context for agents and target tag in thread show ([#227](https://github.com/aduverger/lumiere/pull/227))
- *(cli)* add --target option to thread list ([#226](https://github.com/aduverger/lumiere/pull/226))
- *(cli)* add thread resolve and reopen commands ([#224](https://github.com/aduverger/lumiere/pull/224))

## [0.4.9](https://github.com/aduverger/lumiere/compare/v0.4.8...v0.4.9) - 2026-12-23

### Other

- *(watcher)* widen timing margins in debounce tests to avoid macOS CI flakes ([#223](https://github.com/aduverger/lumiere/pull/223))
- *(bench)* refresh TUI benchmark results and charts for 0.4.8 ([#221](https://github.com/aduverger/lumiere/pull/221))
- *(session)* replace single-slot and unbounded caches with 4 MiB LRU ([#217](https://github.com/aduverger/lumiere/pull/217))

## [0.4.8](https://github.com/aduverger/lumiere/compare/v0.4.7...v0.4.8) - 2026-12-22

### Fixed

- *(ui)* allow left/right arrows to switch tabs in Agents and Compare modals ([#215](https://github.com/aduverger/lumiere/pull/215))
- *(deps)* upgrade git2 to 0.22.0 for RUSTSEC-2026-0706 ([#213](https://github.com/aduverger/lumiere/pull/213))
- *(diff)* guard word-diff and line-similarity against huge lines ([#211](https://github.com/aduverger/lumiere/pull/211))

### Other

- *(highlight)* store compact byte-range spans and match exact filenames ([#216](https://github.com/aduverger/lumiere/pull/216))
- *(watcher)* use trailing quiet debounce with max wait cap ([#214](https://github.com/aduverger/lumiere/pull/214))

## [0.4.7](https://github.com/aduverger/lumiere/compare/v0.4.6...v0.4.7) - 2026-12-22

### Added

- add unified diff view with auto layout and = toggle ([#205](https://github.com/aduverger/lumiere/pull/205))
- make footer actions, modal tabs, and sidebar resize mouse-interactive ([#203](https://github.com/aduverger/lumiere/pull/203))

### Fixed

- *(ui)* scope OSC 7501 record id and bracket frames in DEC synchronized output ([#209](https://github.com/aduverger/lumiere/pull/209))
- *(ui)* enable bracketed paste and route paste events safely ([#207](https://github.com/aduverger/lumiere/pull/207))
- *(vcs)* read symlink targets directly and stabilize jj merge-base ([#206](https://github.com/aduverger/lumiere/pull/206))

### Other

- *(ui)* remove clipboard copy action and arboard dependency ([#208](https://github.com/aduverger/lumiere/pull/208))

## [0.4.6](https://github.com/aduverger/lumiere/compare/v0.4.5...v0.4.6) - 2026-12-21

### Added

- *(highlight)* add inline markdown styling and fenced code injections ([#202](https://github.com/aduverger/lumiere/pull/202))

### Other

- add issues and contribution guidelines ([#199](https://github.com/aduverger/lumiere/pull/199))

## [0.4.5](https://github.com/aduverger/lumiere/compare/v0.4.4...v0.4.5) - 2026-12-21

### Added

- *(diff)* enable indent heuristic for side-by-side diffs ([#196](https://github.com/aduverger/lumiere/pull/196))

### Fixed

- *(ui,pi-extension)* fix editor-resume crash and keep stdout on TTY via direct Pi RPC ([#189](https://github.com/aduverger/lumiere/pull/189))

### Other

- *(deps)* bump the tree-sitter group across 1 directory with 2 updates ([#192](https://github.com/aduverger/lumiere/pull/192))
- *(deps)* bump similar from 3.2.1 to 3.3.0 in the minor-and-patch group ([#193](https://github.com/aduverger/lumiere/pull/193))

## [0.4.4](https://github.com/aduverger/lumiere/compare/v0.4.3...v0.4.4) - 2026-12-20

### Added

- *(agent)* support Mistral Vibe live detection and headless ACP sessions ([#187](https://github.com/aduverger/lumiere/pull/187))

## [0.4.3](https://github.com/aduverger/lumiere/compare/v0.4.2...v0.4.3) - 2026-12-18

### Added

- *(ui)* move new headless sessions into a dedicated + New picker tab ([#186](https://github.com/aduverger/lumiere/pull/186))
- *(agent)* support forked headless OpenCode sessions via ACP ([#185](https://github.com/aduverger/lumiere/pull/185))

### Other

- *(agent)* cache discovered sessions and harmonize headless attach ([#184](https://github.com/aduverger/lumiere/pull/184))
- *(agent)* reduce headless Claude and Codex attach/first-turn latency ([#182](https://github.com/aduverger/lumiere/pull/182))

## [0.4.2](https://github.com/aduverger/lumiere/compare/v0.4.1...v0.4.2) - 2026-12-18

### Added

- *(agent)* surface headless error details and allow recoverable retries ([#181](https://github.com/aduverger/lumiere/pull/181))

### Other

- *(agent)* unify headless harness lifecycle and shared primitives ([#179](https://github.com/aduverger/lumiere/pull/179))

## [0.4.1](https://github.com/aduverger/lumiere/compare/v0.4.0...v0.4.1) - 2026-12-18

### Added

- *(agent)* add forked headless Claude Code host ([#177](https://github.com/aduverger/lumiere/pull/177))

## [0.4.0](https://github.com/aduverger/lumiere/compare/v0.3.2...v0.4.0) - 2026-12-18

### Added

- *(agent)* add headless Codex app-server host ([#175](https://github.com/aduverger/lumiere/pull/175))
- *(agent)* add opt-in forked headless Antigravity (AGY) ACP host ([#170](https://github.com/aduverger/lumiere/pull/170))
- *(agent)* add ForkLedger and forked headless Pi RPC host ([#169](https://github.com/aduverger/lumiere/pull/169))
- add headless agent plumbing and two-tab agent picker ([#168](https://github.com/aduverger/lumiere/pull/168))

### Fixed

- *(rex)* detect Rex 1.0+ terminals and resolve targets without REX_SESSION ([#176](https://github.com/aduverger/lumiere/pull/176))

### Other

- *(deps)* bump jj-lib from 0.47.1 to 0.48.0 ([#171](https://github.com/aduverger/lumiere/pull/171))

## [0.3.2](https://github.com/aduverger/lumiere/compare/v0.3.1...v0.3.2) - 2026-12-13

### Other

- add codiff, revdiff, and diffnav to TUI benchmark comparison ([#167](https://github.com/aduverger/lumiere/pull/167))
- simplify session state, split UI input, and tighten architecture checks ([#166](https://github.com/aduverger/lumiere/pull/166))
- move TUI benchmarks into benches/tui and untrack .DS_Store ([#164](https://github.com/aduverger/lumiere/pull/164))

## [0.3.1](https://github.com/aduverger/lumiere/compare/v0.3.0...v0.3.1) - 2026-12-11

### Fixed

- keep sidebar cursor on its item across reloads ([#163](https://github.com/aduverger/lumiere/pull/163))

### Other

- Remove badge from README

## [0.3.0](https://github.com/aduverger/lumiere/compare/v0.2.7...v0.3.0) - 2026-12-11

### Added

- *(config)* switch to config.toml with diff, annotation, and keybinding settings ([#151](https://github.com/aduverger/lumiere/pull/151))
- *(ui)* add live Compare and Commits modal (C) with stacked navigation ([#150](https://github.com/aduverger/lumiere/pull/150))
- *(review)* shorten claude/grok author names, tighten reply prompt, and drop code block labels ([#147](https://github.com/aduverger/lumiere/pull/147))

### Fixed

- *(agent,pi-extension)* recognise review prompts sent through Herdr Core ([#161](https://github.com/aduverger/lumiere/pull/161))

### Other

- Change asset link in README
- *(readme)* [**breaking**] put demo video, install one-liner, and lumiere.computer above the fold ([#160](https://github.com/aduverger/lumiere/pull/160))
- Update README to remove screenshots table
- enforce module DAG, crate containment, and visibility boundaries ([#159](https://github.com/aduverger/lumiere/pull/159))
- *(pi-extension,review)* versioned prompt contract, JSON reply, and CLI arg parsing ([#158](https://github.com/aduverger/lumiere/pull/158))
- *(session,config,ui)* extract headless session, split config, and narrow visibility ([#157](https://github.com/aduverger/lumiere/pull/157))
- *(ui)* type modals, drop render interior mutability, and split input handling ([#156](https://github.com/aduverger/lumiere/pull/156))
- *(ui)* unify layout geometry, FrameHitMap, OverlayCache, and diff renderer ([#155](https://github.com/aduverger/lumiere/pull/155))
- *(search,ui)* deepen SearchState, split GlobalSearchIndex, and extract ui::text ([#154](https://github.com/aduverger/lumiere/pull/154))
- *(review,agent)* deepen AgentLink facade, unify OSC guards, and add thread reply --json ([#153](https://github.com/aduverger/lumiere/pull/153))
- *(vcs,diff)* deepen VcsBackend and break diff module cycles ([#152](https://github.com/aduverger/lumiere/pull/152))
- *(docs)* remove in-repo mdBook docs moved to lumiere-site ([#149](https://github.com/aduverger/lumiere/pull/149))

## [0.2.7](https://github.com/aduverger/lumiere/compare/v0.2.6...v0.2.7) - 2026-12-09

### Added

- *(ui)* refine Threads modal card measure, right rail, and plain Markdown previews ([#145](https://github.com/aduverger/lumiere/pull/145))
- *(pi-extension)* publish @aduverger/pi-lumiere independently to npm ([#144](https://github.com/aduverger/lumiere/pull/144))

### Other

- *(deps)* refresh cargo ([#146](https://github.com/aduverger/lumiere/pull/146))
- Update description in README.md
- Update README.md

## [0.2.6](https://github.com/aduverger/lumiere/compare/v0.2.5...v0.2.6) - 2026-12-08

### Added

- *(pi-extension)* add lumiere_reply tool and natural/raw/off transcript display modes ([#141](https://github.com/aduverger/lumiere/pull/141))
- *(ui)* emit OSC 7501 program status for unread thread replies ([#140](https://github.com/aduverger/lumiere/pull/140))
- *(ui)* display agent harness colors, add unread tracking, and redesign threads inbox ([#138](https://github.com/aduverger/lumiere/pull/138))
- *(ui)* standardize navigation keybindings, add line select mode, and tab help modal ([#135](https://github.com/aduverger/lumiere/pull/135))

### Fixed

- *(vcs)* support SHA-256 Git repositories and preserve discovery errors ([#142](https://github.com/aduverger/lumiere/pull/142))
- *(ui)* unify visual scrolling via DiffViewport, cap inline annotations, and compact unviewed sidebar counter ([#139](https://github.com/aduverger/lumiere/pull/139))
- *(deps)* bump serde_json to 1.0.157 for RUSTSEC advisories ([#134](https://github.com/aduverger/lumiere/pull/134))
- *(diff)* omit zero-diff files and watch git refs during live reloads ([#133](https://github.com/aduverger/lumiere/pull/133))
- *(agent)* detect parent workspace agent sessions in single-repo mode ([#128](https://github.com/aduverger/lumiere/pull/128))

### Other

- add strict Rust lints, complexity guardrails, and agent dev workflow ([#137](https://github.com/aduverger/lumiere/pull/137))
- *(deps)* update yanked deps ([#136](https://github.com/aduverger/lumiere/pull/136))

## [0.2.5](https://github.com/aduverger/lumiere/compare/v0.2.4...v0.2.5) - 2026-12-07

### Other

- *(watcher)* filter out access events with notify EventKindMask::CORE ([#127](https://github.com/aduverger/lumiere/pull/127))
- *(deps)* bump notify from 8.2.2 to 9.0.0 ([#126](https://github.com/aduverger/lumiere/pull/126))
- *(deps)* bump the minor-and-patch group with 2 updates ([#125](https://github.com/aduverger/lumiere/pull/125))
- Fix Rust version badge link in README

## [0.2.4](https://github.com/aduverger/lumiere/compare/v0.2.3...v0.2.4) - 2026-12-04

### Added

- *(ui)* add persisted draft state for annotations ([#123](https://github.com/aduverger/lumiere/pull/123))
- *(ui)* navigate hunks and displayed threads with unified diff focus ([#122](https://github.com/aduverger/lumiere/pull/122))
- *(ui)* move selection actions from floating tooltip to footer ([#120](https://github.com/aduverger/lumiere/pull/120))
- add unviewed-only file tree filter (u) and shorten Threads help label ([#116](https://github.com/aduverger/lumiere/pull/116))

### Fixed

- *(ui)* scroll inline annotation editor into view via unified diff viewport ([#121](https://github.com/aduverger/lumiere/pull/121))

### Other

- drop inline code background box and soften dark inline code tone ([#119](https://github.com/aduverger/lumiere/pull/119))
- extract tests.rs modules and split ui::state into submodules ([#118](https://github.com/aduverger/lumiere/pull/118))

## [0.2.3](https://github.com/aduverger/lumiere/compare/v0.2.2...v0.2.3) - 2026-12-03

### Added

- *(agent)* add iTerm2 host and pi-extension split support ([#111](https://github.com/aduverger/lumiere/pull/111))
- *(agent)* add Kitty host and pi-extension split support ([#110](https://github.com/aduverger/lumiere/pull/110))
- *(agent)* add cmux host and pi-extension split support ([#109](https://github.com/aduverger/lumiere/pull/109))
- *(agent)* add zellij host and pi-extension split support ([#108](https://github.com/aduverger/lumiere/pull/108))
- *(agent)* add tmux host and shared POSIX process detector ([#106](https://github.com/aduverger/lumiere/pull/106))
- *(agent)* add Herdr Core (hc) host and herdr-app split support ([#105](https://github.com/aduverger/lumiere/pull/105))
- *(agent)* add multi-host selection and Herdr multiplexer support ([#104](https://github.com/aduverger/lumiere/pull/104))

### Fixed

- *(review)* avoid panic when no duplicate anchor matches its context ([#103](https://github.com/aduverger/lumiere/pull/103))
- *(vcs)* avoid libgit2 workdir mmap in diff stats to prevent SIGBUS ([#100](https://github.com/aduverger/lumiere/pull/100))

### Other

- replace screenshot ([#114](https://github.com/aduverger/lumiere/pull/114))
- revamp public developer documentation and API docs ([#113](https://github.com/aduverger/lumiere/pull/113))
- *(agent)* share CLI, session, process, and split-lifecycle primitives ([#112](https://github.com/aduverger/lumiere/pull/112))
- *(bench)* use single codegen unit for deterministic microbenchmarks ([#107](https://github.com/aduverger/lumiere/pull/107))

## [0.2.2](https://github.com/aduverger/lumiere/compare/v0.2.1...v0.2.2) - 2026-12-02

### Fixed

- *(ui)* inherit terminal text in default themes and highlight focused pane borders ([#99](https://github.com/aduverger/lumiere/pull/99))

### Other

- refresh benchmark charts and values for v0.2.0 ([#97](https://github.com/aduverger/lumiere/pull/97))

## [0.2.1](https://github.com/aduverger/lumiere/compare/v0.2.0...v0.2.1) - 2026-12-01

### Added

- *(ui)* adopt Lumiere brand palette and semantic theme tokens ([#95](https://github.com/aduverger/lumiere/pull/95))

## [0.2.0](https://github.com/aduverger/lumiere/compare/v0.1.2...v0.2.0) - 2026-12-01

### Added

- *(ui)* [**breaking**] open thread modal with Enter, polish thread markdown, and speed up TUI bench CI ([#94](https://github.com/aduverger/lumiere/pull/94))
- *(review)* unify threads and viewed state into per-target reviews ([#92](https://github.com/aduverger/lumiere/pull/92))

## [0.1.2](https://github.com/aduverger/lumiere/compare/v0.1.1...v0.1.2) - 2026-11-30

### Added

- *(install)* add install.sh and tabbed install switcher in docs ([#72](https://github.com/aduverger/lumiere/pull/72))

### Fixed

- *(deps)* upgrade jj-lib to 0.47.1 and migrate chrono to jiff ([#78](https://github.com/aduverger/lumiere/pull/78))
- *(deps)* upgrade git2 to 0.21 and notify to 8.2 ([#76](https://github.com/aduverger/lumiere/pull/76))
- *(deps)* update transitive crates for RustSec advisories ([#75](https://github.com/aduverger/lumiere/pull/75))

### Other

- *(deps)* bump sha2 from 0.10.9 to 0.11.1 ([#88](https://github.com/aduverger/lumiere/pull/88))
- *(deps)* bump pollster from 0.4.0 to 1.0.1 ([#89](https://github.com/aduverger/lumiere/pull/89))
- *(deps)* bump dirs from 6.0.0 to 7.0.0 ([#90](https://github.com/aduverger/lumiere/pull/90))
- *(deps)* upgrade tree-sitter to 0.27 and group tree-sitter updates ([#85](https://github.com/aduverger/lumiere/pull/85))
- *(bench)* add same-runner TUI A/B and Gungraun microbenchmark CI ([#84](https://github.com/aduverger/lumiere/pull/84))
- *(deps)* bump shlex from 1.3.0 to 2.0.1 ([#82](https://github.com/aduverger/lumiere/pull/82))
- *(deps)* bump notify from 8.2.0 to 8.2.2 in the minor-and-patch group ([#79](https://github.com/aduverger/lumiere/pull/79))
- *(ui)* replace spinoff with stdlib spinner to drop paste ([#77](https://github.com/aduverger/lumiere/pull/77))

## [0.1.1](https://github.com/aduverger/lumiere/compare/v0.1.0...v0.1.1) - 2026-11-27

### Added

- *(ui)* open thread modal on click with docked reply box and dimmed backdrop ([#49](https://github.com/aduverger/lumiere/pull/49))
