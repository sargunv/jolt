//! Whole-batch file I/O shared by the command and clean build benchmarks.
use crate::{ClassPath, Diagnostic, Source};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub enum CompileError {
    Source(Diagnostic),
    Io(io::Error),
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Source(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for CompileError {}

impl From<io::Error> for CompileError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

fn file_error(path: &Path, e: &io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// Compile UTF-8 sources to package directories below `output`.
///
/// # Errors
///
/// Source diagnostics leave all output untouched. A write failure may
/// leave partial output. Reuse the class path only while dependencies
/// are unchanged.
pub fn compile_files(
    paths: &[PathBuf],
    classpath: &mut ClassPath,
    output: &Path,
) -> Result<(), CompileError> {
    let sources = crate::map_batch(paths, 16, |path| {
        let text = fs::read_to_string(path).map_err(|e| file_error(path, &e))?;
        Ok::<_, io::Error>(Source {
            path: path.clone(),
            text,
        })
    })?;
    let files = crate::compile(&sources, classpath).map_err(CompileError::Source)?;
    let mut directories = HashSet::new();
    for class in &files {
        let package = class
            .name
            .rsplit_once('/')
            .map_or("", |(package, _)| package);
        if directories.insert(package) {
            let dir = output.join(package);
            fs::create_dir_all(&dir).map_err(|e| file_error(&dir, &e))?;
        }
    }
    for class in &files {
        let target = output.join(format!("{}.class", class.name));
        fs::write(&target, &class.bytes).map_err(|e| file_error(&target, &e))?;
    }

    Ok(())
}
