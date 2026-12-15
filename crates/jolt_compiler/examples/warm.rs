//! Companion to tools/compiler/Warm.java. Each sample reads the source files
//! and writes a fresh class directory, reusing only the binary dependencies.
use jolt_compiler::{ClassPath, compile_files};
use std::{env, error::Error, fs, path::PathBuf, time::Instant};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let rounds: usize = args
        .next()
        .ok_or("missing sample count")?
        .to_str()
        .ok_or("invalid sample count")?
        .parse()?;
    let output = PathBuf::from(args.next().ok_or("missing output directory")?);
    let entries = env::split_paths(&args.next().ok_or("missing classpath")?).collect::<Vec<_>>();
    let modules = args.next().ok_or("missing module path")?;
    let modules = if modules.is_empty() {
        vec![]
    } else {
        env::split_paths(&modules).collect()
    };
    let files = args.map(PathBuf::from).collect::<Vec<_>>();
    let home = PathBuf::from(env::var_os("JAVA_HOME").ok_or("missing JAVA_HOME")?);
    let mut path = ClassPath::with_modules(&home, &entries, &modules)?;
    for i in 0..rounds {
        let dir = output.join(i.to_string());
        fs::create_dir(&dir)?;
        let start = Instant::now();
        let diagnostics = compile_files(&files, &mut path, &dir)?;
        if diagnostics.has_errors() {
            return Err(diagnostics.draw().into());
        }
        println!("{}", start.elapsed().as_nanos());
    }
    Ok(())
}
