//! Check ordered errors and isolation between batches sharing a binary classpath.
use std::{env, fmt::Write, path::PathBuf};

use jolt_compiler::{ClassPath, Source, compile};

#[test]
fn parallel_batches_preserve_input_order_and_discard_source_symbols() {
    let home = PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"));
    let mut path = ClassPath::new(&home, &[]).unwrap();
    let mut sources: Vec<_> = (0..256)
        .map(|i| Source {
            path: format!("Unit{i}.java").into(),
            text: format!("class Unit{i} {{ Unit255.EnumDesc<Unit255> value; }}"),
        })
        .collect();
    // Every field refers to a member inherited from java.lang.Enum by
    // the last source type. The enum's methods need not be entered yet.
    sources[255].text = "enum Unit255 { READY }".into();

    let files = compile(&sources, &mut path).unwrap();
    assert_eq!(files.len(), sources.len());
    for (i, class) in files.iter().enumerate() {
        assert_eq!(class.name, format!("Unit{i}"));
    }
    sources.reverse();
    let reversed = compile(&sources, &mut path).unwrap();
    sources.reverse();
    assert_eq!(reversed.len(), files.len());
    for (before, after) in files.iter().zip(reversed.iter().rev()) {
        assert_eq!(before.name, after.name);
        assert_eq!(before.bytes, after.bytes, "{}", before.name);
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

#[test]
fn member_errors_keep_source_order_within_each_phase() {
    let home = PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"));
    let mut path = ClassPath::new(&home, &[]).unwrap();
    let mut sources: Vec<_> = (0..256)
        .map(|i| Source {
            path: format!("Unit{i}.java").into(),
            text: format!("class Unit{i} {{}}"),
        })
        .collect();
    sources[255].text = "interface Required<T extends Number> { T get(); }".into();
    // Put errors in distinct workers. Each phase must finish before the
    // next starts, even if a later phase fails in an earlier source.
    for (first, last, declaration) in [
        (12, 160, "implements Required<Integer> {}"),
        (44, 190, "{ Required<String> field; }"),
        (72, 222, "{ Missing field; }"),
    ] {
        for i in [first, last] {
            sources[i].text = format!("class Unit{i} {declaration}");
        }
        let error = compile(&sources, &mut path)
            .err()
            .expect("invalid declaration");
        assert_eq!(error.path, sources[first].path, "{error}");
        sources.reverse();
        let error = compile(&sources, &mut path)
            .err()
            .expect("invalid declaration");
        sources.reverse();
        assert_eq!(error.path, sources[last].path, "{error}");
    }
}

#[test]
fn class_generation_is_independent_of_batch_partitioning() {
    let home = PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"));
    let mut path = ClassPath::new(&home, &[]).unwrap();
    let mut sources: Vec<_> = (0..72)
        .map(|i| Source {
            path: format!("C{i}.java").into(),
            text: format!(
                "class C{i} {{
                int x = {i};
                class Inner {{
                    class Child {{ int read() {{ return x; }} }}
                }}
                Runnable make(String arg) {{
                    return new Runnable() {{
                        public void run() {{ System.out.println(arg + x); }}
                    }};
                }}
                interface Check {{ static void test(int n) {{ assert n >= 0; }} }}
            }}
            enum Op{i} implements Action{i} {{
                ADD {{ public int run(int n) {{ return n + {i}; }} }}
            }}
            interface Action{i} {{ int run(int n); }}"
            ),
        })
        .collect();

    // Make different units dominate the parsing and lowering passes.
    // Include an empty unit and multiple top-level nests in one file.
    write!(sources[2].text, "/*{}*/", "x".repeat(100_000)).unwrap();
    sources[23].text.clear();
    sources[37].text.push_str("class Large {");
    for index in 0..512 {
        write!(sources[37].text, "int f{index}() {{ return {index}; }}").unwrap();
    }
    sources[37].text.push('}');

    let parallel = compile(&sources, &mut path).unwrap();
    let serial: Vec<_> = sources
        .chunks(1)
        .flat_map(|single| compile(single, &mut path).unwrap())
        .collect();
    assert_eq!(parallel.len(), serial.len());
    for (actual, expected) in parallel.iter().zip(serial) {
        assert_eq!(actual.name, expected.name);
        assert_eq!(actual.bytes, expected.bytes, "{}", actual.name);
    }

    // A later worker can finish first. Report the earlier body error,
    // even if the same classpath has already served successful builds.
    for i in [14, 62] {
        sources[i].text = format!("class C{i} {{ int bad() {{ return missing; }} }}");
    }
    let Err(error) = compile(&sources, &mut path) else {
        panic!("invalid bodies compiled")
    };
    assert_eq!(error.path, sources[14].path);
}

#[test]
fn wide_diamond_preserves_inherited_methods_on_cold_and_warm_lookups() {
    let home = PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"));
    let mut path = ClassPath::new(&home, &[]).unwrap();
    let mut text = String::from("interface Base { default int value() { return 7; } }");
    let branches = (0..24)
        .map(|index| format!("Branch{index}"))
        .collect::<Vec<_>>();
    for name in &branches {
        write!(text, "interface {name} extends Base {{}}").unwrap();
    }
    write!(text, "interface Wide extends {} {{}}", branches.join(", ")).unwrap();
    text.push_str("class Leaf implements Wide { int run() { return hashCode() + value(); } }");
    let sources = [Source {
        path: "Leaf.java".into(),
        text,
    }];
    let cold = compile(&sources, &mut path).unwrap();
    let warm = compile(&sources, &mut path).unwrap();
    assert_eq!(cold.len(), branches.len() + 3);
    assert_eq!(warm.len(), cold.len());
    for (a, b) in cold.iter().zip(warm) {
        assert_eq!(a.name, b.name);
        assert_eq!(a.bytes, b.bytes, "{}", a.name);
    }
}
