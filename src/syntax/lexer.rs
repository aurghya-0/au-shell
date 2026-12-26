//! Byte-preserving shell lexer with source spans.

use crate::diag::{Diagnostic, Span};
use crate::syntax::{Segment, Word};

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

pub(super) struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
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
                    return self.scan_word().map(Some);
                }
                _ => return self.scan_word().map(Some),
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

    fn scan_word(&mut self) -> Result<Token, LexFailure> {
        let start = self.pos;
        let mut segments = Vec::new();

        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            match byte {
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')' => {
                    break;
                }
                b'\'' => {
                    let quote_start = self.pos;
                    self.pos += 1;
                    let content_start = self.pos;
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\'' {
                        self.pos += 1;
                    }
                    if self.pos >= self.bytes.len() {
                        return Err(LexFailure::incomplete(
                            "unterminated single quote",
                            Span::new(quote_start, self.bytes.len()),
                        ));
                    }
                    let content = self.bytes[content_start..self.pos].to_vec();
                    self.pos += 1;
                    push_segment(&mut segments, content, true);
                }
                b'"' => {
                    let quote_start = self.pos;
                    self.pos += 1;
                    let mut content = Vec::new();
                    let mut closed = false;
                    while self.pos < self.bytes.len() {
                        match self.bytes[self.pos] {
                            b'"' => {
                                self.pos += 1;
                                closed = true;
                                break;
                            }
                            b'\\' => {
                                let Some(&next) = self.bytes.get(self.pos + 1) else {
                                    self.pos += 1;
                                    break;
                                };
                                match next {
                                    b'"' | b'\\' | b'$' | b'`' => {
                                        content.push(next);
                                        self.pos += 2;
                                    }
                                    b'\n' => {
                                        self.pos += 2;
                                    }
                                    _ => {
                                        content.push(b'\\');
                                        self.pos += 1;
                                    }
                                }
                            }
                            byte => {
                                content.push(byte);
                                self.pos += 1;
                            }
                        }
                    }
                    if !closed {
                        return Err(LexFailure::incomplete(
                            "unterminated double quote",
                            Span::new(quote_start, self.bytes.len()),
                        ));
                    }
                    push_segment(&mut segments, content, true);
                }
                b'\\' => {
                    let escape_start = self.pos;
                    let Some(&next) = self.bytes.get(self.pos + 1) else {
                        return Err(LexFailure::incomplete(
                            "unterminated escape sequence",
                            Span::new(escape_start, self.bytes.len()),
                        ));
                    };
                    if next == b'\n' {
                        self.pos += 2;
                        continue;
                    }
                    self.pos += 2;
                    push_segment(&mut segments, vec![next], true);
                }
                _ => {
                    let segment_start = self.pos;
                    while self.pos < self.bytes.len() {
                        let current = self.bytes[self.pos];
                        if matches!(
                            current,
                            b' ' | b'\t'
                                | b'\r'
                                | b'\n'
                                | b';'
                                | b'&'
                                | b'|'
                                | b'<'
                                | b'>'
                                | b'('
                                | b')'
                                | b'\''
                                | b'"'
                                | b'\\'
                        ) {
                            break;
                        }
                        self.pos += 1;
                    }
                    let content = self.bytes[segment_start..self.pos].to_vec();
                    push_segment(&mut segments, content, false);
                }
            }
        }

        debug_assert!(self.pos > start);
        Ok(Token {
            kind: TokenKind::Word(Word { segments }),
            span: Span::new(start, self.pos),
        })
    }

    /// Reads one here-document body terminated by `delimiter`.
    ///
    /// For `<<-`, leading tabs are stripped from body lines and from the line
    /// compared with the delimiter. The delimiter line and its newline are
    /// consumed. A missing delimiter reports an incomplete input.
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

fn strip_leading_tabs(mut bytes: &[u8]) -> &[u8] {
    while bytes.first() == Some(&b'\t') {
        bytes = &bytes[1..];
    }
    bytes
}

fn push_segment(segments: &mut Vec<Segment>, bytes: Vec<u8>, quoted: bool) {
    if bytes.is_empty() {
        segments.push(Segment { bytes, quoted });
        return;
    }
    if let Some(last) = segments.last_mut()
        && last.quoted == quoted
    {
        last.bytes.extend_from_slice(&bytes);
        return;
    }
    segments.push(Segment { bytes, quoted });
}
