# au-shell engineering plan

**Status:** Draft v0.1 · 2026-12-26  
**Owner:** project maintainer  
**Scope:** first release (`v0.1`) and the architecture that gets us there.

## Assumptions

- Target: a Unix terminal shell; Linux is primary, macOS is supported, Windows is out of scope.
- Implementation: Rust stable (edition 2024), one binary plus a library target.
- Working name: `au` (changing the binary name later is mechanical).
- Product: an interactive shell and scripting runtime. POSIX-shaped, not POSIX-certified, and not a bash/zsh/fish drop-in.

If one of these assumptions changes, revisit scope and packaging; the parser → evaluator → executor architecture should still hold. The assumptions to validate first are listed at the end.

## 1. Product and principles

### v0.1 outcome

`au` is a daily-driver interactive shell on Linux and macOS that can also run its documented scripting subset for dotfiles and small automation.

Success criteria:

- Interactive use feels complete: editing, completion, persistent history, prompts, `Ctrl-C`/`Ctrl-D`/`Ctrl-Z`, and job control.
- Scripts have a reliable core: functions, control flow, expansions, redirections, pipelines, traps, and `set` options behave as specified.
- Failures are predictable: diagnostics carry source locations, user input never causes a panic, and data bytes are preserved.
- Compatibility is documented: every intentional divergence from POSIX is recorded in `docs/compatibility.md`, and tests, not documentation prose, define behavior.
- Release hygiene: tests, lints, PTY tests, stress tests, fuzz target, and benchmarks pass from a clean checkout.

### Principles

1. **Text is the ABI.** Pipes, files, environment variables, and arguments are byte strings. No object pipelines in the core.
2. **Static shell syntax.** Source is parsed once. Expansions produce fields, arguments, and redirections; they never become syntax. New syntax enters only by loading a source file (or an explicit `eval` if one is ever added).
3. **Bytes in, bytes out.** Paths, arguments, and environment values use `OsString`/byte vectors. UTF-8 is for source readability and diagnostics, never a required encoding for user data.
4. **One engine.** Interactive input, `-c`, scripts, sourced files, and command substitution all use the same parser and evaluator. Only the input loop and terminal layer differ.
5. **Single-threaded core.** No async runtime. A single event loop with `poll` and a signal self-pipe handles input, child status, and job control.
6. **Boring dependencies.** Mature line editing and Unix syscall crates; no parser generator, async runtime, or custom line editor in `v0.1`.
7. **Small compatibility surface.** Implement the listed subset completely and document the rest. Half-supported shell features are worse than explicit gaps.

### Non-goals for v0.1

- POSIX certification, bash/zsh compatibility, or scripts running unchanged across shells.
- Structured-data pipelines, plugins, a package manager, remote shells, or a full-screen TUI.
- Windows support, login profiles, or system-wide configuration.

## 2. User-facing contract

### Invocation modes

| Invocation | Behavior |
| --- | --- |
| `au` | Interactive when standard input and standard error are TTYs; otherwise reads commands from standard input non-interactively. |
| `au -c STRING [name [args...]]` | Runs one command string. `$0` is `name` if given, otherwise `au`. |
| `au FILE [args...]` | Runs a script file. `$0` is `FILE`. Never reads interactive config. |
| `au -s [args...]` | Reads commands from standard input; `-i` makes it interactive. |
| `au -i` | Forces interactive semantics for the chosen input. |
| `au --no-config` | Skips the interactive rc file. |
| `au --` | Ends option parsing; the next argument is a file or command operand. |

Interactive shells read `${XDG_CONFIG_HOME:-$HOME/.config}/au/rc.au` once at startup. A missing file is fine. Errors in the rc file are reported; the shell still starts. No global `/etc` profile or login-specific startup file in `v0.1`. Configuration uses the shell language itself, so there is no second config format to specify or validate.

History lives at `${XDG_STATE_HOME:-$HOME/.local/state}/au/history`, is created lazily with mode `0600`, and receives accepted interactive commands. `PS1` and `PS2` support a small documented set of deterministic escapes (user, host, cwd, exit status). Prompts do not run command substitution in `v0.1`; a prompt must not be able to hang, spawn processes, or mutate shell state.

### Interactive behavior

- Emacs-style editing through the line-editor adapter; completion covers commands, builtins, functions, PATH executables, files, directories, and variables. Completion never executes shell code.
- Incomplete input changes the prompt to `PS2` and keeps reading. `Ctrl-C` abandons the current input or interrupts the foreground job. `Ctrl-D` sends EOF when the line is empty. `Ctrl-Z` stops the foreground job under job control.
- `jobs`, `fg`, `bg`, `wait`, `&`, and `$!` operate on pipelines as jobs.
- Diagnostics go to standard error with `file:line:column` and a source excerpt where available. An interactive error never exits the shell or clears its state.

### Exit statuses

`0` is success. General command failure is `1`. Usage and syntax errors exit `2`. A command that exists but cannot be executed is `126`; a command that cannot be found is `127`. A process killed by signal `N` has status `128+N`. The `exit` builtin truncates its operand to the low eight bits.

### Compatibility policy

The POSIX shell specification is the semantic reference for the subset in this plan. The project's conformance tests are the source of truth. When POSIX is ambiguous, implementation-defined, or a poor fit, choose one behavior, test it, and record it in `docs/compatibility.md`. Differential tests against `dash` or another host shell are useful only for POSIX-defined cases; host shells are never the oracle for extensions or intentional divergences.

## 3. Language scope for v0.1

| Area | In `v0.1` | Deferred |
| --- | --- | --- |
| Syntax | Simple commands, assignments, pipelines `\|`, lists `&&`, `\|\|`, `;`, background `&`, negation `!`, grouping `{ ...; }`, subshells `( ... )`, functions `name() { ...; }`, `if`/`elif`/`else`/`fi`, `for`, `while`, `until`, `case`, `break`, `continue`, `return`, `exit` | `function` keyword, C-style `for`, `select`, coprocesses, process substitution |
| Words and quoting | Unquoted, `'...'`, `"..."`, backslash escapes, `#` comments, backslash-newline continuation, `$x`, `${x}`, positional and special parameters, `$@`, `$*` | Backticks (use `$(...)`), `$'...'` ANSI-C quoting, brace expansion |
| Expansions | Tilde `~` and `~user`; parameter defaults/alternates/errors/length/trim (`:-`, `:=`, `:?`, `:+`, `#`, `##`, `%`, `%%`, `${#x}`); command substitution `$(...)`; read-only integer arithmetic `$((...))`; field splitting on unquoted results; pathname expansion `*`, `?`, `[...]`; quote removal | Arrays, indirection, substring slicing, `${x/a/b}`, arithmetic assignments and `((...))`, dynamic evaluation |
| Redirections | `<`, `>`, `>>`, `>\|`, `<>`, `<&`, `>&`, `n>&-`, `<<`, `<<-`; strictly ordered application | Here-strings `<<<`, `&>`, `{fd}>`, named-fd syntax |
| Builtins | `cd`, `pwd`, `export`, `unset`, `set`, `shift`, `local`, `read`, `source`/`.`, `exit`, `return`, `break`, `continue`, `exec`, `wait`, `jobs`, `fg`, `bg`, `trap`, `command`, `type`, `echo`, `printf`, `test`/`[`, `true`, `false` | `alias`/`unalias`, `eval`, `getopts`, `readonly`, `hash`, `ulimit`, `disown`, `pushd`/`popd` |
| Options and traps | `set -e`, `-u`, `-x`, `-f`, `-C`, `-o pipefail`; traps for `EXIT`, `HUP`, `INT`, `QUIT`, `TERM`, and names/numbers of other catchable signals | Option arrays, `DEBUG`/`RETURN`/`ERR` traps, full shell-option compatibility |

`set -e` is included, but its defined contexts (conditions, pipelines, functions, subshells, substitutions) get their own conformance matrix before release. `trap` handlers run between commands, never inside the signal handler; `EXIT` runs on normal shell exit.

### Semantic invariants

1. **Parse before execute.** A complete input unit is parsed in full before any of it executes. The parser reports `Complete`, `Incomplete`, or `Error`. Interactive input prompts with `PS2` while incomplete; EOF during an incomplete unit is a syntax error. Scripts process units one at a time, so a later syntax error does not undo earlier commands.
2. **Expansions never re-enter the parser.** The contents of `$(...)` are parsed when the surrounding program is parsed and represented as an AST node; runtime evaluates that AST in a subshell. `eval` is absent in `v0.1`. Aliases, if added later, are parse-time lexical substitution, not runtime parsing.
3. **Quotedness is data.** Expansion produces fields as segments tagged quoted or unquoted. Field splitting and pathname expansion apply only to unquoted segments produced by expansions, never to literal quoted text. Expansion order is tilde, parameter/command/arithmetic expansion, field splitting, pathname expansion, quote removal.
4. **Redirections are ordered.** They apply left to right before command execution. A failed redirection prevents the command from running and yields a nonzero status. Each pipeline stage runs in its own process, so builtins in a pipeline do not mutate the parent shell. `{ ...; }` runs in the current shell; `( ... )` runs in a child.
5. **Statuses are explicit.** A pipeline returns its last stage's status unless `pipefail` is set; `!` flips zero/nonzero; signal termination maps to `128+N`. Exit and return paths unwind the same scopes as normal completion.
6. **No pipe deadlocks.** The shell never writes a full pipe before arranging for its reader to be drained. Here-documents use unlinked mode-`0600` temporary files; command substitution drains its pipe while the child runs. Tests cover payloads larger than a pipe buffer.
7. **Recursion is bounded.** Parser/expansion nesting and function-call depth have limits that produce diagnostics instead of stack exhaustion. Output sizes are not artificially capped.
8. **Scopes are predictable.** External environment contains only exported shell variables plus per-command overrides. Function locals are dynamically scoped. Assignment-only commands update shell state; prefix assignments for external commands are temporary.

## 4. Architecture

```text
source bytes ─► lexer ─► parser ─► AST ─► evaluator/expander ─► CommandPlan ─► executor
                                      ▲          │                   │
                                      │          ├─ variables, functions, options
                                      │          └─ command substitution (subshell)
                                      └──────────── jobs, signals, terminal ownership
```

### Module layout

A single crate with a library target keeps early iteration cheap. Split into workspace crates only when compile time or ownership boundaries justify it.

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | Argument parsing, mode selection, top-level exit status. |
| `src/lib.rs` | Embedding entry points; run a command string, file, or stream. |
| `src/syntax/` | Lexer, parser, AST, source spans, completeness reporting, diagnostics. |
| `src/expand/` | Tilde, parameter, arithmetic, split, glob, and quote-removal logic; calls an evaluator-supplied substitution hook. |
| `src/eval/` | Evaluation, functions, control flow, scopes, traps, and builtin dispatch. |
| `src/builtins/` | Builtin implementations; they receive evaluated arguments and never parse shell syntax. |
| `src/state/` | Variables, exported flags, shell parameters, options, functions, logical `PWD`. |
| `src/jobs/` | Job model, process groups, wait/signal state machine, job table. |
| `src/interactive/` | REPL, prompt rendering, history, completion, line-editor adapter. |
| `src/sys/` | Audited Unix wrappers: file descriptors, fork/exec, signals, wait, TTY control, temporary files. |

Dependencies point one way: `syntax` has no OS or shell-state knowledge; `expand` gets values and substitution via an explicit context; `eval` coordinates state and expansion; `sys` sits behind the runtime. There is no broad mock-OS layer. Pure logic is unit-tested directly, and syscall-heavy behavior is tested with real processes and pseudo-terminals.

### Key implementation decisions

- **Hand-written lexer and recursive-descent parser.** Shell grammar is context-sensitive around here-documents, nested substitutions, reserved words, and assignments. A hand-written parser makes spans, good diagnostics, and interactive completeness practical. No parser generator.
- **One prebuilt `CommandPlan` per command.** The evaluator resolves argv, environment overrides, redirections, and execution placement before forking. Between fork and `execve`, the child performs only fd setup, process-group/signal setup, and the exec call; it does not allocate, format diagnostics, or run shell logic. An `O_CLOEXEC` error pipe reports `execve` failures back to the parent so `126`/`127` and messages are accurate.
- **Fork/exec through `src/sys/`, not `std::process::Command`.** Job control requires process groups, terminal ownership, signal masks, and exact descriptor control. Pipelines and redirected external commands use this layer. A simple builtin runs in the parent shell; the same builtin inside a pipeline runs in the forked stage's shell.
- **Single-threaded event loop.** Signal handlers only set atomics and write a self-pipe; the loop waits on input and signal wakeups, reaps children with `waitpid(..., WUNTRACED | WCONTINUED)`, updates the pure job state machine, and runs pending traps between commands. This avoids threaded signal and state-ordering bugs.
- **Terminal ownership is explicit.** Interactive jobs get their own process group; `fg` gives that group the terminal, and the shell reclaims it when the job stops or exits. A terminal-mode guard restores the TTY on normal returns, errors, and handled signals. PTY tests assert restoration.
- **Here-docs and substitutions avoid pipe deadlocks.** Here-docs use immediately unlinked, mode-`0600` temp files (respecting `TMPDIR` with a safe fallback). Command substitution is drained through the event loop while the child writes. No code path writes an unbounded amount to a pipe before waiting for its reader.
- **Pathname expansion is internal.** Globbing follows the shell's own dotfile and no-match rules rather than relying on host glob libraries whose edge cases differ.
- **Dependencies are narrow.** `rustix` for Unix primitives where it covers them, with `libc` wrappers behind `src/sys/` where it does not; `rustyline` behind `src/interactive/editor` for line editing; `unicode-width` only for completion display. Non-dependencies: async runtimes, parser generators, readline C bindings, and custom line editing.
- **Unsafe code is contained.** The crate denies unsafe code by default; exceptions live in reviewed `src/sys/` wrappers with stated safety invariants. User input and OS errors return `Result`; panics indicate bugs.

## 5. Testing and verification

| Layer | What it proves | Approach |
| --- | --- | --- |
| Unit | Lexer/parser spans and completeness, expansion segments and ordering, option logic, job transitions, pure builtin helpers | Direct module tests with table cases |
| Black-box CLI | Real binary behavior: stdout bytes, exit status, filesystem effects, diagnostics | Spawn the built binary in a fresh temp directory with a controlled environment; exact assertions on stdout/status, targeted assertions on stderr |
| Conformance | The documented language contract stays pinned | Script cases grouped by feature, including `set -e`, traps, globbing, redirection order, statuses, parameter expansion |
| Differential | POSIX-defined cases agree with a reference shell | Optional developer/CI job against `dash` only where POSIX defines behavior; disagreements become either a bug or a line in `docs/compatibility.md` |
| PTY integration | Interactive behavior and job control | Real pseudo-terminal at a fixed window size; prompt/output polling with deadlines, never sleeps; sends control bytes directly; kills the child process group in cleanup |
| Stress and edges | Large data and hostile inputs do not hang, corrupt, or leak | Payloads larger than a pipe buffer, deep nesting, non-UTF-8 paths and environments, closed descriptors, `EPIPE`, permission failures, unset/empty `PATH`, redirection failures, `E2BIG`, repeated pipelines checking fd/process cleanup |
| Fuzzing | Arbitrary bytes never panic or hang the lexer/parser/arithmetic parser | `cargo-fuzz` targets from M0; scheduled runs with a corpus seeded from `tests/` |
| Benchmarks | Startup and interactive path do not regress | Startup-to-prompt, `-c true`, simple pipeline, completion, and large-output capture; baseline captured in M0 |

PTY acceptance scenarios must include: multiline `PS2` input, completion inserting quoted paths, history across sessions, `Ctrl-C` during input and during a foreground job, `Ctrl-D` at an empty prompt, `Ctrl-Z` then `bg`/`fg`, `jobs` state changes, `wait`, stopping a pipeline as one job, and terminal state verification after every test. Tests control `HOME`, `XDG_*`, `PATH`, `TMPDIR`, and locale so developer configuration cannot affect results.

### CI and release gates

Required on Linux and macOS for every change:

```text
cargo fmt -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

A `v0.1` release additionally requires:

- Every milestone exit criterion below is met on both supported platforms.
- The PTY suite and stress suite pass; the parser fuzz target has run clean for the agreed pre-release window.
- `docs/compatibility.md` matches implemented behavior; deferred features are listed.
- Benchmarks show no unexplained regression beyond 10% from the M0 baseline for startup or simple command latency.
- No open data-loss, wrong-command-execution, terminal-corruption, deadlock, or fd-leak bugs.
- Release binaries are built from a tagged commit with checksums and smoke-tested from a clean install.

## 6. Milestones

No calendar estimates are given; each milestone is gated by observable behavior.

### M0 — Foundation and vertical slice

- Cargo project, library/binary split, CI on Linux and macOS, formatting/lint/test gates.
- CLI modes and exit-status mapping; minimal lexer/parser for simple commands, quoting, and basic arguments.
- `src/sys` fork/exec path with process-group support, `O_CLOEXEC` exec-error reporting, and signal-safe self-pipe groundwork.
- Diagnostics with source spans; initial test harnesses (black-box CLI, PTY harness stub), benchmark baseline, and fuzz target skeleton.
- A simple interactive prompt that can run one external command line.

**Exit:** `au -c` runs external commands with correct `0`/`126`/`127`/signal statuses; `au FILE` works; missing and non-executable commands report the right errors; PTY harness can start the shell, see a prompt, and run `exit`; CI and benchmarks are green.

### M1 — Core language and execution

- `v0.1` grammar for simple commands, assignments, pipelines, lists, background `&`, grouping, subshells, and redirections including here-docs.
- Expansion engine: quoting, variables, special/positional parameters, tilde, command substitution, read-only arithmetic, IFS splitting, pathname expansion, quote removal.
- Shell state and stateful builtins: variables/export, `cd`/`pwd`, `set`, `shift`, `source`, `exit`, `return`, `wait`, `command`, `type`, `echo`, `printf`, `test`/`[`.
- Core invariant tests: expanded text is never parsed as syntax; bytes survive non-UTF-8 paths/arguments; redirection order; large here-doc and command-substitution payloads do not deadlock.

**Exit:** non-interactive scripts using the core language run end to end; pipelines and redirections match the conformance cases; background pid/status and `wait` work; startup and simple-command benchmarks are stable enough to track.

### M2 — Scripting

- Functions, `local`, control flow, `case`, subshell/group behavior, positional parameters, `read`, traps, and `set` options including the `set -e` matrix.
- `source`/`.` semantics and rc-file execution path.
- Conformance suite covering expansion edge cases, glob dotfile/no-match rules, statuses, trap timing, and function scope.
- Representative scripts: dotfile bootstrap, argument handling with `case`, loop-based file processing, and a script using `trap ... EXIT` for cleanup.

**Exit:** every feature in the language-scope table's scripting rows has conformance coverage; representative scripts pass; no known semantic gaps inside the committed scope.

### M3 — Interactive shell and job control

- Line-editor adapter, prompt rendering with `PS1`/`PS2`, completion, persistent history, rc loading, and `--no-config`.
- Full job table and state machine: process groups, terminal ownership, `jobs`, `fg`, `bg`, `wait`, `Ctrl-C`/`Ctrl-Z`/`Ctrl-D`, exit-with-jobs policy, terminal restoration guard.
- PTY test suite for interactive scenarios, including pipelines stopped and resumed as single jobs and signal/interrupt behavior.
- Manual smoke checklist run in a real terminal on each platform.

**Exit:** PTY scenarios pass; a stopped foreground pipeline can be resumed in foreground or background without terminal loss; repeated interrupt/exit loops leak no processes or descriptors; terminal modes are restored after normal exit, errors, and handled signals.

### M4 — Hardening and `v0.1` release

- Fix issues found by stress/fuzz/manual testing within the committed scope; reject new features unless the scope is explicitly revised.
- Documentation: README, command and language reference, compatibility ledger, build/install instructions, release checklist.
- Reproducible release builds, checksums, clean-machine install smoke test, final fuzz and benchmark runs.
- Tag and publish `v0.1`.

**Exit:** all release gates in section 5 pass.

### Candidate work after `v0.1`

Aliases, programmable completion, vi editing mode, `eval`, arrays, `<<<`/`&>`, backticks, process substitution, login profiles, `getopts`, and richer prompt configuration. Each needs its own semantic contract and tests; none is implied by the `v0.1` architecture.

## 7. Risks

| Risk | Why it matters | Mitigation |
| --- | --- | --- |
| Compatibility scope creep | "Just like bash" expands forever and delays a usable shell | Fixed language table, explicit non-goals, compatibility ledger, cut or defer rather than half-implement |
| Expansion semantics bugs | Splitting and globbing quotedness is the most error-prone shell area | Segment-level quotedness model, conformance matrix, targeted fuzz/property cases |
| Job-control races and terminal corruption | Hard to fix later if process groups are bolted on | Process-group support in M0, single-threaded event loop, PTY tests, terminal guard, manual real-terminal checks |
| Pipe and here-doc deadlocks | Large payloads freeze scripts and tests | No write-before-drain paths, unlinked temp files for here-docs, >pipe-buffer stress tests |
| Platform drift between Linux and macOS | Syscall and terminal behavior differ in small, late-discovered ways | Narrow `src/sys` surface, CI on both platforms, avoid Linux-only primitives on required paths |
| Performance regressions | Shell startup and completion latency are visible on every command | M0 benchmarks, lazy PATH/history/completion work, no allocation inside child exec path, regression gate |
| Unsafe/syscall bugs | Memory corruption or signal-handler misuse can lose data | Deny unsafe outside audited wrappers, async-signal-safe handlers, no work between fork and exec, review checklist |
| User expectations from other shells | Missing aliases/eval/features can read as bugs rather than scope | Explicit docs and clear diagnostics for unsupported syntax; defer deliberately |

## 8. Assumptions to validate at kickoff

These do not block starting M0; they change scope if the defaults are wrong:

- Working name and binary name: `au`.
- Supported OS baselines and release artifact formats for Linux and macOS.
- Compatibility ambition: POSIX-shaped subset is sufficient, versus a requirement to run existing POSIX/bash scripts unchanged.
- Whether `set -e` must be in `v0.1`; it is included by default, and is the first scripting feature to re-scope if the surface must shrink.
- Whether login-shell startup (`-l`, `/etc/profile`-style files) is needed for `v0.1`; currently deferred in favor of one interactive rc file.
