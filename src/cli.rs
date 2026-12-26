//! Command-line parsing and invocation-mode selection.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};

use crate::VERSION;

/// Standard-stream TTY state used to select interactive behavior.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TtyState {
    pub stdin: bool,
    pub stderr: bool,
}

/// Where the shell reads commands from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputSource {
    /// A command string from `-c`.
    Command(OsString),
    /// A script file operand.
    File(OsString),
    /// Standard input.
    Stdin,
}

/// Parsed shell invocation, ready for the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub input: InputSource,
    pub interactive: bool,
    pub read_config: bool,
    pub shell_name: OsString,
    pub positional: Vec<OsString>,
}

/// Result of parsing command-line arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Run(Invocation),
    Help,
    Version,
}

/// Command-line usage error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    message: String,
}

impl CliError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// Error message without the program prefix or hint.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Full multi-line message for standard error.
    pub fn render(&self) -> String {
        format!(
            "aush: {}\nTry 'aush --help' for more information.",
            self.message
        )
    }
}

/// Help text printed by `aush --help`.
pub const HELP_TEXT: &str = "\
Usage: aush [OPTIONS] [FILE [ARGS...]]
       aush [OPTIONS] -c COMMAND [NAME [ARGS...]]
       aush [OPTIONS] -s [ARGS...]

Options:
  -c COMMAND      Read commands from COMMAND
  -s              Read commands from standard input
  -i              Force interactive behavior
      --no-config Skip the interactive rc file
  -h, --help      Print this help
  -V, --version   Print version information
";

/// Parses arguments after the program name.
///
/// `tty` reports whether standard input and standard error are terminals; tests
/// supply it explicitly instead of depending on the test runner.
pub fn parse_args<I>(args: I, tty: TtyState) -> Result<Action, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = args.into_iter();
    let mut operands = Vec::new();
    let mut command: Option<OsString> = None;
    let mut force_interactive = false;
    let mut read_stdin = false;
    let mut no_config = false;
    let mut options_ended = false;

    while let Some(arg) = args.next() {
        if command.is_some() || options_ended {
            operands.push(arg);
            continue;
        }

        if arg == "--" {
            options_ended = true;
            continue;
        }
        if arg == "--help" {
            return Ok(Action::Help);
        }
        if arg == "--version" {
            return Ok(Action::Version);
        }
        if arg == "--no-config" {
            no_config = true;
            continue;
        }

        let bytes = arg.as_bytes();
        if bytes.starts_with(b"--") {
            return Err(CliError::new(format!(
                "unknown option: {}",
                arg.to_string_lossy()
            )));
        }
        if bytes.len() > 1 && bytes[0] == b'-' {
            let mut index = 1;
            while index < bytes.len() {
                match bytes[index] {
                    b'i' => force_interactive = true,
                    b's' => read_stdin = true,
                    b'h' => return Ok(Action::Help),
                    b'V' => return Ok(Action::Version),
                    b'c' => {
                        if index + 1 < bytes.len() {
                            command = Some(OsString::from_vec(bytes[index + 1..].to_vec()));
                        } else if let Some(argument) = args.next() {
                            command = Some(argument);
                        } else {
                            return Err(CliError::new("option '-c' requires a command string"));
                        }
                        break;
                    }
                    _ => {
                        return Err(CliError::new(format!(
                            "unknown option: {}",
                            arg.to_string_lossy()
                        )));
                    }
                }
                index += 1;
            }
            continue;
        }

        options_ended = true;
        operands.push(arg);
    }

    if command.is_some() && read_stdin {
        return Err(CliError::new("options '-c' and '-s' cannot be combined"));
    }

    let (input, shell_name, positional, auto_interactive) = if let Some(command) = command {
        let mut operands = operands.into_iter();
        let shell_name = operands.next().unwrap_or_else(|| OsString::from("aush"));
        (
            InputSource::Command(command),
            shell_name,
            operands.collect(),
            false,
        )
    } else if operands.is_empty() {
        (
            InputSource::Stdin,
            OsString::from("aush"),
            Vec::new(),
            !read_stdin && tty.stdin && tty.stderr,
        )
    } else if read_stdin {
        (InputSource::Stdin, OsString::from("aush"), operands, false)
    } else {
        let mut operands = operands.into_iter();
        let file = operands.next().expect("operands is non-empty");
        (
            InputSource::File(file.clone()),
            file,
            operands.collect(),
            false,
        )
    };

    let interactive = force_interactive || auto_interactive;
    Ok(Action::Run(Invocation {
        input,
        interactive,
        read_config: interactive && !no_config,
        shell_name,
        positional,
    }))
}

/// Version line printed by `aush --version`.
pub fn version_text() -> String {
    format!("aush {VERSION}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn parse(values: &[&str], tty: TtyState) -> Result<Action, CliError> {
        parse_args(args(values), tty)
    }

    fn non_tty() -> TtyState {
        TtyState::default()
    }

    fn tty() -> TtyState {
        TtyState {
            stdin: true,
            stderr: true,
        }
    }

    #[test]
    fn parses_command_with_default_and_explicit_names() {
        assert_eq!(
            parse(&["-c", "echo hi"], non_tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::Command(OsString::from("echo hi")),
                interactive: false,
                read_config: false,
                shell_name: OsString::from("aush"),
                positional: Vec::new(),
            })
        );

        assert_eq!(
            parse(&["-c", "echo hi", "mysh", "arg1", "arg2"], tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::Command(OsString::from("echo hi")),
                interactive: false,
                read_config: false,
                shell_name: OsString::from("mysh"),
                positional: args(&["arg1", "arg2"]),
            })
        );
    }

    #[test]
    fn parses_attached_and_clustered_short_options() {
        assert_eq!(
            parse(&["-icecho hi"], non_tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::Command(OsString::from("echo hi")),
                interactive: true,
                read_config: true,
                shell_name: OsString::from("aush"),
                positional: Vec::new(),
            })
        );
        assert_eq!(
            parse(&["-ic", "echo hi"], non_tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::Command(OsString::from("echo hi")),
                interactive: true,
                read_config: true,
                shell_name: OsString::from("aush"),
                positional: Vec::new(),
            })
        );
    }

    #[test]
    fn parses_script_file_and_positional_arguments() {
        assert_eq!(
            parse(&["script.aush", "one", "-c", "two"], tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::File(OsString::from("script.aush")),
                interactive: false,
                read_config: false,
                shell_name: OsString::from("script.aush"),
                positional: args(&["one", "-c", "two"]),
            })
        );
    }

    #[test]
    fn defaults_to_stdin_and_auto_selects_interactive() {
        assert_eq!(
            parse(&[], tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::Stdin,
                interactive: true,
                read_config: true,
                shell_name: OsString::from("aush"),
                positional: Vec::new(),
            })
        );
        let piped = TtyState {
            stdin: false,
            stderr: true,
        };
        let interactive = match parse(&[], piped).unwrap() {
            Action::Run(invocation) => invocation.interactive,
            other => panic!("unexpected action: {other:?}"),
        };
        assert!(!interactive);
    }

    #[test]
    fn no_config_disables_only_config_loading() {
        match parse(&["--no-config"], tty()).unwrap() {
            Action::Run(invocation) => {
                assert!(invocation.interactive);
                assert!(!invocation.read_config);
                assert_eq!(invocation.input, InputSource::Stdin);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn dash_s_reads_stdin_and_takes_positional_arguments() {
        assert_eq!(
            parse(&["-s", "one", "-i"], tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::Stdin,
                interactive: false,
                read_config: false,
                shell_name: OsString::from("aush"),
                positional: args(&["one", "-i"]),
            })
        );
        match parse(&["-is", "one"], tty()).unwrap() {
            Action::Run(invocation) => {
                assert!(invocation.interactive);
                assert!(invocation.read_config);
                assert_eq!(invocation.positional, args(&["one"]));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn double_dash_stops_option_parsing() {
        assert_eq!(
            parse(&["--", "-x"], non_tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::File(OsString::from("-x")),
                interactive: false,
                read_config: false,
                shell_name: OsString::from("-x"),
                positional: Vec::new(),
            })
        );
        match parse(&["-s", "--", "-i"], tty()).unwrap() {
            Action::Run(invocation) => {
                assert!(!invocation.interactive);
                assert_eq!(invocation.positional, args(&["-i"]));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn single_dash_is_an_operand() {
        match parse(&["-"], non_tty()).unwrap() {
            Action::Run(invocation) => {
                assert_eq!(invocation.input, InputSource::File(OsString::from("-")));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn preserves_non_utf8_arguments() {
        let file = OsString::from_vec(vec![b'f', 0xff, b'.', b'a', b'u']);
        let arg = OsString::from_vec(vec![b'a', 0x80]);
        let parsed = parse_args(vec![file.clone(), arg.clone()], TtyState::default()).unwrap();
        assert_eq!(
            parsed,
            Action::Run(Invocation {
                input: InputSource::File(file.clone()),
                interactive: false,
                read_config: false,
                shell_name: file,
                positional: vec![arg],
            })
        );
    }

    #[test]
    fn handles_help_and_version() {
        assert_eq!(parse(&["--help"], non_tty()).unwrap(), Action::Help);
        assert_eq!(parse(&["-h"], non_tty()).unwrap(), Action::Help);
        assert_eq!(parse(&["--version"], non_tty()).unwrap(), Action::Version);
        assert_eq!(parse(&["-V"], non_tty()).unwrap(), Action::Version);
        assert_eq!(
            parse(&["-c", "echo hi", "--help"], non_tty()).unwrap(),
            Action::Run(Invocation {
                input: InputSource::Command(OsString::from("echo hi")),
                interactive: false,
                read_config: false,
                shell_name: OsString::from("--help"),
                positional: Vec::new(),
            })
        );
    }

    #[test]
    fn rejects_unknown_options_and_missing_or_conflicting_values() {
        assert_eq!(
            parse(&["--wat"], non_tty()).unwrap_err().message(),
            "unknown option: --wat"
        );
        assert_eq!(
            parse(&["-z"], non_tty()).unwrap_err().message(),
            "unknown option: -z"
        );
        assert_eq!(
            parse(&["-c"], non_tty()).unwrap_err().message(),
            "option '-c' requires a command string"
        );
        assert_eq!(
            parse(&["-s", "-c", "echo hi"], non_tty())
                .unwrap_err()
                .message(),
            "options '-c' and '-s' cannot be combined"
        );
    }

    #[test]
    fn error_rendering_includes_usage_hint() {
        let error = parse(&["--wat"], non_tty()).unwrap_err();
        assert_eq!(
            error.render(),
            "aush: unknown option: --wat\nTry 'aush --help' for more information."
        );
    }

    #[test]
    fn version_text_includes_package_version() {
        assert_eq!(version_text(), format!("aush {VERSION}"));
    }
}
