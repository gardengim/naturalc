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
/// rendered cc-style: `file: warning: message` / `file: error: message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub file: String,
    pub message: String,
}

impl Diagnostic {
    pub fn warning(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            file: file.into(),
            message: message.into(),
        }
    }

    pub fn error(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            file: file.into(),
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
        write!(f, "{}: {kind}: {}", self.file, self.message)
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
}
