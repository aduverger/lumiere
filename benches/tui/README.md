# Benchmark

Measures how fast Lumiere starts and responds, so you can compare performance before and after a change.

```bash
python3 benches/tui/bench.py run before                      # the lumiere on PATH
python3 benches/tui/bench.py run after --bin target/release/lumiere
python3 benches/tui/bench.py compare before after
python3 benches/tui/bench.py ab --base-bin /path/to/base --pr-bin target/release/lumiere --fail-on-regression
```

For deterministic instruction-count microbenchmarks (diffing, highlighting, and Ratatui frame rendering via Valgrind/Callgrind), see `benches/core.rs` (`cargo bench --bench core` with `valgrind` and `gungraun-runner` installed). Both suites run on pull requests in `.github/workflows/bench.yml`.

Linux only. Requires Python 3 and Git. A run takes about two minutes.

## How it measures

The script builds five Git repositories in a temporary folder, identical on every run. It launches the tool inside a 140x40 pseudo-terminal and times how long it takes until expected text appears on screen. Each metric runs five times (`--runs`) and reports the median.

| Repository | Content |
|---|---|
| `small` | 3 changed files |
| `many` | 300 changed files |
| `scroll` | 1 changed Python file of 6,000 lines (400 hunks, ~170 KB) |
| `large` | 1 small changed file and 1 changed file of about 5 MB |
| `ignored` | 3 changed files next to 8,000 folders that Git ignores |

## Metrics

| Metric | From | Until |
|---|---|---|
| start | launch | the first file is on screen |
| first key answered | a key pressed as soon as the first file is on screen | the second file is on screen |
| next file | the key press, one second later | the third file is on screen |
| sidebar toggle, many | toggle sidebar on 300-file repo | file tree hides and reopens (mean of both) |
| scroll step, median / p95 | half-page down on `scroll` (30 steps) | screen updates with scrolled lines |
| scroll output | | average PTY ANSI bytes written per scroll frame (KB) |
| terminal resize | `TIOCSWINSZ` + `SIGWINCH` (`140×40 ↔ 100×30`) | frame repaints at the new size (mean of both) |
| open the large file | the key press | the large file is on screen |
| large file, whole file view | `z` | no folded line is left on screen |
| file change to screen, watch | a file is written | its new text is on screen |
| idle processor use, watch | | share of one processor over 4 seconds |
| peak memory | | highest memory in use so far |

Lumiere waits for 150 ms of filesystem quiet (capped at 1000 ms for continuous writes) before reloading, so `file change to screen` cannot be lower than 150 ms.

## Limits

- Files are in the disk cache. A cold run right after a reboot is not measured.
- When run inside a supported terminal/multiplexer or with headless agent CLIs on `PATH`, startup includes background agent discovery.
- Results are saved in `benches/tui/results/` (gitignored). Compare runs on the same machine, not across different hardware.

## Benchmarking other tools

Built-in `--tool` presets exist for `lumiere`, `codiff`, `revdiff`, `plannotator-tui`, `diffnav`, `hunk`, and `lumen`, and `compare` accepts two or more saved labels:

```bash
python3 benches/tui/bench.py run lumiere --tool lumiere --bin target/release/lumiere
python3 benches/tui/bench.py run codiff --tool codiff
python3 benches/tui/bench.py run revdiff --tool revdiff
python3 benches/tui/bench.py run plannotator --tool plannotator-tui
python3 benches/tui/bench.py run diffnav --tool diffnav
python3 benches/tui/bench.py run hunk --tool hunk
python3 benches/tui/bench.py run lumen --tool lumen
python3 benches/tui/bench.py compare lumiere codiff revdiff plannotator diffnav hunk lumen
```

To benchmark another viewer, add an entry to `TOOLS` in `bench.py` with its command, optional `stdin_command` / `--watch` argument, key bytes, and fold-toggle marker. To regenerate the light and dark SVG charts (plotting the 5 primary code-review TUIs) from saved results:

```bash
python3 benches/tui/chart.py --lumiere lumiere --codiff codiff --revdiff revdiff --plannotator-tui plannotator --hunk hunk
```

## Measured results

Median of 5 runs on Linux (`aarch64`, 2 vCPU, 140×40 PTY, warm page cache) against official release binaries (`codiff 1.23.1` TUI built from source with `cargo build --release --locked -p codiff` since official Linux releases are `x86_64`-only; `diffnav 0.14.0` paired with `delta 0.23.0`). Parentheses show each tool relative to Lumiere (lower is better):

| Metric | **Lumiere** (`0.4.8`) | **codiff** (`1.23.1`) | **revdiff** (`1.15.0`) | **plannotator-tui** (`0.23.0`) | **diffnav** (`0.14.0`) | **hunk** (`0.25.0`) | **lumen** (`2.32.0`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Start (`small` repo, 3 files) | **16.8 ms** | 38.6 ms *(2.3×)* | 51.7 ms *(3.1×)* | 55.0 ms *(3.3×)* | 92.0 ms *(5.5×)* | 472.8 ms *(28.1×)* | 573.4 ms *(34.1×)* |
| Peak memory (`small` repo) | 19.5 MB | 19.9 MB *(1.0×)* | **17.1 MB** *(0.9×)* | 38.6 MB *(2.0×)* | 21.8 MB *(1.1×)* | 222.6 MB *(11.4×)* | 48.1 MB *(2.5×)* |
| Start (`small` repo, `--watch`) | **17.0 ms** | *no watch* | *no watch* | *no watch* | 89.0 ms *(5.2×)* | 500.7 ms *(29.5×)* | 567.9 ms *(33.4×)* |
| File change to screen (`--watch`) | **203.7 ms**⁴ | *no watch* | *no watch* | *no watch* | 495.9 ms⁵ | 274.5 ms *(1.3×)* | 103.4 ms⁶ |
| Idle CPU (`--watch`, over 4 s) | **0.0%** | *no watch* | *no watch* | *no watch* | 1.7%⁵ | 0.3% | 1.3%⁶ |
| Start (`many` repo, 300 files) | **20.9 ms** | 121.9 ms *(5.8×)* | 66.0 ms *(3.2×)* | 205.6 ms *(9.8×)* | 655.9 ms *(31.4×)* | 742.1 ms *(35.5×)* | 644.8 ms *(30.9×)* |
| First key answered (`many`) | 4.3 ms | 3.3 ms *(0.8×)* | 33.1 ms *(7.7×)* | **2.8 ms** *(0.7×)* | 65.3 ms *(15.2×)* | 54.5 ms *(12.7×)* | 5.3 ms *(1.2×)* |
| Next file (`many`) | 4.2 ms | **0.9 ms** *(0.2×)* | 31.6 ms *(7.5×)* | **0.9 ms** *(0.2×)* | 48.1 ms *(11.5×)* | 16.2 ms *(3.9×)* | 5.9 ms *(1.4×)* |
| Sidebar toggle (`many`, 300 files) | 1.1 ms | 1.7 ms *(1.5×)* | 15.8 ms *(14.4×)* | **1.0 ms** *(0.9×)* | 50.6 ms *(46.0×)* | 145.3 ms *(132.1×)* | 2.7 ms *(2.5×)* |
| Start (`many` repo, `--watch`) | **23.0 ms** | *no watch* | *no watch* | *no watch* | 673.0 ms *(29.3×)* | 848.0 ms *(36.9×)* | 635.1 ms *(27.6×)* |
| Start (`large` repo, 360k-line file) | **16.3 ms** | 119.7 ms *(7.3×)* | 49.5 ms *(3.0×)* | 108.4 ms *(6.7×)* | 132.6 ms *(8.1×)* | 492.2 ms *(30.2×)* | 707.6 ms *(43.4×)* |
| Open the 360k-line file (`5.3 MiB`) | **131.2 ms** | *streamed²* | 26,280.2 ms³ *(200.3×)* | *streamed²* | 63.5 ms² *(patch only)* | *skipped¹* | 5,517.0 ms *(42.1×)* |
| Toggle whole-file view (`5.3 MiB`) | **89.3 ms** | *n/a²* | *default³* | *capped (5 MiB)²* | *n/a²* | *skipped¹* | *n/a* |
| Peak memory (`large` repo) | 161.8 MB | **20.0 MB²** *(0.1×)* | 517.0 MB³ *(3.2×)* | 37.1 MB² *(0.2×)* | 26.6 MB² *(0.2×)* | 212.4 MB¹ *(1.3×)* | 1,117.5 MB *(6.9×)* |
| Start (`large` repo, `--watch`) | **18.6 ms** | *no watch* | *no watch* | *no watch* | 158.3 ms *(8.5×)* | 565.8 ms *(30.4×)* | 724.7 ms *(39.0×)* |
| Start (`ignored` repo, 8k `.venv` dirs) | **15.3 ms** | 29.7 ms *(1.9×)* | 49.0 ms *(3.2×)* | 46.5 ms *(3.0×)* | 87.7 ms *(5.7×)* | 450.5 ms *(29.4×)* | 569.7 ms *(37.2×)* |
| Start (`ignored` repo, `--watch`) | **17.1 ms** | *no watch* | *no watch* | *no watch* | 92.3 ms *(5.4×)* | 488.5 ms *(28.6×)* | 889.0 ms *(52.0×)* |
| Scroll step, median (6k-line file) | 0.8 ms | **0.7 ms** *(0.9×)* | 21.9 ms *(27.4×)* | **0.7 ms** *(0.9×)* | 6.6 ms *(8.2×)* | 13.4 ms *(16.8×)* | 1.9 ms *(2.4×)* |
| Scroll step, p95 (6k-line file) | 1.3 ms | **0.9 ms** *(0.7×)* | 22.6 ms *(17.4×)* | 1.2 ms *(0.9×)* | 22.4 ms *(17.2×)* | 22.1 ms *(17.0×)* | 2.4 ms *(1.8×)* |
| Scroll output (PTY bytes/frame) | **5.1 KB** | 11.5 KB *(2.3×)* | 12.5 KB *(2.5×)* | 8.7 KB *(1.7×)* | 5.8 KB *(1.1×)* | 10.1 KB *(2.0×)* | 6.8 KB *(1.3×)* |
| Terminal resize (`140×40 ↔ 100×30`) | **0.9 ms** | 1.1 ms *(1.2×)* | 43.5 ms *(48.3×)* | 1.1 ms *(1.2×)* | 12.3 ms *(13.7×)* | 103.1 ms *(114.6×)* | 2.6 ms *(2.9×)* |

1. **`hunk`** prints `File too large to render automatically.` on the 5.3 MiB file.
2. **`codiff`**, **`plannotator-tui`**, and **`diffnav`** render only patch hunks on the 5.3 MiB file (`codiff` and `plannotator-tui` stream `z_large.py`'s first hunk at start, `plannotator-tui` caps whole-file view at 5 MiB, and `diffnav` pipes only the file's patch hunks to `delta`).
3. **`revdiff`** opens in full-file view by default (no separate unfold step), highlighting all 360k lines on open.
4. **Lumiere 0.4.8** waits for 150 ms of filesystem quiet (capped at 1000 ms for continuous writes) before reloading.
5. **`diffnav --watch`** polls `git diff` every 2 s by default (`--watch-interval`); the 495.9 ms reading reflects the harness's fixed 1.5 s settle window landing ~0.5 s before the first 2 s poll tick (expected edit-to-screen latency is ~1 s on average, up to ~2.1 s).
6. **`lumen 2.32.0`** reloads continuously on `EventKind::Access` events in `--watch` mode.
