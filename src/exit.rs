//! Shell exit status conventions.

/// Successful command execution.
pub const SUCCESS: u8 = 0;
/// General command failure.
pub const GENERAL: u8 = 1;
/// CLI usage or shell syntax error.
pub const USAGE: u8 = 2;
/// Command found but could not be executed.
pub const CANNOT_EXECUTE: u8 = 126;
/// Command was not found.
pub const NOT_FOUND: u8 = 127;

/// Maps termination by `signal` to the shell's `128 + N` status.
pub fn from_signal(signal: i32) -> u8 {
    u8::try_from(signal.max(0).saturating_add(128)).unwrap_or(u8::MAX)
}

/// Truncates an exit operand to the low eight bits, as `exit N` does.
pub fn truncate(code: i64) -> u8 {
    (code & 0xff) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_statuses_use_128_plus_signal() {
        assert_eq!(from_signal(1), 129);
        assert_eq!(from_signal(15), 143);
        assert_eq!(from_signal(127), 255);
        assert_eq!(from_signal(200), 255);
        assert_eq!(from_signal(0), 128);
    }

    #[test]
    fn exit_operands_are_truncated_to_low_byte() {
        assert_eq!(truncate(0), 0);
        assert_eq!(truncate(7), 7);
        assert_eq!(truncate(256), 0);
        assert_eq!(truncate(257), 1);
        assert_eq!(truncate(-1), 255);
    }
}
