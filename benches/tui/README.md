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
- When run inside a supported terminal or multiplexer, startup includes background agent discovery.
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

| Metric | **Lumiere** (`0.3.1`) | **codiff** (`1.23.1`) | **revdiff** (`1.15.0`) | **plannotator-tui** (`0.23.0`) | **diffnav** (`0.14.0`) | **hunk** (`0.25.0`) | **lumen** (`2.32.0`) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Start (`small` repo, 3 files) | **20.3 ms** | 38.6 ms *(1.9×)* | 51.7 ms *(2.5×)* | 55.0 ms *(2.7×)* | 92.0 ms *(4.5×)* | 472.8 ms *(23.3×)* | 573.4 ms *(28.2×)* |
| Peak memory (`small` repo) | 20.4 MB | 19.9 MB *(1.0×)* | **17.1 MB** *(0.8×)* | 38.6 MB *(1.9×)* | 21.8 MB *(1.1×)* | 222.6 MB *(10.9×)* | 48.1 MB *(2.4×)* |
| Start (`small` repo, `--watch`) | **16.7 ms** | *no watch* | *no watch* | *no watch* | 89.0 ms *(5.3×)* | 500.7 ms *(30.0×)* | 567.9 ms *(34.0×)* |
| File change to screen (`--watch`) | 504.2 ms⁴ | *no watch* | *no watch* | *no watch* | 495.9 ms⁵ | **274.5 ms** *(0.5×)* | 103.4 ms⁶ |
| Idle CPU (`--watch`, over 4 s) | **0.0%** | *no watch* | *no watch* | *no watch* | 1.7%⁵ | 0.3% | 1.3%⁶ |
| Start (`many` repo, 300 files) | **19.6 ms** | 121.9 ms *(6.2×)* | 66.0 ms *(3.4×)* | 205.6 ms *(10.5×)* | 655.9 ms *(33.5×)* | 742.1 ms *(37.9×)* | 644.8 ms *(32.9×)* |
| First key answered (`many`) | 9.8 ms | 3.3 ms *(0.3×)* | 33.1 ms *(3.4×)* | **2.8 ms** *(0.3×)* | 65.3 ms *(6.7×)* | 54.5 ms *(5.6×)* | 5.3 ms *(0.5×)* |
| Next file (`many`) | 5.4 ms | **0.9 ms** *(0.2×)* | 31.6 ms *(5.9×)* | **0.9 ms** *(0.2×)* | 48.1 ms *(8.9×)* | 16.2 ms *(3.0×)* | 5.9 ms *(1.1×)* |
| Sidebar toggle (`many`, 300 files) | 1.4 ms | 1.7 ms *(1.2×)* | 15.8 ms *(11.3×)* | **1.0 ms** *(0.7×)* | 50.6 ms *(36.1×)* | 145.3 ms *(103.8×)* | 2.7 ms *(1.9×)* |
| Start (`many` repo, `--watch`) | **24.2 ms** | *no watch* | *no watch* | *no watch* | 673.0 ms *(27.8×)* | 848.0 ms *(35.0×)* | 635.1 ms *(26.2×)* |
| Start (`large` repo, 360k-line file) | **23.2 ms** | 119.7 ms *(5.2×)* | 49.5 ms *(2.1×)* | 108.4 ms *(4.7×)* | 132.6 ms *(5.7×)* | 492.2 ms *(21.2×)* | 707.6 ms *(30.5×)* |
| Open the 360k-line file (`5.3 MiB`) | **135.5 ms** | *streamed²* | 26,280.2 ms³ *(193.9×)* | *streamed²* | 63.5 ms² *(patch only)* | *skipped¹* | 5,517.0 ms *(40.7×)* |
| Toggle whole-file view (`5.3 MiB`) | **93.3 ms** | *n/a²* | *default³* | *capped (5 MiB)²* | *n/a²* | *skipped¹* | *n/a* |
| Peak memory (`large` repo) | 165.7 MB | **20.0 MB²** *(0.1×)* | 517.0 MB³ *(3.1×)* | 37.1 MB² *(0.2×)* | 26.6 MB² *(0.2×)* | 212.4 MB¹ *(1.3×)* | 1,117.5 MB *(6.7×)* |
| Start (`large` repo, `--watch`) | **24.8 ms** | *no watch* | *no watch* | *no watch* | 158.3 ms *(6.4×)* | 565.8 ms *(22.8×)* | 724.7 ms *(29.2×)* |
| Start (`ignored` repo, 8k `.venv` dirs) | 30.8 ms | **29.7 ms** *(1.0×)* | 49.0 ms *(1.6×)* | 46.5 ms *(1.5×)* | 87.7 ms *(2.8×)* | 450.5 ms *(14.6×)* | 569.7 ms *(18.5×)* |
| Start (`ignored` repo, `--watch`) | **33.4 ms** | *no watch* | *no watch* | *no watch* | 92.3 ms *(2.8×)* | 488.5 ms *(14.6×)* | 889.0 ms *(26.6×)* |
| Scroll step, median (6k-line file) | 1.1 ms | **0.7 ms** *(0.6×)* | 21.9 ms *(19.9×)* | **0.7 ms** *(0.6×)* | 6.6 ms *(6.0×)* | 13.4 ms *(12.2×)* | 1.9 ms *(1.7×)* |
| Scroll step, p95 (6k-line file) | 1.5 ms | **0.9 ms** *(0.6×)* | 22.6 ms *(15.1×)* | 1.2 ms *(0.8×)* | 22.4 ms *(14.9×)* | 22.1 ms *(14.7×)* | 2.4 ms *(1.6×)* |
| Scroll output (PTY bytes/frame) | 7.9 KB | 11.5 KB *(1.5×)* | 12.5 KB *(1.6×)* | 8.7 KB *(1.1×)* | **5.8 KB** *(0.7×)* | 10.1 KB *(1.3×)* | 6.8 KB *(0.9×)* |
| Terminal resize (`140×40 ↔ 100×30`) | **0.8 ms** | 1.1 ms *(1.4×)* | 43.5 ms *(54.4×)* | 1.1 ms *(1.4×)* | 12.3 ms *(15.4×)* | 103.1 ms *(128.9×)* | 2.6 ms *(3.2×)* |

1. **`hunk`** prints `File too large to render automatically.` on the 5.3 MiB file.
2. **`codiff`**, **`plannotator-tui`**, and **`diffnav`** render only patch hunks on the 5.3 MiB file (`codiff` and `plannotator-tui` stream `z_large.py`'s first hunk at start, `plannotator-tui` caps whole-file view at 5 MiB, and `diffnav` pipes only the file's patch hunks to `delta`).
3. **`revdiff`** opens in full-file view by default (no separate unfold step), highlighting all 360k lines on open.
4. **Lumiere 0.3.1** gathered filesystem events for a fixed 500 ms window before reloading.
5. **`diffnav --watch`** polls `git diff` every 2 s by default (`--watch-interval`); the 495.9 ms reading reflects the harness's fixed 1.5 s settle window landing ~0.5 s before the first 2 s poll tick (expected edit-to-screen latency is ~1 s on average, up to ~2.1 s).
6. **`lumen 2.32.0`** reloads continuously on `EventKind::Access` events in `--watch` mode.
