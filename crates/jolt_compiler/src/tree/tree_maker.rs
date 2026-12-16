/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 tree/TreeMaker.java.

#![expect(dead_code, reason = "1:1 javac TreeMaker.java factory methods")]

use crate::code::{ConstValue, SymId, TypeId, TypeTag};
use crate::tree::{AssignOp, BinaryOp, PolyKind, TreeArena, TreeId, TreeKind, TreeNode, UnaryOp};
use crate::util::{NOPOS, NameId, Pos};

/// Stateful tree factory matching `com.sun.tools.javac.tree.TreeMaker`.
///
/// Crucially, `pos` is a stateful cursor (`at(pos)`), matching `javac`'s exact
/// line-number propagation on synthetic trees (`Lower`, `TransTypes`, `TransPatterns`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TreeMaker {
    pub(crate) pos: Pos,
}

impl Default for TreeMaker {
    fn default() -> Self {
        Self { pos: NOPOS }
    }
}

impl TreeMaker {
    pub(crate) fn at(&mut self, pos: Pos) -> &mut Self {
        self.pos = pos;
        self
    }

    pub(crate) fn make(&self, trees: &mut TreeArena, kind: TreeKind) -> TreeId {
        trees.alloc(TreeNode::new(self.pos, kind))
    }

    pub(crate) fn make_typed(&self, trees: &mut TreeArena, ty: TypeId, kind: TreeKind) -> TreeId {
        let id = trees.alloc(TreeNode::new(self.pos, kind));
        trees[id].ty = Some(ty);
        id
    }

    pub(crate) fn modifiers(
        &self,
        trees: &mut TreeArena,
        flags: u64,
        annotations: Vec<TreeId>,
    ) -> TreeId {
        self.make(trees, TreeKind::Modifiers { flags, annotations })
    }

    pub(crate) fn ident(&self, trees: &mut TreeArena, name: NameId) -> TreeId {
        self.make(trees, TreeKind::Ident { name, sym: None })
    }

    pub(crate) fn ident_sym(
        &self,
        trees: &mut TreeArena,
        name: NameId,
        sym: SymId,
        ty: TypeId,
    ) -> TreeId {
        self.make_typed(
            trees,
            ty,
            TreeKind::Ident {
                name,
                sym: Some(sym),
            },
        )
    }

    pub(crate) fn select(&self, trees: &mut TreeArena, selected: TreeId, name: NameId) -> TreeId {
        self.make(
            trees,
            TreeKind::Select {
                selected,
                name,
                sym: None,
            },
        )
    }

    pub(crate) fn select_sym(
        &self,
        trees: &mut TreeArena,
        selected: TreeId,
        name: NameId,
        sym: SymId,
        ty: TypeId,
    ) -> TreeId {
        self.make_typed(
            trees,
            ty,
            TreeKind::Select {
                selected,
                name,
                sym: Some(sym),
            },
        )
    }

    pub(crate) fn literal(
        &self,
        trees: &mut TreeArena,
        typetag: TypeTag,
        value: Option<ConstValue>,
        ty: Option<TypeId>,
    ) -> TreeId {
        let id = self.make(trees, TreeKind::Literal { typetag, value });
        trees[id].ty = ty;
        id
    }

    pub(crate) fn block(&self, trees: &mut TreeArena, flags: u64, stats: Vec<TreeId>) -> TreeId {
        self.make(
            trees,
            TreeKind::Block {
                flags,
                stats,
                endpos: NOPOS,
            },
        )
    }

    pub(crate) fn exec(&self, trees: &mut TreeArena, expr: TreeId) -> TreeId {
        self.make(trees, TreeKind::Exec { expr })
    }

    pub(crate) fn return_(&self, trees: &mut TreeArena, expr: Option<TreeId>) -> TreeId {
        self.make(trees, TreeKind::Return { expr })
    }

    pub(crate) fn apply(
        &self,
        trees: &mut TreeArena,
        typeargs: Vec<TreeId>,
        meth: TreeId,
        args: Vec<TreeId>,
    ) -> TreeId {
        self.make(
            trees,
            TreeKind::Apply {
                typeargs,
                meth,
                args,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        )
    }

    pub(crate) fn assign(&self, trees: &mut TreeArena, lhs: TreeId, rhs: TreeId) -> TreeId {
        self.make(trees, TreeKind::Assign { lhs, rhs })
    }

    pub(crate) fn assign_op(
        &self,
        trees: &mut TreeArena,
        op: AssignOp,
        lhs: TreeId,
        rhs: TreeId,
    ) -> TreeId {
        self.make(
            trees,
            TreeKind::AssignOp {
                op,
                lhs,
                rhs,
                operator: None,
            },
        )
    }

    pub(crate) fn unary(&self, trees: &mut TreeArena, op: UnaryOp, arg: TreeId) -> TreeId {
        self.make(
            trees,
            TreeKind::Unary {
                op,
                arg,
                operator: None,
            },
        )
    }

    pub(crate) fn binary(
        &self,
        trees: &mut TreeArena,
        op: BinaryOp,
        lhs: TreeId,
        rhs: TreeId,
    ) -> TreeId {
        self.make(
            trees,
            TreeKind::Binary {
                op,
                lhs,
                rhs,
                operator: None,
            },
        )
    }

    pub(crate) fn type_cast(&self, trees: &mut TreeArena, clazz: TreeId, expr: TreeId) -> TreeId {
        self.make(trees, TreeKind::TypeCast { clazz, expr })
    }

    pub(crate) fn let_expr(
        &self,
        trees: &mut TreeArena,
        defs: Vec<TreeId>,
        expr: TreeId,
    ) -> TreeId {
        self.make(trees, TreeKind::LetExpr { defs, expr })
    }
}
