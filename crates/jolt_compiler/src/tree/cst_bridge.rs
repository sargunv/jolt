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
//! Bridge from Jolt's borrowed CST (`jolt_java_syntax`) into the 1:1 OpenJDK 25
//! `JCTree` arena (`crate::tree::jctree`), matching `parser/JavacParser.java`.

use jolt_java_syntax::{
    self as cst, JavaSyntaxKind as K, has_deprecated_tag, is_identifier, lexical_text,
    literal_utf16, parse_for_compiler,
};
use jolt_syntax::{AstNode, ListElement, SyntaxNode, SyntaxToken, TextSize};

use crate::code::{BoundKind, ConstValue, TypeTag, flags};
use crate::context::CompilerContext;
use crate::tree::{
    AssignOp, BinaryOp, CaseKind, LambdaParamKind, PolyKind, RefMode, TreeId, TreeKind, TreeNode,
    UnaryOp,
};
use crate::util::{NOPOS, NameId, Pos};

/// Parse a Java source file via `jolt_java_syntax::parse_for_compiler` and lower
/// the CST into `ctx.trees` as a `TreeKind::CompilationUnit`.
pub(crate) fn parse_unit(ctx: &mut CompilerContext<'_>, source_index: usize, text: &str) -> TreeId {
    let parsed = parse_for_compiler(text);
    let root_syn = parsed.syntax();
    let diag_start = ctx.log.diagnostics.messages.len();
    for diag in parsed.diagnostics() {
        let (pos, key, args, message) = map_syntax_diagnostic(root_syn, diag);
        ctx.log.error(pos, key, args, message);
    }
    let after_cst = ctx.log.diagnostics.messages.len();

    let root = parsed.root();
    let mut bridge = CstBridge {
        ctx,
        source_index,
        lambda_depth: 0,
        type_decl_depth: 0,
        local_type_depth: 0,
        expr_depth: 0,
        array_creation_depth: 0,
    };
    let unit = bridge.convert_compilation_unit(root);
    if ctx.log.diagnostics.messages.len() > after_cst && after_cst > diag_start {
        ctx.log.diagnostics.messages[diag_start..].sort_by_key(|d| (d.line, d.column));
    }
    unit
}

/// Find the end offset of the last non-trivia token strictly preceding `offset`,
/// matching OpenJDK `JavacParser.accept`'s `S.prevToken().endPos`.
fn prev_token_end_pos(root: SyntaxNode<'_>, offset: TextSize) -> Pos {
    let mut last_end = None;
    for tok in root.tokens() {
        let range = tok.text_range();
        if range.start() >= offset {
            break;
        }
        last_end = Some(range.end());
    }
    to_pos(last_end.unwrap_or(offset))
}

/// Check whether a declaration's first token has a Javadoc (`/** ... */`) or Markdown
/// (`/// ...`) doc comment containing an `@deprecated` block tag.
fn decl_has_deprecated_tag(first: SyntaxToken<'_>) -> bool {
    if has_deprecated_tag(first) {
        return true;
    }
    const SPACE: [char; 3] = [' ', '\t', '\x0c'];
    first
        .prev()
        .into_iter()
        .flat_map(SyntaxToken::trailing)
        .chain(first.leading())
        .any(|piece| {
            piece.kind == jolt_syntax::TriviaKind::DocComment
                && piece.text.strip_prefix("///").is_some_and(|rest| {
                    rest.trim_start_matches(SPACE)
                        .strip_prefix("@deprecated")
                        .is_some_and(|after| {
                            after.is_empty()
                                || after.starts_with(SPACE)
                                || after.starts_with(['\r', '\n'])
                        })
                })
        })
}

/// Map `jolt_java_syntax` parser/lexer diagnostics to OpenJDK 25 `javac` diagnostic
/// keys, raw arguments, and positions (`JavacParser.accept` / `JavacParser.illegal`).
fn map_syntax_diagnostic(
    root: SyntaxNode<'_>,
    diag: &jolt_syntax::Diagnostic,
) -> (Pos, &'static str, Vec<String>, String) {
    let start = diag.range.start();
    let pos = to_pos(start);
    let msg = diag.message.as_str();

    match diag.code {
        "java.parse.expected_syntax" => {
            if msg == "expected expression" || msg == "expected assignment left-hand side" {
                return (
                    pos,
                    "compiler.err.illegal.start.of.expr",
                    Vec::new(),
                    "illegal start of expression".to_owned(),
                );
            }
            if msg == "expected statement" {
                return (
                    pos,
                    "compiler.err.illegal.start.of.stmt",
                    Vec::new(),
                    "illegal start of statement".to_owned(),
                );
            }
            if matches!(
                msg,
                "expected type"
                    | "expected reference type"
                    | "expected class or interface type"
                    | "expected array element type"
                    | "expected class type in object creation"
            ) {
                return (
                    pos,
                    "compiler.err.illegal.start.of.type",
                    Vec::new(),
                    "illegal start of type".to_owned(),
                );
            }
            if let Some(rest) = msg.strip_prefix("expected `")
                && let Some(end_tick) = rest.find('`')
            {
                let tok = &rest[..end_tick];
                let raw_tok = format!("'{tok}'");
                let accept_pos = prev_token_end_pos(root, start);
                return (
                    accept_pos,
                    "compiler.err.expected",
                    vec![raw_tok],
                    format!("'{tok}' expected"),
                );
            }
            if matches!(
                msg,
                "expected identifier"
                    | "expected variable name"
                    | "expected name"
                    | "expected type parameter name"
                    | "expected lambda parameter name"
            ) {
                return (
                    prev_token_end_pos(root, start),
                    "compiler.err.expected",
                    vec!["token.identifier".to_owned()],
                    "<identifier> expected".to_owned(),
                );
            }
            if msg == "expected top-level type declaration" {
                return (
                    pos,
                    "compiler.err.expected4",
                    vec![
                        "class".to_owned(),
                        "interface".to_owned(),
                        "enum".to_owned(),
                        "record".to_owned(),
                    ],
                    "class, interface, enum, or record expected".to_owned(),
                );
            }
            (pos, diag.code, Vec::new(), diag.message.clone())
        }
        "java.parse.unexpected_syntax" => {
            if msg == "unexpected token in expression" {
                // `parse_until` emits this when a semicolon (or closing delimiter) is missing
                // after an initializer/statement expression; javac reports `accept(SEMI)` at
                // `S.prevToken().endPos`.
                let accept_pos = prev_token_end_pos(root, start);
                return (
                    accept_pos,
                    "compiler.err.expected",
                    vec!["';'".to_owned()],
                    "';' expected".to_owned(),
                );
            }
            (pos, diag.code, Vec::new(), diag.message.clone())
        }
        "java.parse.invalid_statement_expression" => (
            pos,
            "compiler.err.not.stmt",
            Vec::new(),
            "not a statement".to_owned(),
        ),
        "java.lex.unterminated_block_comment" => (
            pos,
            "compiler.err.unclosed.comment",
            Vec::new(),
            "unclosed comment".to_owned(),
        ),
        "java.lex.unterminated_character_literal" => (
            pos,
            "compiler.err.unclosed.char.lit",
            Vec::new(),
            "unclosed character literal".to_owned(),
        ),
        "java.lex.unterminated_string_literal" => (
            pos,
            "compiler.err.unclosed.str.lit",
            Vec::new(),
            "unclosed string literal".to_owned(),
        ),
        "java.lex.unterminated_text_block" => (
            pos,
            "compiler.err.unclosed.text.block",
            Vec::new(),
            "unclosed text block".to_owned(),
        ),
        "java.lex.invalid_escape_sequence" => (
            pos,
            "compiler.err.illegal.esc.char",
            Vec::new(),
            "illegal escape character".to_owned(),
        ),
        "java.lex.malformed_unicode_escape" => (
            pos,
            "compiler.err.illegal.unicode.esc",
            Vec::new(),
            "illegal unicode escape".to_owned(),
        ),
        "java.lex.unknown_character" => (
            pos,
            "compiler.err.illegal.char",
            Vec::new(),
            diag.message.clone(),
        ),
        _ => (pos, diag.code, Vec::new(), diag.message.clone()),
    }
}

const MAX_LAMBDA_NESTING: usize = 32;
const MAX_TYPE_DECL_NESTING: usize = 32;
const MAX_LOCAL_TYPE_NESTING: usize = 16;
const MAX_EXPR_NESTING: usize = 80;
const MAX_ARRAY_CREATION_NESTING: usize = 32;

struct CstBridge<'a, 'cp> {
    ctx: &'a mut CompilerContext<'cp>,
    source_index: usize,
    lambda_depth: usize,
    type_decl_depth: usize,
    local_type_depth: usize,
    expr_depth: usize,
    array_creation_depth: usize,
}

impl<'a, 'cp> CstBridge<'a, 'cp> {
    // -------------------------------------------------------------------------
    // Arena & position helpers
    // -------------------------------------------------------------------------

    fn alloc(&mut self, pos: Pos, end_pos: Pos, kind: TreeKind) -> TreeId {
        self.ctx.trees.alloc_with_end(pos, end_pos, kind)
    }

    fn alloc_pos(&mut self, pos: Pos, kind: TreeKind) -> TreeId {
        self.ctx.trees.alloc(TreeNode::new(pos, kind))
    }

    fn erroneous(&mut self, pos: Pos, end_pos: Pos, errs: Vec<TreeId>) -> TreeId {
        self.alloc(pos, end_pos, TreeKind::Erroneous { errs })
    }

    fn erroneous_node(&mut self, node: SyntaxNode<'_>) -> TreeId {
        let (pos, end_pos) = node_span(node);
        self.erroneous(pos, end_pos, Vec::new())
    }

    fn ident_token(&mut self, tok: SyntaxToken<'_>) -> NameId {
        let text = lexical_text(tok);
        self.ctx.names.from_str(&text)
    }

    fn var_name_token(&mut self, tok: SyntaxToken<'_>) -> NameId {
        if tok_kind(tok) == K::UnderscoreKw {
            self.ctx.names.empty
        } else {
            self.ident_token(tok)
        }
    }

    fn has_array_dimensions(dims: Option<cst::ArrayDimensions<'_>>) -> bool {
        dims.is_some_and(|d| d.elements().any(|e| matches!(e, ListElement::Item(_))))
    }

    fn check_unnamed_with_brackets(
        &mut self,
        name_tok: Option<SyntaxToken<'_>>,
        dims: Option<cst::ArrayDimensions<'_>>,
        pos: Pos,
    ) {
        if name_tok.is_some_and(|t| tok_kind(t) == K::UnderscoreKw)
            && Self::has_array_dimensions(dims)
        {
            self.ctx.log.error(
                pos,
                "compiler.err.use.of.underscore.not.allowed.with.brackets",
                Vec::new(),
                "'_' is not allowed with brackets".to_owned(),
            );
        }
    }

    fn ident_tree(&mut self, tok: SyntaxToken<'_>) -> TreeId {
        let name = self.ident_token(tok);
        self.alloc(
            tok_pos(tok),
            tok_end(tok),
            TreeKind::Ident { name, sym: None },
        )
    }

    fn empty_modifiers(&mut self, flags_val: u64) -> TreeId {
        self.alloc_pos(
            NOPOS,
            TreeKind::Modifiers {
                flags: flags_val,
                annotations: Vec::new(),
            },
        )
    }

    fn wrap_parens(
        &mut self,
        open_paren: Option<SyntaxToken<'_>>,
        close_paren: Option<SyntaxToken<'_>>,
        expr: TreeId,
    ) -> TreeId {
        let pos = open_paren.map_or_else(|| self.ctx.trees[expr].pos, tok_pos);
        let end_pos = close_paren.map_or_else(|| self.ctx.trees[expr].end_pos, tok_end);
        self.alloc(pos, end_pos, TreeKind::Parens { expr })
    }

    // -------------------------------------------------------------------------
    // Compilation unit & compact source files
    // -------------------------------------------------------------------------

    fn convert_compilation_unit(&mut self, unit: cst::CompilationUnit<'_>) -> TreeId {
        let syn = unit.syntax();
        let (unit_pos, unit_end) = node_span(syn);
        let mut defs = Vec::new();
        let mut is_implicit_class = false;

        if let Some(items) = unit.items() {
            for item in items.items() {
                match item {
                    cst::CompilationUnitItem::PackageDeclaration(pkg) => {
                        defs.push(self.convert_package_declaration(pkg));
                    }
                    cst::CompilationUnitItem::ImportDeclaration(imp) => {
                        defs.push(self.convert_import_declaration(imp));
                    }
                    cst::CompilationUnitItem::ModuleDeclaration(module) => {
                        defs.push(self.convert_module_declaration(module));
                    }
                    cst::CompilationUnitItem::ClassDeclaration(c) => {
                        defs.push(self.convert_class_declaration(c));
                    }
                    cst::CompilationUnitItem::RecordDeclaration(r) => {
                        defs.push(self.convert_record_declaration(r));
                    }
                    cst::CompilationUnitItem::EnumDeclaration(e) => {
                        defs.push(self.convert_enum_declaration(e));
                    }
                    cst::CompilationUnitItem::InterfaceDeclaration(i) => {
                        defs.push(self.convert_interface_declaration(i));
                    }
                    cst::CompilationUnitItem::AnnotationInterfaceDeclaration(a) => {
                        defs.push(self.convert_annotation_interface_declaration(a));
                    }
                    cst::CompilationUnitItem::FieldDeclaration(f) => {
                        is_implicit_class = true;
                        self.convert_field_declaration(f, &mut defs);
                    }
                    cst::CompilationUnitItem::MethodDeclaration(m) => {
                        is_implicit_class = true;
                        defs.push(self.convert_method_declaration(m));
                    }
                    cst::CompilationUnitItem::EmptyDeclaration(e) => {
                        let (pos, end_pos) = node_span(e.syntax());
                        defs.push(self.alloc(pos, end_pos, TreeKind::Skip));
                    }
                    cst::CompilationUnitItem::Bogus(b) => {
                        defs.push(self.erroneous_node(b.syntax()));
                    }
                }
            }
        }

        let top_defs = if is_implicit_class {
            self.construct_implicit_class(defs)
        } else {
            defs
        };

        let first_pos = syn.first_token().map_or(unit_pos, tok_pos);
        self.alloc(
            first_pos,
            unit_end,
            TreeKind::CompilationUnit {
                source_index: self.source_index,
                defs: top_defs,
                packge: None,
                named_import_scope: None,
                star_import_scope: None,
                module_import_scope: None,
                modle: None,
                toplevel_scope: None,
            },
        )
    }

    fn construct_implicit_class(&mut self, orig_defs: Vec<TreeId>) -> Vec<TreeId> {
        let mut top_defs = Vec::new();
        let mut class_defs = Vec::new();

        for def in orig_defs {
            match self.ctx.trees[def].kind {
                TreeKind::PackageDecl { .. } => {
                    let pos = self.ctx.trees[def].pos;
                    self.ctx.log.error(
                        pos,
                        "compiler.err.implicit.class.should.not.have.package.declaration",
                        Vec::new(),
                        "compact source file should not have package declaration".to_owned(),
                    );
                }
                TreeKind::Import { .. } => top_defs.push(def),
                TreeKind::Skip => {}
                _ => class_defs.push(def),
            }
        }

        let primary_pos = class_defs
            .first()
            .map_or(NOPOS, |&id| self.ctx.trees[id].pos);
        let end_pos = class_defs
            .last()
            .map_or(NOPOS, |&id| self.ctx.trees[id].end_pos);

        let simple_name = {
            let path = &self.ctx.log.sources[self.source_index].path;
            let raw = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            raw.strip_suffix(".java").unwrap_or(raw).to_owned()
        };

        if !is_identifier(&simple_name) {
            self.ctx.log.error(
                primary_pos,
                "compiler.err.bad.file.name",
                vec![simple_name.clone()],
                format!("bad file name for compact source file: {simple_name}"),
            );
        }

        let name = self.ctx.names.from_str(&simple_name);
        let mods = self.empty_modifiers(flags::FINAL | flags::IMPLICIT_CLASS);
        let implicit = self.alloc(
            primary_pos,
            end_pos,
            TreeKind::ClassDecl {
                mods,
                name,
                typarams: Vec::new(),
                extending: None,
                implementing: Vec::new(),
                permitting: Vec::new(),
                defs: class_defs,
                sym: None,
            },
        );
        top_defs.push(implicit);
        top_defs
    }

    fn convert_package_declaration(&mut self, pkg: cst::PackageDeclaration<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(pkg.syntax());
        let pos = pkg.package_keyword().map_or(node_pos, tok_pos);
        let annotations = self.convert_annotation_list(pkg.annotations(), false);
        let pid = match pkg.name() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(
            pos,
            end_pos,
            TreeKind::PackageDecl {
                annotations,
                pid,
                packge: None,
            },
        )
    }

    fn convert_import_declaration(&mut self, imp: cst::ImportDeclaration<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(imp.syntax());
        let pos = imp.import_keyword().map_or(node_pos, tok_pos);
        let is_module = imp.module_keyword().is_some();
        let static_import = imp.static_keyword().is_some();

        let mut qualid = match imp.name() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };

        if let Some(star) = imp.star() {
            let dot_pos = imp.on_demand_dot().map_or_else(|| tok_pos(star), tok_pos);
            let asterisk = self.ctx.names.asterisk;
            qualid = self.alloc(
                dot_pos,
                tok_end(star),
                TreeKind::Select {
                    selected: qualid,
                    name: asterisk,
                    sym: None,
                },
            );
        }

        self.alloc(
            pos,
            end_pos,
            TreeKind::Import {
                qualid,
                static_import,
                is_module,
            },
        )
    }

    // -------------------------------------------------------------------------
    // Modules
    // -------------------------------------------------------------------------

    fn convert_module_declaration(&mut self, module: cst::ModuleDeclaration<'_>) -> TreeId {
        let syn = module.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let pos = module.module_keyword().map_or(node_pos, tok_pos);

        let annotations = self.convert_annotation_list(module.annotations(), false);
        let mut mod_flags = 0u64;
        if syn.first_token().is_some_and(decl_has_deprecated_tag) {
            mod_flags |= flags::DEPRECATED;
        }
        let mods_pos = annotations
            .first()
            .map_or(NOPOS, |&id| self.ctx.trees[id].pos);
        let mods_end = annotations
            .last()
            .map_or(NOPOS, |&id| self.ctx.trees[id].end_pos);
        let mods = self.alloc(
            mods_pos,
            mods_end,
            TreeKind::Modifiers {
                flags: mod_flags,
                annotations,
            },
        );

        let is_open = module.open_keyword().is_some();
        let qualid = match module.name() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };

        let mut directives = Vec::new();
        if let Some(list) = module.directives() {
            for dir in list.items() {
                directives.push(self.convert_module_directive(dir));
            }
        }

        self.alloc(
            pos,
            end_pos,
            TreeKind::ModuleDecl {
                mods,
                is_open,
                qualid,
                directives,
                sym: None,
            },
        )
    }

    fn convert_module_directive(&mut self, dir: cst::ModuleDirective<'_>) -> TreeId {
        match dir {
            cst::ModuleDirective::RequiresDirective(req) => self.convert_requires_directive(req),
            cst::ModuleDirective::ExportsDirective(exp) => self.convert_exports_directive(exp),
            cst::ModuleDirective::OpensDirective(op) => self.convert_opens_directive(op),
            cst::ModuleDirective::UsesDirective(uses) => {
                let (node_pos, end_pos) = node_span(uses.syntax());
                let pos = uses.uses_keyword().map_or(node_pos, tok_pos);
                let qualid = match uses.service() {
                    Some(name) => self.convert_name_syntax(name),
                    None => self.erroneous(pos, end_pos, Vec::new()),
                };
                self.alloc(pos, end_pos, TreeKind::Uses { qualid })
            }
            cst::ModuleDirective::ProvidesDirective(prov) => self.convert_provides_directive(prov),
            cst::ModuleDirective::Bogus(b) => self.erroneous_node(b.syntax()),
        }
    }

    fn convert_requires_directive(&mut self, req: cst::RequiresDirective<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(req.syntax());
        let pos = req.requires_keyword().map_or(node_pos, tok_pos);
        let mut is_transitive = false;
        let mut is_static_phase = false;
        if let Some(mods) = req.modifiers() {
            for elem in mods.elements() {
                if let ListElement::Item(tok) = elem {
                    if tok_kind(tok) == K::StaticKw {
                        if is_static_phase {
                            self.report_repeated_modifier(tok);
                        }
                        is_static_phase = true;
                    } else if lexical_text(tok) == "transitive" {
                        if is_transitive {
                            self.report_repeated_modifier(tok);
                        }
                        is_transitive = true;
                    }
                }
            }
        }
        let module_name = match req.module() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(
            pos,
            end_pos,
            TreeKind::Requires {
                is_transitive,
                is_static_phase,
                module_name,
            },
        )
    }

    fn convert_exports_directive(&mut self, exp: cst::ExportsDirective<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(exp.syntax());
        let pos = exp.exports_keyword().map_or(node_pos, tok_pos);
        let qualid = match exp.package() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let module_names = exp
            .targets()
            .map(|clause| self.convert_module_name_list(clause.targets()));
        self.alloc(
            pos,
            end_pos,
            TreeKind::Exports {
                qualid,
                module_names,
            },
        )
    }

    fn convert_opens_directive(&mut self, op: cst::OpensDirective<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(op.syntax());
        let pos = op.opens_keyword().map_or(node_pos, tok_pos);
        let qualid = match op.package() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let module_names = op
            .targets()
            .map(|clause| self.convert_module_name_list(clause.targets()));
        self.alloc(
            pos,
            end_pos,
            TreeKind::Opens {
                qualid,
                module_names,
            },
        )
    }

    fn convert_provides_directive(&mut self, prov: cst::ProvidesDirective<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(prov.syntax());
        let pos = prov.provides_keyword().map_or(node_pos, tok_pos);
        let service_name = match prov.service() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let impl_names = prov.implementation().map_or_else(Vec::new, |clause| {
            self.convert_module_name_list(clause.implementations())
        });
        self.alloc(
            pos,
            end_pos,
            TreeKind::Provides {
                service_name,
                impl_names,
            },
        )
    }

    fn convert_module_name_list(&mut self, list: Option<cst::ModuleNameList<'_>>) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(list) = list {
            for elem in list.elements() {
                match elem {
                    ListElement::Item(name) => out.push(self.convert_name_syntax(name)),
                    ListElement::Bogus(b) => out.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        out
    }

    // -------------------------------------------------------------------------
    // Modifiers & Annotations
    // -------------------------------------------------------------------------

    fn report_repeated_modifier(&mut self, tok: SyntaxToken<'_>) {
        self.ctx.log.error(
            tok_pos(tok),
            "compiler.err.repeated.modifier",
            Vec::new(),
            "repeated modifier".to_owned(),
        );
    }

    fn convert_modifier_list(
        &mut self,
        decl_node: SyntaxNode<'_>,
        list: Option<cst::ModifierList<'_>>,
        extra_flags: u64,
    ) -> TreeId {
        let mut mod_flags = 0u64;
        let mut annotations = Vec::new();
        let mut first_pos = NOPOS;
        let mut last_end = NOPOS;

        if decl_node.first_token().is_some_and(decl_has_deprecated_tag) {
            mod_flags |= flags::DEPRECATED;
        }

        if let Some(list) = list {
            for item in list.items() {
                match item {
                    cst::ModifierElement::Annotation(ann) => {
                        let id = self.convert_annotation(ann, false);
                        if first_pos == NOPOS {
                            first_pos = self.ctx.trees[id].pos;
                        }
                        last_end = self.ctx.trees[id].end_pos;
                        annotations.push(id);
                    }
                    cst::ModifierElement::NonSealedModifier(ns) => {
                        let (p, e) = node_span(ns.syntax());
                        if (mod_flags & flags::NON_SEALED) != 0 {
                            let rep_pos = ns.syntax().last_token().map_or(p, tok_pos);
                            self.ctx.log.error(
                                rep_pos,
                                "compiler.err.repeated.modifier",
                                Vec::new(),
                                "repeated modifier".to_owned(),
                            );
                        }
                        if first_pos == NOPOS {
                            first_pos = p;
                        }
                        last_end = e;
                        mod_flags |= flags::NON_SEALED;
                    }
                    cst::ModifierElement::Token(tok) => {
                        let flag = modifier_token_flag(tok);
                        if flag != 0 {
                            if (mod_flags & flag) != 0 {
                                self.report_repeated_modifier(tok);
                            }
                            if first_pos == NOPOS {
                                first_pos = tok_pos(tok);
                            }
                            last_end = tok_end(tok);
                            mod_flags |= flag;
                        }
                    }
                    cst::ModifierElement::Bogus(_) => {}
                }
            }
        }

        mod_flags |= extra_flags;
        if (mod_flags & (flags::MODIFIER_FLAGS | flags::ANNOTATION)) == 0 && annotations.is_empty()
        {
            first_pos = NOPOS;
            last_end = NOPOS;
        }

        self.alloc(
            first_pos,
            last_end,
            TreeKind::Modifiers {
                flags: mod_flags,
                annotations,
            },
        )
    }

    fn convert_parameter_modifier_list(
        &mut self,
        decl_node: SyntaxNode<'_>,
        list: Option<cst::ParameterModifierList<'_>>,
        extra_flags: u64,
    ) -> TreeId {
        let mut mod_flags = 0u64;
        let mut annotations = Vec::new();
        let mut first_pos = NOPOS;
        let mut last_end = NOPOS;

        if decl_node.first_token().is_some_and(decl_has_deprecated_tag) {
            mod_flags |= flags::DEPRECATED;
        }

        if let Some(list) = list {
            for item in list.items() {
                match item {
                    cst::ParameterModifier::Annotation(ann) => {
                        let id = self.convert_annotation(ann, false);
                        if first_pos == NOPOS {
                            first_pos = self.ctx.trees[id].pos;
                        }
                        last_end = self.ctx.trees[id].end_pos;
                        annotations.push(id);
                    }
                    cst::ParameterModifier::Token(tok) => {
                        let flag = modifier_token_flag(tok);
                        if flag != 0 {
                            if (mod_flags & flag) != 0 {
                                self.report_repeated_modifier(tok);
                            }
                            if first_pos == NOPOS {
                                first_pos = tok_pos(tok);
                            }
                            last_end = tok_end(tok);
                            mod_flags |= flag;
                        }
                    }
                    cst::ParameterModifier::Bogus(_) => {}
                }
            }
        }

        mod_flags |= extra_flags;
        if (mod_flags & (flags::MODIFIER_FLAGS | flags::ANNOTATION)) == 0 && annotations.is_empty()
        {
            first_pos = NOPOS;
            last_end = NOPOS;
        }

        self.alloc(
            first_pos,
            last_end,
            TreeKind::Modifiers {
                flags: mod_flags,
                annotations,
            },
        )
    }

    fn convert_annotation_list(
        &mut self,
        list: Option<cst::AnnotationList<'_>>,
        is_type_annotation: bool,
    ) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(list) = list {
            for elem in list.elements() {
                if let ListElement::Item(ann) = elem {
                    out.push(self.convert_annotation(ann, is_type_annotation));
                }
            }
        }
        out
    }

    fn convert_annotation(&mut self, ann: cst::Annotation<'_>, is_type_annotation: bool) -> TreeId {
        let (node_pos, end_pos) = node_span(ann.syntax());
        let pos = ann.at().map_or(node_pos, tok_pos);
        let annotation_type = match ann.name() {
            Some(name) => self.convert_name_syntax(name),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };

        let mut args = Vec::new();
        if let Some(arg_list) = ann.arguments()
            && let Some(elements) = arg_list.elements()
        {
            for elem in elements.elements() {
                match elem {
                    ListElement::Item(arg) => args.push(self.convert_annotation_argument(arg)),
                    ListElement::Bogus(b) => args.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }

        self.alloc(
            pos,
            end_pos,
            TreeKind::Annotation {
                annotation_type,
                args,
                is_type_annotation,
            },
        )
    }

    fn convert_annotation_argument(&mut self, arg: cst::AnnotationArgumentSyntax<'_>) -> TreeId {
        match arg {
            cst::AnnotationArgumentSyntax::AnnotationElementValue(val) => {
                self.convert_annotation_element_value(val)
            }
            cst::AnnotationArgumentSyntax::AnnotationElementValuePair(pair) => {
                let (node_pos, end_pos) = node_span(pair.syntax());
                let pos = pair.assign().map_or(node_pos, tok_pos);
                let lhs = match pair.name() {
                    Some(tok) => self.ident_tree(tok),
                    None => self.erroneous(node_pos, end_pos, Vec::new()),
                };
                let rhs = match pair.value() {
                    Some(val) => self.convert_annotation_element_value(val),
                    None => self.erroneous(pos, end_pos, Vec::new()),
                };
                self.alloc(pos, end_pos, TreeKind::Assign { lhs, rhs })
            }
            cst::AnnotationArgumentSyntax::Bogus(b) => self.erroneous_node(b.syntax()),
        }
    }

    fn convert_annotation_element_value(&mut self, val: cst::AnnotationElementValue<'_>) -> TreeId {
        let Some(content) = val.value() else {
            return self.erroneous_node(val.syntax());
        };
        match content {
            cst::AnnotationElementValueContent::Expression(expr) => self.convert_expression(expr),
            cst::AnnotationElementValueContent::Annotation(ann) => {
                self.convert_annotation(ann, false)
            }
            cst::AnnotationElementValueContent::AnnotationArrayInitializer(init) => {
                let (node_pos, end_pos) = node_span(init.syntax());
                let pos = init.open_brace().map_or(node_pos, tok_pos);
                let mut elems = Vec::new();
                if let Some(values) = init.values() {
                    for elem in values.elements() {
                        match elem {
                            ListElement::Item(v) => {
                                elems.push(self.convert_annotation_element_value(v));
                            }
                            ListElement::Bogus(b) => elems.push(self.erroneous_node(b)),
                            ListElement::Separator(_) | ListElement::Missing => {}
                        }
                    }
                }
                self.alloc(
                    pos,
                    end_pos,
                    TreeKind::NewArray {
                        elemtype: None,
                        dims: Vec::new(),
                        annotations: Vec::new(),
                        dim_annotations: Vec::new(),
                        elems: Some(elems),
                    },
                )
            }
        }
    }

    // -------------------------------------------------------------------------
    // Type declarations
    // -------------------------------------------------------------------------

    fn convert_class_declaration(&mut self, decl: cst::ClassDeclaration<'_>) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let pos = decl.class_keyword().map_or(node_pos, tok_pos);
        if self.type_decl_depth >= MAX_TYPE_DECL_NESTING {
            self.ctx.log.unsupported(
                pos,
                "class declaration nesting exceeds maximum supported depth",
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.type_decl_depth += 1;
        let mods = self.convert_modifier_list(syn, decl.modifiers(), 0);
        let name = decl
            .name()
            .map_or(self.ctx.names.error, |t| self.ident_token(t));
        let typarams = self.convert_type_parameter_list(decl.type_parameters());
        let extending = decl
            .extends()
            .and_then(|clause| self.convert_type_list(clause.types()).into_iter().next());
        let implementing = decl
            .implements()
            .map_or_else(Vec::new, |clause| self.convert_type_list(clause.types()));
        let permitting = decl
            .permits()
            .map_or_else(Vec::new, |clause| self.convert_name_list(clause.names()));
        let mut defs = Vec::new();
        if let Some(body) = decl.body()
            && let Some(members) = body.members()
        {
            self.convert_class_body_members(members, None, &mut defs);
        }
        self.type_decl_depth -= 1;

        self.alloc(
            pos,
            end_pos,
            TreeKind::ClassDecl {
                mods,
                name,
                typarams,
                extending,
                implementing,
                permitting,
                defs,
                sym: None,
            },
        )
    }

    fn convert_interface_declaration(&mut self, decl: cst::InterfaceDeclaration<'_>) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let pos = decl.interface_keyword().map_or(node_pos, tok_pos);
        if self.type_decl_depth >= MAX_TYPE_DECL_NESTING {
            self.ctx.log.unsupported(
                pos,
                "interface declaration nesting exceeds maximum supported depth",
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.type_decl_depth += 1;
        let mods = self.convert_modifier_list(syn, decl.modifiers(), flags::INTERFACE);
        let name = decl
            .name()
            .map_or(self.ctx.names.error, |t| self.ident_token(t));
        let typarams = self.convert_type_parameter_list(decl.type_parameters());
        // In javac, an interface's `extends` list is stored in `ClassDecl::implementing`.
        let implementing = decl
            .extends()
            .map_or_else(Vec::new, |clause| self.convert_type_list(clause.types()));
        let permitting = decl
            .permits()
            .map_or_else(Vec::new, |clause| self.convert_name_list(clause.names()));
        let mut defs = Vec::new();
        if let Some(body) = decl.body()
            && let Some(members) = body.members()
        {
            for member in members.items() {
                self.convert_interface_body_member(member, &mut defs);
            }
        }
        self.type_decl_depth -= 1;

        self.alloc(
            pos,
            end_pos,
            TreeKind::ClassDecl {
                mods,
                name,
                typarams,
                extending: None,
                implementing,
                permitting,
                defs,
                sym: None,
            },
        )
    }

    fn convert_annotation_interface_declaration(
        &mut self,
        decl: cst::AnnotationInterfaceDeclaration<'_>,
    ) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let pos = decl.interface_keyword().map_or(node_pos, tok_pos);
        if self.type_decl_depth >= MAX_TYPE_DECL_NESTING {
            self.ctx.log.unsupported(
                pos,
                "annotation declaration nesting exceeds maximum supported depth",
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.type_decl_depth += 1;
        let mods =
            self.convert_modifier_list(syn, decl.modifiers(), flags::INTERFACE | flags::ANNOTATION);
        let name = decl
            .name()
            .map_or(self.ctx.names.error, |t| self.ident_token(t));
        let mut defs = Vec::new();
        if let Some(body) = decl.body()
            && let Some(members) = body.members()
        {
            for member in members.items() {
                self.convert_annotation_body_member(member, &mut defs);
            }
        }
        self.type_decl_depth -= 1;

        self.alloc(
            pos,
            end_pos,
            TreeKind::ClassDecl {
                mods,
                name,
                typarams: Vec::new(),
                extending: None,
                implementing: Vec::new(),
                permitting: Vec::new(),
                defs,
                sym: None,
            },
        )
    }

    fn convert_enum_declaration(&mut self, decl: cst::EnumDeclaration<'_>) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let pos = decl.enum_keyword().map_or(node_pos, tok_pos);
        if self.type_decl_depth >= MAX_TYPE_DECL_NESTING {
            self.ctx.log.unsupported(
                pos,
                "enum declaration nesting exceeds maximum supported depth",
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.type_decl_depth += 1;
        let mods = self.convert_modifier_list(syn, decl.modifiers(), flags::ENUM);
        let name = decl
            .name()
            .map_or(self.ctx.names.error, |t| self.ident_token(t));
        let implementing = decl
            .implements()
            .map_or_else(Vec::new, |clause| self.convert_type_list(clause.types()));
        let mut defs = Vec::new();
        if let Some(body) = decl.body() {
            if let Some(constants) = body.constants() {
                for elem in constants.elements() {
                    match elem {
                        ListElement::Item(constant) => {
                            defs.push(self.convert_enum_constant(constant, name));
                        }
                        ListElement::Bogus(b) => defs.push(self.erroneous_node(b)),
                        ListElement::Separator(_) | ListElement::Missing => {}
                    }
                }
            }
            if let Some(members) = body.members() {
                self.convert_class_body_members(members, None, &mut defs);
            }
        }
        self.type_decl_depth -= 1;

        self.alloc(
            pos,
            end_pos,
            TreeKind::ClassDecl {
                mods,
                name,
                typarams: Vec::new(),
                extending: None,
                implementing,
                permitting: Vec::new(),
                defs,
                sym: None,
            },
        )
    }

    fn convert_enum_constant(
        &mut self,
        constant: cst::EnumConstant<'_>,
        enum_name: NameId,
    ) -> TreeId {
        let syn = constant.syntax();
        let (pos, end_pos) = node_span(syn);
        let mut const_flags = flags::PUBLIC | flags::STATIC | flags::FINAL | flags::ENUM;
        if syn.first_token().is_some_and(decl_has_deprecated_tag) {
            const_flags |= flags::DEPRECATED;
        }
        let annotations = self.convert_annotation_list(constant.annotations(), false);
        let mods_pos = annotations
            .first()
            .map_or(NOPOS, |&id| self.ctx.trees[id].pos);
        let mods_end = annotations
            .last()
            .map_or(NOPOS, |&id| self.ctx.trees[id].end_pos);
        let mods = self.alloc(
            mods_pos,
            mods_end,
            TreeKind::Modifiers {
                flags: const_flags,
                annotations,
            },
        );

        let name_tok = constant.name();
        let ident_pos = name_tok.map_or(pos, tok_pos);
        let ident_end = name_tok.map_or(end_pos, tok_end);
        let name = name_tok.map_or(self.ctx.names.error, |t| self.ident_token(t));

        let (args, args_pos) = match constant.arguments() {
            Some(arg_list) => {
                let p = arg_list.open_paren().map_or(ident_pos, tok_pos);
                (self.convert_argument_list(arg_list), Some(p))
            }
            None => (Vec::new(), None),
        };

        let def = constant.body().map(|body| {
            let (_, body_end) = node_span(body.syntax());
            let mut body_defs = Vec::new();
            if let Some(members) = body.members() {
                self.convert_class_body_members(members, None, &mut body_defs);
            }
            let anon_mods = self.empty_modifiers(flags::ENUM);
            let empty_name = self.ctx.names.empty;
            self.alloc(
                ident_pos,
                body_end,
                TreeKind::ClassDecl {
                    mods: anon_mods,
                    name: empty_name,
                    typarams: Vec::new(),
                    extending: None,
                    implementing: Vec::new(),
                    permitting: Vec::new(),
                    defs: body_defs,
                    sym: None,
                },
            )
        });

        let create_pos = if let Some(p) = args_pos {
            p
        } else if let Some(body) = constant.body() {
            body.open_brace().map_or(ident_pos, tok_pos)
        } else {
            ident_pos
        };

        let create_clazz = self.alloc(
            ident_pos,
            ident_end,
            TreeKind::Ident {
                name: enum_name,
                sym: None,
            },
        );
        let create = self.alloc(
            create_pos,
            end_pos,
            TreeKind::NewClass {
                encl: None,
                typeargs: Vec::new(),
                clazz: create_clazz,
                args,
                def,
                constructor: None,
                varargs_element: None,
                constructor_type: None,
                poly_kind: PolyKind::Standalone,
            },
        );

        let var_type = self.alloc(
            ident_pos,
            ident_end,
            TreeKind::Ident {
                name: enum_name,
                sym: None,
            },
        );

        self.alloc(
            pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype: Some(var_type),
                init: Some(create),
                sym: None,
            },
        )
    }

    fn convert_record_declaration(&mut self, decl: cst::RecordDeclaration<'_>) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let pos = decl.record_keyword().map_or(node_pos, tok_pos);
        if self.type_decl_depth >= MAX_TYPE_DECL_NESTING {
            self.ctx.log.unsupported(
                pos,
                "record declaration nesting exceeds maximum supported depth",
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.type_decl_depth += 1;
        let mods = self.convert_modifier_list(syn, decl.modifiers(), flags::RECORD);
        let name = decl
            .name()
            .map_or(self.ctx.names.error, |t| self.ident_token(t));
        let typarams = self.convert_type_parameter_list(decl.type_parameters());
        let implementing = decl
            .implements()
            .map_or_else(Vec::new, |clause| self.convert_type_list(clause.types()));

        let components: Vec<cst::RecordComponent<'_>> = decl
            .components()
            .map(|list| {
                list.elements()
                    .filter_map(|e| match e {
                        ListElement::Item(c) => Some(c),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Prepend record component fields first, matching `JavacParser.recordDeclaration`.
        let mut defs = Vec::with_capacity(components.len());
        for &comp in &components {
            defs.push(self.convert_record_component(comp, false));
        }

        if let Some(body) = decl.body()
            && let Some(members) = body.members()
        {
            for member in members.items() {
                self.convert_class_body_member(member, Some(&components), &mut defs);
            }
        }
        self.type_decl_depth -= 1;

        self.alloc(
            pos,
            end_pos,
            TreeKind::ClassDecl {
                mods,
                name,
                typarams,
                extending: None,
                implementing,
                permitting: Vec::new(),
                defs,
                sym: None,
            },
        )
    }

    fn convert_record_component(
        &mut self,
        comp: cst::RecordComponent<'_>,
        as_compact_ctor_param: bool,
    ) -> TreeId {
        let syn = comp.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let name_tok = comp.name();
        let pos = name_tok.map_or(node_pos, tok_pos);
        if !as_compact_ctor_param
            && let Some(ft) = syn.first_token()
            && decl_has_deprecated_tag(ft)
        {
            self.ctx.log.error(
                tok_pos(ft),
                "compiler.err.record.cant.declare.field.modifiers",
                Vec::new(),
                "record components cannot have modifiers".to_owned(),
            );
        }
        if !as_compact_ctor_param && name_tok.is_some_and(|t| tok_kind(t) == K::UnderscoreKw) {
            self.ctx.log.error(
                pos,
                "compiler.err.use.of.underscore.not.allowed.non.variable",
                Vec::new(),
                "as of release 9, '_' is a keyword, and may not be used as an identifier"
                    .to_owned(),
            );
        }
        let name = name_tok.map_or(self.ctx.names.error, |t| self.var_name_token(t));

        let is_varargs = comp.ellipsis().is_some();
        let extra_flags = if as_compact_ctor_param {
            flags::PARAMETER
                | flags::GENERATED_MEMBER
                | flags::MANDATED
                | if is_varargs { flags::VARARGS } else { 0 }
        } else {
            flags::RECORD
                | flags::FINAL
                | flags::PRIVATE
                | flags::GENERATED_MEMBER
                | if is_varargs { flags::VARARGS } else { 0 }
        };

        let mods = if as_compact_ctor_param {
            let mut annotations = Vec::new();
            if let Some(list) = comp.modifiers() {
                for item in list.items() {
                    if let cst::ParameterModifier::Annotation(ann) = item {
                        annotations.push(self.convert_annotation(ann, false));
                    }
                }
            }
            self.alloc_pos(
                pos,
                TreeKind::Modifiers {
                    flags: extra_flags,
                    annotations,
                },
            )
        } else {
            self.convert_parameter_modifier_list(syn, comp.modifiers(), extra_flags)
        };

        let mut ty = match comp.r#type() {
            Some(t) => self.convert_type(t),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };

        if let Some(ellipsis) = comp.ellipsis() {
            let varargs_annos = self.convert_annotation_list(comp.varargs_annotations(), true);
            ty = self.insert_annotations_to_most_inner(
                ty,
                varargs_annos,
                Some((tok_pos(ellipsis), tok_end(ellipsis))),
            );
        }

        self.alloc(
            pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype: Some(ty),
                init: None,
                sym: None,
            },
        )
    }

    // -------------------------------------------------------------------------
    // Body members
    // -------------------------------------------------------------------------

    fn convert_class_body_members(
        &mut self,
        members: cst::ClassBodyMemberList<'_>,
        record_components: Option<&[cst::RecordComponent<'_>]>,
        out: &mut Vec<TreeId>,
    ) {
        for member in members.items() {
            self.convert_class_body_member(member, record_components, out);
        }
    }

    fn convert_class_body_member(
        &mut self,
        member: cst::ClassBodyMember<'_>,
        record_components: Option<&[cst::RecordComponent<'_>]>,
        out: &mut Vec<TreeId>,
    ) {
        match member {
            cst::ClassBodyMember::EmptyDeclaration(_) => {}
            cst::ClassBodyMember::ClassDeclaration(c) => {
                out.push(self.convert_class_declaration(c));
            }
            cst::ClassBodyMember::RecordDeclaration(r) => {
                out.push(self.convert_record_declaration(r));
            }
            cst::ClassBodyMember::EnumDeclaration(e) => {
                out.push(self.convert_enum_declaration(e));
            }
            cst::ClassBodyMember::InterfaceDeclaration(i) => {
                out.push(self.convert_interface_declaration(i));
            }
            cst::ClassBodyMember::AnnotationInterfaceDeclaration(a) => {
                out.push(self.convert_annotation_interface_declaration(a));
            }
            cst::ClassBodyMember::FieldDeclaration(f) => {
                self.convert_field_declaration(f, out);
            }
            cst::ClassBodyMember::MethodDeclaration(m) => {
                out.push(self.convert_method_declaration(m));
            }
            cst::ClassBodyMember::ConstructorDeclaration(c) => {
                out.push(self.convert_constructor_declaration(c));
            }
            cst::ClassBodyMember::CompactConstructorDeclaration(c) => {
                out.push(self.convert_compact_constructor_declaration(c, record_components));
            }
            cst::ClassBodyMember::StaticInitializer(init) => {
                out.push(self.convert_static_initializer(init));
            }
            cst::ClassBodyMember::InstanceInitializer(init) => {
                out.push(self.convert_instance_initializer(init));
            }
            cst::ClassBodyMember::Bogus(b) => {
                out.push(self.erroneous_node(b.syntax()));
            }
        }
    }

    fn convert_interface_body_member(
        &mut self,
        member: cst::InterfaceBodyMember<'_>,
        out: &mut Vec<TreeId>,
    ) {
        match member {
            cst::InterfaceBodyMember::EmptyDeclaration(_) => {}
            cst::InterfaceBodyMember::ClassDeclaration(c) => {
                out.push(self.convert_class_declaration(c));
            }
            cst::InterfaceBodyMember::RecordDeclaration(r) => {
                out.push(self.convert_record_declaration(r));
            }
            cst::InterfaceBodyMember::EnumDeclaration(e) => {
                out.push(self.convert_enum_declaration(e));
            }
            cst::InterfaceBodyMember::InterfaceDeclaration(i) => {
                out.push(self.convert_interface_declaration(i));
            }
            cst::InterfaceBodyMember::AnnotationInterfaceDeclaration(a) => {
                out.push(self.convert_annotation_interface_declaration(a));
            }
            cst::InterfaceBodyMember::FieldDeclaration(f) => {
                self.convert_field_declaration(f, out);
            }
            cst::InterfaceBodyMember::MethodDeclaration(m) => {
                out.push(self.convert_method_declaration(m));
            }
            cst::InterfaceBodyMember::Bogus(b) => {
                out.push(self.erroneous_node(b.syntax()));
            }
        }
    }

    fn convert_annotation_body_member(
        &mut self,
        member: cst::AnnotationInterfaceBodyMember<'_>,
        out: &mut Vec<TreeId>,
    ) {
        match member {
            cst::AnnotationInterfaceBodyMember::EmptyDeclaration(_) => {}
            cst::AnnotationInterfaceBodyMember::ClassDeclaration(c) => {
                out.push(self.convert_class_declaration(c));
            }
            cst::AnnotationInterfaceBodyMember::RecordDeclaration(r) => {
                out.push(self.convert_record_declaration(r));
            }
            cst::AnnotationInterfaceBodyMember::EnumDeclaration(e) => {
                out.push(self.convert_enum_declaration(e));
            }
            cst::AnnotationInterfaceBodyMember::InterfaceDeclaration(i) => {
                out.push(self.convert_interface_declaration(i));
            }
            cst::AnnotationInterfaceBodyMember::AnnotationInterfaceDeclaration(a) => {
                out.push(self.convert_annotation_interface_declaration(a));
            }
            cst::AnnotationInterfaceBodyMember::FieldDeclaration(f) => {
                self.convert_field_declaration(f, out);
            }
            cst::AnnotationInterfaceBodyMember::MethodDeclaration(m) => {
                out.push(self.convert_method_declaration(m));
            }
            cst::AnnotationInterfaceBodyMember::AnnotationElementDeclaration(el) => {
                out.push(self.convert_annotation_element_declaration(el));
            }
            cst::AnnotationInterfaceBodyMember::Bogus(b) => {
                out.push(self.erroneous_node(b.syntax()));
            }
        }
    }

    fn convert_static_initializer(&mut self, init: cst::StaticInitializer<'_>) -> TreeId {
        let syn = init.syntax();
        let (pos, end_pos) = node_span(syn);
        let mut blk_flags = flags::STATIC;
        if let Some(mods) = init.modifiers() {
            let mods_id = self.convert_modifier_list(syn, Some(mods), flags::STATIC);
            if let TreeKind::Modifiers { flags: f, .. } = self.ctx.trees[mods_id].kind {
                blk_flags = f;
            }
        }
        match init.body() {
            Some(block) => {
                let id = self.convert_block(block, blk_flags);
                self.ctx.trees[id].pos = pos;
                id
            }
            None => self.erroneous(pos, end_pos, Vec::new()),
        }
    }

    fn convert_instance_initializer(&mut self, init: cst::InstanceInitializer<'_>) -> TreeId {
        let syn = init.syntax();
        let (pos, end_pos) = node_span(syn);
        let mut blk_flags = 0u64;
        if let Some(mods) = init.modifiers() {
            let mods_id = self.convert_modifier_list(syn, Some(mods), 0);
            if let TreeKind::Modifiers { flags: f, .. } = self.ctx.trees[mods_id].kind {
                blk_flags = f;
            }
        }
        match init.body() {
            Some(block) => {
                let id = self.convert_block(block, blk_flags);
                self.ctx.trees[id].pos = pos;
                id
            }
            None => self.erroneous(pos, end_pos, Vec::new()),
        }
    }

    fn convert_field_declaration(
        &mut self,
        decl: cst::FieldDeclaration<'_>,
        out: &mut Vec<TreeId>,
    ) {
        let syn = decl.syntax();
        let (_, decl_end) = node_span(syn);
        let Some(declarators) = decl.declarators() else {
            out.push(self.erroneous_node(syn));
            return;
        };

        let items: Vec<cst::VariableDeclarator<'_>> = declarators
            .elements()
            .filter_map(|e| match e {
                ListElement::Item(d) => Some(d),
                _ => None,
            })
            .collect();

        let count = items.len();
        for (idx, var_decl) in items.into_iter().enumerate() {
            let mods = self.convert_modifier_list(syn, decl.modifiers(), 0);
            let base_type = match decl.r#type() {
                Some(ty) => self.convert_type(ty),
                None => self.erroneous_node(syn),
            };
            let var_id = self.convert_variable_declarator(
                mods,
                Some(base_type),
                var_decl,
                false,
                false,
                idx > 0,
            );
            if idx + 1 == count {
                self.ctx.trees[var_id].end_pos = decl_end;
            }
            out.push(var_id);
        }
    }

    fn convert_variable_declarator(
        &mut self,
        mods: TreeId,
        base_type: Option<TreeId>,
        decl: cst::VariableDeclarator<'_>,
        is_var: bool,
        is_local: bool,
        is_compound: bool,
    ) -> TreeId {
        let (decl_pos, decl_end) = node_span(decl.syntax());
        let name_tok = decl.name();
        let pos = name_tok.map_or(decl_pos, tok_pos);
        let name = name_tok.map_or(self.ctx.names.error, |tok| {
            if tok_kind(tok) == K::UnderscoreKw {
                if !is_local {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.use.of.underscore.not.allowed",
                        Vec::new(),
                        "as of release 9, '_' is a keyword, and may not be used as an identifier"
                            .to_owned(),
                    );
                } else if Self::has_array_dimensions(decl.dimensions()) {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.use.of.underscore.not.allowed.with.brackets",
                        Vec::new(),
                        "'_' is not allowed with brackets".to_owned(),
                    );
                }
                self.ctx.names.empty
            } else {
                self.ident_token(tok)
            }
        });

        let vartype = if is_var {
            if decl.dimensions().is_some() && !is_compound {
                self.ctx.log.error(
                    pos,
                    "compiler.err.var.not.allowed.array",
                    Vec::new(),
                    "'var' is not allowed as an element type of an array".to_owned(),
                );
            }
            if is_compound {
                self.ctx.log.error(
                    pos,
                    "compiler.err.var.not.allowed.compound",
                    Vec::new(),
                    "'var' is not allowed in a compound declaration".to_owned(),
                );
            }
            None
        } else {
            base_type.map(|ty| self.apply_array_dimensions(ty, decl.dimensions()))
        };

        let init = decl
            .initializer()
            .map(|init| self.convert_variable_initializer(init));

        self.alloc(
            pos,
            decl_end,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype,
                init,
                sym: None,
            },
        )
    }

    fn convert_variable_initializer(&mut self, init: cst::VariableInitializer<'_>) -> TreeId {
        match init.value() {
            Some(val) => self.convert_variable_initializer_value(val),
            None => self.erroneous_node(init.syntax()),
        }
    }

    fn convert_variable_initializer_value(
        &mut self,
        val: cst::VariableInitializerValue<'_>,
    ) -> TreeId {
        match val {
            cst::VariableInitializerValue::ArrayInitializer(arr) => {
                self.convert_array_initializer(arr)
            }
            cst::VariableInitializerValue::LiteralExpression(e) => {
                self.convert_literal_expression(e, false)
            }
            cst::VariableInitializerValue::NameExpression(e) => self.convert_name_expression(e),
            cst::VariableInitializerValue::ThisExpression(e) => self.convert_this_expression(e),
            cst::VariableInitializerValue::SuperExpression(e) => self.convert_super_expression(e),
            cst::VariableInitializerValue::ParenthesizedExpression(e) => {
                self.convert_parenthesized_expression(e)
            }
            cst::VariableInitializerValue::ClassLiteralExpression(e) => {
                self.convert_class_literal_expression(e)
            }
            cst::VariableInitializerValue::FieldAccessExpression(e) => {
                self.convert_field_access_expression(e)
            }
            cst::VariableInitializerValue::ArrayAccessExpression(e) => {
                self.convert_array_access_expression(e)
            }
            cst::VariableInitializerValue::MethodInvocationExpression(e) => {
                self.convert_method_invocation_expression(e)
            }
            cst::VariableInitializerValue::MethodReferenceExpression(e) => {
                self.convert_method_reference_expression(e)
            }
            cst::VariableInitializerValue::ObjectCreationExpression(e) => {
                self.convert_object_creation_expression(e)
            }
            cst::VariableInitializerValue::ArrayCreationExpression(e) => {
                self.convert_array_creation_expression(e)
            }
            cst::VariableInitializerValue::AssignmentExpression(e) => {
                self.convert_assignment_expression(e)
            }
            cst::VariableInitializerValue::ConditionalExpression(e) => {
                self.convert_conditional_expression(e)
            }
            cst::VariableInitializerValue::InstanceofExpression(e) => {
                self.convert_instanceof_expression(e)
            }
            cst::VariableInitializerValue::BinaryExpression(e) => self.convert_binary_expression(e),
            cst::VariableInitializerValue::UnaryExpression(e) => self.convert_unary_expression(e),
            cst::VariableInitializerValue::PostfixExpression(e) => {
                self.convert_postfix_expression(e)
            }
            cst::VariableInitializerValue::CastExpression(e) => self.convert_cast_expression(e),
            cst::VariableInitializerValue::LambdaExpression(e) => self.convert_lambda_expression(e),
            cst::VariableInitializerValue::SwitchExpression(e) => self.convert_switch_expression(e),
            cst::VariableInitializerValue::Bogus(b) => self.erroneous_node(b.syntax()),
        }
    }

    fn convert_method_declaration(&mut self, decl: cst::MethodDeclaration<'_>) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let mods = self.convert_modifier_list(syn, decl.modifiers(), 0);
        let typarams = self.convert_type_parameter_list(decl.type_parameters());

        if let Some(tp_list) = decl.type_parameters()
            && self.ctx.trees[mods].pos == NOPOS
        {
            let tp_pos = node_start(tp_list.syntax());
            self.ctx.trees[mods].pos = tp_pos;
            self.ctx.trees[mods].end_pos = tp_pos;
        }

        // Annotations appearing after type parameters attach to `mods.annotations`,
        // matching `JavacParser.constructorOrMethodOrFieldDeclaration`.
        let ret_annos = self.convert_annotation_list(decl.return_annotations(), false);
        if !ret_annos.is_empty() {
            let first_anno_pos = self.ctx.trees[ret_annos[0]].pos;
            if let TreeKind::Modifiers { annotations, .. } = &mut self.ctx.trees[mods].kind {
                annotations.extend(ret_annos);
            }
            if self.ctx.trees[mods].pos == NOPOS {
                self.ctx.trees[mods].pos = first_anno_pos;
            }
        }

        let restype = decl.return_type().map(|ty| {
            let base = self.convert_type(ty);
            self.apply_array_dimensions(base, decl.dimensions())
        });

        let name_tok = decl.name();
        let pos = name_tok.map_or(node_pos, tok_pos);
        let name = name_tok.map_or(self.ctx.names.error, |t| self.ident_token(t));

        let (recvparam, params) = self.convert_formal_parameter_list(decl.parameters());
        let thrown = decl.throws().map_or_else(Vec::new, |clause| {
            self.convert_type_list(clause.exceptions())
        });
        let body = match decl.body() {
            Some(cst::MethodBody::Block(block)) => Some(self.convert_block(block, 0)),
            Some(cst::MethodBody::Token(_)) | None => None,
        };

        self.alloc(
            pos,
            end_pos,
            TreeKind::MethodDecl {
                mods,
                name,
                restype,
                typarams,
                recvparam,
                params,
                thrown,
                body,
                default_value: None,
                sym: None,
            },
        )
    }

    fn convert_annotation_element_declaration(
        &mut self,
        decl: cst::AnnotationElementDeclaration<'_>,
    ) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let mods = self.convert_modifier_list(syn, decl.modifiers(), 0);
        let restype = decl.r#type().map(|ty| {
            let base = self.convert_type(ty);
            self.apply_array_dimensions(base, decl.dimensions())
        });
        let name_tok = decl.name();
        let pos = name_tok.map_or(node_pos, tok_pos);
        let name = name_tok.map_or(self.ctx.names.error, |t| self.ident_token(t));
        let default_value = decl
            .default()
            .and_then(cst::DefaultValue::value)
            .map(|val| self.convert_annotation_element_value(val));

        self.alloc(
            pos,
            end_pos,
            TreeKind::MethodDecl {
                mods,
                name,
                restype,
                typarams: Vec::new(),
                recvparam: None,
                params: Vec::new(),
                thrown: Vec::new(),
                body: None,
                default_value,
                sym: None,
            },
        )
    }

    fn convert_constructor_declaration(&mut self, decl: cst::ConstructorDeclaration<'_>) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let mods = self.convert_modifier_list(syn, decl.modifiers(), 0);
        let typarams = self.convert_type_parameter_list(decl.type_parameters());
        if let Some(tp_list) = decl.type_parameters()
            && self.ctx.trees[mods].pos == NOPOS
        {
            let tp_pos = node_start(tp_list.syntax());
            self.ctx.trees[mods].pos = tp_pos;
            self.ctx.trees[mods].end_pos = tp_pos;
        }
        let pos = decl.name().map_or(node_pos, tok_pos);
        let (recvparam, params) = self.convert_formal_parameter_list(decl.parameters());
        let thrown = decl.throws().map_or_else(Vec::new, |clause| {
            self.convert_type_list(clause.exceptions())
        });
        let body = decl.body().map(|b| self.convert_constructor_body(b));

        let init_name = self.ctx.names.init;
        self.alloc(
            pos,
            end_pos,
            TreeKind::MethodDecl {
                mods,
                name: init_name,
                restype: None,
                typarams,
                recvparam,
                params,
                thrown,
                body,
                default_value: None,
                sym: None,
            },
        )
    }

    fn convert_compact_constructor_declaration(
        &mut self,
        decl: cst::CompactConstructorDeclaration<'_>,
        record_components: Option<&[cst::RecordComponent<'_>]>,
    ) -> TreeId {
        let syn = decl.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let mods =
            self.convert_modifier_list(syn, decl.modifiers(), flags::COMPACT_RECORD_CONSTRUCTOR);
        let pos = decl.name().map_or(node_pos, tok_pos);
        let params = record_components
            .map(|comps| {
                comps
                    .iter()
                    .map(|&comp| self.convert_record_component(comp, true))
                    .collect()
            })
            .unwrap_or_default();
        let body = decl.body().map(|b| self.convert_constructor_body(b));

        let init_name = self.ctx.names.init;
        self.alloc(
            pos,
            end_pos,
            TreeKind::MethodDecl {
                mods,
                name: init_name,
                restype: None,
                typarams: Vec::new(),
                recvparam: None,
                params,
                thrown: Vec::new(),
                body,
                default_value: None,
                sym: None,
            },
        )
    }

    fn convert_constructor_body(&mut self, body: cst::ConstructorBody<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(body.syntax());
        let pos = body.open_brace().map_or(node_pos, tok_pos);
        let close_pos = body.close_brace().map_or(end_pos, tok_pos);
        let mut stats = Vec::new();
        if let Some(entries) = body.entries() {
            for entry in entries.items() {
                match entry {
                    cst::ConstructorBodyEntry::ConstructorInvocation(inv) => {
                        stats.push(self.convert_constructor_invocation(inv));
                    }
                    cst::ConstructorBodyEntry::BlockStatement(stmt) => {
                        self.convert_block_statement(stmt, &mut stats);
                    }
                    cst::ConstructorBodyEntry::Bogus(b) => {
                        let err = self.erroneous_node(b.syntax());
                        let p = self.ctx.trees[err].pos;
                        let e = self.ctx.trees[err].end_pos;
                        stats.push(self.alloc(p, e, TreeKind::Exec { expr: err }));
                    }
                }
            }
        }
        self.alloc(
            pos,
            end_pos,
            TreeKind::Block {
                flags: 0,
                stats,
                endpos: close_pos,
            },
        )
    }

    fn convert_constructor_invocation(&mut self, inv: cst::ConstructorInvocation<'_>) -> TreeId {
        let (pos, end_pos) = node_span(inv.syntax());
        let typeargs = self.convert_type_argument_list(inv.type_arguments());
        let target_tok = inv.target();
        let target_name = match target_tok.map(tok_kind) {
            Some(K::ThisKw) => self.ctx.names._this,
            _ => self.ctx.names._super,
        };
        let target_pos = target_tok.map_or(pos, tok_pos);
        let target_end = target_tok.map_or(end_pos, tok_end);

        let meth = if let Some(qual) = inv.qualifier() {
            let selected = match qual {
                cst::ConstructorQualifier::Name(n) => self.convert_name(n),
                cst::ConstructorQualifier::QualifiedName(qn) => self.convert_qualified_name(qn),
                cst::ConstructorQualifier::Expression(e) => self.convert_expression(e),
            };
            let dot_pos = inv.dot().map_or(target_pos, tok_pos);
            self.alloc(
                dot_pos,
                target_end,
                TreeKind::Select {
                    selected,
                    name: target_name,
                    sym: None,
                },
            )
        } else {
            self.alloc(
                target_pos,
                target_end,
                TreeKind::Ident {
                    name: target_name,
                    sym: None,
                },
            )
        };

        let (args, apply_pos, apply_end) = match inv.arguments() {
            Some(arg_list) => {
                let (_, ae) = node_span(arg_list.syntax());
                let ap = arg_list.open_paren().map_or(target_pos, tok_pos);
                (self.convert_argument_list(arg_list), ap, ae)
            }
            None => (Vec::new(), target_pos, target_end),
        };

        let apply = self.alloc(
            apply_pos,
            apply_end,
            TreeKind::Apply {
                typeargs,
                meth,
                args,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        );
        self.alloc(pos, end_pos, TreeKind::Exec { expr: apply })
    }

    fn convert_formal_parameter_list(
        &mut self,
        list: Option<cst::FormalParameterList<'_>>,
    ) -> (Option<TreeId>, Vec<TreeId>) {
        let mut recvparam = None;
        let mut params = Vec::new();
        if let Some(list) = list {
            for elem in list.elements() {
                match elem {
                    ListElement::Item(cst::FormalParameterSyntax::ReceiverParameter(recv)) => {
                        recvparam = Some(self.convert_receiver_parameter(recv));
                    }
                    ListElement::Item(cst::FormalParameterSyntax::FormalParameter(param)) => {
                        params.push(self.convert_formal_parameter(param));
                    }
                    ListElement::Item(cst::FormalParameterSyntax::Bogus(b)) => {
                        params.push(self.erroneous_node(b.syntax()));
                    }
                    ListElement::Bogus(b) => params.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        (recvparam, params)
    }

    fn convert_formal_parameter(&mut self, param: cst::FormalParameter<'_>) -> TreeId {
        let syn = param.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let extra = flags::PARAMETER
            | if param.ellipsis().is_some() {
                flags::VARARGS
            } else {
                0
            };
        let mods = self.convert_parameter_modifier_list(syn, param.modifiers(), extra);
        let mut ty = match param.r#type() {
            Some(t) => self.convert_type(t),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };
        if let Some(ellipsis) = param.ellipsis() {
            let varargs_annos = self.convert_annotation_list(param.varargs_annotations(), true);
            ty = self.insert_annotations_to_most_inner(
                ty,
                varargs_annos,
                Some((tok_pos(ellipsis), tok_end(ellipsis))),
            );
            if Self::has_array_dimensions(param.dimensions()) {
                self.ctx.log.error(
                    param.name().map_or(tok_pos(ellipsis), tok_pos),
                    "compiler.err.varargs.and.old.array.syntax",
                    Vec::new(),
                    "legacy array notation not allowed on variable-arity parameter".to_owned(),
                );
            }
        }
        ty = self.apply_array_dimensions(ty, param.dimensions());
        let name_tok = param.name();
        let pos = name_tok.map_or(node_pos, tok_pos);
        if name_tok.is_some_and(|t| tok_kind(t) == K::UnderscoreKw) {
            self.ctx.log.error(
                pos,
                "compiler.err.use.of.underscore.not.allowed.non.variable",
                Vec::new(),
                "as of release 9, '_' is a keyword, and may not be used as an identifier"
                    .to_owned(),
            );
        }
        let name = name_tok.map_or(self.ctx.names.error, |t| self.var_name_token(t));

        self.alloc(
            pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype: Some(ty),
                init: None,
                sym: None,
            },
        )
    }

    fn convert_receiver_parameter(&mut self, recv: cst::ReceiverParameter<'_>) -> TreeId {
        let syn = recv.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let mut annotations = self.convert_annotation_list(recv.annotations(), false);
        let mut mod_flags = flags::PARAMETER;
        if let Some(m) = recv.modifiers() {
            let m_id = self.convert_parameter_modifier_list(syn, Some(m), flags::PARAMETER);
            if let TreeKind::Modifiers {
                flags: f,
                annotations: extra_annos,
            } = self.ctx.trees[m_id].kind.clone()
            {
                mod_flags |= f;
                annotations.extend(extra_annos);
            }
        }
        let mods_pos = annotations
            .first()
            .map_or(NOPOS, |&id| self.ctx.trees[id].pos);
        let mods_end = annotations
            .last()
            .map_or(NOPOS, |&id| self.ctx.trees[id].end_pos);
        let mods = self.alloc(
            mods_pos,
            mods_end,
            TreeKind::Modifiers {
                flags: mod_flags,
                annotations,
            },
        );

        let ty = match recv.r#type() {
            Some(t) => self.convert_type(t),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };

        let this_name = self.ctx.names._this;
        let this_tok = recv.this_keyword();
        let this_pos = this_tok.map_or(node_pos, tok_pos);
        let this_end = this_tok.map_or(end_pos, tok_end);

        let (pos, nameexpr) = if let Some(qual_tok) = recv.qualifier() {
            let qual = self.ident_tree(qual_tok);
            let dot_pos = recv.dot().map_or(this_pos, tok_pos);
            let sel = self.alloc(
                dot_pos,
                this_end,
                TreeKind::Select {
                    selected: qual,
                    name: this_name,
                    sym: None,
                },
            );
            (tok_pos(qual_tok), sel)
        } else {
            let ident = self.alloc(
                this_pos,
                this_end,
                TreeKind::Ident {
                    name: this_name,
                    sym: None,
                },
            );
            (this_pos, ident)
        };

        self.alloc(
            pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name: this_name,
                nameexpr: Some(nameexpr),
                vartype: Some(ty),
                init: None,
                sym: None,
            },
        )
    }

    // -------------------------------------------------------------------------
    // Statements
    // -------------------------------------------------------------------------

    fn convert_block(&mut self, block: cst::Block<'_>, blk_flags: u64) -> TreeId {
        let (node_pos, end_pos) = node_span(block.syntax());
        let pos = block.open_brace().map_or(node_pos, tok_pos);
        let close_pos = block.close_brace().map_or(end_pos, tok_pos);
        let mut stats = Vec::new();
        if let Some(list) = block.statements() {
            for elem in list.elements() {
                match elem {
                    ListElement::Item(stmt) => self.convert_block_statement(stmt, &mut stats),
                    ListElement::Bogus(b) => {
                        let err = self.erroneous_node(b);
                        let p = self.ctx.trees[err].pos;
                        let e = self.ctx.trees[err].end_pos;
                        stats.push(self.alloc(p, e, TreeKind::Exec { expr: err }));
                    }
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        self.alloc(
            pos,
            end_pos,
            TreeKind::Block {
                flags: blk_flags,
                stats,
                endpos: close_pos,
            },
        )
    }

    fn convert_block_statement(&mut self, stmt: cst::BlockStatement<'_>, out: &mut Vec<TreeId>) {
        let (_, stmt_end) = node_span(stmt.syntax());
        let Some(item) = stmt.item() else {
            return;
        };
        match item {
            cst::BlockItem::LocalVariableDeclaration(lvd) => {
                let start_len = out.len();
                self.convert_local_variable_declaration(lvd, out);
                if let Some(&last) = out.get(start_len..).and_then(|s| s.last()) {
                    self.ctx.trees[last].end_pos = stmt_end;
                }
            }
            cst::BlockItem::LocalClassOrInterfaceDeclaration(local_type) => {
                out.push(self.convert_local_type_declaration(local_type));
            }
            cst::BlockItem::Block(b) => out.push(self.convert_block(b, 0)),
            cst::BlockItem::EmptyStatement(s) => out.push(self.convert_empty_statement(s)),
            cst::BlockItem::LabeledStatement(s) => out.push(self.convert_labeled_statement(s)),
            cst::BlockItem::ExpressionStatement(s) => {
                out.push(self.convert_expression_statement(s))
            }
            cst::BlockItem::IfStatement(s) => out.push(self.convert_if_statement(s)),
            cst::BlockItem::AssertStatement(s) => out.push(self.convert_assert_statement(s)),
            cst::BlockItem::SwitchStatement(s) => out.push(self.convert_switch_statement(s)),
            cst::BlockItem::WhileStatement(s) => out.push(self.convert_while_statement(s)),
            cst::BlockItem::DoStatement(s) => out.push(self.convert_do_statement(s)),
            cst::BlockItem::ForStatement(s) => out.push(self.convert_for_statement(s)),
            cst::BlockItem::BreakStatement(s) => out.push(self.convert_break_statement(s)),
            cst::BlockItem::YieldStatement(s) => out.push(self.convert_yield_statement(s)),
            cst::BlockItem::ContinueStatement(s) => out.push(self.convert_continue_statement(s)),
            cst::BlockItem::ReturnStatement(s) => out.push(self.convert_return_statement(s)),
            cst::BlockItem::ThrowStatement(s) => out.push(self.convert_throw_statement(s)),
            cst::BlockItem::SynchronizedStatement(s) => {
                out.push(self.convert_synchronized_statement(s));
            }
            cst::BlockItem::TryStatement(s) => out.push(self.convert_try_statement(s)),
            cst::BlockItem::TryWithResourcesStatement(s) => {
                out.push(self.convert_try_with_resources_statement(s));
            }
            cst::BlockItem::Bogus(b) => {
                let err = self.erroneous_node(b.syntax());
                let p = self.ctx.trees[err].pos;
                let e = self.ctx.trees[err].end_pos;
                out.push(self.alloc(p, e, TreeKind::Exec { expr: err }));
            }
        }
    }

    fn convert_statement(&mut self, stmt: cst::Statement<'_>) -> TreeId {
        match stmt {
            cst::Statement::Block(b) => self.convert_block(b, 0),
            cst::Statement::EmptyStatement(s) => self.convert_empty_statement(s),
            cst::Statement::LabeledStatement(s) => self.convert_labeled_statement(s),
            cst::Statement::ExpressionStatement(s) => self.convert_expression_statement(s),
            cst::Statement::IfStatement(s) => self.convert_if_statement(s),
            cst::Statement::AssertStatement(s) => self.convert_assert_statement(s),
            cst::Statement::SwitchStatement(s) => self.convert_switch_statement(s),
            cst::Statement::WhileStatement(s) => self.convert_while_statement(s),
            cst::Statement::DoStatement(s) => self.convert_do_statement(s),
            cst::Statement::ForStatement(s) => self.convert_for_statement(s),
            cst::Statement::BreakStatement(s) => self.convert_break_statement(s),
            cst::Statement::YieldStatement(s) => self.convert_yield_statement(s),
            cst::Statement::ContinueStatement(s) => self.convert_continue_statement(s),
            cst::Statement::ReturnStatement(s) => self.convert_return_statement(s),
            cst::Statement::ThrowStatement(s) => self.convert_throw_statement(s),
            cst::Statement::SynchronizedStatement(s) => self.convert_synchronized_statement(s),
            cst::Statement::TryStatement(s) => self.convert_try_statement(s),
            cst::Statement::TryWithResourcesStatement(s) => {
                self.convert_try_with_resources_statement(s)
            }
            cst::Statement::Bogus(b) => {
                let err = self.erroneous_node(b.syntax());
                let p = self.ctx.trees[err].pos;
                let e = self.ctx.trees[err].end_pos;
                self.alloc(p, e, TreeKind::Exec { expr: err })
            }
        }
    }

    fn convert_local_variable_declaration(
        &mut self,
        lvd: cst::LocalVariableDeclaration<'_>,
        out: &mut Vec<TreeId>,
    ) {
        let syn = lvd.syntax();
        let Some(declarators) = lvd.declarators() else {
            out.push(self.erroneous_node(syn));
            return;
        };

        let is_var = matches!(lvd.r#type(), Some(cst::LocalVariableType::Token(_)));
        let items: Vec<cst::VariableDeclarator<'_>> = declarators
            .elements()
            .filter_map(|e| match e {
                ListElement::Item(d) => Some(d),
                _ => None,
            })
            .collect();

        for (idx, var_decl) in items.into_iter().enumerate() {
            let mods = self.convert_parameter_modifier_list(syn, lvd.modifiers(), 0);
            let base_type = match lvd.r#type() {
                Some(cst::LocalVariableType::Type(ty)) => Some(self.convert_type(ty)),
                Some(cst::LocalVariableType::Token(_)) => None,
                None => Some(self.erroneous_node(syn)),
            };
            let var_id =
                self.convert_variable_declarator(mods, base_type, var_decl, is_var, true, idx > 0);
            // Unnamed local variables in regular local declarations require an initializer.
            if let TreeKind::VarDecl { name, init, .. } = self.ctx.trees[var_id].kind
                && name == self.ctx.names.empty
                && init.is_none()
            {
                let err_pos = self.ctx.trees[var_id].end_pos;
                self.ctx.log.error(
                    err_pos,
                    "compiler.err.expected",
                    vec!["'='".to_owned()],
                    "'=' expected for unnamed variable declaration".to_owned(),
                );
            }
            out.push(var_id);
        }
    }

    fn convert_local_type_declaration(
        &mut self,
        decl: cst::LocalClassOrInterfaceDeclaration<'_>,
    ) -> TreeId {
        let (pos, end_pos) = node_span(decl.syntax());
        if self.local_type_depth >= MAX_LOCAL_TYPE_NESTING {
            self.ctx
                .log
                .unsupported(pos, "local class nesting exceeds maximum supported depth");
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.local_type_depth += 1;
        let res = match decl.declaration() {
            Some(cst::LocalTypeDeclaration::ClassDeclaration(c)) => {
                self.convert_class_declaration(c)
            }
            Some(cst::LocalTypeDeclaration::RecordDeclaration(r)) => {
                self.convert_record_declaration(r)
            }
            Some(cst::LocalTypeDeclaration::EnumDeclaration(e)) => self.convert_enum_declaration(e),
            Some(cst::LocalTypeDeclaration::InterfaceDeclaration(i)) => {
                self.convert_interface_declaration(i)
            }
            Some(cst::LocalTypeDeclaration::AnnotationInterfaceDeclaration(a)) => {
                self.convert_annotation_interface_declaration(a)
            }
            Some(cst::LocalTypeDeclaration::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous_node(decl.syntax()),
        };
        self.local_type_depth -= 1;
        res
    }

    fn convert_empty_statement(&mut self, stmt: cst::EmptyStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.semicolon().map_or(node_pos, tok_pos);
        self.alloc(pos, end_pos, TreeKind::Skip)
    }

    fn convert_labeled_statement(&mut self, stmt: cst::LabeledStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let label_tok = stmt.label();
        let pos = label_tok.map_or(node_pos, tok_pos);
        let label = label_tok.map_or(self.ctx.names.error, |t| self.ident_token(t));
        let body = match stmt.body() {
            Some(b) => self.convert_statement(b),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(pos, end_pos, TreeKind::LabeledStatement { label, body })
    }

    fn convert_expression_statement(&mut self, stmt: cst::ExpressionStatement<'_>) -> TreeId {
        let (pos, end_pos) = node_span(stmt.syntax());
        let expr = match stmt.expression() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(pos, end_pos, TreeKind::Exec { expr })
    }

    fn convert_if_statement(&mut self, stmt: cst::IfStatement<'_>) -> TreeId {
        let mut frames: Vec<(Pos, Pos, TreeId, TreeId)> = Vec::new();
        let mut cur = stmt;
        let mut tail_else: Option<TreeId> = None;
        loop {
            let (node_pos, end_pos) = node_span(cur.syntax());
            let pos = cur.if_keyword().map_or(node_pos, tok_pos);
            let inner_cond = match cur.condition() {
                Some(e) => self.convert_expression(e),
                None => self.erroneous(pos, end_pos, Vec::new()),
            };
            let cond = self.wrap_parens(cur.open_paren(), cur.close_paren(), inner_cond);
            let thenpart = match cur.then_branch() {
                Some(s) => self.convert_statement(s),
                None => self.erroneous(pos, end_pos, Vec::new()),
            };
            frames.push((pos, end_pos, cond, thenpart));
            match cur.else_branch() {
                Some(cst::Statement::IfStatement(next_if)) => {
                    cur = next_if;
                }
                Some(other) => {
                    tail_else = Some(self.convert_statement(other));
                    break;
                }
                None => break,
            }
        }
        let mut acc = tail_else;
        for (pos, end_pos, cond, thenpart) in frames.into_iter().rev() {
            acc = Some(self.alloc(
                pos,
                end_pos,
                TreeKind::If {
                    cond,
                    thenpart,
                    elsepart: acc,
                },
            ));
        }
        acc.unwrap()
    }

    fn convert_assert_statement(&mut self, stmt: cst::AssertStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.assert_keyword().map_or(node_pos, tok_pos);
        let cond = match stmt.condition() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let detail = stmt.message().map(|e| self.convert_expression(e));
        self.alloc(pos, end_pos, TreeKind::Assert { cond, detail })
    }

    fn convert_while_statement(&mut self, stmt: cst::WhileStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.while_keyword().map_or(node_pos, tok_pos);
        let inner_cond = match stmt.condition() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let cond = self.wrap_parens(stmt.open_paren(), stmt.close_paren(), inner_cond);
        let body = match stmt.body() {
            Some(s) => self.convert_statement(s),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(pos, end_pos, TreeKind::WhileLoop { cond, body })
    }

    fn convert_do_statement(&mut self, stmt: cst::DoStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.do_keyword().map_or(node_pos, tok_pos);
        let body = match stmt.body() {
            Some(s) => self.convert_statement(s),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let inner_cond = match stmt.condition() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let cond = self.wrap_parens(stmt.open_paren(), stmt.close_paren(), inner_cond);
        self.alloc(pos, end_pos, TreeKind::DoWhileLoop { body, cond })
    }

    fn convert_for_statement(&mut self, stmt: cst::ForStatement<'_>) -> TreeId {
        match stmt.form() {
            Some(cst::ForStatementForm::BasicForStatement(basic)) => {
                self.convert_basic_for_statement(basic)
            }
            Some(cst::ForStatementForm::EnhancedForStatement(enhanced)) => {
                self.convert_enhanced_for_statement(enhanced)
            }
            None => self.erroneous_node(stmt.syntax()),
        }
    }

    fn convert_basic_for_statement(&mut self, stmt: cst::BasicForStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.for_keyword().map_or(node_pos, tok_pos);

        let mut init = Vec::new();
        if let Some(initializer) = stmt.initializer()
            && let Some(val) = initializer.value()
        {
            match val {
                cst::ForInitializerValue::LocalVariableDeclaration(lvd) => {
                    self.convert_local_variable_declaration(lvd, &mut init);
                }
                cst::ForInitializerValue::StatementExpressionList(exprs) => {
                    self.convert_statement_expression_list(exprs, &mut init);
                }
            }
        }

        let cond = stmt.condition().map(|e| self.convert_expression(e));

        let mut step = Vec::new();
        if let Some(update) = stmt.update()
            && let Some(exprs) = update.expressions()
        {
            self.convert_statement_expression_list(exprs, &mut step);
        }

        let body = match stmt.body() {
            Some(s) => self.convert_statement(s),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };

        self.alloc(
            pos,
            end_pos,
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            },
        )
    }

    fn convert_statement_expression_list(
        &mut self,
        list: cst::StatementExpressionList<'_>,
        out: &mut Vec<TreeId>,
    ) {
        for elem in list.elements() {
            match elem {
                ListElement::Item(expr) => {
                    let (ep, ee) = node_span(expr.syntax());
                    let id = self.convert_expression(expr);
                    out.push(self.alloc(ep, ee, TreeKind::Exec { expr: id }));
                }
                ListElement::Bogus(b) => {
                    let err = self.erroneous_node(b);
                    let p = self.ctx.trees[err].pos;
                    let e = self.ctx.trees[err].end_pos;
                    out.push(self.alloc(p, e, TreeKind::Exec { expr: err }));
                }
                ListElement::Separator(_) | ListElement::Missing => {}
            }
        }
    }

    fn convert_enhanced_for_statement(&mut self, stmt: cst::EnhancedForStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.for_keyword().map_or(node_pos, tok_pos);

        let var = match stmt.variable() {
            Some(cst::EnhancedForVariableSyntax::EnhancedForVariable(v)) => {
                self.convert_enhanced_for_variable(v)
            }
            Some(cst::EnhancedForVariableSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let expr = match stmt.iterable() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let body = match stmt.body() {
            Some(s) => self.convert_statement(s),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };

        self.alloc(pos, end_pos, TreeKind::EnhancedForLoop { var, expr, body })
    }

    fn convert_enhanced_for_variable(&mut self, var: cst::EnhancedForVariable<'_>) -> TreeId {
        let syn = var.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let mods = self.convert_parameter_modifier_list(syn, var.modifiers(), 0);
        let name_tok = var.name();
        let pos = name_tok.map_or(node_pos, tok_pos);
        self.check_unnamed_with_brackets(name_tok, var.dimensions(), pos);
        let name = name_tok.map_or(self.ctx.names.error, |t| self.var_name_token(t));

        let vartype = match var.r#type() {
            Some(cst::EnhancedForVariableType::Token(_)) => {
                if var.dimensions().is_some() {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.var.not.allowed.array",
                        Vec::new(),
                        "'var' is not allowed as an element type of an array".to_owned(),
                    );
                }
                None
            }
            Some(cst::EnhancedForVariableType::Type(ty)) => {
                let base = self.convert_type(ty);
                Some(self.apply_array_dimensions(base, var.dimensions()))
            }
            None => Some(self.erroneous(node_pos, end_pos, Vec::new())),
        };

        self.alloc(
            pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype,
                init: None,
                sym: None,
            },
        )
    }

    fn convert_break_statement(&mut self, stmt: cst::BreakStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.break_keyword().map_or(node_pos, tok_pos);
        let label = stmt.label().map(|t| self.ident_token(t));
        self.alloc(
            pos,
            end_pos,
            TreeKind::Break {
                label,
                target: None,
            },
        )
    }

    fn convert_continue_statement(&mut self, stmt: cst::ContinueStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.continue_keyword().map_or(node_pos, tok_pos);
        let label = stmt.label().map(|t| self.ident_token(t));
        self.alloc(
            pos,
            end_pos,
            TreeKind::Continue {
                label,
                target: None,
            },
        )
    }

    fn convert_yield_statement(&mut self, stmt: cst::YieldStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.yield_keyword().map_or(node_pos, tok_pos);
        let value = match stmt.expression() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(
            pos,
            end_pos,
            TreeKind::Yield {
                value,
                target: None,
            },
        )
    }

    fn convert_return_statement(&mut self, stmt: cst::ReturnStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.return_keyword().map_or(node_pos, tok_pos);
        let expr = stmt.expression().map(|e| self.convert_expression(e));
        self.alloc(pos, end_pos, TreeKind::Return { expr })
    }

    fn convert_throw_statement(&mut self, stmt: cst::ThrowStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.throw_keyword().map_or(node_pos, tok_pos);
        let expr = match stmt.expression() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(pos, end_pos, TreeKind::Throw { expr })
    }

    fn convert_synchronized_statement(&mut self, stmt: cst::SynchronizedStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.synchronized_keyword().map_or(node_pos, tok_pos);
        let inner = match stmt.expression() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let lock = self.wrap_parens(stmt.open_paren(), stmt.close_paren(), inner);
        let body = match stmt.body() {
            Some(b) => self.convert_block(b, 0),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(pos, end_pos, TreeKind::Synchronized { lock, body })
    }

    fn convert_try_statement(&mut self, stmt: cst::TryStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.try_keyword().map_or(node_pos, tok_pos);
        let body = match stmt.body() {
            Some(b) => self.convert_block(b, 0),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let catchers = self.convert_catch_clause_list(stmt.catches());
        let finalizer = stmt
            .finally()
            .and_then(cst::FinallyClause::body)
            .map(|b| self.convert_block(b, 0));

        self.alloc(
            pos,
            end_pos,
            TreeKind::Try {
                resources: Vec::new(),
                body,
                catchers,
                finalizer,
                finally_can_complete_normally: false,
            },
        )
    }

    fn convert_try_with_resources_statement(
        &mut self,
        stmt: cst::TryWithResourcesStatement<'_>,
    ) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.try_keyword().map_or(node_pos, tok_pos);

        let mut resources = Vec::new();
        if let Some(spec) = stmt.resources()
            && let Some(res_list) = spec.resources()
        {
            for elem in res_list.elements() {
                match elem {
                    ListElement::Item(res) => {
                        resources.push(self.convert_resource(res));
                    }
                    ListElement::Bogus(b) => resources.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }

        let body = match stmt.body() {
            Some(b) => self.convert_block(b, 0),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let catchers = self.convert_catch_clause_list(stmt.catches());
        let finalizer = stmt
            .finally()
            .and_then(cst::FinallyClause::body)
            .map(|b| self.convert_block(b, 0));

        self.alloc(
            pos,
            end_pos,
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                finally_can_complete_normally: false,
            },
        )
    }

    fn convert_resource(&mut self, res: cst::Resource<'_>) -> TreeId {
        match res.value() {
            Some(cst::ResourceValueSyntax::ResourceVariableDeclaration(decl)) => {
                let syn = decl.syntax();
                let (node_pos, end_pos) = node_span(syn);
                let mods = self.convert_parameter_modifier_list(syn, decl.modifiers(), 0);
                let name_tok = decl.name();
                let pos = name_tok.map_or(node_pos, tok_pos);
                self.check_unnamed_with_brackets(name_tok, decl.dimensions(), pos);
                let name = name_tok.map_or(self.ctx.names.error, |t| self.var_name_token(t));
                let vartype = match decl.r#type() {
                    Some(cst::ResourceVariableType::Token(_)) => {
                        if decl.dimensions().is_some() {
                            self.ctx.log.error(
                                pos,
                                "compiler.err.var.not.allowed.array",
                                Vec::new(),
                                "'var' is not allowed as an element type of an array".to_owned(),
                            );
                        }
                        None
                    }
                    Some(cst::ResourceVariableType::Type(ty)) => {
                        let base = self.convert_type(ty);
                        Some(self.apply_array_dimensions(base, decl.dimensions()))
                    }
                    None => Some(self.erroneous(node_pos, end_pos, Vec::new())),
                };
                let init = decl
                    .initializer()
                    .map(|i| self.convert_variable_initializer(i));
                self.alloc(
                    pos,
                    end_pos,
                    TreeKind::VarDecl {
                        mods,
                        name,
                        nameexpr: None,
                        vartype,
                        init,
                        sym: None,
                    },
                )
            }
            Some(cst::ResourceValueSyntax::VariableAccess(acc)) => match acc.expression() {
                Some(cst::VariableAccessExpression::NameExpression(n)) => {
                    self.convert_name_expression(n)
                }
                Some(cst::VariableAccessExpression::FieldAccessExpression(f)) => {
                    self.convert_field_access_expression(f)
                }
                None => self.erroneous_node(acc.syntax()),
            },
            Some(cst::ResourceValueSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous_node(res.syntax()),
        }
    }

    fn convert_catch_clause_list(&mut self, list: Option<cst::CatchClauseList<'_>>) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(list) = list {
            for elem in list.elements() {
                match elem {
                    ListElement::Item(clause) => out.push(self.convert_catch_clause(clause)),
                    ListElement::Bogus(b) => out.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        out
    }

    fn convert_catch_clause(&mut self, clause: cst::CatchClause<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(clause.syntax());
        let pos = clause.catch_keyword().map_or(node_pos, tok_pos);
        let param = match clause.parameter() {
            Some(p) => self.convert_catch_parameter(p),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let body = match clause.body() {
            Some(b) => self.convert_block(b, 0),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(pos, end_pos, TreeKind::Catch { param, body })
    }

    fn convert_catch_parameter(&mut self, param: cst::CatchParameter<'_>) -> TreeId {
        let syn = param.syntax();
        let (node_pos, end_pos) = node_span(syn);
        let mods = self.convert_parameter_modifier_list(syn, param.modifiers(), flags::PARAMETER);
        let ty = match param.types().and_then(cst::CatchTypeList::types) {
            Some(cst::CatchParameterTypes::ClassType(ct)) => self.convert_class_type(ct),
            Some(cst::CatchParameterTypes::UnionType(ut)) => self.convert_union_type(ut),
            Some(cst::CatchParameterTypes::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };
        let vartype = self.apply_array_dimensions(ty, param.dimensions());
        let name_tok = param.name();
        let pos = name_tok.map_or(node_pos, tok_pos);
        let name = name_tok.map_or(self.ctx.names.error, |t| self.var_name_token(t));

        self.alloc(
            pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype: Some(vartype),
                init: None,
                sym: None,
            },
        )
    }

    // -------------------------------------------------------------------------
    // Switch statements & switch expressions
    // -------------------------------------------------------------------------

    fn convert_switch_statement(&mut self, stmt: cst::SwitchStatement<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(stmt.syntax());
        let pos = stmt.switch_keyword().map_or(node_pos, tok_pos);
        let inner = match stmt.selector() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let selector = self.wrap_parens(stmt.open_paren(), stmt.close_paren(), inner);
        let cases = stmt
            .body()
            .map_or_else(Vec::new, |b| self.convert_switch_block(b, false));
        self.alloc(
            pos,
            end_pos,
            TreeKind::Switch {
                selector,
                cases,
                has_total_pattern: false,
                pattern_switch: false,
            },
        )
    }

    fn convert_switch_expression(&mut self, expr: cst::SwitchExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let pos = expr.switch_keyword().map_or(node_pos, tok_pos);
        let inner = match expr.selector() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let selector = self.wrap_parens(expr.open_paren(), expr.close_paren(), inner);
        let cases = expr
            .body()
            .map_or_else(Vec::new, |b| self.convert_switch_block(b, true));
        self.alloc(
            pos,
            end_pos,
            TreeKind::SwitchExpression {
                selector,
                cases,
                has_total_pattern: false,
                pattern_switch: false,
                poly_kind: PolyKind::Standalone,
            },
        )
    }

    fn convert_switch_block(&mut self, block: cst::SwitchBlock<'_>, is_expr: bool) -> Vec<TreeId> {
        let mut cases = Vec::new();
        let mut first_kind: Option<CaseKind> = None;
        if let Some(entries) = block.entries() {
            for entry in entries.items() {
                match entry {
                    cst::SwitchEntrySyntax::SwitchBlockStatementGroup(group) => {
                        if first_kind == Some(CaseKind::Rule) {
                            let (epos, _) = node_span(group.syntax());
                            self.ctx.log.error(
                                epos,
                                "compiler.err.switch.mixing.case.types",
                                Vec::new(),
                                "different case kinds used in the switch".to_owned(),
                            );
                        } else if first_kind.is_none() {
                            first_kind = Some(CaseKind::Statement);
                        }
                        self.convert_switch_group(group, &mut cases);
                    }
                    cst::SwitchEntrySyntax::SwitchRule(rule) => {
                        if first_kind == Some(CaseKind::Statement) {
                            let (epos, _) = node_span(rule.syntax());
                            self.ctx.log.error(
                                epos,
                                "compiler.err.switch.mixing.case.types",
                                Vec::new(),
                                "different case kinds used in the switch".to_owned(),
                            );
                        } else if first_kind.is_none() {
                            first_kind = Some(CaseKind::Rule);
                        }
                        cases.push(self.convert_switch_rule(rule, is_expr));
                    }
                    cst::SwitchEntrySyntax::Bogus(b) => {
                        cases.push(self.erroneous_node(b.syntax()));
                    }
                }
            }
        }
        cases
    }

    fn convert_switch_group(
        &mut self,
        group: cst::SwitchBlockStatementGroup<'_>,
        out: &mut Vec<TreeId>,
    ) {
        let (_, group_end) = node_span(group.syntax());
        let mut label_nodes = Vec::new();
        if let Some(list) = group.labels() {
            for elem in list.elements() {
                if let ListElement::Item(label) = elem {
                    label_nodes.push(label);
                }
            }
        }

        let mut stmts = Vec::new();
        if let Some(stmt_list) = group.statements() {
            for elem in stmt_list.elements() {
                match elem {
                    ListElement::Item(s) => self.convert_block_statement(s, &mut stmts),
                    ListElement::Bogus(b) => {
                        let err = self.erroneous_node(b);
                        let p = self.ctx.trees[err].pos;
                        let e = self.ctx.trees[err].end_pos;
                        stmts.push(self.alloc(p, e, TreeKind::Exec { expr: err }));
                    }
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }

        let count = label_nodes.len();
        for (idx, label) in label_nodes.into_iter().enumerate() {
            let (lpos, lend) = node_span(label.syntax());
            let (case_labels, guard) = self.convert_switch_label(label);
            let is_last = idx + 1 == count;
            let case_stats = if is_last {
                std::mem::take(&mut stmts)
            } else {
                Vec::new()
            };
            let end_pos = if is_last { group_end } else { lend };
            out.push(self.alloc(
                lpos,
                end_pos,
                TreeKind::Case {
                    case_kind: CaseKind::Statement,
                    labels: case_labels,
                    guard,
                    stats: case_stats,
                    completes_normally: false,
                },
            ));
        }
    }

    fn convert_switch_rule(&mut self, rule: cst::SwitchRule<'_>, is_expr: bool) -> TreeId {
        let (pos, end_pos) = node_span(rule.syntax());
        let (labels, guard) = match rule.label() {
            Some(l) => self.convert_switch_label(l),
            None => (Vec::new(), None),
        };
        let stats = match rule.body() {
            Some(cst::SwitchRuleBody::Block(b)) => vec![self.convert_block(b, 0)],
            Some(cst::SwitchRuleBody::ThrowStatement(t)) => {
                vec![self.convert_throw_statement(t)]
            }
            Some(cst::SwitchRuleBody::Expression(e)) => {
                let (ep, ee) = node_span(e.syntax());
                let expr_id = self.convert_expression(e);
                let stmt_end = rule.semicolon().map_or(ee, tok_end);
                if is_expr {
                    vec![self.alloc(
                        ep,
                        stmt_end,
                        TreeKind::Yield {
                            value: expr_id,
                            target: None,
                        },
                    )]
                } else {
                    vec![self.alloc(ep, stmt_end, TreeKind::Exec { expr: expr_id })]
                }
            }
            None => Vec::new(),
        };

        self.alloc(
            pos,
            end_pos,
            TreeKind::Case {
                case_kind: CaseKind::Rule,
                labels,
                guard,
                stats,
                completes_normally: false,
            },
        )
    }

    fn convert_switch_label(
        &mut self,
        label: cst::SwitchLabel<'_>,
    ) -> (Vec<TreeId>, Option<TreeId>) {
        let mut labels = Vec::new();
        if let Some(kw) = label.keyword()
            && tok_kind(kw) == K::DefaultKw
        {
            labels.push(self.alloc(tok_pos(kw), tok_end(kw), TreeKind::DefaultCaseLabel));
        } else if let Some(items) = label.items() {
            for elem in items.elements() {
                match elem {
                    ListElement::Item(cst::SwitchLabelItem::CaseConstant(c)) => {
                        let (cp, ce) = node_span(c.syntax());
                        let expr = match c.expression() {
                            Some(e) => self.convert_expression(e),
                            None => self.erroneous(cp, ce, Vec::new()),
                        };
                        labels.push(self.alloc(cp, ce, TreeKind::ConstantCaseLabel { expr }));
                    }
                    ListElement::Item(cst::SwitchLabelItem::CasePattern(p)) => {
                        let (pp, pe) = node_span(p.syntax());
                        let pat = match p.pattern() {
                            Some(pat) => self.convert_pattern(pat, false),
                            None => self.erroneous(pp, pe, Vec::new()),
                        };
                        labels.push(self.alloc(pp, pe, TreeKind::PatternCaseLabel { pat }));
                    }
                    ListElement::Item(cst::SwitchLabelItem::Token(tok)) => {
                        if tok_kind(tok) == K::DefaultKw {
                            labels.push(self.alloc(
                                tok_pos(tok),
                                tok_end(tok),
                                TreeKind::DefaultCaseLabel,
                            ));
                        }
                    }
                    ListElement::Item(cst::SwitchLabelItem::Bogus(b)) => {
                        let err = self.erroneous_node(b.syntax());
                        let p = self.ctx.trees[err].pos;
                        let e = self.ctx.trees[err].end_pos;
                        labels.push(self.alloc(p, e, TreeKind::ConstantCaseLabel { expr: err }));
                    }
                    ListElement::Bogus(b) => {
                        let err = self.erroneous_node(b);
                        let p = self.ctx.trees[err].pos;
                        let e = self.ctx.trees[err].end_pos;
                        labels.push(self.alloc(p, e, TreeKind::ConstantCaseLabel { expr: err }));
                    }
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }

        let guard = label.guard().map(|g| match g {
            cst::SwitchGuardSyntax::Guard(guard) => {
                let expr = match guard.condition() {
                    Some(e) => self.convert_expression(e),
                    None => self.erroneous_node(guard.syntax()),
                };
                if guard.open_paren().is_some() {
                    self.wrap_parens(guard.open_paren(), guard.close_paren(), expr)
                } else {
                    expr
                }
            }
            cst::SwitchGuardSyntax::Bogus(b) => self.erroneous_node(b.syntax()),
        });

        (labels, guard)
    }

    // -------------------------------------------------------------------------
    // Patterns
    // -------------------------------------------------------------------------

    fn convert_pattern(&mut self, pattern: cst::Pattern<'_>, allow_var: bool) -> TreeId {
        match pattern {
            cst::Pattern::MatchAllPattern(any) => {
                let (node_pos, end_pos) = node_span(any.syntax());
                let pos = any.underscore().map_or(node_pos, tok_pos);
                self.alloc(pos, end_pos, TreeKind::AnyPattern)
            }
            cst::Pattern::TypePattern(tp) => self.convert_type_pattern(tp, allow_var),
            cst::Pattern::RecordPattern(rp) => self.convert_record_pattern(rp),
            cst::Pattern::Bogus(b) => self.erroneous_node(b.syntax()),
        }
    }

    fn convert_type_pattern(&mut self, tp: cst::TypePattern<'_>, allow_var: bool) -> TreeId {
        let syn = tp.syntax();
        let (pos, end_pos) = node_span(syn);
        let mods = self.convert_parameter_modifier_list(syn, tp.modifiers(), 0);

        let is_var = allow_var
            && tp.dimensions().is_none()
            && matches!(tp.r#type(), Some(cst::TypePatternType::ClassType(ct)) if is_plain_var_class_type(ct));

        let vartype = if is_var {
            None
        } else {
            let base = match tp.r#type() {
                Some(cst::TypePatternType::PrimitiveType(pt)) => self.convert_primitive_type(pt),
                Some(cst::TypePatternType::ClassType(ct)) => self.convert_class_type(ct),
                Some(cst::TypePatternType::ArrayType(at)) => self.convert_array_type(at),
                Some(cst::TypePatternType::Bogus(b)) => self.erroneous_node(b.syntax()),
                None => self.erroneous(pos, end_pos, Vec::new()),
            };
            Some(self.apply_array_dimensions(base, tp.dimensions()))
        };

        let name_tok = tp.name();
        let var_pos = name_tok.map_or(pos, tok_pos);
        let name = name_tok.map_or(self.ctx.names.error, |t| self.var_name_token(t));

        let var = self.alloc(
            var_pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype,
                init: None,
                sym: None,
            },
        );
        self.alloc(pos, end_pos, TreeKind::BindingPattern { var })
    }

    fn convert_record_pattern(&mut self, rp: cst::RecordPattern<'_>) -> TreeId {
        let (pos, end_pos) = node_span(rp.syntax());
        let deconstructor = match rp.r#type() {
            Some(cst::RecordPatternType::ClassType(ct)) => self.convert_class_type(ct),
            Some(cst::RecordPatternType::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let mut nested = Vec::new();
        if let Some(comps) = rp.components() {
            for elem in comps.elements() {
                match elem {
                    ListElement::Item(cp) => match cp.pattern() {
                        Some(p) => nested.push(self.convert_pattern(p, true)),
                        None => nested.push(self.erroneous_node(cp.syntax())),
                    },
                    ListElement::Bogus(b) => nested.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        self.alloc(
            pos,
            end_pos,
            TreeKind::RecordPattern {
                deconstructor,
                nested,
                record: None,
                full_component_types: Vec::new(),
            },
        )
    }

    // -------------------------------------------------------------------------
    // Types & names
    // -------------------------------------------------------------------------

    fn convert_type(&mut self, ty: cst::Type<'_>) -> TreeId {
        match ty {
            cst::Type::PrimitiveType(pt) => self.convert_primitive_type(pt),
            cst::Type::VoidType(vt) => self.convert_void_type(vt),
            cst::Type::ClassType(ct) => self.convert_class_type(ct),
            cst::Type::ArrayType(at) => self.convert_array_type(at),
            cst::Type::IntersectionType(it) => self.convert_intersection_type(it),
            cst::Type::UnionType(ut) => self.convert_union_type(ut),
            cst::Type::WildcardType(wt) => self.convert_wildcard_type(wt),
            cst::Type::Bogus(b) => self.erroneous_node(b.syntax()),
        }
    }

    fn convert_primitive_type(&mut self, pt: cst::PrimitiveType<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(pt.syntax());
        let kw = pt.keyword();
        let kw_pos = kw.map_or(node_pos, tok_pos);
        let kw_end = kw.map_or(end_pos, tok_end);
        let typetag = match kw.map(tok_kind) {
            Some(K::BooleanKw) => TypeTag::Boolean,
            Some(K::ByteKw) => TypeTag::Byte,
            Some(K::CharKw) => TypeTag::Char,
            Some(K::ShortKw) => TypeTag::Short,
            Some(K::IntKw) => TypeTag::Int,
            Some(K::LongKw) => TypeTag::Long,
            Some(K::FloatKw) => TypeTag::Float,
            Some(K::DoubleKw) => TypeTag::Double,
            _ => TypeTag::Error,
        };
        let base = self.alloc(kw_pos, kw_end, TreeKind::TypeIdent { typetag });
        let annos = self.convert_annotation_list(pt.annotations(), true);
        if annos.is_empty() {
            base
        } else {
            let anno_pos = self.ctx.trees[annos[0]].pos;
            self.alloc(
                anno_pos,
                end_pos,
                TreeKind::AnnotatedType {
                    annotations: annos,
                    underlying_type: base,
                },
            )
        }
    }

    fn convert_void_type(&mut self, vt: cst::VoidType<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(vt.syntax());
        let pos = vt.void_keyword().map_or(node_pos, tok_pos);
        self.alloc(
            pos,
            end_pos,
            TreeKind::TypeIdent {
                typetag: TypeTag::Void,
            },
        )
    }

    fn convert_class_type(&mut self, ct: cst::ClassType<'_>) -> TreeId {
        let Some(segments) = ct.segments() else {
            return self.erroneous_node(ct.syntax());
        };

        let mut current: Option<TreeId> = None;
        let mut pending_dot: Option<Pos> = None;

        for elem in segments.elements() {
            match elem {
                ListElement::Separator(dot) => {
                    pending_dot = Some(tok_pos(dot));
                }
                ListElement::Item(seg) => {
                    let seg_annos = self.convert_annotation_list(seg.annotations(), true);
                    let mut expr = self.convert_class_type_segment_name(
                        current,
                        pending_dot.take(),
                        seg_annos,
                        seg.name(),
                        seg.syntax(),
                    );
                    if let Some(ta) = seg.type_arguments() {
                        let (ta_pos, ta_end) = node_span(ta.syntax());
                        let open_pos = ta.open_angle().map_or(ta_pos, tok_pos);
                        let arguments = self.convert_type_argument_list(Some(ta));
                        expr = self.alloc(
                            open_pos,
                            ta_end,
                            TreeKind::TypeApply {
                                clazz: expr,
                                arguments,
                            },
                        );
                    }
                    current = Some(expr);
                }
                ListElement::Bogus(b) => {
                    current = Some(self.erroneous_node(b));
                    pending_dot = None;
                }
                ListElement::Missing => {}
            }
        }

        current.unwrap_or_else(|| self.erroneous_node(ct.syntax()))
    }

    fn convert_class_type_segment_name(
        &mut self,
        prefix: Option<TreeId>,
        dot_pos: Option<Pos>,
        leading_annos: Vec<TreeId>,
        name: Option<cst::NameSyntax<'_>>,
        fallback_node: SyntaxNode<'_>,
    ) -> TreeId {
        match name {
            Some(cst::NameSyntax::Name(n)) => {
                let tok = n.identifier();
                let mut expr = match (prefix, tok) {
                    (Some(selected), Some(t)) => {
                        let id_name = self.ident_token(t);
                        let p = dot_pos.unwrap_or_else(|| tok_pos(t));
                        self.alloc(
                            p,
                            tok_end(t),
                            TreeKind::Select {
                                selected,
                                name: id_name,
                                sym: None,
                            },
                        )
                    }
                    (None, Some(t)) => self.ident_tree(t),
                    _ => self.erroneous_node(n.syntax()),
                };
                if !leading_annos.is_empty() {
                    let ap = self.ctx.trees[leading_annos[0]].pos;
                    let ep = self.ctx.trees[expr].end_pos;
                    expr = self.alloc(
                        ap,
                        ep,
                        TreeKind::AnnotatedType {
                            annotations: leading_annos,
                            underlying_type: expr,
                        },
                    );
                }
                expr
            }
            Some(cst::NameSyntax::QualifiedName(qn)) => {
                let mut cur = prefix;
                let mut cur_dot = dot_pos;
                let mut first_annos = leading_annos;

                if let Some(first_seg) = qn.first_segment() {
                    let mut seg_annos = first_annos;
                    first_annos = Vec::new();
                    seg_annos.extend(self.convert_annotation_list(first_seg.annotations(), true));
                    cur = Some(self.append_qualified_segment(
                        cur,
                        cur_dot.take(),
                        seg_annos,
                        first_seg,
                    ));
                }

                if let Some(dot) = qn.first_dot() {
                    cur_dot = Some(tok_pos(dot));
                }

                if let Some(rem) = qn.remaining_segments() {
                    for elem in rem.elements() {
                        match elem {
                            ListElement::Separator(dot) => cur_dot = Some(tok_pos(dot)),
                            ListElement::Item(seg) => {
                                let mut seg_annos = std::mem::take(&mut first_annos);
                                seg_annos
                                    .extend(self.convert_annotation_list(seg.annotations(), true));
                                cur = Some(self.append_qualified_segment(
                                    cur,
                                    cur_dot.take(),
                                    seg_annos,
                                    seg,
                                ));
                            }
                            ListElement::Bogus(b) => {
                                cur = Some(self.erroneous_node(b));
                                cur_dot = None;
                            }
                            ListElement::Missing => {}
                        }
                    }
                }

                cur.unwrap_or_else(|| self.erroneous_node(qn.syntax()))
            }
            Some(cst::NameSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous_node(fallback_node),
        }
    }

    fn append_qualified_segment(
        &mut self,
        prefix: Option<TreeId>,
        dot_pos: Option<Pos>,
        annos: Vec<TreeId>,
        seg: cst::QualifiedNameSegmentNode<'_>,
    ) -> TreeId {
        let mut expr = match (prefix, seg.identifier()) {
            (Some(selected), Some(t)) => {
                let name = self.ident_token(t);
                let p = dot_pos.unwrap_or_else(|| tok_pos(t));
                self.alloc(
                    p,
                    tok_end(t),
                    TreeKind::Select {
                        selected,
                        name,
                        sym: None,
                    },
                )
            }
            (None, Some(t)) => self.ident_tree(t),
            _ => self.erroneous_node(seg.syntax()),
        };

        if !annos.is_empty() {
            let ap = self.ctx.trees[annos[0]].pos;
            let ep = self.ctx.trees[expr].end_pos;
            expr = self.alloc(
                ap,
                ep,
                TreeKind::AnnotatedType {
                    annotations: annos,
                    underlying_type: expr,
                },
            );
        }
        expr
    }

    fn convert_array_type(&mut self, at: cst::ArrayType<'_>) -> TreeId {
        let base = match at.element_type() {
            Some(cst::ArrayElementType::PrimitiveType(pt)) => self.convert_primitive_type(pt),
            Some(cst::ArrayElementType::ClassType(ct)) => self.convert_class_type(ct),
            None => self.erroneous_node(at.syntax()),
        };
        self.apply_array_dimensions(base, at.dimensions())
    }

    fn apply_array_dimensions(
        &mut self,
        mut ty: TreeId,
        dims: Option<cst::ArrayDimensions<'_>>,
    ) -> TreeId {
        let Some(dims) = dims else {
            return ty;
        };
        let dim_nodes: Vec<cst::ArrayDimension<'_>> = dims
            .elements()
            .filter_map(|e| match e {
                ListElement::Item(d) => Some(d),
                _ => None,
            })
            .collect();
        ty = self.apply_array_dimension_slice(ty, &dim_nodes);
        ty
    }

    /// Wrap `ty` in `TypeArray` (and optional `AnnotatedType`) in right-to-left
    /// dimension order, matching `JavacParser.bracketsOptCont`.
    fn apply_array_dimension_slice(
        &mut self,
        mut ty: TreeId,
        dims: &[cst::ArrayDimension<'_>],
    ) -> TreeId {
        for &dim in dims.iter().rev() {
            let (dpos, dend) = node_span(dim.syntax());
            let lbrack_pos = dim.open_bracket().map_or(dpos, tok_pos);
            let rbrack_end = dim.close_bracket().map_or(dend, tok_end);
            ty = self.alloc(lbrack_pos, rbrack_end, TreeKind::TypeArray { elemtype: ty });
            let annos = self.convert_annotation_list(dim.annotations(), true);
            if !annos.is_empty() {
                ty = self.alloc(
                    lbrack_pos,
                    rbrack_end,
                    TreeKind::AnnotatedType {
                        annotations: annos,
                        underlying_type: ty,
                    },
                );
            }
        }
        ty
    }

    /// Match `JavacParser.insertAnnotationsToMostInner`: walk down any outer
    /// `TypeArray`s, optionally create a new `TypeArray` level (for varargs),
    /// and attach type annotations to the leftmost inner type.
    fn insert_annotations_to_most_inner(
        &mut self,
        ty: TreeId,
        annos: Vec<TreeId>,
        new_array_span: Option<(Pos, Pos)>,
    ) -> TreeId {
        let mut most_inner_type = ty;
        let mut most_inner_array: Option<TreeId> = None;

        loop {
            let unwrapped = self.unwrap_annotated(most_inner_type);
            if let TreeKind::TypeArray { elemtype } = self.ctx.trees[unwrapped].kind {
                most_inner_array = Some(unwrapped);
                most_inner_type = elemtype;
            } else {
                break;
            }
        }

        if let Some((pos, end_pos)) = new_array_span {
            most_inner_type = self.alloc(
                pos,
                end_pos,
                TreeKind::TypeArray {
                    elemtype: most_inner_type,
                },
            );
        }

        let mut replacement = most_inner_type;
        if !annos.is_empty() {
            let anno_pos = self.ctx.trees[annos[0]].pos;
            let mut cur = most_inner_type;
            let mut last_to_modify: Option<TreeId> = None;

            loop {
                let unwrapped = self.unwrap_annotated(cur);
                match self.ctx.trees[unwrapped].kind {
                    TreeKind::Select { selected, .. } => {
                        last_to_modify = Some(unwrapped);
                        cur = selected;
                    }
                    TreeKind::TypeApply { clazz, .. } => {
                        last_to_modify = Some(unwrapped);
                        cur = clazz;
                    }
                    _ => break,
                }
            }

            let cur_end = self.ctx.trees[cur].end_pos;
            let annotated = self.alloc(
                anno_pos,
                cur_end,
                TreeKind::AnnotatedType {
                    annotations: annos,
                    underlying_type: cur,
                },
            );

            if let Some(parent) = last_to_modify {
                match &mut self.ctx.trees[parent].kind {
                    TreeKind::TypeApply { clazz, .. } => *clazz = annotated,
                    TreeKind::Select { selected, .. } => *selected = annotated,
                    _ => {}
                }
            } else {
                replacement = annotated;
            }
        }

        if let Some(arr_id) = most_inner_array {
            if let TreeKind::TypeArray { elemtype } = &mut self.ctx.trees[arr_id].kind {
                *elemtype = replacement;
            }
            ty
        } else {
            replacement
        }
    }

    fn unwrap_annotated(&self, mut id: TreeId) -> TreeId {
        while let TreeKind::AnnotatedType {
            underlying_type, ..
        } = self.ctx.trees[id].kind
        {
            id = underlying_type;
        }
        id
    }

    fn convert_intersection_type(&mut self, it: cst::IntersectionType<'_>) -> TreeId {
        let (pos, end_pos) = node_span(it.syntax());
        let mut bounds = Vec::new();
        if let Some(first) = it.first_type() {
            bounds.push(self.convert_type(first));
        }
        if let Some(rem) = it.remaining_types() {
            for elem in rem.elements() {
                match elem {
                    ListElement::Item(ty) => bounds.push(self.convert_type(ty)),
                    ListElement::Bogus(b) => bounds.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        self.alloc(pos, end_pos, TreeKind::TypeIntersection { bounds })
    }

    fn convert_union_type(&mut self, ut: cst::UnionType<'_>) -> TreeId {
        let (pos, end_pos) = node_span(ut.syntax());
        let mut alternatives = Vec::new();
        if let Some(first) = ut.first_type() {
            alternatives.push(self.convert_type(first));
        }
        if let Some(rem) = ut.remaining_types() {
            for elem in rem.elements() {
                match elem {
                    ListElement::Item(ty) => alternatives.push(self.convert_type(ty)),
                    ListElement::Bogus(b) => alternatives.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        self.alloc(pos, end_pos, TreeKind::TypeUnion { alternatives })
    }

    fn convert_wildcard_type(&mut self, wt: cst::WildcardType<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(wt.syntax());
        let pos = wt.question().map_or(node_pos, tok_pos);
        let kind = match wt.bound_keyword().map(tok_kind) {
            Some(K::ExtendsKw) => BoundKind::Extends,
            Some(K::SuperKw) => BoundKind::Super,
            _ => BoundKind::Unbound,
        };
        let inner = wt.bound().map(|b| self.convert_type(b));
        self.alloc(pos, end_pos, TreeKind::Wildcard { kind, inner })
    }

    fn convert_type_argument_list(
        &mut self,
        list: Option<cst::TypeArgumentList<'_>>,
    ) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(list) = list
            && let Some(args) = list.arguments()
        {
            for elem in args.elements() {
                match elem {
                    ListElement::Item(arg) => out.push(self.convert_type_argument(arg)),
                    ListElement::Bogus(b) => out.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        out
    }

    fn convert_type_argument(&mut self, arg: cst::TypeArgument<'_>) -> TreeId {
        let annos = self.convert_annotation_list(arg.annotations(), true);
        let ty = match arg.r#type() {
            Some(t) => self.convert_type(t),
            None => self.erroneous_node(arg.syntax()),
        };
        if annos.is_empty() {
            return ty;
        }
        if matches!(self.ctx.trees[ty].kind, TreeKind::Wildcard { .. }) {
            let ap = self.ctx.trees[annos[0]].pos;
            let ep = self.ctx.trees[ty].end_pos;
            self.alloc(
                ap,
                ep,
                TreeKind::AnnotatedType {
                    annotations: annos,
                    underlying_type: ty,
                },
            )
        } else {
            self.insert_annotations_to_most_inner(ty, annos, None)
        }
    }

    fn convert_type_parameter_list(
        &mut self,
        list: Option<cst::TypeParameterList<'_>>,
    ) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(list) = list
            && let Some(params) = list.parameters()
        {
            for elem in params.elements() {
                match elem {
                    ListElement::Item(tp) => out.push(self.convert_type_parameter(tp)),
                    ListElement::Bogus(b) => out.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        out
    }

    fn convert_type_parameter(&mut self, tp: cst::TypeParameter<'_>) -> TreeId {
        let (pos, end_pos) = node_span(tp.syntax());
        let annotations = self.convert_annotation_list(tp.annotations(), true);
        let name = tp
            .name()
            .map_or(self.ctx.names.error, |t| self.ident_token(t));
        let mut bounds = Vec::new();
        if let Some(bound_list) = tp.bounds()
            && let Some(bound) = bound_list.bounds()
        {
            match bound {
                cst::TypeBound::ClassType(ct) => bounds.push(self.convert_class_type(ct)),
                cst::TypeBound::IntersectionType(it) => {
                    if let Some(first) = it.first_type() {
                        bounds.push(self.convert_type(first));
                    }
                    if let Some(rem) = it.remaining_types() {
                        for elem in rem.elements() {
                            match elem {
                                ListElement::Item(ty) => bounds.push(self.convert_type(ty)),
                                ListElement::Bogus(b) => bounds.push(self.erroneous_node(b)),
                                ListElement::Separator(_) | ListElement::Missing => {}
                            }
                        }
                    }
                }
                cst::TypeBound::Bogus(b) => bounds.push(self.erroneous_node(b.syntax())),
            }
        }

        self.alloc(
            pos,
            end_pos,
            TreeKind::TypeParameter {
                name,
                bounds,
                annotations,
            },
        )
    }

    fn convert_type_list(&mut self, list: Option<cst::TypeList<'_>>) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(list) = list {
            for elem in list.elements() {
                match elem {
                    ListElement::Item(ty) => out.push(self.convert_type(ty)),
                    ListElement::Bogus(b) => out.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        out
    }

    fn convert_name_list(&mut self, list: Option<cst::NameList<'_>>) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(list) = list {
            for elem in list.elements() {
                match elem {
                    ListElement::Item(name) => out.push(self.convert_name_syntax(name)),
                    ListElement::Bogus(b) => out.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        out
    }

    fn convert_name_syntax(&mut self, name: cst::NameSyntax<'_>) -> TreeId {
        match name {
            cst::NameSyntax::Name(n) => self.convert_name(n),
            cst::NameSyntax::QualifiedName(qn) => self.convert_qualified_name(qn),
            cst::NameSyntax::Bogus(b) => self.erroneous_node(b.syntax()),
        }
    }

    fn convert_name(&mut self, name: cst::Name<'_>) -> TreeId {
        match name.identifier() {
            Some(tok) => self.ident_tree(tok),
            None => self.erroneous_node(name.syntax()),
        }
    }

    fn convert_qualified_name(&mut self, qn: cst::QualifiedName<'_>) -> TreeId {
        self.convert_class_type_segment_name(
            None,
            None,
            Vec::new(),
            Some(cst::NameSyntax::QualifiedName(qn)),
            qn.syntax(),
        )
    }

    // -------------------------------------------------------------------------
    // Expressions
    // -------------------------------------------------------------------------

    fn convert_expression(&mut self, expr: cst::Expression<'_>) -> TreeId {
        match expr {
            cst::Expression::LiteralExpression(e) => self.convert_literal_expression(e, false),
            cst::Expression::NameExpression(e) => self.convert_name_expression(e),
            cst::Expression::ThisExpression(e) => self.convert_this_expression(e),
            cst::Expression::SuperExpression(e) => self.convert_super_expression(e),
            cst::Expression::ParenthesizedExpression(e) => self.convert_parenthesized_expression(e),
            cst::Expression::ClassLiteralExpression(e) => self.convert_class_literal_expression(e),
            cst::Expression::FieldAccessExpression(e) => self.convert_field_access_expression(e),
            cst::Expression::ArrayAccessExpression(e) => self.convert_array_access_expression(e),
            cst::Expression::MethodInvocationExpression(e) => {
                self.convert_method_invocation_expression(e)
            }
            cst::Expression::MethodReferenceExpression(e) => {
                self.convert_method_reference_expression(e)
            }
            cst::Expression::ObjectCreationExpression(e) => {
                self.convert_object_creation_expression(e)
            }
            cst::Expression::ArrayCreationExpression(e) => {
                self.convert_array_creation_expression(e)
            }
            cst::Expression::AssignmentExpression(e) => self.convert_assignment_expression(e),
            cst::Expression::ConditionalExpression(e) => self.convert_conditional_expression(e),
            cst::Expression::InstanceofExpression(e) => self.convert_instanceof_expression(e),
            cst::Expression::BinaryExpression(e) => self.convert_binary_expression(e),
            cst::Expression::UnaryExpression(e) => self.convert_unary_expression(e),
            cst::Expression::PostfixExpression(e) => self.convert_postfix_expression(e),
            cst::Expression::CastExpression(e) => self.convert_cast_expression(e),
            cst::Expression::LambdaExpression(e) => self.convert_lambda_expression(e),
            cst::Expression::SwitchExpression(e) => self.convert_switch_expression(e),
            cst::Expression::Bogus(b) => self.erroneous_node(b.syntax()),
        }
    }

    fn convert_name_expression(&mut self, expr: cst::NameExpression<'_>) -> TreeId {
        let Some(tok) = expr.identifier() else {
            return self.erroneous_node(expr.syntax());
        };
        let ident = self.ident_tree(tok);
        let annos = self.convert_annotation_list(expr.annotations(), true);
        if annos.is_empty() {
            ident
        } else {
            let ap = self.ctx.trees[annos[0]].pos;
            let ep = self.ctx.trees[ident].end_pos;
            self.alloc(
                ap,
                ep,
                TreeKind::AnnotatedType {
                    annotations: annos,
                    underlying_type: ident,
                },
            )
        }
    }

    fn convert_this_expression(&mut self, expr: cst::ThisExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let this_name = self.ctx.names._this;
        let this_pos = expr.this_keyword().map_or(node_pos, tok_pos);
        if let Some(qual) = expr.qualifier() {
            let selected = self.convert_expression(qual);
            let pos = expr.dot().map_or(this_pos, tok_pos);
            self.alloc(
                pos,
                end_pos,
                TreeKind::Select {
                    selected,
                    name: this_name,
                    sym: None,
                },
            )
        } else {
            self.alloc(
                this_pos,
                end_pos,
                TreeKind::Ident {
                    name: this_name,
                    sym: None,
                },
            )
        }
    }

    fn convert_super_expression(&mut self, expr: cst::SuperExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let super_name = self.ctx.names._super;
        let super_pos = expr.super_keyword().map_or(node_pos, tok_pos);
        if let Some(qual) = expr.qualifier() {
            let selected = self.convert_expression(qual);
            let pos = expr.dot().map_or(super_pos, tok_pos);
            self.alloc(
                pos,
                end_pos,
                TreeKind::Select {
                    selected,
                    name: super_name,
                    sym: None,
                },
            )
        } else {
            self.alloc(
                super_pos,
                end_pos,
                TreeKind::Ident {
                    name: super_name,
                    sym: None,
                },
            )
        }
    }

    fn convert_parenthesized_expression(
        &mut self,
        expr: cst::ParenthesizedExpression<'_>,
    ) -> TreeId {
        let inner = match expr.expression() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous_node(expr.syntax()),
        };
        self.wrap_parens(expr.open_paren(), expr.close_paren(), inner)
    }

    fn find_annotation_pos_in_type(&self, tree: TreeId) -> Option<Pos> {
        match &self.ctx.trees[tree].kind {
            TreeKind::AnnotatedType { annotations, .. } => annotations
                .first()
                .map(|&a| self.ctx.trees[a].pos)
                .or(Some(self.ctx.trees[tree].pos)),
            TreeKind::TypeArray { elemtype } => self.find_annotation_pos_in_type(*elemtype),
            TreeKind::Select { selected, .. } => self.find_annotation_pos_in_type(*selected),
            TreeKind::TypeApply { clazz, .. } => self.find_annotation_pos_in_type(*clazz),
            _ => None,
        }
    }

    fn convert_class_literal_expression(
        &mut self,
        expr: cst::ClassLiteralExpression<'_>,
    ) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let base = match expr.target() {
            Some(cst::ClassLiteralTargetSyntax::PrimitiveType(pt)) => {
                self.convert_primitive_type(pt)
            }
            Some(cst::ClassLiteralTargetSyntax::VoidType(vt)) => self.convert_void_type(vt),
            Some(cst::ClassLiteralTargetSyntax::NameExpression(n)) => {
                self.convert_name_expression(n)
            }
            Some(cst::ClassLiteralTargetSyntax::FieldAccessExpression(f)) => {
                self.convert_field_access_expression(f)
            }
            Some(cst::ClassLiteralTargetSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };
        let selected = self.apply_array_dimensions(base, expr.dimensions());
        if let Some(ann_pos) = self.find_annotation_pos_in_type(selected) {
            self.ctx.log.error(
                ann_pos,
                "compiler.err.no.annotations.on.dot.class",
                Vec::new(),
                "no annotations are allowed in the type of a class literal".to_owned(),
            );
        }
        let pos = expr.dot().map_or(node_pos, tok_pos);
        let class_name = self.ctx.names._class;
        self.alloc(
            pos,
            end_pos,
            TreeKind::Select {
                selected,
                name: class_name,
                sym: None,
            },
        )
    }

    fn convert_receiver_chain(&mut self, first: cst::Expression<'_>) -> TreeId {
        enum ChainStep<'t> {
            Field(cst::FieldAccessExpression<'t>),
            Array(cst::ArrayAccessExpression<'t>),
            Call(cst::QualifiedMethodInvocation<'t>),
        }

        let mut steps: Vec<ChainStep<'_>> = Vec::new();
        let mut cur = Some(first);
        let base = loop {
            match cur {
                Some(cst::Expression::FieldAccessExpression(f)) => {
                    let next = f.receiver();
                    let span = node_span(f.syntax());
                    steps.push(ChainStep::Field(f));
                    if next.is_none() {
                        break self.erroneous(span.0, span.1, Vec::new());
                    }
                    cur = next;
                }
                Some(cst::Expression::ArrayAccessExpression(a)) => {
                    let next = a.array();
                    let span = node_span(a.syntax());
                    if let Some(cst::Expression::ArrayCreationExpression(ac)) = next
                        && ac.initializer().is_none()
                    {
                        let bpos = a.open_bracket().map_or(span.0, tok_pos);
                        self.ctx.log.error(
                            bpos,
                            "compiler.err.expected",
                            vec!["']'".to_owned()],
                            "']' expected".to_owned(),
                        );
                    }
                    steps.push(ChainStep::Array(a));
                    if next.is_none() {
                        break self.erroneous(span.0, span.1, Vec::new());
                    }
                    cur = next;
                }
                Some(cst::Expression::MethodInvocationExpression(m))
                    if matches!(
                        m.form(),
                        Some(cst::MethodInvocationFormSyntax::QualifiedMethodInvocation(
                            _
                        ))
                    ) =>
                {
                    let Some(cst::MethodInvocationFormSyntax::QualifiedMethodInvocation(q)) =
                        m.form()
                    else {
                        unreachable!();
                    };
                    let next = q.receiver();
                    let span = node_span(q.syntax());
                    steps.push(ChainStep::Call(q));
                    if next.is_none() {
                        break self.erroneous(span.0, span.1, Vec::new());
                    }
                    cur = next;
                }
                Some(other) => break self.convert_expression(other),
                None => unreachable!(),
            }
        };

        let mut acc = base;
        for step in steps.into_iter().rev() {
            acc = match step {
                ChainStep::Field(expr) => {
                    let (node_pos, end_pos) = node_span(expr.syntax());
                    let pos = expr.dot().map_or(node_pos, tok_pos);
                    let name_tok = expr.name();
                    let name = name_tok.map_or(self.ctx.names.error, |t| self.ident_token(t));
                    let sel_end = name_tok.map_or(end_pos, tok_end);
                    let mut result = self.alloc(
                        pos,
                        sel_end,
                        TreeKind::Select {
                            selected: acc,
                            name,
                            sym: None,
                        },
                    );
                    if let Some(ta) = expr.type_arguments() {
                        let (ta_pos, ta_end) = node_span(ta.syntax());
                        let open_pos = ta.open_angle().map_or(ta_pos, tok_pos);
                        let arguments = self.convert_type_argument_list(Some(ta));
                        result = self.alloc(
                            open_pos,
                            ta_end,
                            TreeKind::TypeApply {
                                clazz: result,
                                arguments,
                            },
                        );
                    }
                    result
                }
                ChainStep::Array(expr) => {
                    let (node_pos, end_pos) = node_span(expr.syntax());
                    let pos = expr.open_bracket().map_or(node_pos, tok_pos);
                    let index = match expr.index() {
                        Some(i) => self.convert_expression(i),
                        None => self.erroneous(pos, end_pos, Vec::new()),
                    };
                    self.alloc(
                        pos,
                        end_pos,
                        TreeKind::Indexed {
                            indexed: acc,
                            index,
                        },
                    )
                }
                ChainStep::Call(q) => {
                    let (node_pos, end_pos) = node_span(q.syntax());
                    let dot_pos = q.dot().map_or(node_pos, tok_pos);
                    let typeargs = self.convert_type_argument_list(q.type_arguments());
                    let (meth_name, meth_end) = match q.name() {
                        Some(cst::QualifiedInvocationName::NameExpression(n)) => {
                            match n.identifier() {
                                Some(t) => (self.ident_token(t), tok_end(t)),
                                None => (self.ctx.names.error, node_span(n.syntax()).1),
                            }
                        }
                        Some(cst::QualifiedInvocationName::Token(t)) => {
                            (self.ident_token(t), tok_end(t))
                        }
                        None => (self.ctx.names.error, dot_pos),
                    };
                    let meth = self.alloc(
                        dot_pos,
                        meth_end,
                        TreeKind::Select {
                            selected: acc,
                            name: meth_name,
                            sym: None,
                        },
                    );
                    let (args, pos) = match q.arguments() {
                        Some(al) => {
                            let p = al.open_paren().map_or(dot_pos, tok_pos);
                            (self.convert_argument_list(al), p)
                        }
                        None => (Vec::new(), dot_pos),
                    };
                    self.alloc(
                        pos,
                        end_pos,
                        TreeKind::Apply {
                            typeargs,
                            meth,
                            args,
                            varargs_element: None,
                            poly_kind: PolyKind::Standalone,
                        },
                    )
                }
            };
        }
        acc
    }

    fn convert_field_access_expression(&mut self, expr: cst::FieldAccessExpression<'_>) -> TreeId {
        self.convert_receiver_chain(cst::Expression::FieldAccessExpression(expr))
    }

    fn convert_array_access_expression(&mut self, expr: cst::ArrayAccessExpression<'_>) -> TreeId {
        self.convert_receiver_chain(cst::Expression::ArrayAccessExpression(expr))
    }

    fn convert_method_invocation_expression(
        &mut self,
        expr: cst::MethodInvocationExpression<'_>,
    ) -> TreeId {
        match expr.form() {
            Some(cst::MethodInvocationFormSyntax::UnqualifiedMethodInvocation(u)) => {
                let (node_pos, end_pos) = node_span(u.syntax());
                let typeargs = self.convert_type_argument_list(u.type_arguments());
                let meth = match u.name() {
                    Some(cst::UnqualifiedInvocationName::NameExpression(n)) => {
                        self.convert_name_expression(n)
                    }
                    Some(cst::UnqualifiedInvocationName::Token(t)) => self.ident_tree(t),
                    None => self.erroneous(node_pos, end_pos, Vec::new()),
                };
                let (args, pos) = match u.arguments() {
                    Some(al) => {
                        let p = al.open_paren().map_or(node_pos, tok_pos);
                        (self.convert_argument_list(al), p)
                    }
                    None => (Vec::new(), node_pos),
                };
                self.alloc(
                    pos,
                    end_pos,
                    TreeKind::Apply {
                        typeargs,
                        meth,
                        args,
                        varargs_element: None,
                        poly_kind: PolyKind::Standalone,
                    },
                )
            }
            Some(cst::MethodInvocationFormSyntax::QualifiedMethodInvocation(_)) => {
                self.convert_receiver_chain(cst::Expression::MethodInvocationExpression(expr))
            }
            Some(cst::MethodInvocationFormSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous_node(expr.syntax()),
        }
    }

    fn convert_argument_list(&mut self, list: cst::ArgumentList<'_>) -> Vec<TreeId> {
        let mut out = Vec::new();
        if let Some(args) = list.arguments() {
            for elem in args.elements() {
                match elem {
                    ListElement::Item(e) => out.push(self.convert_expression(e)),
                    ListElement::Bogus(b) => out.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        out
    }

    fn convert_method_reference_expression(
        &mut self,
        expr: cst::MethodReferenceExpression<'_>,
    ) -> TreeId {
        let (pos, end_pos) = node_span(expr.syntax());
        let mut receiver = match expr.receiver() {
            Some(cst::MethodReferenceReceiverSyntax::ClassType(ct)) => self.convert_class_type(ct),
            Some(cst::MethodReferenceReceiverSyntax::ArrayType(at)) => self.convert_array_type(at),
            Some(cst::MethodReferenceReceiverSyntax::LiteralExpression(e)) => {
                self.convert_literal_expression(e, false)
            }
            Some(cst::MethodReferenceReceiverSyntax::NameExpression(e)) => {
                self.convert_name_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::ThisExpression(e)) => {
                self.convert_this_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::SuperExpression(e)) => {
                self.convert_super_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::ParenthesizedExpression(e)) => {
                self.convert_parenthesized_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::ClassLiteralExpression(e)) => {
                self.convert_class_literal_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::FieldAccessExpression(e)) => {
                self.convert_field_access_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::ArrayAccessExpression(e)) => {
                self.convert_array_access_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::MethodInvocationExpression(e)) => {
                self.convert_method_invocation_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::ObjectCreationExpression(e)) => {
                self.convert_object_creation_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::ArrayCreationExpression(e)) => {
                self.convert_array_creation_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::SwitchExpression(e)) => {
                self.convert_switch_expression(e)
            }
            Some(cst::MethodReferenceReceiverSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };

        if let Some(recv_ta) = expr.receiver_type_arguments() {
            let (ta_pos, ta_end) = node_span(recv_ta.syntax());
            let open_pos = recv_ta.open_angle().map_or(ta_pos, tok_pos);
            let arguments = self.convert_type_argument_list(Some(recv_ta));
            receiver = self.alloc(
                open_pos,
                ta_end,
                TreeKind::TypeApply {
                    clazz: receiver,
                    arguments,
                },
            );
        }

        let typeargs = expr
            .target_type_arguments()
            .map(|ta| self.convert_type_argument_list(Some(ta)));

        let (mode, name) = match expr.target() {
            Some(tok) if tok_kind(tok) == K::NewKw => (RefMode::New, self.ctx.names.init),
            Some(tok) => (RefMode::Invoke, self.ident_token(tok)),
            None => (RefMode::Invoke, self.ctx.names.error),
        };

        self.alloc(
            pos,
            end_pos,
            TreeKind::MemberReference {
                mode,
                name,
                expr: receiver,
                typeargs,
                sym: None,
                varargs_element: None,
                kind: None,
                overload_kind: None,
                referent_type: None,
                targets: Vec::new(),
                poly_kind: PolyKind::Standalone,
            },
        )
    }

    fn convert_object_creation_expression(
        &mut self,
        expr: cst::ObjectCreationExpression<'_>,
    ) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let pos = expr.new_keyword().map_or(node_pos, tok_pos);
        let encl = expr.qualifier().map(|q| self.convert_expression(q));
        let typeargs = self.convert_type_argument_list(expr.constructor_type_arguments());
        let clazz = match expr.r#type() {
            Some(cst::ObjectCreationTypeSyntax::ClassType(ct)) => self.convert_class_type(ct),
            Some(cst::ObjectCreationTypeSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let args = expr
            .arguments()
            .map_or_else(Vec::new, |al| self.convert_argument_list(al));
        let def = expr.body().map(|body| {
            let (body_pos, body_end) = node_span(body.syntax());
            let open_pos = body.open_brace().map_or(body_pos, tok_pos);
            let mut defs = Vec::new();
            if let Some(members) = body.members() {
                self.convert_class_body_members(members, None, &mut defs);
            }
            let anon_mods = self.empty_modifiers(0);
            let empty_name = self.ctx.names.empty;
            self.alloc(
                open_pos,
                body_end,
                TreeKind::ClassDecl {
                    mods: anon_mods,
                    name: empty_name,
                    typarams: Vec::new(),
                    extending: None,
                    implementing: Vec::new(),
                    permitting: Vec::new(),
                    defs,
                    sym: None,
                },
            )
        });

        self.alloc(
            pos,
            end_pos,
            TreeKind::NewClass {
                encl,
                typeargs,
                clazz,
                args,
                def,
                constructor: None,
                varargs_element: None,
                constructor_type: None,
                poly_kind: PolyKind::Standalone,
            },
        )
    }

    fn convert_array_creation_expression(
        &mut self,
        expr: cst::ArrayCreationExpression<'_>,
    ) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let pos = expr.new_keyword().map_or(node_pos, tok_pos);
        if self.array_creation_depth >= MAX_ARRAY_CREATION_NESTING {
            self.ctx.log.unsupported(
                pos,
                "array creation nesting exceeds maximum supported depth",
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.array_creation_depth += 1;
        let res = self.convert_array_creation_expression_inner(expr, pos, end_pos);
        self.array_creation_depth -= 1;
        res
    }

    fn convert_array_creation_expression_inner(
        &mut self,
        expr: cst::ArrayCreationExpression<'_>,
        pos: Pos,
        end_pos: Pos,
    ) -> TreeId {
        let mut dims = Vec::new();
        let mut dim_annotations = Vec::new();
        if let Some(dim_list) = expr.dimension_expressions() {
            for elem in dim_list.elements() {
                match elem {
                    ListElement::Item(dim) => {
                        dim_annotations.push(self.convert_annotation_list(dim.annotations(), true));
                        let dim_expr = match dim.expression() {
                            Some(e) => self.convert_expression(e),
                            None => self.erroneous_node(dim.syntax()),
                        };
                        dims.push(dim_expr);
                    }
                    ListElement::Bogus(b) => {
                        dim_annotations.push(Vec::new());
                        dims.push(self.erroneous_node(b));
                    }
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }

        if dims.is_empty()
            && let Some(cst::ArrayCreationTypeSyntax::ArrayType(at)) = expr.r#type()
        {
            // `new T[] { ... }` or `new T[][] { ... }`:
            // First `[]` belongs to `NewArray` itself (its annotations go on
            // `NewArray.annotations`); remaining `[]` wrap `elemtype`.
            let base = match at.element_type() {
                Some(cst::ArrayElementType::PrimitiveType(pt)) => self.convert_primitive_type(pt),
                Some(cst::ArrayElementType::ClassType(ct)) => self.convert_class_type(ct),
                None => self.erroneous_node(at.syntax()),
            };
            let dim_nodes: Vec<cst::ArrayDimension<'_>> = at
                .dimensions()
                .map(|d| {
                    d.elements()
                        .filter_map(|e| match e {
                            ListElement::Item(dim) => Some(dim),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();

            let (annotations, elemtype) = if let Some((first, rest)) = dim_nodes.split_first() {
                let first_annos = self.convert_annotation_list(first.annotations(), true);
                let elem = self.apply_array_dimension_slice(base, rest);
                (first_annos, elem)
            } else {
                (Vec::new(), base)
            };

            let elems = expr
                .initializer()
                .map(|init| self.convert_array_initializer_elements(init));

            return self.alloc(
                pos,
                end_pos,
                TreeKind::NewArray {
                    elemtype: Some(elemtype),
                    dims: Vec::new(),
                    annotations,
                    dim_annotations: Vec::new(),
                    elems,
                },
            );
        }

        let base = match expr.r#type() {
            Some(cst::ArrayCreationTypeSyntax::PrimitiveType(pt)) => {
                self.convert_primitive_type(pt)
            }
            Some(cst::ArrayCreationTypeSyntax::ClassType(ct)) => self.convert_class_type(ct),
            Some(cst::ArrayCreationTypeSyntax::ArrayType(at)) => self.convert_array_type(at),
            Some(cst::ArrayCreationTypeSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let elemtype = self.apply_array_dimensions(base, expr.dimensions());
        let elems = expr
            .initializer()
            .map(|init| self.convert_array_initializer_elements(init));

        self.alloc(
            pos,
            end_pos,
            TreeKind::NewArray {
                elemtype: Some(elemtype),
                dims,
                annotations: Vec::new(),
                dim_annotations,
                elems,
            },
        )
    }

    fn convert_array_initializer(&mut self, init: cst::ArrayInitializer<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(init.syntax());
        let pos = init.open_brace().map_or(node_pos, tok_pos);
        let elems = self.convert_array_initializer_elements(init);
        self.alloc(
            pos,
            end_pos,
            TreeKind::NewArray {
                elemtype: None,
                dims: Vec::new(),
                annotations: Vec::new(),
                dim_annotations: Vec::new(),
                elems: Some(elems),
            },
        )
    }

    fn convert_array_initializer_elements(
        &mut self,
        init: cst::ArrayInitializer<'_>,
    ) -> Vec<TreeId> {
        let mut elems = Vec::new();
        if let Some(values) = init.values() {
            for elem in values.elements() {
                match elem {
                    ListElement::Item(val) => {
                        elems.push(self.convert_variable_initializer_value(val));
                    }
                    ListElement::Bogus(b) => elems.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }
        elems
    }

    fn convert_assignment_expression(&mut self, expr: cst::AssignmentExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        if self.expr_depth >= MAX_EXPR_NESTING {
            self.ctx.log.unsupported(
                node_pos,
                "assignment expression nesting exceeds maximum supported depth",
            );
            return self.erroneous(node_pos, end_pos, Vec::new());
        }
        self.expr_depth += 1;
        let lhs = match expr.left() {
            Some(cst::AssignmentTargetSyntax::NameExpression(n)) => self.convert_name_expression(n),
            Some(cst::AssignmentTargetSyntax::FieldAccessExpression(f)) => {
                self.convert_field_access_expression(f)
            }
            Some(cst::AssignmentTargetSyntax::ArrayAccessExpression(a)) => {
                self.convert_array_access_expression(a)
            }
            Some(cst::AssignmentTargetSyntax::ParenthesizedExpression(p)) => {
                self.convert_parenthesized_expression(p)
            }
            Some(cst::AssignmentTargetSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };
        let op_tok = expr.operator();
        let pos = op_tok.map_or(node_pos, tok_pos);
        let rhs = match expr.right() {
            Some(r) => self.convert_expression(r),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.expr_depth -= 1;

        let kind = match op_tok.map(tok_kind) {
            Some(K::Assign) | None => TreeKind::Assign { lhs, rhs },
            Some(k) => {
                let op = match k {
                    K::PlusEq => AssignOp::PlusAsg,
                    K::MinusEq => AssignOp::MinusAsg,
                    K::StarEq => AssignOp::MulAsg,
                    K::SlashEq => AssignOp::DivAsg,
                    K::PercentEq => AssignOp::ModAsg,
                    K::AmpEq => AssignOp::BitAndAsg,
                    K::BarEq => AssignOp::BitOrAsg,
                    K::CaretEq => AssignOp::BitXorAsg,
                    K::LShiftEq => AssignOp::SlAsg,
                    K::RShiftEq => AssignOp::SrAsg,
                    K::UnsignedRShiftEq => AssignOp::UsrAsg,
                    _ => return self.erroneous(pos, end_pos, vec![lhs, rhs]),
                };
                TreeKind::AssignOp {
                    op,
                    lhs,
                    rhs,
                    operator: None,
                }
            }
        };
        self.alloc(pos, end_pos, kind)
    }

    fn convert_conditional_expression(&mut self, expr: cst::ConditionalExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        if self.expr_depth >= MAX_EXPR_NESTING {
            self.ctx.log.unsupported(
                node_pos,
                "conditional expression nesting exceeds maximum supported depth",
            );
            return self.erroneous(node_pos, end_pos, Vec::new());
        }
        self.expr_depth += 1;
        let cond = match expr.condition() {
            Some(c) => self.convert_expression(c),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };
        let pos = expr.question().map_or(node_pos, tok_pos);
        let truepart = match expr.then_expression() {
            Some(t) => self.convert_expression(t),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let falsepart = match expr.else_expression() {
            Some(f) => self.convert_expression(f),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.expr_depth -= 1;
        // JLS §15.25: the third operand of `? :` is a `ConditionalExpression` or `LambdaExpression`,
        // not an unparenthesized `AssignmentExpression`. Thus `b ? i = 1 : i = 2` parses as
        // `(b ? (i = 1) : i) = 2` (matching `JavacParser.condExpr`), where the conditional is an
        // invalid assignment LHS (`compiler.err.unexpected.type`).
        match self.ctx.trees[falsepart].kind.clone() {
            TreeKind::Assign { lhs, rhs } => {
                let assign_pos = self.ctx.trees[falsepart].pos;
                let cond_end = self.ctx.trees[lhs].end_pos;
                let cond_tree = self.alloc(
                    pos,
                    cond_end,
                    TreeKind::Conditional {
                        cond,
                        truepart,
                        falsepart: lhs,
                        poly_kind: PolyKind::Standalone,
                    },
                );
                self.alloc(
                    assign_pos,
                    end_pos,
                    TreeKind::Assign {
                        lhs: cond_tree,
                        rhs,
                    },
                )
            }
            TreeKind::AssignOp {
                op,
                lhs,
                rhs,
                operator,
            } => {
                let assign_pos = self.ctx.trees[falsepart].pos;
                let cond_end = self.ctx.trees[lhs].end_pos;
                let cond_tree = self.alloc(
                    pos,
                    cond_end,
                    TreeKind::Conditional {
                        cond,
                        truepart,
                        falsepart: lhs,
                        poly_kind: PolyKind::Standalone,
                    },
                );
                self.alloc(
                    assign_pos,
                    end_pos,
                    TreeKind::AssignOp {
                        op,
                        lhs: cond_tree,
                        rhs,
                        operator,
                    },
                )
            }
            _ => self.alloc(
                pos,
                end_pos,
                TreeKind::Conditional {
                    cond,
                    truepart,
                    falsepart,
                    poly_kind: PolyKind::Standalone,
                },
            ),
        }
    }

    fn convert_instanceof_expression(&mut self, expr: cst::InstanceofExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let lhs = match expr.expression() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };
        let pos = expr.instanceof_keyword().map_or(node_pos, tok_pos);
        let pattern = match expr.target() {
            Some(cst::InstanceofTargetSyntax::ClassType(ct)) => self.convert_class_type(ct),
            Some(cst::InstanceofTargetSyntax::ArrayType(at)) => self.convert_array_type(at),
            Some(cst::InstanceofTargetSyntax::TypePattern(tp)) => {
                self.convert_type_pattern(tp, false)
            }
            Some(cst::InstanceofTargetSyntax::RecordPattern(rp)) => self.convert_record_pattern(rp),
            Some(cst::InstanceofTargetSyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(pos, end_pos, TreeKind::InstanceOf { expr: lhs, pattern })
    }

    fn convert_binary_expression(&mut self, expr: cst::BinaryExpression<'_>) -> TreeId {
        let mut chain: Vec<cst::BinaryExpression<'_>> = Vec::new();
        let mut cur = expr;
        let base = loop {
            let left = cur.left();
            let span = node_span(cur.syntax());
            chain.push(cur);
            match left {
                Some(cst::Expression::BinaryExpression(next)) => cur = next,
                Some(other) => break self.convert_expression(other),
                None => break self.erroneous(span.0, span.1, Vec::new()),
            }
        };
        let mut lhs = base;
        for bin in chain.into_iter().rev() {
            let (node_pos, end_pos) = node_span(bin.syntax());
            let op_tok = bin.operator();
            let pos = op_tok.map_or(node_pos, tok_pos);
            let rhs = match bin.right() {
                Some(r) => self.convert_expression(r),
                None => self.erroneous(pos, end_pos, Vec::new()),
            };
            lhs = if let Some(op) = op_tok.and_then(|t| binary_op_from_kind(tok_kind(t))) {
                self.alloc(
                    pos,
                    end_pos,
                    TreeKind::Binary {
                        op,
                        lhs,
                        rhs,
                        operator: None,
                    },
                )
            } else {
                self.erroneous(pos, end_pos, vec![lhs, rhs])
            };
        }
        lhs
    }

    fn convert_unary_expression(&mut self, expr: cst::UnaryExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let op_tok = expr.operator();
        let pos = op_tok.map_or(node_pos, tok_pos);

        // Match `JavacParser.term3`: unary `-` immediately preceding a decimal
        // integer/long literal folds into a negative `Literal` (allowing
        // `-2147483648` and `-9223372036854775808L`).
        if op_tok.is_some_and(|t| tok_kind(t) == K::Minus)
            && let Some(cst::Expression::LiteralExpression(lit)) = expr.operand()
            && is_decimal_integer_literal(lit)
        {
            let id = self.convert_literal_expression(lit, true);
            self.ctx.trees[id].pos = pos;
            self.ctx.trees[id].end_pos = end_pos;
            return id;
        }

        let arg = match expr.operand() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let op = match op_tok.map(tok_kind) {
            Some(K::Plus) => UnaryOp::Pos,
            Some(K::Minus) => UnaryOp::Neg,
            Some(K::Bang) => UnaryOp::Not,
            Some(K::Tilde) => UnaryOp::Compl,
            Some(K::PlusPlus) => UnaryOp::PreInc,
            Some(K::MinusMinus) => UnaryOp::PreDec,
            _ => return self.erroneous(pos, end_pos, vec![arg]),
        };
        self.alloc(
            pos,
            end_pos,
            TreeKind::Unary {
                op,
                arg,
                operator: None,
            },
        )
    }

    fn convert_postfix_expression(&mut self, expr: cst::PostfixExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let arg = match expr.operand() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(node_pos, end_pos, Vec::new()),
        };
        let op_tok = expr.operator();
        let pos = op_tok.map_or(node_pos, tok_pos);
        let op = match op_tok.map(tok_kind) {
            Some(K::PlusPlus) => UnaryOp::PostInc,
            Some(K::MinusMinus) => UnaryOp::PostDec,
            _ => return self.erroneous(pos, end_pos, vec![arg]),
        };
        self.alloc(
            pos,
            end_pos,
            TreeKind::Unary {
                op,
                arg,
                operator: None,
            },
        )
    }

    fn convert_cast_expression(&mut self, expr: cst::CastExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let pos = expr.open_paren().map_or(node_pos, tok_pos);
        let clazz = match expr.r#type() {
            Some(t) => self.convert_type(t),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        let target = match expr.expression() {
            Some(e) => self.convert_expression(e),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };
        self.alloc(
            pos,
            end_pos,
            TreeKind::TypeCast {
                clazz,
                expr: target,
            },
        )
    }

    fn convert_lambda_expression(&mut self, expr: cst::LambdaExpression<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(expr.syntax());
        let pos = expr.open_paren().map_or(node_pos, tok_pos);
        if self.lambda_depth >= MAX_LAMBDA_NESTING {
            self.ctx
                .log
                .unsupported(pos, "lambda nesting exceeds maximum supported depth");
            return self.erroneous(pos, end_pos, Vec::new());
        }
        self.lambda_depth += 1;
        let res = self.convert_lambda_expression_inner(expr, pos, end_pos);
        self.lambda_depth -= 1;
        res
    }

    fn convert_lambda_expression_inner(
        &mut self,
        expr: cst::LambdaExpression<'_>,
        pos: Pos,
        end_pos: Pos,
    ) -> TreeId {
        let mut params = Vec::new();
        if let Some(list) = expr.parameters() {
            for elem in list.elements() {
                match elem {
                    ListElement::Item(p) => params.push(self.convert_lambda_parameter(p)),
                    ListElement::Bogus(b) => params.push(self.erroneous_node(b)),
                    ListElement::Separator(_) | ListElement::Missing => {}
                }
            }
        }

        // Match `JCTree.JCLambda` constructor: empty params or explicit `vartype`
        // yields `Explicit`; `var` or untyped params have `vartype: None` -> `Implicit`.
        let param_kind = match params.first() {
            None => LambdaParamKind::Explicit,
            Some(&first) => match self.ctx.trees[first].kind {
                TreeKind::VarDecl {
                    vartype: Some(_), ..
                } => LambdaParamKind::Explicit,
                _ => LambdaParamKind::Implicit,
            },
        };

        let body = match expr.body() {
            Some(cst::LambdaBodySyntax::Block(b)) => self.convert_block(b, 0),
            Some(cst::LambdaBodySyntax::LiteralExpression(e)) => {
                self.convert_literal_expression(e, false)
            }
            Some(cst::LambdaBodySyntax::NameExpression(e)) => self.convert_name_expression(e),
            Some(cst::LambdaBodySyntax::ThisExpression(e)) => self.convert_this_expression(e),
            Some(cst::LambdaBodySyntax::SuperExpression(e)) => self.convert_super_expression(e),
            Some(cst::LambdaBodySyntax::ParenthesizedExpression(e)) => {
                self.convert_parenthesized_expression(e)
            }
            Some(cst::LambdaBodySyntax::ClassLiteralExpression(e)) => {
                self.convert_class_literal_expression(e)
            }
            Some(cst::LambdaBodySyntax::FieldAccessExpression(e)) => {
                self.convert_field_access_expression(e)
            }
            Some(cst::LambdaBodySyntax::ArrayAccessExpression(e)) => {
                self.convert_array_access_expression(e)
            }
            Some(cst::LambdaBodySyntax::MethodInvocationExpression(e)) => {
                self.convert_method_invocation_expression(e)
            }
            Some(cst::LambdaBodySyntax::MethodReferenceExpression(e)) => {
                self.convert_method_reference_expression(e)
            }
            Some(cst::LambdaBodySyntax::ObjectCreationExpression(e)) => {
                self.convert_object_creation_expression(e)
            }
            Some(cst::LambdaBodySyntax::ArrayCreationExpression(e)) => {
                self.convert_array_creation_expression(e)
            }
            Some(cst::LambdaBodySyntax::AssignmentExpression(e)) => {
                self.convert_assignment_expression(e)
            }
            Some(cst::LambdaBodySyntax::ConditionalExpression(e)) => {
                self.convert_conditional_expression(e)
            }
            Some(cst::LambdaBodySyntax::InstanceofExpression(e)) => {
                self.convert_instanceof_expression(e)
            }
            Some(cst::LambdaBodySyntax::BinaryExpression(e)) => self.convert_binary_expression(e),
            Some(cst::LambdaBodySyntax::UnaryExpression(e)) => self.convert_unary_expression(e),
            Some(cst::LambdaBodySyntax::PostfixExpression(e)) => self.convert_postfix_expression(e),
            Some(cst::LambdaBodySyntax::CastExpression(e)) => self.convert_cast_expression(e),
            Some(cst::LambdaBodySyntax::LambdaExpression(e)) => self.convert_lambda_expression(e),
            Some(cst::LambdaBodySyntax::SwitchExpression(e)) => self.convert_switch_expression(e),
            Some(cst::LambdaBodySyntax::Bogus(b)) => self.erroneous_node(b.syntax()),
            None => self.erroneous(pos, end_pos, Vec::new()),
        };

        self.alloc(
            pos,
            end_pos,
            TreeKind::Lambda {
                params,
                body,
                param_kind,
                can_complete_normally: true,
                targets: Vec::new(),
                poly_kind: PolyKind::Standalone,
            },
        )
    }

    fn convert_lambda_parameter(&mut self, param: cst::LambdaParameter<'_>) -> TreeId {
        let (node_pos, end_pos) = node_span(param.syntax());
        let mut mod_flags = flags::PARAMETER;
        let mut annotations = Vec::new();
        let mut has_var = false;
        let mut mods_pos = NOPOS;
        let mut mods_end = NOPOS;

        if let Some(list) = param.modifiers() {
            for item in list.items() {
                match item {
                    cst::LambdaModifier::Annotation(ann) => {
                        let id = self.convert_annotation(ann, false);
                        if mods_pos == NOPOS {
                            mods_pos = self.ctx.trees[id].pos;
                        }
                        mods_end = self.ctx.trees[id].end_pos;
                        annotations.push(id);
                    }
                    cst::LambdaModifier::Token(tok) => {
                        if tok_kind(tok) == K::FinalKw {
                            if (mod_flags & flags::FINAL) != 0 {
                                self.report_repeated_modifier(tok);
                            }
                            if mods_pos == NOPOS {
                                mods_pos = tok_pos(tok);
                            }
                            mods_end = tok_end(tok);
                            mod_flags |= flags::FINAL;
                        } else if lexical_text(tok) == "var" {
                            has_var = true;
                        }
                    }
                    cst::LambdaModifier::Bogus(_) => {}
                }
            }
        }

        if param.ellipsis().is_some() {
            mod_flags |= flags::VARARGS;
        }

        let name_tok = param.name();
        let pos = name_tok.map_or(node_pos, tok_pos);
        self.check_unnamed_with_brackets(name_tok, param.dimensions(), pos);
        let name = name_tok.map_or(self.ctx.names.error, |t| self.var_name_token(t));

        let vartype = if has_var {
            if param.dimensions().is_some() {
                self.ctx.log.error(
                    pos,
                    "compiler.err.var.not.allowed.array",
                    Vec::new(),
                    "'var' is not allowed as an element type of an array".to_owned(),
                );
            }
            None
        } else if let Some(ty) = param.r#type() {
            let mut t = self.convert_type(ty);
            if let Some(ellipsis) = param.ellipsis() {
                let varargs_annos = self.convert_annotation_list(param.varargs_annotations(), true);
                t = self.insert_annotations_to_most_inner(
                    t,
                    varargs_annos,
                    Some((tok_pos(ellipsis), tok_end(ellipsis))),
                );
                if Self::has_array_dimensions(param.dimensions()) {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.varargs.and.old.array.syntax",
                        Vec::new(),
                        "legacy array notation not allowed on variable-arity parameter".to_owned(),
                    );
                }
            }
            t = self.apply_array_dimensions(t, param.dimensions());
            Some(t)
        } else {
            None
        };

        if (mod_flags & (flags::MODIFIER_FLAGS | flags::ANNOTATION)) == 0
            && annotations.is_empty()
            && vartype.is_none()
        {
            mods_pos = pos;
            mods_end = pos;
        }

        let mods = self.alloc(
            mods_pos,
            mods_end,
            TreeKind::Modifiers {
                flags: mod_flags,
                annotations,
            },
        );

        self.alloc(
            pos,
            end_pos,
            TreeKind::VarDecl {
                mods,
                name,
                nameexpr: None,
                vartype,
                init: None,
                sym: None,
            },
        )
    }

    // -------------------------------------------------------------------------
    // Literals
    // -------------------------------------------------------------------------

    fn convert_literal_expression(
        &mut self,
        expr: cst::LiteralExpression<'_>,
        negative: bool,
    ) -> TreeId {
        let Some(tok) = expr.literal() else {
            return self.erroneous_node(expr.syntax());
        };
        let pos = tok_pos(tok);
        let end_pos = tok_end(tok);

        match tok_kind(tok) {
            K::IntegerLiteral => self.decode_integer_literal(tok, negative, pos, end_pos),
            K::FloatingPointLiteral => self.decode_float_literal(tok, pos, end_pos),
            K::BooleanLiteral => {
                let val = i32::from(lexical_text(tok) == "true");
                self.alloc(
                    pos,
                    end_pos,
                    TreeKind::Literal {
                        typetag: TypeTag::Boolean,
                        value: Some(ConstValue::Int(val)),
                    },
                )
            }
            K::NullLiteral => self.alloc(
                pos,
                end_pos,
                TreeKind::Literal {
                    typetag: TypeTag::Bot,
                    value: None,
                },
            ),
            K::CharacterLiteral => self.decode_char_literal(tok, pos, end_pos),
            K::StringLiteral => self.decode_string_literal(tok, pos, end_pos),
            K::TextBlockLiteral => self.decode_text_block_literal(tok, pos, end_pos),
            _ => self.erroneous(pos, end_pos, Vec::new()),
        }
    }

    fn decode_integer_literal(
        &mut self,
        tok: SyntaxToken<'_>,
        negative: bool,
        pos: Pos,
        end_pos: Pos,
    ) -> TreeId {
        let raw = lexical_text(tok);
        if has_illegal_int_underscore(&raw) {
            self.ctx.log.error(
                pos,
                "compiler.err.illegal.underscore",
                Vec::new(),
                "illegal underscore".to_owned(),
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        let mut cleaned = String::with_capacity(raw.len());
        for ch in raw.chars() {
            if ch != '_' {
                cleaned.push(ch);
            }
        }
        let is_long = cleaned.ends_with(['l', 'L']);
        let body = if is_long {
            &cleaned[..cleaned.len() - 1]
        } else {
            &cleaned[..]
        };

        let (radix, digits) =
            if let Some(rest) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
                (16u32, rest)
            } else if let Some(rest) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
                (2u32, rest)
            } else if body.starts_with('0') && body.len() > 1 {
                (8u32, &body[1..])
            } else {
                (10u32, body)
            };

        if is_long {
            let parsed = if radix == 10 {
                if negative {
                    let neg = format!("-{digits}");
                    neg.parse::<i64>().ok()
                } else {
                    digits.parse::<i64>().ok()
                }
            } else {
                u64::from_str_radix(digits, radix)
                    .ok()
                    .map(u64::cast_signed)
            };
            if let Some(v) = parsed {
                return self.alloc(
                    pos,
                    end_pos,
                    TreeKind::Literal {
                        typetag: TypeTag::Long,
                        value: Some(ConstValue::Long(v)),
                    },
                );
            }
        } else {
            let parsed = if radix == 10 {
                if negative {
                    let neg = format!("-{digits}");
                    neg.parse::<i32>().ok()
                } else {
                    digits.parse::<i32>().ok()
                }
            } else {
                u32::from_str_radix(digits, radix)
                    .ok()
                    .map(u32::cast_signed)
            };
            if let Some(v) = parsed {
                return self.alloc(
                    pos,
                    end_pos,
                    TreeKind::Literal {
                        typetag: TypeTag::Int,
                        value: Some(ConstValue::Int(v)),
                    },
                );
            }
        }

        let display = if negative {
            format!("-{body}")
        } else {
            body.to_owned()
        };
        self.ctx.log.error(
            pos,
            "compiler.err.int.number.too.large",
            vec![display.clone()],
            format!("integer number too large: {display}"),
        );
        self.erroneous(pos, end_pos, Vec::new())
    }

    fn decode_float_literal(&mut self, tok: SyntaxToken<'_>, pos: Pos, end_pos: Pos) -> TreeId {
        let raw = lexical_text(tok);
        if has_illegal_float_underscore(&raw) {
            self.ctx.log.error(
                pos,
                "compiler.err.illegal.underscore",
                Vec::new(),
                "illegal underscore".to_owned(),
            );
            return self.erroneous(pos, end_pos, Vec::new());
        }
        let mut cleaned = String::with_capacity(raw.len());
        for ch in raw.chars() {
            if ch != '_' {
                cleaned.push(ch);
            }
        }
        let is_float = cleaned.ends_with(['f', 'F']);
        let body = if is_float || cleaned.ends_with(['d', 'D']) {
            &cleaned[..cleaned.len() - 1]
        } else {
            &cleaned[..]
        };

        let is_hex = body.starts_with("0x") || body.starts_with("0X");
        let zero_significand = is_zero_float_significand(body, is_hex);

        if is_float {
            let val = if is_hex {
                parse_hex_f32(body)
            } else {
                body.parse::<f32>().ok()
            };
            match val {
                Some(n) if n == 0.0 && !zero_significand => {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.fp.number.too.small",
                        Vec::new(),
                        "floating-point number too small".to_owned(),
                    );
                    self.erroneous(pos, end_pos, Vec::new())
                }
                Some(n) if n.is_infinite() => {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.fp.number.too.large",
                        Vec::new(),
                        "floating-point number too large".to_owned(),
                    );
                    self.erroneous(pos, end_pos, Vec::new())
                }
                Some(n) => self.alloc(
                    pos,
                    end_pos,
                    TreeKind::Literal {
                        typetag: TypeTag::Float,
                        value: Some(ConstValue::Float(n)),
                    },
                ),
                None => self.erroneous(pos, end_pos, Vec::new()),
            }
        } else {
            let val = if is_hex {
                parse_hex_f64(body)
            } else {
                body.parse::<f64>().ok()
            };
            match val {
                Some(n) if n == 0.0 && !zero_significand => {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.fp.number.too.small",
                        Vec::new(),
                        "floating-point number too small".to_owned(),
                    );
                    self.erroneous(pos, end_pos, Vec::new())
                }
                Some(n) if n.is_infinite() => {
                    self.ctx.log.error(
                        pos,
                        "compiler.err.fp.number.too.large",
                        Vec::new(),
                        "floating-point number too large".to_owned(),
                    );
                    self.erroneous(pos, end_pos, Vec::new())
                }
                Some(n) => self.alloc(
                    pos,
                    end_pos,
                    TreeKind::Literal {
                        typetag: TypeTag::Double,
                        value: Some(ConstValue::Double(n)),
                    },
                ),
                None => self.erroneous(pos, end_pos, Vec::new()),
            }
        }
    }

    fn decode_char_literal(&mut self, tok: SyntaxToken<'_>, pos: Pos, end_pos: Pos) -> TreeId {
        let units = literal_utf16(tok);
        let inner = strip_delimiters(&units, u16::from(b'\''));
        let decoded = translate_escapes_utf16(inner, false);
        let ch_val = decoded.first().copied().unwrap_or(0);
        self.alloc(
            pos,
            end_pos,
            TreeKind::Literal {
                typetag: TypeTag::Char,
                value: Some(ConstValue::Int(i32::from(ch_val))),
            },
        )
    }

    fn decode_string_literal(&mut self, tok: SyntaxToken<'_>, pos: Pos, end_pos: Pos) -> TreeId {
        let units = literal_utf16(tok);
        let inner = strip_delimiters(&units, u16::from(b'"'));
        let decoded = translate_escapes_utf16(inner, false);
        self.alloc(
            pos,
            end_pos,
            TreeKind::Literal {
                typetag: TypeTag::Class,
                value: Some(utf16_to_const_value(decoded)),
            },
        )
    }

    fn decode_text_block_literal(
        &mut self,
        tok: SyntaxToken<'_>,
        pos: Pos,
        end_pos: Pos,
    ) -> TreeId {
        let units = literal_utf16(tok);
        let content = strip_text_block_delimiters(&units);
        let normalized = normalize_line_terminators_utf16(content);
        let stripped = strip_indent_utf16(&normalized);
        let decoded = translate_escapes_utf16(&stripped, true);
        self.alloc(
            pos,
            end_pos,
            TreeKind::Literal {
                typetag: TypeTag::Class,
                value: Some(utf16_to_const_value(decoded)),
            },
        )
    }
}

// -----------------------------------------------------------------------------
// Free helper functions
// -----------------------------------------------------------------------------

fn to_pos(size: TextSize) -> Pos {
    i32::try_from(size.get()).unwrap_or(NOPOS)
}

fn tok_pos(tok: SyntaxToken<'_>) -> Pos {
    to_pos(tok.text_range().start())
}

fn tok_end(tok: SyntaxToken<'_>) -> Pos {
    to_pos(tok.text_range().end())
}

fn tok_kind(tok: SyntaxToken<'_>) -> K {
    K::from_raw(tok.kind())
}

fn node_start(node: SyntaxNode<'_>) -> Pos {
    to_pos(node.text_range().start())
}

fn node_span(node: SyntaxNode<'_>) -> (Pos, Pos) {
    let range = node.text_range();
    (to_pos(range.start()), to_pos(range.end()))
}

fn has_illegal_int_underscore(raw: &str) -> bool {
    if !raw.contains('_') {
        return false;
    }
    let body = raw.strip_suffix(['l', 'L']).unwrap_or(raw);
    let digits = body
        .strip_prefix("0x")
        .or_else(|| body.strip_prefix("0X"))
        .or_else(|| body.strip_prefix("0b"))
        .or_else(|| body.strip_prefix("0B"))
        .unwrap_or(body);
    digits.starts_with('_') || digits.ends_with('_')
}

fn has_illegal_float_underscore(raw: &str) -> bool {
    if !raw.contains('_') {
        return false;
    }
    let body = raw.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(raw);
    let (sig, exp) = if let Some(rest) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
    {
        match rest.split_once(['p', 'P']) {
            Some((s, e)) => (s, Some(e)),
            None => (rest, None),
        }
    } else {
        match body.split_once(['e', 'E']) {
            Some((s, e)) => (s, Some(e)),
            None => (body, None),
        }
    };
    let bad_part = |s: &str| !s.is_empty() && (s.starts_with('_') || s.ends_with('_'));
    if let Some((whole, frac)) = sig.split_once('.') {
        if bad_part(whole) || bad_part(frac) {
            return true;
        }
    } else if bad_part(sig) {
        return true;
    }
    if let Some(e) = exp {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        if bad_part(e) {
            return true;
        }
    }
    false
}

fn modifier_token_flag(tok: SyntaxToken<'_>) -> u64 {
    match tok_kind(tok) {
        K::PublicKw => flags::PUBLIC,
        K::ProtectedKw => flags::PROTECTED,
        K::PrivateKw => flags::PRIVATE,
        K::StaticKw => flags::STATIC,
        K::FinalKw => flags::FINAL,
        K::AbstractKw => flags::ABSTRACT,
        K::NativeKw => flags::NATIVE,
        K::SynchronizedKw => flags::SYNCHRONIZED,
        K::TransientKw => flags::TRANSIENT,
        K::VolatileKw => flags::VOLATILE,
        K::StrictfpKw => flags::STRICTFP,
        K::DefaultKw => flags::DEFAULT,
        K::Identifier if lexical_text(tok) == "sealed" => flags::SEALED,
        _ => 0,
    }
}

fn binary_op_from_kind(kind: K) -> Option<BinaryOp> {
    Some(match kind {
        K::OrOr => BinaryOp::Or,
        K::AndAnd => BinaryOp::And,
        K::Bar => BinaryOp::BitOr,
        K::Caret => BinaryOp::BitXor,
        K::Amp => BinaryOp::BitAnd,
        K::EqEq => BinaryOp::Eq,
        K::BangEq => BinaryOp::Ne,
        K::Lt => BinaryOp::Lt,
        K::Gt => BinaryOp::Gt,
        K::LtEq => BinaryOp::Le,
        K::GtEq => BinaryOp::Ge,
        K::LShift => BinaryOp::Sl,
        K::RShift => BinaryOp::Sr,
        K::UnsignedRShift => BinaryOp::Usr,
        K::Plus => BinaryOp::Plus,
        K::Minus => BinaryOp::Minus,
        K::Star => BinaryOp::Mul,
        K::Slash => BinaryOp::Div,
        K::Percent => BinaryOp::Mod,
        _ => return None,
    })
}

fn is_plain_var_class_type(ct: cst::ClassType<'_>) -> bool {
    let Some(segments) = ct.segments() else {
        return false;
    };
    let mut iter = segments.elements().filter_map(|e| match e {
        ListElement::Item(seg) => Some(seg),
        _ => None,
    });
    let Some(first) = iter.next() else {
        return false;
    };
    if iter.next().is_some() {
        return false;
    }
    if first.type_arguments().is_some() {
        return false;
    }
    if first
        .annotations()
        .is_some_and(|a| a.elements().next().is_some())
    {
        return false;
    }
    matches!(
        first.name(),
        Some(cst::NameSyntax::Name(n)) if n.identifier().is_some_and(|t| lexical_text(t) == "var")
    )
}

fn is_decimal_integer_literal(lit: cst::LiteralExpression<'_>) -> bool {
    let Some(tok) = lit.literal() else {
        return false;
    };
    if tok_kind(tok) != K::IntegerLiteral {
        return false;
    }
    let text = lexical_text(tok);
    let body = text.trim_end_matches(['l', 'L']);
    if body.starts_with("0x")
        || body.starts_with("0X")
        || body.starts_with("0b")
        || body.starts_with("0B")
    {
        return false;
    }
    // Single `0` is decimal; `0...` with additional digits is octal.
    !(body.starts_with('0') && body.len() > 1)
}

// -----------------------------------------------------------------------------
// UTF-16 string / char / text block literal decoding
// -----------------------------------------------------------------------------

fn utf16_to_const_value(units: Vec<u16>) -> ConstValue {
    match String::from_utf16(&units) {
        Ok(s) => ConstValue::String(s),
        Err(_) => ConstValue::Utf16(units),
    }
}

fn strip_delimiters(units: &[u16], delim: u16) -> &[u16] {
    let start = usize::from(units.first() == Some(&delim));
    let end = if units.len() > start && units.last() == Some(&delim) {
        units.len() - 1
    } else {
        units.len()
    };
    &units[start..end]
}

fn strip_text_block_delimiters(units: &[u16]) -> &[u16] {
    let q = u16::from(b'"');
    let mut start = if units.len() >= 3 && units[0] == q && units[1] == q && units[2] == q {
        3
    } else {
        0
    };
    // Skip horizontal whitespace on the opening delimiter line.
    while start < units.len() && matches!(units[start], 0x20 | 0x09 | 0x0C) {
        start += 1;
    }
    // Consume the opening line terminator (`\r\n`, `\r`, or `\n`).
    if start < units.len() {
        if units[start] == u16::from(b'\r') {
            start += 1;
            if start < units.len() && units[start] == u16::from(b'\n') {
                start += 1;
            }
        } else if units[start] == u16::from(b'\n') {
            start += 1;
        }
    }
    let end = if units.len() >= start + 3
        && units[units.len() - 3] == q
        && units[units.len() - 2] == q
        && units[units.len() - 1] == q
    {
        units.len() - 3
    } else {
        units.len()
    };
    &units[start..end]
}

fn normalize_line_terminators_utf16(units: &[u16]) -> Vec<u16> {
    let cr = u16::from(b'\r');
    let lf = u16::from(b'\n');
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        if units[i] == cr {
            out.push(lf);
            if i + 1 < units.len() && units[i + 1] == lf {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            out.push(units[i]);
            i += 1;
        }
    }
    out
}

/// Exact `java.lang.Character.isWhitespace(char)` for BMP code units.
fn is_java_whitespace_u16(unit: u16) -> bool {
    if unit <= 0x0020 {
        return matches!(unit, 0x0009..=0x000D | 0x001C..=0x0020);
    }
    char::from_u32(u32::from(unit))
        .is_some_and(|c| c.is_whitespace() && !matches!(c, '\u{00A0}' | '\u{2007}' | '\u{202F}'))
}

/// Exact JLS §3.10.6 / `String.stripIndent()` over normalized UTF-16 code units.
fn strip_indent_utf16(units: &[u16]) -> Vec<u16> {
    if units.is_empty() {
        return Vec::new();
    }
    let lf = u16::from(b'\n');
    let lines: Vec<&[u16]> = units.split(|&u| u == lf).collect();
    let last_idx = lines.len() - 1;

    let mut outdent = usize::MAX;
    for (idx, line) in lines.iter().enumerate() {
        let leading = line
            .iter()
            .take_while(|&&u| is_java_whitespace_u16(u))
            .count();
        if idx == last_idx || leading < line.len() {
            outdent = outdent.min(leading);
        }
    }
    if outdent == usize::MAX {
        outdent = 0;
    }

    let mut out = Vec::with_capacity(units.len());
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push(lf);
        }
        let mut end = line.len();
        while end > 0 && is_java_whitespace_u16(line[end - 1]) {
            end -= 1;
        }
        let start = outdent.min(end);
        out.extend_from_slice(&line[start..end]);
    }
    out
}

/// Exact JLS §3.10.7 / `String.translateEscapes()` over UTF-16 code units.
fn translate_escapes_utf16(units: &[u16], allow_line_continuation: bool) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        if units[i] == u16::from(b'\\') && i + 1 < units.len() {
            i += 1;
            match units[i] {
                0x62 => {
                    // \b
                    out.push(0x0008);
                    i += 1;
                }
                0x74 => {
                    // \t
                    out.push(0x0009);
                    i += 1;
                }
                0x6E => {
                    // \n
                    out.push(0x000A);
                    i += 1;
                }
                0x66 => {
                    // \f
                    out.push(0x000C);
                    i += 1;
                }
                0x72 => {
                    // \r
                    out.push(0x000D);
                    i += 1;
                }
                0x73 => {
                    // \s
                    out.push(0x0020);
                    i += 1;
                }
                0x22 => {
                    // \"
                    out.push(0x0022);
                    i += 1;
                }
                0x27 => {
                    // \'
                    out.push(0x0027);
                    i += 1;
                }
                0x5C => {
                    // \\
                    out.push(0x005C);
                    i += 1;
                }
                0x0A if allow_line_continuation => {
                    // \<LF> line continuation
                    i += 1;
                }
                0x30..=0x37 => {
                    // Octal escape \0 .. \377
                    let first = units[i] - 0x30;
                    let mut val = first;
                    i += 1;
                    if i < units.len() && (0x30..=0x37).contains(&units[i]) {
                        val = val * 8 + (units[i] - 0x30);
                        i += 1;
                        if first <= 3 && i < units.len() && (0x30..=0x37).contains(&units[i]) {
                            val = val * 8 + (units[i] - 0x30);
                            i += 1;
                        }
                    }
                    out.push(val);
                }
                other => {
                    out.push(other);
                    i += 1;
                }
            }
        } else {
            out.push(units[i]);
            i += 1;
        }
    }
    out
}

// -----------------------------------------------------------------------------
// Exact IEEE 754 floating-point literal helpers (decimal & hex floats)
// -----------------------------------------------------------------------------

fn is_zero_float_significand(body: &str, is_hex: bool) -> bool {
    let slice = if is_hex { &body[2..] } else { body };
    for b in slice.bytes() {
        if is_hex {
            if matches!(b, b'p' | b'P') {
                break;
            }
            if b != b'0' && b != b'.' && b.is_ascii_hexdigit() {
                return false;
            }
        } else {
            if matches!(b, b'e' | b'E') {
                break;
            }
            if b != b'0' && b != b'.' && b.is_ascii_digit() {
                return false;
            }
        }
    }
    true
}

fn parse_hex_f32(body: &str) -> Option<f32> {
    let (sig, sticky, bin_exp) = parse_hex_float_components(body)?;
    if sig == 0 {
        return Some(0.0f32);
    }
    let bits = round_ieee754(sig, sticky, bin_exp, 24, 127, -126);
    Some(f32::from_bits(u32::try_from(bits).ok()?))
}

fn parse_hex_f64(body: &str) -> Option<f64> {
    let (sig, sticky, bin_exp) = parse_hex_float_components(body)?;
    if sig == 0 {
        return Some(0.0f64);
    }
    let bits = round_ieee754(sig, sticky, bin_exp, 53, 1023, -1022);
    Some(f64::from_bits(bits))
}

/// Decode `0x<hex>[.<hex>]p[+-]<dec>` into normalized `(sig, sticky, bin_exp)`
/// where bit 63 of `sig` is 1 (or `sig == 0` for zero) and the exact value is
/// `(sig / 2^63 + sticky_eps) * 2^bin_exp`.
fn parse_hex_float_components(body: &str) -> Option<(u64, bool, i64)> {
    let rest = body
        .strip_prefix("0x")
        .or_else(|| body.strip_prefix("0X"))?;
    let p_idx = rest.find(['p', 'P'])?;
    let mant_str = &rest[..p_idx];
    let exp_str = &rest[p_idx + 1..];
    let p_exp = parse_saturated_exponent(exp_str)?;

    let mut sig = 0u64;
    let mut bits_filled = 0u32;
    let mut sticky = false;
    let mut bin_exp = 0i64;
    let mut found_nonzero = false;
    let mut seen_dot = false;
    let mut has_any_digit = false;

    for b in mant_str.bytes() {
        if b == b'.' {
            if seen_dot {
                return None;
            }
            seen_dot = true;
            continue;
        }
        let d = hex_nibble(b)?;
        has_any_digit = true;
        if found_nonzero {
            if !seen_dot {
                bin_exp = bin_exp.saturating_add(4);
            }
            if bits_filled <= 60 {
                sig |= u64::from(d) << (60 - bits_filled);
                bits_filled += 4;
            } else if bits_filled < 64 {
                let rem = 64 - bits_filled;
                let drop = 4 - rem;
                sig |= u64::from(d >> drop);
                if (d & ((1u8 << drop) - 1)) != 0 {
                    sticky = true;
                }
                bits_filled = 64;
            } else if d != 0 {
                sticky = true;
            }
        } else {
            if d == 0 {
                if seen_dot {
                    bin_exp = bin_exp.saturating_sub(4);
                }
                continue;
            }
            found_nonzero = true;
            let lz = d.leading_zeros() - 4;
            let used = 4 - lz;
            sig = u64::from(d) << (64 - used);
            bits_filled = used;
            if seen_dot {
                bin_exp = bin_exp.saturating_sub(i64::from(lz + 1));
            } else {
                bin_exp = i64::from(used - 1);
            }
        }
    }

    if !has_any_digit {
        return None;
    }
    if !found_nonzero {
        return Some((0, false, 0));
    }
    Some((sig, sticky, bin_exp.saturating_add(p_exp)))
}

fn parse_saturated_exponent(s: &str) -> Option<i64> {
    let (neg, digits) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        (false, rest)
    } else {
        (false, s)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut val = 0i64;
    for b in digits.bytes() {
        val = val
            .saturating_mul(10)
            .saturating_add(i64::from(b - b'0'))
            .min(1_000_000_000);
    }
    Some(if neg { -val } else { val })
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Round-to-nearest-even conversion of normalized `(sig, sticky, bin_exp)` into
/// IEEE 754 binary32 (`prec=24, max_exp=127, min_exp=-126`) or binary64
/// (`prec=53, max_exp=1023, min_exp=-1022`) bit pattern.
fn round_ieee754(
    sig: u64,
    sticky: bool,
    mut bin_exp: i64,
    prec: u32,
    max_exp: i64,
    min_exp: i64,
) -> u64 {
    let inf_bits = u64::try_from((max_exp * 2 + 1) << (prec - 1)).unwrap_or(0);
    if bin_exp > max_exp {
        return inf_bits;
    }

    if bin_exp >= min_exp {
        let shift = 64 - prec;
        let mut mant = sig >> shift;
        let half = 1u64 << (shift - 1);
        let rem = sig & ((1u64 << shift) - 1);
        let round_up = rem > half || (rem == half && (sticky || (mant & 1) != 0));
        if round_up {
            mant += 1;
            if mant == (1u64 << prec) {
                mant >>= 1;
                bin_exp += 1;
                if bin_exp > max_exp {
                    return inf_bits;
                }
            }
        }
        let biased = u64::try_from(bin_exp + max_exp).unwrap_or(0);
        let frac_mask = (1u64 << (prec - 1)) - 1;
        return (biased << (prec - 1)) | (mant & frac_mask);
    }

    // Subnormal or underflow
    let sub_shift = u64::try_from(min_exp - bin_exp).unwrap_or(u64::MAX);
    let total_shift = u64::from(64 - prec).saturating_add(sub_shift);
    if total_shift > 64 {
        return 0;
    }
    if total_shift == 64 {
        let half = 1u64 << 63;
        return u64::from(sig > half || (sig == half && sticky));
    }

    let shift = u32::try_from(total_shift).unwrap_or(63);
    let mut mant = sig >> shift;
    let half = 1u64 << (shift - 1);
    let rem = sig & ((1u64 << shift) - 1);
    let round_up = rem > half || (rem == half && (sticky || (mant & 1) != 0));
    if round_up {
        mant += 1;
    }
    mant
}
