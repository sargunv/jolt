use std::{env, ffi::OsString, path::PathBuf};

use clap::Args;
use jolt_compiler::{ClassPath, CompileError};

use crate::{Exit, Result};

#[derive(Debug, Args)]
pub(crate) struct CompileArgs {
    /// Directory for generated classes.
    #[arg(short = 'd', long, value_name = "DIR", default_value = ".")]
    output: PathBuf,

    /// Directories and JARs separated by the platform's path separator.
    #[arg(long, value_name = "PATH", default_value = ".")]
    classpath: OsString,

    /// JDK 25 installation. Defaults to `JAVA_HOME`.
    #[arg(long, value_name = "DIR")]
    java_home: Option<PathBuf>,

    /// Source files compiled together, in any order.
    #[arg(required = true)]
    files: Vec<PathBuf>,
}

pub(crate) fn run(args: CompileArgs) -> Result<Exit> {
    let home = args
        .java_home
        .or_else(|| env::var_os("JAVA_HOME").map(PathBuf::from))
        .ok_or("set JAVA_HOME or pass --java-home pointing to JDK 25")?;
    let mut classpath = ClassPath::new(
        &home,
        &env::split_paths(&args.classpath).collect::<Vec<_>>(),
    )
    .map_err(|error| format!("class path: {error}"))?;
    match jolt_compiler::compile_files(&args.files, &mut classpath, &args.output) {
        Ok(()) => Ok(Exit::Success),
        Err(CompileError::Source(diagnostic)) => {
            eprintln!("{diagnostic}");
            Ok(Exit::Failure)
        }
        Err(CompileError::Io(e)) => Err(e.to_string()),
    }
}
