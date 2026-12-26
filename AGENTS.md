# AGENTS.md

Instructions for coding agents working in this repository.

## Project context

- `au-shell` is a Unix shell written in Rust. Product scope, language surface, architecture, and phases/subphases are in `docs/plan.md`.
- Implementation lives under `src/` and `tests/`. Inspect the repository before assuming a feature or command exists; do not invent modules or test results.
- Implement `v0.1` scope unless the user explicitly changes it. If a change alters scope, architecture, phase/subphase completion, update `docs/plan.md`; record user-visible compatibility differences in `docs/compatibility.md` once that file exists.
- Read the relevant sections of `docs/plan.md` before making non-trivial changes. Preserve its semantic invariants: bytes are preserved end to end, expanded text is never parsed as syntax, redirections apply in order, input units are parsed before execution, pipes cannot deadlock, and recursion is bounded.

## Git workflow

- **Commit after each completed unit of work** (feature, fix, refactor, or docs change) before reporting back. Do not leave finished work uncommitted.
- Keep each commit focused on one unit. Split unrelated changes into separate commits.
- Stage and commit only files you intentionally changed for that unit. Never sweep in unrelated or pre-existing user changes.
- Do not commit failing, incomplete, or temporary work unless the user explicitly asks for a WIP commit.
- Use an imperative commit subject of at most 72 characters. Put the why and non-obvious tradeoffs in the body.
- Leave the working tree clean when finished, apart from changes the user already had.

## Push rule

- **Never push unless the user explicitly asks to push in their current request.**
- A request to commit, finish, or "ship" is not permission to push. Do not push as a follow-up step.
- Do not add remotes, force-push, amend or rewrite published history, or delete branches without explicit instruction.
- If the user explicitly asks to commit and push, commit first, then push normally.

## Verification

- Before committing code, run the cheapest checks that cover the change and any edge case the request names. Inspect `Cargo.toml` and CI config for the current canonical commands once they exist.
- The current repository gates are:
  - `cargo fmt -- --check`
  - `cargo clippy --all-targets --all-features -- -D warnings`
  - `cargo test`
  - `cargo build --release --bin au && cargo bench --bench startup` (benchmark smoke; skip for documentation-only changes)
- Add or update tests for behavior changes. Terminal, job-control, and interactive changes additionally require PTY or documented manual verification as described in `docs/plan.md`; never report a check as passed unless it was actually run.
- Documentation-only changes do not require running the Rust test suite.
