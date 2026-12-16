//! The Java parser accepts unbounded chains of several kinds. Lowering
//! them must fit a worker thread's stack, or return a source diagnostic.
use std::{env, path::PathBuf};

use jolt_compiler::{ClassFile, ClassPath, Source, compile};

fn compile_members(members: &str) -> Result<Vec<ClassFile>, Box<jolt_compiler::Diagnostic>> {
    let home = PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"));
    let mut path = ClassPath::new(&home, &[]).unwrap();
    let source = Source {
        path: "Deep.java".into(),
        text: format!("class Deep {{ {members} }}"),
    };
    let compiled = compile(&[source], &mut path);
    match compiled
        .diagnostics
        .messages
        .into_iter()
        .find(|d| d.kind != jolt_compiler::DiagnosticKind::Warning)
    {
        Some(diagnostic) => Err(Box::new(diagnostic)),
        None => Ok(compiled.files),
    }
}

#[test]
fn long_else_if_ladder() {
    // At this size javac itself can overflow the default thread stack,
    // so the differential suite tests branch semantics on shorter inputs.
    let ladder = "if (b) {} else ".repeat(3_000);
    let files = compile_members(&format!("void f(boolean b) {{ {ladder} {{}} }}")).unwrap();
    assert_eq!(files.len(), 1);
}

#[test]
fn long_operand_and_receiver_chains() {
    let selectors = ".next.children()[0]".repeat(1_000);
    let sum = " + n".repeat(1_000);
    let tests = " && n > 0".repeat(1_000);
    let files = compile_members(&format!(
        "Deep next;
         Deep[] children() {{ return new Deep[] {{this}}; }}
         Deep walk() {{ return this{selectors}; }}
         int count(int n) {{ if (n > 0{tests}) return n{sum}; return 0; }}"
    ))
    .unwrap();
    assert_eq!(files.len(), 1);
}

#[test]
fn nested_generic_invocations_fit_the_worker_stack() {
    let chain = format!("{}p{}", "and(p,".repeat(50), ")".repeat(50));
    compile_members(&format!(
        "interface P<A, B> {{}}
         static <X, Y> P<X, Y> and(P<? super X, ? super Y> a, P<? super X, ? super Y> b) {{
             return null;
         }}
         void f(P<Integer, Integer> p) {{ {chain}; }}"
    ))
    .unwrap();
}

#[test]
fn nested_suppliers_fit_the_worker_stack_and_keep_the_lexical_limit() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            for depth in [32, 33] {
                let calls = "step(null, () -> ".repeat(depth);
                let ends = ")".repeat(depth);
                let result = compile_members(&format!(
                    "interface Task<T> {{ T run(); }}
                     <T extends Number> T step(Number key, Task<T> task) {{ return null; }}
                     <T> T step(Object key, Task<T> task) {{ return null; }}
                     void run() {{ {calls}\"leaf\"{ends}; }}"
                ));
                if depth == 32 {
                    result.unwrap();
                } else {
                    let error = result.err().expect("excessive lambda nesting");
                    assert_eq!(error.kind, jolt_compiler::DiagnosticKind::Unsupported);
                    assert!(error.message.contains("lambda nesting"), "{error}");
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn expanding_nested_type_arguments_fail_with_a_diagnostic() {
    let chain = format!("{}1{}", "duplicate(".repeat(18), ")".repeat(18));
    let diagnostic = compile_members(&format!(
        "static class Pair<A, B> {{}}
         static <T> Pair<T, T> duplicate(T value) {{ return null; }}
         Object f() {{ return {chain}; }}"
    ))
    .err()
    .expect("exponential type expansion");
    assert!(
        diagnostic.kind == jolt_compiler::DiagnosticKind::Unsupported
            && diagnostic
                .message
                .contains("nested invocation type expansion"),
        "{diagnostic}"
    );
}

#[test]
fn nested_expressions_fail_with_diagnostics() {
    for expr in [
        format!("{}n", "b ? n : ".repeat(120)),
        format!("{}n", "n = ".repeat(120)),
        format!("{}n{}", "new int[] {".repeat(48), "}[0]".repeat(48)),
    ] {
        let result = compile_members(&format!("int f(int n, boolean b) {{ return {expr}; }}"));
        let diagnostic = result.err().expect("excessive recursive nesting");
        assert!(
            diagnostic.kind == jolt_compiler::DiagnosticKind::Unsupported
                && diagnostic.message.contains("nesting"),
            "{diagnostic}"
        );
    }
}

#[test]
fn deeply_nested_members_fail_with_diagnostics() {
    use std::fmt::Write;
    let mut nested = String::new();
    for i in 0..48 {
        write!(nested, "class C{i} {{").unwrap();
    }
    nested.push_str(&"}".repeat(48));
    let diagnostic = compile_members(&nested)
        .err()
        .expect("excessive member nesting");
    assert!(
        diagnostic.kind == jolt_compiler::DiagnosticKind::Unsupported
            && diagnostic.message.contains("nesting"),
        "{diagnostic}"
    );
}

#[test]
fn deeply_nested_local_classes_fail_with_a_diagnostic() {
    use std::fmt::Write;
    let mut nested = String::new();
    for i in 0..24 {
        write!(nested, "void f() {{ class C{i} {{").unwrap();
    }
    nested.push_str(&"}}".repeat(24));
    let diagnostic = compile_members(&nested)
        .err()
        .expect("excessive local class nesting");
    assert!(
        diagnostic.kind == jolt_compiler::DiagnosticKind::Unsupported
            && diagnostic.message.contains("nesting"),
        "{diagnostic}"
    );
}
