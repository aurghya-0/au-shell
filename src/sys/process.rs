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
use crate::sys::fd::{CLOSE_FD, FdAction};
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
    Redirection {
        fd: i32,
        error: io::Error,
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
            Self::Redirection { .. } | Self::System { .. } => exit::GENERAL,
        }
    }

    /// Message for standard error, without the leading `aush: ` prefix.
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
            Self::Redirection { fd, error } => {
                format!("{fd}: {}", io_error_message(error))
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
    spawn_with_redirections(program, argv, env, process_group, &[])
}

/// Like [`spawn`], applying ordered descriptor actions in the child before exec.
pub(crate) fn spawn_with_redirections(
    program: &OsStr,
    argv: &[OsString],
    env: Option<&[OsString]>,
    process_group: ProcessGroup,
    redirections: &[FdAction],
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
        let child_spec = ExecChildSpec {
            program: program_c.as_ptr(),
            argv: argv_ptrs.as_ptr(),
            envp: env_ptrs.as_ptr(),
            process_group,
            redirections: redirections.as_ptr(),
            redirection_count: redirections.len(),
        };
        child_exec(read_end.as_raw_fd(), write_end.as_raw_fd(), &child_spec);
    }

    // SAFETY: checked above that fork returned a positive child PID.
    let pid = unsafe { Pid::from_raw_unchecked(pid_raw) };
    set_process_group_in_parent(pid, process_group);
    drop(write_end);

    let read_result = read_exec_error(&read_end);
    drop(read_end);

    match read_result {
        Ok(None) => Ok(Child { pid }),
        Ok(Some(report)) => {
            let _ = wait_for_pid(pid);
            Err(classify_child_error(display_program, report))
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

const REPORT_EXEC: u8 = 1;
const REPORT_REDIRECT: u8 = 2;
const REPORT_GROUP: u8 = 3;
const REPORT_LEN: usize = 9;

#[derive(Debug, Clone, Copy)]
struct ChildReport {
    kind: u8,
    fd: i32,
    errno: i32,
}

fn classify_child_error(program: OsString, report: ChildReport) -> CommandError {
    match report.kind {
        REPORT_REDIRECT => CommandError::Redirection {
            fd: report.fd,
            error: io::Error::from_raw_os_error(report.errno),
        },
        REPORT_GROUP => CommandError::System {
            action: "set process group",
            error: io::Error::from_raw_os_error(report.errno),
        },
        _ => classify_exec_error(program, report.errno),
    }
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

fn read_exec_error(read_end: &OwnedFd) -> io::Result<Option<ChildReport>> {
    let mut buffer = [0u8; REPORT_LEN];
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
        Ok(Some(ChildReport {
            kind: buffer[0],
            fd: i32::from_ne_bytes([buffer[1], buffer[2], buffer[3], buffer[4]]),
            errno: i32::from_ne_bytes([buffer[5], buffer[6], buffer[7], buffer[8]]),
        }))
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated exec error message",
        ))
    }
}

struct ExecChildSpec {
    program: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    process_group: ProcessGroup,
    redirections: *const FdAction,
    redirection_count: usize,
}

fn child_exec(read_fd: libc::c_int, write_fd: libc::c_int, spec: &ExecChildSpec) -> ! {
    // SAFETY: read_fd is the parent's copy of the error-pipe read end; the
    // child must not keep it open.
    let _ = unsafe { libc::close(read_fd) };

    let group_result = match spec.process_group {
        ProcessGroup::Inherit => Ok(()),
        ProcessGroup::New => setpgid_raw(0, 0),
        ProcessGroup::Join(pgid) => setpgid_raw(0, pgid.as_raw_pid()),
    };
    if let Err(errno) = group_result {
        child_fail(write_fd, REPORT_GROUP, -1, errno);
    }

    for index in 0..spec.redirection_count {
        // SAFETY: the caller keeps the action slice alive across fork and
        // `index` is within its length.
        let action = unsafe { *spec.redirections.add(index) };
        if action.src == CLOSE_FD {
            // SAFETY: closing a descriptor is async-signal-safe; closing an
            // already-closed destination is treated as success.
            let result = unsafe { libc::close(action.dst) };
            if result == -1 {
                let errno = current_errno();
                if errno != libc::EBADF {
                    child_fail(write_fd, REPORT_REDIRECT, action.dst, errno);
                }
            }
        } else {
            // SAFETY: `dup2` validates descriptors and is async-signal-safe.
            if unsafe { libc::dup2(action.src, action.dst) } == -1 {
                child_fail(write_fd, REPORT_REDIRECT, action.dst, current_errno());
            }
        }
    }

    // SAFETY: `program`, `argv`, and `envp` point to CStrings and pointer
    // arrays built before fork and kept alive by the parent stack frame.
    let result = unsafe { libc::execve(spec.program, spec.argv, spec.envp) };
    let errno = if result == -1 {
        current_errno()
    } else {
        libc::EIO
    };
    child_fail(write_fd, REPORT_EXEC, -1, errno);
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

fn child_fail(write_fd: libc::c_int, kind: u8, fd: i32, errno: i32) -> ! {
    let mut bytes = [0u8; REPORT_LEN];
    bytes[0] = kind;
    bytes[1..5].copy_from_slice(&fd.to_ne_bytes());
    bytes[5..9].copy_from_slice(&errno.to_ne_bytes());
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

/// Outcome of a raw fork.
pub(crate) enum ForkOutcome {
    Parent(Pid),
    Child,
}

/// Forks the current process. The child returns normally and must eventually
/// call [`exit_process`] or exec; it must not unwind through parent destructors.
pub(crate) fn fork_process() -> io::Result<ForkOutcome> {
    // SAFETY: `fork` has no Rust-side preconditions. The caller is single-
    // threaded and handles the child branch without returning to the parent.
    let raw = unsafe { libc::fork() };
    if raw < 0 {
        Err(io::Error::last_os_error())
    } else if raw == 0 {
        Ok(ForkOutcome::Child)
    } else {
        // SAFETY: fork returned a positive child PID.
        Ok(ForkOutcome::Parent(unsafe { Pid::from_raw_unchecked(raw) }))
    }
}

/// Terminates the current process immediately without running destructors.
pub(crate) fn exit_process(status: u8) -> ! {
    // SAFETY: `_exit` is async-signal-safe and terminates this process.
    unsafe { libc::_exit(i32::from(status)) }
}

/// Moves a child into the requested process group (parent-side call).
pub(crate) fn parent_set_process_group(pid: Pid, group: ProcessGroup) -> io::Result<()> {
    let result = match group {
        ProcessGroup::Inherit => return Ok(()),
        ProcessGroup::New => {
            // SAFETY: both identifiers are process and group IDs from this spawn.
            unsafe { libc::setpgid(pid.as_raw_pid(), pid.as_raw_pid()) }
        }
        ProcessGroup::Join(pgid) => {
            // SAFETY: both identifiers come from a live process and its group.
            unsafe { libc::setpgid(pid.as_raw_pid(), pgid.as_raw_pid()) }
        }
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Moves the calling child into the requested process group (child-side call).
pub(crate) fn child_set_process_group(group: ProcessGroup) -> io::Result<()> {
    let result = match group {
        ProcessGroup::Inherit => return Ok(()),
        ProcessGroup::New => {
            // SAFETY: `setpgid(0, 0)` places the calling process in a new group.
            unsafe { libc::setpgid(0, 0) }
        }
        ProcessGroup::Join(pgid) => {
            // SAFETY: joining an existing live group is a valid setpgid call.
            unsafe { libc::setpgid(0, pgid.as_raw_pid()) }
        }
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Returns true when `path` names an executable regular file.
pub(crate) fn is_executable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && check_access_x(path).is_ok(),
        Err(_) => false,
    }
}

/// Replaces the current process with `program` without forking.
///
/// Returns the exec failure instead of returning normally.
pub(crate) fn exec_current(program: &OsStr, argv: &[OsString], env: &[OsString]) -> CommandError {
    let display_program = argv
        .first()
        .cloned()
        .unwrap_or_else(|| program.to_os_string());

    if argv.is_empty() {
        return CommandError::InvalidArgument {
            program: display_program,
            reason: "missing argv[0]",
        };
    }

    let invalid = |reason: &'static str| CommandError::InvalidArgument {
        program: display_program.clone(),
        reason,
    };

    let program_c = match CString::new(program.as_bytes()) {
        Ok(value) => value,
        Err(_) => return invalid("contains NUL byte"),
    };
    let mut argv_c = Vec::with_capacity(argv.len());
    for argument in argv {
        match CString::new(argument.as_bytes()) {
            Ok(value) => argv_c.push(value),
            Err(_) => return invalid("argument contains NUL byte"),
        }
    }
    let mut env_c = Vec::with_capacity(env.len());
    for entry in env {
        match CString::new(entry.as_bytes()) {
            Ok(value) => env_c.push(value),
            Err(_) => return invalid("environment entry contains NUL byte"),
        }
    }

    let mut argv_ptrs: Vec<*const libc::c_char> = argv_c.iter().map(|arg| arg.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let mut env_ptrs: Vec<*const libc::c_char> = env_c.iter().map(|entry| entry.as_ptr()).collect();
    env_ptrs.push(std::ptr::null());

    // SAFETY: program, argv, and envp point to live NUL-terminated arrays.
    let result = unsafe { libc::execve(program_c.as_ptr(), argv_ptrs.as_ptr(), env_ptrs.as_ptr()) };
    let errno = if result == -1 {
        io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO)
    } else {
        libc::EIO
    };
    classify_exec_error(display_program, errno)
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
                std::env::temp_dir().join(format!("aush-test-{}-{label}", std::process::id()));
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

        write_mode(&first.join("aush-tool"), 0o644, "#!/bin/sh\nexit 0\n");
        let expected = second.join("aush-tool");
        write_mode(&expected, 0o755, "#!/bin/sh\nexit 0\n");

        let path = std::env::join_paths([&first, &second]).unwrap();
        let resolved = resolve_command(OsStr::new("aush-tool"), Some(path.as_os_str())).unwrap();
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
            &["/definitely/not/aush/missing"],
            None,
            ProcessGroup::Inherit,
        )
        .unwrap_err();
        assert_eq!(error.exit_code(), exit::NOT_FOUND);
        assert_eq!(
            error.message(),
            format!(
                "/definitely/not/aush/missing: {}",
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
