mod common;

use std::fs;
use std::io::Write;
use std::process::{Output, Stdio};

use common::{Sandbox, write_file};

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn command_mode_runs_external_commands() {
    let sandbox = Sandbox::new("command");
    let output = sandbox.run(["-c", "/bin/echo hello world"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout.as_slice(), b"hello world\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn command_mode_maps_statuses_and_exit_builtin() {
    let sandbox = Sandbox::new("statuses");

    let output = sandbox.run(["-c", "/bin/false"]);
    assert_eq!(output.status.code(), Some(1));

    let output = sandbox.run(["-c", "/bin/sh -c \"exit 7\""]);
    assert_eq!(output.status.code(), Some(7));

    let output = sandbox.run(["-c", "/bin/sh -c 'kill -TERM $$'"]);
    assert_eq!(output.status.code(), Some(143));
    assert!(output.stdout.is_empty());

    let output = sandbox.run(["-c", "exit 300"]);
    assert_eq!(output.status.code(), Some(44));

    let output = sandbox.run(["-c", "exit"]);
    assert_eq!(output.status.code(), Some(0));

    let output = sandbox.run(["-c", "exit not-a-number"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stderr(&output), "aush: exit: numeric argument required\n");
}

#[test]
fn missing_and_non_executable_commands_report_errors() {
    let sandbox = Sandbox::new("errors");

    let output = sandbox.run(["-c", "missing-aush-command"]);
    assert_eq!(output.status.code(), Some(127));
    assert!(output.stdout.is_empty());
    assert_eq!(
        stderr(&output),
        "aush: missing-aush-command: command not found\n"
    );

    write_file(
        &sandbox.work_dir().join("blocked"),
        b"#!/bin/sh\nexit 0\n",
        0o644,
    );
    let output = sandbox.run(["-c", "./blocked"]);
    assert_eq!(output.status.code(), Some(126));
    assert!(output.stdout.is_empty());
    let message = stderr(&output);
    assert!(message.starts_with("aush: ./blocked: "));
    assert!(message.contains("Permission denied"));

    write_file(
        &sandbox.bin_dir().join("blocked-in-path"),
        b"#!/bin/sh\nexit 0\n",
        0o644,
    );
    let output = sandbox.run(["-c", "blocked-in-path"]);
    assert_eq!(output.status.code(), Some(126));
    assert!(stderr(&output).starts_with("aush: blocked-in-path: "));
}

#[test]
fn script_files_run_multiple_commands() {
    let sandbox = Sandbox::new("script");
    let path = sandbox.work_dir().join("script.aush");
    fs::write(&path, b"/bin/echo first\n/bin/echo second\n").unwrap();

    let output = sandbox.run([path.as_os_str()]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout.as_slice(), b"first\nsecond\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn unreadable_scripts_report_an_error() {
    let sandbox = Sandbox::new("missing-script");
    let path = sandbox.work_dir().join("missing.aush");
    let output = sandbox.run([path.as_os_str()]);

    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let message = stderr(&output);
    assert!(message.starts_with(&format!("aush: {}: ", path.display())));
    assert!(message.contains("No such file or directory"));
}

#[test]
fn stdin_mode_reads_noninteractive_commands() {
    let sandbox = Sandbox::new("stdin");
    let mut child = sandbox
        .command()
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn aush");
    let mut child_stdin = child.stdin.take().expect("piped stdin");
    child_stdin.write_all(b"/bin/echo from-stdin\n").unwrap();
    drop(child_stdin);

    let output = child.wait_with_output().expect("wait for aush");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout.as_slice(), b"from-stdin\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn syntax_errors_use_source_diagnostics_and_prevent_execution() {
    let sandbox = Sandbox::new("syntax");

    let command = "/bin/echo before; echo 'unterminated";
    let output = sandbox.run(["-c", command]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let message = stderr(&output);
    let column = command.find('\'').unwrap() + 1;
    assert!(message.contains(&format!(
        "<command>:1:{column}: error: unterminated single quote"
    )));
    assert!(message.contains("1 | /bin/echo before; echo 'unterminated"));

    let path = sandbox.work_dir().join("bad.aush");
    fs::write(&path, b"/bin/echo before\necho 'unterminated\n").unwrap();
    let output = sandbox.run([path.as_os_str()]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout.as_slice(), b"before\n");
    let message = stderr(&output);
    assert!(message.contains(&format!(
        "{}:2:6: error: unterminated single quote",
        path.display()
    )));
    assert!(message.contains("2 | echo 'unterminated"));
}

#[test]
fn script_units_execute_before_a_later_syntax_error() {
    let sandbox = Sandbox::new("script-units");
    let path = sandbox.work_dir().join("units.aush");
    fs::write(&path, b"/bin/echo one\n/bin/echo two\n/bin/echo three )\n").unwrap();

    let output = sandbox.run([path.as_os_str()]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout.as_slice(), b"one\ntwo\n");
    let message = stderr(&output);
    assert!(message.contains(&format!("{}:3:17: error: unexpected `)`", path.display())));
}

#[test]
fn help_and_version_exit_successfully() {
    let sandbox = Sandbox::new("help");

    let output = sandbox.run(["--help"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.starts_with(b"Usage: aush [OPTIONS]"));
    assert!(output.stderr.is_empty());

    let output = sandbox.run(["--version"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        output.stdout.as_slice(),
        format!("aush {}\n", env!("CARGO_PKG_VERSION")).as_bytes()
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn usage_errors_return_status_two() {
    let sandbox = Sandbox::new("usage");
    let output = sandbox.run(["--bad"]);

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        stderr(&output),
        "aush: unknown option: --bad\nTry 'aush --help' for more information.\n"
    );
}
