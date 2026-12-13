# OpenJDK compiler sources

`crates/jolt_compiler` and `crates/jolt_classfile` are licensed under
[GPL version 2 only with the Classpath exception](LICENSE). Jolt extends the
exception to its modifications. [NOTICES](NOTICES) preserves the original
headers. [Additional license information](ADDITIONAL_LICENSE_INFO) and the
[assembly exception](ASSEMBLY_EXCEPTION) accompany the pinned JDK.

The implementation reference is Azul Zulu 25.34+17-CA, OpenJDK 25.0.3+9-LTS,
source revision `.:git:a6c8c3aa940a`. Run `mise where java` to find the JDK. The
source paths below are relative to `jdk.compiler/com/sun/tools/javac/` in
`lib/src.zip`. The parity harness checks the source archive's compiler entries
against the pinned SHA-256 in `tools/compiler/parity.py`. The OpenJDK test
corpus has a separate revision.

The following files contain Rust adaptations of javac algorithms. Other files in
the two crates also use the crate license. Independent modules, including the
formatter and parser, retain their own licenses.

| Rust file under `crates/`                       | OpenJDK sources                                                                                                                                                                                      |
| ----------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `jolt_classfile/src/lib.rs`                     | `jvm/ClassWriter.java`, `comp/TypeEnter.java`, `jvm/Gen.java`, `comp/Lower.java`                                                                                                                     |
| `jolt_classfile/src/annotations.rs`             | `jvm/ClassWriter.java`                                                                                                                                                                               |
| `jolt_classfile/src/inner.rs`                   | `jvm/ClassWriter.java`, `jvm/PoolWriter.java`, `code/Types.java`                                                                                                                                     |
| `jolt_classfile/src/pool.rs`                    | `jvm/PoolWriter.java`, `jvm/PoolConstant.java`, `jvm/ClassWriter.java`, `util/ByteBuffer.java`, `comp/Resolve.java`, `code/Symbol.java`                                                              |
| `jolt_classfile/src/concat.rs`                  | `jvm/StringConcat.java`                                                                                                                                                                              |
| `jolt_classfile/src/code/mod.rs`                | `jvm/Code.java`, `jvm/Gen.java`, `comp/Resolve.java`, `jvm/PoolConstant.java`                                                                                                                        |
| `jolt_classfile/src/code/assemble.rs`           | `jvm/Code.java`, `jvm/ClassWriter.java`, `jvm/Gen.java`, `jvm/Items.java`                                                                                                                            |
| `jolt_compiler/src/records.rs`                  | `comp/TypeEnter.java`, `comp/Lower.java`, `jvm/Gen.java`, `jvm/ClassWriter.java`                                                                                                                     |
| `jolt_compiler/src/body.rs`                     | `jvm/Gen.java`, `comp/Flow.java`, `comp/Attr.java`, `comp/Lower.java`, `jvm/Code.java`, `comp/TransTypes.java`, `comp/TransPatterns.java`, `comp/Operators.java`, `tree/TreeMaker.java`              |
| `jolt_compiler/src/declarations.rs`             | `comp/TypeEnter.java`, `jvm/ClassWriter.java`, `comp/Lower.java`, `comp/Attr.java`, `jvm/Gen.java`, `comp/MemberEnter.java`, `comp/Check.java`, `jvm/Code.java`, `comp/Flow.java`                    |
| `jolt_compiler/src/anonymous.rs`                | `comp/Check.java`, `comp/Lower.java`, `jvm/Gen.java`, `comp/Flow.java`                                                                                                                               |
| `jolt_compiler/src/control.rs`                  | `jvm/Gen.java`, `comp/Lower.java`, `tree/TreeInfo.java`, `comp/TransTypes.java`, `comp/Flow.java`, `comp/TransPatterns.java`                                                                         |
| `jolt_compiler/src/control/enums.rs`            | `comp/Lower.java`, `comp/TransPatterns.java`                                                                                                                                                         |
| `jolt_compiler/src/enum_mapping.rs`             | `comp/Lower.java`                                                                                                                                                                                    |
| `jolt_compiler/src/enums.rs`                    | `comp/Lower.java`, `comp/TypeEnter.java`, `jvm/ClassWriter.java`                                                                                                                                     |
| `jolt_compiler/src/outer_cache.rs`              | `comp/Lower.java`, `comp/Check.java`                                                                                                                                                                 |
| `jolt_classfile/src/code/frame.rs`              | `jvm/Code.java`                                                                                                                                                                                      |
| `jolt_compiler/src/operators.rs`                | `jvm/Gen.java`, `jvm/Items.java`, `jvm/StringConcat.java`, `comp/Lower.java`, `comp/TransTypes.java`, `code/Types.java`, `comp/Attr.java`, `comp/Operators.java`, `comp/Check.java`                  |
| `jolt_compiler/src/expression.rs`               | `jvm/Gen.java`, `jvm/Items.java`, `comp/Attr.java`, `comp/Check.java`, `comp/Resolve.java`, `comp/TransTypes.java`, `comp/Lower.java`, `comp/Flow.java`, `code/Symbol.java`, `jvm/PoolConstant.java` |
| `jolt_compiler/src/constants.rs`                | `jvm/Gen.java`, `jvm/Items.java`, `comp/Lower.java`, `comp/ConstFold.java`                                                                                                                           |
| `jolt_compiler/src/types.rs`                    | `jvm/Items.java`, `code/Types.java`, `comp/Lower.java`, `jvm/Gen.java`, `tree/TreeMaker.java`                                                                                                        |
| `jolt_compiler/src/expression/arguments.rs`     | `jvm/Gen.java`, `jvm/Items.java`, `comp/Attr.java`, `comp/Check.java`, `comp/TransTypes.java`, `comp/Lower.java`, `comp/Resolve.java`, `comp/DeferredAttr.java`                                      |
| `jolt_compiler/src/inner.rs`                    | `comp/Lower.java`, `jvm/ClassWriter.java`, `jvm/Gen.java`, `comp/Attr.java`, `code/Symbol.java`                                                                                                      |
| `jolt_compiler/src/local.rs`                    | `comp/Lower.java`, `comp/Flow.java`                                                                                                                                                                  |
| `jolt_compiler/src/lambda.rs`                   | `comp/LambdaToMethod.java`, `code/Types.java`, `comp/Check.java`, `comp/TransTypes.java`, `comp/Attr.java`, `comp/Flow.java`, `comp/DeferredAttr.java`, `comp/Resolve.java`                          |
| `jolt_compiler/src/diagnostic.rs`               | `parser/JavacParser.java`, `util/RawDiagnosticFormatter.java`, `comp/Check.java`, `comp/Operators.java`, `comp/Flow.java`, `comp/Resolve.java`, `code/Kinds.java`, `comp/Attr.java`                  |
| `jolt_compiler/src/annotations.rs`              | `comp/Annotate.java`, `comp/Check.java`, `comp/TypeEnter.java`                                                                                                                                       |
| `jolt_compiler/src/lib.rs`                      | `main/JavaCompiler.java`, `comp/Enter.java`, `comp/TypeEnter.java`                                                                                                                                   |
| `jolt_compiler/src/todo.rs`                     | `main/JavaCompiler.java`, `comp/TypeEnter.java`, `comp/Attr.java`, `comp/Flow.java`                                                                                                                  |
| `jolt_compiler/src/diagnostic/log.rs`           | `util/Log.java`, `util/MandatoryWarningHandler.java`, `main/JavaCompiler.java`, `util/RawDiagnosticFormatter.java`, `comp/Flow.java`                                                                 |
| `jolt_compiler/src/diagnostic/parse.rs`         | `parser/JavacParser.java`                                                                                                                                                                            |
| `jolt_compiler/src/diagnostic/cycles.rs`        | `comp/Check.java`                                                                                                                                                                                    |
| `jolt_compiler/src/diagnostic/lint.rs`          | `comp/Check.java`, `code/Lint.java`, `comp/Attr.java`, `code/Symbol.java`, `code/Type.java`, `comp/TypeEnter.java`, `code/Types.java`                                                                |
| `jolt_compiler/src/generics/inference.rs`       | `comp/Attr.java`, `comp/Check.java`, `comp/Infer.java`, `code/Types.java`, `comp/Resolve.java`                                                                                                       |
| `jolt_compiler/src/generics.rs`                 | `comp/Check.java`, `comp/Attr.java`, `code/Types.java`, `code/Type.java`, `comp/Resolve.java`                                                                                                        |
| `jolt_compiler/src/validate.rs`                 | `comp/Check.java`, `comp/Attr.java`, `comp/TransTypes.java`, `jvm/Gen.java`, `code/Types.java`, `comp/Flow.java`, `tree/TreeInfo.java`                                                               |
| `jolt_compiler/src/sealed.rs`                   | `comp/TypeEnter.java`, `comp/Attr.java`                                                                                                                                                              |
| `jolt_compiler/src/symbols.rs`                  | `comp/Check.java`, `comp/TypeEnter.java`, `comp/Attr.java`, `comp/Lower.java`, `comp/Flow.java`, `comp/Resolve.java`, `code/Scope.java`                                                              |
| `jolt_classfile/src/code/annotations.rs`        | `jvm/Code.java`, `jvm/ClassWriter.java`, `jvm/Gen.java`, `comp/Annotate.java`, `code/TypeAnnotations.java`                                                                                           |
| `jolt_compiler/src/annotations/code.rs`         | `code/TypeAnnotations.java`, `jvm/Gen.java`                                                                                                                                                          |
| `jolt_compiler/src/imports.rs`                  | `comp/Resolve.java`, `comp/TypeEnter.java`, `code/Scope.java`                                                                                                                                        |
| `jolt_classfile/src/code/unwind.rs`             | `jvm/Gen.java`, `jvm/Code.java`                                                                                                                                                                      |
| `jolt_compiler/src/control/resources.rs`        | `comp/Lower.java`, `jvm/Gen.java`                                                                                                                                                                    |
| `jolt_classfile/src/code/frame/spill.rs`        | `jvm/Gen.java`                                                                                                                                                                                       |
| `jolt_classfile/src/code/types.rs`              | `jvm/Code.java`                                                                                                                                                                                      |
| `jolt_compiler/src/lambda/reference.rs`         | `comp/LambdaToMethod.java`, `comp/Attr.java`, `comp/TransTypes.java`, `jvm/Gen.java`, `comp/Resolve.java`, `comp/Lower.java`                                                                         |
| `jolt_compiler/src/annotations/signature.rs`    | `comp/Annotate.java`, `code/TypeAnnotations.java`, `comp/TypeEnter.java`                                                                                                                             |
| `jolt_compiler/src/lambda/serialization.rs`     | `comp/LambdaToMethod.java`                                                                                                                                                                           |
| `jolt_compiler/src/capture.rs`                  | `comp/Flow.java`                                                                                                                                                                                     |
| `jolt_compiler/src/diagnostic/symbol.rs`        | `code/Printer.java`, `util/RichDiagnosticFormatter.java`, `code/Kinds.java`, `code/Type.java`                                                                                                        |
| `jolt_compiler/src/lambda/overload.rs`          | `comp/Resolve.java`, `comp/Attr.java`                                                                                                                                                                |
| `jolt_compiler/src/diagnostic/applicability.rs` | `comp/Resolve.java`, `comp/Check.java`, `util/RawDiagnosticFormatter.java`, `util/RichDiagnosticFormatter.java`                                                                                      |
