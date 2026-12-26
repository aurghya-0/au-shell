//! Safe temporary files for here-documents and runtime scratch data.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Creates an immediately unlinked, mode-`0600` temporary file.
///
/// `TMPDIR` is used only when it is non-empty and absolute; otherwise `/tmp`
/// is used. Names are random and opened with `O_CREAT | O_EXCL | O_NOFOLLOW`,
/// and the link is removed before the file is returned.
pub(crate) fn anonymous_temp_file() -> io::Result<File> {
    let base = select_temp_dir(std::env::var_os("TMPDIR").as_deref());

    for _ in 0..16 {
        let path = candidate_path(&base);
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);

        match options.open(&path) {
            Ok(file) => {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
                fs::remove_file(&path)?;
                return Ok(file);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique temporary file",
    ))
}

fn select_temp_dir(tmpdir: Option<&OsStr>) -> PathBuf {
    match tmpdir {
        Some(value) if !value.is_empty() && Path::new(value).is_absolute() => PathBuf::from(value),
        _ => PathBuf::from("/tmp"),
    }
}

fn candidate_path(base: &Path) -> PathBuf {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u64(TEMP_COUNTER.fetch_add(1, Ordering::Relaxed));
    let suffix = hasher.finish();
    base.join(format!("aush-{}-{suffix:016x}.tmp", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn temp_dir_selection_requires_nonempty_absolute_tmpdir() {
        assert_eq!(
            select_temp_dir(Some(OsStr::new("/custom/tmp"))),
            PathBuf::from("/custom/tmp")
        );
        assert_eq!(
            select_temp_dir(Some(OsStr::new("relative/tmp"))),
            PathBuf::from("/tmp")
        );
        assert_eq!(select_temp_dir(Some(OsStr::new(""))), PathBuf::from("/tmp"));
        assert_eq!(select_temp_dir(None), PathBuf::from("/tmp"));
    }

    #[test]
    fn anonymous_files_are_unlinked_mode_0600_and_readable() {
        let mut first = anonymous_temp_file().unwrap();
        let metadata = first.metadata().unwrap();
        assert_eq!(metadata.nlink(), 0);
        assert_eq!(metadata.mode() & 0o777, 0o600);

        first.write_all(b"hello\xff").unwrap();
        first.seek(SeekFrom::Start(0)).unwrap();
        let mut contents = Vec::new();
        first.read_to_end(&mut contents).unwrap();
        assert_eq!(contents, b"hello\xff");

        let mut second = anonymous_temp_file().unwrap();
        second.write_all(b"other").unwrap();
        second.seek(SeekFrom::Start(0)).unwrap();
        let mut contents = Vec::new();
        second.read_to_end(&mut contents).unwrap();
        assert_eq!(contents, b"other");
    }
}
