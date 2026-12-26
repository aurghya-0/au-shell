//! Core library for the `au` shell.

pub mod cli;
pub mod diag;
pub mod exit;

mod sys;

use std::ffi::OsString;
use std::io::{self, IsTerminal};

/// Version of the `au` package.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Runs the shell CLI with arguments after the program name.
pub fn run<I>(args: I) -> u8
where
    I: IntoIterator<Item = OsString>,
{
    let tty = cli::TtyState {
        stdin: io::stdin().is_terminal(),
        stderr: io::stderr().is_terminal(),
    };
    match cli::parse_args(args, tty) {
        Ok(cli::Action::Help) => {
            print!("{}", cli::HELP_TEXT);
            exit::SUCCESS
        }
        Ok(cli::Action::Version) => {
            println!("{}", cli::version_text());
            exit::SUCCESS
        }
        Ok(cli::Action::Run(_invocation)) => {
            eprintln!("au: command execution is not available yet");
            exit::GENERAL
        }
        Err(error) => {
            eprintln!("{}", error.render());
            exit::USAGE
        }
    }
}
