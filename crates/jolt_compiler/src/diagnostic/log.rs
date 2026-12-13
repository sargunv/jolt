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
enum Files {
    File(PathBuf),
    Multiple,
}

impl Files {
    fn add(to: &mut Option<Self>, source: &Source) {
        match to {
            None => *to = Some(Self::File(source.path.clone())),
            Some(Self::File(first)) if first != &source.path => *to = Some(Self::Multiple),
            _ => (),
        }
    }

    fn merge(to: &mut Option<Self>, from: Option<Self>) {
        if let Some(next) = from {
            *to = Some(match (&to, next) {
                (None, next) => next,
                (Some(Self::File(a)), Self::File(b)) if *a == b => Self::File(b),
                _ => Self::Multiple,
            });
        }
    }
}

#[derive(Debug, Default)]
struct Notes {
    unchecked: Option<Files>,
    deprecated: Option<Files>,
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum Report {
    Error,
    FlowError,
    Removal(Box<str>),
    Proprietary,
    InexactCall,
    UnreachableCatch,
}

fn flow(detail: Option<&Detail>) -> bool {
    matches!(
        detail,
        Some(
            Detail::MissingReturn
                | Detail::Unreachable
                | Detail::Assignment { .. }
                | Detail::Exception { .. }
                | Detail::Capture { .. }
        )
    )
}

/// Source diagnostics, deferred mandatory notes and javac's summary counts.
#[derive(Default, Debug)]
pub struct Diagnostics {
    pub messages: Vec<Diagnostic>,
    notes: Option<Box<Notes>>,
    errors: usize,
    flow_errors: usize,
    warnings: usize,
    reported: HashSet<(PathBuf, TextSize, Report)>,
}

impl Diagnostics {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.errors != 0 || self.flow_errors != 0
    }

    fn accept(
        &mut self,
        path: &Path,
        offset: TextSize,
        kind: DiagnosticKind,
        pending: bool,
    ) -> bool {
        let count = if kind == DiagnosticKind::Warning {
            &mut self.warnings
        } else {
            // Log.shouldReport allows one error per file and position.
            // Until attribution succeeds, Flow cannot consume a position
            // or one of the 100 errors available to Attr.
            let (report, count) = if pending {
                (Report::FlowError, &mut self.flow_errors)
            } else {
                (Report::Error, &mut self.errors)
            };
            if !self.reported.insert((path.to_owned(), offset, report)) {
                return false;
            }
            count
        };
        *count += 1;
        *count <= LIMIT
    }

    // Count suppressed diagnostics without scanning and copying the source
    // line for each one. The limit applies independently to each kind.
    pub(crate) fn at(&mut self, source: &Source, error: Error) {
        // Instance initializers can be lowered in several constructors.
        // A single method can implement multiple deprecated contracts.
        let report = match error.detail.as_deref() {
            Some(Detail::DeprecatedForRemoval { location, .. }) => {
                Some(Report::Removal(location.as_str().into()))
            }
            Some(Detail::Proprietary { .. }) => Some(Report::Proprietary),
            Some(Detail::InexactNonVarargsCall { .. }) => Some(Report::InexactCall),
            Some(Detail::Exception { .. }) if error.kind == DiagnosticKind::Warning => {
                Some(Report::UnreachableCatch)
            }
            _ => None,
        };
        if let Some(report) = report
            && !self
                .reported
                .insert((source.path.clone(), error.offset, report))
        {
            return;
        }
        if self.accept(
            &source.path,
            error.offset,
            error.kind,
            flow(error.detail.as_deref()),
        ) {
            self.messages.push(source.diagnostic(error));
        }
    }

    pub(crate) fn report(&mut self, d: Diagnostic) {
        if self.accept(&d.path, d.offset, d.kind, false) {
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
        Files::add(&mut self.notes.get_or_insert_default().unchecked, source);
    }

    pub(crate) fn deprecated(&mut self, source: &Source) {
        Files::add(&mut self.notes.get_or_insert_default().deprecated, source);
    }

    pub(crate) fn append(&mut self, other: Self) {
        if let Some(from) = other.notes {
            let notes = self.notes.get_or_insert_default();
            Files::merge(&mut notes.deprecated, from.deprecated);
            Files::merge(&mut notes.unchecked, from.unchecked);
        }
        for d in other.messages {
            let pending = other.flow_errors != 0 && flow(d.detail.as_deref());
            if self.accept(&d.path, d.offset, d.kind, pending) {
                self.messages.push(d);
            }
        }
        self.errors += other.errors.saturating_sub(LIMIT);
        self.flow_errors += other.flow_errors.saturating_sub(LIMIT);
        self.warnings += other.warnings.saturating_sub(LIMIT);
    }

    /// `TypeEnter` resolves each compilation unit's imports on the first
    /// completion of one of its classes. Classless units are visited last.
    pub(crate) fn order_imports<'a>(&mut self, paths: impl Iterator<Item = &'a Path>) {
        if self.messages.len() < 2 {
            return;
        }
        let mut ranks = std::collections::HashMap::new();
        for (index, path) in paths.enumerate() {
            ranks.entry(path).or_insert(index);
        }
        self.messages
            .sort_by_key(|d| ranks.get(d.path.as_path()).copied().unwrap_or(usize::MAX));
    }

    /// The front end can discover a flow error while attributing a body.
    /// Only an environment that reaches Flow can publish those diagnostics.
    pub(crate) fn finish_attr(&mut self, stopped: bool) {
        // Attr walks a nest in declaration order. The workers collect
        // member-class diagnostics separately from their enclosing bodies.
        // Merge those streams before publication.
        let pending = std::mem::take(&mut self.flow_errors);
        if stopped || self.errors != 0 {
            self.messages.retain(|d| {
                if flow(d.detail.as_deref()) {
                    self.warnings -= usize::from(d.kind == DiagnosticKind::Warning);
                    return false;
                }
                true
            });
        } else {
            self.errors = pending;
        }
        self.messages.sort_by_key(|d| match d.detail.as_deref() {
            // Attr checks anonymous supertypes before initializer bodies
            // and the type's own deprecation after its members.
            Some(
                // Check checks @Override after method clashes. The position
                // printed for the annotation precedes the method name.
                Detail::Clash(crate::unique::Clash::Override { order, .. })
                | Detail::Annotation(super::AnnotationIssue::InvalidTypeTarget { order, .. })
                | Detail::MissingDeprecatedAnnotation { order }
                | Detail::Proprietary { order, .. }
                | Detail::InexactNonVarargsCall { order, .. }
                | Detail::DeprecatedForRemoval { order, .. },
            ) => (0, *order, false),
            // Flow.analyzeTree runs Alive, Assign, Flow and Capture in order.
            Some(Detail::MissingReturn | Detail::Unreachable) => (1, d.offset, false),
            Some(Detail::Assignment { order, .. }) => (2, *order, false),
            // FlowAnalyzer scans member classes in postorder, then static
            // initializers, then methods. Preserve pending exit order within
            // each group, even when it differs from source order.
            Some(Detail::Exception {
                class_end,
                static_init,
                ..
            }) => (3, *class_end, !static_init),
            Some(Detail::Capture { .. }) => (4, d.offset, false),
            _ => (0, d.offset, false),
        });
    }

    /// Default mandatory warnings aggregate uses in one or several files.
    #[must_use]
    pub fn note(&self) -> Option<String> {
        let deferred = self.notes.as_ref()?;
        let mut notes = Vec::new();
        for (sources, problem) in [
            (&deferred.deprecated, "a deprecated API"),
            (&deferred.unchecked, "unchecked or unsafe operations"),
        ] {
            match sources {
                Some(Files::File(path)) => notes.push(format!("{} uses {problem}", path.display())),
                Some(Files::Multiple) => notes.push(format!("Some input files use {problem}")),
                None => (),
            }
        }
        (!notes.is_empty()).then(|| notes.join("\nnote: "))
    }

    /// `RawDiagnosticFormatter` emits located messages, deferred notes, then
    /// separate error and warning counts. Notes do not contribute to either.
    #[must_use]
    pub fn draw(&self) -> String {
        let mut out = String::new();
        for d in &self.messages {
            writeln!(out, "{}", d.draw()).unwrap();
        }
        if let Some(notes) = &self.notes {
            for (sources, key) in [
                (&notes.deprecated, "deprecated"),
                (&notes.unchecked, "unchecked"),
            ] {
                match sources {
                    Some(Files::File(path)) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        writeln!(out, "- compiler.note.{key}.filename: {name}").unwrap();
                    }
                    Some(Files::Multiple) => writeln!(out, "- compiler.note.{key}.plural").unwrap(),
                    None => continue,
                }
                writeln!(out, "- compiler.note.{key}.recompile").unwrap();
            }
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
