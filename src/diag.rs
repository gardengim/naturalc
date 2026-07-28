//! Diagnostics (warnings/errors) and source-file attribution.

use std::fmt;

/// How serious a [`Diagnostic`] is. An `Error` diagnostic stops
/// compilation before a binary is produced; a `Warning` is printed but
/// compilation proceeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Error,
}

/// A single compiler message, attributed to the file it came from and
/// rendered cc-style: `file: warning: message` / `file: error: message`,
/// or `file:line: warning: message` when a line is known.
///
/// `line` is best-effort: naturalc's front end has no lexer/parser with
/// exact source positions, so a line number (when present) is the LLM's
/// own estimate of where in the input text a warning/error applies, not a
/// deterministically computed span. Deterministic backend diagnostics
/// (`hir::validate_linkage`'s missing-`main`/unresolved-import checks, the
/// pipeline's own `link`-file diagnostics) never carry one -- they check
/// properties of the validated HIR, which has no mapping back to source
/// text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub file: String,
    pub line: Option<u32>,
    pub message: String,
}

impl Diagnostic {
    pub fn warning(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            file: file.into(),
            line: None,
            message: message.into(),
        }
    }

    pub fn error(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            file: file.into(),
            line: None,
            message: message.into(),
        }
    }

    pub fn warning_with_line(
        file: impl Into<String>,
        line: u32,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: Severity::Warning,
            file: file.into(),
            line: Some(line),
            message: message.into(),
        }
    }

    pub fn error_with_line(file: impl Into<String>, line: u32, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            file: file.into(),
            line: Some(line),
            message: message.into(),
        }
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.severity {
            Severity::Warning => "warning",
            Severity::Error => "error",
        };
        match self.line {
            Some(line) => write!(f, "{}:{line}: {kind}: {}", self.file, self.message),
            None => write!(f, "{}: {kind}: {}", self.file, self.message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_renders_cc_style() {
        let d = Diagnostic::warning("main.txt", "ambiguous phrasing");
        assert_eq!(d.to_string(), "main.txt: warning: ambiguous phrasing");
        assert!(!d.is_error());
    }

    #[test]
    fn error_renders_cc_style() {
        let d = Diagnostic::error("main.txt", "unresolved reference `foo`");
        assert_eq!(d.to_string(), "main.txt: error: unresolved reference `foo`");
        assert!(d.is_error());
    }

    #[test]
    fn line_less_diagnostics_have_no_line() {
        assert_eq!(Diagnostic::warning("main.txt", "x").line, None);
        assert_eq!(Diagnostic::error("main.txt", "x").line, None);
    }

    #[test]
    fn warning_with_line_renders_file_colon_line_style() {
        let d = Diagnostic::warning_with_line("main.txt", 12, "ambiguous phrasing");
        assert_eq!(d.to_string(), "main.txt:12: warning: ambiguous phrasing");
        assert_eq!(d.line, Some(12));
        assert!(!d.is_error());
    }

    #[test]
    fn error_with_line_renders_file_colon_line_style() {
        let d = Diagnostic::error_with_line("main.txt", 7, "unresolved reference `foo`");
        assert_eq!(
            d.to_string(),
            "main.txt:7: error: unresolved reference `foo`"
        );
        assert_eq!(d.line, Some(7));
        assert!(d.is_error());
    }
}
