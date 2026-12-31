# Compiling Java

The native CLI includes an experimental compiler for Java 25. It reads source
files directly and writes JVM class files. Set `JAVA_HOME` to a JDK 25
installation or pass its path with `--java-home`. The compiler reads the JDK's
platform classes without starting a JVM. Formatting and the dprint plugin
require no JDK.

## Compile and run a program

From a copy of the Jolt repository, compile the calculator example and run it
with Java 25. The program prints `42` and `0` on separate lines.

```sh
jolt compile -d out tools/compiler/demo/Expr.java tools/compiler/demo/Client.java
java -cp out Client
```

`-d` selects the output directory. Jolt creates package directories under it.
The default is the working directory. Use an empty output directory for a clean
build. Jolt overwrites the class files it generates and leaves unrelated files
in place. It can write classes for valid declarations before reporting an error
in another declaration.

## Supply sources and dependencies

Pass all the source files you want to compile together. For a long command, use
`--source-list sources.txt`. The UTF-8 file contains one path per line, without
quotes. Relative paths start at the working directory. Jolt appends these paths
to the files on the command line.

To compile the example in two steps, put the first step's output on the class
path for the second step.

```sh
jolt compile -d out tools/compiler/demo/Expr.java
jolt compile --classpath out -d out tools/compiler/demo/Client.java
```

`--classpath` accepts directories and JARs and defaults to the working
directory. Use `--module-path` for modular archives, exploded modules or
directories of modules. Separate entries with `:` on Linux and macOS or `;` on
Windows.

## Diagnostics and limits

Jolt writes diagnostics to standard error. Use `--draw-diagnostics` to print
javac diagnostic keys and counts. Exit code 0 means compilation succeeded, 1
means the compiler reported errors and 2 indicates an invocation or I/O error.

The compiler targets Java 25 class files (major version 69). It does not run
annotation processors or offer javac's release selection and preview flags. Some
programs still differ from javac in acceptance, diagnostics or emitted metadata.

Jolt rejects an unlabeled `break` that exits a switch expression to reach an
enclosing switch statement.
[JLS §14.15](https://docs.oracle.com/javase/specs/jls/se25/html/jls-14.html#jls-14.15)
forbids this jump. javac 25.0.3 accepts it.

A generic member can repeat the same type argument many times. Jolt limits the
expanded field type or method parameter and result types to 1,024 type
occurrences, counting each array dimension separately. Larger expansions produce
a `jolt.unsupported` diagnostic.

Check your build and tests with the JDK compiler before relying on the output.
See [compiler verification](/maintainers/testing#java-compiler) for how to
compare the two compilers.
