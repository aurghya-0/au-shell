//! Shell syntax: minimal simple-command lexer and parser for the Phase 1 slice.

mod lexer;
mod parser;

pub use parser::parse_program;

/// Parsed input containing simple commands separated by newlines or `;`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub(crate) commands: Vec<SimpleCommand>,
}

/// One literal command with its words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    pub(crate) words: Vec<Word>,
}

/// One expanded-literal word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub(crate) value: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::{Diagnostic, Span};

    fn values(source: &[u8]) -> Vec<Vec<Vec<u8>>> {
        let program = parse_program(source).unwrap();
        program
            .commands
            .into_iter()
            .map(|command| command.words.into_iter().map(|word| word.value).collect())
            .collect()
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
            values(b"echo a; echo b\n;echo c;"),
            vec![
                vec![b"echo".to_vec(), b"a".to_vec()],
                vec![b"echo".to_vec(), b"b".to_vec()],
                vec![b"echo".to_vec(), b"c".to_vec()],
            ]
        );
        assert!(values(b"").is_empty());
        assert!(values(b" \n;;\n\t").is_empty());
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
    fn rejects_unimplemented_control_operators_outside_quotes() {
        for operator in *b"|&<>()" {
            let source = [b"echo a ".as_slice(), &[operator], b" b".as_slice()].concat();
            let error = parse_error(&source);
            assert_eq!(
                error.message(),
                format!("unsupported shell syntax: {}", operator as char)
            );
            assert_eq!(error.span(), Some(Span::new(7, 8)));
        }
        assert_eq!(
            values(b"echo '|' \"<\" a\\|b"),
            one_command(&[b"echo", b"|", b"<", b"a|b"])
        );
    }

    #[test]
    fn reports_unterminated_quotes_and_escapes() {
        let error = parse_error(b"echo 'abc");
        assert_eq!(error.message(), "unterminated single quote");
        assert_eq!(error.span(), Some(Span::new(5, 9)));

        let error = parse_error(b"echo \"abc");
        assert_eq!(error.message(), "unterminated double quote");
        assert_eq!(error.span(), Some(Span::new(5, 9)));

        let error = parse_error(b"echo \\");
        assert_eq!(error.message(), "unterminated escape sequence");
        assert_eq!(error.span(), Some(Span::new(5, 6)));
    }
}
