//! The Java parser accepts unbounded chains of several kinds. Lowering
//! them must fit a worker thread's stack, or return a source diagnostic.
use std::{env, path::PathBuf};

use jolt_compiler::{ClassFile, ClassPath, Source, compile};

fn compile_members(members: &str) -> Result<Vec<ClassFile>, jolt_compiler::Diagnostic> {
    let home = PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"));
    let mut path = ClassPath::new(&home, &[]).unwrap();
    let source = Source {
        path: "Deep.java".into(),
        text: format!("class Deep {{ {members} }}"),
    };
    compile(&[source], &mut path)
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
