//! Shell syntax: byte-preserving lexer, parser, and AST.

mod lexer;
mod parser;

pub(crate) use parser::is_valid_name;
pub use parser::{ParseResult, parse, parse_program};

/// A parsed input unit with its here-document bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub(crate) list: List,
    pub(crate) heredocs: Vec<Vec<u8>>,
}

impl Program {
    pub(crate) fn heredoc_body(&self, index: usize) -> &[u8] {
        self.heredocs.get(index).map_or(&[], Vec::as_slice)
    }
}

/// A sequence of and-or lists separated by `;`, `&`, or newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    pub(crate) items: Vec<ListItem>,
}

/// One and-or list and whether it runs in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    pub(crate) and_or: AndOr,
    pub(crate) background: bool,
}

/// Connectors between pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AndOrOp {
    And,
    Or,
}

/// A pipeline chain connected by `&&` and `||`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndOr {
    pub(crate) first: Pipeline,
    pub(crate) rest: Vec<(AndOrOp, Pipeline)>,
}

/// One pipeline, optionally negated with `!`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    pub(crate) negated: bool,
    pub(crate) commands: Vec<Command>,
}

/// A command with ordered redirections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub(crate) kind: CommandKind,
    pub(crate) redirections: Vec<Redirection>,
}

/// Simple commands, brace groups, and subshells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandKind {
    Simple(SimpleCommand),
    Group(List),
    Subshell(List),
}

/// A simple command: assignments, words, and its own redirections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    pub(crate) assignments: Vec<Assignment>,
    pub(crate) words: Vec<Word>,
}

/// A `NAME=value` assignment word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub(crate) name: Vec<u8>,
    pub(crate) value: Word,
}

/// A shell word made of quoted and unquoted byte segments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub(crate) segments: Vec<Segment>,
}

impl Word {
    pub(crate) fn from_literal(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            Self {
                segments: Vec::new(),
            }
        } else {
            Self {
                segments: vec![Segment {
                    bytes,
                    quoted: false,
                }],
            }
        }
    }

    /// Flattens the word to its literal bytes after quote removal.
    pub fn bytes(&self) -> Vec<u8> {
        self.literal_bytes()
    }

    pub(crate) fn literal_bytes(&self) -> Vec<u8> {
        let length = self
            .segments
            .iter()
            .map(|segment| segment.bytes.len())
            .sum();
        let mut bytes = Vec::with_capacity(length);
        for segment in &self.segments {
            bytes.extend_from_slice(&segment.bytes);
        }
        bytes
    }

    pub(crate) fn is_quoted(&self) -> bool {
        self.segments.iter().any(|segment| segment.quoted)
    }

    pub(crate) fn is_plain(&self, expected: &[u8]) -> bool {
        if self.segments.iter().any(|segment| segment.quoted) {
            return false;
        }
        let total: usize = self
            .segments
            .iter()
            .map(|segment| segment.bytes.len())
            .sum();
        if total != expected.len() {
            return false;
        }
        let mut offset = 0;
        for segment in &self.segments {
            if segment.bytes != expected[offset..offset + segment.bytes.len()] {
                return false;
            }
            offset += segment.bytes.len();
        }
        true
    }
}

/// One quote-preserving piece of a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Segment {
    pub(crate) bytes: Vec<u8>,
    pub(crate) quoted: bool,
}

/// An ordered redirection attached to a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirection {
    pub(crate) fd: Option<u32>,
    pub(crate) kind: RedirectionKind,
}

/// Redirection operators after quote removal of the operator itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectionKind {
    Input(Word),
    Output(Word),
    Append(Word),
    Clobber(Word),
    ReadWrite(Word),
    DupInput(Word),
    DupOutput(Word),
    HereDoc {
        body_index: usize,
        delimiter: Vec<u8>,
        quoted: bool,
        strip_tabs: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::{Diagnostic, Span};

    fn words(program: &Program) -> Vec<Vec<Vec<u8>>> {
        let mut result = Vec::new();
        for item in &program.list.items {
            let mut pipeline = vec![&item.and_or.first];
            pipeline.extend(item.and_or.rest.iter().map(|(_, p)| p));
            for pipe in pipeline {
                for command in &pipe.commands {
                    match &command.kind {
                        CommandKind::Simple(simple) => {
                            result.push(simple.words.iter().map(Word::literal_bytes).collect())
                        }
                        CommandKind::Group(_) | CommandKind::Subshell(_) => {}
                    }
                }
            }
        }
        result
    }

    fn values(source: &[u8]) -> Vec<Vec<Vec<u8>>> {
        let program = parse_program(source).unwrap();
        words(&program)
    }

    fn one_command(words: &[&[u8]]) -> Vec<Vec<Vec<u8>>> {
        vec![words.iter().map(|word| word.to_vec()).collect()]
    }

    fn parse_error(source: &[u8]) -> Diagnostic {
        parse_program(source).unwrap_err()
    }

    #[test]
    fn splits_words_and_commands_on_whitespace_semicolons_and_newlines() {
        assert_eq!(
            values(b"echo one  two\tthree\r\n"),
            one_command(&[b"echo", b"one", b"two", b"three"])
        );
        assert_eq!(
            values(b"echo a; echo b\necho c;"),
            vec![
                vec![b"echo".to_vec(), b"a".to_vec()],
                vec![b"echo".to_vec(), b"b".to_vec()],
                vec![b"echo".to_vec(), b"c".to_vec()],
            ]
        );
        assert!(values(b"").is_empty());
        assert!(values(b" \n\n\t").is_empty());
    }

    #[test]
    fn handles_quotes_escapes_and_concatenation() {
        assert_eq!(
            values(b"echo 'a b' \"c d\" e\\ f\na\"b c\"'d'\n"),
            vec![
                vec![
                    b"echo".to_vec(),
                    b"a b".to_vec(),
                    b"c d".to_vec(),
                    b"e f".to_vec()
                ],
                vec![b"ab cd".to_vec()],
            ]
        );
        assert_eq!(
            values(b"cmd '' \"\" 'a\\b' \"c\\\"d\" \"e\\\\f\" \"g\\$h\" \"i\\qj\"\n"),
            one_command(&[
                b"cmd", b"", b"", b"a\\b", b"c\"d", b"e\\f", b"g$h", b"i\\qj",
            ])
        );
    }

    #[test]
    fn handles_line_continuations_and_quoted_newlines() {
        assert_eq!(
            values(b"echo a\\\nb \"c\\\nd\"\n"),
            one_command(&[b"echo", b"ab", b"cd"])
        );
        assert_eq!(
            values(b"echo 'a\nb' \"c\nd\""),
            one_command(&[b"echo", b"a\nb", b"c\nd"])
        );
    }

    #[test]
    fn recognizes_comments_only_at_word_start() {
        assert_eq!(
            values(b"echo a#b # trailing\n# full\n/bin/echo done\n"),
            vec![
                vec![b"echo".to_vec(), b"a#b".to_vec()],
                vec![b"/bin/echo".to_vec(), b"done".to_vec()],
            ]
        );
    }

    #[test]
    fn preserves_non_utf8_argument_bytes() {
        assert_eq!(
            values(b"echo \xff\xfe"),
            one_command(&[b"echo", b"\xff\xfe"])
        );
    }

    #[test]
    fn separates_assignments_from_words() {
        let program = parse_program(b"A=1 B='two words' echo \"x\" C=3\n").unwrap();
        let item = &program.list.items[0];
        let CommandKind::Simple(simple) = &item.and_or.first.commands[0].kind else {
            panic!("expected simple command");
        };
        assert_eq!(simple.assignments.len(), 2);
        assert_eq!(simple.assignments[0].name, b"A");
        assert_eq!(simple.assignments[0].value.bytes(), b"1");
        assert_eq!(simple.assignments[1].name, b"B");
        assert_eq!(simple.assignments[1].value.bytes(), b"two words");
        assert_eq!(
            simple.words.iter().map(Word::bytes).collect::<Vec<_>>(),
            vec![b"echo".to_vec(), b"x".to_vec(), b"C=3".to_vec()]
        );
    }

    #[test]
    fn parses_pipelines_lists_negation_candidates() {
        let program = parse_program(b"! echo a | cat && echo b || false; echo c & true\n").unwrap();
        assert_eq!(program.list.items.len(), 3);

        let first = &program.list.items[0].and_or;
        assert!(first.first.negated);
        assert_eq!(first.first.commands.len(), 2);
        assert_eq!(first.rest.len(), 2);
        assert_eq!(first.rest[0].0, AndOrOp::And);
        assert_eq!(first.rest[1].0, AndOrOp::Or);

        assert!(program.list.items[1].background);
    }

    #[test]
    fn parses_groups_and_subshells() {
        let program = parse_program(b"{ echo one; echo two; } >out\n(echo sub)\n").unwrap();
        assert_eq!(program.list.items.len(), 2);
        let first = &program.list.items[0].and_or.first.commands[0];
        assert!(matches!(first.kind, CommandKind::Group(_)));
        assert_eq!(first.redirections.len(), 1);

        let second = &program.list.items[1].and_or.first.commands[0];
        assert!(matches!(second.kind, CommandKind::Subshell(_)));
    }

    #[test]
    fn reports_spans_and_unexpected_tokens() {
        let error = parse_error(b"echo a ) b");
        assert_eq!(error.message(), "unexpected `)`");
        assert_eq!(error.span(), Some(Span::new(7, 8)));

        let error = parse_error(b"echo a;; echo b");
        assert_eq!(error.message(), "expected command");
        assert_eq!(error.span(), Some(Span::new(7, 8)));

        let error = parse_error(b";echo a");
        assert_eq!(error.message(), "expected command");
        assert_eq!(error.span(), Some(Span::new(0, 1)));
    }

    #[test]
    fn returns_incomplete_for_unclosed_quotes_escapes_and_constructs() {
        assert!(matches!(
            parse(b"echo 'abc"),
            ParseResult::Incomplete(diagnostic)
                if diagnostic.message() == "unterminated single quote"
                    && diagnostic.span() == Some(Span::new(5, 9))
        ));
        assert!(matches!(
            parse(b"echo \"abc"),
            ParseResult::Incomplete(diagnostic)
                if diagnostic.message() == "unterminated double quote"
                    && diagnostic.span() == Some(Span::new(5, 9))
        ));
        assert!(matches!(
            parse(b"echo \\"),
            ParseResult::Incomplete(diagnostic)
                if diagnostic.message() == "unterminated escape sequence"
                    && diagnostic.span() == Some(Span::new(5, 6))
        ));
        assert!(matches!(parse(b"echo a |"), ParseResult::Incomplete(_)));
        assert!(matches!(parse(b"echo a &&"), ParseResult::Incomplete(_)));
        assert!(matches!(parse(b"echo a >"), ParseResult::Incomplete(_)));
        assert!(matches!(parse(b"{ echo a"), ParseResult::Incomplete(_)));
        assert!(matches!(parse(b"(echo a"), ParseResult::Incomplete(_)));
    }

    #[test]
    fn rejects_empty_compounds_and_mismatched_terminators() {
        let error = parse_error(b"()");
        assert_eq!(error.message(), "empty subshell");
        let error = parse_error(b"{ }");
        assert_eq!(error.message(), "empty command group");
        let error = parse_error(b"( }");
        assert_eq!(error.message(), "unexpected `}`");
        let error = parse_error(b"{ echo a; )");
        assert_eq!(error.message(), "unexpected `)`");
        let error = parse_error(b"{ (echo a) }");
        assert_eq!(error.message(), "expected command separator");
    }

    #[test]
    fn parses_redirections_and_here_documents() {
        let program = parse_program(
            b"cat 3<input 4<>rw >>log 2>&1 >|clobber <<EOF <<-'TAB'\nline one\nEOF\n\tbody\n\tTAB\n",
        )
        .unwrap();
        let command = &program.list.items[0].and_or.first.commands[0];
        assert!(matches!(command.kind, CommandKind::Simple(_)));
        assert_eq!(command.redirections.len(), 7);
        assert_eq!(program.heredoc_body(0), b"line one\n");
        assert_eq!(program.heredoc_body(1), b"body\n");

        match &command.redirections[5].kind {
            RedirectionKind::HereDoc {
                body_index,
                delimiter,
                quoted,
                strip_tabs,
            } => {
                assert_eq!(*body_index, 0);
                assert_eq!(delimiter, b"EOF");
                assert!(!quoted);
                assert!(!strip_tabs);
            }
            other => panic!("unexpected redirection: {other:?}"),
        }
        match &command.redirections[6].kind {
            RedirectionKind::HereDoc {
                body_index,
                delimiter,
                quoted,
                strip_tabs,
            } => {
                assert_eq!(*body_index, 1);
                assert_eq!(delimiter, b"TAB");
                assert!(quoted);
                assert!(strip_tabs);
            }
            other => panic!("unexpected redirection: {other:?}"),
        }
    }

    #[test]
    fn reports_missing_heredoc_delimiter_as_incomplete() {
        let result = parse(b"cat <<EOF\nbody\n");
        assert!(matches!(result, ParseResult::Incomplete(_)));
    }

    #[test]
    fn enforces_parser_nesting_limit() {
        let mut source = vec![b'('; parser::MAX_NESTING + 1];
        source.push(b'x');
        source.extend(std::iter::repeat_n(b')', parser::MAX_NESTING + 1));
        let error = parse_error(&source);
        assert_eq!(error.message(), "maximum nesting depth exceeded");
    }
}
