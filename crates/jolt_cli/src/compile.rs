use std::{env, ffi::OsString, path::PathBuf};

use clap::Args;
use jolt_compiler::{ClassPath, Diagnostic};
use unicode_width::UnicodeWidthStr;

use crate::{Exit, Result};

#[derive(Debug, Args)]
pub(crate) struct CompileArgs {
    /// Directory for generated classes.
    #[arg(short = 'd', long, value_name = "DIR", default_value = ".")]
    output: PathBuf,

    /// Directories and JARs separated by the platform's path separator.
    #[arg(long, value_name = "PATH", default_value = ".")]
    classpath: OsString,

    /// Modular JARs, exploded modules or directories of modules, separated as for --classpath.
    #[arg(short = 'p', long, value_name = "PATH")]
    module_path: Option<OsString>,

    /// JDK 25 installation. Defaults to `JAVA_HOME`.
    #[arg(long, value_name = "DIR")]
    java_home: Option<PathBuf>,

    /// Print javac diagnostic keys and counts.
    #[arg(long)]
    draw_diagnostics: bool,

    /// Source files compiled together, in any order.
    #[arg(required = true)]
    files: Vec<PathBuf>,
}

pub(crate) fn run(args: CompileArgs) -> Result<Exit> {
    let home = args
        .java_home
        .or_else(|| env::var_os("JAVA_HOME").map(PathBuf::from))
        .ok_or("set JAVA_HOME or pass --java-home pointing to JDK 25")?;
    let modules: Vec<_> = args.module_path.iter().flat_map(env::split_paths).collect();
    let mut classpath = ClassPath::with_modules(
        &home,
        &env::split_paths(&args.classpath).collect::<Vec<_>>(),
        &modules,
    )
    .map_err(|error| format!("class or module path: {error}"))?;
    let diagnostics = jolt_compiler::compile_files(&args.files, &mut classpath, &args.output)
        .map_err(|e| e.to_string())?;
    if args.draw_diagnostics {
        eprint!("{}", diagnostics.draw());
    } else {
        for d in &diagnostics.messages {
            report(d);
        }
        if let Some(note) = diagnostics.note() {
            eprintln!("note: {note}");
        }
    }
    Ok(if diagnostics.has_errors() {
        Exit::Failure
    } else {
        Exit::Success
    })
}

/// Preserve UTF-16 positions for editors. Align the caret to terminal cells,
/// showing at most 48 characters on either side even on generated lines.
fn report(diagnostic: &Diagnostic) {
    let (left, right) = diagnostic.line_text.split_at(diagnostic.byte_column);
    let start = left.char_indices().rev().nth(47).map_or(0, |(i, _)| i);
    let end = right.char_indices().nth(48).map_or(right.len(), |(i, _)| i);
    let mut snippet = String::new();
    if start != 0 {
        snippet.push('…');
    }
    append_text(&mut snippet, &left[start..]);
    let spaces = snippet.width();
    append_text(&mut snippet, &right[..end]);
    if end < right.len() {
        snippet.push('…');
    }
    eprintln!("{diagnostic}\n  | {snippet}\n  | {:spaces$}^", "");
}

fn append_text(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '\t' => out.push_str("    "),
            c if c.is_control() => out.push('�'),
            _ => out.push(c),
        }
    }
}
