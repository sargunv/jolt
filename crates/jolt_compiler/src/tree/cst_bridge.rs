//! Bridge from Jolt's borrowed CST (`jolt_java_syntax`) to arena `JCTree`.
use crate::context::CompilerContext;
use crate::tree::{TreeId, TreeKind, TreeNode};
use crate::util::NOPOS;

pub(crate) fn parse_unit(ctx: &mut CompilerContext<'_>, source_index: usize, _text: &str) -> TreeId {
    ctx.trees.alloc(TreeNode::new(
        NOPOS,
        TreeKind::CompilationUnit {
            source_index,
            defs: Vec::new(),
            packge: None,
            named_import_scope: None,
            star_import_scope: None,
            modle: None,
            toplevel_scope: None,
        },
    ))
}
