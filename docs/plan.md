# aush engineering plan

**Status:** Draft v0.1 · 2026-12-26  
**Owner:** project maintainer  
**Scope:** first release (`v0.1`) and the architecture that gets us there.

## Assumptions

- Target: a Unix terminal shell; Linux is primary, macOS is supported, Windows is out of scope.
- Implementation: Rust stable (edition 2024), one binary plus a library target.
- Working name: `aush` (changing the binary name later is mechanical).
- Product: an interactive shell and scripting runtime. POSIX-shaped, not POSIX-certified, and not a bash/zsh/fish drop-in.

If one of these assumptions changes, revisit scope and packaging; the parser → evaluator → executor architecture should still hold. The assumptions to validate first are listed at the end.

## 1. Product and principles

### v0.1 outcome

`aush` is a daily-driver interactive shell on Linux and macOS that can also run its documented scripting subset for dotfiles and small automation.

Success criteria:

- Interactive use feels complete: editing, persistent history, prompts, `Ctrl-C`/`Ctrl-D`/`Ctrl-Z`, and job control.
- Interactive use improves on bash, zsh, and fish defaults: shell-owned output is cleanly formatted for the terminal, and command autocompletion is context-aware, fast, and safely quoted.
- Scripts have a reliable core: functions, control flow, expansions, redirections, pipelines, traps, and `set` options behave as specified.
- Failures are predictable: diagnostics carry source locations, user input never causes a panic, and data bytes are preserved.
- Compatibility is documented: every intentional divergence from POSIX is recorded in `docs/compatibility.md`, and tests, not documentation prose, define behavior.
- Release hygiene: tests, lints, PTY tests, stress tests, fuzz target, and benchmarks pass from a clean checkout.

### Improvements over bash, zsh, and fish

`aush` is not a drop-in compatibility clone, but its interactive layer targets two deliberate improvements over the default experience of bash, zsh, and fish:

- **Better output formatting.** Shell-owned output—diagnostics with source excerpts, completion lists, usage text, and `type`/`command`/`jobs` listings—uses one terminal formatter with aligned columns, terminal-width wrapping, and `NO_COLOR`/non-TTY fallbacks. External command stdout and stderr remain byte-transparent and are never reformatted.
- **Command autocompletion.** Completion is context-aware and fast, covers commands (builtins, functions, and PATH executables labeled by kind, with descriptions where available), files, directories, and variables, ranks exact matches first, and inserts correctly quoted/escaped candidates. Completion never executes shell code or blocks on subprocess work.

### Principles

1. **Text is the ABI.** Pipes, files, environment variables, and arguments are byte strings. No object pipelines in the core.
2. **Static shell syntax.** Source is parsed once. Expansions produce fields, arguments, and redirections; they never become syntax. New syntax enters only by loading a source file (or an explicit `eval` if one is ever added).
3. **Bytes in, bytes out.** Paths, arguments, and environment values use `OsString`/byte vectors. UTF-8 is for source readability and diagnostics, never a required encoding for user data.
4. **One engine.** Interactive input, `-c`, scripts, sourced files, and command substitution all use the same parser and evaluator. Only the input loop and terminal layer differ.
5. **Single-threaded core.** No async runtime. A single event loop with `poll` and a signal self-pipe handles input, child status, and job control.
6. **Boring dependencies.** Mature line editing and Unix syscall crates; no parser generator, async runtime, or custom line editor in `v0.1`.
7. **Small compatibility surface.** Implement the listed subset completely and document the rest. Half-supported shell features are worse than explicit gaps.
8. **Interactive quality is a feature.** Output formatting and command completion are judged against bash, zsh, and fish defaults, while command data stays byte-transparent and completion never executes code.

### Non-goals for v0.1

- POSIX certification, bash/zsh compatibility, or scripts running unchanged across shells.
- Structured-data pipelines, plugins, a package manager, remote shells, or a full-screen TUI. Rich formatting applies to shell-owned UI only; external command output stays byte-transparent.
- Windows support, login profiles, or system-wide configuration.

## 2. User-facing contract

### Invocation modes

| Invocation | Behavior |
| --- | --- |
| `aush` | Interactive when standard input and standard error are TTYs; otherwise reads commands from standard input non-interactively. |
| `aush -c STRING [name [args...]]` | Runs one command string. `$0` is `name` if given, otherwise `aush`. |
| `aush FILE [args...]` | Runs a script file. `$0` is `FILE`. Never reads interactive config. |
| `aush -s [args...]` | Reads commands from standard input; `-i` makes it interactive. |
| `aush -i` | Forces interactive semantics for the chosen input. |
| `aush --no-config` | Skips the interactive rc file. |
| `aush --` | Ends option parsing; the next argument is a file or command operand. |

Interactive shells read `${XDG_CONFIG_HOME:-$HOME/.config}/aush/rc.aush` once at startup. A missing file is fine. Errors in the rc file are reported; the shell still starts. No global `/etc` profile or login-specific startup file in `v0.1`. Configuration uses the shell language itself, so there is no second config format to specify or validate.

History lives at `${XDG_STATE_HOME:-$HOME/.local/state}/aush/history`, is created lazily with mode `0600`, and receives accepted interactive commands. `PS1` and `PS2` support a small documented set of deterministic escapes (user, host, cwd, exit status). Prompts do not run command substitution in `v0.1`; a prompt must not be able to hang, spawn processes, or mutate shell state.

### Interactive behavior

- Emacs-style editing through the line-editor adapter; context-aware autocompletion covers commands (builtins, functions, and PATH executables labeled by kind), files, directories, and variables, inserts properly quoted/escaped candidates, and never executes shell code.
- Shell-owned output (diagnostics, completion lists, usage, and `type`/`command`/`jobs` listings) uses one terminal-aware formatter: aligned columns, width-aware wrapping, and `NO_COLOR`/non-TTY fallbacks. Command stdout and stderr are never reformatted.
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
| Fuzzing | Arbitrary bytes never panic or hang the lexer/parser/arithmetic parser | `cargo-fuzz` targets from Phase 1; scheduled runs with a corpus seeded from `tests/` |
| Benchmarks | Startup and interactive path do not regress | Startup-to-prompt, `-c true`, simple pipeline, completion, and large-output capture; baseline captured in Phase 1 |

PTY acceptance scenarios must include: multiline `PS2` input, command autocompletion for builtins/functions/PATH with candidate kinds/descriptions, completion inserting quoted paths, completion/output formatting under narrow terminal widths and `NO_COLOR`, history across sessions, `Ctrl-C` during input and during a foreground job, `Ctrl-D` at an empty prompt, `Ctrl-Z` then `bg`/`fg`, `jobs` state changes, `wait`, stopping a pipeline as one job, and terminal state verification after every test. Tests control `HOME`, `XDG_*`, `PATH`, `TMPDIR`, and locale so developer configuration cannot affect results.

### CI and release gates

Required on Linux and macOS for every change:

```text
cargo fmt -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

A `v0.1` release additionally requires:

- Every phase exit criterion below is met on both supported platforms.
- The PTY suite and stress suite pass; the parser fuzz target has run clean for the agreed pre-release window.
- `docs/compatibility.md` matches implemented behavior; deferred features are listed.
- Benchmarks show no unexplained regression beyond 10% from the Phase 1 baseline for startup or simple command latency.
- No open data-loss, wrong-command-execution, terminal-corruption, deadlock, or fd-leak bugs.
- Release binaries are built from a tagged commit with checksums and smoke-tested from a clean install.

## 6. Phases and subphases

No calendar estimates are given. The work is divided into six phases, each with four independently verifiable subphases (a small phase may be reduced to two). Every subphase is complete only when its tests or artifacts are committed and green, and each phase is gated by observable behavior.

### Phase 1 — Foundation and vertical slice

1. **1.1 — Repository and quality gates.** Cargo package with library/binary split, CI on Linux and macOS, formatting/lint/test gates, and documentation wiring.
2. **1.2 — CLI and diagnostics.** Argument parsing, invocation modes, exit-status mapping, diagnostic rendering with source spans, and interactive/non-interactive selection.
3. **1.3 — Unix process layer.** `src/sys` fork/exec, process groups, `O_CLOEXEC` exec-error reporting, signal self-pipe and wait primitives, and safe temporary-file helper.
4. **1.4 — Vertical slice and test scaffolding.** Minimal lexer/parser for simple commands and literal arguments, fallback interactive prompt, black-box CLI harness, PTY harness stub, benchmark baseline, and fuzz-target skeleton.

**Exit:** `aush -c` runs external commands with correct `0`/`126`/`127`/signal statuses; `aush FILE` works; missing and non-executable commands report the right errors; the PTY harness starts the shell, sees a prompt, and runs `exit`; CI and benchmarks are green.

### Phase 2 — Parser and core execution

1. **2.1 — Lexer, AST, and completeness.** Byte-span lexer for quoting, escapes, comments, and line continuation; typed AST; parser returns `Complete`, `Incomplete`, or `Error`; parse-before-execute contract and nesting limits.
2. **2.2 — Core grammar and redirections.** Simple commands, assignments, pipelines, lists, background and negation, grouping, subshells, redirection syntax and ordered application, and here-doc parsing including quoted delimiters.
3. **2.3 — Evaluator and process execution.** `CommandPlan` construction, byte-preserving argv/env, fork/exec with redirections, pipeline stages in child process groups, background jobs, `$!`, `wait`, `exec`, and accurate `126`/`127`/signal reporting.
4. **2.4 — Base state and builtins.** Assignment/export/unset, `cd`/`pwd`, `echo`, `printf`, `true`, `false`, `command`, `type`, and `exit`; literal redirection and status behavior.

**Exit:** literal commands, lists, pipelines, subshells, grouping, background execution, and ordered redirections match conformance cases; here-doc payloads larger than a pipe buffer do not deadlock; parse-before-execute and byte preservation are tested.

### Phase 3 — Expansion and data semantics

1. **3.1 — Quotedness model and basic expansion.** Segmented fields with quoted/unquoted provenance, quote removal, tilde expansion, `$x`/`${x}`, positional parameters, and special parameters (`$?`, `$$`, `$#`, `$@`, `$*`).
2. **3.2 — Parameter and arithmetic expansion.** Defaults, alternates, errors, length, and trim operators (`:-`, `:=`, `:?`, `:+`, `#`, `##`, `%`, `%%`, `${#x}`); read-only integer arithmetic `$((...))` with bounded nesting.
3. **3.3 — Command substitution.** `$(...)` parsed to AST at parse time, subshell evaluation, trailing-newline trimming, nested substitutions, concurrent pipe draining, and status propagation into expansion context.
4. **3.4 — Field splitting, pathname expansion, and byte stress.** IFS splitting only on unquoted expansion output; `*`, `?`, and `[...]` dotfile/no-match rules; non-UTF-8 argv/env/path tests; large-output stress and the expansion conformance matrix.

**Exit:** expansion ordering and quotedness match the conformance matrix; expanded text is never parsed as syntax; bytes survive non-UTF-8 data; large command substitutions and here-docs do not deadlock.

### Phase 4 — Scripting and shell state

1. **4.1 — Functions and parameters.** `name() { ...; }`, call frames, dynamically scoped `local`, positional parameters for scripts and functions, and `shift`.
2. **4.2 — Control flow and tests.** `if`/`elif`/`else`/`fi`, `for`, `while`/`until`, `case`, `break`/`continue`/`return`, `test`/`[`, and status propagation through compound commands.
3. **4.3 — Script integration and options.** `source`/`.` semantics, `read`, `set` flags and `pipefail`, the `set -e` conformance matrix, and the execution path later used for interactive rc files.
4. **4.4 — Traps and scripting verification.** Trap state and `EXIT`/`HUP`/`INT`/`QUIT`/`TERM` handling between commands; script exit policy; scripting conformance suite and representative scripts (dotfile bootstrap, argument handling with `case`, loop-based file processing, `trap ... EXIT` cleanup).

**Exit:** every scripting row in the language-scope table has conformance coverage; representative scripts pass; no known semantic gaps remain inside the committed scope.

### Phase 5 — Interactive shell and job control

1. **5.1 — REPL and prompts.** Interactive input loop, `PS1`/`PS2` escape rendering, rc-file loading and `--no-config`, and interactive error-continuation policy.
2. **5.2 — Line editing, command autocompletion, and history.** Line-editor adapter, multiline `PS2` flow, context-aware command autocompletion (builtins/functions/PATH with candidate kind and descriptions where available), completion for files/directories/variables with correct quoting, formatted completion lists, and lazy `0600` history persistence.
3. **5.3 — Job control.** Job model and state machine, process groups, terminal ownership, `jobs`/`fg`/`bg`/`wait`, `Ctrl-C`/`Ctrl-Z`/`Ctrl-D`, exit-with-jobs policy, and terminal restoration guard.
4. **5.4 — PTY and terminal verification.** PTY suite for interactive scenarios, command autocompletion and formatted-output cases (quoting, descriptions, narrow width, `NO_COLOR`), pipelines stopped and resumed as single jobs, signal/interrupt behavior, repeated fd/process leak checks, and manual smoke on each platform.

**Exit:** PTY scenarios pass; command autocompletion inserts quoted candidates for commands/files and output formatting honors terminal width, `NO_COLOR`, and non-TTY fallbacks; a stopped foreground pipeline resumes in foreground or background without terminal loss; repeated interrupt/exit loops leak no processes or descriptors; terminal modes are restored after normal exit, errors, and handled signals.

### Phase 6 — Hardening and `v0.1` release

1. **6.1 — Stress, fuzz, and performance pass.** Final stress and edge tests, scheduled parser fuzz run, benchmark comparison against the Phase 1 baseline, and fixes limited to committed scope.
2. **6.2 — Documentation and compatibility ledger.** README, command and language reference, `docs/compatibility.md`, build/install instructions, and release checklist.
3. **6.3 — Release artifacts.** Reproducible builds from the release commit, checksums, and clean-machine install smoke tests on Linux and macOS.
4. **6.4 — Release gate and publication.** Verify all phase exits and release gates, obtain explicit user authorization for git push and release publication, then tag and publish `v0.1`.

**Exit:** all release gates in section 5 pass.

### Candidate work after `v0.1`

Aliases, programmable completion, vi editing mode, `eval`, arrays, `<<<`/`&>`, backticks, process substitution, login profiles, `getopts`, and richer prompt configuration. Each needs its own semantic contract and tests; none is implied by the `v0.1` architecture.

## 7. Risks

| Risk | Why it matters | Mitigation |
| --- | --- | --- |
| Compatibility scope creep | "Just like bash" expands forever and delays a usable shell | Fixed language table, explicit non-goals, compatibility ledger, cut or defer rather than half-implement |
| Expansion semantics bugs | Splitting and globbing quotedness is the most error-prone shell area | Segment-level quotedness model, conformance matrix, targeted fuzz/property cases |
| Job-control races and terminal corruption | Hard to fix later if process groups are bolted on | Process-group support in Phase 1, single-threaded event loop, PTY tests, terminal guard, manual real-terminal checks |
| Pipe and here-doc deadlocks | Large payloads freeze scripts and tests | No write-before-drain paths, unlinked temp files for here-docs, >pipe-buffer stress tests |
| Platform drift between Linux and macOS | Syscall and terminal behavior differ in small, late-discovered ways | Narrow `src/sys` surface, CI on both platforms, avoid Linux-only primitives on required paths |
| Performance regressions | Shell startup and completion latency are visible on every command | Phase 1 benchmarks, lazy PATH/history/completion work, no allocation inside child exec path, regression gate |
| Unsafe/syscall bugs | Memory corruption or signal-handler misuse can lose data | Deny unsafe outside audited wrappers, async-signal-safe handlers, no work between fork and exec, review checklist |
| User expectations from other shells | Missing aliases/eval/features can read as bugs rather than scope | Explicit docs and clear diagnostics for unsupported syntax; defer deliberately |

## 8. Assumptions to validate at kickoff

These do not block starting Phase 1; they change scope if the defaults are wrong:

- Working name and binary name: `aush`.
- Supported OS baselines and release artifact formats for Linux and macOS.
- Compatibility ambition: POSIX-shaped subset is sufficient, versus a requirement to run existing POSIX/bash scripts unchanged.
- Whether `set -e` must be in `v0.1`; it is included by default, and is the first scripting feature to re-scope if the surface must shrink.
- Whether login-shell startup (`-l`, `/etc/profile`-style files) is needed for `v0.1`; currently deferred in favor of one interactive rc file.
