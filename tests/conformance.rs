mod common;

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::process::Output;

use common::{Sandbox, write_file};

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> Vec<u8> {
    output.stdout.clone()
}

fn assert_ok(output: &Output) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={:?} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        stderr(output)
    );
}

#[test]
fn lists_pipelines_and_negation_follow_left_associative_semantics() {
    let sandbox = Sandbox::new("lists-pipelines");

    let output = sandbox.run(["-c", "echo a | /bin/cat | /usr/bin/wc -c"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"2\n");

    let output = sandbox.run(["-c", "echo a && echo b || echo c"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"a\nb\n");

    let output = sandbox.run(["-c", "echo a || echo b && echo c"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"a\nc\n");

    let output = sandbox.run(["-c", "false && echo no; echo last"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"last\n");

    let output = sandbox.run(["-c", "! /bin/true"]);
    assert_eq!(output.status.code(), Some(1));

    let output = sandbox.run(["-c", "! /bin/false"]);
    assert_eq!(output.status.code(), Some(0));

    let output = sandbox.run(["-c", "! /bin/echo hi | /bin/cat"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), b"hi\n");

    let output = sandbox.run(["-c", "! /bin/true | /bin/false"]);
    assert_eq!(output.status.code(), Some(0));

    let output = sandbox.run(["-c", "echo ignored | /bin/false"]);
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn pipeline_stages_run_in_isolated_shells() {
    let sandbox = Sandbox::new("pipeline-isolation");
    let expected_pwd = fs::canonicalize(sandbox.work_dir()).unwrap();
    let expected_pwd = String::from_utf8(expected_pwd.into_os_string().into_vec()).unwrap();

    let output = sandbox.run(["-c", "cd /tmp | /bin/cat; pwd"]);
    assert_ok(&output);
    assert_eq!(
        String::from_utf8(stdout(&output)).unwrap(),
        format!("{expected_pwd}\n")
    );

    let output = sandbox.run([
        "-c",
        "A=1; export A; (A=3; export A; /bin/sh -c 'printf %s \"$A\"'); /bin/sh -c 'printf %s \"$A\"'",
    ]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"31");

    let output = sandbox.run(["-c", "{ A=4; }; export A; /bin/sh -c 'printf %s \"$A\"'"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"4");

    let output = sandbox.run(["-c", "/bin/sh -c 'exit 3' | /bin/cat; /bin/sh -c 'exit 5'"]);
    assert_eq!(output.status.code(), Some(5));
}

#[test]
fn redirections_apply_in_order_and_restore_builtin_fds() {
    let sandbox = Sandbox::new("redirections");
    let first = sandbox.work_dir().join("first");
    let second = sandbox.work_dir().join("second");
    let input_file = sandbox.work_dir().join("input");

    let output = sandbox.run([
        "-c",
        &format!(
            "/bin/sh -c 'echo out; echo err >&2' >{} 2>&1",
            first.display()
        ),
    ]);
    assert_ok(&output);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&first).unwrap(), b"out\nerr\n");

    let output = sandbox.run([
        "-c",
        &format!(
            "/bin/sh -c 'echo out; echo err >&2' 2>&1 >{}",
            second.display()
        ),
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"err\n");
    assert_eq!(fs::read(&second).unwrap(), b"out\n");

    let output = sandbox.run([
        "-c",
        &format!("echo one; echo two >{}; echo three", second.display()),
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"one\nthree\n");
    assert_eq!(fs::read(&second).unwrap(), b"two\n");

    fs::write(&input_file, b"from-file\n").unwrap();
    let output = sandbox.run(["-c", &format!("/bin/cat <{}", input_file.display())]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"from-file\n");

    let output = sandbox.run([
        "-c",
        &format!(
            "printf one >{}; printf two >>{}",
            first.display(),
            first.display()
        ),
    ]);
    assert_ok(&output);
    assert_eq!(fs::read(&first).unwrap(), b"onetwo");

    let output = sandbox.run(["-c", &format!("printf new >|{}", first.display())]);
    assert_ok(&output);
    assert_eq!(fs::read(&first).unwrap(), b"new");

    let output = sandbox.run(["-c", "echo fd3 >&3"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("Bad file descriptor"));

    let fd3_file = sandbox.work_dir().join("fd3");
    let output = sandbox.run([
        "-c",
        &format!(
            "exec 3>{}; echo to3 >&3; exec 3>&-; echo restored",
            fd3_file.display()
        ),
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"restored\n");
    assert_eq!(fs::read(&fd3_file).unwrap(), b"to3\n");

    let output = sandbox.run(["-c", "echo hi >/definitely/missing/dir/file"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("/definitely/missing/dir/file"));
}

#[test]
fn here_documents_preserve_payloads_and_avoid_pipe_deadlocks() {
    let sandbox = Sandbox::new("heredocs");

    let output = sandbox.run(["-c", "/bin/cat <<'EOF'\n$HOME `x` \"quote\"\nEOF\n"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"$HOME `x` \"quote\"\n");

    let output = sandbox.run(["-c", "/bin/cat <<-EOF\n\tline one\n\tEOF\n"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"line one\n");

    let output = sandbox.run(["-c", "/bin/cat <<A <<B\nbody A\nA\nbody B\nB\n"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"body B\n");

    let mut body = vec![b'x'; 256 * 1024];
    body.extend_from_slice(b"\n\xff\xfe");
    let mut source = b"/bin/cat <<'EOF' | /usr/bin/wc -c\n".to_vec();
    source.extend_from_slice(&body);
    source.extend_from_slice(b"\nEOF\n");
    let large_script = sandbox.work_dir().join("large.aush");
    fs::write(&large_script, &source).unwrap();
    let output = sandbox.run([large_script.as_os_str()]);
    assert_ok(&output);
    assert_eq!(
        String::from_utf8(stdout(&output)).unwrap().trim(),
        (body.len() + 1).to_string()
    );

    let output = sandbox.run(["-c", "/bin/cat <<EOF\npayload without terminator\n"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("unterminated here-document"));
}

#[test]
fn background_jobs_wait_for_status_and_isolate_state() {
    let sandbox = Sandbox::new("background");

    let output = sandbox.run(["-c", "/bin/sh -c 'exit 5' & wait"]);
    assert_eq!(output.status.code(), Some(5));
    assert!(output.stderr.is_empty());

    let output = sandbox.run(["-c", "exit 7 & wait"]);
    assert_eq!(output.status.code(), Some(7));
    assert!(output.stderr.is_empty());

    let output = sandbox.run(["-c", "exit 7 & wait; echo done"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"done\n");

    let background_file = sandbox.work_dir().join("background-output");
    let output = sandbox.run([
        "-c",
        &format!(
            "printf bg >{} & wait; /bin/cat {}",
            background_file.display(),
            background_file.display()
        ),
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"bg");

    let expected_pwd = fs::canonicalize(sandbox.work_dir()).unwrap();
    let expected_pwd = String::from_utf8(expected_pwd.into_os_string().into_vec()).unwrap();
    let output = sandbox.run(["-c", "cd /tmp & wait; pwd"]);
    assert_ok(&output);
    assert_eq!(
        String::from_utf8(stdout(&output)).unwrap(),
        format!("{expected_pwd}\n")
    );

    let output = sandbox.run(["-c", "wait"]);
    assert_ok(&output);
}

#[test]
fn exec_builtin_replaces_process_and_persists_redirections() {
    let sandbox = Sandbox::new("exec");

    let output = sandbox.run(["-c", "exec /bin/echo replaced"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"replaced\n");

    let missing = sandbox.run(["-c", "exec /definitely/missing; echo after"]);
    assert_eq!(missing.status.code(), Some(127));
    assert!(missing.stdout.is_empty());
    assert!(stderr(&missing).contains("/definitely/missing"));

    let redirected = sandbox.work_dir().join("exec-stdout");
    let output = sandbox.run([
        "-c",
        &format!("exec >{}; echo hidden", redirected.display()),
    ]);
    assert_ok(&output);
    assert!(output.stdout.is_empty());
    assert_eq!(fs::read(&redirected).unwrap(), b"hidden\n");

    let fd3 = sandbox.work_dir().join("exec-fd3");
    let output = sandbox.run([
        "-c",
        &format!("exec 3>{}; echo kept >&3; exec 3>&-", fd3.display()),
    ]);
    assert_ok(&output);
    assert_eq!(fs::read(&fd3).unwrap(), b"kept\n");
}

#[test]
fn builtin_state_and_output_behave_consistently() {
    let sandbox = Sandbox::new("builtins");
    fs::create_dir_all(sandbox.work_dir().join("sub")).unwrap();
    let sub = fs::canonicalize(sandbox.work_dir().join("sub")).unwrap();
    let sub = String::from_utf8(sub.into_os_string().into_vec()).unwrap();
    let root = fs::canonicalize(sandbox.work_dir()).unwrap();
    let root = String::from_utf8(root.into_os_string().into_vec()).unwrap();
    let home = fs::canonicalize(sandbox.home_dir()).unwrap();
    let home = String::from_utf8(home.into_os_string().into_vec()).unwrap();

    let output = sandbox.run([
        "-c",
        "B=old; B=new /bin/sh -c 'printf %s \"$B\"'; export B; /bin/sh -c 'printf %s \"$B\"'",
    ]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"newold");

    let output = sandbox.run([
        "-c",
        "A=1; export A; unset A; export B=2; /bin/sh -c 'printf %s:%s \"$A\" \"$B\"'",
    ]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b":2");

    let output = sandbox.run(["-c", "A=1; export A; A=5; /bin/sh -c 'printf %s \"$A\"'"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"5");

    let output = sandbox.run(["-c", "cd sub && pwd && cd .. && pwd"]);
    assert_ok(&output);
    assert_eq!(
        String::from_utf8(stdout(&output)).unwrap(),
        format!("{sub}\n{root}\n")
    );

    let output = sandbox.run(["-c", "cd && pwd"]);
    assert_ok(&output);
    assert_eq!(
        String::from_utf8(stdout(&output)).unwrap(),
        format!("{home}\n")
    );

    let output = sandbox.run(["-c", "cd /definitely/missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("cd:"));

    let output = sandbox.run(["-c", "echo -n hi; echo there"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"hithere\n");

    let output = sandbox.run([
        "-c",
        "printf '%s:%d:%x:%b\\n' hi 42 255 'a\\tb'; printf '%s\\n' a b",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"hi:42:ff:a\tb\na\nb\n");

    let output = sandbox.run(["-c", "printf '%d\\n' bad"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("printf:"));

    let output = sandbox.run(["-c", "command -v echo; command -v /bin/echo"]);
    assert_ok(&output);
    assert_eq!(stdout(&output), b"echo\n/bin/echo\n");

    let output = sandbox.run(["-c", "command -v missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());

    let output = sandbox.run(["-c", "command -V echo; type /bin/echo; command echo hi"]);
    assert_ok(&output);
    assert_eq!(
        stdout(&output),
        b"echo is a shell builtin\n/bin/echo is /bin/echo\nhi\n"
    );

    let output = sandbox.run(["-c", "type missing"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("not found"));

    let output = sandbox.run(["-c", "true"]);
    assert_ok(&output);
    let output = sandbox.run(["-c", "false"]);
    assert_eq!(output.status.code(), Some(1));

    let output = sandbox.run(["-c", "export 1bad=2; unset 2bad"]);
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(message.contains("export:"));
    assert!(message.contains("unset:"));

    let output = sandbox.run(["-c", "exit 1 2; /bin/echo after"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("exit: too many arguments"));
}

#[test]
fn path_lookup_uses_shell_path_state_and_prefix_overrides() {
    let sandbox = Sandbox::new("path");
    write_file(
        &sandbox.bin_dir().join("hello-tool"),
        b"#!/bin/sh\nprintf tool-output\n",
        0o755,
    );

    let output = sandbox.run(["-c", "hello-tool"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"tool-output");

    let output = sandbox.run(["-c", "PATH=/definitely/missing; hello-tool"]);
    assert_eq!(output.status.code(), Some(127));

    let path_with_bin = format!("{}:/usr/bin:/bin", sandbox.bin_dir().display());
    let output = sandbox.run([
        "-c",
        &format!("PATH=/definitely/missing; PATH={path_with_bin} hello-tool"),
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"tool-output");
}

#[test]
fn bytes_are_preserved_for_arguments_environment_and_paths() {
    let sandbox = Sandbox::new("bytes");

    let mut command = b"printf '%s' '".to_vec();
    command.extend_from_slice(&[0xff, 0xfe]);
    command.extend_from_slice(b"'");
    let output = sandbox.run([OsString::from("-c"), OsString::from_vec(command)]);
    assert_ok(&output);
    assert_eq!(output.stdout, vec![0xff, 0xfe]);

    let mut command = b"VAR=".to_vec();
    command.extend_from_slice(&[0xff, 0xfe]);
    command.extend_from_slice(b" /bin/sh -c 'printf %s \"$VAR\"'");
    let output = sandbox.run([OsString::from("-c"), OsString::from_vec(command)]);
    assert_ok(&output);
    assert_eq!(output.stdout, vec![0xff, 0xfe]);

    let file_name = OsString::from_vec(b"file-\xff".to_vec());
    let file_path = sandbox.work_dir().join(&file_name);
    write_file(&file_path, b"path-data", 0o644);
    let mut command = b"/bin/cat ".to_vec();
    command.extend_from_slice(b"file-\xff");
    let output = sandbox.run([OsString::from("-c"), OsString::from_vec(command)]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"path-data");
    assert!(file_path.is_file());

    let out_name = [b"out-".as_slice(), &[0xfd]].concat();
    let out_path = sandbox
        .work_dir()
        .join(OsString::from_vec(out_name.clone()));
    let mut command = b"printf redirected > ".to_vec();
    command.extend_from_slice(&out_name);
    command.extend_from_slice(b"; /bin/cat < ");
    command.extend_from_slice(&out_name);
    let output = sandbox.run([OsString::from("-c"), OsString::from_vec(command)]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"redirected");
    assert_eq!(fs::read(&out_path).unwrap(), b"redirected");
}

#[test]
fn nested_groups_and_subshells_execute_and_nest_without_stack_overflow() {
    let sandbox = Sandbox::new("nested");

    let output = sandbox.run([
        "-c",
        "{\n echo a\n { echo b; }\n} | /bin/cat\n(echo x; (echo y))\n",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"a\nb\nx\ny\n");

    let too_deep = format!("{}x{}", "(".repeat(70), ")".repeat(70));
    let output = sandbox.run(["-c", &too_deep]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("maximum nesting depth exceeded"));
}

#[test]
fn script_parsing_uses_complete_units_before_executing_them() {
    let sandbox = Sandbox::new("units");
    let path = sandbox.work_dir().join("units.aush");
    fs::write(&path, b"/bin/echo first\n/bin/echo second &&\n").unwrap();

    let output = sandbox.run([path.as_os_str()]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"first\n");
    let message = stderr(&output);
    assert!(message.contains(&path.display().to_string()));
    assert!(message.contains("unexpected end of input"));

    let output = sandbox.run(["-c", "/bin/echo first\n/bin/echo second &&\n"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"first\n");
    assert!(stderr(&output).contains("unexpected end of input"));
}

#[test]
fn pipeline_stage_failures_report_precise_statuses() {
    let sandbox = Sandbox::new("statuses");

    let output = sandbox.run(["-c", "definitely-missing | /bin/cat"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(stderr(&output).contains("command not found"));

    let output = sandbox.run(["-c", "/bin/echo hi | definitely-missing"]);
    assert_eq!(output.status.code(), Some(127));
    assert!(stderr(&output).contains("command not found"));

    let blocked = sandbox.work_dir().join("blocked");
    write_file(&blocked, b"#!/bin/sh\nexit 0\n", 0o644);
    let output = sandbox.run(["-c", "/bin/echo hi | ./blocked"]);
    assert_eq!(output.status.code(), Some(126));
    assert!(stderr(&output).contains("Permission denied"));

    let output = sandbox.run(["-c", "/bin/sh -c 'kill -TERM $$' | /bin/cat"]);
    assert_eq!(output.status.code(), Some(0));

    let output = sandbox.run(["-c", "/bin/echo hi | /bin/sh -c 'kill -TERM $$'"]);
    assert_eq!(output.status.code(), Some(143));
}

#[test]
fn stdin_and_files_support_multiline_compounds() {
    let sandbox = Sandbox::new("multiline");
    let path = sandbox.work_dir().join("multi.aush");
    fs::write(&path, b"{\n echo one\n echo two\n} | /usr/bin/wc -l\n").unwrap();
    let output = sandbox.run([path.as_os_str()]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"2\n");
}
