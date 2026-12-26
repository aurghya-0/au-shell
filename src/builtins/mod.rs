//! Shell builtins for the Phase 2 base set.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::exit;
use crate::state::ShellState;
use crate::syntax::is_valid_name;
use crate::sys::fd::write_all;
use crate::sys::io_error_message;
use crate::sys::process::{Pid, status_to_exit_code, wait_for_pid};

/// Result of dispatching one builtin.
pub(crate) enum BuiltinOutcome {
    Status(u8),
    Exit(u8),
    NotBuiltin,
}

pub(crate) fn is_builtin(name: &[u8]) -> bool {
    matches!(
        name,
        b"cd"
            | b"pwd"
            | b"export"
            | b"unset"
            | b"echo"
            | b"printf"
            | b"true"
            | b"false"
            | b"exit"
            | b"wait"
            | b"exec"
            | b"command"
            | b"type"
    )
}

/// Runs a builtin that is implemented in this module.
///
/// `exec`, `command`, and `type` are reported as `NotBuiltin` and handled by
/// the evaluator because they need command execution or lookup.
pub(crate) fn run(state: &mut ShellState, name: &[u8], args: &[Vec<u8>]) -> BuiltinOutcome {
    match name {
        b"cd" => BuiltinOutcome::Status(builtin_cd(state, args)),
        b"pwd" => BuiltinOutcome::Status(builtin_pwd(state)),
        b"export" => BuiltinOutcome::Status(builtin_export(state, args)),
        b"unset" => BuiltinOutcome::Status(builtin_unset(state, args)),
        b"echo" => BuiltinOutcome::Status(builtin_echo(args)),
        b"printf" => BuiltinOutcome::Status(builtin_printf(args)),
        b"true" => BuiltinOutcome::Status(exit::SUCCESS),
        b"false" => BuiltinOutcome::Status(exit::GENERAL),
        b"exit" => builtin_exit(state, args),
        b"wait" => BuiltinOutcome::Status(builtin_wait(state, args)),
        b"exec" | b"command" | b"type" => BuiltinOutcome::NotBuiltin,
        _ => BuiltinOutcome::NotBuiltin,
    }
}

fn write_stdout(bytes: &[u8]) -> Result<(), io::Error> {
    write_all(libc::STDOUT_FILENO, bytes)
}

fn report_write_error(prefix: &str, error: io::Error) -> u8 {
    if error.kind() != io::ErrorKind::BrokenPipe {
        eprintln!("aush: {prefix}: {}", io_error_message(&error));
    }
    exit::GENERAL
}

fn builtin_echo(args: &[Vec<u8>]) -> u8 {
    let mut newline = true;
    let mut start = 0;
    if args.first().map(Vec::as_slice) == Some(b"-n") {
        newline = false;
        start = 1;
    }

    let mut output = Vec::new();
    for (index, arg) in args[start..].iter().enumerate() {
        if index > 0 {
            output.push(b' ');
        }
        output.extend_from_slice(arg);
    }
    if newline {
        output.push(b'\n');
    }

    match write_stdout(&output) {
        Ok(()) => exit::SUCCESS,
        Err(error) => report_write_error("echo", error),
    }
}

fn builtin_printf(args: &[Vec<u8>]) -> u8 {
    if args.is_empty() {
        eprintln!("aush: printf: usage: printf format [arguments]");
        return exit::USAGE;
    }

    let format = &args[0];
    let values: Vec<&[u8]> = args[1..].iter().map(Vec::as_slice).collect();
    let output = match format_printf(format, &values) {
        Ok(output) => output,
        Err(message) => {
            eprintln!("aush: printf: {message}");
            return exit::GENERAL;
        }
    };

    match write_stdout(&output) {
        Ok(()) => exit::SUCCESS,
        Err(error) => report_write_error("printf", error),
    }
}

fn format_printf(format: &[u8], values: &[&[u8]]) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let mut value_index = 0usize;
    let mut stop = false;

    loop {
        let mut index = 0usize;
        let mut used_conversion = false;
        while index < format.len() && !stop {
            let byte = format[index];
            index += 1;
            match byte {
                b'\\' => push_escape(format, &mut index, &mut output, &mut stop),
                b'%' => {
                    if index >= format.len() {
                        output.push(b'%');
                        break;
                    }
                    if format[index] == b'%' {
                        output.push(b'%');
                        index += 1;
                        continue;
                    }
                    used_conversion = true;
                    let mut left = false;
                    let mut zero_pad = false;
                    let mut plus = false;
                    let mut space = false;
                    while index < format.len() {
                        match format[index] {
                            b'-' => {
                                left = true;
                                index += 1;
                            }
                            b'0' => {
                                zero_pad = true;
                                index += 1;
                            }
                            b'+' => {
                                plus = true;
                                index += 1;
                            }
                            b' ' => {
                                space = true;
                                index += 1;
                            }
                            b'#' => {
                                index += 1;
                            }
                            _ => break,
                        }
                    }
                    let mut width = 0usize;
                    while let Some(&digit @ b'0'..=b'9') = format.get(index) {
                        width = width
                            .saturating_mul(10)
                            .saturating_add(usize::from(digit - b'0'));
                        index += 1;
                    }
                    let mut precision = None;
                    if format.get(index) == Some(&b'.') {
                        index += 1;
                        let mut value = 0usize;
                        while let Some(&digit @ b'0'..=b'9') = format.get(index) {
                            value = value
                                .saturating_mul(10)
                                .saturating_add(usize::from(digit - b'0'));
                            index += 1;
                        }
                        precision = Some(value);
                    }
                    let spec = match format.get(index) {
                        Some(&spec) => {
                            index += 1;
                            spec
                        }
                        None => return Err("missing conversion character".to_string()),
                    };
                    let argument = if value_index < values.len() {
                        let value = values[value_index];
                        value_index += 1;
                        value
                    } else {
                        b""
                    };

                    let formatted = match spec {
                        b's' => {
                            let mut bytes = argument.to_vec();
                            if let Some(limit) = precision
                                && bytes.len() > limit
                            {
                                bytes.truncate(limit);
                            }
                            bytes
                        }
                        b'b' => {
                            let mut bytes = Vec::new();
                            let mut arg_index = 0;
                            while arg_index < argument.len() && !stop {
                                if argument[arg_index] == b'\\' {
                                    arg_index += 1;
                                    push_escape(argument, &mut arg_index, &mut bytes, &mut stop);
                                } else {
                                    bytes.push(argument[arg_index]);
                                    arg_index += 1;
                                }
                            }
                            bytes
                        }
                        b'c' => vec![argument.first().copied().unwrap_or(0)],
                        b'd' | b'i' => {
                            let number = parse_integer(argument)?;
                            let sign = if number < 0 {
                                "-"
                            } else if plus {
                                "+"
                            } else if space {
                                " "
                            } else {
                                ""
                            };
                            format_signed(number, sign.as_bytes(), 10, false)
                        }
                        b'u' => format_unsigned(parse_integer(argument)? as u64, 10, false),
                        b'o' => format_unsigned(parse_integer(argument)? as u64, 8, false),
                        b'x' => format_unsigned(parse_integer(argument)? as u64, 16, false),
                        b'X' => format_unsigned(parse_integer(argument)? as u64, 16, true),
                        other => {
                            return Err(format!(
                                "invalid conversion character: `{}`",
                                other as char
                            ));
                        }
                    };
                    push_width(&mut output, &formatted, width, left, zero_pad);
                    if stop {
                        break;
                    }
                }
                other => output.push(other),
            }
        }

        if stop || !used_conversion || value_index >= values.len() {
            break;
        }
    }

    Ok(output)
}

fn push_escape(bytes: &[u8], index: &mut usize, output: &mut Vec<u8>, stop: &mut bool) {
    let Some(&byte) = bytes.get(*index) else {
        output.push(b'\\');
        return;
    };
    *index += 1;
    match byte {
        b'a' => output.push(0x07),
        b'b' => output.push(0x08),
        b'e' | b'E' => output.push(0x1b),
        b'f' => output.push(0x0c),
        b'n' => output.push(b'\n'),
        b'r' => output.push(b'\r'),
        b't' => output.push(b'\t'),
        b'v' => output.push(0x0b),
        b'\\' => output.push(b'\\'),
        b'"' => output.push(b'"'),
        b'\'' => output.push(b'\''),
        b'c' => *stop = true,
        b'0'..=b'7' => {
            let mut value = u16::from(byte - b'0');
            let mut count = 1;
            while count < 3 {
                if let Some(&next @ b'0'..=b'7') = bytes.get(*index) {
                    value = value * 8 + u16::from(next - b'0');
                    *index += 1;
                    count += 1;
                } else {
                    break;
                }
            }
            output.push((value & 0xff) as u8);
        }
        other => {
            output.push(b'\\');
            output.push(other);
        }
    }
}

fn parse_integer(bytes: &[u8]) -> Result<i64, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "invalid number".to_string())?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    if trimmed.as_bytes().first() == Some(&b'\'') {
        let rest = &trimmed[1..];
        let mut chars = rest.chars();
        if let Some(character) = chars.next()
            && chars.next().is_none()
        {
            return Ok(character as i64);
        }
        return Err(format!("invalid number: `{trimmed}`"));
    }
    let (negative, digits) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest)
    } else {
        (false, trimmed)
    };
    let (radix, digits) = if let Some(rest) = digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        (16, rest)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, &digits[1..])
    } else {
        (10, digits)
    };
    let magnitude =
        i128::from_str_radix(digits, radix).map_err(|_| format!("invalid number: `{trimmed}`"))?;
    let signed = if negative { -magnitude } else { magnitude };
    i64::try_from(signed).map_err(|_| format!("number out of range: `{trimmed}`"))
}

fn format_signed(value: i64, sign: &[u8], radix: u32, upper: bool) -> Vec<u8> {
    let magnitude = value.unsigned_abs();
    let mut bytes = sign.to_vec();
    bytes.extend_from_slice(&format_unsigned(magnitude, radix, upper));
    bytes
}

fn format_unsigned(value: u64, radix: u32, upper: bool) -> Vec<u8> {
    if value == 0 {
        return vec![b'0'];
    }
    let digits = if upper {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut buffer = Vec::new();
    let mut value = value;
    while value > 0 {
        buffer.push(digits[(value % u64::from(radix)) as usize]);
        value /= u64::from(radix);
    }
    buffer.reverse();
    buffer
}

fn push_width(output: &mut Vec<u8>, bytes: &[u8], width: usize, left: bool, zero_pad: bool) {
    if bytes.len() >= width {
        output.extend_from_slice(bytes);
        return;
    }
    let padding = width - bytes.len();
    if left {
        output.extend_from_slice(bytes);
        output.resize(output.len() + padding, b' ');
        return;
    }
    let pad_byte = if zero_pad { b'0' } else { b' ' };
    if zero_pad
        && bytes
            .first()
            .is_some_and(|byte| *byte == b'-' || *byte == b'+' || *byte == b' ')
    {
        output.push(bytes[0]);
        output.resize(output.len() + padding, pad_byte);
        output.extend_from_slice(&bytes[1..]);
    } else {
        output.resize(output.len() + padding, pad_byte);
        output.extend_from_slice(bytes);
    }
}

fn builtin_exit(state: &ShellState, args: &[Vec<u8>]) -> BuiltinOutcome {
    if args.is_empty() {
        return BuiltinOutcome::Exit(state.last_status);
    }
    if args.len() > 1 {
        eprintln!("aush: exit: too many arguments");
        return if state.interactive {
            BuiltinOutcome::Status(exit::GENERAL)
        } else {
            BuiltinOutcome::Exit(exit::GENERAL)
        };
    }
    let parsed = std::str::from_utf8(&args[0])
        .ok()
        .and_then(|text| text.parse::<i64>().ok());
    match parsed {
        Some(code) => BuiltinOutcome::Exit(exit::truncate(code)),
        None => {
            eprintln!("aush: exit: numeric argument required");
            BuiltinOutcome::Exit(exit::USAGE)
        }
    }
}

fn builtin_export(state: &mut ShellState, args: &[Vec<u8>]) -> u8 {
    let mut print = false;
    let mut start = 0;
    while start < args.len() {
        match args[start].as_slice() {
            b"-p" => {
                print = true;
                start += 1;
            }
            b"--" => {
                start += 1;
                break;
            }
            _ => break,
        }
    }

    if print || start == args.len() {
        let mut output = Vec::new();
        for (name, variable) in state.exported_variables() {
            output.extend_from_slice(b"export ");
            output.extend_from_slice(name);
            if let Some(value) = variable {
                output.extend_from_slice(b"=");
                append_shell_quoted(&mut output, value);
            }
            output.push(b'\n');
        }
        return match write_stdout(&output) {
            Ok(()) => exit::SUCCESS,
            Err(error) => report_write_error("export", error),
        };
    }

    let mut status = exit::SUCCESS;
    for arg in &args[start..] {
        let (name, value) = match arg.iter().position(|&byte| byte == b'=') {
            Some(index) => (&arg[..index], Some(&arg[index + 1..])),
            None => (&arg[..], None),
        };
        if !is_valid_name(name) {
            eprintln!(
                "aush: export: `{}`: not a valid identifier",
                String::from_utf8_lossy(name)
            );
            status = exit::GENERAL;
            continue;
        }
        match value {
            Some(value) => state.assign_exported(name, value.to_vec()),
            None => state.export(name),
        }
    }
    status
}

fn append_shell_quoted(output: &mut Vec<u8>, value: &[u8]) {
    output.push(b'\'');
    for &byte in value {
        if byte == b'\'' {
            output.extend_from_slice(b"'\\''");
        } else {
            output.push(byte);
        }
    }
    output.push(b'\'');
}

fn builtin_unset(state: &mut ShellState, args: &[Vec<u8>]) -> u8 {
    let mut start = 0;
    if args.first().map(Vec::as_slice) == Some(b"--") {
        start = 1;
    }
    let mut status = exit::SUCCESS;
    for arg in &args[start..] {
        if !is_valid_name(arg) {
            eprintln!(
                "aush: unset: `{}`: not a valid identifier",
                String::from_utf8_lossy(arg)
            );
            status = exit::GENERAL;
            continue;
        }
        state.unset(arg);
    }
    status
}

fn builtin_pwd(state: &ShellState) -> u8 {
    let mut output = state.pwd_bytes();
    output.push(b'\n');
    match write_stdout(&output) {
        Ok(()) => exit::SUCCESS,
        Err(error) => report_write_error("pwd", error),
    }
}

fn builtin_cd(state: &mut ShellState, args: &[Vec<u8>]) -> u8 {
    let mut physical = false;
    let mut operands = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_slice() {
            b"-L" => {
                physical = false;
                index += 1;
            }
            b"-P" => {
                physical = true;
                index += 1;
            }
            b"--" => {
                index += 1;
                operands.extend_from_slice(&args[index..]);
                break;
            }
            b"-" => {
                operands.extend_from_slice(&args[index..]);
                break;
            }
            _ if arg.starts_with(b"-") && arg.len() > 1 => {
                eprintln!("aush: cd: invalid option: {}", String::from_utf8_lossy(arg));
                return exit::USAGE;
            }
            _ => {
                operands.extend_from_slice(&args[index..]);
                break;
            }
        }
    }

    if operands.len() > 1 {
        eprintln!("aush: cd: too many arguments");
        return exit::GENERAL;
    }

    let mut print_directory = false;
    let target = if let Some(operand) = operands.first() {
        if operand == b"-" {
            print_directory = true;
            match state.get(b"OLDPWD") {
                Some(value) if !value.is_empty() => value.to_vec(),
                _ => {
                    eprintln!("aush: cd: OLDPWD not set");
                    return exit::GENERAL;
                }
            }
        } else {
            operand.clone()
        }
    } else {
        match state.get(b"HOME") {
            Some(value) if !value.is_empty() => value.to_vec(),
            _ => {
                eprintln!("aush: cd: HOME not set");
                return exit::GENERAL;
            }
        }
    };

    let old_pwd = state.pwd_bytes();
    let logical = if physical {
        target.clone()
    } else {
        normalize_logical(&old_pwd, &target)
    };
    let path = Path::new(OsStr::from_bytes(&logical));
    if let Err(error) = std::env::set_current_dir(path) {
        eprintln!(
            "aush: cd: {}: {}",
            String::from_utf8_lossy(&target),
            io_error_message(&error)
        );
        return exit::GENERAL;
    }

    let new_pwd = if physical {
        std::env::current_dir()
            .map(|path| path.into_os_string().as_bytes().to_vec())
            .unwrap_or(logical)
    } else {
        logical
    };
    state.assign_exported(b"PWD", new_pwd.clone());
    state.assign_exported(b"OLDPWD", old_pwd);
    if print_directory {
        let mut output = new_pwd;
        output.push(b'\n');
        if let Err(error) = write_stdout(&output) {
            return report_write_error("cd", error);
        }
    }
    exit::SUCCESS
}

fn normalize_logical(current: &[u8], target: &[u8]) -> Vec<u8> {
    let mut components: Vec<&[u8]> = Vec::new();
    if !target.starts_with(b"/") {
        for component in current.split(|&byte| byte == b'/') {
            if component.is_empty() || component == b"." {
                continue;
            }
            if component == b".." {
                components.pop();
            } else {
                components.push(component);
            }
        }
    }
    for component in target.split(|&byte| byte == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if component == b".." {
            components.pop();
        } else {
            components.push(component);
        }
    }
    if components.is_empty() {
        return b"/".to_vec();
    }
    let mut result = Vec::new();
    for component in components {
        result.push(b'/');
        result.extend_from_slice(component);
    }
    result
}

fn builtin_wait(state: &mut ShellState, args: &[Vec<u8>]) -> u8 {
    if args.is_empty() {
        let jobs = std::mem::take(&mut state.background);
        let mut last_status = exit::SUCCESS;
        let mut waited = false;
        for job in jobs {
            match wait_for_pid(job.pid) {
                Ok(status) => {
                    last_status = status_to_exit_code(status);
                    waited = true;
                }
                Err(error) => {
                    eprintln!("aush: wait: {}", io_error_message(&error));
                    last_status = exit::GENERAL;
                    waited = true;
                }
            }
        }
        return if waited { last_status } else { exit::SUCCESS };
    }

    let mut status = exit::SUCCESS;
    for arg in args {
        let raw = std::str::from_utf8(arg)
            .ok()
            .and_then(|text| text.parse::<i32>().ok())
            .and_then(Pid::from_raw);
        let Some(pid) = raw else {
            eprintln!(
                "aush: wait: `{}`: not a child of this shell",
                String::from_utf8_lossy(arg)
            );
            status = exit::NOT_FOUND;
            continue;
        };
        let Some(index) = state.background.iter().position(|job| job.pid == pid) else {
            eprintln!(
                "aush: wait: pid {}: not a child of this shell",
                pid.as_raw_pid()
            );
            status = exit::NOT_FOUND;
            continue;
        };
        state.background.remove(index);
        match wait_for_pid(pid) {
            Ok(wait_status) => status = status_to_exit_code(wait_status),
            Err(error) => {
                eprintln!("aush: wait: {}", io_error_message(&error));
                status = exit::GENERAL;
            }
        }
    }
    status
}
