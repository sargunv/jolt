# OpenJDK compiler sources

The [compiler package](../../compiler/) and the class path reader’s
[module lookup](../../classpath/modules.blood) and
[annotation reader](../../classpath/annotations.blood) contain Blood ports of
OpenJDK javac code licensed under
[GPL version 2 only with the Classpath exception](LICENSE). Jolt extends the
exception to its modifications. The independent parser, formatter, CLI and other
class path code retain their own licenses. [NOTICES](NOTICES) preserves upstream
notices. [Additional license information](ADDITIONAL_LICENSE_INFO) and the
[assembly exception](ASSEMBLY_EXCEPTION) accompany the JDK.

The source reference is Azul Zulu 25.34+17-CA, OpenJDK 25.0.3+9-LTS, revision
`.:git:a6c8c3aa940a`. It is available in `lib/src.zip` under the directory
printed by `mise where java`. Source paths in Blood file headers are relative to
`jdk.compiler/com/sun/tools/javac/` in that archive. The parity harness checks
the compiler entries against the SHA-256 in `tools/compiler/parity.py`. The
OpenJDK test corpus has a separate revision.
