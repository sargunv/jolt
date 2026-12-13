//! The JDK verifies *and* runs these synthetic instruction streams. The Rust
//! checks catch malformed producer input before any class file escapes.

use std::{fs, process::Command};

use jolt_classfile::{Class, Code, Condition, Constant, Field, Invoke, Kind, Op, access};

const PUBLIC_STATIC: u16 = access::PUBLIC | access::STATIC;

fn class() -> Class {
    Class::new(access::PUBLIC | access::SUPER, "Probe", "java/lang/Object")
}

fn output(code: &mut Code) {
    code.field(
        Field::GetStatic,
        "java/lang/System",
        "out",
        "Ljava/io/PrintStream;",
    );
}

fn println(code: &mut Code, descriptor: &str) {
    code.invoke(
        Invoke::Virtual,
        "java/io/PrintStream",
        "println",
        descriptor,
    );
}

fn wide_locals() -> Code {
    let mut code = Code::new();
    let head = code.label();
    let done = code.label();
    code.line(3);
    code.constant(Constant::Long(0));
    code.store(Kind::Long, 1);
    code.int(-500);
    code.store(Kind::Int, 300);
    code.iinc(300, 500);
    code.line(4);
    code.bind(head);
    code.load(Kind::Int, 300);
    code.load(Kind::Int, 0);
    code.jump(Condition::IntGe, done);
    code.load(Kind::Long, 1);
    code.load(Kind::Int, 300);
    code.emit(Op::I2L);
    code.emit(Op::LAdd);
    code.store(Kind::Long, 1);
    code.iinc(300, 1);
    code.goto(head);
    code.bind(done);
    code.line(5);
    code.load(Kind::Long, 1);
    code.return_value(Kind::Long);
    code
}

fn wide_jumps() -> Code {
    let mut code = Code::new();
    let head = code.label();
    let done = code.label();
    code.bind(head);
    code.load(Kind::Int, 0);
    code.jump(Condition::Le, done);
    // The inverted conditional skips a goto_w. Its target still needs a
    // frame after the ordinary forward goto at that position disappears.
    let next = code.label();
    code.goto(next);
    code.emit(Op::Pop);
    code.bind(next);
    for _ in 0..33_000 {
        code.emit(Op::Nop);
    }
    code.iinc(0, -1);
    code.goto(head);
    code.bind(done);
    code.load(Kind::Int, 0);
    code.return_value(Kind::Int);
    code
}

fn construct_string() -> Code {
    let mut code = Code::new();
    let zero = code.label();
    let init = code.label();
    code.new_object("java/lang/String");
    code.emit(Op::Dup);
    code.load(Kind::Ref, 0);
    code.emit(Op::ArrayLength);
    code.jump(Condition::Eq, zero);
    code.load(Kind::Ref, 0);
    code.int(0);
    code.emit(Op::AALoad);
    code.goto(init);
    code.bind(zero);
    code.string("a\0β中🚀");
    code.bind(init);
    code.invoke(
        Invoke::Special,
        "java/lang/String",
        "<init>",
        "(Ljava/lang/String;)V",
    );
    code
}

fn main_method() -> Code {
    let mut code = Code::new();
    let entry = code.label();
    code.goto(entry);
    // Dead instructions must not generate verifier-visible blocks.
    code.emit(Op::Pop);
    code.bind(entry);
    output(&mut code);
    code.append(construct_string());
    println(&mut code, "(Ljava/lang/String;)V");

    output(&mut code);
    code.constant(Constant::Utf16(vec![0xd800]));
    code.int(0);
    code.invoke(Invoke::Virtual, "java/lang/String", "charAt", "(I)C");
    println(&mut code, "(I)V");

    output(&mut code);
    code.int(10);
    code.invoke(Invoke::Static, "Probe", "sum", "(I)J");
    println(&mut code, "(J)V");

    output(&mut code);
    code.int(2);
    code.invoke(Invoke::Static, "Probe", "far", "(I)I");
    println(&mut code, "(I)V");

    output(&mut code);
    code.int(1);
    code.new_array("J");
    code.int(0);
    code.field(Field::GetStatic, "Probe", "MODULUS", "J");
    code.emit(Op::Dup2X2);
    code.emit(Op::LAStore);
    println(&mut code, "(J)V");

    output(&mut code);
    code.constant(Constant::Double(-0.0));
    println(&mut code, "(D)V");

    output(&mut code);
    code.invoke(
        Invoke::StaticInterface,
        "java/util/List",
        "of",
        "()Ljava/util/List;",
    );
    code.invoke(Invoke::Interface, "java/util/List", "size", "()I");
    println(&mut code, "(I)V");
    code.return_value(Kind::Void);
    code
}

#[test]
fn java_25_verifier_and_runtime() {
    let mut class = class();
    class.source_file("Probe.java");
    class.field(
        PUBLIC_STATIC | access::FINAL,
        "MODULUS",
        "J",
        Some(Constant::Long(1_000_000_007)),
    );
    class.method(PUBLIC_STATIC, "sum", "(I)J", Some(wide_locals()));
    class.method(PUBLIC_STATIC, "far", "(I)I", Some(wide_jumps()));
    class.method(
        PUBLIC_STATIC,
        "main",
        "([Ljava/lang/String;)V",
        Some(main_method()),
    );
    assert_eq!(
        verify_and_run(class),
        "a\0β中🚀\n55296\n45\n0\n1000000007\n-0.0\n0\n"
    );
}

fn verify_and_run(class: Class) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("Probe.class"), class.finish().unwrap()).unwrap();
    let run = Command::new("java")
        .args(["-Xverify:all", "-cp"])
        .arg(dir.path())
        .arg("Probe")
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap().replace("\r\n", "\n")
}

#[test]
fn dead_jumps_preserve_surviving_stack_map_targets() {
    fn probe(dead: bool) -> Class {
        let mut code = Code::new();
        let dispatch = code.label();
        let case = code.label();
        let result = code.label();
        let done = code.label();
        if dead {
            code.goto(dispatch);
            code.emit(Op::Pop);
            // A dead branch alone must not force a frame at 'done'.
            code.jump(Condition::Eq, done);
        }
        code.bind(dispatch);
        code.line(10);
        code.int(1);
        code.switch(vec![(1, case)], case);
        code.bind(case);
        if dead {
            // This goto is also a switch target. Its successor inherits
            // the frame when the two offsets collapse (JVMS §4.10.1).
            code.goto(result);
            code.emit(Op::Pop);
        }
        code.bind(result);
        code.line(11);
        output(&mut code);
        code.entry_point();
        if dead {
            let continuation = code.label();
            code.goto(continuation);
            code.emit(Op::Pop);
            code.bind(continuation);
        }
        code.int(42);
        println(&mut code, "(I)V");
        code.bind(done);
        code.return_value(Kind::Void);
        let mut probe = class();
        probe.method(PUBLIC_STATIC, "main", "([Ljava/lang/String;)V", Some(code));
        probe
    }
    assert_eq!(
        probe(true).finish().unwrap(),
        probe(false).finish().unwrap()
    );
    assert_eq!(verify_and_run(probe(true)), "42\n");
}

#[test]
fn sealed_class_attribute() {
    let mut probe = class();
    probe.permitted_subclasses(&["Child".into()]);
    let mut code = Code::new();
    output(&mut code);
    code.class_literal("Probe");
    code.invoke(Invoke::Virtual, "java/lang/Class", "isSealed", "()Z");
    println(&mut code, "(Z)V");
    code.return_value(Kind::Void);
    probe.method(PUBLIC_STATIC, "main", "([Ljava/lang/String;)V", Some(code));
    assert_eq!(verify_and_run(probe), "true\n");

    let mut duplicate = class();
    duplicate.permitted_subclasses(&["A".into()]);
    duplicate.permitted_subclasses(&["B".into()]);
    assert!(duplicate.finish().is_err());
    let mut closed = Class::new(access::FINAL | access::SUPER, "Probe", "java/lang/Object");
    closed.permitted_subclasses(&["Child".into()]);
    assert!(closed.finish().is_err());
}

fn reject(build: impl FnOnce(&mut Code), message: &str) {
    let mut code = Code::new();
    build(&mut code);
    let mut class = class();
    class.method(PUBLIC_STATIC, "m", "()V", Some(code));
    let error = class.finish().unwrap_err();
    assert!(error.to_string().contains(message), "{error}");
}

#[test]
fn reject_invalid_control_flow() {
    reject(
        |c| {
            let missing = c.label();
            c.goto(missing);
        },
        "missing instruction",
    );
    reject(|c| c.int(1), "falls off");
    reject(|c| c.emit(Op::Pop), "underflow");
    reject(
        |c| {
            c.constant(Constant::Long(0));
            c.emit(Op::Dup);
        },
        "category-two",
    );
    reject(
        |c| {
            let end = c.label();
            c.int(1);
            c.jump(Condition::Eq, end);
            c.int(2);
            c.bind(end);
            c.return_value(Kind::Void);
        },
        "inconsistent stack",
    );
    reject(
        |c| {
            let end = c.label();
            c.int(1);
            c.jump(Condition::Eq, end);
            c.int(2);
            c.store(Kind::Int, 0);
            c.bind(end);
            c.load(Kind::Int, 0);
            c.return_value(Kind::Void);
        },
        "not initialized",
    );
}

#[test]
fn modified_utf8_is_interned_across_pool_growth() {
    // JVMS §4.4.7: the NUL takes two bytes and each rocket takes six.
    let text = format!("x\0{}", "🚀".repeat(10_922));
    let mut code = Code::new();
    code.string(&text);
    code.emit(Op::Pop);
    for i in 0..256 {
        code.string(&format!("value {i}"));
        code.emit(Op::Pop);
    }
    code.constant(Constant::Utf16(text.encode_utf16().collect()));
    code.emit(Op::Pop);
    code.return_value(Kind::Void);
    let mut probe = class();
    probe.method(PUBLIC_STATIC, "test", "()V", Some(code));
    let bytes = probe.finish().unwrap();
    // Exactly one CONSTANT_Utf8 with a 65,535-byte payload starting x, NUL.
    let prefix = [1, 0xff, 0xff, b'x', 0xc0, 0x80];
    assert_eq!(
        bytes.windows(prefix.len()).filter(|w| *w == prefix).count(),
        1
    );
}

#[test]
fn check_limits_in_encoded_units() {
    reject(
        |c| {
            c.string(&"🦀".repeat(11_000));
            c.emit(Op::Pop);
            c.return_value(Kind::Void);
        },
        "UTF-8 constant",
    );
    reject(
        |c| {
            c.int(0);
            c.store(Kind::Int, u16::MAX);
            c.return_value(Kind::Void);
        },
        "too many local variables",
    );
    reject(
        |c| {
            for _ in 0..17_000 {
                c.int(2048);
                c.emit(Op::Pop);
            }
            c.return_value(Kind::Void);
        },
        "method code exceeds",
    );
}

fn guarded_division() -> Code {
    // Exercise a non-empty incoming local, a changed local, a typed
    // handler and a catch-all, then relocate all their labels together.
    let mut fragment = Code::new();
    let start = fragment.label();
    let end = fragment.label();
    let arithmetic = fragment.label();
    let any = fragment.label();
    let divide = fragment.label();
    fragment.bind(start);
    fragment.load(Kind::Int, 0);
    fragment.jump(Condition::Ge, divide);
    fragment.emit(Op::AConstNull);
    fragment.emit(Op::AThrow);
    fragment.bind(divide);
    fragment.int(3);
    fragment.store(Kind::Int, 1);
    fragment.int(120);
    fragment.load(Kind::Int, 0);
    fragment.emit(Op::IDiv);
    fragment.bind(end);
    fragment.return_value(Kind::Int);
    // The catch-all starts earlier in the code. The exception table's
    // insertion order must still give the typed handler first refusal.
    fragment.bind(any);
    fragment.emit(Op::Pop);
    fragment.int(-1);
    fragment.return_value(Kind::Int);
    fragment.bind(arithmetic);
    // The typed catch still owns the following frame and pool entry
    // when the first instruction in its handler is a redundant goto.
    let caught = fragment.label();
    fragment.goto(caught);
    fragment.emit(Op::Pop);
    fragment.bind(caught);
    fragment.store(Kind::Ref, 2);
    fragment.load(Kind::Int, 0);
    fragment.return_value(Kind::Int);
    fragment.catch(
        start,
        end,
        arithmetic,
        Some("java/lang/ArithmeticException"),
    );
    fragment.catch(start, end, any, None);
    let mut code = Code::new();
    let entry = code.label();
    code.bind(entry);
    code.string("overwritten");
    code.store(Kind::Ref, 1);
    code.append(fragment);
    code
}

#[test]
fn verified_exception_handlers_are_ordered() {
    let mut class = class();
    class.method(PUBLIC_STATIC, "divide", "(I)I", Some(guarded_division()));
    let mut code = Code::new();
    let empty = code.label();
    code.bind(empty);
    code.catch(empty, empty, empty, None);
    for arg in [10, 0, -1] {
        output(&mut code);
        code.int(arg);
        code.invoke(Invoke::Static, "Probe", "divide", "(I)I");
        println(&mut code, "(I)V");
    }
    code.return_value(Kind::Void);
    class.method(PUBLIC_STATIC, "main", "([Ljava/lang/String;)V", Some(code));
    assert_eq!(verify_and_run(class), "12\n0\n-1\n");
}

#[test]
fn protected_expression_preserves_wide_operands_and_constructor_aliases() {
    // The caller keeps a receiver, a long, a double and both references
    // to a not-yet-initialized object live across a separately built
    // expression. Its catch handler sees only a throwable.
    let mut code = Code::new();
    let entry = code.label();
    code.bind(entry);
    output(&mut code);
    code.constant(Constant::Long(100));
    code.constant(Constant::Double(3.5));
    code.new_object("java/lang/Long");
    code.emit(Op::Dup);

    let mut fragment = Code::new();
    let saved = fragment.label();
    fragment.spill_stack(saved);
    let start = fragment.label();
    let handler = fragment.label();
    let done = fragment.label();
    fragment.bind(start);
    fragment.int(0);
    fragment.store(Kind::Int, 300);
    fragment.int(1);
    fragment.load(Kind::Int, 300);
    fragment.emit(Op::IDiv);
    fragment.emit(Op::I2L);
    fragment.goto(done);
    fragment.bind(handler);
    fragment.emit(Op::Pop);
    fragment.constant(Constant::Long(7));
    fragment.bind(done);
    fragment.catch(start, handler, handler, None);
    fragment.store(Kind::Long, 1);
    fragment.restore_stack(saved);
    fragment.load(Kind::Long, 1);
    fragment.end_locals(1..3, true);
    fragment.end_spill(saved, 1);
    code.append(fragment);

    code.invoke(Invoke::Special, "java/lang/Long", "<init>", "(J)V");
    code.invoke(Invoke::Virtual, "java/lang/Long", "longValue", "()J");
    code.emit(Op::L2D);
    code.emit(Op::DAdd);
    code.emit(Op::D2L);
    code.emit(Op::LAdd);
    println(&mut code, "(J)V");
    code.return_value(Kind::Void);
    let mut probe = class();
    probe.method(PUBLIC_STATIC, "main", "([Ljava/lang/String;)V", Some(code));
    assert_eq!(verify_and_run(probe), "110\n");
}

#[test]
fn reject_malformed_protected_expression() {
    reject(
        |code| {
            let saved = code.label();
            code.spill_stack(saved);
            code.int(1);
            code.restore_stack(saved);
            code.end_spill(saved, 1);
            code.return_value(Kind::Void);
        },
        "protected expression",
    );
}
