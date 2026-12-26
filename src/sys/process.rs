//! Process creation, lookup, waiting, and signaling.

use std::ffi::{CString, OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub(crate) use rustix::process::{Pid, WaitOptions, WaitStatus};

use crate::exit;
use crate::sys::{create_pipe, current_errno, io_error_message, os_error_message};

const DEFAULT_PATH: &[u8] = b"/usr/local/bin:/usr/bin:/bin";

/// Failure to resolve or start a command.
#[derive(Debug)]
pub(crate) enum CommandError {
    NotFound {
        program: OsString,
        searched: bool,
    },
    NotExecutable {
        program: OsString,
        error: io::Error,
    },
    InvalidArgument {
        program: OsString,
        reason: &'static str,
    },
    System {
        action: &'static str,
        error: io::Error,
    },
}

impl CommandError {
    /// Shell exit status for this failure.
    pub(crate) fn exit_code(&self) -> u8 {
        match self {
            Self::NotFound { .. } => exit::NOT_FOUND,
            Self::NotExecutable { .. } | Self::InvalidArgument { .. } => exit::CANNOT_EXECUTE,
            Self::System { .. } => exit::GENERAL,
        }
    }

    /// Message for standard error, without the leading `au: ` prefix.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NotFound { program, searched } => {
                if *searched {
                    format!("{}: command not found", program.to_string_lossy())
                } else {
                    format!(
                        "{}: {}",
                        program.to_string_lossy(),
                        os_error_message(libc::ENOENT)
                    )
                }
            }
            Self::NotExecutable { program, error } => {
                format!("{}: {}", program.to_string_lossy(), io_error_message(error))
            }
            Self::InvalidArgument { program, reason } => {
                format!("{}: cannot execute: {reason}", program.to_string_lossy())
            }
            Self::System { action, error } => {
                format!("{action}: {}", io_error_message(error))
            }
        }
    }
}

/// Where a child is placed relative to process groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessGroup {
    Inherit,
    New,
    Join(Pid),
}

/// A successfully executed child process.
#[derive(Debug)]
pub(crate) struct Child {
    pid: Pid,
}

impl Child {
    /// Process ID of the child, which is also its PID when spawned with `New`.
    pub(crate) fn pid(&self) -> Pid {
        self.pid
    }

    /// Waits for the child to exit or be terminated by a signal.
    pub(crate) fn wait(self) -> io::Result<WaitStatus> {
        wait_for_pid(self.pid)
    }
}

/// Resolves a command name without executing it.
///
/// Names containing `/` are returned unchanged; their existence is checked by
/// the subsequent `execve`. Other names are searched in `path`, or in the
/// default path when `path` is `None`.
pub(crate) fn resolve_command(
    command: &OsStr,
    path: Option<&OsStr>,
) -> Result<PathBuf, CommandError> {
    if command.as_bytes().contains(&0) {
        return Err(CommandError::InvalidArgument {
            program: command.to_os_string(),
            reason: "contains NUL byte",
        });
    }
    if command.as_bytes().contains(&b'/') {
        return Ok(PathBuf::from(command));
    }
    if command.as_bytes().is_empty() {
        return Err(CommandError::NotFound {
            program: command.to_os_string(),
            searched: true,
        });
    }

    let path_bytes = path.map_or(DEFAULT_PATH, OsStrExt::as_bytes);
    let mut rest = path_bytes;
    let mut non_executable: Option<io::Error> = None;

    loop {
        let (entry, tail) = match rest.iter().position(|&byte| byte == b':') {
            Some(index) => (&rest[..index], Some(&rest[index + 1..])),
            None => (rest, None),
        };
        let directory = if entry.is_empty() {
            Path::new(".")
        } else {
            Path::new(OsStr::from_bytes(entry))
        };
        let candidate = directory.join(command);

        match fs::metadata(&candidate) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
                    non_executable = Some(io::Error::from_raw_os_error(libc::EACCES));
                } else {
                    match check_access_x(&candidate) {
                        Ok(()) => return Ok(candidate),
                        Err(error) => non_executable = Some(error),
                    }
                }
            }
            Err(error) => {
                let code = error.raw_os_error();
                if code != Some(libc::ENOENT) && code != Some(libc::ENOTDIR) {
                    non_executable = Some(error);
                }
            }
        }

        match tail {
            Some(remaining) => rest = remaining,
            None => break,
        }
    }

    if let Some(error) = non_executable {
        Err(CommandError::NotExecutable {
            program: command.to_os_string(),
            error,
        })
    } else {
        Err(CommandError::NotFound {
            program: command.to_os_string(),
            searched: true,
        })
    }
}

fn check_access_x(path: &Path) -> io::Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    // SAFETY: `c_path` is a valid NUL-terminated path string.
    let result = unsafe { libc::access(c_path.as_ptr(), libc::X_OK) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Starts `program` with `argv`, optionally replacing the inherited environment.
///
/// `argv[0]` is passed unchanged to the program and is also used as the program
/// name in error messages. `env`, when present, is a list of `KEY=VALUE`
/// entries. The call confirms `execve` before returning; failures reported by
/// the child over an `O_CLOEXEC` pipe are returned as `CommandError`.
pub(crate) fn spawn(
    program: &OsStr,
    argv: &[OsString],
    env: Option<&[OsString]>,
    process_group: ProcessGroup,
) -> Result<Child, CommandError> {
    let display_program = argv
        .first()
        .cloned()
        .unwrap_or_else(|| program.to_os_string());

    if argv.is_empty() {
        return Err(CommandError::InvalidArgument {
            program: display_program,
            reason: "missing argv[0]",
        });
    }

    let invalid = |reason: &'static str| CommandError::InvalidArgument {
        program: display_program.clone(),
        reason,
    };

    let program_c = CString::new(program.as_bytes()).map_err(|_| invalid("contains NUL byte"))?;
    let argv_c = argv
        .iter()
        .map(|argument| {
            CString::new(argument.as_bytes()).map_err(|_| invalid("argument contains NUL byte"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let env_c = match env {
        Some(entries) => entries
            .iter()
            .map(|entry| {
                CString::new(entry.as_bytes())
                    .map_err(|_| invalid("environment entry contains NUL byte"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        None => {
            let mut entries = Vec::new();
            for (key, value) in std::env::vars_os() {
                let mut bytes = key.as_bytes().to_vec();
                bytes.push(b'=');
                bytes.extend_from_slice(value.as_bytes());
                entries.push(
                    CString::new(bytes)
                        .map_err(|_| invalid("environment entry contains NUL byte"))?,
                );
            }
            entries
        }
    };

    let mut argv_ptrs: Vec<*const libc::c_char> = argv_c.iter().map(|arg| arg.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let mut env_ptrs: Vec<*const libc::c_char> = env_c.iter().map(|entry| entry.as_ptr()).collect();
    env_ptrs.push(std::ptr::null());

    let (read_end, write_end) = create_pipe(true, false).map_err(|error| CommandError::System {
        action: "create exec status pipe",
        error,
    })?;

    // SAFETY: `fork` has no Rust-side preconditions. The child branch calls
    // `child_exec`, which only performs async-signal-safe syscalls before exec
    // and never returns.
    let pid_raw = unsafe { libc::fork() };
    if pid_raw < 0 {
        return Err(CommandError::System {
            action: "fork",
            error: io::Error::last_os_error(),
        });
    }
    if pid_raw == 0 {
        child_exec(
            read_end.as_raw_fd(),
            write_end.as_raw_fd(),
            program_c.as_ptr(),
            argv_ptrs.as_ptr(),
            env_ptrs.as_ptr(),
            process_group,
        );
    }

    // SAFETY: checked above that fork returned a positive child PID.
    let pid = unsafe { Pid::from_raw_unchecked(pid_raw) };
    set_process_group_in_parent(pid, process_group);
    drop(write_end);

    let read_result = read_exec_error(&read_end);
    drop(read_end);

    match read_result {
        Ok(None) => Ok(Child { pid }),
        Ok(Some(errno)) => {
            let _ = wait_for_pid(pid);
            Err(classify_exec_error(display_program, errno))
        }
        Err(error) => {
            let _ = wait_for_pid(pid);
            Err(CommandError::System {
                action: "read exec status pipe",
                error,
            })
        }
    }
}

fn set_process_group_in_parent(pid: Pid, process_group: ProcessGroup) {
    let result = match process_group {
        ProcessGroup::Inherit => return,
        ProcessGroup::New => {
            // SAFETY: both PIDs belong to the new child and its own new group.
            unsafe { libc::setpgid(pid.as_raw_pid(), pid.as_raw_pid()) }
        }
        ProcessGroup::Join(pgid) => {
            // SAFETY: values come from validated process and group identifiers.
            unsafe { libc::setpgid(pid.as_raw_pid(), pgid.as_raw_pid()) }
        }
    };
    // Parent and child both call setpgid to close the race. The child reports
    // its own failure; a parent-side EACCES means the child already exec'd.
    let _ = result;
}

fn classify_exec_error(program: OsString, errno: i32) -> CommandError {
    match errno {
        libc::ENOENT | libc::ENOTDIR => CommandError::NotFound {
            program,
            searched: false,
        },
        _ => CommandError::NotExecutable {
            program,
            error: io::Error::from_raw_os_error(errno),
        },
    }
}

fn read_exec_error(read_end: &OwnedFd) -> io::Result<Option<i32>> {
    let mut buffer = [0u8; std::mem::size_of::<i32>()];
    let mut filled = 0;
    while filled < buffer.len() {
        match rustix::io::read(read_end, &mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }

    if filled == 0 {
        Ok(None)
    } else if filled == buffer.len() {
        Ok(Some(i32::from_ne_bytes(buffer)))
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated exec error message",
        ))
    }
}

fn child_exec(
    read_fd: libc::c_int,
    write_fd: libc::c_int,
    program: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    process_group: ProcessGroup,
) -> ! {
    // SAFETY: read_fd is the parent's copy of the error-pipe read end; the
    // child must not keep it open.
    let _ = unsafe { libc::close(read_fd) };

    let group_result = match process_group {
        ProcessGroup::Inherit => Ok(()),
        ProcessGroup::New => setpgid_raw(0, 0),
        ProcessGroup::Join(pgid) => setpgid_raw(0, pgid.as_raw_pid()),
    };
    if let Err(errno) = group_result {
        child_fail(write_fd, errno);
    }

    // SAFETY: `program`, `argv`, and `envp` point to CStrings and pointer
    // arrays built before fork and kept alive by the parent stack frame.
    let result = unsafe { libc::execve(program, argv, envp) };
    let errno = if result == -1 {
        current_errno()
    } else {
        libc::EIO
    };
    child_fail(write_fd, errno);
}

fn setpgid_raw(pid: libc::pid_t, pgid: libc::pid_t) -> Result<(), i32> {
    // SAFETY: `setpgid` is an async-signal-safe process-group syscall.
    let result = unsafe { libc::setpgid(pid, pgid) };
    if result == 0 {
        Ok(())
    } else {
        Err(current_errno())
    }
}

fn child_fail(write_fd: libc::c_int, errno: i32) -> ! {
    let bytes = errno.to_ne_bytes();
    let mut written = 0;
    while written < bytes.len() {
        // SAFETY: the pointer and remaining length describe the valid tail of
        // `bytes`; the descriptor is the write end created before fork.
        let result = unsafe {
            libc::write(
                write_fd,
                bytes[written..].as_ptr().cast(),
                bytes.len() - written,
            )
        };
        if result > 0 {
            written += result as usize;
        } else if result == -1 && current_errno() == libc::EINTR {
            continue;
        } else {
            break;
        }
    }
    // SAFETY: `_exit` terminates the child without running parent handlers.
    unsafe { libc::_exit(126) };
}

/// Waits for one child, retrying on `EINTR`.
pub(crate) fn wait_pid(
    pid: Option<Pid>,
    options: WaitOptions,
) -> io::Result<Option<(Pid, WaitStatus)>> {
    rustix::process::waitpid(pid, options).map_err(io::Error::from)
}

/// Blocks until `pid` exits or is signaled, retrying on `EINTR`.
pub(crate) fn wait_for_pid(pid: Pid) -> io::Result<WaitStatus> {
    loop {
        match wait_pid(Some(pid), WaitOptions::empty()) {
            Ok(Some((_, status))) => return Ok(status),
            Ok(None) => {
                return Err(io::Error::other("waitpid returned no status"));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// Maps a wait status to the shell's exit status convention.
pub(crate) fn status_to_exit_code(status: WaitStatus) -> u8 {
    if let Some(code) = status.exit_status() {
        exit::truncate(i64::from(code))
    } else if let Some(signal) = status.terminating_signal() {
        exit::from_signal(signal)
    } else if let Some(signal) = status.stopping_signal() {
        exit::from_signal(signal)
    } else {
        exit::GENERAL
    }
}

/// Sends a signal to one process.
pub(crate) fn send_signal(pid: Pid, signal: i32) -> io::Result<()> {
    // SAFETY: `kill` only reads the passed process identifier and signal.
    let result = unsafe { libc::kill(pid.as_raw_pid(), signal) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Sends a signal to every process in a process group.
pub(crate) fn send_signal_to_group(pgid: Pid, signal: i32) -> io::Result<()> {
    // SAFETY: a negative PID targets the process group `pgid`.
    let result = unsafe { libc::kill(-pgid.as_raw_pid(), signal) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Returns the process group of `pid`.
pub(crate) fn getpgid(pid: Pid) -> io::Result<Pid> {
    rustix::process::getpgid(Some(pid)).map_err(io::Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("au-shell-test-{}-{label}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_mode(path: &Path, mode: u32, contents: &str) {
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn argv(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn spawn_test(
        values: &[&str],
        env: Option<&[OsString]>,
        process_group: ProcessGroup,
    ) -> Result<Child, CommandError> {
        let arguments = argv(values);
        let program = arguments[0].clone();
        spawn(program.as_os_str(), &arguments, env, process_group)
    }

    #[test]
    fn resolves_path_entries_and_falls_through_non_executable_candidates() {
        let temp = TempDir::new("resolve");
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();

        write_mode(&first.join("au-tool"), 0o644, "#!/bin/sh\nexit 0\n");
        let expected = second.join("au-tool");
        write_mode(&expected, 0o755, "#!/bin/sh\nexit 0\n");

        let path = std::env::join_paths([&first, &second]).unwrap();
        let resolved = resolve_command(OsStr::new("au-tool"), Some(path.as_os_str())).unwrap();
        assert_eq!(resolved, expected);
    }

    #[test]
    fn resolve_reports_not_found_and_not_executable() {
        let temp = TempDir::new("resolve-errors");
        let nonexec = temp.path().join("blocked");
        write_mode(&nonexec, 0o644, "#!/bin/sh\nexit 0\n");

        let path = OsString::from(temp.path().as_os_str());
        let error = resolve_command(OsStr::new("blocked"), Some(path.as_os_str())).unwrap_err();
        assert_eq!(error.exit_code(), exit::CANNOT_EXECUTE);
        assert!(error.message().contains("Permission denied"));

        let error = resolve_command(OsStr::new("missing"), Some(path.as_os_str())).unwrap_err();
        assert_eq!(error.exit_code(), exit::NOT_FOUND);
        assert_eq!(error.message(), "missing: command not found");
    }

    #[test]
    fn resolve_preserves_slashes_non_utf8_names_and_rejects_nul() {
        let direct = resolve_command(OsStr::new("./not-checked"), None).unwrap();
        assert_eq!(direct, PathBuf::from("./not-checked"));

        let temp = TempDir::new("non-utf8");
        let name = OsString::from_vec(vec![b'a', b'u', b'-', 0xff]);
        let expected = temp.path().join(&name);
        write_mode(&expected, 0o755, "#!/bin/sh\nexit 0\n");
        let path = OsString::from(temp.path().as_os_str());
        assert_eq!(
            resolve_command(&name, Some(path.as_os_str())).unwrap(),
            expected
        );

        let bad = OsString::from_vec(vec![b'a', 0, b'b']);
        let error = resolve_command(&bad, None).unwrap_err();
        assert_eq!(error.exit_code(), exit::CANNOT_EXECUTE);
        assert!(error.message().contains("NUL"));
    }

    #[test]
    fn spawn_reports_exit_and_signal_statuses() {
        let child = spawn_test(&["/bin/sh", "-c", "exit 7"], None, ProcessGroup::Inherit).unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.exit_status(), Some(7));
        assert_eq!(status_to_exit_code(status), 7);

        let child = spawn_test(
            &["/bin/sh", "-c", "kill -TERM $$"],
            None,
            ProcessGroup::Inherit,
        )
        .unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.terminating_signal(), Some(libc::SIGTERM));
        assert_eq!(
            status_to_exit_code(status),
            exit::from_signal(libc::SIGTERM)
        );
    }

    #[test]
    fn spawn_reports_missing_and_non_executable_commands() {
        let error = spawn_test(
            &["/definitely/not/au-shell/missing"],
            None,
            ProcessGroup::Inherit,
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), exit::NOT_FOUND);
        assert_eq!(
            error.message(),
            format!(
                "/definitely/not/au-shell/missing: {}",
                os_error_message(libc::ENOENT)
            )
        );

        let temp = TempDir::new("spawn-errors");
        let blocked = temp.path().join("blocked");
        write_mode(&blocked, 0o644, "#!/bin/sh\nexit 0\n");
        let program = blocked.as_os_str().to_os_string();
        let arguments = [program.clone()];
        let error = spawn(&program, &arguments, None, ProcessGroup::Inherit).unwrap_err();
        assert_eq!(error.exit_code(), exit::CANNOT_EXECUTE);
        assert_eq!(
            error.message(),
            format!(
                "{}: {}",
                program.to_string_lossy(),
                os_error_message(libc::EACCES)
            )
        );
    }

    #[test]
    fn spawn_rejects_nul_bytes_without_panicking() {
        let arguments = vec![
            OsString::from("/bin/echo"),
            OsString::from_vec(b"bad\0argument".to_vec()),
        ];
        let program = arguments[0].clone();
        let error =
            spawn(program.as_os_str(), &arguments, None, ProcessGroup::Inherit).unwrap_err();
        assert_eq!(error.exit_code(), exit::CANNOT_EXECUTE);
        assert!(error.message().contains("NUL"));
    }

    #[test]
    fn spawn_applies_environment_overrides() {
        let temp = TempDir::new("env");
        let output = temp.path().join("output");
        let environment = [OsString::from("AU_ENV_TEST=from-parent")];
        let arguments = vec![
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("printf %s \"$AU_ENV_TEST\" > \"$1\""),
            OsString::from("sh"),
            output.as_os_str().to_os_string(),
        ];
        let program = arguments[0].clone();
        let child = spawn(
            program.as_os_str(),
            &arguments,
            Some(&environment),
            ProcessGroup::Inherit,
        )
        .unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.exit_status(), Some(0));
        assert_eq!(fs::read_to_string(output).unwrap(), "from-parent");
    }

    #[test]
    fn new_and_joined_process_groups_can_be_signaled_together() {
        let leader = spawn_test(&["/bin/sleep", "5"], None, ProcessGroup::New).unwrap();
        let leader_pid = leader.pid();
        assert_eq!(getpgid(leader_pid).unwrap(), leader_pid);

        let follower =
            spawn_test(&["/bin/sleep", "5"], None, ProcessGroup::Join(leader_pid)).unwrap();
        assert_eq!(getpgid(follower.pid()).unwrap(), leader_pid);

        send_signal(leader_pid, libc::SIGKILL).unwrap();
        assert_eq!(
            leader.wait().unwrap().terminating_signal(),
            Some(libc::SIGKILL)
        );

        let leader = spawn_test(&["/bin/sleep", "5"], None, ProcessGroup::New).unwrap();
        let leader_pid = leader.pid();
        let follower =
            spawn_test(&["/bin/sleep", "5"], None, ProcessGroup::Join(leader_pid)).unwrap();
        send_signal_to_group(leader_pid, libc::SIGKILL).unwrap();
        assert_eq!(
            leader.wait().unwrap().terminating_signal(),
            Some(libc::SIGKILL)
        );
        assert_eq!(
            follower.wait().unwrap().terminating_signal(),
            Some(libc::SIGKILL)
        );
    }
}
