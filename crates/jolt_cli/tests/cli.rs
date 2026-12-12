//! Runs the `jolt` binary in temporary projects. Each snapshot shows the exit
//! status, the output, and every file the run created or changed.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::Write as _,
    path::Path,
    process::{Command, Stdio},
};

use tempfile::TempDir;

/// Formats to different text with each indentation option.
const NESTED: &str = "class A { void f() { if (ready) { go(); } } }\n";
const FORMATTED: &str = "class A {\n  void f() {\n    go();\n  }\n}\n";

/// A temporary project: write files, run `jolt`, snapshot the result.
struct Project {
    dir: TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let project = Self {
            dir: TempDir::new().unwrap(),
        };
        for (path, contents) in files {
            project.write(path, contents);
        }
        project
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        collect(self.dir.path(), self.dir.path(), &mut files);
        files
    }

    /// Runs `jolt` in `cwd` (relative to the project) and renders the result.
    fn run_in(&self, cwd: &str, args: &[&str], stdin: &str) -> String {
        let before = self.files();
        let mut rendered = self.output(cwd, args, stdin);
        for (path, contents) in self.files() {
            if before.get(&path) != Some(&contents) {
                let _ = write!(rendered, "--- wrote {path}\n{contents}");
            }
        }
        self.normalize(&rendered)
    }

    /// Runs `jolt` in `cwd` (relative to the project) and renders its exit
    /// status and output, without the files it wrote.
    fn output(&self, cwd: &str, args: &[&str], stdin: &str) -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_jolt"))
            .args(args)
            .current_dir(self.dir.path().join(cwd))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A run that fails before reading stdin closes the pipe early.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        let output = child.wait_with_output().unwrap();

        let mut rendered = format!(
            "$ jolt {}\nstatus: {}\n",
            args.join(" "),
            output.status.code().unwrap_or(-1)
        );
        for (label, bytes) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
            if !bytes.is_empty() {
                let _ = write!(rendered, "--- {label}\n{}", String::from_utf8_lossy(bytes));
            }
        }
        rendered
    }

    fn run(&self, args: &[&str], stdin: &str) -> String {
        self.run_in(".", args, stdin)
    }

    fn normalize(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for dir in [
            fs::canonicalize(self.dir.path()).unwrap(),
            self.dir.path().to_path_buf(),
        ] {
            text = text.replace(&dir.display().to_string(), "$TEMP");
        }
        // The schema URL `config init` writes names the release.
        text = text.replace(env!("CARGO_PKG_VERSION"), "$VERSION");
        text.lines()
            .map(|line| match line.rsplit_once(" in ") {
                Some((summary, _))
                    if summary.starts_with("Reformatted ") || summary.starts_with("Checked ") =>
                {
                    format!("{summary} in $TIME\n")
                }
                _ => format!("{line}\n"),
            })
            .collect()
    }
}

fn collect(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(root, &path, files);
        } else {
            let name = path.strip_prefix(root).unwrap().display().to_string();
            files.insert(name, fs::read_to_string(&path).unwrap_or_default());
        }
    }
}

#[test]
fn write_mode() {
    let project = Project::new(&[
        ("A.java", NESTED),
        ("src/B.java", FORMATTED),
        ("README.md", NESTED),
    ]);
    insta::assert_snapshot!(project.run(&["fmt"], ""));
}

#[cfg(unix)]
#[test]
fn write_mode_rewrites_files_in_place() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let project = Project::new(&[("A.java", NESTED)]);
    let path = project.dir.path().join("A.java");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o754)).unwrap();
    let before = fs::metadata(&path).unwrap();
    assert!(project.run(&["fmt", "A.java"], "").contains("status: 0"));
    let after = fs::metadata(&path).unwrap();
    assert_eq!(after.mode() & 0o777, 0o754);
    assert_eq!(after.ino(), before.ino());
}

#[test]
fn check_mode() {
    let project = Project::new(&[
        ("src/B.java", NESTED),
        ("src/A.java", NESTED),
        ("src/C.java", FORMATTED),
        ("Bad.java", "class {\n"),
    ]);
    insta::assert_snapshot!(project.run(&["fmt", "--check", "--threads", "2", "."], ""));
}

#[test]
fn check_mode_exits_1_for_unformatted_files_and_2_for_errors() {
    let project = Project::new(&[("A.java", NESTED), ("B.java", FORMATTED)]);
    insta::assert_snapshot!(project.run(&["fmt", "--check", "B.java"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--check"], ""));
    project.write("Bad.java", "class {\n");
    insta::assert_snapshot!(project.run(&["fmt", "--check"], ""));
}

#[test]
fn syntax_errors() {
    let project = Project::new(&[("A.java", "class {\n"), ("B.java", NESTED)]);
    insta::assert_snapshot!(project.run(&["fmt", "--threads", "2", "."], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--format-with-errors", "A.java"], ""));
}

#[test]
fn stdin() {
    let project = Project::new(&[]);
    insta::assert_snapshot!(project.run(&["format", "-"], NESTED));
    insta::assert_snapshot!(project.run(
        &["fmt", "--check", "--stdin-filename", "src/Main.java", "-"],
        NESTED
    ));
    insta::assert_snapshot!(project.run(
        &["fmt", "--stdin-filename", "src/Main.java", "-"],
        "class {\n"
    ));
}

#[test]
fn path_errors() {
    let project = Project::new(&[("README.md", NESTED)]);
    insta::assert_snapshot!(project.run(&["fmt", "README.md"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "Missing.java"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "-", "README.md"], ""));
}

/// An error fails only the files or the path it is about. The run formats
/// every other file, prints each error once, and exits 2.
#[test]
fn errors_fail_only_what_they_affect() {
    let project = Project::new(&[
        ("A.java", NESTED),
        ("broken/jolt.toml", "[format]\nline-wdith = 80\n"),
        ("broken/B.java", NESTED),
        ("broken/nested/C.java", NESTED),
        ("ok/D.java", NESTED),
        ("README.md", NESTED),
    ]);
    insta::assert_snapshot!(project.run(&["fmt", "--check", "--threads", "4"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "Missing.java", "README.md", "."], ""));
}

#[cfg(unix)]
#[test]
fn unreadable_directory() {
    use std::os::unix::fs::PermissionsExt as _;

    let project = Project::new(&[
        ("A.java", NESTED),
        ("sub/B.java", NESTED),
        ("sub/locked/C.java", NESTED),
    ]);
    let locked = project.dir.path().join("sub/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Overlapping paths report the directory they share once.
    let outputs = [
        &["fmt", "--check"][..],
        &["fmt", "--check", ".", "sub"],
        &["fmt", "--check", ".", "sub/locked"],
    ]
    .map(|args| project.normalize(&project.output(".", args, "")));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    for output in outputs {
        insta::assert_snapshot!(output);
    }
}

/// Each file is formatted once, and reported under the first named path
/// that contains it. Files under one named path are sorted.
#[test]
fn overlapping_paths() {
    let project = Project::new(&[
        ("src/A.java", NESTED),
        ("src/b/B.java", NESTED),
        ("src/b/C.java", NESTED),
        ("other/D.java", NESTED),
        ("Z.java", NESTED),
    ]);
    insta::assert_snapshot!(project.run(
        &[
            "fmt",
            "--check",
            "Z.java",
            "src/b",
            "other",
            "src",
            "src/b/B.java",
            "Z.java"
        ],
        ""
    ));
}

/// Paths that name one file or directory through `..` are one path: each file
/// is formatted once, under the spelling named first.
#[test]
fn paths_with_parent_components() {
    let project = Project::new(&[("real/A.java", NESTED), ("B.java", NESTED), ("x/.keep", "")]);
    insta::assert_snapshot!(project.run(&["fmt", "--check", "real", "real/../real"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--check", "real/../real", "real"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--check", "B.java", "./x/../B.java"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--check", "real/..", "real/A.java"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "real", "real/../real/A.java"], ""));
}

/// A path through a symlinked directory names the directory it links to.
#[cfg(unix)]
#[test]
fn paths_through_symlinked_directories() {
    let project = Project::new(&[("real/A.java", NESTED), ("real/b/B.java", NESTED)]);
    std::os::unix::fs::symlink("real", project.dir.path().join("link")).unwrap();
    insta::assert_snapshot!(project.run(&["fmt", "--check", "link", "real"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--check", "real/b", "link"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--check", "real", "link/A.java"], ""));
}

#[test]
fn format_flags_override_config() {
    let project = Project::new(&[("jolt.toml", "[format]\nindent-width = 4\nuse-tabs = true\n")]);
    insta::assert_snapshot!(project.run(&["fmt", "-"], NESTED));
    insta::assert_snapshot!(project.run(&["fmt", "--use-tabs=false", "-"], NESTED));
    insta::assert_snapshot!(project.run(
        &[
            "fmt",
            "--line-width",
            "20",
            "--indent-width",
            "3",
            "--use-tabs=false",
            "-"
        ],
        NESTED
    ));
}

#[test]
fn bare_use_tabs_means_true() {
    let project = Project::new(&[("A.java", NESTED)]);
    insta::assert_snapshot!(project.run(&["fmt", "--use-tabs", "A.java"], ""));
}

#[test]
fn nested_configs_layer_up_to_the_project_root() {
    let project = Project::new(&[
        ("jolt.toml", "[format]\nuse-tabs = true\n"),
        ("project/.git/HEAD", ""),
        ("project/jolt.toml", "[format]\nindent-width = 4\n"),
        ("project/Root.java", NESTED),
        (
            "project/module/.config/jolt.toml",
            "[format]\nindent-width = 3\n",
        ),
        ("project/module/Module.java", NESTED),
        ("project/module/lib/jolt.toml", "root = true\n"),
        ("project/module/lib/Lib.java", NESTED),
    ]);
    insta::assert_snapshot!(project.run_in("project/module", &["fmt", "--threads", "2", ".."], ""));
}

#[test]
fn without_a_project_root_targets_under_the_invocation_directory_read_its_config() {
    let project = Project::new(&[
        ("jolt.toml", "[format]\nindent-width = 4\n"),
        ("a/A.java", NESTED),
    ]);
    insta::assert_snapshot!(project.run(&["fmt", "-", "--stdin-filename", "a/C.java"], NESTED));
    insta::assert_snapshot!(project.run(&["config", "resolve", "a/A.java"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "a/A.java"], ""));
}

#[test]
fn config_locations_in_one_directory() {
    let project = Project::new(&[
        (
            ".config/jolt/config.toml",
            "[format]\nindent-width = 4\nline-width = 20\n",
        ),
        (".config/jolt.toml", "[format]\nindent-width = 3\n"),
    ]);
    insta::assert_snapshot!(project.run(&["fmt", "-"], NESTED));
    project.write("jolt.toml", "[format]\nindent-width = 2\n");
    insta::assert_snapshot!(project.run(&["fmt", "-"], NESTED));
}

#[test]
fn explicit_and_disabled_config() {
    let project = Project::new(&[
        ("jolt.toml", "[format]\nindent-width = 4\n"),
        (
            "conf/explicit.toml",
            "[format]\nindent-width = 3\n[files]\nexclude = [\"B.java\"]\n",
        ),
        ("conf/B.java", NESTED),
        ("A.java", NESTED),
    ]);
    insta::assert_snapshot!(project.run(&["fmt", "--no-config", "-"], NESTED));
    insta::assert_snapshot!(project.run(&["fmt", "--config", "conf/explicit.toml", "."], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--config", "missing.toml", "-"], NESTED));
    insta::assert_snapshot!(project.run(
        &["fmt", "--config", "conf/explicit.toml", "--no-config", "-"],
        NESTED
    ));
}

#[test]
fn config_errors() {
    let project = Project::new(&[]);
    for config in [
        "[format]\nline-wdith = 80\n",
        "[format]\nindent-width = 0\n",
        "[files]\ninclude = [\"[\"]\n",
    ] {
        project.write("jolt.toml", config);
        insta::assert_snapshot!(project.run(&["fmt", "-"], NESTED));
    }
}

#[test]
fn file_selection() {
    let project = Project::new(&[
        (
            "jolt.toml",
            "[files]\ninclude = [\"src/**/*.java\"]\nexclude = [\"src/gen/**\"]\n",
        ),
        ("src/A.java", NESTED),
        ("src/Internal.java", NESTED),
        ("src/gen/G.java", NESTED),
        ("src/ignored/I.java", NESTED),
        ("src/.ignore", "ignored/\n"),
        ("other/O.java", NESTED),
    ]);
    insta::assert_snapshot!(project.run(&["fmt", "--exclude", "src/Internal.java"], ""));
    insta::assert_snapshot!(project.run(&["fmt", "--include", "other/*.java", "--check"], ""));
}

/// Hooks pass changed files by name: the exclude globs still apply to them,
/// and the include globs don't.
#[test]
fn explicit_files_respect_excludes_but_not_includes() {
    let project = Project::new(&[
        (
            "jolt.toml",
            "[files]\ninclude = [\"src/**/*.java\"]\nexclude = [\"src/gen/**\"]\n",
        ),
        ("src/A.java", NESTED),
        ("src/gen/G.java", NESTED),
        ("other/O.java", NESTED),
    ]);
    insta::assert_snapshot!(project.run(
        &[
            "fmt",
            "--check",
            "src/A.java",
            "src/gen/G.java",
            "other/O.java"
        ],
        ""
    ));
    insta::assert_snapshot!(project.run(&["fmt", "--exclude", "other/**", "other/O.java"], ""));
}

#[test]
fn config_init() {
    let project = Project::new(&[]);
    insta::assert_snapshot!(project.run(&["config", "init"], ""));
    insta::assert_snapshot!(project.run(&["config", "init"], ""));
}

#[test]
fn config_list_and_resolve() {
    let project = Project::new(&[
        (
            "jolt.toml",
            "root = true\n[format]\nline-width = 100\n[files]\nexclude = [\"generated/**\"]\n",
        ),
        ("src/.config/jolt.toml", "[format]\nuse-tabs = true\n"),
        (
            "src/jolt.toml",
            "[files]\nexclude = [\"**/Internal.java\"]\n",
        ),
    ]);
    insta::assert_snapshot!(project.run(&["config", "list", "src/nested/A.java"], ""));
    insta::assert_snapshot!(project.run(&["config", "resolve", "src/nested/Internal.java"], ""));
    insta::assert_snapshot!(project.run_in("src", &["config", "resolve"], ""));
}

#[test]
fn config_schemas() {
    let project = Project::new(&[]);
    insta::assert_snapshot!(project.run(&["config", "schema"], ""));
    insta::assert_snapshot!(project.run(&["config", "schema", "--dprint"], ""));
}

#[test]
fn compile_keeps_completed_classes_before_a_body_error() {
    let project = Project::new(&[
        ("First.java", "class First { int x = 1; }"),
        (
            "Second.java",
            "class Second {\r  int x = /*🚀*/ missing;\r}",
        ),
    ]);
    let args = ["compile", "-d", "out", "First.java", "Second.java"];
    insta::assert_snapshot!(project.run(&args, ""));
    let output = project.dir.path().join("out");
    assert!(output.join("First.class").is_file());
    assert!(!output.join("Second.class").exists());
}

#[test]
fn compile_package_without_java_on_path() {
    let project = Project::new(&[
        (
            "Main.java",
            "package p; class Main { int value() { return Answer.get(); } }",
        ),
        (
            "Answer.java",
            "package p; class Answer { static int get() { return 42; } }",
        ),
    ]);
    let output = Command::new(env!("CARGO_BIN_EXE_jolt"))
        .env("PATH", "")
        .current_dir(project.dir.path())
        .args(["compile", "-d", "out", "Main.java", "Answer.java"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for name in ["Main", "Answer"] {
        let bytes = fs::read(project.dir.path().join(format!("out/p/{name}.class"))).unwrap();
        // JVMS §4.1, Java SE 25.
        assert_eq!(&bytes[..8], b"\xca\xfe\xba\xbe\0\0\0\x45");
    }
}

/// JLS §13.1 and §13.4.9. Replace only the library. An unchanged client
/// retains inlined instance constants and observes updated nonconstants.
#[test]
fn compile_instance_constants_across_library_replacement() {
    for jolt_library in [true, false] {
        let project = Project::new(&[(
            "Client.java",
            r#"class Client {
                public static void main(String[] args) {
                    Lib lib = new Lib();
                    System.out.println(lib.value + "/" + lib.text + "/" + lib.dynamic);
                }
            }"#,
        )]);
        let run = |program: &str, args: &[&str]| {
            let output = Command::new(program)
                .current_dir(project.dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{program} {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        fs::create_dir(project.dir.path().join("out")).unwrap();
        let compile = |source, jolt| {
            if jolt {
                run(
                    env!("CARGO_BIN_EXE_jolt"),
                    &["compile", "-d", "out", "--classpath", "out", source],
                );
            } else {
                run("javac", &["-d", "out", "-classpath", "out", source]);
            }
        };
        let library = |version| {
            project.write(
                "Lib.java",
                &format!(
                    r#"public class Lib {{
                        public final int value = {version};
                        public final String text = "v{version}";
                        public final int dynamic = Integer.parseInt("{version}");
                    }}"#
                ),
            );
            compile("Lib.java", jolt_library);
        };
        library(1);
        compile("Client.java", !jolt_library);
        library(2);
        let output = run("java", &["-Xverify:all", "-cp", "out", "Client"]);
        assert_eq!(output.trim(), "1/v1/2", "Jolt library = {jolt_library}");
    }
}

fn verify_main(project: &Project) -> String {
    let output = project.output("", &["compile", "-d", "out", "Main.java"], "");
    assert!(output.contains("status: 0\n"), "{output}");
    let result = Command::new("java")
        .current_dir(project.dir.path())
        .args(["-Xverify:all", "-cp", "out", "Main"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

/// JVMS §4.10.1. A constant local has no initialized slot to load.
/// The pinned javac emits an invalid aload here, so run Jolt independently.
#[test]
fn compile_pattern_on_constant_local() {
    let project = Project::new(&[(
        "Main.java",
        include_str!("java/pattern-constant-local/Main.java"),
    )]);
    assert_eq!(verify_main(&project).trim_end(), "3");
}

/// A constructor call keeps two uninitialized references plus a long and
/// a double live across a switch expression with an exception handler.
/// javac 25.0.3 crashes during generation, so check the JLS result directly.
#[test]
fn compile_switch_restores_wide_arguments_after_cleanup() {
    let project = Project::new(&[(
        "Main.java",
        r#"class Main {
            Main(long a, double b, long c) {
                System.out.println(a + (long)b + c);
            }
            public static void main(String[] args) {
                for (int i = 0; i < 2; i++) {
                    new Main(10000000000L, 2.5, switch (i) {
                        default -> {
                            try { yield 7L / i; }
                            catch (ArithmeticException e) { yield -1L; }
                            finally { System.out.print("cleaned "); }
                        }
                    });
                }
            }
        }"#,
    )]);
    assert_eq!(
        verify_main(&project).lines().collect::<Vec<_>>(),
        ["cleaned 10000000001", "cleaned 10000000009"]
    );
}

#[test]
fn compile_large_batch_replaces_existing_files_only_after_success() {
    let project = Project::new(&[]);
    let classes = |expr: &str| {
        let mut source = String::from("package p;\n");
        for i in 0..64 {
            writeln!(source, "class C{i} {{ int value() {{ return {expr}; }} }}").unwrap();
        }
        source
    };
    let outputs = |dir: &str| {
        (0..64)
            .map(|i| fs::read(project.dir.path().join(format!("{dir}/p/C{i}.class"))).unwrap())
            .collect::<Vec<_>>()
    };
    let build = |dir: &str, status: i32| {
        let output = project.output("", &["compile", "-d", dir, "Batch.java"], "");
        assert!(output.contains(&format!("status: {status}\n")), "{output}");
    };
    project.write("Batch.java", &classes("1"));
    build("out", 0);
    let original = outputs("out");
    project.write("Batch.java", &classes("unknown"));
    build("out", 1);
    assert_eq!(outputs("out"), original);
    project.write("Batch.java", &classes("2"));
    build("clean", 0);
    build("out", 0);
    let rebuilt = outputs("out");
    assert!(original.iter().zip(&rebuilt).all(|(a, b)| a != b));
    assert_eq!(rebuilt, outputs("clean"));
}
