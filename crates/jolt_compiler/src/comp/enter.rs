//! Rust port of OpenJDK javac 25.0.3 `comp/Enter.java`.
use crate::context::CompilerContext;
use crate::tree::TreeId;

pub(crate) fn complete(_ctx: &mut CompilerContext<'_>, _roots: &[TreeId]) {}
