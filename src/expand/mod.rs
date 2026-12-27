//! Internal shell expansion implementation.

pub(crate) mod arithmetic;
mod glob;

use crate::syntax::{Parameter, ParameterExpansion, ParameterOperator, Program, Word, WordPart};
use crate::sys::user;

/// Shell state hooks needed by expansion.
pub(crate) trait Context {
    fn variable(&self, name: &[u8]) -> Option<Vec<u8>>;
    fn assign_variable(&mut self, name: &[u8], value: Vec<u8>);
    fn positional(&self) -> Vec<Vec<u8>>;
    fn shell_name(&self) -> Vec<u8>;
    fn last_status(&self) -> u8;
    fn process_id(&self) -> u32;
    fn last_bg_pid(&self) -> Option<u32>;
    /// `None` means IFS is unset; `Some` may be empty.
    fn ifs(&self) -> Option<Vec<u8>>;
    fn command_substitute(&mut self, program: &Program) -> Result<Vec<u8>, String>;
}

/// One byte-bearing piece of a field, retaining quote provenance.
#[derive(Debug, Clone)]
pub(crate) struct Piece {
    pub(crate) bytes: Vec<u8>,
    pub(crate) quoted: bool,
    /// True only for output of an unquoted expansion, which may be split.
    pub(crate) splittable: bool,
}

impl Piece {
    fn present(&self) -> bool {
        !self.splittable
    }
}

#[derive(Debug, Clone, Default)]
struct RawField {
    pieces: Vec<Piece>,
}

impl RawField {
    fn bytes(&self) -> Vec<u8> {
        let length = self.pieces.iter().map(|piece| piece.bytes.len()).sum();
        let mut bytes = Vec::with_capacity(length);
        for piece in &self.pieces {
            bytes.extend_from_slice(&piece.bytes);
        }
        bytes
    }
}

#[derive(Default)]
struct Builder {
    fields: Vec<RawField>,
    current: Option<RawField>,
}

impl Builder {
    fn current(&mut self) -> &mut RawField {
        self.current.get_or_insert_with(RawField::default)
    }

    fn push_piece(&mut self, piece: Piece) {
        self.current().pieces.push(piece);
    }

    fn finish_field(&mut self) {
        if let Some(field) = self.current.take() {
            self.fields.push(field);
        }
    }

    fn finish(mut self) -> Vec<RawField> {
        self.finish_field();
        self.fields
    }
}

/// Expands a command word into fields (field splitting and pathname expansion).
pub(crate) fn expand_command_word<C: Context>(
    ctx: &mut C,
    word: &Word,
) -> Result<Vec<Vec<u8>>, String> {
    let raw = expand_word_raw(ctx, word)?;
    let ifs = ctx.ifs();
    let mut fields = Vec::new();
    for raw_field in raw {
        for split in split_field(raw_field, ifs.as_deref()) {
            fields.extend(glob::expand_field(split));
        }
    }
    Ok(fields)
}

/// Expands an assignment value: tilde and all expansions, no splitting/glob.
pub(crate) fn expand_assignment_word<C: Context>(
    ctx: &mut C,
    word: &Word,
) -> Result<Vec<u8>, String> {
    let raw = expand_word_raw(ctx, word)?;
    let mut bytes = Vec::new();
    for field in raw {
        bytes.extend_from_slice(&field.bytes());
    }
    Ok(bytes)
}

/// Expands a redirection target; exactly one field is required.
pub(crate) fn expand_redirection_word<C: Context>(
    ctx: &mut C,
    word: &Word,
) -> Result<Vec<u8>, String> {
    let raw = expand_word_raw(ctx, word)?;
    let ifs = ctx.ifs();
    let mut fields = Vec::new();
    for raw_field in raw {
        for split in split_field(raw_field, ifs.as_deref()) {
            fields.extend(glob::expand_field(split));
        }
    }
    if fields.len() != 1 {
        let bytes = if fields.is_empty() {
            word.literal_bytes()
        } else {
            let mut rendered = Vec::new();
            for (index, field) in fields.iter().enumerate() {
                if index > 0 {
                    rendered.push(b' ');
                }
                rendered.extend_from_slice(field);
            }
            rendered
        };
        return Err(format!(
            "{}: ambiguous redirect",
            String::from_utf8_lossy(&bytes)
        ));
    }
    Ok(fields.into_iter().next().unwrap_or_default())
}

/// Expands an unquoted here-document body prepared at parse time.
pub(crate) fn expand_heredoc_word<C: Context>(ctx: &mut C, word: &Word) -> Result<Vec<u8>, String> {
    let raw = expand_word_raw(ctx, word)?;
    let mut bytes = Vec::new();
    for field in raw {
        bytes.extend_from_slice(&field.bytes());
    }
    Ok(bytes)
}

fn expand_word_raw<C: Context>(ctx: &mut C, word: &Word) -> Result<Vec<RawField>, String> {
    let mut builder = Builder::default();

    let mut parts = word.parts.as_slice();
    if let Some((first, rest)) = parts.split_first()
        && let WordPart::Literal {
            bytes,
            quoted: false,
        } = first
        && let Some(prefix) = tilde_prefix(bytes, rest.is_empty())
    {
        let expanded = tilde_value(ctx, &bytes[..prefix]);
        if let Some(home) = expanded {
            builder.push_piece(Piece {
                bytes: home,
                quoted: true,
                splittable: false,
            });
            if prefix < bytes.len() {
                builder.push_piece(Piece {
                    bytes: bytes[prefix..].to_vec(),
                    quoted: false,
                    splittable: false,
                });
            }
            parts = rest;
        }
    }

    for part in parts {
        match part {
            WordPart::Literal { bytes, quoted } => {
                builder.push_piece(Piece {
                    bytes: bytes.clone(),
                    quoted: *quoted,
                    splittable: false,
                });
            }
            WordPart::Parameter { expansion, quoted } => {
                expand_parameter(ctx, &mut builder, expansion, *quoted)?;
            }
            WordPart::CommandSubstitution { program, quoted } => {
                let output = ctx.command_substitute(program)?;
                builder.push_piece(Piece {
                    bytes: output,
                    quoted: *quoted,
                    splittable: !*quoted,
                });
            }
            WordPart::Arithmetic { parts, quoted } => {
                let expression = expand_arithmetic_expression(ctx, parts)?;
                let value = arithmetic::evaluate(ctx, &expression)?;
                builder.push_piece(Piece {
                    bytes: value.to_string().into_bytes(),
                    quoted: *quoted,
                    splittable: false,
                });
            }
        }
    }

    Ok(builder.finish())
}

fn expand_arithmetic_expression<C: Context>(
    ctx: &mut C,
    parts: &[WordPart],
) -> Result<Vec<u8>, String> {
    let mut quoted_parts = parts.to_vec();
    for part in &mut quoted_parts {
        mark_quoted(part);
    }
    let word = Word {
        parts: quoted_parts,
    };
    let raw = expand_word_raw(ctx, &word)?;
    let mut bytes = Vec::new();
    for field in raw {
        bytes.extend_from_slice(&field.bytes());
    }
    Ok(bytes)
}

fn mark_quoted(part: &mut WordPart) {
    match part {
        WordPart::Literal { quoted, .. }
        | WordPart::Parameter { quoted, .. }
        | WordPart::CommandSubstitution { quoted, .. }
        | WordPart::Arithmetic { quoted, .. } => *quoted = true,
    }
}

fn tilde_prefix(bytes: &[u8], is_last_part: bool) -> Option<usize> {
    if bytes.first() != Some(&b'~') {
        return None;
    }
    if let Some(slash) = bytes.iter().position(|&byte| byte == b'/') {
        Some(slash)
    } else if is_last_part {
        Some(bytes.len())
    } else {
        None
    }
}

fn tilde_value<C: Context>(ctx: &C, prefix: &[u8]) -> Option<Vec<u8>> {
    if prefix == b"~" {
        return ctx.variable(b"HOME").filter(|home| !home.is_empty());
    }
    let name = prefix.get(1..)?;
    if name.is_empty() {
        return None;
    }
    user::home_directory(name)
}

fn expand_parameter<C: Context>(
    ctx: &mut C,
    builder: &mut Builder,
    expansion: &ParameterExpansion,
    quoted: bool,
) -> Result<(), String> {
    let parameter = &expansion.parameter;

    if expansion.length {
        let length = if matches!(parameter, Parameter::At | Parameter::Star) {
            ctx.positional().len()
        } else {
            parameter_value(ctx, parameter)?.map_or(0, |value| value.len())
        };
        builder.push_piece(Piece {
            bytes: length.to_string().into_bytes(),
            quoted,
            splittable: false,
        });
        return Ok(());
    }

    if matches!(parameter, Parameter::At) && expansion.operator.is_none() {
        let args = ctx.positional();
        if args.is_empty() {
            return Ok(());
        }
        for (index, arg) in args.into_iter().enumerate() {
            if index > 0 {
                builder.finish_field();
            }
            builder.push_piece(Piece {
                bytes: arg,
                quoted,
                splittable: !quoted,
            });
        }
        return Ok(());
    }

    if matches!(parameter, Parameter::Star) && expansion.operator.is_none() {
        let args = ctx.positional();
        let separator = match ctx.ifs() {
            None => Some(b' '),
            Some(ifs) => ifs.first().copied(),
        };
        let mut joined = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            if index > 0
                && let Some(byte) = separator
            {
                joined.push(byte);
            }
            joined.extend_from_slice(arg);
        }
        builder.push_piece(Piece {
            bytes: joined,
            quoted,
            splittable: !quoted,
        });
        return Ok(());
    }

    let value = parameter_value(ctx, parameter)?;
    let Some(operator) = &expansion.operator else {
        push_parameter_value(builder, value.unwrap_or_default(), quoted);
        return Ok(());
    };

    let is_null_or_unset = match &value {
        None => true,
        Some(bytes) => match operator {
            ParameterOperator::Default { colon, .. }
            | ParameterOperator::Assign { colon, .. }
            | ParameterOperator::Error { colon, .. }
            | ParameterOperator::Alternate { colon, .. } => *colon && bytes.is_empty(),
            ParameterOperator::TrimPrefix { .. } | ParameterOperator::TrimSuffix { .. } => false,
        },
    };

    match operator {
        ParameterOperator::Default { .. } => {
            if is_null_or_unset {
                splice_operand(ctx, builder, operator_word(operator), quoted)?;
            } else {
                push_parameter_value(builder, value.unwrap_or_default(), quoted);
            }
        }
        ParameterOperator::Assign { .. } => {
            if is_null_or_unset {
                let word = operator_word(operator);
                let pieces = expand_operand_pieces(ctx, word, quoted)?;
                let bytes = concat_piece_bytes(&pieces);
                let Parameter::Name(name) = parameter else {
                    return Err(format!(
                        "{}: cannot assign in expansion",
                        display_parameter(parameter)
                    ));
                };
                ctx.assign_variable(name, bytes.clone());
                if pieces.is_empty() {
                    push_parameter_value(builder, bytes, quoted);
                } else {
                    for piece in pieces {
                        builder.push_piece(piece);
                    }
                }
            } else {
                push_parameter_value(builder, value.unwrap_or_default(), quoted);
            }
        }
        ParameterOperator::Error { .. } => {
            if is_null_or_unset {
                let word = operator_word(operator);
                let message = expand_assignment_word(ctx, word)?;
                if message.is_empty() {
                    return Err(format!(
                        "{}: parameter null or not set",
                        display_parameter(parameter)
                    ));
                }
                return Err(format!(
                    "{}: {}",
                    display_parameter(parameter),
                    String::from_utf8_lossy(&message)
                ));
            }
            push_parameter_value(builder, value.unwrap_or_default(), quoted);
        }
        ParameterOperator::Alternate { .. } => {
            if is_null_or_unset {
                push_parameter_value(builder, Vec::new(), quoted);
            } else {
                splice_operand(ctx, builder, operator_word(operator), quoted)?;
            }
        }
        ParameterOperator::TrimPrefix { longest, pattern }
        | ParameterOperator::TrimSuffix { longest, pattern } => {
            let bytes = value.unwrap_or_default();
            let pattern = expand_pattern(ctx, pattern)?;
            let trimmed = if matches!(operator, ParameterOperator::TrimPrefix { .. }) {
                trim_prefix(&bytes, &pattern, *longest)
            } else {
                trim_suffix(&bytes, &pattern, *longest)
            };
            push_parameter_value(builder, trimmed, quoted);
        }
    }
    Ok(())
}

fn operator_word(operator: &ParameterOperator) -> &Word {
    match operator {
        ParameterOperator::Default { word, .. }
        | ParameterOperator::Assign { word, .. }
        | ParameterOperator::Error { word, .. }
        | ParameterOperator::Alternate { word, .. } => word,
        ParameterOperator::TrimPrefix { pattern, .. }
        | ParameterOperator::TrimSuffix { pattern, .. } => pattern,
    }
}

fn push_parameter_value(builder: &mut Builder, bytes: Vec<u8>, quoted: bool) {
    builder.push_piece(Piece {
        bytes,
        quoted,
        splittable: !quoted,
    });
}

fn parameter_value<C: Context>(ctx: &C, parameter: &Parameter) -> Result<Option<Vec<u8>>, String> {
    match parameter {
        Parameter::Name(name) => Ok(ctx.variable(name)),
        Parameter::Positional(index) => {
            if *index == 0 {
                Ok(Some(ctx.shell_name()))
            } else {
                Ok(ctx.positional().get(*index - 1).cloned())
            }
        }
        Parameter::Status => Ok(Some(ctx.last_status().to_string().into_bytes())),
        Parameter::ProcessId => Ok(Some(ctx.process_id().to_string().into_bytes())),
        Parameter::Count => Ok(Some(ctx.positional().len().to_string().into_bytes())),
        Parameter::Bang => Ok(ctx.last_bg_pid().map(|pid| pid.to_string().into_bytes())),
        Parameter::At | Parameter::Star => {
            let args = ctx.positional();
            if args.is_empty() {
                Ok(None)
            } else {
                Ok(Some(args.concat()))
            }
        }
    }
}

fn display_parameter(parameter: &Parameter) -> String {
    match parameter {
        Parameter::Name(name) => String::from_utf8_lossy(name).into_owned(),
        Parameter::Positional(index) => index.to_string(),
        Parameter::Status => "?".to_string(),
        Parameter::ProcessId => "$".to_string(),
        Parameter::Count => "#".to_string(),
        Parameter::At => "@".to_string(),
        Parameter::Star => "*".to_string(),
        Parameter::Bang => "!".to_string(),
    }
}

fn expand_operand_pieces<C: Context>(
    ctx: &mut C,
    word: &Word,
    quoted: bool,
) -> Result<Vec<Piece>, String> {
    let raw = expand_word_raw(ctx, word)?;
    let mut pieces = Vec::new();
    for field in raw {
        for mut piece in field.pieces {
            if quoted {
                piece.quoted = true;
                piece.splittable = false;
            } else {
                piece.splittable = !piece.quoted;
            }
            pieces.push(piece);
        }
    }
    Ok(pieces)
}

fn splice_operand<C: Context>(
    ctx: &mut C,
    builder: &mut Builder,
    word: &Word,
    quoted: bool,
) -> Result<(), String> {
    let pieces = expand_operand_pieces(ctx, word, quoted)?;
    if pieces.is_empty() && quoted {
        builder.push_piece(Piece {
            bytes: Vec::new(),
            quoted: true,
            splittable: false,
        });
    }
    for piece in pieces {
        builder.push_piece(piece);
    }
    Ok(())
}

fn concat_piece_bytes(pieces: &[Piece]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for piece in pieces {
        bytes.extend_from_slice(&piece.bytes);
    }
    bytes
}

fn expand_pattern<C: Context>(ctx: &mut C, word: &Word) -> Result<Vec<(u8, bool)>, String> {
    let pieces = expand_operand_pieces(ctx, word, false)?;
    let mut pattern = Vec::new();
    for piece in pieces {
        for &byte in &piece.bytes {
            pattern.push((byte, piece.quoted));
        }
    }
    Ok(pattern)
}

fn trim_prefix(value: &[u8], pattern: &[(u8, bool)], longest: bool) -> Vec<u8> {
    let mut matching = Vec::new();
    for end in 0..=value.len() {
        if glob::matches(pattern, &value[..end]) {
            matching.push(end);
        }
    }
    let end = if longest {
        matching.last().copied()
    } else {
        matching.first().copied()
    };
    value[end.unwrap_or(0)..].to_vec()
}

fn trim_suffix(value: &[u8], pattern: &[(u8, bool)], longest: bool) -> Vec<u8> {
    let mut matching = Vec::new();
    for length in 0..=value.len() {
        let start = value.len() - length;
        if glob::matches(pattern, &value[start..]) {
            matching.push(length);
        }
    }
    let length = if longest {
        matching.last().copied()
    } else {
        matching.first().copied()
    };
    value[..value.len() - length.unwrap_or(0)].to_vec()
}

// --- field splitting and pathname expansion ---

fn split_field(field: RawField, ifs: Option<&[u8]>) -> Vec<Vec<Piece>> {
    const DEFAULT_IFS: &[u8] = b" \t\n";
    let ifs = ifs.unwrap_or(DEFAULT_IFS);
    if ifs.is_empty() {
        if field.pieces.is_empty() {
            return Vec::new();
        }
        let present = field
            .pieces
            .iter()
            .any(|piece| piece.present() || !piece.bytes.is_empty());
        if !present {
            return Vec::new();
        }
        let mut cleaned = Vec::new();
        for mut piece in field.pieces {
            piece.splittable = false;
            cleaned.push(piece);
        }
        return vec![cleaned];
    }

    let mut fields: Vec<Vec<Piece>> = Vec::new();
    let mut current: Vec<Piece> = Vec::new();
    let mut current_has = false;
    let mut last_delimiter_nonws = false;

    let finalize_current =
        |fields: &mut Vec<Vec<Piece>>, current: &mut Vec<Piece>, current_has: &mut bool| {
            if *current_has {
                fields.push(std::mem::take(current));
                *current_has = false;
            } else {
                current.clear();
            }
        };

    for piece in field.pieces {
        if !piece.splittable {
            current_has = true;
            current.push(Piece {
                bytes: piece.bytes,
                quoted: piece.quoted,
                splittable: false,
            });
            last_delimiter_nonws = false;
            continue;
        }

        for &byte in &piece.bytes {
            if is_ifs_whitespace(byte, ifs) {
                if current_has {
                    finalize_current(&mut fields, &mut current, &mut current_has);
                    last_delimiter_nonws = false;
                }
            } else if ifs.contains(&byte) {
                if current_has {
                    finalize_current(&mut fields, &mut current, &mut current_has);
                    last_delimiter_nonws = true;
                } else if fields.is_empty() || last_delimiter_nonws {
                    fields.push(Vec::new());
                    last_delimiter_nonws = true;
                } else {
                    last_delimiter_nonws = true;
                }
                current.clear();
                current_has = false;
            } else {
                push_unquoted_byte(&mut current, byte);
                current_has = true;
                last_delimiter_nonws = false;
            }
        }
    }

    if current_has {
        fields.push(current);
    }
    fields
}

fn is_ifs_whitespace(byte: u8, ifs: &[u8]) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n') && ifs.contains(&byte)
}

fn push_unquoted_byte(current: &mut Vec<Piece>, byte: u8) {
    if let Some(last) = current.last_mut()
        && !last.quoted
        && !last.splittable
    {
        last.bytes.push(byte);
        return;
    }
    current.push(Piece {
        bytes: vec![byte],
        quoted: false,
        splittable: false,
    });
}
