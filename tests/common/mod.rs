//! Shared integration-test helpers.

#![allow(dead_code)]

pub mod pty;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// An isolated HOME, TMPDIR, PATH, and working directory for one test.
pub struct Sandbox {
    root: PathBuf,
    home: PathBuf,
    tmp: PathBuf,
    bin: PathBuf,
    work: PathBuf,
}

impl Sandbox {
    pub fn new(label: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("aush-it-{}-{label}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        let home = root.join("home");
        let tmp = root.join("tmp");
        let bin = root.join("bin");
        let work = root.join("work");
        for directory in [&home, &tmp, &bin, &work] {
            fs::create_dir_all(directory).expect("create sandbox directory");
        }

        Self {
            root,
            home,
            tmp,
            bin,
            work,
        }
    }

    pub fn work_dir(&self) -> &Path {
        &self.work
    }

    pub fn home_dir(&self) -> &Path {
        &self.home
    }

    pub fn bin_dir(&self) -> &Path {
        &self.bin
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aush"));
        command.env_clear();
        command.env("HOME", &self.home);
        command.env("TMPDIR", &self.tmp);
        command.env("PATH", &self.bin);
        command.env("LC_ALL", "C");
        command.current_dir(&self.work);
        command
    }

    pub fn run<I, S>(&self, args: I) -> Output
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command()
            .args(args)
            .output()
            .expect("failed to run aush")
    }

    pub fn env_pairs(&self) -> Vec<(OsString, OsString)> {
        vec![
            ("HOME".into(), self.home.as_os_str().to_os_string()),
            ("TMPDIR".into(), self.tmp.as_os_str().to_os_string()),
            ("PATH".into(), self.bin.as_os_str().to_os_string()),
            ("LC_ALL".into(), "C".into()),
        ]
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn write_file(path: &Path, contents: &[u8], mode: u32) {
    fs::write(path, contents).expect("write test file");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set test file mode");
}
