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
// Rust port of OpenJDK javac 25.0.3 tree/TreeInfo.java.

#![expect(dead_code, reason = "1:1 javac TreeInfo.java utility functions")]

use crate::code::SymId;
use crate::tree::{TreeArena, TreeId, TreeKind};
use crate::util::{NameId, Names, Pos};

/// Strip surrounding `Parens` (`TreeInfo.skipParens`).
pub(crate) fn skip_parens(trees: &TreeArena, mut tree: TreeId) -> TreeId {
    while let TreeKind::Parens { expr } = trees[tree].kind {
        tree = expr;
    }
    tree
}

/// Extract symbol referenced by an identifier, field select, or type apply (`TreeInfo.symbol`).
pub(crate) fn symbol(trees: &TreeArena, mut tree: TreeId) -> Option<SymId> {
    loop {
        match trees[tree].kind {
            TreeKind::Ident { sym, .. } | TreeKind::Select { sym, .. } => return sym,
            TreeKind::TypeApply { clazz, .. } => tree = clazz,
            TreeKind::AnnotatedType {
                underlying_type, ..
            } => tree = underlying_type,
            TreeKind::Parens { expr } => tree = expr,
            _ => return None,
        }
    }
}

/// Extract symbol declared or referenced by a tree (`TreeInfo.symbolFor`).
pub(crate) fn symbol_for(trees: &TreeArena, tree: TreeId) -> Option<SymId> {
    match trees[tree].kind {
        TreeKind::ClassDecl { sym, .. }
        | TreeKind::MethodDecl { sym, .. }
        | TreeKind::VarDecl { sym, .. }
        | TreeKind::Ident { sym, .. }
        | TreeKind::Select { sym, .. }
        | TreeKind::MemberReference { sym, .. }
        | TreeKind::ModuleDecl { sym, .. } => sym,
        TreeKind::NewClass { constructor, .. } => constructor,
        TreeKind::Apply { meth, .. } => symbol_for(trees, meth),
        TreeKind::PackageDecl { packge, .. } => packge,
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => symbol_for(trees, underlying_type),
        TreeKind::TypeApply { clazz, .. } => symbol_for(trees, clazz),
        TreeKind::Parens { expr } => symbol_for(trees, expr),
        _ => None,
    }
}

/// Check if a method declaration is a constructor (`TreeInfo.isConstructor`).
pub(crate) fn is_constructor(trees: &TreeArena, tree: TreeId, names: &Names) -> bool {
    matches!(trees[tree].kind, TreeKind::MethodDecl { name, .. } if name == names.init)
}

/// Check if a statement is a `this(...)` or `super(...)` constructor invocation (`TreeInfo.isConstructorCall`).
pub(crate) fn is_constructor_call(trees: &TreeArena, tree: TreeId, names: &Names) -> bool {
    let name = first_constructor_call_name(trees, tree);
    name == Some(names._this) || name == Some(names._super)
}

pub(crate) fn is_self_call(trees: &TreeArena, tree: TreeId, names: &Names) -> bool {
    first_constructor_call_name(trees, tree) == Some(names._this)
}

pub(crate) fn is_super_call(trees: &TreeArena, tree: TreeId, names: &Names) -> bool {
    first_constructor_call_name(trees, tree) == Some(names._super)
}

fn first_constructor_call_name(trees: &TreeArena, tree: TreeId) -> Option<NameId> {
    let TreeKind::Exec { expr } = trees[tree].kind else {
        return None;
    };
    let TreeKind::Apply { meth, .. } = trees[expr].kind else {
        return None;
    };
    match trees[meth].kind {
        TreeKind::Ident { name, .. } | TreeKind::Select { name, .. } => Some(name),
        _ => None,
    }
}

/// Reconstruct dotted qualified name from `Ident` / `Select` chain (`TreeInfo.fullName`).
pub(crate) fn full_name(trees: &TreeArena, tree: TreeId, names: &mut Names) -> NameId {
    match trees[tree].kind {
        TreeKind::Ident { name, .. } => name,
        TreeKind::Select { selected, name, .. } => {
            let prefix = full_name(trees, selected, names);
            names.append_sep(prefix, '.', name)
        }
        _ => names.empty,
    }
}

/// Preferred diagnostic/bytecode position (`TreeInfo.getStartPos` / `tree.pos`).
pub(crate) fn start_pos(trees: &TreeArena, tree: TreeId) -> Pos {
    trees[tree].pos
}

/// Check if a class/method/var declaration has a given flag.
pub(crate) fn flags(trees: &TreeArena, tree: TreeId) -> u64 {
    match trees[tree].kind {
        TreeKind::ClassDecl { mods, .. }
        | TreeKind::MethodDecl { mods, .. }
        | TreeKind::VarDecl { mods, .. }
        | TreeKind::ModuleDecl { mods, .. } => match trees[mods].kind {
            TreeKind::Modifiers { flags, .. } => flags,
            _ => 0,
        },
        TreeKind::Modifiers { flags, .. } | TreeKind::Block { flags, .. } => flags,
        _ => 0,
    }
}
