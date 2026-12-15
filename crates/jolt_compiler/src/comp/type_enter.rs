//! Rust port of OpenJDK javac 25.0.3 `comp/TypeEnter.java`.
use crate::code::SymId;
use crate::context::CompilerContext;

pub(crate) fn complete_class(_ctx: &mut CompilerContext<'_>, _sym: SymId) {}
