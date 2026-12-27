//! Fallback interactive loop used by the Phase 1/2 runtime.

use std::io::{self, BufRead, Write};

use crate::diag::Source;
use crate::eval::{ProgramOutcome, Shell};
use crate::exit;
use crate::syntax::{self, ParseResult};
use crate::sys::fd::write_all as write_fd;
use crate::sys::io_error_message;

/// Runs a line-oriented interactive loop until `exit` or EOF.
pub(crate) fn run_fallback(
    _interactive: bool,
    shell_name: Vec<u8>,
    positional: Vec<Vec<u8>>,
) -> u8 {
    let mut shell = Shell::new(true, shell_name, positional);
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut buffer = Vec::new();

    loop {
        let prompt: &[u8] = if buffer.is_empty() { b"aush> " } else { b"> " };
        if let Err(error) = write_fd(libc::STDERR_FILENO, prompt) {
            eprintln!("aush: prompt: {}", io_error_message(&error));
            return exit::GENERAL;
        }

        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => {
                if buffer.is_empty() {
                    return shell.current_status();
                }
                let source = Source::new("<stdin>", buffer);
                match syntax::parse(source.bytes()) {
                    ParseResult::Complete(program) => {
                        let initial = shell.current_status();
                        return match shell.execute_program(&program, initial) {
                            ProgramOutcome::Status(status) | ProgramOutcome::Exit(status) => status,
                        };
                    }
                    ParseResult::Incomplete(diagnostic) | ParseResult::Error(diagnostic) => {
                        eprintln!("{}", diagnostic.render(Some(&source)));
                        return exit::USAGE;
                    }
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                eprintln!("aush: read: {}", io_error_message(&error));
                return exit::GENERAL;
            }
        }

        buffer.extend_from_slice(&line);
        let source = Source::new("<stdin>", buffer.clone());
        match syntax::parse(source.bytes()) {
            ParseResult::Complete(program) => {
                let initial = shell.current_status();
                match shell.execute_program(&program, initial) {
                    ProgramOutcome::Status(_) => {}
                    ProgramOutcome::Exit(status) => return status,
                }
                buffer.clear();
            }
            ParseResult::Incomplete(_) => {}
            ParseResult::Error(diagnostic) => {
                eprintln!("{}", diagnostic.render(Some(&source)));
                buffer.clear();
                shell.state.last_status = exit::USAGE;
            }
        }
    }
}

#[allow(dead_code)]
fn flush_stderr() -> io::Result<()> {
    io::stderr().flush()
}
