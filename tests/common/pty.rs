//! Minimal PTY harness for interactive integration tests.

#![allow(unsafe_code)]

use std::ffi::{CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

pub struct PtySession {
    master: OwnedFd,
    pid: libc::pid_t,
    transcript: Vec<u8>,
    reaped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitOutcome {
    status: i32,
}

impl ExitOutcome {
    pub fn exit_code(self) -> Option<i32> {
        if libc::WIFEXITED(self.status) {
            Some(libc::WEXITSTATUS(self.status))
        } else {
            None
        }
    }

    pub fn signal(self) -> Option<i32> {
        if libc::WIFSIGNALED(self.status) {
            Some(libc::WTERMSIG(self.status))
        } else {
            None
        }
    }
}

impl PtySession {
    /// Starts `program` attached to a new pseudo-terminal with a controlling tty.
    pub fn spawn(
        program: &OsStr,
        args: &[OsString],
        env: &[(OsString, OsString)],
        cwd: &Path,
    ) -> io::Result<Self> {
        let program_c = CString::new(program.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "program contains NUL"))?;
        let cwd_c = CString::new(cwd.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "cwd contains NUL"))?;

        let mut argv_c = Vec::with_capacity(args.len() + 1);
        argv_c.push(
            CString::new(program.as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "argv contains NUL"))?,
        );
        for arg in args {
            argv_c.push(CString::new(arg.as_bytes()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "argument contains NUL")
            })?);
        }
        let mut argv_ptrs: Vec<*const libc::c_char> =
            argv_c.iter().map(|arg| arg.as_ptr()).collect();
        argv_ptrs.push(ptr::null());

        let mut env_c = Vec::with_capacity(env.len());
        for (key, value) in env {
            let mut bytes = key.as_bytes().to_vec();
            bytes.push(b'=');
            bytes.extend_from_slice(value.as_bytes());
            env_c.push(CString::new(bytes).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "environment contains NUL")
            })?);
        }
        let mut env_ptrs: Vec<*const libc::c_char> =
            env_c.iter().map(|entry| entry.as_ptr()).collect();
        env_ptrs.push(ptr::null());

        let mut master_fd = -1;
        let mut slave_fd = -1;
        let window = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let result = open_pty(&mut master_fd, &mut slave_fd, &window);
        if result != 0 {
            return Err(io::Error::last_os_error());
        }

        // SAFETY: openpty succeeded with valid non-negative descriptors.
        let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
        // SAFETY: openpty succeeded with valid non-negative descriptors.
        let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };

        // SAFETY: fork has no Rust-side preconditions. The child branch only
        // performs async-signal-safe syscalls and never returns.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            child_setup_and_exec(
                master.as_raw_fd(),
                slave.as_raw_fd(),
                program_c.as_ptr(),
                argv_ptrs.as_ptr(),
                env_ptrs.as_ptr(),
                cwd_c.as_ptr(),
            );
        }

        drop(slave);
        Ok(Self {
            master,
            pid,
            transcript: Vec::new(),
            reaped: false,
        })
    }

    pub fn transcript(&self) -> &[u8] {
        &self.transcript
    }

    pub fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut written = 0;
        while written < bytes.len() {
            // SAFETY: the descriptor is owned by this session and the slice
            // pointer is valid for the supplied length.
            let result = unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    bytes[written..].as_ptr().cast(),
                    bytes.len() - written,
                )
            };
            if result > 0 {
                written += result as usize;
            } else if result == -1 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "PTY write returned zero",
                ));
            }
        }
        Ok(())
    }

    pub fn wait_for(&mut self, needle: &[u8], timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if contains(&self.transcript, needle) {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "timed out waiting for {:?}; transcript: {}",
                        String::from_utf8_lossy(needle),
                        String::from_utf8_lossy(&self.transcript)
                    ),
                ));
            }

            match self.poll_readable(deadline.saturating_duration_since(now)) {
                Ok(true) => {
                    if self.read_available()? == 0 {
                        return if contains(&self.transcript, needle) {
                            Ok(())
                        } else {
                            Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                format!(
                                    "PTY closed before {:?}; transcript: {}",
                                    String::from_utf8_lossy(needle),
                                    String::from_utf8_lossy(&self.transcript)
                                ),
                            ))
                        };
                    }
                }
                Ok(false) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for PTY output",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    pub fn wait_for_eof(&mut self, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "timed out waiting for PTY EOF; transcript: {}",
                        String::from_utf8_lossy(&self.transcript)
                    ),
                ));
            }

            match self.poll_readable(deadline.saturating_duration_since(now)) {
                Ok(true) => {
                    if self.read_available()? == 0 {
                        return Ok(());
                    }
                }
                Ok(false) => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for PTY EOF",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    pub fn wait(mut self) -> io::Result<ExitOutcome> {
        let mut status = 0;
        loop {
            // SAFETY: `pid` is the unreaped child created by this session.
            let result = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if result == -1 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            break;
        }
        self.reaped = true;
        Ok(ExitOutcome { status })
    }

    fn poll_readable(&self, timeout: Duration) -> io::Result<bool> {
        let timeout_ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        let mut poll_fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd is provided for the duration of the call.
        let result = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result > 0)
        }
    }

    fn read_available(&mut self) -> io::Result<usize> {
        let mut buffer = [0u8; 4096];
        // SAFETY: the buffer is valid for its full length and the master
        // descriptor is owned by this session.
        let result = unsafe {
            libc::read(
                self.master.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if result > 0 {
            let count = result as usize;
            self.transcript.extend_from_slice(&buffer[..count]);
            Ok(count)
        } else if result == 0 {
            Ok(0)
        } else {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EIO) {
                Ok(0)
            } else {
                Err(error)
            }
        }
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        // The child is a session and process-group leader after setsid().
        // SAFETY: negative pid targets the child's process group, and the
        // following waitpid reaps the child.
        unsafe {
            libc::kill(-self.pid, libc::SIGKILL);
            libc::kill(self.pid, libc::SIGKILL);
        }
        let mut status = 0;
        loop {
            // SAFETY: self.pid is the child owned by this harness.
            let result = unsafe { libc::waitpid(self.pid, &mut status, 0) };
            if result == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        self.reaped = true;
    }
}

fn child_setup_and_exec(
    master_fd: libc::c_int,
    slave_fd: libc::c_int,
    program: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    cwd: *const libc::c_char,
) -> ! {
    // SAFETY: the child must not keep the parent's master descriptor.
    let _ = unsafe { libc::close(master_fd) };

    // SAFETY: setsid and ioctl are async-signal-safe; slave_fd is valid.
    if unsafe { libc::setsid() } == -1 {
        child_fail(slave_fd);
    }
    // SAFETY: TIOCSCTTY acquires the slave as the new session's controlling tty.
    if unsafe { libc::ioctl(slave_fd, TIOCSCTTY as _, 0) } == -1 {
        child_fail(slave_fd);
    }
    for target in 0..=2 {
        // SAFETY: dup2 duplicates the valid slave descriptor to standard fds.
        if unsafe { libc::dup2(slave_fd, target) } == -1 {
            child_fail(slave_fd);
        }
    }
    if slave_fd > 2 {
        // SAFETY: the duplicated standard descriptors remain open.
        let _ = unsafe { libc::close(slave_fd) };
    }

    // SAFETY: cwd is a valid NUL-terminated path prepared by the parent.
    if unsafe { libc::chdir(cwd) } == -1 {
        child_fail(2);
    }
    // SAFETY: program, argv, and envp point to CStrings and pointer arrays
    // prepared before fork and kept alive in the parent stack frame.
    unsafe { libc::execve(program, argv, envp) };
    child_fail(2);
}

fn child_fail(fd: libc::c_int) -> ! {
    static MESSAGE: &[u8] = b"pty child setup or exec failed\n";
    // SAFETY: write is async-signal-safe; fd is a valid slave or std descriptor.
    let _ = unsafe { libc::write(fd, MESSAGE.as_ptr().cast(), MESSAGE.len()) };
    // SAFETY: terminate the child without running parent handlers.
    unsafe { libc::_exit(127) }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const TIOCSCTTY: libc::c_ulong = libc::TIOCSCTTY as libc::c_ulong;

#[cfg(any(target_os = "macos", target_os = "ios"))]
const TIOCSCTTY: libc::c_ulong = 0x2000_7461;

#[cfg(any(target_os = "linux", target_os = "android"))]
fn open_pty(
    master: &mut libc::c_int,
    slave: &mut libc::c_int,
    window: &libc::winsize,
) -> libc::c_int {
    // SAFETY: openpty writes the descriptor outputs and reads the window size.
    unsafe { libc::openpty(master, slave, ptr::null_mut(), ptr::null(), window) }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn open_pty(
    master: &mut libc::c_int,
    slave: &mut libc::c_int,
    window: &libc::winsize,
) -> libc::c_int {
    // SAFETY: openpty reads the window size; Apple's binding uses a non-const
    // pointer even though the call does not mutate it.
    unsafe {
        libc::openpty(
            master,
            slave,
            ptr::null_mut(),
            ptr::null_mut(),
            window as *const libc::winsize as *mut libc::winsize,
        )
    }
}
