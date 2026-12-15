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

/// Deferred diagnostic aggregation kind (`MandatoryWarningHandler.DeferredDiagnosticKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeferredDiagnosticKind {
    InFile,
    AdditionalInFile,
    InFiles,
    AdditionalInFiles,
}

impl DeferredDiagnosticKind {
    fn suffix(self) -> &'static str {
        match self {
            Self::InFile => ".filename",
            Self::AdditionalInFile => ".filename.additional",
            Self::InFiles => ".plural",
            Self::AdditionalInFiles => ".plural.additional",
        }
    }
}

/// Rust port of OpenJDK javac `util/MandatoryWarningHandler.java`.
#[derive(Debug)]
struct MandatoryWarningHandler {
    prefix: &'static str,
    verbose: bool,
    sources_with_reported: HashSet<usize>,
    deferred_kind: Option<DeferredDiagnosticKind>,
    deferred_source: Option<usize>,
}

impl MandatoryWarningHandler {
    fn new(prefix: &'static str, verbose: bool) -> Self {
        Self {
            prefix,
            verbose,
            sources_with_reported: HashSet::new(),
            deferred_kind: None,
            deferred_source: None,
        }
    }

    /// Record a mandatory warning; returns `true` if the individual warning should be emitted now.
    fn record(
        &mut self,
        current_source: Option<usize>,
        nwarnings: usize,
        max_warnings: usize,
    ) -> bool {
        if self.verbose {
            if nwarnings < max_warnings {
                if let Some(src) = current_source {
                    self.sources_with_reported.insert(src);
                }
                return true;
            }
            if self.deferred_kind.is_none() {
                let already =
                    current_source.is_some_and(|s| self.sources_with_reported.contains(&s));
                self.deferred_kind = Some(if already {
                    DeferredDiagnosticKind::AdditionalInFile
                } else {
                    DeferredDiagnosticKind::InFile
                });
                self.deferred_source = current_source;
            } else if matches!(
                self.deferred_kind,
                Some(DeferredDiagnosticKind::InFile | DeferredDiagnosticKind::AdditionalInFile)
            ) && self.deferred_source != current_source
            {
                self.deferred_kind = Some(DeferredDiagnosticKind::AdditionalInFiles);
                self.deferred_source = None;
            }
            false
        } else {
            if self.deferred_kind.is_none() {
                self.deferred_kind = Some(DeferredDiagnosticKind::InFile);
                self.deferred_source = current_source;
            } else if self.deferred_kind == Some(DeferredDiagnosticKind::InFile)
                && self.deferred_source != current_source
            {
                self.deferred_kind = Some(DeferredDiagnosticKind::InFiles);
                self.deferred_source = None;
            }
            false
        }
    }

    fn build_notes(&self, sources: &[SourceFile], out: &mut Vec<Diagnostic>) {
        let Some(kind) = self.deferred_kind else {
            return;
        };
        let key = format!("compiler.note.{}{}", self.prefix, kind.suffix());
        let (path, raw_args, message) = match kind {
            DeferredDiagnosticKind::InFile | DeferredDiagnosticKind::AdditionalInFile => {
                let (p, short) = self
                    .deferred_source
                    .and_then(|idx| sources.get(idx))
                    .map(|sf| {
                        let short = sf
                            .path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map_or_else(|| sf.path.display().to_string(), ToOwned::to_owned);
                        (sf.path.clone(), short)
                    })
                    .unwrap_or_default();
                let msg = match self.prefix {
                    "deprecated" => format!("{short} uses or overrides a deprecated API."),
                    "removal" => format!(
                        "{short} uses or overrides a deprecated API that is marked for removal."
                    ),
                    _ => format!("{short} uses unchecked or unsafe operations."),
                };
                let args = if short.is_empty() {
                    Vec::new()
                } else {
                    vec![short]
                };
                (p, args, msg)
            }
            DeferredDiagnosticKind::InFiles | DeferredDiagnosticKind::AdditionalInFiles => {
                let msg = match self.prefix {
                    "deprecated" => "Some input files use or override a deprecated API.".to_owned(),
                    "removal" => {
                        "Some input files use or override a deprecated API that is marked for removal."
                            .to_owned()
                    }
                    _ => "Some input files use unchecked or unsafe operations.".to_owned(),
                };
                (PathBuf::new(), Vec::new(), msg)
            }
        };
        out.push(Diagnostic {
            path: path.clone(),
            line: 0,
            column: 0,
            byte_column: 0,
            line_text: String::new(),
            kind: DiagnosticKind::Note,
            message,
            key: Some(key),
            raw_args,
        });
        if !self.verbose {
            let recompile_key = format!("compiler.note.{}.recompile", self.prefix);
            let lint_opt = if self.prefix == "deprecated" {
                "deprecation"
            } else {
                self.prefix
            };
            out.push(Diagnostic {
                path,
                line: 0,
                column: 0,
                byte_column: 0,
                line_text: String::new(),
                kind: DiagnosticKind::Note,
                message: format!("Recompile with -Xlint:{lint_opt} for details."),
                key: Some(recompile_key),
                raw_args: Vec::new(),
            });
        }
    }
}

/// Compiler diagnostic log matching `util/Log.java`.
///
/// Tracks `nerrors`, `nwarnings`, `maxErrors` (100), `maxWarnings` (100),
/// duplicate-position suppression (`recorded`), deferred speculative
/// diagnostic capture (`DeferredDiagnosticHandler`), and mandatory warning
/// handlers (`MandatoryWarningHandler`) for `deprecated`, `removal`, and `unchecked`.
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
    explicit_notes: Vec<Diagnostic>,
    deprecation_handler: MandatoryWarningHandler,
    removal_handler: MandatoryWarningHandler,
    unchecked_handler: MandatoryWarningHandler,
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
            explicit_notes: Vec::new(),
            deprecation_handler: MandatoryWarningHandler::new("deprecated", false),
            removal_handler: MandatoryWarningHandler::new("removal", true),
            unchecked_handler: MandatoryWarningHandler::new("unchecked", false),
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
            if d.kind == DiagnosticKind::Unsupported {
                continue;
            }
            self.emit(d, None);
        }
    }

    pub(crate) fn error(&mut self, pos: Pos, key: &str, args: Vec<String>, message: String) {
        let d = self.make_diag(
            pos,
            DiagnosticKind::Error,
            Some(key.to_owned()),
            args,
            message,
        );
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

    #[expect(dead_code, reason = "cross-module Log contract")]
    pub(crate) fn note(&mut self, key: &str, args: Vec<String>, message: String) {
        let d = Diagnostic {
            path: self
                .current_source
                .and_then(|idx| self.sources.get(idx))
                .map(|s| s.path.clone())
                .unwrap_or_default(),
            line: 0,
            column: 0,
            byte_column: 0,
            line_text: String::new(),
            kind: DiagnosticKind::Note,
            message,
            key: Some(key.to_owned()),
            raw_args: args,
        };
        if let Some(buf) = self.deferred.last_mut() {
            buf.push(d);
            return;
        }
        self.explicit_notes.push(d);
        self.report_deferred_diagnostics();
    }

    pub(crate) fn report_deprecation_warning(
        &mut self,
        pos: Pos,
        key: &str,
        args: Vec<String>,
        message: String,
    ) {
        if !self.deferred.is_empty() {
            return;
        }
        let emit_now = self.deprecation_handler.record(
            self.current_source,
            self.diagnostics.total_warnings,
            self.max_warnings,
        );
        if emit_now {
            self.warning(pos, key, args, message);
        }
        self.report_deferred_diagnostics();
    }

    pub(crate) fn report_removal_warning(
        &mut self,
        pos: Pos,
        key: &str,
        args: Vec<String>,
        message: String,
    ) {
        if !self.deferred.is_empty() {
            return;
        }
        let emit_now = self.removal_handler.record(
            self.current_source,
            self.diagnostics.total_warnings,
            self.max_warnings,
        );
        if emit_now {
            self.warning(pos, key, args, message);
        }
        self.report_deferred_diagnostics();
    }

    pub(crate) fn report_unchecked_warning(
        &mut self,
        pos: Pos,
        key: &str,
        args: Vec<String>,
        message: String,
    ) {
        if !self.deferred.is_empty() {
            return;
        }
        let emit_now = self.unchecked_handler.record(
            self.current_source,
            self.diagnostics.total_warnings,
            self.max_warnings,
        );
        if emit_now {
            self.warning(pos, key, args, message);
        }
        self.report_deferred_diagnostics();
    }

    /// Synchronize deferred mandatory-warning notes into `diagnostics.notes` in javac's
    /// canonical order (`deprecated`, `removal`, `unchecked`).
    pub(crate) fn report_deferred_diagnostics(&mut self) {
        let mut notes = self.explicit_notes.clone();
        self.deprecation_handler
            .build_notes(&self.sources, &mut notes);
        self.removal_handler.build_notes(&self.sources, &mut notes);
        self.unchecked_handler
            .build_notes(&self.sources, &mut notes);
        self.diagnostics.notes = notes;
    }

    pub(crate) fn has_unsupported(&self) -> bool {
        self.diagnostics
            .messages
            .iter()
            .any(|d| d.kind == DiagnosticKind::Unsupported)
    }

    pub(crate) fn unsupported(&mut self, pos: Pos, message: impl Into<String>) {
        let d = self.make_diag(
            pos,
            DiagnosticKind::Unsupported,
            None,
            Vec::new(),
            message.into(),
        );
        if let Some(buf) = self.deferred.last_mut() {
            buf.push(d.clone());
        }
        let dedup = self.current_source.map(|s| (s, pos));
        if let Some((src, p)) = dedup
            && p >= 0
            && !self.recorded.insert((src, p))
        {
            return;
        }
        self.diagnostics.total_errors += 1;
        if self.diagnostics.total_errors <= self.max_errors {
            self.diagnostics.messages.push(d);
        }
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
                self.explicit_notes.push(diag);
                self.report_deferred_diagnostics();
            }
        }
    }
}
