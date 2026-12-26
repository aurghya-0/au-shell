//! Core library for the `au` shell.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Runs the shell CLI with arguments after the program name.
pub fn run<I>(_args: I) -> u8
where
    I: IntoIterator<Item = std::ffi::OsString>,
{
    0
}
