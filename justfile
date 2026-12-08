default:
    @just --list

# Format all Rust source files
fmt:
    cargo fmt --all

# Check formatting without modifying files
fmt-check:
    cargo fmt --all -- --check

# Run Clippy with strict warnings across both feature sets and all targets
lint:
    cargo clippy --locked --all-targets -- -D warnings
    cargo clippy --locked --no-default-features --all-targets -- -D warnings

# Run tests across both feature sets (uses cargo-nextest when installed)
test:
    #!/usr/bin/env bash
    set -euo pipefail
    if cargo nextest --version >/dev/null 2>&1; then
        cargo nextest run --locked
        cargo test --locked --doc
        cargo nextest run --locked --no-default-features
        cargo test --locked --no-default-features --doc
    else
        cargo test --locked
        cargo test --locked --no-default-features
    fi

# Check for unused Cargo dependencies (requires cargo-machete)
machete:
    cargo machete

# Run RustSec advisory audit (requires cargo-audit)
audit:
    cargo audit

# Canonical verification gate: formatting, lints, and tests across all features
check: fmt-check lint test

# Apply automatic formatting and Clippy fixes
fix:
    cargo fmt --all
    cargo clippy --locked --fix --allow-dirty --allow-staged --all-targets

# Run Gungraun micro-benchmarks
bench:
    cargo bench --locked --bench core
