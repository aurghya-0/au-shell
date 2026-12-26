//! Fallback interactive loop used by the Phase 1 vertical slice.

use std::io::{self, BufRead, Write};

use crate::diag::Source;
use crate::eval::{self, ProgramOutcome};
use crate::exit;
use crate::syntax::parse_program;
use crate::sys::io_error_message;

/// Runs a line-oriented interactive loop with a fixed prompt until `exit` or EOF.
pub(crate) fn run_fallback() -> u8 {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut last_status = exit::SUCCESS;

    loop {
        if let Err(error) = write_prompt() {
            eprintln!("aush: prompt: {}", io_error_message(&error));
            return exit::GENERAL;
        }

        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return last_status,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                eprintln!("aush: read: {}", io_error_message(&error));
                return exit::GENERAL;
            }
        }

        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }

        let source = Source::new("<stdin>", line);
        match parse_program(source.bytes()) {
            Err(diagnostic) => {
                eprintln!("{}", diagnostic.render(Some(&source)));
                last_status = exit::USAGE;
            }
            Ok(program) => {
                if program.commands.is_empty() {
                    continue;
                }
                match eval::execute_program(program, last_status) {
                    ProgramOutcome::Status(status) => last_status = status,
                    ProgramOutcome::Exit(status) => return status,
                }
            }
        }
    }
}

fn write_prompt() -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    stderr.write_all(b"aush> ")?;
    stderr.flush()
}
