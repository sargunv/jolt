//! Rust port of OpenJDK javac 25.0.3 `jvm/ClassReader.java`.
use crate::code::SymId;
use crate::context::CompilerContext;

pub(crate) fn complete_symbol(_ctx: &mut CompilerContext<'_>, _sym: SymId) {}
