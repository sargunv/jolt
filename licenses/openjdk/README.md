# OpenJDK compiler sources

`crates/jolt_compiler` is licensed under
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

`crates/jolt_compiler` is a direct 1:1 architectural Rust port of OpenJDK 25
`javac`, using Jolt's borrowed CST parser (`jolt_java_syntax`) as its frontend.
Independent crates, including the formatter, parser, and classpath loader,
retain their own licenses.

| Rust file under `crates/jolt_compiler/src/` | OpenJDK `javac` sources                                                                           |
| ------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| `context.rs`                                | `util/Context.java`                                                                               |
| `driver/java_compiler.rs`                   | `main/JavaCompiler.java`                                                                          |
| `util/convert.rs`                           | `util/Convert.java`                                                                               |
| `util/diagnostic.rs`                        | `util/JCDiagnostic.java`, `util/RawDiagnosticFormatter.java`, `util/RichDiagnosticFormatter.java` |
| `util/log.rs`                               | `util/Log.java`, `util/MandatoryWarningHandler.java`                                              |
| `util/names.rs`                             | `util/Name.java`, `util/Names.java`                                                               |
| `util/position.rs`                          | `util/Position.java`                                                                              |
| `tree/cst_bridge.rs`                        | `parser/JavacParser.java` (bridged from `jolt_java_syntax`)                                       |
| `tree/jctree.rs`                            | `tree/JCTree.java`                                                                                |
| `tree/tree_info.rs`                         | `tree/TreeInfo.java`                                                                              |
| `tree/tree_maker.rs`                        | `tree/TreeMaker.java`                                                                             |
| `code/attribute.rs`                         | `code/Attribute.java`, `code/TypeAnnotationPosition.java`                                         |
| `code/flags.rs`                             | `code/Flags.java`                                                                                 |
| `code/kinds.rs`                             | `code/Kinds.java`                                                                                 |
| `code/lint.rs`                              | `code/Lint.java`                                                                                  |
| `code/scope.rs`                             | `code/Scope.java`                                                                                 |
| `code/symbol.rs`                            | `code/Symbol.java`, `code/SymbolMetadata.java`                                                    |
| `code/symtab.rs`                            | `code/Symtab.java`                                                                                |
| `code/type_rep.rs`                          | `code/Type.java`                                                                                  |
| `code/type_tag.rs`                          | `code/TypeTag.java`                                                                               |
| `code/types.rs`                             | `code/Types.java`                                                                                 |
| `comp/annotate.rs`                          | `comp/Annotate.java`, `code/TypeAnnotations.java`                                                 |
| `comp/attr.rs`                              | `comp/Attr.java`, `comp/AttrContext.java`                                                         |
| `comp/check.rs`                             | `comp/Check.java`                                                                                 |
| `comp/const_fold.rs`                        | `comp/ConstFold.java`                                                                             |
| `comp/deferred_attr.rs`                     | `comp/DeferredAttr.java`, `comp/ArgumentAttr.java`                                                |
| `comp/enter.rs`                             | `comp/Enter.java`                                                                                 |
| `comp/env.rs`                               | `comp/Env.java`, `comp/Todo.java`                                                                 |
| `comp/flow.rs`                              | `comp/Flow.java`, `comp/MatchBindingsComputer.java`                                               |
| `comp/infer.rs`                             | `comp/Infer.java`, `comp/InferenceContext.java`                                                   |
| `comp/lambda_to_method.rs`                  | `comp/LambdaToMethod.java`, `comp/CaptureScanner.java`                                            |
| `comp/lower.rs`                             | `comp/Lower.java`                                                                                 |
| `comp/member_enter.rs`                      | `comp/MemberEnter.java`                                                                           |
| `comp/modules.rs`                           | `comp/Modules.java`                                                                               |
| `comp/operators.rs`                         | `comp/Operators.java`                                                                             |
| `comp/resolve.rs`                           | `comp/Resolve.java`                                                                               |
| `comp/trans_patterns.rs`                    | `comp/TransPatterns.java`                                                                         |
| `comp/trans_types.rs`                       | `comp/TransTypes.java`                                                                            |
| `comp/type_enter.rs`                        | `comp/TypeEnter.java`                                                                             |
| `jvm/bytecodes.rs`                          | `jvm/ByteCodes.java`                                                                              |
| `jvm/class_file.rs`                         | `jvm/ClassFile.java`                                                                              |
| `jvm/class_reader.rs`                       | `jvm/ClassReader.java`, `jvm/ClassFinder.java`                                                    |
| `jvm/class_writer.rs`                       | `jvm/ClassWriter.java`                                                                            |
| `jvm/code.rs`                               | `jvm/Code.java`                                                                                   |
| `jvm/codegen.rs`                            | `jvm/Gen.java`                                                                                    |
| `jvm/items.rs`                              | `jvm/Items.java`                                                                                  |
| `jvm/pool_writer.rs`                        | `jvm/PoolWriter.java`, `jvm/PoolConstant.java`                                                    |
| `jvm/string_concat.rs`                      | `jvm/StringConcat.java`                                                                           |
