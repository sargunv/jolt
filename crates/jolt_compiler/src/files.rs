//! Whole-batch file I/O shared by the command and clean build benchmarks.
use crate::{ClassPath, Diagnostic, Source};
use std::{
    collections::HashSet,
    fs, io,
    io::Write,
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
    let sources = crate::batch::map(
        paths,
        16,
        |_| 1,
        |path| {
            let text = fs::read_to_string(path).map_err(|e| file_error(path, &e))?;
            Ok::<_, io::Error>(Source {
                path: path.clone(),
                text,
            })
        },
    )?;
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
    // Independent clean writes scale up to a few threads. Require
    // exclusive creation so existing links and case-insensitive paths
    // can never cause two workers to write the same file. On a collision
    // join the workers and replay the batch in source order.
    if files.len() >= 32 {
        let chunk = 16.max(files.len() / 4);
        let result = crate::batch::map(
            &files,
            chunk,
            |_| 1,
            |class| {
                let target = output.join(format!("{}.class", class.name));
                fs::File::create_new(&target)
                    .and_then(|mut f| f.write_all(&class.bytes))
                    .map_err(|e| file_error(&target, &e))
            },
        );
        match result {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    for class in &files {
        let target = output.join(format!("{}.class", class.name));
        fs::write(&target, &class.bytes).map_err(|e| file_error(&target, &e))?;
    }

    Ok(())
}
