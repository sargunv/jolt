//! Rust port of OpenJDK javac 25.0.3 `comp/Lower.java`.
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::tree::TreeId;

pub(crate) fn translate_toplevel_class(_ctx: &mut CompilerContext<'_>, tree: TreeId, _env: EnvId) -> Vec<TreeId> {
    vec![tree]
}
