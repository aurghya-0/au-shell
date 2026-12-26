//! Source spans and human-readable diagnostics.

use std::fmt;

/// Diagnostic severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    /// Lowercase label used in rendered diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Half-open byte range in a source buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    start: usize,
    end: usize,
}

impl Span {
    /// Creates a span. Reversed bounds are normalized to an empty span at `start`.
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end: end.max(start),
        }
    }

    /// Creates an empty span at `offset`.
    pub fn at(offset: usize) -> Self {
        Self::new(offset, offset)
    }

    /// Byte offset where the span starts.
    pub fn start(self) -> usize {
        self.start
    }

    /// Byte offset where the span ends (exclusive).
    pub fn end(self) -> usize {
        self.end
    }

    /// Returns true when the span contains no bytes.
    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Length of the span in bytes.
    pub fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

/// One-based line and column in a source buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineColumn {
    pub line: usize,
    pub column: usize,
}

/// Source bytes plus the display name used in diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    name: String,
    bytes: Vec<u8>,
}

impl Source {
    /// Creates a source buffer. Names are display strings and may be lossy for non-UTF-8 paths.
    pub fn new(name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            bytes: bytes.into(),
        }
    }

    /// Display name shown before the location.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Raw source bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Computes the one-based line and column for a byte offset.
    pub fn line_column(&self, offset: usize) -> LineColumn {
        let details = LineDetails::new(&self.bytes, offset);
        LineColumn {
            line: details.line_number,
            column: details.column,
        }
    }
}

/// A source-located diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    severity: Severity,
    message: String,
    span: Option<Span>,
}

impl Diagnostic {
    /// Creates an error with a source span.
    pub fn error(message: impl Into<String>, span: Span) -> Self {
        Self::new(Severity::Error, message, Some(span))
    }

    /// Creates an error without source location information.
    pub fn error_without_span(message: impl Into<String>) -> Self {
        Self::new(Severity::Error, message, None)
    }

    /// Creates a warning with a source span.
    pub fn warning(message: impl Into<String>, span: Span) -> Self {
        Self::new(Severity::Warning, message, Some(span))
    }

    fn new(severity: Severity, message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            severity,
            message: message.into(),
            span,
        }
    }

    /// Diagnostic severity.
    pub fn severity(&self) -> Severity {
        self.severity
    }

    /// Diagnostic message without location or decoration.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Source span, if the diagnostic has one.
    pub fn span(&self) -> Option<Span> {
        self.span
    }

    /// Shifts the diagnostic span by `offset` bytes.
    pub fn with_offset(mut self, offset: usize) -> Self {
        if let Some(span) = self.span {
            self.span = Some(Span::new(
                span.start.saturating_add(offset),
                span.end.saturating_add(offset),
            ));
        }
        self
    }

    /// Renders the diagnostic, including a source excerpt when both source and span exist.
    ///
    /// The returned string has no trailing newline and is safe for source bytes that are not UTF-8.
    pub fn render(&self, source: Option<&Source>) -> String {
        let Some((span, source)) = self.span.zip(source) else {
            return format!("{}: {}", self.severity, self.message);
        };

        let details = LineDetails::new(source.bytes(), span.start);
        let line_bytes = &source.bytes()[details.line_start..details.content_end];
        let line_text = String::from_utf8_lossy(line_bytes);

        let start = span.start.clamp(details.line_start, details.content_end);
        let end = span.end.clamp(start, details.content_end);
        let prefix = String::from_utf8_lossy(&source.bytes()[details.line_start..start]);
        let indent: String = prefix
            .chars()
            .map(|ch| if ch == '\t' { '\t' } else { ' ' })
            .collect();
        let underline_len = String::from_utf8_lossy(&source.bytes()[start..end])
            .chars()
            .count()
            .max(1);

        let width = details.line_number.to_string().len();
        let mut lines = Vec::with_capacity(4);
        lines.push(format!(
            "{}:{}:{}: {}: {}",
            source.name(),
            details.line_number,
            details.column,
            self.severity,
            self.message
        ));
        lines.push(format!("{:>width$} |", "", width = width));
        lines.push(format!(
            "{:>width$} | {}",
            details.line_number,
            line_text,
            width = width
        ));
        lines.push(format!(
            "{:>width$} | {}{}",
            "",
            indent,
            "^".repeat(underline_len),
            width = width
        ));
        lines.join("\n")
    }
}

struct LineDetails {
    line_number: usize,
    line_start: usize,
    content_end: usize,
    column: usize,
}

impl LineDetails {
    fn new(bytes: &[u8], offset: usize) -> Self {
        let position = offset.min(bytes.len());
        let line_start = bytes[..position]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |index| index + 1);
        let line_number = bytes[..line_start]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count()
            + 1;

        let line_end = bytes[line_start..]
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(bytes.len(), |index| line_start + index);
        let content_end = if line_end > line_start && bytes[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };

        let caret_position = position.min(content_end);
        let column = String::from_utf8_lossy(&bytes[line_start..caret_position])
            .chars()
            .count()
            + 1;

        Self {
            line_number,
            line_start,
            content_end,
            column,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_single_line_with_caret() {
        let source = Source::new("cmd.aush", "echo ok\n");
        let diagnostic = Diagnostic::error("unexpected token", Span::new(5, 7));

        assert_eq!(
            diagnostic.render(Some(&source)),
            "cmd.aush:1:6: error: unexpected token\n  |\n1 | echo ok\n  |      ^^"
        );
    }

    #[test]
    fn tracks_lines_tabs_and_caret_indent() {
        let source = Source::new("script.aush", "first line\n\tsecond word\n");
        let offset = source
            .bytes()
            .windows(b"second".len())
            .position(|window| window == b"second")
            .unwrap();
        let diagnostic = Diagnostic::error("bad word", Span::new(offset, offset + 6));

        assert_eq!(
            diagnostic.render(Some(&source)),
            "script.aush:2:2: error: bad word\n  |\n2 | \tsecond word\n  | \t^^^^^^"
        );
    }

    #[test]
    fn handles_crlf_without_showing_carriage_return() {
        let source = Source::new("dos.aush", "abc\r\n");
        let diagnostic = Diagnostic::error("bad", Span::new(1, 3));

        assert_eq!(
            diagnostic.render(Some(&source)),
            "dos.aush:1:2: error: bad\n  |\n1 | abc\n  |  ^^"
        );
    }

    #[test]
    fn renders_empty_span_at_eof() {
        let source = Source::new("eof.aush", "abc");
        let diagnostic = Diagnostic::error("expected command", Span::at(3));

        assert_eq!(
            diagnostic.render(Some(&source)),
            "eof.aush:1:4: error: expected command\n  |\n1 | abc\n  |    ^"
        );
    }

    #[test]
    fn clamps_spans_that_cross_lines_and_out_of_bounds() {
        let source = Source::new("multi.aush", "one\ntwo\n");
        let diagnostic = Diagnostic::error("long span", Span::new(1, 100));

        assert_eq!(
            diagnostic.render(Some(&source)),
            "multi.aush:1:2: error: long span\n  |\n1 | one\n  |  ^^"
        );
    }

    #[test]
    fn handles_invalid_utf8_without_panicking() {
        let source = Source::new("bytes.aush", vec![b'a', 0xff, b'b']);
        let diagnostic = Diagnostic::error("bad byte", Span::new(1, 2));

        assert_eq!(
            diagnostic.render(Some(&source)),
            "bytes.aush:1:2: error: bad byte\n  |\n1 | a\u{fffd}b\n  |  ^"
        );
    }

    #[test]
    fn omits_location_without_source() {
        let diagnostic = Diagnostic::error("missing", Span::new(0, 1));
        assert_eq!(diagnostic.render(None), "error: missing");
    }

    #[test]
    fn renders_diagnostics_without_spans_and_warnings() {
        let source = Source::new("warn.aush", "abc");
        assert_eq!(
            Diagnostic::error_without_span("plain").render(Some(&source)),
            "error: plain"
        );
        assert_eq!(
            Diagnostic::warning("careful", Span::new(0, 1)).render(Some(&source)),
            "warn.aush:1:1: warning: careful\n  |\n1 | abc\n  | ^"
        );
    }

    #[test]
    fn line_column_counts_from_one_and_handles_trailing_newline() {
        let source = Source::new("x", "a\nbc\n");
        assert_eq!(source.line_column(0), LineColumn { line: 1, column: 1 });
        assert_eq!(source.line_column(2), LineColumn { line: 2, column: 1 });
        assert_eq!(source.line_column(4), LineColumn { line: 2, column: 3 });
        assert_eq!(source.line_column(5), LineColumn { line: 3, column: 1 });
        assert_eq!(source.line_column(999), LineColumn { line: 3, column: 1 });
    }
}
