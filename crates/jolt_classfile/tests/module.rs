//! Java 25 reads the encoded Module attribute without resolving its dependencies.
use jolt_classfile::{Class, Exports, Module, Provides, Requires, access};
use std::{fs, process::Command};

fn descriptor() -> Module {
    Module {
        name: "example.app".into(),
        version: Some("1.0".into()),
        requires: vec![
            Requires {
                name: "java.base".into(),
                flags: access::MANDATED,
                version: None,
            },
            Requires {
                name: "example.spi".into(),
                flags: access::TRANSITIVE | access::STATIC_PHASE,
                version: Some("2.1".into()),
            },
        ],
        exports: vec![Exports {
            package: "example/api".into(),
            ..Exports::default()
        }],
        opens: vec![Exports {
            package: "example/impl".into(),
            targets: vec!["example.spi".into(), "example.tests".into()],
            flags: 0,
        }],
        uses: vec!["example/api/Task".into()],
        provides: vec![Provides {
            service: "example/api/Task".into(),
            implementations: vec!["example/impl/Z".into(), "example/impl/A".into()],
        }],
        flags: 0,
    }
}

#[test]
fn java_reads_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("module-info.class");
    let mut class = Class::module(&descriptor());
    class.source_file("module-info.java");
    fs::write(&binary, class.finish().unwrap()).unwrap();

    let probe = dir.path().join("Probe.java");
    fs::write(
        &probe,
        r#"import java.lang.module.ModuleDescriptor;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Set;
import static java.lang.module.ModuleDescriptor.Requires.Modifier.*;
class Probe {
    public static void main(String[] args) throws Exception {
        try (var in = Files.newInputStream(Path.of(args[0]))) {
            var module = ModuleDescriptor.read(in);
            var expected = ModuleDescriptor.newModule("example.app")
                .version("1.0")
                .requires(Set.of(MANDATED), "java.base")
                .requires(Set.of(STATIC, TRANSITIVE), "example.spi", ModuleDescriptor.Version.parse("2.1"))
                .exports("example.api")
                .opens("example.impl", Set.of("example.spi", "example.tests"))
                .uses("example.api.Task")
                .provides("example.api.Task", List.of("example.impl.Z", "example.impl.A"))
                .build();
            if (!module.equals(expected)) throw new AssertionError(module);
        }
    }
}
"#,
    )
    .unwrap();
    let run = Command::new("java")
        .args(["--source", "25"])
        .arg(probe)
        .arg(binary)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn invalid_directives_and_members() {
    let mut module = descriptor();
    module.flags = access::OPEN;
    assert!(Class::module(&module).finish().is_err());
    module.opens.clear();
    assert!(Class::module(&module).finish().is_ok());
    let mut class = Class::module(&module);
    class.field(access::PUBLIC, "invalid", "I", None);
    assert!(class.finish().is_err());

    module.provides[0].implementations.clear();
    assert!(Class::module(&module).finish().is_err());
    module.provides.clear();
    module.exports[0].targets.resize(65536, "other".into());
    assert!(Class::module(&module).finish().is_err());
}
