//! Source-spanned diagnostics shared by the validator, CLI, and future LSP server.

use std::fmt;

/// A half-open byte range in a UTF-8 source document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub const fn point(offset: usize) -> Self {
        Self {
            start: offset,
            end: offset,
        }
    }

    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => f.write_str("error"),
            Self::Warning => f.write_str("warning"),
        }
    }
}

/// A validation or compilation diagnostic attached to a source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    pub span: Option<Span>,
}

impl Diagnostic {
    pub fn error(code: &'static str, message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            severity: Severity::Error,
            code,
            message: message.into(),
            span,
        }
    }

    pub fn warning(code: &'static str, message: impl Into<String>, span: Option<Span>) -> Self {
        Self {
            severity: Severity::Warning,
            code,
            message: message.into(),
            span,
        }
    }
}

/// Zero-based LSP position, with the character offset counted in UTF-16 code units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

/// Zero-based LSP range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LspRange {
    pub start: LspPosition,
    pub end: LspPosition,
}

/// Convert a byte offset into a zero-based LSP position using UTF-16 code units.
///
/// Offsets past the end of the source are clamped to the end, and non-boundary
/// offsets back up to the preceding UTF-8 character boundary.
pub fn utf16_position(source: &str, byte_offset: usize) -> LspPosition {
    let offset = clamp_char_boundary(source, byte_offset);
    let prefix = &source[..offset];

    let mut line = 0u32;
    let mut line_start = 0usize;
    for (index, ch) in prefix.char_indices() {
        if ch == '\n' {
            line += 1;
            line_start = index + 1;
        }
    }

    let character = source[line_start..offset].encode_utf16().count() as u32;
    LspPosition { line, character }
}

/// Convert a byte span into an LSP range using UTF-16 code units.
pub fn byte_span_to_lsp(source: &str, span: Span) -> LspRange {
    let start = clamp_char_boundary(source, span.start);
    let end = clamp_char_boundary(source, span.end.max(span.start));
    LspRange {
        start: utf16_position(source, start),
        end: utf16_position(source, end),
    }
}

/// Convert a byte offset into a one-based `(line, character column)` pair for CLI output.
/// Columns count Unicode scalar values.
pub fn line_column(source: &str, byte_offset: usize) -> (usize, usize) {
    let offset = clamp_char_boundary(source, byte_offset);
    let prefix = &source[..offset];

    let mut line = 1usize;
    let mut line_start = 0usize;
    for (index, ch) in prefix.char_indices() {
        if ch == '\n' {
            line += 1;
            line_start = index + 1;
        }
    }

    let column = source[line_start..offset].chars().count() + 1;
    (line, column)
}

fn clamp_char_boundary(source: &str, offset: usize) -> usize {
    let mut offset = offset.min(source.len());
    while !source.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Render a diagnostic with a `file:line:column` header and a source snippet.
pub fn render_diagnostic(source: &str, file_name: &str, diagnostic: &Diagnostic) -> String {
    let Some(span) = diagnostic.span else {
        return format!(
            "{file_name}: {}: {}\n",
            diagnostic.severity, diagnostic.message
        );
    };

    let start = clamp_char_boundary(source, span.start);
    let (line, column) = line_column(source, start);
    let line_text = source.split('\n').nth(line - 1).unwrap_or("");
    let line_text = line_text.strip_suffix('\r').unwrap_or(line_text);
    let line_number_width = line.to_string().len();

    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let start_column_in_line = source[line_start..start].chars().count();
    let line_end = source[line_start..]
        .find('\n')
        .map_or(source.len(), |index| line_start + index);
    let end = clamp_char_boundary(source, span.end.max(span.start)).min(line_end);
    let marked_chars = source[start..end].chars().count().max(1);

    let padding = " ".repeat(start_column_in_line);
    let carets = "^".repeat(marked_chars);

    format!(
        "{file_name}:{line}:{column}: {}: {}\n{blank:width$} |\n{line:>width$} | {line_text}\n{blank:width$} | {padding}{carets}\n",
        diagnostic.severity,
        diagnostic.message,
        blank = "",
        width = line_number_width,
        line = line,
        line_text = line_text,
        padding = padding,
        carets = carets,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_positions_handle_multibyte_and_non_bmp_characters() {
        let source = "é: ok\n🔑: bad\n";
        // "é" is 2 UTF-8 bytes and 1 UTF-16 code unit.
        assert_eq!(
            utf16_position(source, source.find(':').unwrap()),
            LspPosition {
                line: 0,
                character: 1
            }
        );
        // The emoji is 4 UTF-8 bytes and 2 UTF-16 code units.
        let emoji = source.find('🔑').unwrap();
        assert_eq!(
            utf16_position(source, emoji),
            LspPosition {
                line: 1,
                character: 0
            }
        );
        assert_eq!(
            utf16_position(source, emoji + '🔑'.len_utf8()),
            LspPosition {
                line: 1,
                character: 2
            }
        );
    }

    #[test]
    fn lsp_ranges_clamp_non_boundaries_and_ends() {
        let source = "a🔑b";
        let emoji = source.find('🔑').unwrap();
        let range = byte_span_to_lsp(source, Span::new(emoji + 1, 999));
        assert_eq!(
            range.start,
            LspPosition {
                line: 0,
                character: 1
            }
        );
        assert_eq!(
            range.end,
            LspPosition {
                line: 0,
                character: 4
            }
        );
    }

    #[test]
    fn line_columns_are_one_based_character_columns() {
        let source = "éx\nnext";
        assert_eq!(line_column(source, source.find('x').unwrap()), (1, 2));
        assert_eq!(line_column(source, source.find("next").unwrap()), (2, 1));
    }

    #[test]
    fn render_includes_header_and_underline() {
        let source = "track: nope\n";
        let rendered = render_diagnostic(
            source,
            "project.cbeat",
            &Diagnostic::error("test", "unknown track", Some(Span::new(7, 11))),
        );
        assert!(rendered.starts_with("project.cbeat:1:8: error: unknown track\n"));
        assert!(rendered.contains("1 | track: nope"));
        assert!(rendered.contains("|        ^^^^"));
    }
}
