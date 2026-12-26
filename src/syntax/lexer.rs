//! Minimal byte-preserving lexer for simple commands.

use crate::diag::{Diagnostic, Span};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Token {
    Word(Vec<u8>),
    Separator,
}

pub(super) fn tokenize(bytes: &[u8]) -> Result<Vec<Token>, Diagnostic> {
    let mut tokens = Vec::new();
    let mut word: Option<Vec<u8>> = None;
    let mut index = 0;

    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b' ' | b'\t' | b'\r' => {
                finish_word(&mut word, &mut tokens);
                index += 1;
            }
            b'\n' | b';' => {
                finish_word(&mut word, &mut tokens);
                tokens.push(Token::Separator);
                index += 1;
            }
            b'#' if word.is_none() => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'|' | b'&' | b'<' | b'>' | b'(' | b')' => {
                return Err(Diagnostic::error(
                    format!("unsupported shell syntax: {}", byte as char),
                    Span::new(index, index + 1),
                ));
            }
            b'\'' => {
                let quote_start = index;
                let mut current = word.take().unwrap_or_default();
                index += 1;
                let mut closed = false;
                while index < bytes.len() {
                    if bytes[index] == b'\'' {
                        index += 1;
                        closed = true;
                        break;
                    }
                    current.push(bytes[index]);
                    index += 1;
                }
                if !closed {
                    return Err(Diagnostic::error(
                        "unterminated single quote",
                        Span::new(quote_start, bytes.len()),
                    ));
                }
                word = Some(current);
            }
            b'"' => {
                let quote_start = index;
                let mut current = word.take().unwrap_or_default();
                index += 1;
                let mut closed = false;
                while index < bytes.len() {
                    match bytes[index] {
                        b'"' => {
                            index += 1;
                            closed = true;
                            break;
                        }
                        b'\\' => {
                            let Some(&next) = bytes.get(index + 1) else {
                                break;
                            };
                            match next {
                                b'"' | b'\\' | b'$' | b'`' => {
                                    current.push(next);
                                    index += 2;
                                }
                                b'\n' => {
                                    index += 2;
                                }
                                _ => {
                                    current.push(b'\\');
                                    index += 1;
                                }
                            }
                        }
                        byte => {
                            current.push(byte);
                            index += 1;
                        }
                    }
                }
                if !closed {
                    return Err(Diagnostic::error(
                        "unterminated double quote",
                        Span::new(quote_start, bytes.len()),
                    ));
                }
                word = Some(current);
            }
            b'\\' => {
                let escape_start = index;
                let Some(&next) = bytes.get(index + 1) else {
                    return Err(Diagnostic::error(
                        "unterminated escape sequence",
                        Span::new(escape_start, bytes.len()),
                    ));
                };
                if next == b'\n' {
                    index += 2;
                    continue;
                }
                word.get_or_insert_with(Vec::new).push(next);
                index += 2;
            }
            byte => {
                word.get_or_insert_with(Vec::new).push(byte);
                index += 1;
            }
        }
    }

    finish_word(&mut word, &mut tokens);
    Ok(tokens)
}

fn finish_word(word: &mut Option<Vec<u8>>, tokens: &mut Vec<Token>) {
    if let Some(value) = word.take() {
        tokens.push(Token::Word(value));
    }
}
