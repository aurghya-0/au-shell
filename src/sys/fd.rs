//! Audited file-descriptor operations for redirection and pipelines.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

use rustix::io::{FdFlags, fcntl_setfd};

/// Sentinel source descriptor meaning "close the destination fd".
pub(crate) const CLOSE_FD: RawFd = -1;

/// A single descriptor action applied in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FdAction {
    /// Source fd, or `CLOSE_FD` to close `dst`.
    pub(crate) src: RawFd,
    /// Destination fd.
    pub(crate) dst: RawFd,
}

/// Opens a file for `<`.
pub(crate) fn open_input(path: &OsStr) -> io::Result<File> {
    File::open(path)
}

/// Opens a file for `>`, `>|`, or `>>`.
pub(crate) fn open_output(path: &OsStr, append: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).mode(0o666);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    options.open(path)
}

/// Opens a file for `<>`.
pub(crate) fn open_read_write(path: &OsStr) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(true)
        .mode(0o666)
        .open(path)
}

/// Duplicates `fd` to a descriptor at least `min` and sets close-on-exec.
pub(crate) fn duplicate_cloexec(fd: RawFd, min: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: `fd` may be any descriptor; `fcntl(F_DUPFD)` validates it and
    // returns a new descriptor that this function takes ownership of.
    let new_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD, min) };
    if new_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fcntl` returned a fresh non-negative descriptor owned here.
    let owned = unsafe { OwnedFd::from_raw_fd(new_fd) };
    fcntl_setfd(&owned, FdFlags::CLOEXEC).map_err(io::Error::from)?;
    Ok(owned)
}

/// Moves an opened `File` to a descriptor at least `min`, closing the
/// original descriptor, and sets close-on-exec.
pub(crate) fn relocate_file(file: File, min: RawFd) -> io::Result<OwnedFd> {
    duplicate_cloexec(file.as_raw_fd(), min)
}

/// Applies a descriptor action (`dup2` or close). Closing an already-closed fd
/// is treated as success.
pub(crate) fn apply_action(action: FdAction) -> io::Result<()> {
    if action.src == CLOSE_FD {
        // SAFETY: `close` only uses the integer descriptor and ignores EINTR.
        let result = unsafe { libc::close(action.dst) };
        if result == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EBADF) {
            Ok(())
        } else {
            Err(error)
        }
    } else {
        // SAFETY: `dup2` validates both descriptor numbers and duplicates the
        // source onto the requested destination with close-on-exec cleared.
        let result = unsafe { libc::dup2(action.src, action.dst) };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

/// Closes a raw descriptor, ignoring EBADF.
pub(crate) fn close_raw(fd: RawFd) {
    // SAFETY: closing any descriptor is valid; EBADF is ignored.
    let _ = unsafe { libc::close(fd) };
}

/// Writes all bytes to a raw descriptor without buffering.
pub(crate) fn write_all(fd: RawFd, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: the slice pointer and length describe readable memory and
        // `write` validates the descriptor.
        let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if written > 0 {
            bytes = &bytes[written as usize..];
        } else if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write returned zero bytes",
            ));
        } else {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }
    Ok(())
}
