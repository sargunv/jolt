//! Rust port of OpenJDK javac 25.0.3 `jvm/Gen.java`.
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::tree::TreeId;

pub(crate) fn gen_class(_ctx: &mut CompilerContext<'_>, _env: EnvId, _cdef: TreeId) -> bool {
    false
}
