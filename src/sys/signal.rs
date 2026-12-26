//! Signal-safe self-pipe wakeups.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};

use crate::sys::{create_pipe, current_errno, set_errno};

const MAX_SIGNAL: usize = 64;

static WAKEUP_WRITE_FD: AtomicI32 = AtomicI32::new(-1);
static PENDING: [AtomicBool; MAX_SIGNAL + 1] = [const { AtomicBool::new(false) }; MAX_SIGNAL + 1];

extern "C" fn signal_handler(signal: libc::c_int) {
    let saved_errno = current_errno();
    if signal > 0 && signal as usize <= MAX_SIGNAL {
        PENDING[signal as usize].store(true, Ordering::Relaxed);
    }

    let fd = WAKEUP_WRITE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = signal as u8;
        // SAFETY: `write` is async-signal-safe; `byte` is valid for one byte
        // and the descriptor is a nonblocking self-pipe write end.
        let _ = unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
    }
    set_errno(saved_errno);
}

/// A single process-wide self-pipe listener for selected signals.
///
/// Handlers only set an atomic flag and write one byte to the pipe. Dropping
/// the listener restores the previous signal actions and clears pending flags.
pub(crate) struct SignalListener {
    read: OwnedFd,
    _write: OwnedFd,
    signals: Vec<i32>,
    old_actions: Vec<(i32, libc::sigaction)>,
}

impl SignalListener {
    /// Installs handlers for `signals` and claims the process-wide self-pipe.
    pub(crate) fn install(signals: &[i32]) -> io::Result<Self> {
        if signals.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "at least one signal is required",
            ));
        }

        let mut unique = Vec::with_capacity(signals.len());
        for &signal in signals {
            if signal <= 0 || signal as usize > MAX_SIGNAL {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "signal number is out of range",
                ));
            }
            if !unique.contains(&signal) {
                unique.push(signal);
            }
        }

        let (read_end, write_end) = create_pipe(true, true)?;
        if WAKEUP_WRITE_FD
            .compare_exchange(
                -1,
                write_end.as_raw_fd(),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "a signal listener is already installed",
            ));
        }

        for &signal in &unique {
            PENDING[signal as usize].store(false, Ordering::SeqCst);
        }

        let mut old_actions = Vec::with_capacity(unique.len());
        for &signal in &unique {
            match install_handler(signal) {
                Ok(old) => old_actions.push((signal, old)),
                Err(error) => {
                    for (installed, old) in old_actions.iter().rev() {
                        // SAFETY: `old` is the action returned by `sigaction`
                        // when this listener installed the handler.
                        let _ = unsafe { libc::sigaction(*installed, old, std::ptr::null_mut()) };
                    }
                    WAKEUP_WRITE_FD.store(-1, Ordering::SeqCst);
                    return Err(error);
                }
            }
        }

        Ok(Self {
            read: read_end,
            _write: write_end,
            signals: unique,
            old_actions,
        })
    }

    /// Waits for a registered signal, or returns an empty vector on timeout.
    pub(crate) fn wait(&self, timeout: Option<Duration>) -> io::Result<Vec<i32>> {
        let deadline = timeout.map(|duration| Instant::now() + duration);
        let mut first = true;

        loop {
            let remaining = match deadline {
                Some(end) => {
                    let now = Instant::now();
                    if !first && now >= end {
                        return Ok(Vec::new());
                    }
                    Some(end.saturating_duration_since(now))
                }
                None => None,
            };
            first = false;

            match poll_readable(&self.read, remaining) {
                Ok(true) => {
                    self.drain()?;
                    let ready = self.take_pending();
                    if !ready.is_empty() {
                        return Ok(ready);
                    }
                }
                Ok(false) => return Ok(Vec::new()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    let ready = self.take_pending();
                    if !ready.is_empty() {
                        self.drain()?;
                        return Ok(ready);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn drain(&self) -> io::Result<()> {
        let mut buffer = [0u8; 64];
        loop {
            match rustix::io::read(&self.read, &mut buffer[..]) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn take_pending(&self) -> Vec<i32> {
        let mut ready = Vec::new();
        for &signal in &self.signals {
            if PENDING[signal as usize].swap(false, Ordering::SeqCst) {
                ready.push(signal);
            }
        }
        ready
    }
}

impl Drop for SignalListener {
    fn drop(&mut self) {
        for (signal, old) in self.old_actions.drain(..).rev() {
            // SAFETY: `old` is the action that preceded this listener's handler.
            let _ = unsafe { libc::sigaction(signal, &old, std::ptr::null_mut()) };
        }
        WAKEUP_WRITE_FD.store(-1, Ordering::SeqCst);
        for &signal in &self.signals {
            PENDING[signal as usize].store(false, Ordering::SeqCst);
        }
    }
}

fn install_handler(signal: i32) -> io::Result<libc::sigaction> {
    // SAFETY: all-zero bytes are valid for C `sigaction` before initialization.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = signal_handler as *const () as usize;
    action.sa_flags = 0;

    // SAFETY: `action.sa_mask` is a valid sigset_t owned by this function.
    unsafe { libc::sigemptyset(&mut action.sa_mask) };

    // SAFETY: `action` is initialized; `old` is an output parameter.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: `signal` is a valid signal number and both pointers are valid.
    let result = unsafe { libc::sigaction(signal, &action, &mut old) };
    if result == 0 {
        Ok(old)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn poll_readable(fd: &OwnedFd, timeout: Option<Duration>) -> io::Result<bool> {
    let mut fds = [PollFd::new(fd, PollFlags::IN)];
    let timespec = timeout.map(|duration| Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: duration.subsec_nanos() as _,
    });
    let ready = rustix::event::poll(&mut fds, timespec.as_ref())?;
    Ok(ready > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listener_wakes_on_signal_drains_and_restores() {
        assert!(SignalListener::install(&[]).is_err());
        assert!(SignalListener::install(&[0]).is_err());
        assert!(SignalListener::install(&[libc::SIGKILL]).is_err());

        let listener = SignalListener::install(&[libc::SIGUSR1]).unwrap();
        assert!(matches!(
            SignalListener::install(&[libc::SIGUSR2]),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists
        ));

        // SAFETY: `raise` sends a signal to the calling thread; the installed
        // handler is async-signal-safe.
        let result = unsafe { libc::raise(libc::SIGUSR1) };
        assert_eq!(result, 0);

        let ready = listener.wait(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(ready, vec![libc::SIGUSR1]);

        let ready = listener.wait(Some(Duration::from_millis(20))).unwrap();
        assert!(ready.is_empty());

        drop(listener);
        let listener = SignalListener::install(&[libc::SIGUSR2]).unwrap();
        drop(listener);
    }
}
