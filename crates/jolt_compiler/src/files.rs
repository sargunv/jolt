//! Whole-batch file I/O shared by the command and clean build benchmarks.
use crate::{ClassPath, Diagnostics, Source};
use std::{
    collections::HashSet,
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

fn file_error(path: &Path, e: &io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// Compile UTF-8 sources to package directories below `output`.
///
/// # Errors
///
/// Input and output failures are I/O errors. Source failures are reported
/// in the returned diagnostics. Earlier completed classes can be written
/// even when a later class is rejected.
pub fn compile_files(
    paths: &[PathBuf],
    classpath: &mut ClassPath,
    output: &Path,
) -> io::Result<Diagnostics> {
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
    let crate::Compilation { files, diagnostics } = crate::compile(&sources, classpath);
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
            Ok(_) => return Ok(diagnostics),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    for class in &files {
        let target = output.join(format!("{}.class", class.name));
        fs::write(&target, &class.bytes).map_err(|e| file_error(&target, &e))?;
    }

    Ok(diagnostics)
}
