mod common;

use std::path::Path;
use std::time::Duration;

use common::Sandbox;
use common::pty::PtySession;

#[test]
fn interactive_prompt_accepts_exit() {
    let sandbox = Sandbox::new("pty");
    let mut session = PtySession::spawn(
        Path::new(env!("CARGO_BIN_EXE_aush")).as_os_str(),
        &[],
        &sandbox.env_pairs(),
        sandbox.work_dir(),
    )
    .expect("start interactive shell in PTY");

    session
        .wait_for(b"aush> ", Duration::from_secs(5))
        .expect("see initial prompt");
    session.write_all(b"exit\n").expect("send exit");
    session
        .wait_for_eof(Duration::from_secs(5))
        .expect("shell exits");

    let transcript = String::from_utf8_lossy(session.transcript()).into_owned();
    assert!(transcript.contains("aush> "));
    assert!(!transcript.contains("pty child setup or exec failed"));

    let outcome = session.wait().expect("reap interactive shell");
    assert_eq!(outcome.exit_code(), Some(0));
    assert_eq!(outcome.signal(), None);
}
