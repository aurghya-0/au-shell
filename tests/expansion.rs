mod common;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::process::{Output, Stdio};

use common::Sandbox;

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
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
fn basic_parameters_quoting_and_positional_parameters() {
    let sandbox = Sandbox::new("basic-expansion");
    let home = sandbox.home_dir().as_os_str().as_bytes().to_vec();

    let output = sandbox.run(["-c", "X=world; printf '<%s>' \"$X\" $X '${X}' \\$X"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<world><world><${X}><$X>");

    let output = sandbox.run([
        "-c",
        "printf '<%s>' \"$0\" \"$#\" \"$1\" \"${2}\" \"$3\"",
        "shell-name",
        "one",
        "two words",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<shell-name><2><one><two words><>");

    let output = sandbox.run([
        "-c",
        "/bin/sh -c 'printf %s \"$#\"' x \"$@\"",
        "shell-name",
        "a",
        "",
        "b c",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"3");

    let output = sandbox.run(["-c", "/bin/sh -c 'printf %s \"$#\"' x \"$@\"", "shell-name"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"0");

    let output = sandbox.run(["-c", "printf '<%s>' x\"$@\"y", "shell-name", "a", "b"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<xa><by>");

    let output = sandbox.run(["-c", "printf '<%s>' x\"$@\"y", "shell-name"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<xy>");

    let output = sandbox.run([
        "-c",
        "IFS=:; printf '<%s>' \"$*\" \"$@\"; unset IFS; printf '<%s>' \"$*\"",
        "shell-name",
        "a",
        "b c",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a:b c><a><b c><a b c>");

    let output = sandbox.run(["-c", "echo $$ | /usr/bin/wc -w"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"1\n");

    let output = sandbox.run(["-c", "false; printf '<%s>' \"$?\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<1>");

    let output = sandbox.run(["-c", "echo ~ ~/file ~nonexistent \"~\""]);
    assert_ok(&output);
    let mut expected = home.clone();
    expected.extend_from_slice(b"/file");
    let mut wanted = home;
    wanted.extend_from_slice(b" ");
    wanted.extend_from_slice(&expected);
    wanted.extend_from_slice(b" ~nonexistent ~\n");
    assert_eq!(output.stdout, wanted);

    let output = sandbox.run(["-c", "HOME=/tmp/from-assignment; echo ~"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"/tmp/from-assignment\n");

    let output = sandbox.run(["-c", "echo ~root"]);
    assert_ok(&output);
    assert!(output.stdout.starts_with(b"/"));
    assert_ne!(output.stdout, b"~root\n");
}

#[test]
fn parameter_operators_and_patterns() {
    let sandbox = Sandbox::new("parameter-operators");

    let output = sandbox.run([
        "-c",
        "unset x; printf '<%s>' \"${x:-default}\" \"${x-default}\"; x=; printf '<%s>' \"${x:-default}\" \"${x-default}\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<default><default><default><>");

    let output = sandbox.run([
        "-c",
        "unset x; printf '<%s>' \"${x:=assigned}\"; printf '<%s>' \"$x\"; printf '<%s>' \"${x:+alternate}\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<assigned><assigned><alternate>");

    let output = sandbox.run([
        "-c",
        "unset x; printf '<%s>' ${x:-a b}; printf '<%s>' \"${x:-a b}\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a><b><a b>");

    let output = sandbox.run([
        "-c",
        "x=abcdef; printf '<%s>' \"${x#a*}\" \"${x##a*}\" \"${x%b*}\" \"${x%%b*}\" \"${#x}\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<bcdef><><a><a><6>");

    let output = sandbox.run([
        "-c",
        "x=foo/bar/baz; printf '<%s>' \"${x#*/}\" \"${x##*/}\" \"${x%/*}\" \"${x%%/*}\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<bar/baz><baz><foo/bar><foo>");

    let output = sandbox.run(["-c", "x='a*b'; printf '<%s>' \"${x#'a*'}\" \"${x#a*}\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<b><*b>");

    let output = sandbox.run(["-c", "printf '<%s>' \"${#}\" \"${#1}\"", "name", "hello"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<1><5>");

    let output = sandbox.run([
        "-c",
        "printf '<%s>' \"${x:=assigned}\"; printf '<%s>' \"$x\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<assigned><assigned>");

    let output = sandbox.run(["-c", "echo \"${missing:?custom message}\" && echo no"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("missing: custom message"));

    let output = sandbox.run(["-c", "x=abcdef; printf '<%s>' \"${x#}\" \"${x%}\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<abcdef><abcdef>");
}

#[test]
fn arithmetic_expansion_is_read_only_and_bounded() {
    let sandbox = Sandbox::new("arithmetic");

    let output = sandbox.run([
        "-c",
        "printf '<%s>' $((1 + 2 * 3)) $(((1 + 2) * 3)) $((10 / 3)) $((10 % 3)) $((0x10)) $((010))",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<7><9><3><1><16><8>");

    let output = sandbox.run([
        "-c",
        "n=4; printf '<%s>' $((n * 2)) $(( $n + 1 )) $(( 1 < 2 )) $(( 8 >> 1 )) $((0 && 1))",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<8><5><1><4><0>");

    let output = sandbox.run(["-c", "x='2 + 3'; printf '<%s>' $((x * 2))"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<10>");

    let output = sandbox.run(["-c", "printf '<%s>' $(( )) $((   ))"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<0><0>");

    let output = sandbox.run(["-c", "echo $((1 / 0))"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("division by zero"));

    let output = sandbox.run([
        "-c",
        "printf '<%s>' $(( $(printf 2) + 3 )) $(( $((1+2)) * 3 ))",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<5><9>");

    let output = sandbox.run(["-c", "echo $((1 + ))"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("arithmetic"));

    let output = sandbox.run(["-c", "x=1; echo $((x = 2))"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("arithmetic"));

    let mut nested = "$((".to_string();
    nested.push_str(&"(".repeat(70));
    nested.push('1');
    nested.push_str(&")".repeat(70));
    nested.push_str("))");
    let output = sandbox.run(["-c", &format!("echo {nested}")]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("nesting depth"));
}

#[test]
fn command_substitution_captures_output_and_propagates_status() {
    let sandbox = Sandbox::new("command-substitution");

    let output = sandbox.run([
        "-c",
        "printf '<%s>' $(printf 'a\\nb\\n') ; printf '<%s>' \"$(printf 'a\\nb\\n\\n')\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a><b><a\nb>");

    let output = sandbox.run([
        "-c",
        "printf '<%s>' pre$(printf 'a b')post \"pre$(printf 'a b')post\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<prea><bpost><prea bpost>");

    let output = sandbox.run([
        "-c",
        "printf '<%s>' $(echo $(echo nested)) \"$(printf '%s' ')')\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<nested><)>");

    let output = sandbox.run([
        "-c",
        "x=outer; printf '<%s>' $(x=inner; printf %s \"$x\"); printf '<%s>' \"$x\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<inner><outer>");

    let output = sandbox.run([
        "-c",
        "x=$(/bin/sh -c 'exit 7'); printf '<%s>' \"$?\"; x=$(/bin/sh -c 'exit 7') && echo no || echo yes",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<7>yes\n");

    let output = sandbox.run([
        "-c",
        "printf '<%s>' $(/bin/sh -c 'exit 5'; printf %s \"$?\")",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<5>");

    let output = sandbox.run(["-c", "echo $(echo 'unterminated)"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("unterminated"));

    let path = sandbox.work_dir().join("bad-unit.aush");
    fs::write(&path, b"/bin/echo before; echo $(echo ) )\n").unwrap();
    let output = sandbox.run([path.as_os_str()]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("unexpected `)`"));
}

#[test]
fn command_substitution_drains_large_binary_and_non_utf8_data() {
    let sandbox = Sandbox::new("large-substitution");
    let large_path = sandbox.work_dir().join("large");
    let large_data = vec![b'x'; 300_000];
    fs::write(&large_path, &large_data).unwrap();

    let output = sandbox.run(["-c", "printf %s \"$(/bin/cat large)\" | /usr/bin/wc -c"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"300000\n");

    let binary_path = sandbox.work_dir().join("binary");
    fs::write(&binary_path, b"\xff\x00\xfe\x01\n\xff").unwrap();
    let output = sandbox.run(["-c", "printf %s \"$(/bin/cat binary)\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"\xff\x00\xfe\x01\n\xff");
}

#[test]
fn field_splitting_honors_quotedness_and_ifs() {
    let sandbox = Sandbox::new("field-splitting");

    let output = sandbox.run(["-c", "x='  a  b  '; printf '<%s>' $x; printf '<%s>' \"$x\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a><b><  a  b  >");

    let output = sandbox.run([
        "-c",
        "IFS=:; x='a:b::c:'; printf '<%s>' $x; printf '<%s>' \"$x\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a><b><><c><a:b::c:>");

    let output = sandbox.run([
        "-c",
        "IFS=' :'; x='a : b'; printf '<%s>' $x; x=' :a'; printf '<%s>' $x",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a><b><><a>");

    let output = sandbox.run([
        "-c",
        "IFS=; x='a b'; printf '<%s>' $x; x=''; printf '<%s>' $x",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a b><>");

    let output = sandbox.run([
        "-c",
        "x=''; printf '<%s>' \"$x\" $x; printf '<%s>' a$x\"b\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<><ab>");

    let output = sandbox.run(["-c", "x='; echo injected'; printf '<%s>' $x"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<;><echo><injected>");
}

#[test]
fn pathname_expansion_respects_dotfiles_quotes_and_no_match() {
    let sandbox = Sandbox::new("globbing");
    let work = sandbox.work_dir();
    for name in ["a.txt", "b.txt", "a1.txt", "a2.txt", "aX.md", ".hidden"] {
        fs::write(work.join(name), b"").unwrap();
    }
    fs::create_dir_all(work.join("dir")).unwrap();
    fs::create_dir_all(work.join("other")).unwrap();
    fs::write(work.join("dir/x.txt"), b"").unwrap();
    fs::write(work.join("dir/.dot"), b"").unwrap();
    fs::write(work.join("other/y.txt"), b"").unwrap();

    let output = sandbox.run(["-c", "printf '<%s>' *.txt"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a.txt><a1.txt><a2.txt><b.txt>");

    let output = sandbox.run(["-c", "printf '<%s>' *.missing"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<*.missing>");

    let output = sandbox.run(["-c", "printf '<%s>' missing/*"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<missing/*>");

    let output = sandbox.run(["-c", "printf '<%s>' dir/*/ other/*/"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<dir/*/><other/*/>");

    let output = sandbox.run(["-c", "printf '<%s>' \\*.txt \\[ab\\]"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<*.txt><[ab]>");

    let output = sandbox.run(["-c", "printf '<%s>' .*"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<.hidden>");

    let output = sandbox.run(["-c", "printf '<%s>' dir/*"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<dir/x.txt>");

    let output = sandbox.run(["-c", "printf '<%s>' */*.txt"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<dir/x.txt><other/y.txt>");

    let output = sandbox.run(["-c", "printf '<%s>' '*.txt' \"a\"*.txt a?.txt"]);
    assert_ok(&output);
    assert_eq!(
        output.stdout,
        b"<*.txt><a.txt><a1.txt><a2.txt><a1.txt><a2.txt>"
    );

    let output = sandbox.run(["-c", "x='*.txt'; printf '<%s>' $x; printf '<%s>' \"$x\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a.txt><a1.txt><a2.txt><b.txt><*.txt>");

    let output = sandbox.run(["-c", "printf '<%s>' [ab]*.txt a?.*"]);
    assert_ok(&output);
    assert_eq!(
        output.stdout,
        b"<a.txt><a1.txt><a2.txt><b.txt><a1.txt><a2.txt><aX.md>"
    );
}

#[test]
fn non_utf8_expansion_and_glob_bytes_are_preserved() {
    let sandbox = Sandbox::new("bytes-expansion");
    let work = sandbox.work_dir();

    let variable_command = b"X='\xff\xfe'; printf '%s' \"$X\"".to_vec();
    let output = sandbox.run([OsString::from("-c"), OsString::from_vec(variable_command)]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"\xff\xfe");

    let file_name = b"non-\xff.txt";
    let path = work.join(OsString::from_vec(file_name.to_vec()));
    fs::write(&path, b"").unwrap();
    let command = b"printf '<%s>' non-\xff*".to_vec();
    let output = sandbox.run([OsString::from("-c"), OsString::from_vec(command)]);
    assert_ok(&output);
    let mut expected = b"<".to_vec();
    expected.extend_from_slice(file_name);
    expected.push(b'>');
    assert_eq!(output.stdout, expected);

    let path_with_space = work.join("has space");
    fs::write(&path_with_space, b"space-data").unwrap();
    let output = sandbox.run(["-c", "printf '%s' \"$(/bin/cat 'has space')\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"space-data");
}

#[test]
fn here_documents_expand_unquoted_bodies_and_redirection_targets() {
    let sandbox = Sandbox::new("heredoc-expansion");
    let work = sandbox.work_dir();

    let output = sandbox.run([
        "-c",
        "VAR=world; /bin/cat <<EOF\nhello $VAR $(printf sub) $((1 + 2)) \\$VAR\nEOF",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"hello world sub 3 $VAR\n");

    let output = sandbox.run([
        "-c",
        "VAR=world; /bin/cat <<'EOF'\nhello $VAR $(printf sub)\nEOF",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"hello $VAR $(printf sub)\n");

    let output = sandbox.run(["-c", "VAL=expanded; /bin/cat <<-EOF\n\t$VAL\n\tEOF"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"expanded\n");

    let output = sandbox.run([
        "-c",
        "name='out file'; printf target > \"$name\"; /bin/cat 'out file'",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"target");
    assert!(work.join("out file").is_file());

    let output = sandbox.run([
        "-c",
        "path=target; printf redirected > $path; /bin/cat target",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"redirected");

    let output = sandbox.run([
        "-c",
        "printf dynamic > \"$(printf 'generated target')\"; /bin/cat 'generated target'",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"dynamic");

    let output = sandbox.run(["-c", "files='a b'; echo hi > $files"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(stderr(&output).contains("a b: ambiguous redirect"));
}

#[test]
fn assignments_expand_sequentially_without_splitting_or_globbing() {
    let sandbox = Sandbox::new("assignments");

    let output = sandbox.run(["-c", "A=old; A=1 B=$A; printf '<%s>' \"$A\" \"$B\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<1><1>");

    let output = sandbox.run(["-c", "A=1 B=$A /bin/sh -c 'printf %s:%s \"$A\" \"$B\"'"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"1:1");

    let output = sandbox.run([
        "-c",
        "x='a b'; y='*'; z=*.txt; printf '<%s>' \"$x\" \"$y\" \"$z\"",
    ]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<a b><*><*.txt>");

    let output = sandbox.run(["-c", "x=pre$(printf 'a b')post; printf '<%s>' \"$x\""]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"<prea bpost>");

    let output = sandbox.run(["-c", "HOME='/tmp/home dir'; printf '<%s>' ~"]);
    assert_ok(&output);
    assert_eq!(output.stdout, b"</tmp/home dir>");
}

#[test]
fn background_pid_and_wait_are_visible_to_expansion() {
    let sandbox = Sandbox::new("background-expansion");

    let output = sandbox.run([
        "-c",
        "/bin/sh -c 'exit 3' & printf '<%s>' \"$!\"; wait; printf '<%s>' \"$?\"",
    ]);
    assert_ok(&output);
    let pid = output
        .stdout
        .strip_prefix(b"<")
        .and_then(|bytes| bytes.split(|byte| *byte == b'>').next())
        .expect("pid output");
    assert!(!pid.is_empty());
    assert!(pid.iter().all(u8::is_ascii_digit));
    assert!(output.stdout.ends_with(b"><3>"));
}

#[test]
fn script_invocation_exposes_dollar_zero_and_arguments() {
    let sandbox = Sandbox::new("script-positional");
    let script = sandbox.work_dir().join("args.aush");
    fs::write(&script, b"printf '<%s>' \"$0\" \"$#\" \"$1\" \"$2\"").unwrap();
    let output = sandbox.run([
        script.as_os_str(),
        OsStr::new("first"),
        OsStr::new("second"),
    ]);
    assert_ok(&output);
    let mut expected = Vec::new();
    expected.extend_from_slice(b"<");
    expected.extend_from_slice(script.as_os_str().as_bytes());
    expected.extend_from_slice(b"><2><first><second>");
    assert_eq!(output.stdout, expected);

    let mut child = sandbox
        .command()
        .args(["-s", "one", "two"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"printf '<%s>' \"$0\" \"$#\" \"$1\" \"$2\"\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_ok(&output);
    assert_eq!(output.stdout, b"<aush><2><one><two>");
}
