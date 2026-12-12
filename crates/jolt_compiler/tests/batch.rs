//! Check ordered errors and isolation between batches sharing a binary classpath.
use std::{env, path::PathBuf};

use jolt_compiler::{ClassPath, Source, compile};

#[test]
fn parallel_batches_preserve_input_order_and_discard_source_symbols() {
    let home = PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"));
    let mut path = ClassPath::new(&home, &[]).unwrap();
    let mut sources: Vec<_> = (0..256)
        .map(|i| Source {
            path: format!("Unit{i}.java").into(),
            text: format!("class Unit{i} {{ Unit255 value; }}"),
        })
        .collect();

    let files = compile(&sources, &mut path).unwrap();
    assert_eq!(files.len(), sources.len());
    for (i, class) in files.iter().enumerate() {
        assert_eq!(class.name, format!("Unit{i}"));
    }

    // A source declaration from the previous call must not satisfy the
    // reference after it has been removed from the batch.
    sources.pop();
    let Err(error) = compile(&sources, &mut path) else {
        panic!("missing dependency")
    };
    assert_eq!(error.path, sources[0].path);

    // Two parse errors in different chunks. Make the first worker slower.
    sources[0].text.push_str(&" ".repeat(100_000));
    sources[52].text = "class {".into();
    sources[202].text = "class {".into();
    let Err(error) = compile(&sources, &mut path) else {
        panic!("syntax errors")
    };
    assert_eq!(error.path, sources[52].path);
}
