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
    for invalid in ["Alias", "Truncated"] {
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
    let class = path.lookup("java/lang/String")?.unwrap();
    assert!(
        class
            .methods
            .iter()
            .any(|m| m.name == "stripIndent" && m.descriptor == "()Ljava/lang/String;")
    );
    assert!(path.lookup("java/sql/Connection")?.is_none());
    Ok(())
}
