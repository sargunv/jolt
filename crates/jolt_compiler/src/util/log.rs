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
// Rust port of OpenJDK javac 25.0.3 util/Log.java and util/MandatoryWarningHandler.java.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::util::{Diagnostic, DiagnosticKind, Diagnostics, LineMap, Pos};

/// Source file metadata tracked by `Log` for reporting diagnostics (`DiagnosticSource`).
#[derive(Debug, Clone)]
pub(crate) struct SourceFile {
    pub(crate) path: PathBuf,
    pub(crate) text: String,
    pub(crate) lines: LineMap,
}

impl SourceFile {
    pub(crate) fn new(path: PathBuf, text: String) -> Self {
        let lines = LineMap::new(&text);
        Self { path, text, lines }
    }
}

/// Compiler diagnostic log matching `util/Log.java`.
///
/// Tracks `nerrors`, `nwarnings`, `maxErrors` (100), `maxWarnings` (100),
/// duplicate-position suppression (`recorded`), and deferred speculative
/// diagnostic capture (`DeferredDiagnosticHandler`).
#[derive(Debug)]
pub(crate) struct Log {
    pub(crate) sources: Vec<SourceFile>,
    pub(crate) current_source: Option<usize>,
    pub(crate) diagnostics: Diagnostics,
    pub(crate) max_errors: usize,
    pub(crate) max_warnings: usize,
    recorded: HashSet<(usize, Pos)>,
    /// Stack of deferred diagnostic buffers for speculative attribution (`DeferredDiagnosticHandler`).
    deferred: Vec<Vec<Diagnostic>>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            current_source: None,
            diagnostics: Diagnostics::default(),
            max_errors: 100,
            max_warnings: 100,
            recorded: HashSet::new(),
            deferred: Vec::new(),
        }
    }
}

impl Log {
    pub(crate) fn add_source(&mut self, path: PathBuf, text: String) -> usize {
        let idx = self.sources.len();
        self.sources.push(SourceFile::new(path, text));
        idx
    }

    pub(crate) fn use_source(&mut self, source: Option<usize>) -> Option<usize> {
        std::mem::replace(&mut self.current_source, source)
    }

    pub(crate) fn nerrors(&self) -> usize {
        self.diagnostics.total_errors
    }

    pub(crate) fn push_deferred(&mut self) {
        self.deferred.push(Vec::new());
    }

    pub(crate) fn pop_deferred(&mut self) -> Vec<Diagnostic> {
        self.deferred.pop().unwrap_or_default()
    }

    pub(crate) fn report_deferred(&mut self, diags: Vec<Diagnostic>) {
        for d in diags {
            self.emit(d, None);
        }
    }

    pub(crate) fn error(&mut self, pos: Pos, key: &str, args: Vec<String>, message: String) {
        let d = self.make_diag(pos, DiagnosticKind::Error, Some(key.to_owned()), args, message);
        let dedup = self.current_source.map(|s| (s, pos));
        self.emit(d, dedup);
    }

    pub(crate) fn warning(&mut self, pos: Pos, key: &str, args: Vec<String>, message: String) {
        let d = self.make_diag(
            pos,
            DiagnosticKind::Warning,
            Some(key.to_owned()),
            args,
            message,
        );
        self.emit(d, None);
    }

    pub(crate) fn unsupported(&mut self, pos: Pos, message: impl Into<String>) {
        let d = self.make_diag(pos, DiagnosticKind::Unsupported, None, Vec::new(), message.into());
        self.emit(d, None);
    }

    fn make_diag(
        &self,
        pos: Pos,
        kind: DiagnosticKind,
        key: Option<String>,
        raw_args: Vec<String>,
        message: String,
    ) -> Diagnostic {
        if let Some(src_idx) = self.current_source {
            let src = &self.sources[src_idx];
            let (line, column, byte_column, line_text) = src.lines.location(&src.text, pos);
            Diagnostic {
                path: src.path.clone(),
                line,
                column,
                byte_column,
                line_text: line_text.to_owned(),
                kind,
                message,
                key,
                raw_args,
            }
        } else {
            Diagnostic {
                path: PathBuf::new(),
                line: 0,
                column: 0,
                byte_column: 0,
                line_text: String::new(),
                kind,
                message,
                key,
                raw_args,
            }
        }
    }

    fn emit(&mut self, diag: Diagnostic, dedup: Option<(usize, Pos)>) {
        if let Some(buf) = self.deferred.last_mut() {
            buf.push(diag);
            return;
        }
        match diag.kind {
            DiagnosticKind::Error | DiagnosticKind::Unsupported => {
                if let Some((src, pos)) = dedup
                    && pos >= 0
                    && !self.recorded.insert((src, pos))
                {
                    return;
                }
                self.diagnostics.total_errors += 1;
                if self.diagnostics.total_errors <= self.max_errors {
                    self.diagnostics.messages.push(diag);
                }
            }
            DiagnosticKind::Warning => {
                self.diagnostics.total_warnings += 1;
                if self.diagnostics.total_warnings <= self.max_warnings {
                    self.diagnostics.messages.push(diag);
                }
            }
            DiagnosticKind::Note => {
                self.diagnostics.notes.push(diag);
            }
        }
    }
}
