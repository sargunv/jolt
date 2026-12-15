/*
 * Copyright (c) 1999, 2024, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `jvm/ClassWriter.java`.

use std::path::Path;

use indexmap::{IndexMap, IndexSet};

use crate::ClassFile;
use crate::code::{
    Attribute, Compound, ConstValue, Kind, RetentionPolicy, SymId, SymKind, TargetType,
    TypeAnnotationPosition, TypeCompound, TypeId, TypeKind, TypeTag, flags,
};
use crate::context::CompilerContext;
use crate::jvm::class_file::{JAVA_25_MAJOR, JAVA_25_MINOR, JAVA_MAGIC};
use crate::jvm::code::{
    FULL_FRAME, ITEM_DOUBLE, ITEM_FLOAT, ITEM_INTEGER, ITEM_LONG, ITEM_NULL, ITEM_OBJECT, ITEM_TOP,
    ITEM_UNINITIALIZED, ITEM_UNINITIALIZED_THIS, MethodCode, SAME_FRAME_EXTENDED, SAME_FRAME_SIZE,
    SAME_LOCALS_1_STACK_ITEM_EXTENDED, StackMapTableFrame, VerificationType,
};
use crate::jvm::codegen::GeneratedClass;
use crate::jvm::pool_writer::{
    PoolError, PoolWriter, class_internal_name, class_needs_signature, encl_class, erasure,
    has_generic_signature,
};
use crate::tree::{TreeId, TreeKind};
use crate::util::NameId;

/// Entry point called by `JavaCompiler.generate` (`ClassWriter.writeClass`).
pub(crate) fn write_class(ctx: &mut CompilerContext<'_>, cdef: TreeId) {
    let csym = match ctx.trees[cdef].kind {
        TreeKind::ClassDecl {
            sym: Some(csym), ..
        } => csym,
        TreeKind::ModuleDecl {
            sym: Some(msym), ..
        } => match &ctx.syms[msym].detail {
            SymKind::Module(m) => {
                let Some(mi) = m.module_info else { return };
                mi
            }
            _ => return,
        },
        TreeKind::PackageDecl {
            packge: Some(psym), ..
        } => match &ctx.syms[psym].detail {
            SymKind::Package(p) => {
                let Some(pi) = p.package_info else { return };
                pi
            }
            _ => return,
        },
        _ => return,
    };
    let generated = ctx
        .generated_classes
        .remove(&csym)
        .unwrap_or_else(|| GeneratedClass {
            pool: PoolWriter::new(),
            methods: hashbrown::HashMap::new(),
        });
    // Ensure binary inner classes already in the pool (and `MethodHandles$Lookup`
    // referenced by BootstrapMethods) are completed so their InnerClasses flags are loaded.
    if let Some(lookup_sym) = ctx.types[ctx.symtab.method_handles_lookup_type].tsym {
        ctx.complete(lookup_sym);
    }
    let inners: Vec<SymId> = generated.pool.inner_classes.iter().copied().collect();
    for inner in inners {
        ctx.complete(inner);
    }
    match write_class_symbol(ctx, csym, generated) {
        Ok(cf) => ctx.outputs.push(cf),
        Err(PoolError::StringOverflow(s)) => {
            let preview: String = s.chars().take(16).collect();
            ctx.log.error(
                ctx.trees[cdef].pos,
                "compiler.err.limit.string.overflow",
                vec![preview.clone()],
                format!(
                    "UTF8 representation for string \"{preview}...\" is too long for the constant pool"
                ),
            );
        }
        Err(PoolError::PoolOverflow) => {
            ctx.log.error(
                ctx.trees[cdef].pos,
                "compiler.err.limit.pool",
                Vec::new(),
                "too many constants".to_owned(),
            );
        }
    }
}

/// Serialize `csym` and its `GeneratedClass` into a JVMS 25 `ClassFile`.
pub(crate) fn write_class_symbol(
    ctx: &CompilerContext<'_>,
    csym: SymId,
    generated: GeneratedClass,
) -> Result<ClassFile, PoolError> {
    let mut writer = ClassWriter {
        databuf: Vec::with_capacity(4096),
        pool: generated.pool,
        methods: generated.methods,
        emit_source_file: true,
        emit_parameters: false,
    };

    writer.write_class_body(ctx, csym);

    let mut bytes = Vec::with_capacity(8 + writer.pool.pool_bytes().len() + writer.databuf.len());
    bytes.extend_from_slice(&JAVA_MAGIC.to_be_bytes());
    bytes.extend_from_slice(&JAVA_25_MINOR.to_be_bytes());
    bytes.extend_from_slice(&JAVA_25_MAJOR.to_be_bytes());
    writer.pool.write_pool(&mut bytes)?;
    bytes.extend_from_slice(&writer.databuf);

    let is_module = (ctx.syms[csym].flags & flags::MODULE) != 0
        || ctx.syms[csym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Mdl);
    let name = if is_module {
        ctx.names.as_str(ctx.syms[csym].name).to_owned()
    } else {
        class_internal_name(ctx, csym)
    };

    Ok(ClassFile { name, bytes })
}

struct ClassWriter {
    databuf: Vec<u8>,
    pool: PoolWriter,
    methods: hashbrown::HashMap<SymId, MethodCode>,
    emit_source_file: bool,
    emit_parameters: bool,
}

impl ClassWriter {
    fn put_u1(&mut self, v: u8) {
        self.databuf.push(v);
    }

    fn put_u2(&mut self, v: u16) {
        self.databuf.extend_from_slice(&v.to_be_bytes());
    }

    fn put_u4(&mut self, v: u32) {
        self.databuf.extend_from_slice(&v.to_be_bytes());
    }

    fn patch_u2(&mut self, pos: usize, v: u16) {
        let b = v.to_be_bytes();
        self.databuf[pos] = b[0];
        self.databuf[pos + 1] = b[1];
    }

    fn patch_u4(&mut self, pos: usize, v: u32) {
        let b = v.to_be_bytes();
        self.databuf[pos..pos + 4].copy_from_slice(&b);
    }

    fn write_attr(&mut self, ctx: &CompilerContext<'_>, attr_name: NameId) -> usize {
        let idx = self.pool.put_name(ctx, attr_name);
        self.put_u2(idx);
        self.put_u4(0);
        self.databuf.len()
    }

    fn end_attr(&mut self, content_start: usize) {
        let len = (self.databuf.len() - content_start) as u32;
        self.patch_u4(content_start - 4, len);
    }

    fn begin_attrs(&mut self) -> usize {
        self.put_u2(0);
        self.databuf.len()
    }

    fn end_attrs(&mut self, after_count: usize, count: u16) {
        self.patch_u2(after_count - 2, count);
    }

    // -----------------------------------------------------------------------
    // Class body (`ClassWriter.writeClassFile`)
    // -----------------------------------------------------------------------

    fn write_class_body(&mut self, ctx: &CompilerContext<'_>, csym: SymId) {
        let sym = &ctx.syms[csym];
        let is_module = (sym.flags & flags::MODULE) != 0
            || sym.owner.is_some_and(|o| ctx.syms[o].kind == Kind::Mdl);
        let is_package_info = sym.name == ctx.names.package_info;

        let class_flags: u16 = if is_module {
            flags::ACC_MODULE as u16
        } else {
            let mut f = adjust_flags(sym.flags & !flags::DEFAULT);
            if (f & flags::PROTECTED as u16) != 0 {
                f |= flags::PUBLIC as u16;
            }
            f &= (flags::CLASS_FLAGS & !flags::STRICTFP) as u16;
            if (f & flags::INTERFACE as u16) == 0 {
                f |= flags::ACC_SUPER as u16;
            }
            f
        };
        self.put_u2(class_flags);

        // this_class
        let this_idx = if is_module {
            self.pool.put_class_name(ctx, "module-info")
        } else {
            self.pool.put_class(ctx, csym)
        };
        self.put_u2(this_idx);

        // super_class & interfaces
        let (supertype, interfaces) = match &ctx.types[sym.ty].kind {
            TypeKind::Class(ct) => (
                ct.supertype_field,
                ct.interfaces_field.clone().unwrap_or_default(),
            ),
            _ => (None, Vec::new()),
        };

        let super_idx = if is_module {
            0
        } else if let Some(sup) = supertype
            && ctx.types[sup].tag == TypeTag::Class
            && let Some(sup_sym) = ctx.types[sup].tsym
        {
            self.pool.put_class(ctx, sup_sym)
        } else if is_package_info && let Some(obj_sym) = ctx.types[ctx.symtab.object_type].tsym {
            self.pool.put_class(ctx, obj_sym)
        } else {
            0
        };
        self.put_u2(super_idx);

        self.put_u2(interfaces.len() as u16);
        for iface in &interfaces {
            let iface_sym = ctx.types[*iface]
                .tsym
                .unwrap_or_else(|| ctx.types[ctx.symtab.object_type].tsym.unwrap());
            let idx = self.pool.put_class(ctx, iface_sym);
            self.put_u2(idx);
        }

        // Collect members from scope: fields/methods in declaration order,
        // inner classes entered in reverse declaration order (matching javac Scope.getSymbols).
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        if let SymKind::Class(ref cdata) = ctx.syms[csym].detail {
            if let Some(scope) = cdata.members_field {
                let syms = ctx.scopes.local_symbols(scope);
                for &msym in &syms {
                    match ctx.syms[msym].kind {
                        Kind::Var => fields.push(msym),
                        Kind::Mth if (ctx.syms[msym].flags & flags::HYPOTHETICAL) == 0 => {
                            methods.push(msym);
                        }
                        _ => {}
                    }
                }
                for &msym in syms.iter().rev() {
                    if ctx.syms[msym].kind == Kind::Typ {
                        self.pool.enter_inner(ctx, msym);
                    }
                }
            }
            if let Some(ref trans_local) = cdata.trans_local {
                for &local_cls in trans_local {
                    self.pool.enter_inner(ctx, local_cls);
                }
            }
        }

        self.put_u2(fields.len() as u16);
        for fsym in fields {
            self.write_field(ctx, fsym);
        }

        self.put_u2(methods.len() as u16);
        for msym in methods {
            self.write_method(ctx, msym);
        }

        // Class attributes (exact javac 25 order)
        let acount_idx = self.begin_attrs();
        let mut acount: u16 = 0;

        // 1. Signature
        if class_needs_signature(ctx, csym) {
            let alen = self.write_attr(ctx, ctx.names.signature);
            let sig_idx = self.pool.put_signature(ctx, csym);
            self.put_u2(sig_idx);
            self.end_attr(alen);
            acount += 1;
        }

        // 2. SourceFile
        if self.emit_source_file
            && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(ref sf) = cdata.sourcefile
        {
            let simple = Path::new(sf)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(sf);
            let alen = self.write_attr(ctx, ctx.names.source_file);
            let sf_idx = self.pool.put_utf8(ctx, simple);
            self.put_u2(sf_idx);
            self.end_attr(alen);
            acount += 1;
        }

        // 3. Deprecated (flag attrs)
        // Package and module declarations attach annotations / `@Deprecated` to the owning
        // `PackageSymbol` / `ModuleSymbol` (`TypeEnter`), so include the owner's flags/attributes.
        let owner_attr_sym = if is_module || is_package_info {
            ctx.syms[csym].owner
        } else {
            None
        };
        let eff_flags = ctx.syms[csym].flags | owner_attr_sym.map_or(0, |o| ctx.syms[o].flags);
        if ctx.syms[csym].name != ctx.names.package_info
            && ctx.syms[csym].name != ctx.names.module_info
        {
            acount += self.write_flag_attrs(ctx, eff_flags);
        }

        // 4. RuntimeVisibleAnnotations / RuntimeInvisibleAnnotations
        let decl_attrs = if !ctx.syms[csym].metadata.attributes.is_empty() {
            &ctx.syms[csym].metadata.attributes
        } else if let Some(owner) = owner_attr_sym {
            &ctx.syms[owner].metadata.attributes
        } else {
            &ctx.syms[csym].metadata.attributes
        };
        acount += self.write_java_annotations(ctx, decl_attrs);

        // 5. RuntimeVisibleTypeAnnotations / RuntimeInvisibleTypeAnnotations
        acount += self.write_type_annotations(ctx, &ctx.syms[csym].metadata.type_attributes, false);

        // 6. EnclosingMethod
        acount += self.write_enclosing_method_attr(ctx, csym);

        // 7. Module
        if is_module && let Some(msym) = ctx.syms[csym].owner {
            acount += self.write_module_attr(ctx, msym);
        }

        // 8. NestMembers / NestHost
        if !is_module {
            acount += self.write_nest_members_if_needed(ctx, csym);
            acount += self.write_nest_host_if_needed(ctx, csym);
        }

        // 9. Record
        if ctx.syms[csym].is_record() {
            acount += self.write_record_attr(ctx, csym);
        }

        // 10. PermittedSubclasses
        acount += self.write_permitted_subclasses_if_needed(ctx, csym);

        // 11. BootstrapMethods
        if !self.pool.bootstrap_methods.is_empty() {
            self.write_bootstrap_methods(ctx);
            acount += 1;
        }

        // 12. InnerClasses
        if !self.pool.inner_classes.is_empty() {
            self.write_inner_classes(ctx);
            acount += 1;
        }

        self.end_attrs(acount_idx, acount);
    }

    // -----------------------------------------------------------------------
    // Fields (`ClassWriter.writeField`)
    // -----------------------------------------------------------------------

    fn write_field(&mut self, ctx: &CompilerContext<'_>, vsym: SymId) {
        let sym = &ctx.syms[vsym];
        self.put_u2(adjust_flags(sym.flags));
        let name_idx = self.pool.put_name(ctx, sym.name);
        let desc_idx = self.pool.put_descriptor_sym(ctx, vsym);
        self.put_u2(name_idx);
        self.put_u2(desc_idx);

        let acount_idx = self.begin_attrs();
        let mut acount: u16 = 0;

        if let SymKind::Var(ref vdata) = sym.detail
            && let Some(ref cv) = vdata.const_value
        {
            let alen = self.write_attr(ctx, ctx.names.constant_value);
            let cv_idx = self.pool.put_constant(ctx, cv);
            self.put_u2(cv_idx);
            self.end_attr(alen);
            acount += 1;
        }

        acount += self.write_member_attrs(ctx, vsym, false);
        self.end_attrs(acount_idx, acount);
    }

    // -----------------------------------------------------------------------
    // Methods (`ClassWriter.writeMethod`, `writeCode`, `writeStackMap`)
    // -----------------------------------------------------------------------

    fn write_method(&mut self, ctx: &CompilerContext<'_>, msym: SymId) {
        let sym = &ctx.syms[msym];
        self.put_u2(adjust_flags(sym.flags));
        let name_idx = self.pool.put_name(ctx, sym.name);
        let desc_idx = self.pool.put_descriptor_sym(ctx, msym);
        self.put_u2(name_idx);
        self.put_u2(desc_idx);

        let acount_idx = self.begin_attrs();
        let mut acount: u16 = 0;

        // 1. Code
        if let Some(mcode) = self.methods.remove(&msym) {
            let alen = self.write_attr(ctx, ctx.names.code);
            self.write_code(ctx, msym, &mcode);
            self.end_attr(alen);
            acount += 1;
        }

        // 2. Exceptions
        let thrown = method_thrown_types(ctx, msym);
        if !thrown.is_empty() {
            let alen = self.write_attr(ctx, ctx.names.exceptions);
            self.put_u2(thrown.len() as u16);
            for t in thrown {
                let idx = self.pool.put_class_type(ctx, t);
                self.put_u2(idx);
            }
            self.end_attr(alen);
            acount += 1;
        }

        // 3. AnnotationDefault
        if let SymKind::Method(ref mdata) = ctx.syms[msym].detail
            && let Some(ref default_val) = mdata.default_value
        {
            let alen = self.write_attr(ctx, ctx.names.annotation_default);
            self.write_attribute_value(ctx, default_val);
            self.end_attr(alen);
            acount += 1;
        }

        // 4. MethodParameters
        let is_lambda = (ctx.syms[msym].flags & flags::LAMBDA_METHOD) != 0;
        if !is_lambda {
            let req_names = self.requires_param_names(ctx, msym);
            if req_names || requires_param_flags(ctx, msym) {
                acount += self.write_method_parameters_attr(ctx, msym, req_names);
            }
        }

        // 5. Deprecated, Signature, RuntimeVisible/InvisibleAnnotations, RuntimeVisible/InvisibleTypeAnnotations
        acount += self.write_member_attrs(ctx, msym, false);

        // 6. RuntimeVisible/InvisibleParameterAnnotations
        if !is_lambda && let SymKind::Method(ref mdata) = ctx.syms[msym].detail {
            acount += self.write_parameter_attrs(ctx, &mdata.params);
        }

        self.end_attrs(acount_idx, acount);
    }

    fn write_code(&mut self, ctx: &CompilerContext<'_>, msym: SymId, code: &MethodCode) {
        self.put_u2(code.max_stack);
        self.put_u2(code.max_locals);
        self.put_u4(code.code.len() as u32);
        self.databuf.extend_from_slice(&code.code);

        // Exception table
        self.put_u2(code.exception_table.len() as u16);
        for e in &code.exception_table {
            self.put_u2(e.start_pc);
            self.put_u2(e.end_pc);
            self.put_u2(e.handler_pc);
            self.put_u2(e.catch_type);
        }

        let acount_idx = self.begin_attrs();
        let mut acount: u16 = 0;

        // 1. LineNumberTable
        if !code.line_number_table.is_empty() {
            let alen = self.write_attr(ctx, ctx.names.line_number_table);
            self.put_u2(code.line_number_table.len() as u16);
            for e in &code.line_number_table {
                self.put_u2(e.start_pc);
                self.put_u2(e.line_number);
            }
            self.end_attr(alen);
            acount += 1;
        }

        // 2. LocalVariableTable (+ LocalVariableTypeTable if any generic locals)
        let lvt_count: usize = code
            .local_var_table
            .iter()
            .map(|lv| lv.alive_ranges.len())
            .sum();
        if code.var_debug_info && lvt_count > 0 {
            let mut n_generic = 0usize;
            let alen = self.write_attr(ctx, ctx.names.local_variable_table);
            self.put_u2(lvt_count as u16);
            for lv in &code.local_var_table {
                let vname = ctx.syms[lv.sym].name;
                let vty = ctx.syms[lv.sym].ty;
                let is_gen = has_generic_signature(ctx, vty);
                for r in &lv.alive_ranges {
                    self.put_u2(r.start_pc);
                    self.put_u2(r.length);
                    let nidx = self.pool.put_name(ctx, vname);
                    let didx = self.pool.put_descriptor_sym(ctx, lv.sym);
                    self.put_u2(nidx);
                    self.put_u2(didx);
                    self.put_u2(lv.reg);
                    if is_gen {
                        n_generic += 1;
                    }
                }
            }
            self.end_attr(alen);
            acount += 1;

            if n_generic > 0 {
                let alen2 = self.write_attr(ctx, ctx.names.local_variable_type_table);
                self.put_u2(n_generic as u16);
                for lv in &code.local_var_table {
                    let vty = ctx.syms[lv.sym].ty;
                    if !has_generic_signature(ctx, vty) {
                        continue;
                    }
                    let vname = ctx.syms[lv.sym].name;
                    for r in &lv.alive_ranges {
                        self.put_u2(r.start_pc);
                        self.put_u2(r.length);
                        let nidx = self.pool.put_name(ctx, vname);
                        let sidx = self.pool.put_signature(ctx, lv.sym);
                        self.put_u2(nidx);
                        self.put_u2(sidx);
                        self.put_u2(lv.reg);
                    }
                }
                self.end_attr(alen2);
                acount += 1;
            }
        }

        // 3. StackMapTable
        if !code.stack_map_table.is_empty() {
            let alen = self.write_attr(ctx, ctx.names.stack_map_table);
            self.put_u2(code.stack_map_table.len() as u16);
            for frame in &code.stack_map_table {
                self.write_stack_map_frame(ctx, frame);
            }
            self.end_attr(alen);
            acount += 1;
        }

        // 4. RuntimeVisibleTypeAnnotations / RuntimeInvisibleTypeAnnotations (in-code)
        let mut in_code_tas = ctx.syms[msym].metadata.type_attributes.clone();
        in_code_tas.extend(code.code_type_annotations.iter().cloned());
        acount += self.write_type_annotations(ctx, &in_code_tas, true);

        self.end_attrs(acount_idx, acount);
    }

    fn write_stack_map_frame(&mut self, ctx: &CompilerContext<'_>, frame: &StackMapTableFrame) {
        match frame {
            StackMapTableFrame::Same { offset_delta } => {
                if *offset_delta < u16::from(SAME_FRAME_SIZE) {
                    self.put_u1(*offset_delta as u8);
                } else {
                    self.put_u1(SAME_FRAME_EXTENDED);
                    self.put_u2(*offset_delta);
                }
            }
            StackMapTableFrame::SameLocals1StackItem {
                offset_delta,
                stack,
            } => {
                if *offset_delta < u16::from(SAME_FRAME_SIZE) {
                    self.put_u1(SAME_FRAME_SIZE + *offset_delta as u8);
                } else {
                    self.put_u1(SAME_LOCALS_1_STACK_ITEM_EXTENDED);
                    self.put_u2(*offset_delta);
                }
                self.write_verification_type(ctx, *stack);
            }
            StackMapTableFrame::Chop {
                frame_type,
                offset_delta,
            } => {
                self.put_u1(*frame_type);
                self.put_u2(*offset_delta);
            }
            StackMapTableFrame::Append {
                frame_type,
                offset_delta,
                locals,
            } => {
                self.put_u1(*frame_type);
                self.put_u2(*offset_delta);
                for &vt in locals {
                    self.write_verification_type(ctx, vt);
                }
            }
            StackMapTableFrame::Full {
                offset_delta,
                locals,
                stack,
            } => {
                self.put_u1(FULL_FRAME);
                self.put_u2(*offset_delta);
                self.put_u2(locals.len() as u16);
                for &vt in locals {
                    self.write_verification_type(ctx, vt);
                }
                self.put_u2(stack.len() as u16);
                for &vt in stack {
                    self.write_verification_type(ctx, vt);
                }
            }
        }
    }

    fn write_verification_type(&mut self, ctx: &CompilerContext<'_>, vt: VerificationType) {
        match vt {
            VerificationType::Top => self.put_u1(ITEM_TOP),
            VerificationType::Int => self.put_u1(ITEM_INTEGER),
            VerificationType::Float => self.put_u1(ITEM_FLOAT),
            VerificationType::Double => self.put_u1(ITEM_DOUBLE),
            VerificationType::Long => self.put_u1(ITEM_LONG),
            VerificationType::Null => self.put_u1(ITEM_NULL),
            VerificationType::UninitializedThis(_) => self.put_u1(ITEM_UNINITIALIZED_THIS),
            VerificationType::Object(ty) => {
                self.put_u1(ITEM_OBJECT);
                let idx = self.pool.put_class_type(ctx, ty);
                self.put_u2(idx);
            }
            VerificationType::Array(dims, elem) => {
                self.put_u1(ITEM_OBJECT);
                let idx = self.pool.put_class_array_type(ctx, dims, elem);
                self.put_u2(idx);
            }
            VerificationType::Uninitialized(_, offset) => {
                self.put_u1(ITEM_UNINITIALIZED);
                self.put_u2(offset);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Shared member & class attributes
    // -----------------------------------------------------------------------

    fn write_flag_attrs(&mut self, ctx: &CompilerContext<'_>, sym_flags: u64) -> u16 {
        let mut acount = 0u16;
        if (sym_flags & flags::DEPRECATED) != 0 && (sym_flags & flags::MODULE) == 0 {
            let alen = self.write_attr(ctx, ctx.names.deprecated);
            self.end_attr(alen);
            acount += 1;
        }
        acount
    }

    fn write_member_attrs(
        &mut self,
        ctx: &CompilerContext<'_>,
        sym_id: SymId,
        is_record_component: bool,
    ) -> u16 {
        let sym = &ctx.syms[sym_id];
        let mut acount = 0u16;
        if !is_record_component {
            acount += self.write_flag_attrs(ctx, sym.flags);
        }
        let sflags = sym.flags;
        let ctor_has_erased_diff = sym.kind == Kind::Mth
            && sym.is_constructor(ctx.names.init)
            && match &sym.detail {
                SymKind::Method(mdata) => {
                    !mdata.captured_locals.is_empty()
                        || sym
                            .owner
                            .is_some_and(|o| (ctx.syms[o].flags & flags::ENUM) != 0)
                }
                _ => false,
            };
        if (sflags & (flags::SYNTHETIC | flags::BRIDGE)) != flags::SYNTHETIC
            && (sflags & flags::ANONCONSTR) == 0
            && (has_generic_signature(ctx, sym.ty) || ctor_has_erased_diff)
        {
            let alen = self.write_attr(ctx, ctx.names.signature);
            let sig_idx = self.pool.put_signature(ctx, sym_id);
            self.put_u2(sig_idx);
            self.end_attr(alen);
            acount += 1;
        }
        acount += self.write_java_annotations(ctx, &sym.metadata.attributes);
        acount += self.write_type_annotations(ctx, &sym.metadata.type_attributes, false);
        acount
    }

    fn requires_param_names(&self, ctx: &CompilerContext<'_>, msym: SymId) -> bool {
        if self.emit_parameters {
            return true;
        }
        let sym = &ctx.syms[msym];
        sym.is_constructor(ctx.names.init) && (sym.flags & flags::RECORD) != 0
    }

    fn write_method_parameters_attr(
        &mut self,
        ctx: &CompilerContext<'_>,
        msym: SymId,
        write_param_names: bool,
    ) -> u16 {
        let SymKind::Method(ref mdata) = ctx.syms[msym].detail else {
            return 0;
        };
        let all_params: Vec<SymId> = mdata
            .extra_params
            .iter()
            .chain(mdata.params.iter())
            .chain(mdata.captured_locals.iter())
            .copied()
            .collect();
        if all_params.is_empty() {
            return 0;
        }
        let m_synth = (ctx.syms[msym].flags & flags::SYNTHETIC) as u16;
        let alen = self.write_attr(ctx, ctx.names.method_parameters);
        self.put_u1(all_params.len() as u8);
        for psym in all_params {
            let pflags =
                (ctx.syms[psym].flags & (flags::FINAL | flags::SYNTHETIC | flags::MANDATED)) as u16
                    | m_synth;
            let name_idx = if write_param_names {
                self.pool.put_name(ctx, ctx.syms[psym].name)
            } else {
                0
            };
            self.put_u2(name_idx);
            self.put_u2(pflags);
        }
        self.end_attr(alen);
        1
    }

    fn write_parameter_attrs(&mut self, ctx: &CompilerContext<'_>, params: &[SymId]) -> u16 {
        let mut has_visible = false;
        let mut has_invisible = false;
        for &psym in params {
            for a in &ctx.syms[psym].metadata.attributes {
                match get_retention(ctx, a.ty) {
                    RetentionPolicy::Runtime => has_visible = true,
                    RetentionPolicy::Class => has_invisible = true,
                    RetentionPolicy::Source => {}
                }
            }
        }
        let mut acount = 0u16;
        if has_visible {
            let alen = self.write_attr(ctx, ctx.names.runtime_visible_parameter_annotations);
            self.write_param_annotations(ctx, params, RetentionPolicy::Runtime);
            self.end_attr(alen);
            acount += 1;
        }
        if has_invisible {
            let alen = self.write_attr(ctx, ctx.names.runtime_invisible_parameter_annotations);
            self.write_param_annotations(ctx, params, RetentionPolicy::Class);
            self.end_attr(alen);
            acount += 1;
        }
        acount
    }

    fn write_param_annotations(
        &mut self,
        ctx: &CompilerContext<'_>,
        params: &[SymId],
        retention: RetentionPolicy,
    ) {
        self.put_u1(params.len() as u8);
        for &psym in params {
            let matching: Vec<&Compound> = ctx.syms[psym]
                .metadata
                .attributes
                .iter()
                .filter(|a| get_retention(ctx, a.ty) == retention)
                .collect();
            self.put_u2(matching.len() as u16);
            for a in matching {
                self.write_compound_attribute(ctx, a);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Annotations & Type Annotations
    // -----------------------------------------------------------------------

    fn write_java_annotations(&mut self, ctx: &CompilerContext<'_>, attrs: &[Compound]) -> u16 {
        if attrs.is_empty() {
            return 0;
        }
        let mut visibles = Vec::new();
        let mut invisibles = Vec::new();
        for a in attrs {
            match get_retention(ctx, a.ty) {
                RetentionPolicy::Source => {}
                RetentionPolicy::Class => invisibles.push(a),
                RetentionPolicy::Runtime => visibles.push(a),
            }
        }
        let mut acount = 0u16;
        if !visibles.is_empty() {
            let alen = self.write_attr(ctx, ctx.names.runtime_visible_annotations);
            self.put_u2(visibles.len() as u16);
            for a in visibles {
                self.write_compound_attribute(ctx, a);
            }
            self.end_attr(alen);
            acount += 1;
        }
        if !invisibles.is_empty() {
            let alen = self.write_attr(ctx, ctx.names.runtime_invisible_annotations);
            self.put_u2(invisibles.len() as u16);
            for a in invisibles {
                self.write_compound_attribute(ctx, a);
            }
            self.end_attr(alen);
            acount += 1;
        }
        acount
    }

    fn write_type_annotations(
        &mut self,
        ctx: &CompilerContext<'_>,
        type_annos: &[TypeCompound],
        in_code: bool,
    ) -> u16 {
        if type_annos.is_empty() {
            return 0;
        }
        let mut visibles = Vec::new();
        let mut invisibles = Vec::new();
        for tc in type_annos {
            if tc.position.target_type == TargetType::Unknown {
                continue;
            }
            if is_local_target_type(tc.position.target_type) != in_code {
                continue;
            }
            if in_code && !tc.position.is_valid_offset && tc.position.exception_index < 0 {
                continue;
            }
            match get_retention(ctx, tc.compound.ty) {
                RetentionPolicy::Source => {}
                RetentionPolicy::Class => invisibles.push(tc),
                RetentionPolicy::Runtime => visibles.push(tc),
            }
        }
        let mut acount = 0u16;
        if !visibles.is_empty() {
            let alen = self.write_attr(ctx, ctx.names.runtime_visible_type_annotations);
            self.put_u2(visibles.len() as u16);
            for tc in visibles {
                self.write_type_annotation(ctx, tc);
            }
            self.end_attr(alen);
            acount += 1;
        }
        if !invisibles.is_empty() {
            let alen = self.write_attr(ctx, ctx.names.runtime_invisible_type_annotations);
            self.put_u2(invisibles.len() as u16);
            for tc in invisibles {
                self.write_type_annotation(ctx, tc);
            }
            self.end_attr(alen);
            acount += 1;
        }
        acount
    }

    fn write_compound_attribute(&mut self, ctx: &CompilerContext<'_>, c: &Compound) {
        let desc_idx = self.pool.put_descriptor_type(ctx, c.ty);
        self.put_u2(desc_idx);
        self.put_u2(c.values.len() as u16);
        for (elem_sym, val) in &c.values {
            let name_idx = self.pool.put_name(ctx, ctx.syms[*elem_sym].name);
            self.put_u2(name_idx);
            self.write_attribute_value(ctx, val);
        }
    }

    fn write_attribute_value(&mut self, ctx: &CompilerContext<'_>, attr: &Attribute) {
        match attr {
            Attribute::Constant { ty, value } => {
                if ctx.types[*ty].tag == TypeTag::Class {
                    self.put_u1(b's');
                    let idx = match value {
                        ConstValue::String(s) => self.pool.put_utf8(ctx, s),
                        ConstValue::Utf16(u) => {
                            let bytes = crate::util::convert::utf16_to_mutf8(u);
                            self.pool.put_utf8_bytes(ctx, bytes)
                        }
                        _ => self.pool.put_utf8(ctx, ""),
                    };
                    self.put_u2(idx);
                } else {
                    let tag_byte = match ctx.types[*ty].tag {
                        TypeTag::Byte => b'B',
                        TypeTag::Char => b'C',
                        TypeTag::Short => b'S',
                        TypeTag::Int => b'I',
                        TypeTag::Long => b'J',
                        TypeTag::Float => b'F',
                        TypeTag::Double => b'D',
                        TypeTag::Boolean => b'Z',
                        _ => b'I',
                    };
                    self.put_u1(tag_byte);
                    let cidx = self.pool.put_constant(ctx, value);
                    self.put_u2(cidx);
                }
            }
            Attribute::Enum { value, .. } => {
                self.put_u1(b'e');
                let desc_idx = self.pool.put_descriptor_type(ctx, ctx.syms[*value].ty);
                let name_idx = self.pool.put_name(ctx, ctx.syms[*value].name);
                self.put_u2(desc_idx);
                self.put_u2(name_idx);
            }
            Attribute::Class { class_type, .. } | Attribute::UnresolvedClass { class_type, .. } => {
                self.put_u1(b'c');
                let desc_idx = self.pool.put_descriptor_type(ctx, *class_type);
                self.put_u2(desc_idx);
            }
            Attribute::Compound(c) => {
                self.put_u1(b'@');
                self.write_compound_attribute(ctx, c);
            }
            Attribute::TypeCompound(tc) => {
                self.put_u1(b'@');
                self.write_compound_attribute(ctx, &tc.compound);
            }
            Attribute::Array { values, .. } => {
                self.put_u1(b'[');
                self.put_u2(values.len() as u16);
                for v in values {
                    self.write_attribute_value(ctx, v);
                }
            }
            Attribute::Error { .. } => {}
        }
    }

    fn write_type_annotation(&mut self, ctx: &CompilerContext<'_>, tc: &TypeCompound) {
        self.write_type_annotation_position(&tc.position);
        self.write_compound_attribute(ctx, &tc.compound);
    }

    fn write_type_annotation_position(&mut self, p: &TypeAnnotationPosition) {
        self.put_u1(p.target_type as u8);
        match p.target_type {
            TargetType::Instanceof
            | TargetType::New
            | TargetType::ConstructorReference
            | TargetType::MethodReference => {
                self.put_u2(p.offset as u16);
            }
            TargetType::LocalVariable | TargetType::ResourceVariable => {
                self.put_u2(p.lvar_offset.len() as u16);
                for i in 0..p.lvar_offset.len() {
                    self.put_u2(p.lvar_offset[i] as u16);
                    self.put_u2(p.lvar_length[i] as u16);
                    self.put_u2(p.lvar_index[i] as u16);
                }
            }
            TargetType::ExceptionParameter => {
                self.put_u2(p.exception_index as u16);
            }
            TargetType::MethodReceiver | TargetType::MethodReturn | TargetType::Field => {}
            TargetType::ClassTypeParameter
            | TargetType::MethodTypeParameter
            | TargetType::MethodFormalParameter => {
                self.put_u1(p.parameter_index as u8);
            }
            TargetType::ClassTypeParameterBound | TargetType::MethodTypeParameterBound => {
                self.put_u1(p.parameter_index as u8);
                self.put_u1(p.bound_index as u8);
            }
            TargetType::ClassExtends | TargetType::Throws => {
                self.put_u2(p.type_index as u16);
            }
            TargetType::Cast
            | TargetType::ConstructorInvocationTypeArgument
            | TargetType::MethodInvocationTypeArgument
            | TargetType::ConstructorReferenceTypeArgument
            | TargetType::MethodReferenceTypeArgument => {
                self.put_u2(p.offset as u16);
                self.put_u1(p.type_index as u8);
            }
            TargetType::Unknown => {}
        }
        self.put_u1(p.location.len() as u8);
        for entry in &p.location {
            self.put_u1(entry.kind);
            self.put_u1(entry.arg);
        }
    }

    // -----------------------------------------------------------------------
    // EnclosingMethod, Module, NestHost, NestMembers, Record, PermittedSubclasses, BSM, InnerClasses
    // -----------------------------------------------------------------------

    fn write_enclosing_method_attr(&mut self, ctx: &CompilerContext<'_>, csym: SymId) -> u16 {
        let sym = &ctx.syms[csym];
        let owner_is_mth = sym.owner.is_some_and(|o| ctx.syms[o].kind == Kind::Mth);
        let is_anon = sym.name == ctx.names.empty;
        if !owner_is_mth && !is_anon {
            return 0;
        }
        let Some(owner) = sym.owner else { return 0 };
        let Some(encl_cls) = encl_class(ctx, owner) else {
            return 0;
        };
        let alen = self.write_attr(ctx, ctx.names.enclosing_method);
        let cls_idx = self.pool.put_class(ctx, encl_cls);
        self.put_u2(cls_idx);

        let encl_meth = if let SymKind::Class(ref cdata) = sym.detail
            && let Some(em) = cdata.enclosing_method
        {
            Some(em)
        } else if (ctx.syms[owner].flags & flags::BLOCK) != 0 || ctx.syms[owner].kind != Kind::Mth {
            None
        } else {
            Some(owner)
        };
        let nat_idx = match encl_meth {
            Some(m) => self.pool.put_name_and_type(ctx, m),
            None => 0,
        };
        self.put_u2(nat_idx);
        self.end_attr(alen);
        1
    }

    fn write_module_attr(&mut self, ctx: &CompilerContext<'_>, msym: SymId) -> u16 {
        let SymKind::Module(ref mdata) = ctx.syms[msym].detail else {
            return 0;
        };
        let alen = self.write_attr(ctx, ctx.names.module_attr);
        let mod_idx = self.pool.put_module(ctx, msym);
        self.put_u2(mod_idx);
        let mut mflags: u16 = 0;
        if mdata.is_open {
            mflags |= 0x0020; // ACC_OPEN
        }
        if (ctx.syms[msym].flags & flags::SYNTHETIC) != 0 {
            mflags |= 0x1000;
        }
        if (ctx.syms[msym].flags & flags::MANDATED) != 0 {
            mflags |= 0x8000;
        }
        self.put_u2(mflags);
        let ver_idx = match mdata.version {
            Some(v) => self.pool.put_name(ctx, v),
            None => 0,
        };
        self.put_u2(ver_idx);

        // requires
        self.put_u2(mdata.requires.len() as u16);
        for req in &mdata.requires {
            let ridx = self.pool.put_module(ctx, req.module);
            self.put_u2(ridx);
            self.put_u2(req.flags);
            let rver = match req.version {
                Some(v) => self.pool.put_name(ctx, v),
                None => 0,
            };
            self.put_u2(rver);
        }

        // exports
        self.put_u2(mdata.exports.len() as u16);
        for exp in &mdata.exports {
            let pidx = self.pool.put_package(ctx, exp.package);
            self.put_u2(pidx);
            self.put_u2(exp.flags);
            match &exp.modules {
                None => self.put_u2(0),
                Some(mods) => {
                    self.put_u2(mods.len() as u16);
                    for &m in mods {
                        let midx = self.pool.put_module(ctx, m);
                        self.put_u2(midx);
                    }
                }
            }
        }

        // opens
        self.put_u2(mdata.opens.len() as u16);
        for op in &mdata.opens {
            let pidx = self.pool.put_package(ctx, op.package);
            self.put_u2(pidx);
            self.put_u2(op.flags);
            match &op.modules {
                None => self.put_u2(0),
                Some(mods) => {
                    self.put_u2(mods.len() as u16);
                    for &m in mods {
                        let midx = self.pool.put_module(ctx, m);
                        self.put_u2(midx);
                    }
                }
            }
        }

        // uses
        self.put_u2(mdata.uses.len() as u16);
        for &u in &mdata.uses {
            let uidx = self.pool.put_class(ctx, u);
            self.put_u2(uidx);
        }

        // provides (merged by service, preserving insertion order)
        let mut merged: IndexMap<SymId, IndexSet<SymId>> = IndexMap::new();
        for p in &mdata.provides {
            let set = merged.entry(p.service).or_default();
            for &imp in &p.impls {
                set.insert(imp);
            }
        }
        self.put_u2(merged.len() as u16);
        for (srvc, impls) in merged {
            let sidx = self.pool.put_class(ctx, srvc);
            self.put_u2(sidx);
            self.put_u2(impls.len() as u16);
            for imp in impls {
                let iidx = self.pool.put_class(ctx, imp);
                self.put_u2(iidx);
            }
        }

        self.end_attr(alen);
        1
    }

    fn write_nest_members_if_needed(&mut self, ctx: &CompilerContext<'_>, csym: SymId) -> u16 {
        let owner_is_pkg = ctx.syms[csym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Pck);
        if !owner_is_pkg {
            return 0;
        }
        let mut nested = IndexSet::new();
        list_nested(ctx, csym, &mut nested);
        if let SymKind::Class(ref cdata) = ctx.syms[csym].detail {
            for &nm in &cdata.nest_members {
                nested.insert(nm);
            }
        }
        if nested.is_empty() {
            return 0;
        }
        let alen = self.write_attr(ctx, ctx.names.nest_members);
        self.put_u2(nested.len() as u16);
        for nm in nested {
            let idx = self.pool.put_class(ctx, nm);
            self.put_u2(idx);
        }
        self.end_attr(alen);
        1
    }

    fn write_nest_host_if_needed(&mut self, ctx: &CompilerContext<'_>, csym: SymId) -> u16 {
        let explicit_host = match &ctx.syms[csym].detail {
            SymKind::Class(c) => c.nest_host,
            _ => None,
        };
        let host = explicit_host.or_else(|| {
            if ctx.syms[csym]
                .owner
                .is_some_and(|o| ctx.syms[o].kind != Kind::Pck)
            {
                Some(outermost_class(ctx, csym))
            } else {
                None
            }
        });
        let Some(host_sym) = host else { return 0 };
        if host_sym == csym {
            return 0;
        }
        let alen = self.write_attr(ctx, ctx.names.nest_host);
        let idx = self.pool.put_class(ctx, host_sym);
        self.put_u2(idx);
        self.end_attr(alen);
        1
    }

    fn write_record_attr(&mut self, ctx: &CompilerContext<'_>, csym: SymId) -> u16 {
        let SymKind::Class(ref cdata) = ctx.syms[csym].detail else {
            return 0;
        };
        let components = cdata.record_components.clone();
        let alen = self.write_attr(ctx, ctx.names.record_attr);
        self.put_u2(components.len() as u16);
        for comp in components {
            let nidx = self.pool.put_name(ctx, ctx.syms[comp].name);
            let didx = self.pool.put_descriptor_sym(ctx, comp);
            self.put_u2(nidx);
            self.put_u2(didx);
            let acount_idx = self.begin_attrs();
            let acount = self.write_member_attrs(ctx, comp, true);
            self.end_attrs(acount_idx, acount);
        }
        self.end_attr(alen);
        1
    }

    fn write_permitted_subclasses_if_needed(
        &mut self,
        ctx: &CompilerContext<'_>,
        csym: SymId,
    ) -> u16 {
        let SymKind::Class(ref cdata) = ctx.syms[csym].detail else {
            return 0;
        };
        if cdata.permitted.is_empty() {
            return 0;
        }
        let permitted = cdata.permitted.clone();
        let alen = self.write_attr(ctx, ctx.names.permitted_subclasses);
        self.put_u2(permitted.len() as u16);
        for sub in permitted {
            let idx = self.pool.put_class(ctx, sub);
            self.put_u2(idx);
        }
        self.end_attr(alen);
        1
    }

    fn write_bootstrap_methods(&mut self, ctx: &CompilerContext<'_>) {
        let alen = self.write_attr(ctx, ctx.names.bootstrap_methods);
        // Resolve nested condy static arguments until BSM table stabilizes
        loop {
            let prev_len = self.pool.bootstrap_methods.len();
            let snapshot = self.pool.bootstrap_methods.clone();
            for entry in &snapshot {
                for arg in &entry.static_args {
                    self.pool.put_loadable(ctx, arg);
                }
            }
            if self.pool.bootstrap_methods.len() == prev_len {
                break;
            }
        }
        let entries = self.pool.bootstrap_methods.clone();
        self.put_u2(entries.len() as u16);
        for entry in &entries {
            let mh_idx = self
                .pool
                .put_method_handle(ctx, entry.bsm_kind, entry.bsm_sym);
            self.put_u2(mh_idx);
            self.put_u2(entry.static_args.len() as u16);
            for arg in &entry.static_args {
                let aidx = self.pool.put_loadable(ctx, arg);
                self.put_u2(aidx);
            }
        }
        self.end_attr(alen);
    }

    fn write_inner_classes(&mut self, ctx: &CompilerContext<'_>) {
        let alen = self.write_attr(ctx, ctx.names.inner_classes);
        let inners: Vec<SymId> = self.pool.inner_classes.iter().copied().collect();
        self.put_u2(inners.len() as u16);
        for inner in inners {
            let sym = &ctx.syms[inner];
            let mut f = adjust_flags(sym.flags);
            if (f & flags::INTERFACE as u16) != 0 {
                f |= flags::ABSTRACT as u16;
            }
            if enum_needs_abstract(ctx, inner) {
                f |= flags::ABSTRACT as u16;
            }
            f &= !(flags::STRICTFP as u16);

            let inner_idx = self.pool.put_class(ctx, inner);
            let is_named = sym.name != ctx.names.empty;
            let outer_idx = if is_named
                && let Some(owner) = sym.owner
                && ctx.syms[owner].kind == Kind::Typ
            {
                self.pool.put_class(ctx, owner)
            } else {
                0
            };
            let name_idx = if is_named {
                self.pool.put_name(ctx, sym.name)
            } else {
                0
            };
            self.put_u2(inner_idx);
            self.put_u2(outer_idx);
            self.put_u2(name_idx);
            self.put_u2(f);
        }
        self.end_attr(alen);
    }
}

// ---------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------

fn method_arity(ctx: &CompilerContext<'_>, ty: TypeId) -> usize {
    match &ctx.types[ty].kind {
        TypeKind::Method(m) => m.argtypes.len(),
        TypeKind::ForAll { qtype, .. } => method_arity(ctx, *qtype),
        _ => 0,
    }
}

/// Match `ClassSymbol.markAbstractIfNeeded`: an enum class extending `java.lang.Enum`
/// that is not `final` or already `abstract` gets `ACC_ABSTRACT` in `InnerClasses`
/// if it declares or inherits any unimplemented abstract method.
fn enum_needs_abstract(ctx: &CompilerContext<'_>, inner: SymId) -> bool {
    let sym = &ctx.syms[inner];
    if (sym.flags & flags::ENUM) == 0 || (sym.flags & (flags::FINAL | flags::ABSTRACT)) != 0 {
        return false;
    }
    let TypeKind::Class(ref ct) = ctx.types[sym.ty].kind else {
        return false;
    };
    let Some(super_ty) = ct.supertype_field else {
        return false;
    };
    if ctx.types[super_ty].tsym != ctx.types[ctx.symtab.enum_type].tsym {
        return false;
    }
    let mut declared_concrete: Vec<(NameId, usize)> = Vec::new();
    if let SymKind::Class(ref cd) = sym.detail
        && let Some(sc) = cd.members_field
    {
        for m in ctx.scopes.local_symbols(sc) {
            if ctx.syms[m].kind == Kind::Mth {
                let mf = ctx.syms[m].flags;
                if (mf & (flags::ABSTRACT | flags::DEFAULT | flags::PRIVATE)) == flags::ABSTRACT {
                    return true;
                }
                if (mf & flags::ABSTRACT) == 0 && (mf & flags::STATIC) == 0 {
                    declared_concrete.push((ctx.syms[m].name, method_arity(ctx, ctx.syms[m].ty)));
                }
            }
        }
    }
    let mut visited: IndexSet<SymId> = IndexSet::new();
    let mut stack: Vec<TypeId> = ct.interfaces_field.clone().unwrap_or_default();
    let mut abstract_intfs: Vec<SymId> = Vec::new();
    let mut default_methods: Vec<(NameId, usize)> = Vec::new();
    while let Some(ity) = stack.pop() {
        let Some(isym) = ctx.types[ity].tsym else {
            continue;
        };
        if !visited.insert(isym) {
            continue;
        }
        if let SymKind::Class(ref cd) = ctx.syms[isym].detail
            && let Some(sc) = cd.members_field
        {
            for m in ctx.scopes.local_symbols(sc) {
                if ctx.syms[m].kind != Kind::Mth {
                    continue;
                }
                let mf = ctx.syms[m].flags;
                if (mf & flags::DEFAULT) != 0 {
                    default_methods.push((ctx.syms[m].name, method_arity(ctx, ctx.syms[m].ty)));
                } else if (mf & (flags::ABSTRACT | flags::PRIVATE | flags::STATIC))
                    == flags::ABSTRACT
                {
                    abstract_intfs.push(m);
                }
            }
        }
        if let TypeKind::Class(ref ict) = ctx.types[ctx.syms[isym].ty].kind
            && let Some(ref parents) = ict.interfaces_field
        {
            stack.extend(parents.iter().copied());
        }
    }
    for base_ty in [ctx.symtab.enum_type, ctx.symtab.object_type] {
        if let Some(bsym) = ctx.types[base_ty].tsym
            && let SymKind::Class(ref cd) = ctx.syms[bsym].detail
            && let Some(sc) = cd.members_field
        {
            for m in ctx.scopes.local_symbols(sc) {
                if ctx.syms[m].kind == Kind::Mth
                    && (ctx.syms[m].flags & (flags::ABSTRACT | flags::STATIC | flags::PRIVATE)) == 0
                {
                    declared_concrete.push((ctx.syms[m].name, method_arity(ctx, ctx.syms[m].ty)));
                }
            }
        }
    }
    for absm in abstract_intfs {
        let name = ctx.syms[absm].name;
        let arity = method_arity(ctx, ctx.syms[absm].ty);
        if !declared_concrete
            .iter()
            .any(|&(n, a)| n == name && a == arity)
            && !default_methods
                .iter()
                .any(|&(n, a)| n == name && a == arity)
        {
            return true;
        }
    }
    false
}

fn adjust_flags(sym_flags: u64) -> u16 {
    let mut res = (sym_flags as u16) & !(flags::STRICTFP as u16);
    if (sym_flags & flags::BRIDGE) != 0 {
        res |= flags::ACC_BRIDGE as u16;
    }
    if (sym_flags & flags::VARARGS) != 0 {
        res |= flags::ACC_VARARGS as u16;
    }
    if (sym_flags & flags::DEFAULT) != 0 {
        res &= !(flags::ABSTRACT as u16);
    }
    res
}

fn method_thrown_types(ctx: &CompilerContext<'_>, msym: SymId) -> Vec<TypeId> {
    let e = erasure(ctx, ctx.syms[msym].ty);
    if let TypeKind::Method(ref mt) = ctx.types[e].kind {
        mt.thrown.clone()
    } else {
        Vec::new()
    }
}

fn requires_param_flags(ctx: &CompilerContext<'_>, msym: SymId) -> bool {
    let SymKind::Method(ref mdata) = ctx.syms[msym].detail else {
        return false;
    };
    let check = |p: &SymId| (ctx.syms[*p].flags & (flags::SYNTHETIC | flags::MANDATED)) != 0;
    if !mdata.extra_params.is_empty() {
        return mdata.extra_params.iter().any(check);
    }
    mdata.params.iter().any(check)
}

fn get_retention(ctx: &CompilerContext<'_>, anno_ty: TypeId) -> RetentionPolicy {
    if let Some(tsym) = ctx.types[anno_ty].tsym
        && let SymKind::Class(ref cdata) = ctx.syms[tsym].detail
        && let Some(ref meta) = cdata.annotation_type_metadata
        && let Some(ret) = meta.retention
    {
        return ret;
    }
    RetentionPolicy::Class
}

fn is_local_target_type(t: TargetType) -> bool {
    matches!(
        t,
        TargetType::LocalVariable
            | TargetType::ResourceVariable
            | TargetType::ExceptionParameter
            | TargetType::Instanceof
            | TargetType::New
            | TargetType::ConstructorReference
            | TargetType::MethodReference
            | TargetType::Cast
            | TargetType::ConstructorInvocationTypeArgument
            | TargetType::MethodInvocationTypeArgument
            | TargetType::ConstructorReferenceTypeArgument
            | TargetType::MethodReferenceTypeArgument
    )
}

fn list_nested(ctx: &CompilerContext<'_>, sym: SymId, seen: &mut IndexSet<SymId>) {
    if ctx.syms[sym].kind != Kind::Typ {
        return;
    }
    if ctx.syms[sym]
        .owner
        .is_some_and(|o| ctx.syms[o].kind != Kind::Pck)
    {
        seen.insert(sym);
    }
    if let SymKind::Class(ref cdata) = ctx.syms[sym].detail {
        if let Some(scope) = cdata.members_field {
            for m in ctx.scopes.local_symbols(scope).into_iter().rev() {
                list_nested(ctx, m, seen);
            }
        }
        if let Some(ref trans_local) = cdata.trans_local {
            for &local in trans_local {
                list_nested(ctx, local, seen);
            }
        }
    }
}

fn outermost_class(ctx: &CompilerContext<'_>, mut csym: SymId) -> SymId {
    let mut outermost = csym;
    while let Some(owner) = ctx.syms[csym].owner {
        if ctx.syms[owner].kind == Kind::Typ {
            outermost = owner;
        }
        csym = owner;
    }
    outermost
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::{
        ClassSymData, Completer, ConstValue, MethodSymData, SymData, SymKind, VarSymData, flags,
    };
    use crate::comp::env::{AttrContext, EnvData};
    use crate::jvm::bytecodes::{
        ALOAD_0, GETSTATIC, ILOAD_0, INVOKESPECIAL, INVOKEVIRTUAL, IRETURN, LDC1, RETURN,
    };
    use crate::jvm::class_file::{
        CONSTANT_CLASS, CONSTANT_FIELDREF, CONSTANT_METHODREF, CONSTANT_NAMEANDTYPE,
        CONSTANT_STRING, CONSTANT_UTF8, JAVA_25_MAJOR, JAVA_25_MINOR, JAVA_MAGIC,
    };
    use crate::jvm::codegen::gen_class;
    use crate::tree::{BinaryOp, PolyKind, TreeKind, TreeNode};
    use jolt_classpath::ClassPath;

    fn read_u1(bytes: &[u8], off: &mut usize) -> u8 {
        let v = bytes[*off];
        *off += 1;
        v
    }

    fn read_u2(bytes: &[u8], off: &mut usize) -> u16 {
        let v = u16::from_be_bytes([bytes[*off], bytes[*off + 1]]);
        *off += 2;
        v
    }

    fn read_u4(bytes: &[u8], off: &mut usize) -> u32 {
        let v = u32::from_be_bytes([
            bytes[*off],
            bytes[*off + 1],
            bytes[*off + 2],
            bytes[*off + 3],
        ]);
        *off += 4;
        v
    }

    fn build_hello_world(ctx: &mut CompilerContext<'_>) -> (crate::comp::env::EnvId, TreeId) {
        let src_idx = ctx.log.add_source(
            "HelloWorld.java".into(),
            "public class HelloWorld {\n  public static void main(String[] args) {\n    System.out.println(\"Hello, World!\");\n  }\n}\n".to_owned(),
        );

        let cls_name = ctx.names.from_str("HelloWorld");
        let csym = ctx.syms.alloc(SymData {
            kind: Kind::Typ,
            flags: flags::PUBLIC,
            name: cls_name,
            owner: Some(ctx.symtab.unnamed_package),
            ty: ctx.symtab.no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Class(ClassSymData {
                members_field: None,
                fullname: cls_name,
                flatname: cls_name,
                sourcefile: Some("HelloWorld.java".to_owned()),
                is_binary: false,
                trans_local: None,
                record_components: Vec::new(),
                permitted: Vec::new(),
                nest_host: None,
                nest_members: Vec::new(),
                enclosing_method: None,
                annotation_type_metadata: None,
            }),
        });
        let ctype = ctx.types.alloc_class(ctx.symtab.no_type, Vec::new(), csym);
        if let TypeKind::Class(ref mut ct) = ctx.types[ctype].kind {
            ct.supertype_field = Some(ctx.symtab.object_type);
        }
        ctx.syms[csym].ty = ctype;
        let cscope = ctx.scopes.create_writeable(csym, None);
        if let SymKind::Class(ref mut c) = ctx.syms[csym].detail {
            c.members_field = Some(cscope);
        }

        // Constructor: public HelloWorld() { super(); }
        let obj_sym = ctx.types[ctx.symtab.object_type].tsym.unwrap();
        let void_no_args = ctx.types.alloc_method(
            Vec::new(),
            ctx.symtab.void_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let obj_init = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC,
            name: ctx.names.init,
            owner: Some(obj_sym),
            ty: void_no_args,
            erasure_field: Some(void_no_args),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        let init_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC,
            name: ctx.names.init,
            owner: Some(csym),
            ty: void_no_args,
            erasure_field: Some(void_no_args),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        ctx.scopes.enter(cscope, ctx.names.init, init_sym);

        let super_ident = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(void_no_args),
            kind: TreeKind::Ident {
                name: ctx.names._super,
                sym: Some(obj_init),
            },
        });
        let super_apply = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(ctx.symtab.void_type),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: super_ident,
                args: Vec::new(),
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        });
        let super_exec = ctx
            .trees
            .alloc(TreeNode::new(0, TreeKind::Exec { expr: super_apply }));
        let init_body = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Block {
                flags: 0,
                stats: vec![super_exec],
                endpos: 0,
            },
        ));
        let init_mods = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Modifiers {
                flags: flags::PUBLIC,
                annotations: Vec::new(),
            },
        ));
        let init_decl = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::MethodDecl {
                mods: init_mods,
                name: ctx.names.init,
                restype: None,
                typarams: Vec::new(),
                recvparam: None,
                params: Vec::new(),
                thrown: Vec::new(),
                body: Some(init_body),
                default_value: None,
                sym: Some(init_sym),
            },
        ));

        // main(String[] args) { System.out.println("Hello, World!"); }
        let str_arr_ty = ctx
            .types
            .alloc_array(ctx.symtab.string_type, ctx.symtab.array_class);
        let main_mtype = ctx.types.alloc_method(
            vec![str_arr_ty],
            ctx.symtab.void_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let main_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC,
            name: ctx.names.main,
            owner: Some(csym),
            ty: main_mtype,
            erasure_field: Some(main_mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        let args_name = ctx.names.from_str("args");
        let args_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::PARAMETER,
            name: args_name,
            owner: Some(main_sym),
            ty: str_arr_ty,
            erasure_field: Some(str_arr_ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                is_param: true,
                ..Default::default()
            }),
        });
        if let SymKind::Method(ref mut m) = ctx.syms[main_sym].detail {
            m.params.push(args_sym);
        }
        ctx.scopes.enter(cscope, ctx.names.main, main_sym);

        // External symbols: java.lang.System, java.io.PrintStream, System.out, PrintStream.println(String)
        let sys_name = ctx.names.from_str("java.lang.System");
        let sys_sym = ctx.symtab.enter_class(
            ctx.symtab.java_base,
            sys_name,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        let sys_ty = ctx.syms[sys_sym].ty;

        let ps_name = ctx.names.from_str("java.io.PrintStream");
        let ps_sym = ctx.symtab.enter_class(
            ctx.symtab.java_base,
            ps_name,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        let ps_ty = ctx.syms[ps_sym].ty;

        let out_name = ctx.names.from_str("out");
        let out_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::PUBLIC | flags::STATIC | flags::FINAL,
            name: out_name,
            owner: Some(sys_sym),
            ty: ps_ty,
            erasure_field: Some(ps_ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData::default()),
        });

        let println_name = ctx.names.from_str("println");
        let println_mtype = ctx.types.alloc_method(
            vec![ctx.symtab.string_type],
            ctx.symtab.void_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let println_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC,
            name: println_name,
            owner: Some(ps_sym),
            ty: println_mtype,
            erasure_field: Some(println_mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });

        let sys_ident = ctx.trees.alloc(TreeNode {
            pos: 70,
            end_pos: 76,
            ty: Some(sys_ty),
            kind: TreeKind::Ident {
                name: ctx.names.from_str("System"),
                sym: Some(sys_sym),
            },
        });
        let sys_out = ctx.trees.alloc(TreeNode {
            pos: 70,
            end_pos: 80,
            ty: Some(ps_ty),
            kind: TreeKind::Select {
                selected: sys_ident,
                name: out_name,
                sym: Some(out_sym),
            },
        });
        let sys_out_println = ctx.trees.alloc(TreeNode {
            pos: 70,
            end_pos: 88,
            ty: Some(println_mtype),
            kind: TreeKind::Select {
                selected: sys_out,
                name: println_name,
                sym: Some(println_sym),
            },
        });
        let hello_ty = ctx.types.alloc_const(
            ctx.symtab.string_type,
            ConstValue::String("Hello, World!".to_owned()),
        );
        let hello_lit = ctx.trees.alloc(TreeNode {
            pos: 89,
            end_pos: 104,
            ty: Some(hello_ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Class,
                value: Some(ConstValue::String("Hello, World!".to_owned())),
            },
        });
        let call = ctx.trees.alloc(TreeNode {
            pos: 70,
            end_pos: 105,
            ty: Some(ctx.symtab.void_type),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: sys_out_println,
                args: vec![hello_lit],
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        });
        let call_stmt = ctx.trees.alloc(TreeNode {
            pos: 70,
            end_pos: 106,
            ty: None,
            kind: TreeKind::Exec { expr: call },
        });
        let main_body = ctx.trees.alloc(TreeNode {
            pos: 65,
            end_pos: 109,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![call_stmt],
                endpos: 109,
            },
        });
        let main_mods = ctx.trees.alloc(TreeNode::new(
            28,
            TreeKind::Modifiers {
                flags: flags::PUBLIC | flags::STATIC,
                annotations: Vec::new(),
            },
        ));
        let args_mods = ctx.trees.alloc(TreeNode::new(
            52,
            TreeKind::Modifiers {
                flags: flags::PARAMETER,
                annotations: Vec::new(),
            },
        ));
        let args_decl = ctx.trees.alloc(TreeNode {
            pos: 52,
            end_pos: 63,
            ty: Some(str_arr_ty),
            kind: TreeKind::VarDecl {
                mods: args_mods,
                name: args_name,
                nameexpr: None,
                vartype: None,
                init: None,
                sym: Some(args_sym),
            },
        });
        let main_decl = ctx.trees.alloc(TreeNode::new(
            28,
            TreeKind::MethodDecl {
                mods: main_mods,
                name: ctx.names.main,
                restype: None,
                typarams: Vec::new(),
                recvparam: None,
                params: vec![args_decl],
                thrown: Vec::new(),
                body: Some(main_body),
                default_value: None,
                sym: Some(main_sym),
            },
        ));

        let cls_mods = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Modifiers {
                flags: flags::PUBLIC,
                annotations: Vec::new(),
            },
        ));
        let cdef = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::ClassDecl {
                mods: cls_mods,
                name: cls_name,
                typarams: Vec::new(),
                extending: None,
                implementing: Vec::new(),
                permitting: Vec::new(),
                defs: vec![init_decl, main_decl],
                sym: Some(csym),
            },
        ));
        let unit = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::CompilationUnit {
                source_index: src_idx,
                defs: vec![cdef],
                packge: Some(ctx.symtab.unnamed_package),
                named_import_scope: None,
                star_import_scope: None,
                module_import_scope: None,
                modle: Some(ctx.symtab.unnamed_module),
                toplevel_scope: Some(cscope),
            },
        ));
        let env = ctx.envs.alloc(EnvData {
            next: None,
            outer: None,
            tree: cdef,
            toplevel: unit,
            encl_class: cdef,
            encl_method: None,
            info: AttrContext::new(cscope),
            base_clause: false,
        });
        (env, cdef)
    }

    fn test_classpath() -> ClassPath {
        let java_home = std::env::var_os("JAVA_HOME").expect("JAVA_HOME must be set for jvm tests");
        ClassPath::new(Path::new(&java_home), &[]).expect("failed to open JDK classpath")
    }

    #[test]
    fn assemble_hello_world_classfile() {
        let mut cp = test_classpath();
        let mut ctx = CompilerContext::new(&mut cp);
        let (env, cdef) = build_hello_world(&mut ctx);

        assert!(gen_class(&mut ctx, env, cdef), "gen_class should succeed");
        write_class(&mut ctx, cdef);
        assert_eq!(ctx.outputs.len(), 1);
        let cf = &ctx.outputs[0];
        assert_eq!(cf.name, "HelloWorld");

        let bytes = &cf.bytes;
        let mut off = 0usize;
        assert_eq!(read_u4(bytes, &mut off), JAVA_MAGIC);
        assert_eq!(read_u2(bytes, &mut off), JAVA_25_MINOR);
        assert_eq!(read_u2(bytes, &mut off), JAVA_25_MAJOR);

        let cp_count = read_u2(bytes, &mut off);
        assert!(
            cp_count > 10,
            "expected populated constant pool, got {cp_count}"
        );

        // Parse entire constant pool to validate structural integrity & FIFO entries
        let mut utf8s: Vec<Option<String>> = vec![None; usize::from(cp_count)];
        let mut idx = 1usize;
        let mut found_hello_string = false;
        while idx < usize::from(cp_count) {
            let tag = read_u1(bytes, &mut off);
            match tag {
                CONSTANT_UTF8 => {
                    let len = usize::from(read_u2(bytes, &mut off));
                    let s = String::from_utf8_lossy(&bytes[off..off + len]).into_owned();
                    off += len;
                    if s == "Hello, World!" {
                        found_hello_string = true;
                    }
                    utf8s[idx] = Some(s);
                    idx += 1;
                }
                CONSTANT_CLASS | CONSTANT_STRING => {
                    let _ = read_u2(bytes, &mut off);
                    idx += 1;
                }
                CONSTANT_FIELDREF | CONSTANT_METHODREF | CONSTANT_NAMEANDTYPE => {
                    let _ = read_u2(bytes, &mut off);
                    let _ = read_u2(bytes, &mut off);
                    idx += 1;
                }
                other => panic!("unexpected constant pool tag {other} at index {idx}"),
            }
        }
        assert!(
            found_hello_string,
            "constant pool must contain \"Hello, World!\""
        );

        // access_flags, this_class, super_class, interfaces_count
        let access_flags = read_u2(bytes, &mut off);
        assert_eq!(access_flags, (flags::PUBLIC | flags::ACC_SUPER) as u16);
        let this_class = read_u2(bytes, &mut off);
        let super_class = read_u2(bytes, &mut off);
        assert!(this_class > 0 && super_class > 0);
        assert_eq!(read_u2(bytes, &mut off), 0); // interfaces_count
        assert_eq!(read_u2(bytes, &mut off), 0); // fields_count

        // methods_count = 2 (<init> and main)
        let methods_count = read_u2(bytes, &mut off);
        assert_eq!(methods_count, 2);

        let mut method_bytecodes: Vec<(String, Vec<u8>)> = Vec::new();
        for _ in 0..methods_count {
            let _mflags = read_u2(bytes, &mut off);
            let mname_idx = usize::from(read_u2(bytes, &mut off));
            let _mdesc_idx = read_u2(bytes, &mut off);
            let mattr_count = read_u2(bytes, &mut off);
            let mname = utf8s[mname_idx].clone().unwrap_or_default();
            for _ in 0..mattr_count {
                let aname_idx = usize::from(read_u2(bytes, &mut off));
                let alen = read_u4(bytes, &mut off) as usize;
                let aend = off + alen;
                if utf8s[aname_idx].as_deref() == Some("Code") {
                    let _max_stack = read_u2(bytes, &mut off);
                    let _max_locals = read_u2(bytes, &mut off);
                    let code_len = read_u4(bytes, &mut off) as usize;
                    let code_bytes = bytes[off..off + code_len].to_vec();
                    method_bytecodes.push((mname.clone(), code_bytes));
                }
                off = aend;
            }
        }

        assert_eq!(method_bytecodes.len(), 2);
        assert_eq!(method_bytecodes[0].0, "<init>");
        // <init>: aload_0; invokespecial Object.<init>; return
        assert_eq!(method_bytecodes[0].1.len(), 5);
        assert_eq!(method_bytecodes[0].1[0], ALOAD_0);
        assert_eq!(method_bytecodes[0].1[1], INVOKESPECIAL);
        assert_eq!(method_bytecodes[0].1[4], RETURN);

        assert_eq!(method_bytecodes[1].0, "main");
        // main: getstatic System.out; ldc "Hello, World!"; invokevirtual println; return
        assert_eq!(method_bytecodes[1].1.len(), 9);
        assert_eq!(method_bytecodes[1].1[0], GETSTATIC);
        assert_eq!(method_bytecodes[1].1[3], LDC1);
        assert_eq!(method_bytecodes[1].1[5], INVOKEVIRTUAL);
        assert_eq!(method_bytecodes[1].1[8], RETURN);

        // Class attributes: SourceFile
        let class_attrs = read_u2(bytes, &mut off);
        assert_eq!(class_attrs, 1);
        let sf_attr_name = usize::from(read_u2(bytes, &mut off));
        assert_eq!(utf8s[sf_attr_name].as_deref(), Some("SourceFile"));
        let sf_len = read_u4(bytes, &mut off);
        assert_eq!(sf_len, 2);
        let sf_val = usize::from(read_u2(bytes, &mut off));
        assert_eq!(utf8s[sf_val].as_deref(), Some("HelloWorld.java"));
        assert_eq!(
            off,
            bytes.len(),
            "entire classfile must be consumed cleanly"
        );
    }

    #[test]
    fn branch_and_stackmap_generation() {
        // Test: public static int abs(int x) { if (x < 0) return -x; return x; }
        let mut cp = test_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let cls_name = ctx.names.from_str("MathUtil");
        let csym = ctx.syms.alloc(SymData {
            kind: Kind::Typ,
            flags: flags::PUBLIC,
            name: cls_name,
            owner: Some(ctx.symtab.unnamed_package),
            ty: ctx.symtab.no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Class(ClassSymData {
                members_field: None,
                fullname: cls_name,
                flatname: cls_name,
                sourcefile: None,
                is_binary: false,
                trans_local: None,
                record_components: Vec::new(),
                permitted: Vec::new(),
                nest_host: None,
                nest_members: Vec::new(),
                enclosing_method: None,
                annotation_type_metadata: None,
            }),
        });
        let ctype = ctx.types.alloc_class(ctx.symtab.no_type, Vec::new(), csym);
        if let TypeKind::Class(ref mut ct) = ctx.types[ctype].kind {
            ct.supertype_field = Some(ctx.symtab.object_type);
        }
        ctx.syms[csym].ty = ctype;
        let cscope = ctx.scopes.create_writeable(csym, None);
        if let SymKind::Class(ref mut c) = ctx.syms[csym].detail {
            c.members_field = Some(cscope);
        }

        let abs_name = ctx.names.from_str("abs");
        let abs_mtype = ctx.types.alloc_method(
            vec![ctx.symtab.int_type],
            ctx.symtab.int_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let abs_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC,
            name: abs_name,
            owner: Some(csym),
            ty: abs_mtype,
            erasure_field: Some(abs_mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        let x_name = ctx.names.from_str("x");
        let x_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::PARAMETER,
            name: x_name,
            owner: Some(abs_sym),
            ty: ctx.symtab.int_type,
            erasure_field: Some(ctx.symtab.int_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                is_param: true,
                ..Default::default()
            }),
        });
        if let SymKind::Method(ref mut m) = ctx.syms[abs_sym].detail {
            m.params.push(x_sym);
        }
        ctx.scopes.enter(cscope, abs_name, abs_sym);

        let x_ident1 = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(ctx.symtab.int_type),
            kind: TreeKind::Ident {
                name: x_name,
                sym: Some(x_sym),
            },
        });
        let zero_ty = ctx
            .types
            .alloc_const(ctx.symtab.int_type, ConstValue::Int(0));
        let zero_lit = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(zero_ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Int,
                value: Some(ConstValue::Int(0)),
            },
        });
        let cond = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(ctx.symtab.boolean_type),
            kind: TreeKind::Binary {
                op: BinaryOp::Lt,
                lhs: x_ident1,
                rhs: zero_lit,
                operator: None,
            },
        });
        let x_ident2 = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(ctx.symtab.int_type),
            kind: TreeKind::Ident {
                name: x_name,
                sym: Some(x_sym),
            },
        });
        let neg_x = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(ctx.symtab.int_type),
            kind: TreeKind::Unary {
                op: crate::tree::UnaryOp::Neg,
                arg: x_ident2,
                operator: None,
            },
        });
        let ret_neg = ctx
            .trees
            .alloc(TreeNode::new(0, TreeKind::Return { expr: Some(neg_x) }));
        let if_stmt = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::If {
                cond,
                thenpart: ret_neg,
                elsepart: None,
            },
        ));
        let x_ident3 = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(ctx.symtab.int_type),
            kind: TreeKind::Ident {
                name: x_name,
                sym: Some(x_sym),
            },
        });
        let ret_x = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Return {
                expr: Some(x_ident3),
            },
        ));
        let body = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Block {
                flags: 0,
                stats: vec![if_stmt, ret_x],
                endpos: 0,
            },
        ));
        let pmods = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Modifiers {
                flags: flags::PARAMETER,
                annotations: Vec::new(),
            },
        ));
        let x_decl = ctx.trees.alloc(TreeNode {
            pos: 0,
            end_pos: 0,
            ty: Some(ctx.symtab.int_type),
            kind: TreeKind::VarDecl {
                mods: pmods,
                name: x_name,
                nameexpr: None,
                vartype: None,
                init: None,
                sym: Some(x_sym),
            },
        });
        let mmods = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Modifiers {
                flags: flags::PUBLIC | flags::STATIC,
                annotations: Vec::new(),
            },
        ));
        let mdecl = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::MethodDecl {
                mods: mmods,
                name: abs_name,
                restype: None,
                typarams: Vec::new(),
                recvparam: None,
                params: vec![x_decl],
                thrown: Vec::new(),
                body: Some(body),
                default_value: None,
                sym: Some(abs_sym),
            },
        ));
        let cmods = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::Modifiers {
                flags: flags::PUBLIC,
                annotations: Vec::new(),
            },
        ));
        let cdef = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::ClassDecl {
                mods: cmods,
                name: cls_name,
                typarams: Vec::new(),
                extending: None,
                implementing: Vec::new(),
                permitting: Vec::new(),
                defs: vec![mdecl],
                sym: Some(csym),
            },
        ));
        let unit = ctx.trees.alloc(TreeNode::new(
            0,
            TreeKind::CompilationUnit {
                source_index: 0,
                defs: vec![cdef],
                packge: Some(ctx.symtab.unnamed_package),
                named_import_scope: None,
                star_import_scope: None,
                module_import_scope: None,
                modle: Some(ctx.symtab.unnamed_module),
                toplevel_scope: Some(cscope),
            },
        ));
        let env = ctx.envs.alloc(EnvData {
            next: None,
            outer: None,
            tree: cdef,
            toplevel: unit,
            encl_class: cdef,
            encl_method: None,
            info: AttrContext::new(cscope),
            base_clause: false,
        });

        assert!(gen_class(&mut ctx, env, cdef));
        let generated = ctx
            .generated_classes
            .remove(&csym)
            .expect("generated class");
        let mcode = generated.methods.get(&abs_sym).expect("abs method code");
        // Expect: iload_0; ifge +6; iload_0; ineg; ireturn; iload_0; ireturn
        assert_eq!(
            mcode.code,
            vec![
                ILOAD_0,
                crate::jvm::bytecodes::IFGE,
                0,
                6,
                ILOAD_0,
                crate::jvm::bytecodes::INEG,
                IRETURN,
                ILOAD_0,
                IRETURN
            ]
        );
        // Must emit a SAME StackMapTable frame at pc = 7 (offset_delta = 7)
        assert_eq!(mcode.stack_map_table.len(), 1);
        assert!(matches!(
            mcode.stack_map_table[0],
            StackMapTableFrame::Same { offset_delta: 7 }
        ));
    }

    #[test]
    fn hello_world_verifies_and_runs_on_jvm25() {
        let mut cp = test_classpath();
        let mut ctx = CompilerContext::new(&mut cp);
        let (env, cdef) = build_hello_world(&mut ctx);

        assert!(gen_class(&mut ctx, env, cdef));
        write_class(&mut ctx, cdef);
        let cf = &ctx.outputs[0];

        let tmp = std::env::temp_dir().join(format!(
            "jolt_jvm_hello_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let class_path = tmp.join("HelloWorld.class");
        std::fs::write(&class_path, &cf.bytes).expect("write HelloWorld.class");

        let java_home = std::env::var_os("JAVA_HOME").expect("JAVA_HOME");
        let java_bin = Path::new(&java_home).join("bin/java");
        let output = std::process::Command::new(&java_bin)
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(&tmp)
            .arg("HelloWorld")
            .output()
            .expect("spawn java");

        let _ = std::fs::remove_dir_all(&tmp);
        assert!(
            output.status.success(),
            "JVM rejected or failed HelloWorld.class: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "Hello, World!"
        );
    }

    #[test]
    fn pool_writer_two_slot_and_float_bits() {
        let mut cp = test_classpath();
        let ctx = CompilerContext::new(&mut cp);
        let mut pool = PoolWriter::new();

        let p0 = pool.put_constant(&ctx, &ConstValue::Float(0.0f32));
        let n0 = pool.put_constant(&ctx, &ConstValue::Float(-0.0f32));
        assert_ne!(p0, n0, "+0.0f and -0.0f must get distinct pool entries");
        assert_eq!(p0, pool.put_constant(&ctx, &ConstValue::Float(0.0f32)));

        let l_idx = pool.put_constant(&ctx, &ConstValue::Long(42));
        let next_idx = pool.put_constant(&ctx, &ConstValue::Int(7));
        assert_eq!(
            next_idx,
            l_idx + 2,
            "CONSTANT_Long must consume 2 pool slots"
        );

        let d_idx = pool.put_constant(&ctx, &ConstValue::Double(-0.0f64));
        let d_pos = pool.put_constant(&ctx, &ConstValue::Double(0.0f64));
        assert_eq!(
            d_pos,
            d_idx + 2,
            "CONSTANT_Double must consume 2 pool slots"
        );
        assert_ne!(d_idx, d_pos, "-0.0d and +0.0d must be distinct");
    }
}
