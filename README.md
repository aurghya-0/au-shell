# aush

A Unix shell written in Rust. Scope, language contract, architecture, and delivery phases are in [docs/plan.md](docs/plan.md).

**Status:** Phase 1 vertical slice is implemented. `aush` runs simple literal commands from `-c`, a script file, standard input, or a fallback interactive prompt. Expansions, pipelines, redirections, job control, and builtins other than `exit` are not implemented yet.

## Usage

```text
aush -c '/bin/echo hello'
aush script.aush
aush
```

`aush` reads interactive input when no command or script is selected and standard input and standard error are terminals. Interactive mode uses the temporary fallback prompt `aush> ` and exits on `exit` or EOF. Unsupported unquoted control operators such as `|`, `&`, `<`, `>`, `(`, and `)` are rejected with a syntax error rather than treated as literal arguments.

## Development

Requires stable Rust (edition 2024).

```text
cargo build
cargo test
cargo run -- ...
```

The installed binary is `aush` (`target/debug/aush` or `target/release/aush`).

Before submitting changes, run the checks in `.github/workflows/ci.yml`:

```text
cargo fmt -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release --bin aush
cargo bench --bench startup
```

The benchmark baseline and methodology are recorded in [`benches/README.md`](benches/README.md).
