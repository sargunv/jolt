//! Rust port of OpenJDK javac 25.0.3 `comp/Modules.java`.
use crate::code::SymId;
use crate::context::CompilerContext;
use crate::tree::TreeId;

pub(crate) fn init_modules(_ctx: &mut CompilerContext<'_>, _roots: &[TreeId]) {}
pub(crate) fn complete_module(_ctx: &mut CompilerContext<'_>, _sym: SymId) {}
