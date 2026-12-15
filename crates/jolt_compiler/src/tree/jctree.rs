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
// Rust port of OpenJDK javac 25.0.3 tree/JCTree.java.

#![expect(dead_code, reason = "complete 1:1 javac JCTree.java arena representation")]

use std::fmt;
use std::ops::{Index, IndexMut};

use hashbrown::{HashMap, HashSet};

use crate::code::{BoundKind, ConstValue, ScopeId, SymId, TypeId, TypeTag};
use crate::util::{NameId, NOPOS, Pos};

/// Handle into `TreeArena` (1:1 with a `com.sun.tools.javac.tree.JCTree` reference).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) struct TreeId(pub(crate) u32);

impl fmt::Debug for TreeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TreeId({})", self.0)
    }
}

/// Unary operator tags (`JCTree.Tag` unary subset).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum UnaryOp {
    Pos,
    Neg,
    Not,
    Compl,
    PreInc,
    PreDec,
    PostInc,
    PostDec,
    /// Internal synthetic null-check (`Tag.NULLCHK`).
    NullChk,
}

/// Binary operator tags (`JCTree.Tag` binary subset).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BinaryOp {
    Or,
    And,
    BitOr,
    BitXor,
    BitAnd,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    Sl,
    Sr,
    Usr,
    Plus,
    Minus,
    Mul,
    Div,
    Mod,
}

/// Compound assignment operator tags (`JCTree.Tag` `*_ASG` subset).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum AssignOp {
    BitOrAsg,
    BitXorAsg,
    BitAndAsg,
    SlAsg,
    SrAsg,
    UsrAsg,
    PlusAsg,
    MinusAsg,
    MulAsg,
    DivAsg,
    ModAsg,
}

impl AssignOp {
    pub(crate) fn no_assign_op(self) -> BinaryOp {
        match self {
            Self::BitOrAsg => BinaryOp::BitOr,
            Self::BitXorAsg => BinaryOp::BitXor,
            Self::BitAndAsg => BinaryOp::BitAnd,
            Self::SlAsg => BinaryOp::Sl,
            Self::SrAsg => BinaryOp::Sr,
            Self::UsrAsg => BinaryOp::Usr,
            Self::PlusAsg => BinaryOp::Plus,
            Self::MinusAsg => BinaryOp::Minus,
            Self::MulAsg => BinaryOp::Mul,
            Self::DivAsg => BinaryOp::Div,
            Self::ModAsg => BinaryOp::Mod,
        }
    }
}

/// Case kind (`CaseTree.CaseKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaseKind {
    Statement,
    Rule,
}

/// Lambda parameter kind (`JCLambda.ParameterKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LambdaParamKind {
    Implicit,
    Explicit,
}

/// Member reference mode (`MemberReferenceTree.ReferenceMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefMode {
    Invoke,
    New,
}

/// Member reference overload kind (`JCMemberReference.OverloadKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverloadKind {
    Overloaded,
    Unoverloaded,
    Error,
}

/// Member reference kind (`JCMemberReference.ReferenceKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReferenceKind {
    Super,
    Unbound,
    Static,
    Bound,
    ImplicitInner,
    Toplevel,
    ArrayCtor,
}

/// Single AST node stored in `TreeArena` (`com.sun.tools.javac.tree.JCTree`).
#[derive(Debug, Clone)]
pub(crate) struct TreeNode {
    pub(crate) pos: Pos,
    pub(crate) end_pos: Pos,
    pub(crate) ty: Option<TypeId>,
    pub(crate) kind: TreeKind,
}

impl TreeNode {
    pub(crate) fn new(pos: Pos, kind: TreeKind) -> Self {
        Self {
            pos,
            end_pos: NOPOS,
            ty: None,
            kind,
        }
    }
}

/// Complete 1:1 Rust enum of all `com.sun.tools.javac.tree.JCTree` concrete subclasses.
#[derive(Debug, Clone)]
pub(crate) enum TreeKind {
    /// `JCCompilationUnit`
    CompilationUnit {
        source_index: usize,
        defs: Vec<TreeId>,
        packge: Option<SymId>,
        named_import_scope: Option<ScopeId>,
        star_import_scope: Option<ScopeId>,
        modle: Option<SymId>,
        toplevel_scope: Option<ScopeId>,
    },
    /// `JCPackageDecl`
    PackageDecl {
        annotations: Vec<TreeId>,
        pid: TreeId,
        packge: Option<SymId>,
    },
    /// `JCImport`
    Import {
        qualid: TreeId,
        static_import: bool,
        is_module: bool,
    },
    /// `JCModifiers`
    Modifiers {
        flags: u64,
        annotations: Vec<TreeId>,
    },
    /// `JCClassDecl`
    ClassDecl {
        mods: TreeId,
        name: NameId,
        typarams: Vec<TreeId>,
        extending: Option<TreeId>,
        implementing: Vec<TreeId>,
        permitting: Vec<TreeId>,
        defs: Vec<TreeId>,
        sym: Option<SymId>,
    },
    /// `JCMethodDecl`
    MethodDecl {
        mods: TreeId,
        name: NameId,
        restype: Option<TreeId>,
        typarams: Vec<TreeId>,
        recvparam: Option<TreeId>,
        params: Vec<TreeId>,
        thrown: Vec<TreeId>,
        body: Option<TreeId>,
        default_value: Option<TreeId>,
        sym: Option<SymId>,
    },
    /// `JCVariableDecl`
    VarDecl {
        mods: TreeId,
        name: NameId,
        nameexpr: Option<TreeId>,
        vartype: Option<TreeId>,
        init: Option<TreeId>,
        sym: Option<SymId>,
    },
    /// `JCSkip` (`;`)
    Skip,
    /// `JCBlock`
    Block {
        flags: u64,
        stats: Vec<TreeId>,
        endpos: Pos,
    },
    /// `JCDoWhileLoop`
    DoWhileLoop {
        body: TreeId,
        cond: TreeId,
    },
    /// `JCWhileLoop`
    WhileLoop {
        cond: TreeId,
        body: TreeId,
    },
    /// `JCForLoop`
    ForLoop {
        init: Vec<TreeId>,
        cond: Option<TreeId>,
        step: Vec<TreeId>,
        body: TreeId,
    },
    /// `JCEnhancedForLoop`
    EnhancedForLoop {
        var: TreeId,
        expr: TreeId,
        body: TreeId,
    },
    /// `JCLabeledStatement`
    LabeledStatement {
        label: NameId,
        body: TreeId,
    },
    /// `JCSwitch`
    Switch {
        selector: TreeId,
        cases: Vec<TreeId>,
        has_total_pattern: bool,
        pattern_switch: bool,
    },
    /// `JCSwitchExpression`
    SwitchExpression {
        selector: TreeId,
        cases: Vec<TreeId>,
        has_total_pattern: bool,
        pattern_switch: bool,
        poly_kind: PolyKind,
    },
    /// `JCCase`
    Case {
        case_kind: CaseKind,
        labels: Vec<TreeId>,
        guard: Option<TreeId>,
        stats: Vec<TreeId>,
        completes_normally: bool,
    },
    /// `JCDefaultCaseLabel`
    DefaultCaseLabel,
    /// `JCConstantCaseLabel`
    ConstantCaseLabel {
        expr: TreeId,
    },
    /// `JCPatternCaseLabel`
    PatternCaseLabel {
        pat: TreeId,
    },
    /// `JCSynchronized`
    Synchronized {
        lock: TreeId,
        body: TreeId,
    },
    /// `JCTry`
    Try {
        resources: Vec<TreeId>,
        body: TreeId,
        catchers: Vec<TreeId>,
        finalizer: Option<TreeId>,
        finally_can_complete_normally: bool,
    },
    /// `JCCatch`
    Catch {
        param: TreeId,
        body: TreeId,
    },
    /// `JCConditional`
    Conditional {
        cond: TreeId,
        truepart: TreeId,
        falsepart: TreeId,
        poly_kind: PolyKind,
    },
    /// `JCIf`
    If {
        cond: TreeId,
        thenpart: TreeId,
        elsepart: Option<TreeId>,
    },
    /// `JCExpressionStatement`
    Exec {
        expr: TreeId,
    },
    /// `JCBreak`
    Break {
        label: Option<NameId>,
        target: Option<TreeId>,
    },
    /// `JCYield`
    Yield {
        value: TreeId,
        target: Option<TreeId>,
    },
    /// `JCContinue`
    Continue {
        label: Option<NameId>,
        target: Option<TreeId>,
    },
    /// `JCReturn`
    Return {
        expr: Option<TreeId>,
    },
    /// `JCThrow`
    Throw {
        expr: TreeId,
    },
    /// `JCAssert`
    Assert {
        cond: TreeId,
        detail: Option<TreeId>,
    },
    /// `JCMethodInvocation`
    Apply {
        typeargs: Vec<TreeId>,
        meth: TreeId,
        args: Vec<TreeId>,
        varargs_element: Option<TypeId>,
        poly_kind: PolyKind,
    },
    /// `JCNewClass`
    NewClass {
        encl: Option<TreeId>,
        typeargs: Vec<TreeId>,
        clazz: TreeId,
        args: Vec<TreeId>,
        def: Option<TreeId>,
        constructor: Option<SymId>,
        varargs_element: Option<TypeId>,
        constructor_type: Option<TypeId>,
        poly_kind: PolyKind,
    },
    /// `JCNewArray`
    NewArray {
        elemtype: Option<TreeId>,
        dims: Vec<TreeId>,
        annotations: Vec<TreeId>,
        dim_annotations: Vec<Vec<TreeId>>,
        elems: Option<Vec<TreeId>>,
    },
    /// `JCLambda`
    Lambda {
        params: Vec<TreeId>,
        body: TreeId,
        param_kind: LambdaParamKind,
        can_complete_normally: bool,
        targets: Vec<TypeId>,
        poly_kind: PolyKind,
    },
    /// `JCParens`
    Parens {
        expr: TreeId,
    },
    /// `JCAssign`
    Assign {
        lhs: TreeId,
        rhs: TreeId,
    },
    /// `JCAssignOp`
    AssignOp {
        op: AssignOp,
        lhs: TreeId,
        rhs: TreeId,
        operator: Option<SymId>,
    },
    /// `JCUnary`
    Unary {
        op: UnaryOp,
        arg: TreeId,
        operator: Option<SymId>,
    },
    /// `JCBinary`
    Binary {
        op: BinaryOp,
        lhs: TreeId,
        rhs: TreeId,
        operator: Option<SymId>,
    },
    /// `JCTypeCast`
    TypeCast {
        clazz: TreeId,
        expr: TreeId,
    },
    /// `JCInstanceOf`
    InstanceOf {
        expr: TreeId,
        pattern: TreeId,
    },
    /// `JCAnyPattern` (`_`)
    AnyPattern,
    /// `JCBindingPattern`
    BindingPattern {
        var: TreeId,
    },
    /// `JCRecordPattern`
    RecordPattern {
        deconstructor: TreeId,
        nested: Vec<TreeId>,
        record: Option<SymId>,
        full_component_types: Vec<TypeId>,
    },
    /// `JCArrayAccess`
    Indexed {
        indexed: TreeId,
        index: TreeId,
    },
    /// `JCFieldAccess`
    Select {
        selected: TreeId,
        name: NameId,
        sym: Option<SymId>,
    },
    /// `JCMemberReference`
    MemberReference {
        mode: RefMode,
        name: NameId,
        expr: TreeId,
        typeargs: Option<Vec<TreeId>>,
        sym: Option<SymId>,
        varargs_element: Option<TypeId>,
        kind: Option<ReferenceKind>,
        overload_kind: Option<OverloadKind>,
        referent_type: Option<TypeId>,
        targets: Vec<TypeId>,
        poly_kind: PolyKind,
    },
    /// `JCIdent`
    Ident {
        name: NameId,
        sym: Option<SymId>,
    },
    /// `JCLiteral`
    Literal {
        typetag: TypeTag,
        value: Option<ConstValue>,
    },
    /// `JCPrimitiveTypeTree`
    TypeIdent {
        typetag: TypeTag,
    },
    /// `JCArrayTypeTree`
    TypeArray {
        elemtype: TreeId,
    },
    /// `JCTypeApply`
    TypeApply {
        clazz: TreeId,
        arguments: Vec<TreeId>,
    },
    /// `JCTypeUnion`
    TypeUnion {
        alternatives: Vec<TreeId>,
    },
    /// `JCTypeIntersection`
    TypeIntersection {
        bounds: Vec<TreeId>,
    },
    /// `JCTypeParameter`
    TypeParameter {
        name: NameId,
        bounds: Vec<TreeId>,
        annotations: Vec<TreeId>,
    },
    /// `JCWildcard`
    Wildcard {
        kind: BoundKind,
        inner: Option<TreeId>,
    },
    /// `JCAnnotation` (declaration or type annotation)
    Annotation {
        annotation_type: TreeId,
        args: Vec<TreeId>,
        is_type_annotation: bool,
    },
    /// `JCAnnotatedType`
    AnnotatedType {
        annotations: Vec<TreeId>,
        underlying_type: TreeId,
    },
    /// `JCModuleDecl`
    ModuleDecl {
        mods: TreeId,
        is_open: bool,
        qualid: TreeId,
        directives: Vec<TreeId>,
        sym: Option<SymId>,
    },
    /// `JCExports`
    Exports {
        qualid: TreeId,
        module_names: Option<Vec<TreeId>>,
    },
    /// `JCOpens`
    Opens {
        qualid: TreeId,
        module_names: Option<Vec<TreeId>>,
    },
    /// `JCProvides`
    Provides {
        service_name: TreeId,
        impl_names: Vec<TreeId>,
    },
    /// `JCRequires`
    Requires {
        is_transitive: bool,
        is_static_phase: bool,
        module_name: TreeId,
    },
    /// `JCUses`
    Uses {
        qualid: TreeId,
    },
    /// `LetExpr` (synthetic expression with statement prologue, used by `Lower`/`TransPatterns`)
    LetExpr {
        defs: Vec<TreeId>,
        expr: TreeId,
    },
    /// `JCErroneous`
    Erroneous {
        errs: Vec<TreeId>,
    },
}

/// `JCPolyExpression.PolyKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PolyKind {
    #[default]
    Standalone,
    Poly,
}

/// Shared `MatchException` handler attached to an enclosing `Block`
/// (`JCTree.JCBlock.PatternMatchingCatch`).
#[derive(Debug, Clone)]
pub(crate) struct PatternMatchingCatch {
    /// Synthetic `TreeKind::Catch` node (`catch (Throwable t) { throw new MatchException(t.toString(), t); }`).
    pub(crate) handler: TreeId,
    /// Record component accessor `TreeKind::Apply` nodes whose invocation PCs are covered by `handler`.
    pub(crate) calls_to_handle: Vec<TreeId>,
}

/// Flat arena storing all `TreeNode`s (`Vec<TreeNode>` indexed by `TreeId`).
#[derive(Debug, Default)]
pub(crate) struct TreeArena {
    items: Vec<TreeNode>,
    /// Tracks the shared root `TreeMaker.pos` mutated by `Attr.makeNullCheck` (`UnaryOp::NullChk`)
    /// and `Gen.normalizeDefs` (`Position.FIRSTPOS` = `0` initially).
    pub(crate) root_make_pos: Pos,
    /// Side-table mapping enclosing `Block` `TreeId`s to their `PatternMatchingCatch`.
    pub(crate) pattern_matching_catches: HashMap<TreeId, PatternMatchingCatch>,
    /// `LetExpr` nodes with `needsCond == false` (e.g. `Lower.visitTypeTest` primitive exactness checks),
    /// so `Gen.genCond` evaluates them as expressions via `genExpr(...).mkCond()`.
    pub(crate) non_cond_let_exprs: HashSet<TreeId>,
}

impl TreeArena {
    pub(crate) fn alloc(&mut self, node: TreeNode) -> TreeId {
        if matches!(
            node.kind,
            TreeKind::Unary {
                op: UnaryOp::NullChk,
                ..
            }
        ) && node.pos != NOPOS
        {
            self.root_make_pos = node.pos;
        }
        let id = TreeId(u32::try_from(self.items.len()).expect("tree arena overflow"));
        self.items.push(node);
        id
    }

    pub(crate) fn alloc_with_end(&mut self, pos: Pos, end_pos: Pos, kind: TreeKind) -> TreeId {
        self.alloc(TreeNode {
            pos,
            end_pos,
            ty: None,
            kind,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }
}

impl Index<TreeId> for TreeArena {
    type Output = TreeNode;

    fn index(&self, id: TreeId) -> &Self::Output {
        &self.items[id.0 as usize]
    }
}

impl IndexMut<TreeId> for TreeArena {
    fn index_mut(&mut self, id: TreeId) -> &mut Self::Output {
        &mut self.items[id.0 as usize]
    }
}
