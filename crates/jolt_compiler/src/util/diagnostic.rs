/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 util/JCDiagnostic.java and RawDiagnosticFormatter.java.

use std::{fmt, path::PathBuf};

/// Severity of a compiler diagnostic (`JCDiagnostic.DiagnosticType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticKind {
    Error,
    Warning,
    Note,
    Unsupported,
}

/// One compiler diagnostic with source location and optional javac raw key/arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    pub byte_column: usize,
    pub line_text: String,
    pub kind: DiagnosticKind,
    pub message: String,
    /// Javac diagnostic key, e.g. `compiler.err.cant.resolve.location`.
    pub key: Option<String>,
    /// Formatted raw arguments for `--draw-diagnostics`.
    pub raw_args: Vec<String>,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self.kind {
            DiagnosticKind::Error => "error",
            DiagnosticKind::Warning => "warning",
            DiagnosticKind::Note => "note",
            DiagnosticKind::Unsupported => "unsupported",
        };
        if self.line == 0 {
            write!(f, "{}: {label}: {}", self.path.display(), self.message)
        } else {
            write!(
                f,
                "{}:{}:{}: {label}: {}",
                self.path.display(),
                self.line,
                self.column,
                self.message
            )
        }
    }
}

/// Accumulated diagnostics for a compilation (`util/Log.java` output).
#[derive(Debug, Default, Clone)]
pub struct Diagnostics {
    pub messages: Vec<Diagnostic>,
    pub total_errors: usize,
    pub total_warnings: usize,
    pub notes: Vec<Diagnostic>,
}

impl Diagnostics {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.total_errors > 0
            || self
                .messages
                .iter()
                .any(|d| matches!(d.kind, DiagnosticKind::Error | DiagnosticKind::Unsupported))
    }

    #[must_use]
    pub fn note(&self) -> Option<&str> {
        self.notes.first().map(|n| n.message.as_str())
    }

    /// Render diagnostics in `-XDrawDiagnostics` format (`util/RawDiagnosticFormatter.java`).
    #[must_use]
    pub fn draw(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for d in &self.messages {
            if let Some(key) = &d.key {
                if d.line == 0 {
                    let _ = write!(out, "- {key}");
                } else {
                    let file = d
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_else(|| d.path.to_str().unwrap_or(""));
                    let _ = write!(out, "{file}:{}:{}: {key}", d.line, d.column);
                }
                if !d.raw_args.is_empty() {
                    let _ = write!(out, ": {}", d.raw_args.join(", "));
                }
                out.push('\n');
            } else {
                let _ = writeln!(out, "{d}");
            }
        }
        for n in &self.notes {
            if let Some(key) = &n.key {
                let _ = write!(out, "- {key}");
                if !n.raw_args.is_empty() {
                    let _ = write!(out, ": {}", n.raw_args.join(", "));
                }
                out.push('\n');
            } else {
                let _ = writeln!(out, "{n}");
            }
        }
        let displayed_errors = self
            .messages
            .iter()
            .filter(|d| matches!(d.kind, DiagnosticKind::Error | DiagnosticKind::Unsupported))
            .count();
        let displayed_warnings = self
            .messages
            .iter()
            .filter(|d| d.kind == DiagnosticKind::Warning)
            .count();
        let total_errors = self.total_errors.max(displayed_errors);
        let total_warnings = self.total_warnings.max(displayed_warnings);
        let shown_errors = if displayed_errors > 0 {
            displayed_errors
        } else {
            total_errors.min(100)
        };
        let shown_warnings = if displayed_warnings > 0 {
            displayed_warnings
        } else {
            total_warnings.min(100)
        };
        if shown_errors > 0 {
            let plural = if shown_errors == 1 { "" } else { "s" };
            let _ = writeln!(out, "{shown_errors} error{plural}");
        }
        if shown_warnings > 0 {
            let plural = if shown_warnings == 1 { "" } else { "s" };
            let _ = writeln!(out, "{shown_warnings} warning{plural}");
        }
        if total_errors > shown_errors {
            let _ = writeln!(
                out,
                "only showing the first {shown_errors} errors, of {total_errors} total; use -Xmaxerrs if you would like to see more"
            );
        }
        if total_warnings > shown_warnings {
            let _ = writeln!(
                out,
                "only showing the first {shown_warnings} warnings, of {total_warnings} total; use -Xmaxwarns if you would like to see more"
            );
        }
        out
    }
}
