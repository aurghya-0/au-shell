# Benchmarks

Build the release binary and run the startup benchmark:

```text
cargo build --release --bin aush
cargo bench --bench startup
```

The benchmark runs three warmup executions and 50 measured executions per case by default. Set `AUSH_BENCH_ITERS` to override the count, or `AUSH_BIN` to benchmark a different binary. Each case reports minimum, median, and p95 wall-clock time in milliseconds.

## Phase 1 baseline

Captured on 2026-12-26:

- Host: WSL2, Linux 6.18.33.2-microsoft-standard-WSL2, aarch64, 4 CPUs
- Toolchain: rustc 1.100.1
- Profile: release binary built by `cargo build --release --bin aush`
- Iterations: 50 after 3 warmups

| Case | Min (ms) | Median (ms) | P95 (ms) |
| --- | ---: | ---: | ---: |
| `aush --version` | 0.64 | 0.73 | 1.03 |
| `aush -c /usr/bin/true` | 1.23 | 1.40 | 1.86 |

Absolute numbers are machine-specific. Use the same environment when comparing against this baseline; the regression threshold in `docs/plan.md` is 10% for startup and simple command latency unless explained. Startup-to-prompt, pipelines, completion, and large-output cases are added as those surfaces are implemented in later phases.
