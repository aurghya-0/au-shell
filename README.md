# au-shell

A Unix shell written in Rust. Scope, language contract, architecture, and delivery phases are in [docs/plan.md](docs/plan.md).

**Status:** Phase 1 implementation is in progress. The CLI and execution engine are not complete yet.

## Development

Requires stable Rust (edition 2024).

```text
cargo build
cargo test
cargo run -- ...
```

The installed binary is `au` (`target/debug/au` or `target/release/au`).

Before submitting changes, run the checks in `.github/workflows/ci.yml`:

```text
cargo fmt -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```
