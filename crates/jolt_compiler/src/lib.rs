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
// Native Rust 1:1 port of OpenJDK javac 25.0.3 using Jolt's borrowed CST parser.
#![allow(
    clippy::pedantic,
    reason = "1:1 port of OpenJDK 25 javac preserving upstream structure, naming, and JVM integer casts"
)]

mod code;
mod comp;
mod context;
mod driver;
mod jvm;
mod tree;
mod util;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub use jolt_classpath::ClassPath;
pub use util::{Diagnostic, DiagnosticKind, Diagnostics};

/// A UTF-8 Java source input.
pub struct Source {
    pub path: PathBuf,
    pub text: String,
}

/// An emitted JVM class file.
pub struct ClassFile {
    /// JVM internal name, e.g. `example/Main`.
    pub name: String,
    pub bytes: Vec<u8>,
}

/// In-memory compilation result.
#[derive(Default)]
pub struct Compilation {
    pub files: Vec<ClassFile>,
    pub diagnostics: Diagnostics,
}

/// Compile a batch of Java sources in memory using the 1:1 Rust port of javac 25.
#[must_use]
pub fn compile(sources: &[Source], path: &mut ClassPath) -> Compilation {
    let mut ctx = context::CompilerContext::new(path);
    driver::java_compiler::compile(&mut ctx, sources);
    Compilation {
        files: ctx.outputs,
        diagnostics: ctx.log.diagnostics,
    }
}

/// Read source files from disk, compile them, and write generated `.class` files under `output`.
///
/// # Errors
///
/// Fails on unreadable source files or output directory I/O errors.
pub fn compile_files(
    files: &[PathBuf],
    path: &mut ClassPath,
    output: &Path,
) -> io::Result<Diagnostics> {
    let mut sources = Vec::with_capacity(files.len());
    for file in files {
        let text = fs::read_to_string(file)?;
        sources.push(Source {
            path: file.clone(),
            text,
        });
    }
    let result = compile(&sources, path);
    let mut created_dirs: hashbrown::HashSet<PathBuf> = hashbrown::HashSet::new();
    for class in &result.files {
        let dest = output.join(format!("{}.class", class.name));
        if let Some(parent) = dest.parent()
            && !created_dirs.contains(parent)
        {
            fs::create_dir_all(parent)?;
            created_dirs.insert(parent.to_path_buf());
        }
        fs::write(&dest, &class.bytes)?;
    }
    Ok(result.diagnostics)
}
