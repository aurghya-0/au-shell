//! User database lookup for tilde expansion.

use std::ffi::CStr;
use std::io;

/// Looks up `user` with the platform NSS implementation and returns the home
/// directory as raw bytes. Returns `None` when the user does not exist.
pub(crate) fn home_directory(user: &[u8]) -> Option<Vec<u8>> {
    let name = std::ffi::CString::new(user).ok()?;
    let mut buffer = vec![0u8; 1024];
    loop {
        // SAFETY: `passwd` is a plain C struct initialized to zero and the
        // buffer is valid writable memory for `getpwnam_r`; `name` is a valid
        // NUL-terminated string.
        let result = unsafe {
            let mut passwd: libc::passwd = std::mem::zeroed();
            let mut entry: *mut libc::passwd = std::ptr::null_mut();
            let code = libc::getpwnam_r(
                name.as_ptr(),
                &mut passwd,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut entry,
            );
            if code != 0 {
                Err(io::Error::from_raw_os_error(code))
            } else if entry.is_null() {
                Ok(None)
            } else {
                // SAFETY: `entry` is the populated passwd record whose
                // `pw_dir` points into `buffer`.
                let directory = CStr::from_ptr(passwd.pw_dir);
                Ok(Some(directory.to_bytes().to_vec()))
            }
        };
        match result {
            Ok(directory) => return directory,
            Err(error) if error.raw_os_error() == Some(libc::ERANGE) => {
                buffer.resize(buffer.len().saturating_mul(2), 0);
                if buffer.len() > 1024 * 1024 {
                    return None;
                }
            }
            Err(error) if error.raw_os_error() == Some(libc::EINTR) => continue,
            Err(_) => return None,
        }
    }
}
