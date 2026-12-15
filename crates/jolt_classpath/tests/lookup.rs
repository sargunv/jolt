use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::tempdir;

use jolt_classpath::{ClassPath, Constant, Retention};

fn home() -> PathBuf {
    PathBuf::from(env::var_os("JAVA_HOME").expect("run with mise to set JAVA_HOME"))
}

#[test]
fn standard_library() -> io::Result<()> {
    let mut path = ClassPath::new(&home(), &[])?;
    assert!(path.is_package("java/util")?);
    assert!(!path.is_package("java")?);
    assert!(!path.is_package("java/util/List")?);
    assert!(path.is_package("..").is_err());
    let object = path.lookup("java/lang/Object")?.unwrap();
    assert_eq!(object.super_name, None);
    let system = path.lookup("java/lang/System")?.unwrap();
    assert_eq!(system.super_name.as_deref(), Some("java/lang/Object"));
    assert!(
        system.fields.iter().any(|m| m.name == "out"
            && m.descriptor == "Ljava/io/PrintStream;"
            && m.access == 0x19)
    );
    let deprecated = path
        .lookup("java/lang/Deprecated")?
        .unwrap()
        .annotation
        .as_deref()
        .unwrap();
    assert_eq!(deprecated.retention, Retention::Runtime);
    assert!(deprecated.defaults.contains("forRemoval"));
    assert!(deprecated.defaults.contains("since"));
    let targets = deprecated.targets.as_ref().unwrap();
    assert!(targets.contains("CONSTRUCTOR"));
    assert!(!targets.contains("TYPE_USE"));
    let override_type = path
        .lookup("java/lang/Override")?
        .unwrap()
        .annotation
        .as_deref()
        .unwrap();
    assert_eq!(override_type.retention, Retention::Source);
    assert_eq!(override_type.targets.as_ref().unwrap().len(), 1);
    let integer = path.lookup("java/lang/Integer")?.unwrap();
    assert!(
        integer
            .fields
            .iter()
            .any(|m| m.name == "MAX_VALUE" && m.constant == Some(Constant::Integer(i32::MAX)))
    );
    let list = path.lookup("java/util/List")?.unwrap();
    assert!(
        list.signature
            .as_deref()
            .unwrap()
            .starts_with("<E:Ljava/lang/Object;>")
    );
    assert!(
        list.methods
            .iter()
            .any(|m| m.name == "get" && m.signature.as_deref() == Some("(I)TE;"))
    );
    let sql = path.lookup("java/sql/Connection")?.unwrap();
    assert!(
        sql.interfaces
            .iter()
            .any(|i| i == "java/lang/AutoCloseable")
    );
    assert!(sql.methods.iter().any(|m| m.name == "nativeSQL"
        && m.descriptor == "(Ljava/lang/String;)Ljava/lang/String;"
        && m.exceptions == ["java/sql/SQLException"]));
    assert!(path.lookup("java/util/List$Missing")?.is_none());
    assert!(
        path.lookup("java/lang/Record")?
            .unwrap()
            .record_components
            .is_none()
    );
    let pem = path.lookup("java/security/PEMRecord")?.unwrap();
    let components = pem.record_components.as_deref().unwrap();
    assert_eq!(components.len(), 3);
    assert_eq!(components[2].name, "leadingData");
    assert_eq!(components[2].descriptor, "[B");
    Ok(())
}

fn jdk(tool: &str, dir: &Path, args: &[&str]) {
    let result = Command::new(home().join("bin").join(tool))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn member_types_follow_binary_names_across_duplicate_constants() -> io::Result<()> {
    let dir = tempdir()?;
    fs::write(
        dir.path().join("Outer.java"),
        "package sample;
         public class Outer<T> {
             public class Pair<U> { public T first; public U second; }
         }",
    )?;
    jdk(
        "javac",
        dir.path(),
        &["-proc:none", "-g:none", "-d", ".", "Outer.java"],
    );
    // Give this_class its own Class and Utf8 constants. InnerClasses
    // still uses the original indices for both sides of the relationship.
    for name in ["sample/Outer", "sample/Outer$Pair"] {
        let file = dir.path().join(format!("{name}.class"));
        let mut bytes = fs::read(&file)?;
        let word = |i| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        let count = word(8);
        let mut end = 10;
        for _ in 1..count {
            end += match bytes[end] {
                1 => 3 + usize::from(word(end + 1)),
                7 => 3,
                9 | 10 | 12 => 5,
                tag => panic!("unexpected constant tag {tag} in {name}"),
            };
        }
        bytes[8..10].copy_from_slice(&(count + 2).to_be_bytes());
        bytes[end + 2..end + 4].copy_from_slice(&count.to_be_bytes());
        let mut constants = vec![7];
        constants.extend((count + 1).to_be_bytes());
        constants.push(1);
        constants.extend(u16::try_from(name.len()).unwrap().to_be_bytes());
        constants.extend(name.as_bytes());
        bytes.splice(end..end, constants);
        fs::write(file, bytes)?;
    }
    let mut path = ClassPath::new(&home(), &[dir.path().to_owned()])?;
    let outer = path.lookup("sample/Outer")?.unwrap();
    assert_eq!(
        outer.member_types,
        [("Pair".into(), "sample/Outer$Pair".into())]
    );
    let pair = path.lookup("sample/Outer$Pair")?.unwrap();
    assert_eq!(pair.enclosing_class.as_deref(), Some("sample/Outer"));
    Ok(())
}

#[test]
fn sealed_binary_metadata() -> io::Result<()> {
    let dir = tempdir()?;
    fs::write(
        dir.path().join("Root.java"),
        "package sample;
         public sealed interface Root permits Last, First {}
         final class Last implements Root {}
         final class First implements Root {}",
    )?;
    jdk(
        "javac",
        dir.path(),
        &["-proc:none", "-g:none", "-d", ".", "Root.java"],
    );
    let file = dir.path().join("sample/Root.class");
    let read = || -> io::Result<Vec<String>> {
        let mut path = ClassPath::new(&home(), &[dir.path().to_owned()])?;
        Ok(path
            .lookup("sample/Root")?
            .unwrap()
            .permitted_subclasses
            .clone())
    };
    // Resolution preserves declaration order without loading the children.
    fs::remove_file(dir.path().join("sample/Last.class"))?;
    assert_eq!(read()?, ["sample/Last", "sample/First"]);

    // The empty interface built with -g:none has one class attribute.
    // Its last twelve bytes are the header, count and two class indices.
    let bytes = fs::read(&file)?;
    let attr = bytes.len() - 12;
    assert_eq!(&bytes[attr - 2..attr], &[0, 1]);
    assert_eq!(&bytes[attr + 2..attr + 8], &[0, 0, 0, 6, 0, 2]);
    let mut duplicate = bytes.clone();
    duplicate[attr - 1] = 2;
    duplicate.extend_from_slice(&bytes[attr..]);
    let mut bad_index = bytes.clone();
    bad_index.copy_within(attr..attr + 2, attr + 8); // UTF-8 instead of Class
    let mut bad_count = bytes.clone();
    bad_count[attr + 7] = 1;
    for malformed in [duplicate, bad_index, bad_count] {
        fs::write(&file, malformed)?;
        assert_eq!(read().unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
    let mut empty = bytes[..attr + 8].to_vec();
    empty[attr + 5] = 2;
    empty[attr + 7] = 0;
    fs::write(&file, empty)?;
    assert_eq!(read().unwrap_err().kind(), io::ErrorKind::Unsupported);
    Ok(())
}

fn compile(dir: &Path, output: &str, version: u8) -> io::Result<()> {
    let java = include_str!("fixtures/Library.java")
        .replace("VERSION = 8", &format!("VERSION = {version}"));
    fs::write(dir.join("Library.java"), java)?;
    jdk(
        "javac",
        dir,
        &[
            "-proc:none",
            "-encoding",
            "UTF-8",
            "-d",
            output,
            "Library.java",
        ],
    );
    Ok(())
}

fn check_version(entries: &[PathBuf], expected: i32) -> io::Result<()> {
    let mut path = ClassPath::new(&home(), entries)?;
    assert!(path.is_package("sample")?);
    assert!(!path.is_package("sample/Library")?);
    let class = path.lookup("sample/Library")?.unwrap();
    let value = |name: &str| {
        class
            .fields
            .iter()
            .find(|m| m.name == name)
            .unwrap()
            .constant
            .as_ref()
            .unwrap()
    };
    assert_eq!(value("VERSION"), &Constant::Integer(expected));
    assert_eq!(value("LIMIT"), &Constant::Long(-9_876_543_210));
    assert_eq!(value("RATIO"), &Constant::Float(1.25));
    assert_eq!(value("SCALE"), &Constant::Double(-3.5));
    assert_eq!(value("LABEL"), &Constant::String("Hello\0🌎".into()));
    assert_eq!(
        value("UNPAIRED"),
        &Constant::Utf16(vec![120, 0xd800, 0, 0xdc00, 121])
    );
    assert_eq!(class.interfaces, ["java/lang/Runnable"]);
    assert!(
        class
            .methods
            .iter()
            .any(|m| m.name == "convert" && m.descriptor == "([[IJ)[Ljava/lang/String;")
    );
    let hidden = path.lookup("sample/Library$Hidden")?.unwrap();
    assert_eq!(hidden.access & 0x0f, 0x0a); // private static
    let pair = path.lookup("sample/Library$Pair")?.unwrap();
    let components = pair.record_components.as_deref().unwrap();
    assert_eq!(components.len(), 3);
    assert_eq!(components[0].name, "value");
    assert_eq!(components[0].descriptor, "Ljava/lang/Number;");
    assert_eq!(components[0].signature.as_deref(), Some("TT;"));
    assert_eq!(components[1].name, "history");
    assert_eq!(components[1].descriptor, "Ljava/util/List;");
    assert_eq!(
        components[1].signature.as_deref(),
        Some("Ljava/util/List<-TT;>;")
    );
    assert_eq!(components[2].name, "counts");
    assert_eq!(components[2].descriptor, "[I");
    assert_eq!(components[2].signature, None);
    let empty = path.lookup("sample/Library$Empty")?.unwrap();
    assert!(empty.record_components.as_deref().unwrap().is_empty());
    Ok(())
}

#[test]
fn classpath_order_and_multi_release_archives() -> io::Result<()> {
    let temp = tempdir()?;
    let dir = temp.path();
    compile(dir, "base", 8)?;
    compile(dir, "base/META-INF/versions/25", 25)?;
    compile(dir, "base/META-INF/versions/26", 26)?;
    fs::write(
        dir.join("manifest"),
        "Manifest-Version: 1.0\nMulti-Release: true\n\n",
    )?;
    jdk(
        "jar",
        dir,
        &[
            "--create",
            "--file",
            "mr.jar",
            "--manifest",
            "manifest",
            "-C",
            "base",
            ".",
        ],
    );
    jdk(
        "jar",
        dir,
        &[
            "--create",
            "--file",
            "flat.jar",
            "--no-compress",
            "-C",
            "base",
            ".",
        ],
    );
    let base = dir.join("base");
    let mr = dir.join("mr.jar");
    check_version(&[base.clone(), mr.clone()], 8)?;
    check_version(&[mr, base], 25)?;
    check_version(&[dir.join("flat.jar")], 8)?;

    // Corrupt the bytes of a stored field name without changing its length.
    // The class remains structurally sound, so the archive CRC must catch it.
    let mut archive = fs::read(dir.join("flat.jar"))?;
    let mut changed = 0;
    for i in 0..archive.len() - 4 {
        if &archive[i..i + 5] == b"LABEL" {
            archive[i] = b'X';
            changed += 1;
        }
    }
    assert_eq!(changed, 3);
    for (name, contents) in [
        ("bad-crc.jar", archive.as_slice()),
        ("cut.jar", &archive[..20]),
    ] {
        let corrupt = dir.join(name);
        fs::write(&corrupt, contents)?;
        let mut path = ClassPath::new(&home(), &[corrupt])?;
        let error = path.lookup("sample/Library").unwrap_err();
        assert!(error.to_string().contains(name), "{error}");
    }
    Ok(())
}

#[test]
fn directory_lookups_require_exact_binary_names() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    for (output, name) in [("first", "Internal"), ("second", "internal")] {
        fs::write(
            root.join("Types.java"),
            format!("package sample.nested; class {name} {{}}"),
        )?;
        jdk("javac", root, &["-proc:none", "-d", output, "Types.java"]);
    }
    let first = root.join("first");
    let mut path = ClassPath::new(&home(), std::slice::from_ref(&first))?;
    for name in [
        "sample/nested/internal",
        "Sample/nested/Internal",
        "sample/Nested/Internal",
    ] {
        assert!(path.lookup(name)?.is_none(), "{name}");
    }
    assert!(path.lookup("sample/nested/Internal")?.is_some());
    let mut both = ClassPath::new(&home(), &[first.clone(), root.join("second")])?;
    assert!(both.lookup("sample/nested/internal")?.is_some());

    // A file stored under the requested name must declare that exact class,
    // even when its declared binary name differs only in case.
    let broken = root.join("broken");
    fs::create_dir_all(broken.join("sample/nested"))?;
    fs::copy(
        first.join("sample/nested/Internal.class"),
        broken.join("sample/nested/internal.class"),
    )?;
    let mut corrupt = ClassPath::new(&home(), &[broken, root.join("second")])?;
    let error = corrupt.lookup("sample/nested/internal").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(
        error
            .to_string()
            .contains("declares sample/nested/Internal")
    );
    Ok(())
}

#[test]
fn reject_malformed_input_without_reading_unrelated_classes() -> io::Result<()> {
    let temp = tempdir()?;
    let dir = temp.path();
    compile(dir, "classes", 8)?;
    let root = dir.join("classes");
    let bytes = fs::read(root.join("sample/Library.class"))?;
    let broken = dir.join("broken");
    fs::create_dir_all(broken.join("sample"))?;
    let mut broken_path = ClassPath::new(&home(), std::slice::from_ref(&broken))?;
    for end in 0..bytes.len() {
        fs::write(broken.join("sample/Library.class"), &bytes[..end])?;
        assert!(
            broken_path.lookup("sample/Library").is_err(),
            "unexpected success at length {end}"
        );
    }
    fs::write(root.join("Alias.class"), &bytes)?;
    fs::write(root.join("Truncated.class"), &bytes[..15])?;
    // Replace the descriptor of the last component with a void array.
    let pair = root.join("sample/Library$Pair.class");
    let mut bytes = fs::read(&pair)?;
    let index = bytes
        .windows(5)
        .position(|b| b == b"\x01\x00\x02[I")
        .unwrap();
    bytes[index + 4] = b'V';
    fs::write(&pair, bytes)?;
    let mut path = ClassPath::new(&home(), &[root])?;
    for invalid in [
        "../Library",
        "/Example",
        "a//b",
        "a\\b",
        "C:foo",
        "[I",
        "bad;",
    ] {
        assert_eq!(
            path.lookup(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    assert!(path.lookup("sample/Library")?.is_some());
    assert!(path.lookup("Missing")?.is_none());
    for invalid in ["Alias", "Truncated", "sample/Library$Pair"] {
        assert_eq!(
            path.lookup(invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    Ok(())
}

#[test]
fn jmod_fallback() -> io::Result<()> {
    let temp = tempdir()?;
    let jmods = temp.path().join("jmods");
    fs::create_dir(&jmods)?;
    fs::copy(
        home().join("jmods/java.base.jmod"),
        jmods.join("java.base.jmod"),
    )?;
    let mut path = ClassPath::new(temp.path(), &[])?;
    let base = path.module("java.base", "example")?.unwrap();
    assert!(path.exported_package("java/lang")?);
    assert!(!path.exported_package("jdk/internal/misc")?);
    assert!(base.exports.iter().any(|p| p == "java/util"));
    assert!(!base.exports.iter().any(|p| p == "jdk/internal/misc"));
    assert!(path.module("java.sql", "example")?.is_none());
    let class = path.lookup("java/lang/String")?.unwrap();
    assert!(
        class
            .methods
            .iter()
            .any(|m| m.name == "stripIndent" && m.descriptor == "()Ljava/lang/String;")
    );
    assert!(path.lookup("java/sql/Connection")?.is_none());
    let modules = ClassPath::with_modules(temp.path(), &[], &[home().join("jmods/java.sql.jmod")])?;
    let mut named = modules.named(
        &["java.base".into(), "java.sql".into()],
        &[("java/sql".into(), "java.sql".into())].into(),
    )?;
    assert!(named.lookup("java/sql/Connection")?.is_some());
    assert!(named.lookup("java/lang/Object")?.is_some());
    Ok(())
}

fn write_modules(root: &Path) -> io::Result<()> {
    for (file, source) in [
        (
            "visible/module-info.java",
            "module visible { requires transitive java.logging; requires static java.sql; exports shared; exports friends to client.app; }",
        ),
        (
            "visible/shared/Marker.java",
            "package shared; public class Marker { public static final int ID = 1; }",
        ),
        (
            "visible/friends/Only.java",
            "package friends; public class Only {}",
        ),
        ("hidden/module-info.java", "module hidden {}"),
        (
            "hidden/shared/Marker.java",
            "package shared; public class Marker { public static final int ID = 2; }",
        ),
        (
            "hidden/shared/Private.java",
            "package shared; public class Private {}",
        ),
        (
            "hidden/internal/Helper.java",
            "package internal; public class Helper {}",
        ),
    ] {
        let path = root.join("src").join(file);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, source)?;
    }
    jdk(
        "javac",
        root,
        &[
            "-proc:none",
            "--module-source-path",
            "src",
            "-d",
            "build",
            "-m",
            "visible,hidden",
        ],
    );
    fs::create_dir(root.join("modules"))?;
    jdk(
        "jar",
        root,
        &[
            "--create",
            "--file",
            "modules/binary.jar",
            "--module-version",
            "4.2",
            "-C",
            "build/visible",
            "shared",
            "-C",
            "build/visible",
            "friends",
            "--release",
            "25",
            "-C",
            "build/visible",
            "module-info.class",
        ],
    );
    fs::rename(root.join("build/hidden"), root.join("modules/exploded"))?;
    compile(root, "ordinary", 8)
}

#[test]
fn named_views_resolve_exports_and_isolate_the_class_path() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    write_modules(root)?;

    let container = root.join("modules");
    let visible = root.join("build/visible");
    let mut path = ClassPath::with_modules(
        &home(),
        &[root.join("ordinary")],
        &[container.clone(), visible.clone()],
    )?;
    assert!(path.lookup("sample/Library")?.is_some());
    assert!(path.lookup("shared/Marker")?.is_none());
    assert!(!path.is_package("shared")?);
    let descriptor = path.module("visible", "client.app")?.unwrap();
    assert_eq!(descriptor.version.as_deref(), Some("4.2"));
    assert!(!descriptor.automatic);
    assert!(
        descriptor
            .requires
            .iter()
            .any(|r| r.name == "java.logging" && r.transitive && !r.optional)
    );
    assert!(
        descriptor
            .requires
            .iter()
            .any(|r| r.name == "java.sql" && !r.transitive && r.optional)
    );
    assert!(descriptor.exports.iter().any(|p| p == "friends"));
    assert_eq!(
        path.module("visible", "outsider")?.unwrap().exports,
        ["shared"]
    );

    let resolved = ["java.base".into(), "hidden".into(), "visible".into()];
    let owners = [
        ("shared".into(), "visible".into()),
        ("java/lang".into(), "java.base".into()),
    ]
    .into();
    let mut named = path.named(&resolved, &owners)?;
    assert!(named.lookup("java/lang/Object")?.is_some());
    assert!(named.lookup("sample/Library")?.is_none());
    assert!(named.is_package("shared")?);
    let marker = named.worker().lookup("shared/Marker")?.unwrap().fields[0]
        .constant
        .clone();
    assert_eq!(marker, Some(Constant::Integer(1)));
    // Hidden dependency packages remain available for binary linkage, but
    // a different module's package cannot be extended by a hidden namesake.
    assert!(named.lookup("internal/Helper")?.is_some());
    assert!(named.visible_class("internal/Helper")?.is_none());
    assert!(!named.visible_package("internal")?);
    assert!(named.visible_class("shared/Marker")?.is_some());
    assert!(named.lookup("shared/Private")?.is_none());
    let mut hidden = path.named(&resolved[1..2], &std::collections::HashMap::new())?;
    assert_eq!(
        hidden.lookup("shared/Marker")?.unwrap().fields[0].constant,
        Some(Constant::Integer(2))
    );
    assert!(hidden.lookup("shared/Private")?.is_some());
    assert!(hidden.lookup("friends/Only")?.is_none());
    assert!(path.lookup("shared/Marker")?.is_none());

    let reverse = ClassPath::with_modules(&home(), &[], &[visible, container.clone()])?;
    assert!(
        reverse
            .module("visible", "outsider")?
            .unwrap()
            .version
            .is_none()
    );
    fs::copy(
        container.join("binary.jar"),
        container.join("duplicate.jar"),
    )?;
    let error = ClassPath::with_modules(&home(), &[], &[container])
        .err()
        .expect("ambiguous module directory");
    assert!(
        error.to_string().contains("duplicate module visible"),
        "{error}"
    );
    Ok(())
}

#[test]
fn automatic_module_names_and_platform_precedence() -> io::Result<()> {
    let temp = tempdir()?;
    let root = temp.path();
    compile(root, "classes", 8)?;
    // jar folds long manifest attributes at 72 bytes. Currency signs and
    // combining marks are legal in Java names, as are contextual keywords.
    let name = "explicit.name.with.a.lengthy.automatic.module.name.€uro.Cafe\u{301}.record";
    fs::write(
        root.join("manifest"),
        format!(
            "Manifest-Version: 1.0\nAutomatic-Module-Name: {name}\nImplementation-Version: 4.0\n\n"
        ),
    )?;
    jdk(
        "jar",
        root,
        &[
            "--create",
            "--file",
            "app.jar",
            "--manifest",
            "manifest",
            "-C",
            "classes",
            ".",
        ],
    );
    jdk(
        "jar",
        root,
        &[
            "--create",
            "--file",
            "tiny--util-2.3-beta.jar",
            "-C",
            "classes",
            ".",
        ],
    );
    fs::copy(
        root.join("tiny--util-2.3-beta.jar"),
        root.join("java.base.jar"),
    )?;
    let mut path = ClassPath::with_modules(
        &home(),
        &[],
        &[
            root.join("tiny--util-2.3-beta.jar"),
            root.join("app.jar"),
            root.join("java.base.jar"),
        ],
    )?;
    assert_eq!(path.automatic_modules(), ["tiny.util", name]);
    assert!(path.default_module(name)?.is_none());
    assert!(!path.module("java.base", "client")?.unwrap().automatic);
    for name in path.automatic_modules() {
        let descriptor = path.module(name, "client")?.unwrap();
        assert!(descriptor.automatic);
        assert!(descriptor.version.is_none());
        assert_eq!(descriptor.exports, ["sample"]);
    }
    let mut named = path.named(
        &["tiny.util".into()],
        &[("sample".into(), "tiny.util".into())].into(),
    )?;
    assert!(named.lookup("sample/Library")?.is_some());
    assert!(path.lookup("sample/Library")?.is_none());
    let invalid = root.join("bad-class.jar");
    fs::copy(root.join("tiny--util-2.3-beta.jar"), &invalid)?;
    let error = ClassPath::with_modules(&home(), &[], &[invalid])
        .err()
        .expect("reserved keyword in automatic module name");
    assert!(error.to_string().contains("bad.class"), "{error}");
    Ok(())
}

#[test]
fn unnamed_module_reads_the_default_jdk_graph() -> io::Result<()> {
    let mut path = ClassPath::new(&home(), &[])?;
    assert!(!path.exported_package("")?);
    assert!(!path.exported_package("java")?);
    assert!(path.exported_package("java/util")?);
    assert!(path.exported_package("java/sql")?);
    assert!(path.exported_package("sun/misc")?);
    assert!(!path.exported_package("jdk/internal/misc")?);
    assert!(!path.exported_package("jdk/incubator/vector")?);
    assert!(!path.exported_package("example/app")?);
    assert!(path.exported_package("java.lang").is_err());
    assert!(path.visible_class("java/lang/Object")?.is_some());
    assert!(path.visible_class("jdk/internal/misc/Unsafe")?.is_none());
    assert!(path.lookup("jdk/internal/misc/Unsafe")?.is_some());
    assert!(!path.visible_package("jdk/internal/misc")?);
    assert!(path.visible_package("java/util")?);
    let mut worker = path.worker();
    assert!(worker.visible_class("sun/misc/Unsafe")?.is_some());
    assert!(
        worker
            .visible_class("jdk/incubator/vector/Vector")?
            .is_none()
    );
    assert!(!worker.visible_package("jdk/incubator/vector")?);
    assert!(worker.default_module("jdk.incubator.vector")?.is_none());
    assert!(path.module("jdk.incubator.vector", "app")?.is_some());
    // java.se is an aggregator with no exports. jdk.internal.jvmstat is
    // pulled in by jdk.attach, but exports only to specific named modules.
    assert!(path.default_module("java.se")?.is_none());
    assert!(
        path.default_module("jdk.internal.jvmstat")?
            .unwrap()
            .exports
            .is_empty()
    );
    let base = path.default_module("java.base")?.unwrap();
    assert!(base.exports.iter().any(|p| p == "java/util"));
    assert!(!base.exports.iter().any(|p| p == "jdk/internal/misc"));
    Ok(())
}

#[test]
fn class_path_can_extend_only_hidden_platform_packages() -> io::Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    for (file, source) in [
        (
            "java/util/Fake.java",
            "package java.util; public class Fake {}",
        ),
        (
            "jdk/internal/misc/Fake.java",
            "package jdk.internal.misc; public class Fake {}",
        ),
        (
            "jdk/internal/misc/Unsafe.java",
            "package jdk.internal.misc; public class Unsafe { public static final int MARKER = 42; }",
        ),
    ] {
        let file = root.join(file);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, source)?;
    }
    jdk(
        "javac",
        root,
        &[
            "-proc:none",
            "--release",
            "8",
            "-d",
            "classes",
            "java/util/Fake.java",
            "jdk/internal/misc/Fake.java",
            "jdk/internal/misc/Unsafe.java",
        ],
    );
    let mut path = ClassPath::new(&home(), &[root.join("classes")])?;
    assert!(path.lookup("java/util/Fake")?.is_none());
    assert!(path.visible_class("java/util/Fake")?.is_none());
    assert!(path.visible_package("jdk/internal/misc")?);
    assert!(path.visible_class("jdk/internal/misc/Fake")?.is_some());
    assert!(path.visible_class("jdk/internal/misc/Unsafe")?.is_some());
    assert_eq!(
        path.lookup("jdk/internal/misc/Unsafe")?.unwrap().fields[0].name,
        "MARKER"
    );
    assert!(path.visible_class("jdk/internal/misc/VM")?.is_none());
    assert!(path.lookup("jdk/internal/misc/VM")?.is_some());
    Ok(())
}
