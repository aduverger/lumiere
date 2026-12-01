# Comparison

Lumiere sits in a growing ecosystem of terminal diff viewers and review tools. This page compares Lumiere with the tools developers most often evaluate alongside it — including interactive review TUIs and non-interactive Git pagers — and outlines where each tool is the better fit.

## Feature matrix

| Capability | **Lumiere** | [hunk](https://github.com/modem-dev/hunk) | [plannotator-tui](https://github.com/plannotator/plannotator-tui) | [lumen](https://github.com/jnsahaj/lumen) | [difftastic](https://github.com/Wilfred/difftastic) | [delta](https://github.com/dandavison/delta) | [diff-so-fancy](https://github.com/so-fancy/diff-so-fancy) | [diff](https://www.gnu.org/software/diffutils/) |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| Review-first interactive TUI | ✅ | ✅ | ✅ | ✅ | ❌ | Partial¹ | ❌ | ❌ |
| Multi-file sidebar & tree | ✅ | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ | ❌ |
| Inline review comments / notes | ✅ | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ | ❌ |
| Live two-way agent threads in TUI | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Multi-repo workspace review | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ | ❌ |
| GitHub PR review | ✅ | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ | ❌ |
| Watch mode (live auto-reload) | ✅ | ✅ | ❌ | ✅ | ❌ | ❌ | ❌ | ❌ |
| Git & Jujutsu (`jj`) support | ✅ | ✅² | Git only | ✅ | Any | Any | Any | Any |
| Hunks-only & full-file toggle | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ |
| Split & unified / auto layouts | Side-by-side³ | ✅ | ✅ | Side-by-side | Split / inline | ✅ | Unified | Unified |
| Mouse support | ✅ | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ | ❌ |
| Syntax highlighting | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ | ❌ | ❌ |
| Structural (AST) diffing | ❌ | ❌ | ❌ | ❌ | ✅ | ❌ | ❌ | ❌ |
| Git pager / stdin patch mode | ❌ | ✅ | ❌ | ❌ | ✅ | ✅ | ✅ | ✅ |
| Markdown / plan review & gate | ❌ | ❌ | ✅ | ❌ | ❌ | ❌ | ❌ | ❌ |

1. **`delta`** is primarily a Git pager, with an optional interactive `--tui` mode powered by `gitu`.
2. **`hunk`** supports Sapling (`sl`) in addition to Git and Jujutsu.
3. **Lumiere** renders side-by-side by default and lets you focus one panel (`0` old, `-` new, `=` both).

## Performance comparison

End-to-end PTY benchmarks run with [`bench/bench.py`](https://github.com/aduverger/lumiere/blob/main/bench/bench.py) (140×40 terminal, median of 5 runs on a 2-vCPU Linux `aarch64` host, warm page cache) against official `linux-arm64` release binaries. Parentheses show each tool relative to Lumiere (lower is better):

- **Lumiere** `0.2.0` (`lumiere diff`)
- **hunk** `0.25.0` (`hunk diff`)
- **plannotator-tui** `0.15.1` (`plannotator-tui review`)
- **lumen** `2.32.0` (`lumen diff`)

<img class="bench-chart bench-chart-dark" src="assets/benchmarks-dark.svg" alt="Lumiere benchmark comparison chart" />
<img class="bench-chart bench-chart-light" src="assets/benchmarks-light.svg" alt="Lumiere benchmark comparison chart" />

<div class="comparison-perf">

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

</div>

1. **`hunk`** does not auto-render the 5.3 MiB file (`File too large to render automatically.`), so `open the large file` and `whole file view` are skipped.
2. **`plannotator-tui`** streams only the unified patch hunks in a continuous view (so `z_large.py`'s first hunk is already on screen at startup with just `16.8 MB` RSS), and caps its whole-file view (`o`) at 5 MiB (`z_large.py is 5.3 MiB; the whole-file view shows files up to 5 MiB.`).
3. **Lumiere** intentionally debounces filesystem events for 500 ms before reloading so atomic editor saves settle into one reload.
4. **`lumen 2.32.0`** re-triggers reloads continuously on file-access events in `--watch` mode, explaining its `1.5%` idle CPU and erratic edit-to-screen timing.

To reproduce on your own machine:

```bash
python3 bench/bench.py run lumiere --tool lumiere --bin target/release/lumiere
python3 bench/bench.py run plannotator --tool plannotator-tui
python3 bench/bench.py run hunk --tool hunk
python3 bench/bench.py run lumen --tool lumen
python3 bench/bench.py compare lumiere plannotator hunk lumen
```

## How they differ & when to choose each

### Lumiere
Built specifically for the **live back-and-forth code-review loop with a coding agent** in the terminal. Choose Lumiere if you want:
- **Two-way inline review threads** where you comment on a hunk or selection and your agent replies directly inside the same thread while the review stays open.
- **Multi-repository workspace reviews** (`api/`, `web/`, …) with per-repo state and single-shot feedback dispatch across repos.
- **A fast, self-contained Rust TUI** with hunks-only default view, live watch mode, GitHub PR viewed-file sync, stacked commits, and native `libgit2` + `jj-lib` support.

### [hunk](https://github.com/modem-dev/hunk)
An interactive diff viewer built on OpenTUI and Pierre diffs. Choose Hunk if you want:
- **Git / Jujutsu / Sapling pager mode** (`git config core.pager "hunk pager"`) and stdin patch viewing.
- **Responsive auto split/unified layouts** or an optional **browser review mode** (`hunk diff --web`).
- **TypeScript extensions** or an embeddable OpenTUI component.
- Hunk supports agent-authored review notes (pushed into a live session via a skill), whereas Lumiere focuses on interactive two-way threads initiated by the human reviewer.

### [plannotator-tui](https://github.com/plannotator/plannotator-tui)
A Rust + Ratatui review TUI from the Plannotator ecosystem. Choose `plannotator-tui` if you review **Markdown plans, design docs, and agent transcripts** alongside code diffs, want **scriptable approval gates** (`--gate --require-approval`), or need built-in **Herdr**, **Rex**, and **pi** dispatch. Its code review uses one-way notes/suggestions sent to an agent rather than two-way in-thread replies.

### [lumen](https://github.com/jnsahaj/lumen)
Lumiere's upstream origin (`v2.32.0`). Choose Lumen if you want built-in **LLM CLI subcommands** (`lumen explain`, `lumen draft`, `lumen operate`) across 10+ AI providers alongside a full-file side-by-side diff viewer. Choose Lumiere if you want hunks-only view by default, multi-repo workspaces, and live two-way coding-agent threads instead of standalone LLM commands.

### [difftastic](https://github.com/Wilfred/difftastic)
A **structural (AST-aware) diff** tool rather than a line-based interactive reviewer. Difftastic excels at comparing refactored code where indentation or formatting changed dramatically; use it as your `git difftool` or pager when structural semantics matter more than interactive review workflows.

### [delta](https://github.com/dandavison/delta), [diff-so-fancy](https://github.com/so-fancy/diff-so-fancy), and GNU [diff](https://www.gnu.org/software/diffutils/)
Classic **stream / pager** tools designed to sit behind `git diff` and `git show` in your scrollback:
- **`delta`** adds rich syntax highlighting, side-by-side or unified output, merge-conflict formatting, and an optional `gitu`-backed `--tui` mode.
- **`diff-so-fancy`** focuses on clean, readable plain-text Git diffs without full syntax highlighting.
- **GNU `diff`** is the ubiquitous POSIX baseline for scripting and patch generation.
