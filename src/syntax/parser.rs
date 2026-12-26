//! Simple-command parser.

use crate::diag::Diagnostic;
use crate::syntax::lexer::{Token, tokenize};
use crate::syntax::{Program, SimpleCommand, Word};

/// Parses bytes into newline/semicolon-separated simple commands.
pub fn parse_program(bytes: &[u8]) -> Result<Program, Diagnostic> {
    let tokens = tokenize(bytes)?;
    let mut commands = Vec::new();
    let mut words = Vec::new();

    for token in tokens {
        match token {
            Token::Word(value) => words.push(Word { value }),
            Token::Separator => {
                if !words.is_empty() {
                    commands.push(SimpleCommand {
                        words: std::mem::take(&mut words),
                    });
                }
            }
        }
    }
    if !words.is_empty() {
        commands.push(SimpleCommand { words });
    }

    Ok(Program { commands })
}
