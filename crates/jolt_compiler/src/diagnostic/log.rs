/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 *
 * This code is distributed in the hope that it will be useful, but WITHOUT
 * ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or
 * FITNESS FOR A PARTICULAR PURPOSE.  See the GNU General Public License
 * version 2 for more details (a copy is included in the LICENSE file that
 * accompanied this code).
 *
 * You should have received a copy of the GNU General Public License version
 * 2 along with this work; if not, write to the Free Software Foundation,
 * Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301 USA.
 *
 * Please contact Oracle, 500 Oracle Parkway, Redwood Shores, CA 94065 USA
 * or visit www.oracle.com if you need additional information or have any
 * questions.
 */
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Compile-local reporting. Workers collect diagnostics on their own
//! top-level environments. Only the ordered merge publishes them.
use super::{Detail, Diagnostic, DiagnosticKind, Error, Source};
use jolt_syntax::TextSize;
use std::{
    collections::HashSet,
    fmt::Write,
    path::{Path, PathBuf},
};

const LIMIT: usize = 100;

#[derive(Debug)]
enum Unchecked {
    File(PathBuf),
    Multiple,
}

/// Source diagnostics, deferred mandatory notes and javac's summary counts.
#[derive(Default, Debug)]
pub struct Diagnostics {
    pub messages: Vec<Diagnostic>,
    unchecked: Option<Unchecked>,
    errors: usize,
    warnings: usize,
    reported: HashSet<(PathBuf, TextSize)>,
}

impl Diagnostics {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.errors != 0
    }

    fn accept(&mut self, path: &Path, offset: TextSize, kind: DiagnosticKind) -> bool {
        let count = if kind == DiagnosticKind::Warning {
            &mut self.warnings
        } else {
            // Log.shouldReport allows one error per file and position.
            if !self.reported.insert((path.to_owned(), offset)) {
                return false;
            }
            &mut self.errors
        };
        *count += 1;
        *count <= LIMIT
    }

    // Count suppressed diagnostics without scanning and copying the source
    // line for each one. The limit applies independently to each kind.
    pub(crate) fn at(&mut self, source: &Source, error: Error) {
        if self.accept(&source.path, error.offset, error.kind) {
            self.messages.push(source.diagnostic(error));
        }
    }

    pub(crate) fn report(&mut self, d: Diagnostic) {
        if self.accept(&d.path, d.offset, d.kind) {
            self.messages.push(d);
        }
    }

    pub(crate) fn strictfp(&mut self, source: &Source, offset: TextSize) {
        self.at(source, Error {
            offset,
            kind: DiagnosticKind::Warning,
            message: "as of release 17, all floating-point expressions are evaluated strictly and 'strictfp' is not required".into(),
            detail: Some(Box::new(Detail::Strictfp)),
        });
    }

    pub(crate) fn unchecked(&mut self, source: &Source) {
        match &self.unchecked {
            None => self.unchecked = Some(Unchecked::File(source.path.clone())),
            Some(Unchecked::File(first)) if first != &source.path => {
                self.unchecked = Some(Unchecked::Multiple);
            }
            _ => (),
        }
    }

    pub(crate) fn append(&mut self, other: Self) {
        if let Some(note) = other.unchecked {
            self.unchecked = Some(match (&self.unchecked, note) {
                (None, next) => next,
                (Some(Unchecked::File(a)), Unchecked::File(b)) if *a == b => Unchecked::File(b),
                _ => Unchecked::Multiple,
            });
        }
        for d in other.messages {
            self.report(d);
        }
        self.errors += other.errors.saturating_sub(LIMIT);
        self.warnings += other.warnings.saturating_sub(LIMIT);
    }

    /// The front end can discover a flow error while attributing a body.
    /// Only an environment that reaches Flow can publish those diagnostics.
    pub(crate) fn finish_attr(&mut self, stopped: bool) {
        // Attr walks a nest in declaration order. The workers collect
        // member-class diagnostics separately from their enclosing bodies.
        // Merge those streams before publication (at most two LIMITs).
        self.messages.sort_by_key(|d| d.offset);
        if self.has_errors() {
            let flow = |d: &Diagnostic| matches!(d.detail.as_deref(), Some(Detail::MissingReturn));
            if stopped
                || self
                    .messages
                    .iter()
                    .any(|d| d.kind != DiagnosticKind::Warning && !flow(d))
            {
                let before = self.messages.len();
                self.messages.retain(|d| !flow(d));
                self.errors -= before - self.messages.len();
            }
        }
    }

    /// Default mandatory warnings aggregate uses in one or several files.
    #[must_use]
    pub fn note(&self) -> Option<String> {
        Some(match self.unchecked.as_ref()? {
            Unchecked::File(file) => {
                format!("{} uses unchecked or unsafe operations", file.display())
            }
            Unchecked::Multiple => "Some input files use unchecked or unsafe operations".into(),
        })
    }

    /// `RawDiagnosticFormatter` emits located messages, deferred notes, then
    /// separate error and warning counts. Notes do not contribute to either.
    #[must_use]
    pub fn draw(&self) -> String {
        let mut out = String::new();
        for d in &self.messages {
            writeln!(out, "{}", d.draw()).unwrap();
        }
        if let Some(unchecked) = &self.unchecked {
            match unchecked {
                Unchecked::File(path) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    writeln!(out, "- compiler.note.unchecked.filename: {name}").unwrap();
                }
                Unchecked::Multiple => out.push_str("- compiler.note.unchecked.plural\n"),
            }
            out.push_str("- compiler.note.unchecked.recompile\n");
        }
        let counts = [
            (self.errors, "error", "errs"),
            (self.warnings, "warning", "warns"),
        ];
        for (n, kind, _) in counts {
            if n != 0 {
                writeln!(
                    out,
                    "{} {kind}{}",
                    n.min(LIMIT),
                    if n == 1 { "" } else { "s" }
                )
                .unwrap();
            }
        }
        for (n, kind, flag) in counts {
            if n > LIMIT {
                writeln!(out, "only showing the first {LIMIT} {kind}s, of {n} total; use -Xmax{flag} if you would like to see more").unwrap();
            }
        }
        out
    }
}
