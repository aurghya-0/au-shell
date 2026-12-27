//! Recursive-descent parser for the Phase 2 shell grammar.

use crate::diag::{Diagnostic, Span};
use crate::syntax::lexer::{LexFailure, Lexer, RedirOpKind, Token, TokenKind, parse_heredoc_word};
use crate::syntax::{
    AndOr, AndOrOp, Assignment, Command, CommandKind, Heredoc, List, ListItem, Pipeline, Program,
    Redirection, RedirectionKind, SimpleCommand, Word, WordPart,
};

pub(super) const MAX_NESTING: usize = 64;

/// Parser result, used by interactive input to request continuation lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseResult {
    Complete(Program),
    Incomplete(Diagnostic),
    Error(Diagnostic),
}

/// Parses one input buffer.
pub fn parse(bytes: &[u8]) -> ParseResult {
    parse_with_depth(bytes, 0)
}

fn parse_with_depth(bytes: &[u8], substitution_depth: usize) -> ParseResult {
    let mut parser = Parser::new(bytes, substitution_depth);
    match parser.parse_program() {
        Ok(program) => ParseResult::Complete(program),
        Err(ParseFailure::Incomplete(diagnostic)) => ParseResult::Incomplete(diagnostic),
        Err(ParseFailure::Error(diagnostic)) => ParseResult::Error(diagnostic),
    }
}

pub(super) fn parse_substitution(bytes: &[u8], substitution_depth: usize) -> ParseResult {
    parse_with_depth(bytes, substitution_depth)
}

/// Parses one input buffer, treating incomplete input as an error.
pub fn parse_program(bytes: &[u8]) -> Result<Program, Diagnostic> {
    match parse(bytes) {
        ParseResult::Complete(program) => Ok(program),
        ParseResult::Incomplete(diagnostic) | ParseResult::Error(diagnostic) => Err(diagnostic),
    }
}

enum ParseFailure {
    Incomplete(Diagnostic),
    Error(Diagnostic),
}

impl ParseFailure {
    fn from_lex(failure: LexFailure) -> Self {
        if failure.incomplete {
            Self::Incomplete(failure.diagnostic)
        } else {
            Self::Error(failure.diagnostic)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Context {
    Top,
    Group,
    Subshell,
}

struct PendingHeredoc {
    body_index: usize,
    delimiter: Vec<u8>,
    quoted: bool,
    strip_tabs: bool,
    span: Span,
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    bytes_len: usize,
    lookahead: Option<Token>,
    pending_heredocs: Vec<PendingHeredoc>,
    heredocs: Vec<Heredoc>,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8], substitution_depth: usize) -> Self {
        Self {
            lexer: Lexer::new_with_depth(bytes, substitution_depth),
            bytes_len: bytes.len(),
            lookahead: None,
            pending_heredocs: Vec::new(),
            heredocs: Vec::new(),
        }
    }

    fn parse_program(&mut self) -> Result<Program, ParseFailure> {
        self.skip_newlines()?;
        let list = if self.at_eof()? {
            List { items: Vec::new() }
        } else {
            self.parse_list(Context::Top, 0)?
        };

        let token = self.peek()?.clone();
        if !matches!(token.kind, TokenKind::Eof) {
            return Err(self.unexpected(&token));
        }
        if let Some(first) = self.pending_heredocs.first() {
            return Err(ParseFailure::Incomplete(Diagnostic::error(
                format!(
                    "unterminated here-document (wanted `{}`)",
                    String::from_utf8_lossy(&first.delimiter)
                ),
                first.span,
            )));
        }

        Ok(Program {
            list,
            heredocs: std::mem::take(&mut self.heredocs),
        })
    }

    fn ensure_lookahead(&mut self) -> Result<(), ParseFailure> {
        if self.lookahead.is_none() {
            let token = match self.lexer.next_token() {
                Ok(Some(token)) => token,
                Ok(None) => Token {
                    kind: TokenKind::Eof,
                    span: Span::at(self.bytes_len),
                },
                Err(failure) => return Err(ParseFailure::from_lex(failure)),
            };
            self.lookahead = Some(token);
        }
        Ok(())
    }

    fn peek(&mut self) -> Result<&Token, ParseFailure> {
        self.ensure_lookahead()?;
        Ok(self.lookahead.as_ref().expect("lookahead is populated"))
    }

    fn bump(&mut self) -> Result<Token, ParseFailure> {
        self.ensure_lookahead()?;
        let token = self.lookahead.take().expect("lookahead is populated");
        if matches!(token.kind, TokenKind::Newline) {
            self.read_pending_heredocs()?;
        }
        Ok(token)
    }

    fn read_pending_heredocs(&mut self) -> Result<(), ParseFailure> {
        if self.pending_heredocs.is_empty() {
            return Ok(());
        }
        let pending = std::mem::take(&mut self.pending_heredocs);
        for spec in pending {
            let body = self
                .lexer
                .read_heredoc(&spec.delimiter, spec.strip_tabs, spec.span)
                .map_err(ParseFailure::from_lex)?;
            let word = if spec.quoted {
                None
            } else {
                Some(parse_heredoc_word(&body).map_err(ParseFailure::from_lex)?)
            };
            if let Some(slot) = self.heredocs.get_mut(spec.body_index) {
                *slot = Heredoc { raw: body, word };
            }
        }
        Ok(())
    }

    fn at_eof(&mut self) -> Result<bool, ParseFailure> {
        Ok(matches!(self.peek()?.kind, TokenKind::Eof))
    }

    fn skip_newlines(&mut self) -> Result<(), ParseFailure> {
        while matches!(self.peek()?.kind, TokenKind::Newline) {
            self.bump()?;
        }
        Ok(())
    }

    fn at_terminator(&mut self, context: Context) -> Result<bool, ParseFailure> {
        let token = self.peek()?.clone();
        Ok(match (context, &token.kind) {
            (Context::Subshell, TokenKind::RParen) => true,
            (Context::Group, TokenKind::Word(word)) => word.is_plain(b"}"),
            _ => false,
        })
    }

    fn parse_list(&mut self, context: Context, depth: usize) -> Result<List, ParseFailure> {
        self.skip_newlines()?;
        let mut items = Vec::new();

        loop {
            if self.at_eof()? || self.at_terminator(context)? {
                break;
            }

            let and_or = self.parse_and_or(context, depth)?;
            let token = self.peek()?.clone();
            match token.kind {
                TokenKind::Semicolon => {
                    self.bump()?;
                    items.push(ListItem {
                        and_or,
                        background: false,
                    });
                    self.skip_newlines()?;
                    if self.at_eof()? || self.at_terminator(context)? {
                        break;
                    }
                }
                TokenKind::Ampersand => {
                    self.bump()?;
                    items.push(ListItem {
                        and_or,
                        background: true,
                    });
                    self.skip_newlines()?;
                    if self.at_eof()? || self.at_terminator(context)? {
                        break;
                    }
                }
                TokenKind::Newline => {
                    self.bump()?;
                    items.push(ListItem {
                        and_or,
                        background: false,
                    });
                    self.skip_newlines()?;
                    if self.at_eof()? || self.at_terminator(context)? {
                        break;
                    }
                }
                TokenKind::Eof => {
                    items.push(ListItem {
                        and_or,
                        background: false,
                    });
                    break;
                }
                TokenKind::RParen if context == Context::Subshell => {
                    items.push(ListItem {
                        and_or,
                        background: false,
                    });
                    break;
                }
                _ => return Err(self.unexpected(&token)),
            }
        }

        Ok(List { items })
    }

    fn parse_and_or(&mut self, context: Context, depth: usize) -> Result<AndOr, ParseFailure> {
        let first = self.parse_pipeline(context, depth)?;
        let mut rest = Vec::new();

        loop {
            let token = self.peek()?.clone();
            let op = match token.kind {
                TokenKind::AndIf => AndOrOp::And,
                TokenKind::OrIf => AndOrOp::Or,
                _ => break,
            };
            self.bump()?;
            self.skip_newlines()?;
            let pipeline = self.parse_pipeline(context, depth)?;
            rest.push((op, pipeline));
        }

        Ok(AndOr { first, rest })
    }

    fn parse_pipeline(&mut self, context: Context, depth: usize) -> Result<Pipeline, ParseFailure> {
        let mut negated = false;
        while let TokenKind::Word(word) = &self.peek()?.kind
            && word.is_plain(b"!")
        {
            self.bump()?;
            negated = !negated;
        }

        let mut commands = vec![self.parse_command(context, depth)?];
        while matches!(self.peek()?.kind, TokenKind::Pipe) {
            self.bump()?;
            self.skip_newlines()?;
            commands.push(self.parse_command(context, depth)?);
        }

        Ok(Pipeline { negated, commands })
    }

    fn parse_command(&mut self, context: Context, depth: usize) -> Result<Command, ParseFailure> {
        let token = self.peek()?.clone();
        match &token.kind {
            TokenKind::LParen => {
                self.bump()?;
                let list = self.parse_nested_list(Context::Subshell, depth, token.span)?;
                let close = self.peek()?.clone();
                match close.kind {
                    TokenKind::RParen => {
                        if list.items.is_empty() {
                            return Err(ParseFailure::Error(Diagnostic::error(
                                "empty subshell",
                                close.span,
                            )));
                        }
                        self.bump()?;
                    }
                    TokenKind::Eof => {
                        return Err(ParseFailure::Incomplete(Diagnostic::error(
                            "unexpected end of input, expected `)`",
                            Span::at(self.bytes_len),
                        )));
                    }
                    _ => return Err(self.unexpected(&close)),
                }
                let redirections = self.parse_trailing_redirections()?;
                Ok(Command {
                    kind: CommandKind::Subshell(list),
                    redirections,
                })
            }
            TokenKind::Word(word) if word.is_plain(b"{") => {
                self.bump()?;
                let list = self.parse_nested_list(Context::Group, depth, token.span)?;
                let close = self.peek()?.clone();
                match &close.kind {
                    TokenKind::Word(word) if word.is_plain(b"}") => {
                        if list.items.is_empty() {
                            return Err(ParseFailure::Error(Diagnostic::error(
                                "empty command group",
                                close.span,
                            )));
                        }
                        self.bump()?;
                    }
                    TokenKind::Eof => {
                        return Err(ParseFailure::Incomplete(Diagnostic::error(
                            "unexpected end of input, expected `}`",
                            Span::at(self.bytes_len),
                        )));
                    }
                    _ => return Err(self.unexpected(&close)),
                }
                let redirections = self.parse_trailing_redirections()?;
                Ok(Command {
                    kind: CommandKind::Group(list),
                    redirections,
                })
            }
            TokenKind::Word(word) if word.is_plain(b"}") => Err(ParseFailure::Error(
                Diagnostic::error("unexpected `}`", token.span),
            )),
            TokenKind::Eof => Err(ParseFailure::Incomplete(Diagnostic::error(
                "unexpected end of input",
                Span::at(self.bytes_len),
            ))),
            TokenKind::RParen => Err(ParseFailure::Error(Diagnostic::error(
                "unexpected `)`",
                token.span,
            ))),
            TokenKind::Newline
            | TokenKind::Semicolon
            | TokenKind::AndIf
            | TokenKind::OrIf
            | TokenKind::Pipe
            | TokenKind::Ampersand => Err(ParseFailure::Error(Diagnostic::error(
                "expected command",
                token.span,
            ))),
            TokenKind::Word(_) | TokenKind::Redirection { .. } => {
                let _ = context;
                let (simple, redirections) = self.parse_simple_command()?;
                Ok(Command {
                    kind: CommandKind::Simple(simple),
                    redirections,
                })
            }
        }
    }

    fn parse_nested_list(
        &mut self,
        context: Context,
        depth: usize,
        opening_span: Span,
    ) -> Result<List, ParseFailure> {
        if depth >= MAX_NESTING {
            return Err(ParseFailure::Error(Diagnostic::error(
                "maximum nesting depth exceeded",
                opening_span,
            )));
        }
        self.parse_list(context, depth + 1)
    }

    fn parse_trailing_redirections(&mut self) -> Result<Vec<Redirection>, ParseFailure> {
        let mut redirections = Vec::new();
        while let TokenKind::Redirection { .. } = self.peek()?.kind {
            redirections.push(self.parse_redirection()?);
        }
        Ok(redirections)
    }

    fn parse_simple_command(&mut self) -> Result<(SimpleCommand, Vec<Redirection>), ParseFailure> {
        let mut assignments = Vec::new();
        let mut words = Vec::new();
        let mut redirections = Vec::new();

        loop {
            let token = self.peek()?.clone();
            match token.kind {
                TokenKind::Word(word) => {
                    self.bump()?;
                    if words.is_empty() {
                        match split_assignment(word) {
                            Ok(assignment) => {
                                assignments.push(assignment);
                                continue;
                            }
                            Err(word) => words.push(word),
                        }
                    } else {
                        words.push(word);
                    }
                }
                TokenKind::Redirection { .. } => {
                    redirections.push(self.parse_redirection()?);
                }
                _ => break,
            }
        }

        if assignments.is_empty() && words.is_empty() && redirections.is_empty() {
            let token = self.peek()?.clone();
            return Err(ParseFailure::Error(Diagnostic::error(
                "expected command",
                token.span,
            )));
        }

        Ok((SimpleCommand { assignments, words }, redirections))
    }

    fn parse_redirection(&mut self) -> Result<Redirection, ParseFailure> {
        let operator = self.bump()?;
        let TokenKind::Redirection { fd, kind } = operator.kind else {
            return Err(self.unexpected(&operator));
        };

        let target = self.peek()?.clone();
        let TokenKind::Word(word) = target.kind else {
            if matches!(target.kind, TokenKind::Eof) {
                return Err(ParseFailure::Incomplete(Diagnostic::error(
                    "unexpected end of input after redirection",
                    Span::at(self.bytes_len),
                )));
            }
            return Err(ParseFailure::Error(Diagnostic::error(
                "expected redirection target",
                target.span,
            )));
        };
        self.bump()?;

        let redirection_kind = match kind {
            RedirOpKind::Input => RedirectionKind::Input(word),
            RedirOpKind::Output => RedirectionKind::Output(word),
            RedirOpKind::Append => RedirectionKind::Append(word),
            RedirOpKind::Clobber => RedirectionKind::Clobber(word),
            RedirOpKind::ReadWrite => RedirectionKind::ReadWrite(word),
            RedirOpKind::DupInput => RedirectionKind::DupInput(word),
            RedirOpKind::DupOutput => RedirectionKind::DupOutput(word),
            RedirOpKind::HereDoc | RedirOpKind::HereDocStrip => {
                let strip_tabs = kind == RedirOpKind::HereDocStrip;
                let delimiter = word.literal_bytes();
                let quoted = word.is_quoted();
                let body_index = self.heredocs.len();
                self.heredocs.push(Heredoc {
                    raw: Vec::new(),
                    word: None,
                });
                self.pending_heredocs.push(PendingHeredoc {
                    body_index,
                    delimiter: delimiter.clone(),
                    quoted,
                    strip_tabs,
                    span: operator.span,
                });
                RedirectionKind::HereDoc {
                    body_index,
                    delimiter,
                    quoted,
                    strip_tabs,
                }
            }
        };

        Ok(Redirection {
            fd,
            kind: redirection_kind,
        })
    }

    fn unexpected(&self, token: &Token) -> ParseFailure {
        let label = match &token.kind {
            TokenKind::Word(word) => {
                if let Some(value) = plain_word_candidate(word) {
                    format!("`{}`", String::from_utf8_lossy(&value))
                } else {
                    "word".to_string()
                }
            }
            TokenKind::Newline => "newline".to_string(),
            TokenKind::Semicolon => "`;`".to_string(),
            TokenKind::AndIf => "`&&`".to_string(),
            TokenKind::OrIf => "`||`".to_string(),
            TokenKind::Pipe => "`|`".to_string(),
            TokenKind::Ampersand => "`&`".to_string(),
            TokenKind::LParen => "`(`".to_string(),
            TokenKind::RParen => "`)`".to_string(),
            TokenKind::Redirection { .. } => "redirection".to_string(),
            TokenKind::Eof => "end of file".to_string(),
        };
        if token.kind.is_word_separator_expected() {
            ParseFailure::Error(Diagnostic::error(format!("unexpected {label}"), token.span))
        } else {
            ParseFailure::Error(Diagnostic::error("expected command separator", token.span))
        }
    }
}

impl TokenKind {
    fn is_word_separator_expected(&self) -> bool {
        !matches!(self, TokenKind::Word(_))
    }
}

fn plain_word_candidate(word: &Word) -> Option<Vec<u8>> {
    if !word.is_plain_word() {
        return None;
    }
    let bytes = word.literal_bytes();
    if bytes.is_empty() || bytes.len() > 16 {
        None
    } else {
        Some(bytes)
    }
}

fn split_assignment(word: Word) -> Result<Assignment, Word> {
    let Some((part_index, byte_index)) = find_assignment_equals(&word) else {
        return Err(word);
    };

    let mut name = Vec::new();
    for (index, part) in word.parts.iter().enumerate() {
        match part {
            WordPart::Literal { bytes, quoted } if index < part_index => {
                if *quoted {
                    return Err(word);
                }
                name.extend_from_slice(bytes);
            }
            WordPart::Literal { bytes, quoted } if index == part_index => {
                if *quoted {
                    return Err(word);
                }
                name.extend_from_slice(&bytes[..byte_index]);
                break;
            }
            _ => return Err(word),
        }
    }
    if !is_valid_name(&name) {
        return Err(word);
    }

    let mut value_parts = Vec::new();
    for (index, part) in word.parts.into_iter().enumerate() {
        if index < part_index {
            continue;
        }
        if index == part_index {
            if let WordPart::Literal { bytes, quoted } = part {
                let remainder = bytes[byte_index + 1..].to_vec();
                if !remainder.is_empty() {
                    value_parts.push(WordPart::Literal {
                        bytes: remainder,
                        quoted,
                    });
                }
            }
        } else {
            value_parts.push(part);
        }
    }

    Ok(Assignment {
        name,
        value: Word { parts: value_parts },
    })
}

fn find_assignment_equals(word: &Word) -> Option<(usize, usize)> {
    for (part_index, part) in word.parts.iter().enumerate() {
        let WordPart::Literal { bytes, quoted } = part else {
            return None;
        };
        if *quoted {
            return None;
        }
        if let Some(byte_index) = bytes.iter().position(|&byte| byte == b'=') {
            return Some((part_index, byte_index));
        }
    }
    None
}

pub(crate) fn is_valid_name(name: &[u8]) -> bool {
    let Some((&first, rest)) = name.split_first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    rest.iter()
        .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'_')
}
