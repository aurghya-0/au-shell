//! Evaluation and execution for the Phase 1 vertical slice.

use std::ffi::OsString;
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use crate::cli::{InputSource, Invocation};
use crate::diag::Source;
use crate::exit;
use crate::interactive;
use crate::syntax::{Program, SimpleCommand, parse_program};
use crate::sys::io_error_message;
use crate::sys::process::{self, ProcessGroup};

/// Result of evaluating a parsed program.
pub(crate) enum ProgramOutcome {
    Status(u8),
    Exit(u8),
}

/// Runs a parsed CLI invocation.
pub(crate) fn run(invocation: Invocation) -> u8 {
    let Invocation {
        input, interactive, ..
    } = invocation;

    if interactive && matches!(&input, InputSource::Stdin) {
        return interactive::run_fallback();
    }

    let (name, bytes) = match input {
        InputSource::Command(command) => ("<command>".to_string(), command.into_vec()),
        InputSource::File(path) => {
            let name = path.to_string_lossy().into_owned();
            match std::fs::read(&path) {
                Ok(bytes) => (name, bytes),
                Err(error) => {
                    eprintln!("aush: {name}: {}", io_error_message(&error));
                    return exit::GENERAL;
                }
            }
        }
        InputSource::Stdin => {
            let mut bytes = Vec::new();
            if let Err(error) = io::stdin().lock().read_to_end(&mut bytes) {
                eprintln!("aush: standard input: {}", io_error_message(&error));
                return exit::GENERAL;
            }
            ("<stdin>".to_string(), bytes)
        }
    };

    run_source(name, bytes)
}

fn run_source(name: String, bytes: Vec<u8>) -> u8 {
    let source = Source::new(name, bytes);
    match parse_program(source.bytes()) {
        Err(diagnostic) => {
            eprintln!("{}", diagnostic.render(Some(&source)));
            exit::USAGE
        }
        Ok(program) => match execute_program(program, exit::SUCCESS) {
            ProgramOutcome::Status(status) | ProgramOutcome::Exit(status) => status,
        },
    }
}

/// Executes parsed commands in order, honoring `exit` and returning the last status.
pub(crate) fn execute_program(program: Program, initial_status: u8) -> ProgramOutcome {
    let mut last_status = initial_status;
    for command in program.commands {
        match execute_command(command, last_status) {
            ProgramOutcome::Status(status) => last_status = status,
            outcome @ ProgramOutcome::Exit(_) => return outcome,
        }
    }
    ProgramOutcome::Status(last_status)
}

fn execute_command(command: SimpleCommand, last_status: u8) -> ProgramOutcome {
    let mut words = command.words.into_iter();
    let Some(first) = words.next() else {
        return ProgramOutcome::Status(last_status);
    };

    let name = OsString::from_vec(first.value);
    let arguments: Vec<OsString> = words.map(|word| OsString::from_vec(word.value)).collect();

    if name.as_bytes() == b"exit" {
        return builtin_exit(&arguments, last_status);
    }

    let path = std::env::var_os("PATH");
    let program = match process::resolve_command(&name, path.as_deref()) {
        Ok(program) => program,
        Err(error) => {
            eprintln!("aush: {}", error.message());
            return ProgramOutcome::Status(error.exit_code());
        }
    };

    let mut argv = Vec::with_capacity(arguments.len() + 1);
    argv.push(name);
    argv.extend(arguments);

    let child = match process::spawn(program.as_os_str(), &argv, None, ProcessGroup::Inherit) {
        Ok(child) => child,
        Err(error) => {
            eprintln!("aush: {}", error.message());
            return ProgramOutcome::Status(error.exit_code());
        }
    };

    match child.wait() {
        Ok(status) => ProgramOutcome::Status(process::status_to_exit_code(status)),
        Err(error) => {
            eprintln!("aush: wait: {}", io_error_message(&error));
            ProgramOutcome::Status(exit::GENERAL)
        }
    }
}

fn builtin_exit(arguments: &[OsString], last_status: u8) -> ProgramOutcome {
    if arguments.is_empty() {
        return ProgramOutcome::Exit(last_status);
    }
    if arguments.len() > 1 {
        eprintln!("aush: exit: too many arguments");
        return ProgramOutcome::Status(exit::GENERAL);
    }

    let parsed = arguments[0]
        .to_str()
        .and_then(|text| text.parse::<i64>().ok());
    match parsed {
        Some(code) => ProgramOutcome::Exit(exit::truncate(code)),
        None => {
            eprintln!("aush: exit: numeric argument required");
            ProgramOutcome::Exit(exit::USAGE)
        }
    }
}
