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

Lumiere gathers file changes for 500 ms before reloading, so `file change to screen` cannot be lower than 500 ms.

## Limits

- Files are in the disk cache. A cold run right after a reboot is not measured.
- When run inside a supported terminal or multiplexer, startup includes background agent discovery.
- Results are saved in `benches/tui/results/` (gitignored). Compare runs on the same machine, not across different hardware.

## Benchmarking other tools

Built-in `--tool` presets exist for `lumiere`, `plannotator-tui`, `hunk`, and `lumen`, and `compare` accepts two or more saved labels:

```bash
python3 benches/tui/bench.py run lumiere --tool lumiere --bin target/release/lumiere
python3 benches/tui/bench.py run plannotator --tool plannotator-tui
python3 benches/tui/bench.py run hunk --tool hunk
python3 benches/tui/bench.py run lumen --tool lumen
python3 benches/tui/bench.py compare lumiere plannotator hunk lumen
```

To benchmark another viewer, add an entry to `TOOLS` in `bench.py` with its command, optional `--watch` argument, key bytes, and fold-toggle marker. To regenerate the light and dark SVG charts from saved results:

```bash
python3 benches/tui/chart.py --lumiere lumiere --hunk hunk --plannotator-tui plannotator --lumen lumen
```

## Measured results

Median of 5 runs on Linux (`aarch64`, 2 vCPU, 140x40 PTY, warm page cache) against official release binaries. Parentheses show each tool relative to Lumiere (lower is better):

| Metric | **Lumiere** (`0.2.0`) | **hunk** (`0.25.0`) | **plannotator-tui** (`0.15.1`) | **lumen** (`2.32.0`) |
| --- | ---: | ---: | ---: | ---: |
| Start (`small` repo, 3 files) | **21.7 ms** | 508.1 ms *(23.4×)* | 53.3 ms *(2.5×)* | 581.2 ms *(26.8×)* |
| Peak memory (`small` repo) | **12.1 MB** | 211.6 MB *(17.5×)* | 16.6 MB *(1.4×)* | 41.1 MB *(3.4×)* |
| Start (`small` repo, `--watch`) | **18.0 ms** | 500.3 ms *(27.8×)* | *no watch* | 599.0 ms *(33.3×)* |
| File change to screen (`--watch`) | 504.1 ms³ | **277.3 ms** *(0.6×)* | *no watch* | 305.5 ms⁴ |
| Idle CPU (`--watch`, over 4 s) | **0.0%** | 0.3% | *no watch* | 1.5%⁴ |
| Start (`many` repo, 300 files) | **25.2 ms** | 851.0 ms *(33.8×)* | 243.4 ms *(9.7×)* | 659.4 ms *(26.2×)* |
| First key answered (`many`) | 10.5 ms | 73.6 ms *(7.0×)* | **2.7 ms** *(0.3×)* | 5.3 ms *(0.5×)* |
| Next file (`many`) | 4.5 ms | 12.3 ms *(2.7×)* | **1.0 ms** *(0.2×)* | 5.9 ms *(1.3×)* |
| Sidebar toggle (`many`, 300 files) | 1.5 ms | 157.6 ms *(105.1×)* | **1.0 ms** *(0.7×)* | 2.9 ms *(1.9×)* |
| Start (`many` repo, `--watch`) | **31.2 ms** | 943.6 ms *(30.2×)* | *no watch* | 695.7 ms *(22.3×)* |
| Start (`large` repo, 360k-line file) | **21.8 ms** | 556.7 ms *(25.5×)* | 170.9 ms *(7.8×)* | 749.0 ms *(34.4×)* |
| Open the 360k-line file (`5.3 MiB`) | **168.3 ms** | *skipped¹* | *streamed²* | 5,620.8 ms *(33.4×)* |
| Toggle whole-file view (`5.3 MiB`) | **110.1 ms** | *skipped¹* | *capped (5 MiB)²* | *n/a* |
| Peak memory (`large` repo) | 155.7 MB | 199.7 MB¹ *(1.3×)* | **16.8 MB²** *(0.1×)* | 1,109.5 MB *(7.1×)* |
| Start (`large` repo, `--watch`) | **20.5 ms** | 681.3 ms *(33.2×)* | *no watch* | 750.9 ms *(36.6×)* |
| Start (`ignored` repo, 8k `.venv` dirs) | **22.8 ms** | 478.4 ms *(21.0×)* | 56.0 ms *(2.5×)* | 576.0 ms *(25.3×)* |
| Start (`ignored` repo, `--watch`) | **22.9 ms** | 475.5 ms *(20.8×)* | *no watch* | 1,009.1 ms *(44.1×)* |
| Scroll step, median (6k-line file) | 1.9 ms | 14.3 ms *(7.5×)* | **1.3 ms** *(0.7×)* | 1.9 ms *(1.0×)* |
| Scroll step, p95 (6k-line file) | 2.7 ms | 26.1 ms *(9.7×)* | **2.0 ms** *(0.7×)* | 2.3 ms *(0.9×)* |
| Scroll output (PTY bytes/frame) | 8.4 KB | 10.1 KB *(1.2×)* | 8.7 KB *(1.0×)* | **6.8 KB** *(0.8×)* |
| Terminal resize (`140×40 ↔ 100×30`) | 2.9 ms | 102.8 ms *(35.4×)* | **1.2 ms** *(0.4×)* | 2.6 ms *(0.9×)* |

1. **`hunk`** prints `File too large to render automatically.` on the 5.3 MiB file.
2. **`plannotator-tui`** streams only patch hunks (`16.8 MB` RSS) and caps whole-file view at 5 MiB.
3. **Lumiere** intentionally gathers filesystem events for a 500 ms debounce window (`GATHERING_TIME`) before reloading.
4. **`lumen 2.32.0`** reloads continuously on `EventKind::Access` events in `--watch` mode.
