# aush

A Unix shell written in Rust. Scope, language contract, architecture, and delivery phases are in [docs/plan.md](docs/plan.md).

**Status:** Phase 3 expansion and data semantics are implemented. `aush` supports literal commands, quoting and comments, assignments, pipelines, `&&`/`||`/`;`/`&` lists, `!`, brace groups, subshells, ordered redirections including expanded here-documents, background jobs with `wait`, `exec`, and the base builtins (`cd`, `pwd`, `export`, `unset`, `echo`, `printf`, `true`, `false`, `exit`, `wait`, `exec`, `command`, `type`). Expansion covers tilde, `$x`/`${x}`, positional and special parameters, parameter defaults/errors/alternates/length/trim, read-only arithmetic, `$(...)` command substitution, IFS field splitting, and `*`/`?`/`[...]` pathname expansion. Functions and control flow, interactive editing/completion/history, `trap`, and job control are not implemented yet.

## Usage

```text
aush -c 'printf "%s\n" hello | /bin/cat'
aush -c '/bin/cat <<EOF
here-document payload
EOF'
aush -c 'sleep 0.1 & wait; echo done'
aush -c 'name=world; printf "%s\n" "hello $name"'
aush -c 'printf "<%s>\n" *.txt'
aush script.aush
aush
```

Expansion follows tilde, parameter/command/arithmetic, field splitting, pathname expansion, and quote removal; expanded text is never re-parsed as shell syntax. Redirections are applied left to right per command, and pipeline stages run in isolated child shells. `aush` reads interactive input when no command or script is selected and standard input and standard error are terminals; the temporary fallback uses `aush> ` at the start of a unit and `> ` while a unit is incomplete.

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

The benchmark baseline and methodology are recorded in [`benches/README.md`](benches/README.md). Phase 3 release smoke (2026-12-27): startup median `0.79 ms`, `-c /usr/bin/true` median `1.50 ms`, within the 10% gate against the Phase 1 baseline.
