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
// Rust port of OpenJDK javac 25.0.3 com.sun.tools.javac.tree.

#![expect(unused_imports, reason = "re-exports used across compiler passes as they are ported")]

pub(crate) mod cst_bridge;
pub(crate) mod jctree;
pub(crate) mod tree_info;
pub(crate) mod tree_maker;

pub(crate) use jctree::{
    AssignOp, BinaryOp, CaseKind, LambdaParamKind, OverloadKind, PolyKind, RefMode, ReferenceKind,
    TreeArena, TreeId, TreeKind, TreeNode, UnaryOp,
};
pub(crate) use tree_maker::TreeMaker;
