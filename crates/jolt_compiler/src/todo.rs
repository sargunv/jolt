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

//! `JavaCompiler`'s `BY_TODO` policy. A top-level environment owns its entire
//! nest. Workers may run ahead, but only the queue commits class files.
use crate::{Compilation, Declaration, Diagnostic, Symbols, batch, nest_cost};
use std::{collections::HashMap, mem};

type Nest<'a, 's> = &'a [Declaration<'s>];

pub(super) fn generate(
    classes: &[Declaration<'_>],
    symbols: &mut Symbols<'_>,
    result: &mut Compilation,
) -> Result<(), Diagnostic> {
    let nests: Vec<_> = classes
        .chunk_by(|_, next| next.header.outer.is_some())
        .collect();
    // After errors in Enter, Attr still visits the bodies for diagnostics.
    // ClassWriter must never see the incomplete symbols used for recovery.
    let generate = !result.diagnostics.has_errors();
    let mut outputs = match batch::partition(&nests, 1024, |nest| nest_cost(nest)) {
        Some(chunks) => batch::run(chunks, |chunk| {
            let mut path = symbols.path.worker();
            let mut worker = symbols.worker(&mut path);
            Ok(emit(chunk, &mut worker, generate))
        })?,
        None => emit(&nests, symbols, generate),
    };

    if result.diagnostics.messages.len() < 2
        && !outputs
            .iter()
            .any(|env| !env.diagnostics.messages.is_empty())
    {
        for env in outputs {
            result.diagnostics.append(env.diagnostics);
            if !result.diagnostics.has_errors() {
                result.files.extend(env.files);
            }
        }
        return Ok(());
    }
    let mut queue = Queue::new(&nests, symbols);
    let order = queue.order();
    result.diagnostics.order_imports(
        order
            .iter()
            .map(|&i| nests[i][0].unit.source.path.as_path()),
    );
    for index in order {
        // Attr.attribClass first attributes source superclasses. A failure
        // there prevents even the requesting subclass from being generated.
        for id in queue.parents_first(index) {
            let mut log = mem::take(&mut outputs[id].diagnostics);
            log.finish_attr(result.diagnostics.has_errors());
            result.diagnostics.append(log);
        }
        if !result.diagnostics.has_errors() {
            result.files.append(&mut outputs[index].files);
        }
    }
    Ok(())
}

fn emit(nests: &[Nest<'_, '_>], symbols: &mut Symbols<'_>, generate: bool) -> Vec<Compilation> {
    let mut pending = Vec::new();
    let mut outputs = Vec::with_capacity(nests.len());
    for &nest in nests {
        let host = &nest[0];
        let source = host.unit.source;
        symbols.begin_cache(host);
        for class in nest {
            if class.cyclic {
                continue;
            }
            if !class.attr_errors.is_empty() {
                for issue in &class.attr_errors {
                    symbols.log.at(source, issue.clone());
                }
                continue;
            }
            match class.lower(symbols) {
                Ok(lowered) => pending.push(lowered),
                Err(e) => symbols.log.at(source, e),
            }
        }
        symbols.capture_flow.finish(&mut symbols.log, source);
        let mut files = Vec::with_capacity(nest.len());
        if !generate || symbols.log.has_errors() {
            pending.clear();
        } else {
            symbols.emit_cache(host);
            for lowered in pending.drain(..) {
                match lowered.finish(symbols) {
                    Ok(file) => files.push(file),
                    Err(e) => symbols.log.at(source, e),
                }
            }
        }
        symbols.finish_nest(host, &mut files);
        if symbols.log.has_errors() {
            files.clear();
        }
        outputs.push(Compilation {
            files,
            diagnostics: mem::take(&mut symbols.log),
        });
    }
    outputs
}

/// `TypeEnter` completes imported types before queuing the environment.
/// References in its signatures can enqueue other source types immediately.
/// Visit each declaration and completion edge once, including cyclic fields.
struct Queue {
    imports: Vec<Vec<usize>>,
    parents: Vec<Vec<usize>>,
    signatures: Vec<Vec<usize>>,
    attributed: Vec<bool>,
}

impl Queue {
    fn new(nests: &[Nest<'_, '_>], symbols: &Symbols<'_>) -> Self {
        let mut indices = HashMap::new();
        for (i, nest) in nests.iter().enumerate() {
            for class in *nest {
                indices.insert(class.name.as_str(), i);
            }
        }
        let mut imports = vec![vec![]; nests.len()];
        let mut parents = imports.clone();
        let mut signatures = imports.clone();
        for (i, nest) in nests.iter().enumerate() {
            let unit = nest[0].unit;
            if (i == 0 || !std::ptr::eq(unit, nests[i - 1][0].unit))
                && let Some(names) = unit.bindings.get()
            {
                imports[i].extend(names.completions().filter_map(|s| indices.get(s)));
            }
            for class in *nest {
                let entered = &symbols.source[&class.name];
                if let Some(&parent) = indices.get(class.parent.as_str()) {
                    parents[i].push(parent);
                    signatures[i].push(parent);
                }
                signatures[i].extend(
                    entered
                        .interfaces
                        .iter()
                        .filter_map(|s| indices.get(s.as_str())),
                );
                // TypeEnter attributes explicit permits while completing
                // the owner. An inferred list adds no completion requests.
                if matches!(
                    class.header.sealing,
                    crate::sealed::Sealing::Sealed(Some(_))
                ) {
                    signatures[i].extend(
                        entered
                            .permitted_subclasses
                            .iter()
                            .filter_map(|s| indices.get(s.as_str())),
                    );
                }
                signatures[i].extend(
                    class.type_uses[class.header_uses..]
                        .iter()
                        .filter_map(|(s, _)| indices.get(s.as_str())),
                );
            }
        }
        Self {
            imports,
            parents,
            signatures,
            attributed: vec![false; nests.len()],
        }
    }

    fn order(&self) -> Vec<usize> {
        let mut seen = vec![false; self.imports.len()];
        let mut queue = Vec::with_capacity(seen.len());
        let mut stack = vec![];
        for i in 0..seen.len() {
            stack.push(i);
            stack.extend(self.imports[i].iter().rev().copied());
            while let Some(id) = stack.pop() {
                if !mem::replace(&mut seen[id], true) {
                    queue.push(id);
                    stack.extend(self.signatures[id].iter().rev().copied());
                }
            }
        }
        queue
    }

    fn parents_first(&mut self, index: usize) -> Vec<usize> {
        let mut stack = vec![(index, false)];
        let mut ordered = vec![];
        while let Some((id, after)) = stack.pop() {
            if after {
                ordered.push(id);
            } else if !mem::replace(&mut self.attributed[id], true) {
                stack.push((id, true));
                stack.extend(self.parents[id].iter().rev().map(|&p| (p, false)));
            }
        }
        ordered
    }
}
