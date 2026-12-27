//! Byte-preserving shell lexer with source spans and parse-time expansions.

use crate::diag::{Diagnostic, Span};
use crate::syntax::parser::{ParseResult, parse_substitution};
use crate::syntax::{Parameter, ParameterExpansion, ParameterOperator, Program, Word, WordPart};

pub(super) const MAX_EXPANSION_NESTING: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Token {
    pub(crate) kind: TokenKind,
    pub(crate) span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TokenKind {
    Word(Word),
    Newline,
    Semicolon,
    AndIf,
    OrIf,
    Pipe,
    Ampersand,
    LParen,
    RParen,
    Redirection { fd: Option<u32>, kind: RedirOpKind },
    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RedirOpKind {
    Input,
    Output,
    Append,
    Clobber,
    ReadWrite,
    DupInput,
    DupOutput,
    HereDoc,
    HereDocStrip,
}

/// A lexer failure, distinguished by whether more input could complete it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LexFailure {
    pub(crate) diagnostic: Diagnostic,
    pub(crate) incomplete: bool,
}

impl LexFailure {
    fn incomplete(message: impl Into<String>, span: Span) -> Self {
        Self {
            diagnostic: Diagnostic::error(message, span),
            incomplete: true,
        }
    }

    fn error(message: impl Into<String>, span: Span) -> Self {
        Self {
            diagnostic: Diagnostic::error(message, span),
            incomplete: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordMode {
    Normal,
    ParameterOperand,
}

pub(super) struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    substitution_depth: usize,
}

impl<'a> Lexer<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self::new_with_depth(bytes, 0)
    }

    pub(super) fn new_with_depth(bytes: &'a [u8], substitution_depth: usize) -> Self {
        Self {
            bytes,
            pos: 0,
            substitution_depth,
        }
    }

    /// Returns the next token, or `None` at end of input.
    pub(super) fn next_token(&mut self) -> Result<Option<Token>, LexFailure> {
        loop {
            self.skip_horizontal_space();
            if self.pos >= self.bytes.len() {
                return Ok(None);
            }

            let start = self.pos;
            let byte = self.bytes[self.pos];
            match byte {
                b'\n' => {
                    self.pos += 1;
                    return Ok(Some(Token {
                        kind: TokenKind::Newline,
                        span: Span::new(start, self.pos),
                    }));
                }
                b'#' => {
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                    continue;
                }
                b'\\' if self.peek(1) == Some(b'\n') => {
                    self.pos += 2;
                    continue;
                }
                b';' => {
                    self.pos += 1;
                    return Ok(Some(Token {
                        kind: TokenKind::Semicolon,
                        span: Span::new(start, self.pos),
                    }));
                }
                b'(' => {
                    self.pos += 1;
                    return Ok(Some(Token {
                        kind: TokenKind::LParen,
                        span: Span::new(start, self.pos),
                    }));
                }
                b')' => {
                    self.pos += 1;
                    return Ok(Some(Token {
                        kind: TokenKind::RParen,
                        span: Span::new(start, self.pos),
                    }));
                }
                b'&' => {
                    self.pos += 1;
                    if self.peek(0) == Some(b'&') {
                        self.pos += 1;
                        return Ok(Some(Token {
                            kind: TokenKind::AndIf,
                            span: Span::new(start, self.pos),
                        }));
                    }
                    return Ok(Some(Token {
                        kind: TokenKind::Ampersand,
                        span: Span::new(start, self.pos),
                    }));
                }
                b'|' => {
                    self.pos += 1;
                    if self.peek(0) == Some(b'|') {
                        self.pos += 1;
                        return Ok(Some(Token {
                            kind: TokenKind::OrIf,
                            span: Span::new(start, self.pos),
                        }));
                    }
                    return Ok(Some(Token {
                        kind: TokenKind::Pipe,
                        span: Span::new(start, self.pos),
                    }));
                }
                b'<' | b'>' => {
                    let kind = self.scan_redirection_operator(start)?;
                    return Ok(Some(Token {
                        kind: TokenKind::Redirection { fd: None, kind },
                        span: Span::new(start, self.pos),
                    }));
                }
                b'0'..=b'9' => {
                    let digits_end = self.scan_digits(self.pos);
                    if matches!(self.bytes.get(digits_end), Some(b'<' | b'>')) {
                        let fd_bytes = &self.bytes[start..digits_end];
                        let fd = std::str::from_utf8(fd_bytes)
                            .ok()
                            .and_then(|text| text.parse::<u32>().ok());
                        let Some(fd) = fd else {
                            return Err(LexFailure::error(
                                "invalid file descriptor number",
                                Span::new(start, digits_end),
                            ));
                        };
                        self.pos = digits_end;
                        let kind = self.scan_redirection_operator(start)?;
                        return Ok(Some(Token {
                            kind: TokenKind::Redirection { fd: Some(fd), kind },
                            span: Span::new(start, self.pos),
                        }));
                    }
                    return self.scan_word();
                }
                _ => return self.scan_word(),
            }
        }
    }

    fn skip_horizontal_space(&mut self) {
        loop {
            while let Some(&byte) = self.bytes.get(self.pos) {
                if byte == b' ' || byte == b'\t' || byte == b'\r' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.bytes.get(self.pos) == Some(&b'\\')
                && self.bytes.get(self.pos + 1) == Some(&b'\n')
            {
                self.pos += 2;
                continue;
            }
            break;
        }
    }

    fn peek(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn scan_digits(&self, mut pos: usize) -> usize {
        while matches!(self.bytes.get(pos), Some(b'0'..=b'9')) {
            pos += 1;
        }
        pos
    }

    fn scan_redirection_operator(&mut self, start: usize) -> Result<RedirOpKind, LexFailure> {
        let byte = self.bytes[self.pos];
        self.pos += 1;
        let kind = match byte {
            b'<' => match self.peek(0) {
                Some(b'<') => {
                    self.pos += 1;
                    if self.peek(0) == Some(b'-') {
                        self.pos += 1;
                        RedirOpKind::HereDocStrip
                    } else {
                        RedirOpKind::HereDoc
                    }
                }
                Some(b'&') => {
                    self.pos += 1;
                    RedirOpKind::DupInput
                }
                Some(b'>') => {
                    self.pos += 1;
                    RedirOpKind::ReadWrite
                }
                _ => RedirOpKind::Input,
            },
            b'>' => match self.peek(0) {
                Some(b'>') => {
                    self.pos += 1;
                    RedirOpKind::Append
                }
                Some(b'|') => {
                    self.pos += 1;
                    RedirOpKind::Clobber
                }
                Some(b'&') => {
                    self.pos += 1;
                    RedirOpKind::DupOutput
                }
                _ => RedirOpKind::Output,
            },
            _ => {
                return Err(LexFailure::error(
                    "invalid redirection operator",
                    Span::new(start, self.pos),
                ));
            }
        };
        Ok(kind)
    }

    fn scan_word(&mut self) -> Result<Option<Token>, LexFailure> {
        let start = self.pos;
        let mut parts = Vec::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if is_word_delimiter(byte) {
                break;
            }
            match byte {
                b'\'' => self.scan_single_quote(&mut parts)?,
                b'"' => self.scan_double_quote(&mut parts)?,
                b'\\' => self.scan_backslash(&mut parts)?,
                b'$' => self.scan_dollar(&mut parts, false)?,
                _ => self.scan_literal_run(&mut parts, WordMode::Normal)?,
            }
        }
        debug_assert!(self.pos > start);
        Ok(Some(Token {
            kind: TokenKind::Word(Word { parts }),
            span: Span::new(start, self.pos),
        }))
    }

    fn scan_word_parts(&mut self, mode: WordMode) -> Result<Word, LexFailure> {
        let mut parts = Vec::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if mode == WordMode::Normal && is_word_delimiter(byte) {
                break;
            }
            if mode == WordMode::ParameterOperand && byte == b'}' {
                break;
            }
            match byte {
                b'\'' => self.scan_single_quote(&mut parts)?,
                b'"' => self.scan_double_quote(&mut parts)?,
                b'\\' => self.scan_backslash(&mut parts)?,
                b'$' => self.scan_dollar(&mut parts, false)?,
                _ => self.scan_literal_run(&mut parts, mode)?,
            }
        }
        Ok(Word { parts })
    }

    fn scan_literal_run(
        &mut self,
        parts: &mut Vec<WordPart>,
        mode: WordMode,
    ) -> Result<(), LexFailure> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            let stop = match mode {
                WordMode::Normal => is_word_delimiter(byte) || is_quote_or_expansion(byte),
                WordMode::ParameterOperand => byte == b'}' || is_quote_or_expansion(byte),
            };
            if stop {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            let byte = self.bytes[self.pos];
            self.pos += 1;
            push_literal(parts, vec![byte], false);
        } else {
            push_literal(parts, self.bytes[start..self.pos].to_vec(), false);
        }
        Ok(())
    }

    fn scan_single_quote(&mut self, parts: &mut Vec<WordPart>) -> Result<(), LexFailure> {
        let open = self.pos;
        self.pos += 1;
        let content_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\'' {
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Err(LexFailure::incomplete(
                "unterminated single quote",
                Span::new(open, self.bytes.len()),
            ));
        }
        let content = self.bytes[content_start..self.pos].to_vec();
        self.pos += 1;
        push_literal(parts, content, true);
        Ok(())
    }

    fn scan_double_quote(&mut self, parts: &mut Vec<WordPart>) -> Result<(), LexFailure> {
        let open = self.pos;
        self.pos += 1;
        let before = parts.len();
        loop {
            if self.pos >= self.bytes.len() {
                return Err(LexFailure::incomplete(
                    "unterminated double quote",
                    Span::new(open, self.bytes.len()),
                ));
            }
            match self.bytes[self.pos] {
                b'"' => {
                    self.pos += 1;
                    if parts.len() == before {
                        push_literal(parts, Vec::new(), true);
                    }
                    return Ok(());
                }
                b'\\' => {
                    if self.pos + 1 >= self.bytes.len() {
                        self.pos += 1;
                        continue;
                    }
                    let next = self.bytes[self.pos + 1];
                    match next {
                        b'"' | b'\\' | b'$' | b'`' => {
                            push_literal(parts, vec![next], true);
                            self.pos += 2;
                        }
                        b'\n' => {
                            self.pos += 2;
                        }
                        _ => {
                            push_literal(parts, vec![b'\\'], true);
                            self.pos += 1;
                        }
                    }
                }
                b'$' => self.scan_dollar(parts, true)?,
                _ => {
                    let start = self.pos;
                    while self.pos < self.bytes.len()
                        && !matches!(self.bytes[self.pos], b'"' | b'\\' | b'$')
                    {
                        self.pos += 1;
                    }
                    push_literal(parts, self.bytes[start..self.pos].to_vec(), true);
                }
            }
        }
    }

    fn scan_backslash(&mut self, parts: &mut Vec<WordPart>) -> Result<(), LexFailure> {
        let start = self.pos;
        if self.pos + 1 >= self.bytes.len() {
            return Err(LexFailure::incomplete(
                "unterminated escape sequence",
                Span::new(start, self.bytes.len()),
            ));
        }
        let next = self.bytes[self.pos + 1];
        if next == b'\n' {
            self.pos += 2;
            return Ok(());
        }
        self.pos += 2;
        push_literal(parts, vec![next], true);
        Ok(())
    }

    fn scan_dollar(&mut self, parts: &mut Vec<WordPart>, quoted: bool) -> Result<(), LexFailure> {
        if let Some(part) = self.scan_dollar_expansion(quoted)? {
            parts.push(part);
        } else {
            self.pos += 1;
            push_literal(parts, vec![b'$'], quoted);
        }
        Ok(())
    }

    fn scan_dollar_expansion(&mut self, quoted: bool) -> Result<Option<WordPart>, LexFailure> {
        let start = self.pos;
        let Some(next) = self.peek(1) else {
            return Ok(None);
        };
        match next {
            b'(' => {
                if self.peek(2) == Some(b'(') {
                    let parts = self.scan_arithmetic()?;
                    Ok(Some(WordPart::Arithmetic { parts, quoted }))
                } else {
                    let program = self.scan_command_substitution()?;
                    Ok(Some(WordPart::CommandSubstitution {
                        program: Box::new(program),
                        quoted,
                    }))
                }
            }
            b'{' => {
                let expansion = self.scan_parameter_expansion()?;
                Ok(Some(WordPart::Parameter { expansion, quoted }))
            }
            byte if is_name_start(byte) => {
                self.pos = start + 2;
                while self.pos < self.bytes.len() && is_name_char(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                let name = self.bytes[start + 1..self.pos].to_vec();
                Ok(Some(WordPart::Parameter {
                    expansion: ParameterExpansion {
                        parameter: Parameter::Name(name),
                        length: false,
                        operator: None,
                    },
                    quoted,
                }))
            }
            byte if byte.is_ascii_digit() => {
                self.pos = start + 2;
                Ok(Some(WordPart::Parameter {
                    expansion: ParameterExpansion {
                        parameter: Parameter::Positional(usize::from(byte - b'0')),
                        length: false,
                        operator: None,
                    },
                    quoted,
                }))
            }
            b'?' | b'$' | b'#' | b'@' | b'*' | b'!' => {
                self.pos = start + 2;
                let parameter = match next {
                    b'?' => Parameter::Status,
                    b'$' => Parameter::ProcessId,
                    b'#' => Parameter::Count,
                    b'@' => Parameter::At,
                    b'*' => Parameter::Star,
                    b'!' => Parameter::Bang,
                    _ => unreachable!("matched special parameter"),
                };
                Ok(Some(WordPart::Parameter {
                    expansion: ParameterExpansion {
                        parameter,
                        length: false,
                        operator: None,
                    },
                    quoted,
                }))
            }
            _ => Ok(None),
        }
    }

    fn scan_parameter_expansion(&mut self) -> Result<ParameterExpansion, LexFailure> {
        let start = self.pos;
        self.pos += 2; // `${`
        if self.pos >= self.bytes.len() {
            return Err(LexFailure::incomplete(
                "unterminated parameter expansion",
                Span::new(start, self.bytes.len()),
            ));
        }

        let mut length = false;
        if self.bytes[self.pos] == b'#' && self.bytes.get(self.pos + 1) != Some(&b'}') {
            length = true;
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Err(LexFailure::incomplete(
                "unterminated parameter expansion",
                Span::new(start, self.bytes.len()),
            ));
        }

        let byte = self.bytes[self.pos];
        let parameter = if is_name_start(byte) {
            let name_start = self.pos;
            self.pos += 1;
            while self.pos < self.bytes.len() && is_name_char(self.bytes[self.pos]) {
                self.pos += 1;
            }
            Parameter::Name(self.bytes[name_start..self.pos].to_vec())
        } else if byte.is_ascii_digit() {
            let digits_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            let digits = std::str::from_utf8(&self.bytes[digits_start..self.pos])
                .map_err(|_| LexFailure::error("bad substitution", Span::new(start, self.pos)))?;
            let index = digits
                .parse::<usize>()
                .map_err(|_| LexFailure::error("bad substitution", Span::new(start, self.pos)))?;
            Parameter::Positional(index)
        } else {
            let parameter = match byte {
                b'?' => Parameter::Status,
                b'$' => Parameter::ProcessId,
                b'#' => Parameter::Count,
                b'@' => Parameter::At,
                b'*' => Parameter::Star,
                b'!' => Parameter::Bang,
                _ => {
                    return Err(LexFailure::error(
                        "bad substitution",
                        Span::new(start, self.pos + 1),
                    ));
                }
            };
            self.pos += 1;
            parameter
        };

        if self.pos >= self.bytes.len() {
            return Err(LexFailure::incomplete(
                "unterminated parameter expansion",
                Span::new(start, self.bytes.len()),
            ));
        }

        if length {
            if self.bytes[self.pos] != b'}' {
                return Err(LexFailure::error(
                    "bad substitution",
                    Span::new(start, self.pos + 1),
                ));
            }
            self.pos += 1;
            return Ok(ParameterExpansion {
                parameter,
                length: true,
                operator: None,
            });
        }

        if self.bytes[self.pos] == b'}' {
            self.pos += 1;
            return Ok(ParameterExpansion {
                parameter,
                length: false,
                operator: None,
            });
        }

        let (colon, kind) = if self.bytes[self.pos] == b':' {
            let Some(next) = self.peek(1) else {
                return Err(LexFailure::incomplete(
                    "unterminated parameter expansion",
                    Span::new(start, self.bytes.len()),
                ));
            };
            if !matches!(next, b'-' | b'=' | b'?' | b'+') {
                return Err(LexFailure::error(
                    "bad substitution",
                    Span::new(start, self.pos + 2),
                ));
            }
            self.pos += 2;
            (true, next)
        } else {
            let next = self.bytes[self.pos];
            if matches!(next, b'-' | b'=' | b'?' | b'+') {
                self.pos += 1;
                (false, next)
            } else if matches!(next, b'#' | b'%') {
                let trim = next;
                self.pos += 1;
                let longest = self.bytes.get(self.pos) == Some(&trim);
                if longest {
                    self.pos += 1;
                }
                let pattern = self.scan_parameter_operand(start)?;
                let operator = if trim == b'#' {
                    ParameterOperator::TrimPrefix { longest, pattern }
                } else {
                    ParameterOperator::TrimSuffix { longest, pattern }
                };
                return Ok(ParameterExpansion {
                    parameter,
                    length: false,
                    operator: Some(operator),
                });
            } else {
                return Err(LexFailure::error(
                    "bad substitution",
                    Span::new(start, self.pos + 1),
                ));
            }
        };

        let word = self.scan_parameter_operand(start)?;
        let operator = match kind {
            b'-' => ParameterOperator::Default { colon, word },
            b'=' => ParameterOperator::Assign { colon, word },
            b'?' => ParameterOperator::Error { colon, word },
            b'+' => ParameterOperator::Alternate { colon, word },
            _ => unreachable!("validated parameter operator"),
        };
        Ok(ParameterExpansion {
            parameter,
            length: false,
            operator: Some(operator),
        })
    }

    fn scan_parameter_operand(&mut self, start: usize) -> Result<Word, LexFailure> {
        let word = self.scan_word_parts(WordMode::ParameterOperand)?;
        if self.pos >= self.bytes.len() {
            return Err(LexFailure::incomplete(
                "unterminated parameter expansion",
                Span::new(start, self.bytes.len()),
            ));
        }
        if self.bytes[self.pos] != b'}' {
            return Err(LexFailure::error(
                "bad substitution",
                Span::new(start, self.pos + 1),
            ));
        }
        self.pos += 1;
        Ok(word)
    }

    fn scan_arithmetic(&mut self) -> Result<Vec<WordPart>, LexFailure> {
        let start = self.pos;
        if self.substitution_depth >= MAX_EXPANSION_NESTING {
            return Err(LexFailure::error(
                "maximum nesting depth exceeded",
                Span::new(start, self.pos + 3),
            ));
        }
        self.pos += 3; // `$((`
        let content_start = self.pos;
        let mut depth = 0usize;
        loop {
            if self.pos >= self.bytes.len() {
                return Err(LexFailure::incomplete(
                    "unterminated arithmetic expansion",
                    Span::new(start, self.bytes.len()),
                ));
            }
            match self.bytes[self.pos] {
                b'$' if self.peek(1) == Some(b'(') => {
                    if self.peek(2) == Some(b'(') {
                        self.skip_arithmetic_source(start)?;
                    } else {
                        self.pos += 2;
                        self.scan_command_body(start, 1)?;
                    }
                }
                b'$' if self.peek(1) == Some(b'{') => {
                    self.skip_braced_source(start, 1)?;
                }
                b'(' => {
                    depth += 1;
                    self.pos += 1;
                }
                b')' => {
                    if depth > 0 {
                        depth -= 1;
                        self.pos += 1;
                    } else if self.peek(1) == Some(b')') {
                        let end = self.pos;
                        self.pos += 2;
                        let content = &self.bytes[content_start..end];
                        let mut inner = Lexer::new_with_depth(content, self.substitution_depth + 1);
                        return inner.scan_arithmetic_parts();
                    } else {
                        return Err(LexFailure::incomplete(
                            "unterminated arithmetic expansion",
                            Span::new(start, self.bytes.len()),
                        ));
                    }
                }
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        self.pos += 1;
                    }
                }
                _ => self.pos += 1,
            }
        }
    }

    fn scan_arithmetic_parts(&mut self) -> Result<Vec<WordPart>, LexFailure> {
        let mut parts = Vec::new();
        while self.pos < self.bytes.len() {
            if self.bytes[self.pos] == b'$' {
                if let Some(part) = self.scan_dollar_expansion(false)? {
                    parts.push(part);
                    continue;
                }
                self.pos += 1;
                push_literal(&mut parts, vec![b'$'], false);
                continue;
            }
            let start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'$' {
                self.pos += 1;
            }
            push_literal(&mut parts, self.bytes[start..self.pos].to_vec(), false);
        }
        Ok(parts)
    }

    fn scan_command_substitution(&mut self) -> Result<Program, LexFailure> {
        let start = self.pos;
        self.pos += 2; // `$(`
        let content_start = self.pos;
        self.scan_command_body(start, 1)?;
        let content_end = self.pos - 1;
        if self.substitution_depth >= MAX_EXPANSION_NESTING {
            return Err(LexFailure::error(
                "maximum nesting depth exceeded",
                Span::new(start, self.pos),
            ));
        }
        let inner = &self.bytes[content_start..content_end];
        match parse_substitution(inner, self.substitution_depth + 1) {
            ParseResult::Complete(program) => Ok(program),
            ParseResult::Incomplete(diagnostic) => Err(LexFailure {
                diagnostic: diagnostic.with_offset(content_start),
                incomplete: true,
            }),
            ParseResult::Error(diagnostic) => Err(LexFailure {
                diagnostic: diagnostic.with_offset(content_start),
                incomplete: false,
            }),
        }
    }

    fn scan_command_body(&mut self, start: usize, depth: usize) -> Result<(), LexFailure> {
        if depth > MAX_EXPANSION_NESTING {
            return Err(LexFailure::error(
                "maximum nesting depth exceeded",
                Span::new(start, self.pos),
            ));
        }
        let mut paren_depth = 1usize;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        self.pos += 1;
                    }
                }
                b'\'' => self.skip_single_quote_source(start)?,
                b'"' => self.skip_double_quote_source(start, depth)?,
                b'#' if self.at_comment_start(self.pos) => {
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                b'$' if self.peek(1) == Some(b'(') => {
                    if self.peek(2) == Some(b'(') {
                        self.skip_arithmetic_source(start)?;
                    } else {
                        self.pos += 2;
                        self.scan_command_body(start, depth + 1)?;
                    }
                }
                b'$' if self.peek(1) == Some(b'{') => {
                    self.skip_braced_source(start, depth + 1)?;
                }
                b'(' => {
                    paren_depth = paren_depth.saturating_add(1);
                    self.pos += 1;
                }
                b')' => {
                    if paren_depth == 1 {
                        self.pos += 1;
                        return Ok(());
                    }
                    paren_depth -= 1;
                    self.pos += 1;
                }
                _ => self.pos += 1,
            }
        }
        Err(LexFailure::incomplete(
            "unterminated command substitution",
            Span::new(start, self.bytes.len()),
        ))
    }

    fn at_comment_start(&self, position: usize) -> bool {
        position == 0
            || matches!(
                self.bytes[position - 1],
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')'
            )
    }

    fn skip_single_quote_source(&mut self, _construct_start: usize) -> Result<(), LexFailure> {
        let open = self.pos;
        self.pos += 1;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\'' {
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Err(LexFailure::incomplete(
                "unterminated single quote",
                Span::new(open, self.bytes.len()),
            ));
        }
        self.pos += 1;
        Ok(())
    }

    fn skip_double_quote_source(
        &mut self,
        construct_start: usize,
        depth: usize,
    ) -> Result<(), LexFailure> {
        let open = self.pos;
        self.pos += 1;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        self.pos += 1;
                    }
                }
                b'"' => {
                    self.pos += 1;
                    return Ok(());
                }
                b'$' if self.peek(1) == Some(b'(') => {
                    if self.peek(2) == Some(b'(') {
                        self.skip_arithmetic_source(open)?;
                    } else {
                        self.pos += 2;
                        self.scan_command_body(open, depth + 1)?;
                    }
                }
                b'$' if self.peek(1) == Some(b'{') => {
                    self.skip_braced_source(open, depth + 1)?;
                }
                _ => self.pos += 1,
            }
        }
        let _ = construct_start;
        Err(LexFailure::incomplete(
            "unterminated double quote",
            Span::new(open, self.bytes.len()),
        ))
    }

    fn skip_braced_source(
        &mut self,
        construct_start: usize,
        depth: usize,
    ) -> Result<(), LexFailure> {
        if depth > MAX_EXPANSION_NESTING {
            return Err(LexFailure::error(
                "maximum nesting depth exceeded",
                Span::new(construct_start, self.pos),
            ));
        }
        let open = self.pos;
        self.pos += 2; // `${`
        let mut brace_depth = 1usize;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        self.pos += 1;
                    }
                }
                b'\'' => self.skip_single_quote_source(open)?,
                b'"' => self.skip_double_quote_source(open, depth + 1)?,
                b'$' if self.peek(1) == Some(b'(') => {
                    if self.peek(2) == Some(b'(') {
                        self.skip_arithmetic_source(open)?;
                    } else {
                        self.pos += 2;
                        self.scan_command_body(open, depth + 1)?;
                    }
                }
                b'$' if self.peek(1) == Some(b'{') => {
                    self.pos += 2;
                    brace_depth += 1;
                }
                b'}' => {
                    self.pos += 1;
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        return Ok(());
                    }
                }
                _ => self.pos += 1,
            }
        }
        Err(LexFailure::incomplete(
            "unterminated parameter expansion",
            Span::new(open, self.bytes.len()),
        ))
    }

    fn skip_arithmetic_source(&mut self, construct_start: usize) -> Result<(), LexFailure> {
        let open = self.pos;
        self.pos += 3; // `$((`
        let mut depth = 0usize;
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b'(' => {
                    depth += 1;
                    self.pos += 1;
                }
                b')' => {
                    if depth > 0 {
                        depth -= 1;
                        self.pos += 1;
                    } else if self.peek(1) == Some(b')') {
                        self.pos += 2;
                        return Ok(());
                    } else {
                        break;
                    }
                }
                b'\\' => {
                    self.pos += 1;
                    if self.pos < self.bytes.len() {
                        self.pos += 1;
                    }
                }
                _ => self.pos += 1,
            }
        }
        let _ = construct_start;
        Err(LexFailure::incomplete(
            "unterminated arithmetic expansion",
            Span::new(open, self.bytes.len()),
        ))
    }

    /// Reads one here-document body terminated by `delimiter`.
    pub(super) fn read_heredoc(
        &mut self,
        delimiter: &[u8],
        strip_tabs: bool,
        span: Span,
    ) -> Result<Vec<u8>, LexFailure> {
        let mut body = Vec::new();
        loop {
            if self.pos >= self.bytes.len() {
                return Err(LexFailure::incomplete(
                    format!(
                        "unterminated here-document (wanted `{}`)",
                        String::from_utf8_lossy(delimiter)
                    ),
                    span,
                ));
            }

            let line_start = self.pos;
            let line_end = self.bytes[line_start..]
                .iter()
                .position(|&byte| byte == b'\n')
                .map_or(self.bytes.len(), |offset| line_start + offset);
            let has_newline = line_end < self.bytes.len();
            let raw_line = &self.bytes[line_start..line_end];
            let line = if strip_tabs {
                strip_leading_tabs(raw_line)
            } else {
                raw_line
            };

            if line == delimiter {
                self.pos = line_end + usize::from(has_newline);
                return Ok(body);
            }

            body.extend_from_slice(line);
            if has_newline {
                body.push(b'\n');
            }
            self.pos = line_end + usize::from(has_newline);
        }
    }
}

/// Parses an unquoted here-document body into a word AST at parse time.
pub(super) fn parse_heredoc_word(bytes: &[u8]) -> Result<Word, LexFailure> {
    let mut lexer = Lexer::new(bytes);
    let mut parts = Vec::new();
    while lexer.pos < bytes.len() {
        match bytes[lexer.pos] {
            b'\\' => {
                let start = lexer.pos;
                lexer.pos += 1;
                let Some(&next) = bytes.get(lexer.pos) else {
                    push_literal(&mut parts, vec![b'\\'], true);
                    break;
                };
                match next {
                    b'$' | b'`' | b'\\' => {
                        lexer.pos += 1;
                        push_literal(&mut parts, vec![next], true);
                    }
                    b'\n' => {
                        lexer.pos += 1;
                    }
                    _ => push_literal(&mut parts, vec![b'\\'], true),
                }
                let _ = start;
            }
            b'$' => lexer.scan_dollar(&mut parts, true)?,
            _ => {
                let start = lexer.pos;
                while lexer.pos < bytes.len() && !matches!(bytes[lexer.pos], b'\\' | b'$') {
                    lexer.pos += 1;
                }
                push_literal(&mut parts, bytes[start..lexer.pos].to_vec(), true);
            }
        }
    }
    Ok(Word { parts })
}

fn strip_leading_tabs(mut bytes: &[u8]) -> &[u8] {
    while bytes.first() == Some(&b'\t') {
        bytes = &bytes[1..];
    }
    bytes
}

fn is_word_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')'
    )
}

fn is_quote_or_expansion(byte: u8) -> bool {
    matches!(byte, b'\'' | b'"' | b'\\' | b'$')
}

fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_name_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn push_literal(parts: &mut Vec<WordPart>, bytes: Vec<u8>, quoted: bool) {
    if let Some(WordPart::Literal {
        bytes: last,
        quoted: last_quoted,
    }) = parts.last_mut()
        && *last_quoted == quoted
    {
        last.extend_from_slice(&bytes);
        return;
    }
    parts.push(WordPart::Literal { bytes, quoted });
}
