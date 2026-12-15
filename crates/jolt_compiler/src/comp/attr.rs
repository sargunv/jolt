//! Rust port of OpenJDK javac 25.0.3 `comp/Attr.java`.
use crate::comp::env::EnvId;
use crate::context::CompilerContext;

pub(crate) fn attrib(_ctx: &mut CompilerContext<'_>, _env: EnvId) {}
