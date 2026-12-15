//! Rust port of OpenJDK javac 25.0.3 `jvm/ClassWriter.java`.
use crate::context::CompilerContext;
use crate::tree::TreeId;

pub(crate) fn write_class(_ctx: &mut CompilerContext<'_>, _cdef: TreeId) {}
