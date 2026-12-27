//! Audited Unix system wrappers.
//!
//! All `unsafe` code in the crate lives in this module tree. Each block carries
//! a `SAFETY` comment describing the invariant it relies on.

#![allow(unsafe_code)]
#![allow(dead_code)] // Some tested primitives are consumed by later phases.

pub(crate) mod fd;
pub(crate) mod process;
pub(crate) mod signal;
pub(crate) mod temp;
pub(crate) mod user;

use std::io;
use std::os::fd::OwnedFd;

use rustix::io::{FdFlags, fcntl_setfd, ioctl_fionbio};

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
compile_error!("aush currently supports Linux and macOS only");

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn errno_location() -> *mut libc::c_int {
    // SAFETY: `__errno_location` returns the calling thread's errno pointer.
    unsafe { libc::__errno_location() }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
unsafe fn errno_location() -> *mut libc::c_int {
    // SAFETY: `__error` returns the calling thread's errno pointer.
    unsafe { libc::__error() }
}

/// Reads the calling thread's errno.
pub(crate) fn current_errno() -> i32 {
    // SAFETY: errno_location returns a valid pointer for this thread.
    unsafe { *errno_location() }
}

/// Restores the calling thread's errno, used inside signal handlers.
pub(crate) fn set_errno(value: i32) {
    // SAFETY: errno_location returns a valid pointer for this thread.
    unsafe { *errno_location() = value };
}

/// Formats an OS error number without Rust's `(os error N)` suffix.
pub(crate) fn os_error_message(errno: i32) -> String {
    let mut buffer = [0 as libc::c_char; 256];
    // SAFETY: `buffer` is writable for its full length; `strerror_r` fills it
    // with a NUL-terminated message on success and returns 0.
    let result = unsafe { libc::strerror_r(errno, buffer.as_mut_ptr(), buffer.len()) };
    if result != 0 {
        return format!("OS error {errno}");
    }
    let bytes: Vec<u8> = buffer
        .iter()
        .take_while(|&&byte| byte != 0)
        .flat_map(|&byte| byte.to_ne_bytes())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Formats an `io::Error`, using the raw OS message when one is available.
pub(crate) fn io_error_message(error: &io::Error) -> String {
    error
        .raw_os_error()
        .map(os_error_message)
        .unwrap_or_else(|| error.to_string())
}

/// Creates a pipe with the requested descriptor flags.
///
/// Flags are set before the descriptors are returned. The runtime is
/// single-threaded, so there is no concurrent fork between `pipe` and `fcntl`.
pub(crate) fn create_pipe(cloexec: bool, nonblocking: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let (read_end, write_end) = rustix::pipe::pipe()?;
    if cloexec {
        fcntl_setfd(&read_end, FdFlags::CLOEXEC)?;
        fcntl_setfd(&write_end, FdFlags::CLOEXEC)?;
    }
    if nonblocking {
        ioctl_fionbio(&read_end, true)?;
        ioctl_fionbio(&write_end, true)?;
    }
    Ok((read_end, write_end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn pipe_flags_are_applied() {
        let (read_end, write_end) = create_pipe(true, true).unwrap();

        assert!(fcntl_getfd_for_test(&read_end).contains(rustix::io::FdFlags::CLOEXEC));
        assert!(fcntl_getfd_for_test(&write_end).contains(rustix::io::FdFlags::CLOEXEC));

        let mut buffer = [0u8; 1];
        let error = rustix::io::read(&read_end, &mut buffer[..]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    fn fcntl_getfd_for_test(fd: &impl AsFd) -> rustix::io::FdFlags {
        rustix::io::fcntl_getfd(fd).unwrap()
    }
}
