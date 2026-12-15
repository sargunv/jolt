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

//! A native Java-to-JVM compiler. Enter all source declarations before
//! resolving bodies so that input order never affects symbol visibility.

mod annotations;
mod anonymous;
mod batch;
mod body;
mod capture;
mod constants;
mod control;
mod declarations;
mod diagnostic;
mod enum_mapping;
mod enums;
mod expression;
mod files;
mod generics;
mod imports;
mod inner;
mod lambda;
mod literals;
mod local;
mod modifiers;
mod modules;
mod operators;
mod outer_cache;
mod patterns;
mod records;
mod sealed;
mod symbols;
mod todo;
mod types;
mod unique;
mod validate;

use std::{collections::HashMap, path::PathBuf};

pub use diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
pub use files::compile_files;
pub use jolt_classpath::ClassPath;
use jolt_java_syntax as java;
use jolt_syntax::{ListElement, SyntaxNode, TextSize};

use declarations::{Declaration, Unit};
use symbols::Symbols;

pub struct Source {
    pub path: PathBuf,
    pub text: String,
}

pub struct ClassFile {
    /// JVM internal name, e.g. `example/Main`.
    pub name: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
struct Error {
    offset: TextSize,
    kind: DiagnosticKind,
    message: String,
    detail: Option<Box<diagnostic::Detail>>,
}

type Result<T> = std::result::Result<T, Error>;
type Node<'a> = SyntaxNode<'a>;

fn error(node: Node<'_>, message: impl Into<String>) -> Error {
    Error {
        offset: node.text_range().start(),
        kind: DiagnosticKind::Error,
        message: message.into(),
        detail: None,
    }
}

fn unsupported(node: Node<'_>, message: impl Into<String>) -> Error {
    Error {
        kind: DiagnosticKind::Unsupported,
        ..error(node, message)
    }
}

fn feature(node: Node<'_>) -> Error {
    unsupported(node, java::JavaSyntaxKind::from_raw(node.kind()).name())
}

trait Required<T> {
    fn at(self, node: Node<'_>) -> Result<T>;
}

impl<T> Required<T> for Option<T> {
    fn at(self, node: Node<'_>) -> Result<T> {
        self.ok_or_else(|| error(node, "incomplete syntax"))
    }
}

// Only called after checking all parser diagnostics and recovery flags.
fn item<T>(element: ListElement<'_, T>) -> Option<T> {
    if let ListElement::Item(value) = element {
        Some(value)
    } else {
        None
    }
}

fn parse(
    source: &Source,
) -> std::result::Result<(java::JavaParse<'_>, declarations::Lexical), Diagnostics> {
    let parse = java::parse_for_compiler(&source.text);
    let mut log = Diagnostics::default();
    let root = parse.syntax();
    let errors = parse.diagnostics();
    let earlier = errors
        .first()
        .and_then(|first| annotations::syntax_error(root, first.range.start()));
    let mut syntax = earlier
        .into_iter()
        .chain(errors.iter().map(|d| diagnostic::syntax(root, d)))
        .peekable();
    // Merge diagnostics from the lexical walk with parser recovery.
    let mut modifiers = diagnostic::ModifierLists::default();
    let mut tokens = root.tokens().inspect(|&token| {
        modifiers.check(token, |error| {
            while let Some(d) = syntax.next_if(|d| d.offset <= error.offset) {
                log.at(source, d);
            }
            log.at(source, error);
        });
    });
    let lexical = if errors.is_empty() && root.is_recovery_free() {
        declarations::Lexical::new(source, tokens.by_ref())
    } else {
        Err(error(root, "malformed Java source"))
    };
    tokens.for_each(drop);
    for d in syntax {
        log.at(source, d);
    }
    if log.has_errors() {
        return Err(log);
    }
    match lexical {
        Ok(lexical) => Ok((parse, lexical)),
        Err(e) => {
            log.at(source, e);
            Err(log)
        }
    }
}

/// The files generated before the first failed environment and the
/// diagnostics for the entire batch, including later attribution errors.
#[derive(Default)]
pub struct Compilation {
    pub files: Vec<ClassFile>,
    pub diagnostics: Diagnostics,
}

/// Compile a batch in memory. No compiler process or JVM is started.
#[must_use]
pub fn compile(sources: &[Source], path: &mut ClassPath) -> Compilation {
    let mut result = Compilation::default();
    if let Err(error) = run(sources, path, &mut result) {
        result.diagnostics.report(error);
    }
    result
}

fn run(
    sources: &[Source],
    path: &mut ClassPath,
    result: &mut Compilation,
) -> std::result::Result<(), Diagnostic> {
    // Parse every input before Enter. Keep worker partitions invisible
    // to both error order and the decision to begin symbol completion.
    let batch = batch::map(sources, 8192, |s| s.text.len().max(512), |s| Ok(parse(s)))?;
    let mut parses = Vec::with_capacity(batch.len());
    for parsed in batch {
        match parsed {
            Ok(tree) => parses.push(tree),
            Err(log) => result.diagnostics.append(log),
        }
    }
    if result.diagnostics.has_errors() {
        return Ok(());
    }
    let mut units = Vec::with_capacity(sources.len());
    for (source, (parse, lexical)) in sources.iter().zip(&parses) {
        units.push(
            Unit::new(source, parse.root(), lexical, &mut result.diagnostics)
                .map_err(|e| source.diagnostic(e))?,
        );
    }
    let (module, mut environment) = modules::enter(&units, path)?.unzip();
    let mut symbols = match &mut environment {
        Some(env) => Symbols::new(&mut env.path, Some(&env.readable)),
        None => Symbols::new(path, None),
    };
    let mut classes = Vec::new();
    for unit in &units {
        let mut skip_until = TextSize::default();
        for (index, header) in unit.classes.iter().enumerate() {
            if header.node.text_range().start() < skip_until {
                continue;
            }
            if !unit.unique_class(index, &mut symbols) {
                skip_until = header.node.text_range().end();
                continue;
            }
            let class = Declaration::enter(unit, index, &mut symbols)
                .map_err(|e| unit.source.diagnostic(e))?;
            classes.push(class);
        }
    }
    let packages = units
        .iter()
        .filter(|unit| !unit.classes.is_empty())
        .map(|u| u.package.as_str())
        .collect();
    for unit in &units {
        symbols.check_package(unit, &classes)?;
        symbols
            .enter_imports(unit, &packages)
            .map_err(|e| unit.source.diagnostic(e))?;
    }
    enter_members(&mut classes, &mut symbols)?;
    for unit in &units {
        symbols
            .check_imports(unit)
            .map_err(|e| unit.source.diagnostic(e))?;
    }
    annotations::check(&units, &classes, &mut symbols)?;
    // Check overrides in parallel, retaining each failure for the
    // corresponding attribution environment in the compiler queue.
    visit_classes(&mut classes, &mut symbols, |class, symbols| {
        if !class.cyclic
            && class.attr_errors.is_empty()
            && let Err(error) = class.validate(symbols)
        {
            class.attr_errors.push(error);
        }
        Ok(())
    })?;
    constants::fields(&mut classes, &mut symbols)?;
    visit_classes(&mut classes, &mut symbols, annotations::enter)?;
    annotations::defer_cycles(&mut classes);
    validate::bridge_metadata(&mut classes, None, &mut symbols)?;
    let descriptor = module.map(|m| m.finish(&mut symbols)).transpose()?;
    // Package annotations are checked before attribution. A package-info
    // symbol supplies the annotation scope but is not a package member.
    let mut packages = Vec::new();
    if units.iter().any(|unit| unit.package_site.is_some()) {
        let mut path = symbols.path.worker();
        let mut scope = symbols.worker(&mut path);
        for unit in &units {
            packages.extend(
                annotations::package(unit, &mut scope).map_err(|e| unit.source.diagnostic(e))?,
            );
        }
        symbols.log.append(scope.log);
    }
    result.diagnostics.append(std::mem::take(&mut symbols.log));
    todo::generate(&classes, &mut symbols, result)?;
    if result.diagnostics.has_errors() {
        return Ok(());
    }
    result.files.extend(descriptor);
    result.files.extend(packages);
    Ok(())
}

fn enter_members(
    classes: &mut [Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<(), Diagnostic> {
    // A bound may depend on any other source class's superclass or
    // interfaces. Check it once every source declaration is complete.
    symbols.pending_bounds = Some(Vec::new());
    let mut pending = enter_headers(classes, symbols)?;
    symbols.type_uses.clear();
    pending.extend(visit_classes(classes, symbols, |class, symbols| {
        class.declare(symbols)?;
        if let Some(error) = symbols.pending_type_error.take() {
            class.attr_errors.push(error);
        }
        if class.type_uses.is_empty() {
            class.type_uses = std::mem::take(&mut symbols.type_uses);
        } else {
            class.type_uses.append(&mut symbols.type_uses);
        }
        Ok(())
    })?);
    symbols.pending_bounds = None;
    // A meta-annotation may use a statically imported enum constant.
    // Resolve it against every declared field, independent of partitioning.
    for class in classes.iter() {
        if class.header.flags & jolt_classfile::access::ANNOTATION != 0 {
            let annotation = annotations::annotation_type(class, symbols)
                .map_err(|e| class.unit.source.diagnostic(e))?;
            symbols.source.get_mut(&class.name).unwrap().annotation = Some(annotation);
        }
    }
    sealed::validate(classes, symbols)?;
    for (index, checks) in pending {
        let class = &mut classes[index];
        if class.cyclic || !class.attr_errors.is_empty() {
            continue;
        }
        let mut declared = HashMap::new();
        for (id, ty) in checks {
            let at = class.header.node.node(id);
            if let Err(error) =
                symbols.validate_source_arguments(class.unit, &ty, at, &mut declared)
            {
                class.attr_errors.push(error);
                break;
            }
        }
    }
    Ok(())
}

type BoundChecks = Vec<(usize, Vec<(jolt_syntax::NodeId, types::Ty)>)>;

fn enter_headers(
    classes: &mut [Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<BoundChecks, Diagnostic> {
    let mut pending = Vec::new();
    // A header such as "extends Derived.Member" may require an inherited
    // member of a later class. Complete that dependency first and discard
    // the interrupted header's provisional bound checks. Each suspension
    // starts one new class, with at most 64 retries of any one header.
    for (index, class) in classes.iter().enumerate() {
        symbols
            .headers
            .pending
            .insert(class.name.clone(), symbols::HeaderState::Waiting(index));
    }
    let mut stack = Vec::new();
    let mut completed = Vec::with_capacity(classes.len());
    for index in 0..classes.len() {
        if !symbols.headers.pending.contains_key(&classes[index].name) {
            continue;
        }
        stack.push((index, 0));
        while let Some((index, retries)) = stack.pop() {
            let class = &mut classes[index];
            *symbols.headers.pending.get_mut(&class.name).unwrap() = symbols::HeaderState::Active {
                index,
                check: index,
            };
            let result = class.supertypes(symbols);
            let dependency = symbols.headers.dependency.take();
            if dependency.is_some() {
                symbols.type_uses.clear();
                symbols.pending_bounds = Some(Vec::new());
                symbols.pending_type_error = None;
            }
            match dependency {
                Some((
                    symbols::HeaderState::Active {
                        index: start,
                        check,
                    },
                    _,
                )) => {
                    // A qualified supertype needs an owner whose own header
                    // is waiting on this path. Discard only the cycle, so
                    // the caller can still resume and use its member types.
                    let mut current = index;
                    loop {
                        let member = &mut classes[current];
                        symbols.headers.pending.remove(&member.name);
                        diagnostic::cycles::repair(member, symbols);
                        if current == start {
                            break;
                        }
                        current = stack.pop().expect("active header").0;
                    }
                    completed.push(check);
                    continue;
                }
                Some((symbols::HeaderState::Waiting(next), selected)) if retries < 64 => {
                    // CycleChecker can visit a declared member through its
                    // owner immediately. Inherited selection stays partial
                    // until the owner completes and this header resumes.
                    let declared = selected.is_some_and(|name| {
                        symbols.source[&classes[next].name]
                            .member_types
                            .iter()
                            .any(|(member, _)| *member == name)
                    });
                    if declared {
                        *symbols
                            .headers
                            .pending
                            .get_mut(&classes[index].name)
                            .unwrap() = symbols::HeaderState::Active { index, check: next };
                    }
                    stack.push((index, retries + 1));
                    stack.push((next, 0));
                    continue;
                }
                _ => (),
            }
            result.map_err(|e| class.unit.source.diagnostic(e))?;
            class.attr_errors.extend(symbols.pending_type_error.take());
            class.type_uses = std::mem::take(&mut symbols.type_uses);
            class.header_uses = class.type_uses.len();
            completed.push(index);
            symbols.headers.pending.remove(&class.name);
            save_bounds(index, symbols, &mut pending);
        }
    }
    symbols.headers = symbols::Headers::default();
    diagnostic::cycles::check(classes, symbols, &completed);
    Ok(pending)
}

fn save_bounds(index: usize, symbols: &mut Symbols<'_>, pending: &mut BoundChecks) {
    if let Some(checks) = &mut symbols.pending_bounds
        && !checks.is_empty()
    {
        pending.push((index, std::mem::take(checks)));
    }
}

// Checking scales with tokens, so large comments count only during parsing.
// Include a fixed minimum per top-level class.
fn nest_cost(nest: &[Declaration<'_>]) -> usize {
    nest[0].header.node.tokens().size_hint().0.max(80)
}

/// Member signatures read the complete hierarchy. Overrides read the complete
/// signatures. Both passes write only their own declarations. Keep a nest
/// together so each inner constructor sees its enclosing instance depth.
fn visit_classes<'s>(
    classes: &mut [Declaration<'s>],
    symbols: &mut Symbols<'_>,
    visit: fn(&mut Declaration<'s>, &mut Symbols<'_>) -> Result<()>,
) -> std::result::Result<BoundChecks, Diagnostic> {
    let apply = |start: usize, group: &mut [Declaration<'s>], symbols: &mut Symbols<'_>| {
        let mut pending = Vec::new();
        for (index, class) in group.iter_mut().enumerate() {
            visit(class, symbols).map_err(|e| class.unit.source.diagnostic(e))?;
            save_bounds(start + index, symbols, &mut pending);
        }
        Ok::<_, Diagnostic>(pending)
    };
    // Local class entry runs in the lexical scope of the active body.
    if classes.len() < 2 || symbols.body_depth != 0 {
        return apply(0, classes, symbols);
    }
    let nests: Vec<_> = classes
        .chunk_by(|_, next| next.header.outer.is_some())
        .map(|nest| (nest.len(), nest_cost(nest)))
        .collect();
    let Some(chunks) = batch::partition(&nests, 8192, |&(_, cost)| cost) else {
        return apply(0, classes, symbols);
    };
    let mut rest = classes;
    let mut start = 0;
    let groups = chunks.map(|chunk| {
        let len = chunk.iter().map(|&(len, _)| len).sum();
        let (group, tail) = std::mem::take(&mut rest).split_at_mut(len);
        rest = tail;
        let base = start;
        start += len;
        (base, group)
    });
    let changes = batch::run(groups, |(base, group)| {
        let mut path = symbols.path.worker();
        let mut worker = symbols.worker(&mut path);
        let pending = apply(*base, group, &mut worker)?;
        Ok::<_, Diagnostic>(vec![(worker.changes(), pending)])
    })?;
    let mut pending = Vec::new();
    for (changes, checks) in changes {
        symbols.apply(changes);
        pending.extend(checks);
    }
    Ok(pending)
}
