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
//! Rust port of `OpenJDK` javac 25.0.3 `jvm/ClassReader.java`, `jvm/PoolReader.java`,
//! and `code/ClassFinder.java`.

use hashbrown::HashSet;

use jolt_classpath::RawClass;

use crate::code::{
    AnnotationTypeMeta, Attribute, BoundKind, ClassSymData, ClassTypeData, Completer, Compound,
    ConstValue, ExportsDirective, Kind, MethodSymData, ModuleSymData, OpensDirective,
    ProvidesDirective, RequiresDirective, RetentionPolicy, ScopeId, SymData, SymId, SymKind,
    SymbolMetadata, TargetType, TypeAnnotationPosition, TypeCompound, TypeData, TypeId, TypeKind,
    TypeMetadata, TypePathEntry, TypeTag, VarSymData, flags,
};
use crate::context::CompilerContext;
use crate::jvm::class_file::{
    CONSTANT_CLASS, CONSTANT_DOUBLE, CONSTANT_DYNAMIC, CONSTANT_FIELDREF, CONSTANT_FLOAT,
    CONSTANT_INTEGER, CONSTANT_INTERFACEMETHODREF, CONSTANT_INVOKEDYNAMIC, CONSTANT_LONG,
    CONSTANT_METHODHANDLE, CONSTANT_METHODREF, CONSTANT_METHODTYPE, CONSTANT_MODULE,
    CONSTANT_NAMEANDTYPE, CONSTANT_PACKAGE, CONSTANT_STRING, CONSTANT_UTF8, JAVA_MAGIC,
};
use crate::util::{NOPOS, NameId, Names, convert};

/// Minimum supported JVM classfile major version (Java 1.1 = 45.3).
const MIN_MAJOR_VERSION: u16 = 45;
/// Maximum supported JVM classfile major version (Java 25 = 69).
const MAX_MAJOR_VERSION: u16 = 69;
/// JVMS §4.7.25 `ACC_OPEN` flag on a `Module` attribute.
const MODULE_ACC_OPEN: u16 = 0x0020;
/// JVMS §4.7.20.1 `supertype_index` sentinel denoting the `extends` superclass.
const SUPERCLASS_TYPE_INDEX: i32 = 65535;
/// JVMS §4.7.20.2 `type_path_kind` values.
const TYPE_PATH_ARRAY: u8 = 0;
const TYPE_PATH_INNER_TYPE: u8 = 1;
const TYPE_PATH_WILDCARD: u8 = 2;
const TYPE_PATH_TYPE_ARGUMENT: u8 = 3;

/// Internal error produced while decoding a `.class` file.
#[derive(Debug, Clone)]
struct BadClassFile(String);

impl BadClassFile {
    fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

// =========================================================================
// Public Entry Points (`ClassFinder` + `ClassReader`)
// =========================================================================

/// Complete a lazy `PackageSymbol` or `ClassSymbol` from the classpath (`ClassFinder.complete`).
pub(crate) fn complete_symbol(ctx: &mut CompilerContext<'_>, sym: SymId) {
    match &ctx.syms[sym].detail {
        SymKind::Package(_) => complete_package(ctx, sym),
        SymKind::Class(_) => complete_class(ctx, sym),
        _ => {}
    }
}

/// Load and complete a class by its dot-separated binary flatname (e.g. `"java.util.Map$Entry"`).
///
/// Returns `None` without panicking if the class does not exist on the classpath.
/// Mirrors `ClassFinder.loadClass`.
#[allow(dead_code, reason = "used by tests and compiler entry points")]
pub(crate) fn load_class_by_flatname(
    ctx: &mut CompilerContext<'_>,
    flatname: &str,
) -> Option<SymId> {
    let flat_id = ctx.names.from_str(flatname);
    let pkg_id = ctx.names.package_part(flat_id);
    let pkg_slash = convert::internalize(ctx.names.as_str(pkg_id));

    // Enforce module/platform package visibility for source-initiated class lookups.
    let pkg_visible = if pkg_slash.is_empty() {
        matches!(&ctx.syms[ctx.current_module].detail, SymKind::Module(m) if m.is_unnamed)
    } else {
        ctx.classpath.visible_package(&pkg_slash).unwrap_or(false)
    };
    if !pkg_visible {
        return None;
    }

    // Determine the owning module of `pkg_id`:
    // 1. Check `current_module`'s `visible_packages` (maps each exported package to its true owner).
    // 2. Otherwise check if `java.base` exports `pkg_id` (only exported packages belong to `java.base`,
    //    never arbitrary subpackages like `java.util.logging` or `java.sql`).
    // 3. Otherwise default to `unnamed_module`.
    let visible_owner_mod = match &ctx.syms[ctx.current_module].detail {
        SymKind::Module(m) => {
            m.visible_packages
                .get(&pkg_id)
                .and_then(|&psym| match &ctx.syms[psym].detail {
                    SymKind::Package(p) => p.modle,
                    _ => None,
                })
        }
        _ => None,
    };
    let in_java_base_exports = match &ctx.syms[ctx.symtab.java_base].detail {
        SymKind::Module(m) => {
            if m.exports.is_empty() {
                ctx.symtab
                    .packages
                    .contains_key(&(ctx.symtab.java_base, pkg_id))
            } else {
                m.exports.iter().any(|exp| {
                    matches!(&ctx.syms[exp.package].detail, SymKind::Package(p) if p.fullname == pkg_id)
                })
            }
        }
        _ => false,
    };
    let msym = visible_owner_mod.unwrap_or({
        if in_java_base_exports {
            ctx.symtab.java_base
        } else {
            ctx.symtab.unnamed_module
        }
    });

    // Check existing entries across known modules first so builtin Symtab classes
    // (entered under `java_base`) and visible module classes are always reused.
    let existing = ctx
        .symtab
        .classes
        .get(&(msym, flat_id))
        .or_else(|| ctx.symtab.classes.get(&(ctx.symtab.java_base, flat_id)))
        .or_else(|| {
            ctx.symtab
                .classes
                .get(&(ctx.symtab.unnamed_module, flat_id))
        })
        .copied();

    if let Some(csym) = existing {
        ctx.complete(csym);
        return class_loaded(ctx, csym).then_some(csym);
    }

    let csym = ctx.symtab.enter_class(
        msym,
        flat_id,
        &mut ctx.names,
        &mut ctx.types,
        &mut ctx.syms,
        &mut ctx.scopes,
    );
    ctx.complete(csym);

    if class_loaded(ctx, csym) {
        Some(csym)
    } else {
        // Class was newly entered and absent on the classpath: remove it to avoid
        // polluting `symtab.classes` and the package scope (`ClassFinder.loadClass`).
        ctx.symtab.classes.remove(&(msym, flat_id));
        if let Some(owner) = ctx.syms[csym].owner
            && let SymKind::Package(p) = &ctx.syms[owner].detail
            && let Some(pscope) = p.members_field
        {
            let short = ctx.syms[csym].name;
            ctx.scopes.remove(pscope, short, csym);
        }
        None
    }
}

#[allow(dead_code, reason = "used by load_class_by_flatname")]
fn class_loaded(ctx: &CompilerContext<'_>, csym: SymId) -> bool {
    (ctx.syms[csym].flags & (flags::CLASS_SEEN | flags::SOURCE_SEEN | flags::EXISTS)) != 0
}

/// Complete a package symbol by enumerating classes on the classpath (`ClassFinder.fillIn(PackageSymbol)`).
fn complete_package(ctx: &mut CompilerContext<'_>, pkg_sym: SymId) {
    let (fullname, msym, existing_scope) = match &ctx.syms[pkg_sym].detail {
        SymKind::Package(p) => (
            p.fullname,
            p.modle.unwrap_or(ctx.symtab.unnamed_module),
            p.members_field,
        ),
        _ => return,
    };

    let pkg_scope = if let Some(scope) = existing_scope {
        scope
    } else {
        let scope = ctx.scopes.create_writeable(pkg_sym, None);
        if let SymKind::Package(p) = &mut ctx.syms[pkg_sym].detail {
            p.members_field = Some(scope);
        }
        scope
    };

    let fullname_str = ctx.names.as_str(fullname).to_owned();
    let pkg_slash = convert::internalize(&fullname_str);

    // In a named module, the current source module's own packages come exclusively
    // from source files (never from other modules on `--module-path`).
    let is_named_cur = msym == ctx.current_module
        && !matches!(&ctx.syms[msym].detail, SymKind::Module(m) if m.is_unnamed);
    let visible_in_cp = if pkg_slash.is_empty() {
        matches!(&ctx.syms[ctx.current_module].detail, SymKind::Module(m) if m.is_unnamed)
    } else {
        ctx.classpath.visible_package(&pkg_slash).unwrap_or(false)
    };
    if is_named_cur || !visible_in_cp {
        return;
    }

    let listed = ctx
        .classpath
        .list_package_classes(&pkg_slash)
        .unwrap_or_default();

    let exists = !listed.is_empty() || (!pkg_slash.is_empty() && visible_in_cp);

    if exists {
        mark_package_exists(ctx, pkg_sym);
    }

    for stem in listed.iter() {
        if stem.is_empty() || stem == "module-info" {
            continue;
        }
        let simple = ctx.names.from_str(stem);
        let flatname = if fullname == ctx.names.empty {
            simple
        } else {
            ctx.names.append_sep(fullname, '.', simple)
        };
        let is_pkg_info = simple == ctx.names.package_info;

        let csym = if let Some(&existing) = ctx.symtab.classes.get(&(msym, flatname)) {
            existing
        } else {
            let csym = alloc_lazy_class(ctx, simple, flatname, flatname, pkg_sym);
            ctx.symtab.classes.insert((msym, flatname), csym);
            csym
        };

        ctx.syms[csym].flags |= flags::CLASS_SEEN;

        if is_pkg_info {
            if let SymKind::Package(p) = &mut ctx.syms[pkg_sym].detail {
                p.package_info = Some(csym);
            }
        } else if ctx.syms[csym].owner == Some(pkg_sym) {
            ctx.scopes.enter_if_absent(pkg_scope, simple, csym);
        }
    }
}

fn mark_package_exists(ctx: &mut CompilerContext<'_>, pkg_sym: SymId) {
    let mut cur = Some(pkg_sym);
    while let Some(sym) = cur {
        if ctx.syms[sym].kind != Kind::Pck {
            break;
        }
        ctx.syms[sym].flags |= flags::EXISTS;
        cur = ctx.syms[sym].owner;
    }
}

/// Complete a class symbol by locating and parsing its `.class` file (`ClassFinder.complete(ClassSymbol)`).
fn complete_class(ctx: &mut CompilerContext<'_>, c: SymId) {
    // Ensure members_field is always defined.
    if let SymKind::Class(cd) = &ctx.syms[c].detail
        && cd.members_field.is_none()
    {
        let scope = ctx.scopes.create_writeable(c, None);
        if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
            cd.members_field = Some(scope);
        }
    }

    // Complete enclosing class owners first (if `c` is already attached to an enclosing class).
    if let Some(owner) = ctx.syms[c].owner {
        complete_class_owners(ctx, owner);
    }

    // If `c` looks like a nested class accessed directly by flatname (e.g. `Map$Entry`),
    // complete its lexically enclosing class(es) first so `InnerClasses` sets `c`'s
    // `owner`, `name`, `fullname`, `flags`, and enclosing type (`ClassFinder.completeEnclosing`).
    complete_enclosing(ctx, c);

    // If completing an enclosing class from source already completed `c`, stop.
    if (ctx.syms[c].flags & flags::SOURCE_SEEN) != 0 {
        return;
    }

    let flatname = match &ctx.syms[c].detail {
        SymKind::Class(cd) => ctx.names.as_str(cd.flatname).to_owned(),
        _ => return,
    };
    let internal_name = convert::internalize(&flatname);

    match ctx.classpath.read_raw_class(&internal_name) {
        Ok(Some(raw)) => fill_class_from_raw(ctx, c, &raw),
        Ok(None) | Err(_) => mark_class_missing(ctx, c),
    }
}

fn complete_class_owners(ctx: &mut CompilerContext<'_>, owner: SymId) {
    if ctx.syms[owner].kind == Kind::Typ {
        if let Some(grandparent) = ctx.syms[owner].owner {
            complete_class_owners(ctx, grandparent);
        }
        ctx.complete(owner);
    }
}

/// Complete lexically enclosing classes for a nested class whose flatname contains `$`
/// (`ClassFinder.completeEnclosing`).
fn complete_enclosing(ctx: &mut CompilerContext<'_>, c: SymId) {
    let Some(owner) = ctx.syms[c].owner else {
        return;
    };
    if ctx.syms[owner].kind != Kind::Pck {
        return;
    }
    let msym = match &ctx.syms[owner].detail {
        SymKind::Package(p) => p.modle.unwrap_or(ctx.symtab.unnamed_module),
        _ => ctx.symtab.unnamed_module,
    };
    let flat_str = match &ctx.syms[c].detail {
        SymKind::Class(cd) => ctx.names.as_str(cd.flatname).to_owned(),
        _ => return,
    };
    let pkg_prefix_end = flat_str.rfind('.').map_or(0, |i| i + 1);
    let simple = &flat_str[pkg_prefix_end..];
    if !simple.contains('$') {
        return;
    }

    // Collect enclosing candidates left-to-right: for `pkg.A$B$C`, check `pkg.A` then `pkg.A$B`.
    let mut candidates = Vec::new();
    for (idx, ch) in simple.char_indices() {
        if ch == '$' && idx > 0 {
            candidates.push(format!("{}{}", &flat_str[..pkg_prefix_end], &simple[..idx]));
        }
    }

    for cand_flat in candidates {
        let cand_id = ctx.names.from_str(&cand_flat);
        let existing = ctx
            .symtab
            .classes
            .get(&(msym, cand_id))
            .or_else(|| ctx.symtab.classes.get(&(ctx.symtab.java_base, cand_id)))
            .copied();

        if let Some(encl) = existing {
            ctx.complete(encl);
            continue;
        }

        // Only enter and complete an enclosing candidate if it actually exists on the classpath
        // (avoids creating phantom symbols for top-level classes whose identifier contains `$`).
        let internal = convert::internalize(&cand_flat);
        if let Ok(Some(raw)) = ctx.classpath.read_raw_class(&internal) {
            let encl = ctx.symtab.enter_class(
                msym,
                cand_id,
                &mut ctx.names,
                &mut ctx.types,
                &mut ctx.syms,
                &mut ctx.scopes,
            );
            ctx.syms[encl].completer = Completer::None;
            fill_class_from_raw(ctx, encl, &raw);
        }
    }
}

fn mark_class_missing(ctx: &mut CompilerContext<'_>, c: SymId) {
    ctx.syms[c].flags &= !(flags::CLASS_SEEN | flags::EXISTS);
    if let SymKind::Class(cd) = &ctx.syms[c].detail
        && cd.members_field.is_none()
    {
        let scope = ctx.scopes.create_writeable(c, None);
        if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
            cd.members_field = Some(scope);
        }
    }
    let cty = ctx.syms[c].ty;
    let no_type = ctx.symtab.no_type;
    if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
        if ct.supertype_field.is_none() {
            ct.supertype_field = Some(no_type);
        }
        if ct.interfaces_field.is_none() {
            ct.interfaces_field = Some(Vec::new());
        }
    }
}

fn fill_class_from_raw(ctx: &mut CompilerContext<'_>, c: SymId, raw: &RawClass) {
    let current_module = module_of_symbol(ctx, c);
    let mut state = ReaderState::new(ctx, c, current_module);

    match read_class_file(ctx, &mut state, c, &raw.bytes) {
        Ok(()) => {
            ctx.syms[c].flags |= flags::CLASS_SEEN | flags::EXISTS;
            if raw.proprietary {
                ctx.syms[c].flags |= flags::PROPRIETARY;
            }
            if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
                cd.is_binary = true;
            }
            // Resolve annotations, type annotations, and defaults now that `c` is fully
            // populated and its `completer` is `Completer::None` (safe against meta-annotation cycles).
            finish_pending_annotations(ctx, c, &mut state);
        }
        Err(BadClassFile(msg)) => {
            let flat = match &ctx.syms[c].detail {
                SymKind::Class(cd) => ctx.names.as_str(cd.flatname).to_owned(),
                _ => ctx.names.as_str(ctx.syms[c].name).to_owned(),
            };
            ctx.log.error(
                NOPOS,
                "compiler.err.cant.access",
                vec![flat.clone(), msg.clone()],
                format!("cannot access {flat}: bad class file ({msg})"),
            );
            mark_class_missing(ctx, c);
        }
    }
}

// =========================================================================
// Byte Buffer & Constant Pool (`PoolReader`)
// =========================================================================

struct ByteReader<'a> {
    bytes: &'a [u8],
    bp: usize,
}

impl<'a> ByteReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bp: 0 }
    }

    fn pos(&self) -> usize {
        self.bp
    }

    fn set_pos(&mut self, pos: usize) -> Result<(), BadClassFile> {
        if pos > self.bytes.len() {
            return Err(BadClassFile::new("class file truncated"));
        }
        self.bp = pos;
        Ok(())
    }

    fn skip(&mut self, n: usize) -> Result<(), BadClassFile> {
        let next = self
            .bp
            .checked_add(n)
            .ok_or_else(|| BadClassFile::new("offset overflow"))?;
        if next > self.bytes.len() {
            return Err(BadClassFile::new("class file truncated"));
        }
        self.bp = next;
        Ok(())
    }

    fn u8(&mut self) -> Result<u8, BadClassFile> {
        let b = *self
            .bytes
            .get(self.bp)
            .ok_or_else(|| BadClassFile::new("class file truncated"))?;
        self.bp += 1;
        Ok(b)
    }

    fn u16(&mut self) -> Result<u16, BadClassFile> {
        let slice = self.slice(2)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn u32(&mut self) -> Result<u32, BadClassFile> {
        let slice = self.slice(4)?;
        Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn i32(&mut self) -> Result<i32, BadClassFile> {
        let slice = self.slice(4)?;
        Ok(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn i64(&mut self) -> Result<i64, BadClassFile> {
        let slice = self.slice(8)?;
        Ok(i64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn f32(&mut self) -> Result<f32, BadClassFile> {
        Ok(f32::from_bits(self.u32()?))
    }

    fn f64(&mut self) -> Result<f64, BadClassFile> {
        let slice = self.slice(8)?;
        let bits = u64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]);
        Ok(f64::from_bits(bits))
    }

    fn slice(&mut self, n: usize) -> Result<&'a [u8], BadClassFile> {
        let end = self
            .bp
            .checked_add(n)
            .ok_or_else(|| BadClassFile::new("offset overflow"))?;
        let s = self
            .bytes
            .get(self.bp..end)
            .ok_or_else(|| BadClassFile::new("class file truncated"))?;
        self.bp = end;
        Ok(s)
    }
}

#[expect(
    dead_code,
    reason = "complete JVMS 25 constant pool tag representation"
)]
#[derive(Debug, Clone, Copy)]
enum PoolEntry {
    Empty,
    Utf8 { offset: usize, len: usize },
    Integer(i32),
    Float(f32),
    Long(i64),
    Double(f64),
    Class(u16),
    String(u16),
    Fieldref(u16, u16),
    Methodref(u16, u16),
    InterfaceMethodref(u16, u16),
    NameAndType(u16, u16),
    MethodHandle(u8, u16),
    MethodType(u16),
    Dynamic(u16, u16),
    InvokeDynamic(u16, u16),
    Module(u16),
    Package(u16),
}

struct ConstPool<'a> {
    bytes: &'a [u8],
    entries: Vec<PoolEntry>,
}

impl<'a> ConstPool<'a> {
    fn parse(reader: &mut ByteReader<'a>) -> Result<Self, BadClassFile> {
        let cp_count = usize::from(reader.u16()?);
        if cp_count == 0 {
            return Err(BadClassFile::new("zero constant pool count"));
        }
        let mut entries = vec![PoolEntry::Empty; cp_count];
        let mut idx = 1;
        while idx < cp_count {
            let tag = reader.u8()?;
            match tag {
                CONSTANT_UTF8 => {
                    let len = usize::from(reader.u16()?);
                    let offset = reader.pos();
                    reader.skip(len)?;
                    entries[idx] = PoolEntry::Utf8 { offset, len };
                    idx += 1;
                }
                CONSTANT_INTEGER => {
                    entries[idx] = PoolEntry::Integer(reader.i32()?);
                    idx += 1;
                }
                CONSTANT_FLOAT => {
                    entries[idx] = PoolEntry::Float(reader.f32()?);
                    idx += 1;
                }
                CONSTANT_LONG => {
                    entries[idx] = PoolEntry::Long(reader.i64()?);
                    idx += 2; // 8-byte constants occupy two constant pool slots (JVMS §4.4.5)
                }
                CONSTANT_DOUBLE => {
                    entries[idx] = PoolEntry::Double(reader.f64()?);
                    idx += 2;
                }
                CONSTANT_CLASS => {
                    entries[idx] = PoolEntry::Class(reader.u16()?);
                    idx += 1;
                }
                CONSTANT_STRING => {
                    entries[idx] = PoolEntry::String(reader.u16()?);
                    idx += 1;
                }
                CONSTANT_FIELDREF => {
                    entries[idx] = PoolEntry::Fieldref(reader.u16()?, reader.u16()?);
                    idx += 1;
                }
                CONSTANT_METHODREF => {
                    entries[idx] = PoolEntry::Methodref(reader.u16()?, reader.u16()?);
                    idx += 1;
                }
                CONSTANT_INTERFACEMETHODREF => {
                    entries[idx] = PoolEntry::InterfaceMethodref(reader.u16()?, reader.u16()?);
                    idx += 1;
                }
                CONSTANT_NAMEANDTYPE => {
                    entries[idx] = PoolEntry::NameAndType(reader.u16()?, reader.u16()?);
                    idx += 1;
                }
                CONSTANT_METHODHANDLE => {
                    entries[idx] = PoolEntry::MethodHandle(reader.u8()?, reader.u16()?);
                    idx += 1;
                }
                CONSTANT_METHODTYPE => {
                    entries[idx] = PoolEntry::MethodType(reader.u16()?);
                    idx += 1;
                }
                CONSTANT_DYNAMIC => {
                    entries[idx] = PoolEntry::Dynamic(reader.u16()?, reader.u16()?);
                    idx += 1;
                }
                CONSTANT_INVOKEDYNAMIC => {
                    entries[idx] = PoolEntry::InvokeDynamic(reader.u16()?, reader.u16()?);
                    idx += 1;
                }
                CONSTANT_MODULE => {
                    entries[idx] = PoolEntry::Module(reader.u16()?);
                    idx += 1;
                }
                CONSTANT_PACKAGE => {
                    entries[idx] = PoolEntry::Package(reader.u16()?);
                    idx += 1;
                }
                other => {
                    return Err(BadClassFile::new(format!(
                        "unexpected constant pool tag {other} at index {idx}"
                    )));
                }
            }
        }
        Ok(Self {
            bytes: reader.bytes,
            entries,
        })
    }

    fn get(&self, idx: u16) -> Result<PoolEntry, BadClassFile> {
        let i = usize::from(idx);
        if i == 0 || i >= self.entries.len() {
            return Err(BadClassFile::new(format!(
                "invalid constant pool index {idx}"
            )));
        }
        Ok(self.entries[i])
    }

    fn utf8_bytes(&self, idx: u16) -> Result<&'a [u8], BadClassFile> {
        match self.get(idx)? {
            PoolEntry::Utf8 { offset, len } => self
                .bytes
                .get(offset..offset + len)
                .ok_or_else(|| BadClassFile::new("utf8 entry out of bounds")),
            _ => Err(BadClassFile::new(format!(
                "expected CONSTANT_Utf8 at index {idx}"
            ))),
        }
    }

    fn get_string(&self, idx: u16) -> Result<String, BadClassFile> {
        let raw = self.utf8_bytes(idx)?;
        convert::mutf8_to_string(raw).map_err(BadClassFile::new)
    }

    fn get_name(&self, idx: u16, names: &mut Names) -> Result<NameId, BadClassFile> {
        let s = self.get_string(idx)?;
        Ok(names.from_str(&s))
    }

    fn get_class_flatname(&self, idx: u16, names: &mut Names) -> Result<NameId, BadClassFile> {
        match self.get(idx)? {
            PoolEntry::Class(name_idx) => {
                let internal = self.get_string(name_idx)?;
                let flat = convert::externalize(&internal);
                Ok(names.from_str(&flat))
            }
            _ => Err(BadClassFile::new(format!(
                "expected CONSTANT_Class at index {idx}"
            ))),
        }
    }

    fn get_class(
        &self,
        idx: u16,
        ctx: &mut CompilerContext<'_>,
        current_module: SymId,
    ) -> Result<SymId, BadClassFile> {
        let flatname = self.get_class_flatname(idx, &mut ctx.names)?;
        Ok(enter_class_for_reader(ctx, current_module, flatname))
    }

    fn get_constant(&self, idx: u16) -> Result<ConstValue, BadClassFile> {
        match self.get(idx)? {
            PoolEntry::Integer(v) => Ok(ConstValue::Int(v)),
            PoolEntry::Float(v) => Ok(ConstValue::Float(v)),
            PoolEntry::Long(v) => Ok(ConstValue::Long(v)),
            PoolEntry::Double(v) => Ok(ConstValue::Double(v)),
            PoolEntry::String(utf_idx) => {
                let raw = self.utf8_bytes(utf_idx)?;
                decode_const_string(raw)
            }
            _ => Err(BadClassFile::new(format!(
                "expected constant pool literal at index {idx}"
            ))),
        }
    }

    fn get_module_name(&self, idx: u16, names: &mut Names) -> Result<NameId, BadClassFile> {
        match self.get(idx)? {
            PoolEntry::Module(name_idx) => self.get_name(name_idx, names),
            _ => Err(BadClassFile::new(format!(
                "expected CONSTANT_Module at index {idx}"
            ))),
        }
    }

    fn get_module(&self, idx: u16, ctx: &mut CompilerContext<'_>) -> Result<SymId, BadClassFile> {
        let name = self.get_module_name(idx, &mut ctx.names)?;
        Ok(enter_module(ctx, name))
    }

    fn get_package(
        &self,
        idx: u16,
        ctx: &mut CompilerContext<'_>,
        current_module: SymId,
    ) -> Result<SymId, BadClassFile> {
        match self.get(idx)? {
            PoolEntry::Package(name_idx) => {
                let internal = self.get_string(name_idx)?;
                let flat = convert::externalize(&internal);
                let name = ctx.names.from_str(&flat);
                Ok(ctx.symtab.enter_package(
                    current_module,
                    name,
                    &mut ctx.names,
                    &mut ctx.types,
                    &mut ctx.syms,
                    &mut ctx.scopes,
                ))
            }
            _ => Err(BadClassFile::new(format!(
                "expected CONSTANT_Package at index {idx}"
            ))),
        }
    }

    fn get_name_and_type_raw(&self, idx: u16) -> Result<(u16, u16), BadClassFile> {
        match self.get(idx)? {
            PoolEntry::NameAndType(name_idx, desc_idx) => Ok((name_idx, desc_idx)),
            _ => Err(BadClassFile::new(format!(
                "expected CONSTANT_NameAndType at index {idx}"
            ))),
        }
    }
}

fn decode_const_string(raw: &[u8]) -> Result<ConstValue, BadClassFile> {
    if raw.is_ascii() && !raw.contains(&0) {
        let s =
            String::from_utf8(raw.to_vec()).map_err(|_| BadClassFile::new("invalid ascii utf8"))?;
        return Ok(ConstValue::String(s));
    }
    let units = convert::mutf8_to_utf16(raw).map_err(BadClassFile::new)?;
    match String::from_utf16(&units) {
        Ok(s) => Ok(ConstValue::String(s)),
        Err(_) => Ok(ConstValue::Utf16(units)),
    }
}

// =========================================================================
// Reader State & Annotation Proxies
// =========================================================================

#[derive(Debug, Clone)]
enum ProxyAttr {
    Constant(TypeId, ConstValue),
    Enum(TypeId, NameId),
    Class(TypeId),
    Array(Vec<ProxyAttr>),
    Compound(ProxyCompound),
}

#[derive(Debug, Clone)]
struct ProxyCompound {
    ty: TypeId,
    values: Vec<(NameId, ProxyAttr)>,
}

#[derive(Debug, Clone)]
struct ProxyTypeAnnotation {
    compound: ProxyCompound,
    position: TypeAnnotationPosition,
}

struct PendingAnnotations {
    sym: SymId,
    proxies: Vec<ProxyCompound>,
}

struct PendingTypeAnnotations {
    sym: SymId,
    proxies: Vec<ProxyTypeAnnotation>,
}

struct PendingDefaultValue {
    method: SymId,
    value: ProxyAttr,
}

struct ReaderState {
    current_owner: SymId,
    current_module: SymId,
    typevars: ScopeId,
    major_version: u16,
    minor_version: u16,
    reading_class_attr: bool,
    missing_type_variables: Vec<TypeId>,
    found_type_variables: Vec<TypeId>,
    pending_annotations: Vec<PendingAnnotations>,
    pending_type_annotations: Vec<PendingTypeAnnotations>,
    pending_defaults: Vec<PendingDefaultValue>,
    // Per-method state cleared after `set_parameters`
    parameter_name_indices_mp: Option<Vec<u16>>,
    parameter_access_flags: Option<Vec<u16>>,
    all_parameter_access_flags: Option<Vec<u16>>,
    parameter_annotations: Option<Vec<Vec<ProxyCompound>>>,
}

impl ReaderState {
    fn new(ctx: &mut CompilerContext<'_>, owner: SymId, current_module: SymId) -> Self {
        let typevars = ctx.scopes.create_writeable(owner, None);
        Self {
            current_owner: owner,
            current_module,
            typevars,
            major_version: 0,
            minor_version: 0,
            reading_class_attr: false,
            missing_type_variables: Vec::new(),
            found_type_variables: Vec::new(),
            pending_annotations: Vec::new(),
            pending_type_annotations: Vec::new(),
            pending_defaults: Vec::new(),
            parameter_name_indices_mp: None,
            parameter_access_flags: None,
            all_parameter_access_flags: None,
            parameter_annotations: None,
        }
    }
}

// =========================================================================
// Main Classfile Parsing (`readClassBuffer` / `readClass`)
// =========================================================================

fn read_class_file(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    c: SymId,
    bytes: &[u8],
) -> Result<(), BadClassFile> {
    let mut reader = ByteReader::new(bytes);

    let magic = reader.u32()?;
    if magic != JAVA_MAGIC {
        return Err(BadClassFile::new("illegal start of class file"));
    }

    state.minor_version = reader.u16()?;
    state.major_version = reader.u16()?;
    if state.major_version < MIN_MAJOR_VERSION || state.major_version > MAX_MAJOR_VERSION + 1 {
        return Err(BadClassFile::new(format!(
            "unsupported class file version {}.{}",
            state.major_version, state.minor_version
        )));
    }

    let pool = ConstPool::parse(&mut reader)?;
    read_class(ctx, state, &pool, &mut reader, c)
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac ClassReader.readClass"
)]
fn read_class(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    c: SymId,
) -> Result<(), BadClassFile> {
    // Allocate a fresh member scope for `c` (preserving any already entered inner classes?
    // In javac `readClass`, `c.members_field = WriteableScope.create(c)` creates a fresh scope,
    // and `c`'s own `InnerClasses` attribute re-enters member classes into `c.members_field`).
    let members_scope = ctx.scopes.create_writeable(c, None);
    if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
        cd.members_field = Some(members_scope);
    }

    // Prepare type variable scope with enclosing classes' type variables.
    state.typevars = ctx.scopes.dup(state.typevars);
    ctx.scopes[state.typevars].owner = c;
    let cty = ctx.syms[c].ty;
    let outer_ty = match &ctx.types[cty].kind {
        TypeKind::Class(ct) => ct.outer_field,
        _ => ctx.symtab.no_type,
    };
    if ctx.types[outer_ty].tag == TypeTag::Class
        && let Some(owner) = ctx.syms[c].owner
    {
        enter_typevars(ctx, state.typevars, owner, outer_ty);
    }

    let raw_flags = reader.u16()?;
    let class_flags = adjust_class_flags(u64::from(raw_flags));

    if (class_flags & flags::MODULE) == 0 {
        let owner_is_pck_or_err = ctx.syms[c]
            .owner
            .is_none_or(|o| matches!(ctx.syms[o].kind, Kind::Pck | Kind::Err));
        if owner_is_pck_or_err {
            let preserved = ctx.syms[c].flags & (flags::CLASS_SEEN | flags::PROPRIETARY);
            ctx.syms[c].flags = class_flags | preserved;
        }
        state.current_module = module_of_symbol(ctx, c);
        let this_idx = reader.u16()?;
        let self_sym = pool.get_class(this_idx, ctx, state.current_module)?;
        if self_sym != c {
            let found_flat = match &ctx.syms[self_sym].detail {
                SymKind::Class(cd) => ctx.names.as_str(cd.flatname).to_owned(),
                _ => String::new(),
            };
            return Err(BadClassFile::new(format!(
                "class file contains wrong class: {found_flat}"
            )));
        }
    } else {
        ctx.syms[c].flags = class_flags;
        if let Some(owner) = ctx.syms[c].owner
            && ctx.syms[owner].kind == Kind::Mdl
        {
            state.current_module = owner;
        }
        let _this_class = reader.u16()?;
    }

    // Skip ahead to read class attributes before fields and methods (`ClassReader.java:3090`).
    let start_bp = reader.pos();
    let _super_idx = reader.u16()?;
    let interface_count = usize::from(reader.u16()?);
    reader.skip(interface_count * 2)?;
    let field_count = usize::from(reader.u16()?);
    for _ in 0..field_count {
        skip_member(reader)?;
    }
    let method_count = usize::from(reader.u16()?);
    for _ in 0..method_count {
        skip_member(reader)?;
    }
    read_class_attrs(ctx, state, pool, reader, c)?;

    let has_permitted = match &ctx.syms[c].detail {
        SymKind::Class(cd) => !cd.permitted.is_empty(),
        _ => false,
    };
    if has_permitted {
        ctx.syms[c].flags |= flags::SEALED;
    }

    // Rewind and read super_class, interfaces, fields, and methods.
    reader.set_pos(start_bp)?;

    let super_idx = reader.u16()?;
    if (class_flags & flags::MODULE) != 0 && super_idx != 0 {
        return Err(BadClassFile::new("module-info must not have a superclass"));
    }
    let super_is_unset = match &ctx.types[cty].kind {
        TypeKind::Class(ct) => ct.supertype_field.is_none(),
        _ => false,
    };
    if super_is_unset {
        let super_ty = if super_idx == 0 {
            ctx.symtab.no_type
        } else {
            let super_sym = pool.get_class(super_idx, ctx, state.current_module)?;
            erasure_of_class(ctx, super_sym)
        };
        if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
            ct.supertype_field = Some(super_ty);
        }
    }

    let iface_count = usize::from(reader.u16()?);
    let mut ifaces = Vec::with_capacity(iface_count);
    for _ in 0..iface_count {
        let iface_sym = pool.get_class(reader.u16()?, ctx, state.current_module)?;
        ifaces.push(erasure_of_class(ctx, iface_sym));
    }
    if let TypeKind::Class(ct) = &mut ctx.types[cty].kind
        && ct.interfaces_field.is_none()
    {
        ct.interfaces_field = Some(ifaces);
    }

    let fc = usize::from(reader.u16()?);
    debug_assert_eq!(fc, field_count);
    for _ in 0..fc {
        let field_sym = read_field(ctx, state, pool, reader)?;
        enter_member(ctx, c, field_sym);
    }

    let mc = usize::from(reader.u16()?);
    debug_assert_eq!(mc, method_count);
    for _ in 0..mc {
        let method_sym = read_method(ctx, state, pool, reader)?;
        enter_member(ctx, c, method_sym);
    }

    // Link record component accessors (`ClassReader.java:3128-3132`).
    if ctx.syms[c].is_record() {
        let components = match &ctx.syms[c].detail {
            SymKind::Class(cd) => cd.record_components.clone(),
            _ => Vec::new(),
        };
        for rc in components {
            let rc_name = ctx.syms[rc].name;
            let accessor = lookup_zero_arg_method(ctx, c, rc_name);
            if let SymKind::Var(vd) = &mut ctx.syms[rc].detail {
                vd.accessor = accessor;
            }
        }
    }

    // Substitute deferred enclosing type variables resolved by `EnclosingMethod`.
    if !state.missing_type_variables.is_empty() && !state.found_type_variables.is_empty() {
        let missing = std::mem::take(&mut state.missing_type_variables);
        let found = std::mem::take(&mut state.found_type_variables);
        substitute_class_type_vars(ctx, cty, &missing, &found);
    }

    // Leave `typevars` scope.
    if let Some(parent) = ctx.scopes[state.typevars].parent {
        state.typevars = parent;
    }

    Ok(())
}

fn skip_member(reader: &mut ByteReader<'_>) -> Result<(), BadClassFile> {
    reader.skip(6)?; // access_flags, name_index, descriptor_index
    let ac = usize::from(reader.u16()?);
    for _ in 0..ac {
        reader.skip(2)?; // attribute_name_index
        let attr_len = reader.u32()? as usize;
        reader.skip(attr_len)?;
    }
    Ok(())
}

/// Add a member to `c.members_field` unless it is purely synthetic (`ClassReader.enterMember`).
fn enter_member(ctx: &mut CompilerContext<'_>, c: SymId, sym: SymId) {
    let f = ctx.syms[sym].flags;
    let name = ctx.syms[sym].name;
    let is_lambda = ctx.names.as_str(name).starts_with("lambda$");
    if ((f & (flags::SYNTHETIC | flags::BRIDGE)) != flags::SYNTHETIC || is_lambda)
        && let SymKind::Class(cd) = &ctx.syms[c].detail
        && let Some(scope) = cd.members_field
    {
        ctx.scopes.enter(scope, name, sym);
    }
}

fn lookup_zero_arg_method(ctx: &CompilerContext<'_>, c: SymId, name: NameId) -> Option<SymId> {
    let scope = match &ctx.syms[c].detail {
        SymKind::Class(cd) => cd.members_field?,
        _ => return None,
    };
    ctx.scopes
        .get_symbols_by_name(scope, name)
        .into_iter()
        .find(|&sym| {
            ctx.syms[sym].kind == Kind::Mth && method_param_types(ctx, ctx.syms[sym].ty).is_empty()
        })
}

// =========================================================================
// Reading Fields and Methods (`readField` / `readMethod`)
// =========================================================================

fn read_field(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
) -> Result<SymId, BadClassFile> {
    let raw_flags = reader.u16()?;
    let field_flags = u64::from(raw_flags);
    let name = pool.get_name(reader.u16()?, &mut ctx.names)?;
    let desc_bytes = pool.utf8_bytes(reader.u16()?)?;
    let ty = parse_sig_type(ctx, state, desc_bytes)?;

    let var_sym = ctx.syms.alloc(SymData {
        kind: Kind::Var,
        flags: field_flags,
        name,
        owner: Some(state.current_owner),
        ty,
        erasure_field: None,
        completer: Completer::None,
        metadata: SymbolMetadata::default(),
        detail: SymKind::Var(VarSymData::default()),
    });

    read_member_attrs(ctx, state, pool, reader, var_sym)?;

    let access_bits = u64::from(raw_flags) & (flags::PUBLIC | flags::PRIVATE | flags::PROTECTED);
    let final_volatile = u64::from(raw_flags) & (flags::FINAL | flags::VOLATILE);
    if access_bits.count_ones() > 1 || final_volatile.count_ones() > 1 {
        return Err(BadClassFile::new(format!(
            "illegal field flag combination 0x{raw_flags:04x}"
        )));
    }

    Ok(var_sym)
}

fn read_method(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
) -> Result<SymId, BadClassFile> {
    let raw_flags = reader.u16()?;
    let mut method_flags = adjust_method_flags(u64::from(raw_flags));
    let name = pool.get_name(reader.u16()?, &mut ctx.names)?;
    let desc_bytes = pool.utf8_bytes(reader.u16()?)?;
    let descriptor_ty = parse_sig_type(ctx, state, desc_bytes)?;
    let mut ty = descriptor_ty;

    let owner = state.current_owner;
    if ctx.syms[owner].is_interface()
        && (method_flags & flags::ABSTRACT) == 0
        && name != ctx.names.clinit
    {
        if state.major_version >= 52 {
            if (method_flags & (flags::STATIC | flags::PRIVATE)) == 0 {
                ctx.syms[owner].flags |= flags::DEFAULT;
                method_flags |= flags::DEFAULT | flags::ABSTRACT;
            }
        } else {
            return Err(BadClassFile::new("invalid default/static interface method"));
        }
    }

    validate_method_type(ctx, name, ty)?;

    // Strip synthetic outer `this$0` parameter on non-static member class constructors
    // (`ClassReader.java:2670-2684`).
    let mut force_local = false;
    if name == ctx.names.init && has_outer_instance(ctx, owner) {
        let is_member_of_owner = ctx.syms[owner].owner.is_some_and(|encl| {
            if let SymKind::Class(cd) = &ctx.syms[encl].detail
                && let Some(scope) = cd.members_field
            {
                let owner_name = ctx.syms[owner].name;
                ctx.scopes
                    .get_symbols_by_name(scope, owner_name)
                    .contains(&owner)
            } else {
                false
            }
        });
        let local = !is_member_of_owner;
        force_local = local;
        if ctx.syms[owner].name != ctx.names.empty && !local {
            let params = method_param_types(ctx, ty);
            if !params.is_empty() {
                let restype = method_return_type(ctx, ty);
                let thrown = method_thrown_types(ctx, ty);
                ty = ctx.types.alloc_method(
                    params[1..].to_vec(),
                    restype,
                    thrown,
                    ctx.symtab.method_class,
                );
            }
        }
    }

    if is_signature_polymorphic(ctx, owner, method_flags, ty) {
        method_flags |= flags::SIGNATURE_POLYMORPHIC;
    }

    let method_sym = ctx.syms.alloc(SymData {
        kind: Kind::Mth,
        flags: method_flags,
        name,
        owner: Some(owner),
        ty,
        erasure_field: None,
        completer: Completer::None,
        metadata: SymbolMetadata::default(),
        detail: SymKind::Method(MethodSymData::default()),
    });

    let prev_owner = state.current_owner;
    state.current_owner = method_sym;
    let attr_res = read_member_attrs(ctx, state, pool, reader, method_sym);
    state.current_owner = prev_owner;
    attr_res?;

    validate_method_type(ctx, name, ctx.syms[method_sym].ty)?;
    adjust_parameter_annotations(ctx, state, method_sym, descriptor_ty, force_local);
    set_parameters(ctx, state, pool, method_sym)?;

    let access_bits = u64::from(raw_flags) & (flags::PUBLIC | flags::PRIVATE | flags::PROTECTED);
    if access_bits.count_ones() > 1 {
        return Err(BadClassFile::new(format!(
            "illegal method flag combination 0x{raw_flags:04x}"
        )));
    }
    if (ctx.syms[method_sym].flags & flags::VARARGS) != 0 {
        let params = method_param_types(ctx, ctx.syms[method_sym].ty);
        if params
            .last()
            .is_none_or(|&t| ctx.types[t].tag != TypeTag::Array)
        {
            ctx.syms[method_sym].flags &= !flags::VARARGS;
        }
    }

    Ok(method_sym)
}

fn validate_method_type(
    ctx: &CompilerContext<'_>,
    name: NameId,
    ty: TypeId,
) -> Result<(), BadClassFile> {
    let tag = ctx.types[ty].tag;
    if tag != TypeTag::Method && tag != TypeTag::ForAll {
        return Err(BadClassFile::new("invalid method descriptor"));
    }
    if name == ctx.names.init && ctx.types[method_return_type(ctx, ty)].tag != TypeTag::Void {
        return Err(BadClassFile::new("constructor must return void"));
    }
    Ok(())
}

fn is_signature_polymorphic(
    ctx: &CompilerContext<'_>,
    owner: SymId,
    method_flags: u64,
    ty: TypeId,
) -> bool {
    if (method_flags & flags::NATIVE) == 0 {
        return false;
    }
    let is_mh_or_vh = match &ctx.syms[owner].detail {
        SymKind::Class(cd) => {
            let flat = ctx.names.as_str(cd.flatname);
            flat == "java.lang.invoke.MethodHandle" || flat == "java.lang.invoke.VarHandle"
        }
        _ => false,
    };
    if !is_mh_or_vh {
        return false;
    }
    let params = method_param_types(ctx, ty);
    if params.len() != 1 {
        return false;
    }
    match ctx.types[params[0]].kind {
        TypeKind::Array { elemtype } => {
            ctx.types[elemtype].tsym == ctx.types[ctx.symtab.object_type].tsym
        }
        _ => false,
    }
}

fn adjust_parameter_annotations(
    ctx: &CompilerContext<'_>,
    state: &mut ReaderState,
    method_sym: SymId,
    descriptor_ty: TypeId,
    force_local: bool,
) {
    let Some(param_anns) = state.parameter_annotations.as_ref() else {
        return;
    };
    let method_ty = ctx.syms[method_sym].ty;
    let method_param_count = method_param_types(ctx, method_ty).len();
    if method_param_count == param_anns.len() {
        return;
    }

    if let Some(all_flags) = state.all_parameter_access_flags.as_ref() {
        let synth_or_mand = flags::SYNTHETIC | flags::MANDATED;
        let real_params = all_flags
            .iter()
            .filter(|&&f| (u64::from(f) & synth_or_mand) == 0)
            .count();
        let desc_param_count = method_param_types(ctx, descriptor_ty).len();

        if real_params == param_anns.len() && all_flags.len() == desc_param_count {
            if method_ty == descriptor_ty {
                let mut expanded = vec![Vec::new(); method_param_count];
                let mut src = 0;
                for (i, &af) in all_flags.iter().enumerate().take(method_param_count) {
                    if (u64::from(af) & synth_or_mand) == 0 {
                        expanded[i].clone_from(&param_anns[src]);
                        src += 1;
                    }
                }
                state.parameter_annotations = Some(expanded);
            } else {
                state.parameter_annotations = None;
            }
        } else if real_params == method_param_count
            && desc_param_count == param_anns.len()
            && all_flags.len() == desc_param_count
        {
            let mut shrunk = Vec::with_capacity(method_param_count);
            for (i, &af) in all_flags.iter().enumerate() {
                if (u64::from(af) & synth_or_mand) == 0 {
                    shrunk.push(param_anns[i].clone());
                }
            }
            state.parameter_annotations = Some(shrunk);
        } else {
            state.parameter_annotations = None;
        }
        return;
    }

    if !ctx.syms[method_sym].is_constructor(ctx.names.init) {
        state.parameter_annotations = None;
        return;
    }

    let owner = ctx.syms[method_sym].owner;
    if owner.is_some_and(|o| ctx.syms[o].is_enum()) {
        if method_param_count == param_anns.len() + 2 && method_ty == descriptor_ty {
            let mut expanded = vec![Vec::new(); method_param_count];
            for (i, anns) in param_anns.iter().enumerate() {
                expanded[i + 2].clone_from(anns);
            }
            state.parameter_annotations = Some(expanded);
            return;
        }
    } else if (force_local || owner.is_some_and(|o| is_directly_or_indirectly_local(ctx, o)))
        && method_param_count > param_anns.len()
        && method_ty == descriptor_ty
    {
        let mut expanded = vec![Vec::new(); method_param_count];
        for (i, anns) in param_anns.iter().enumerate() {
            if i + 1 < method_param_count {
                expanded[i + 1].clone_from(anns);
            }
        }
        state.parameter_annotations = Some(expanded);
        return;
    }

    state.parameter_annotations = None;
}

fn set_parameters(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    method_sym: SymId,
) -> Result<(), BadClassFile> {
    let param_types = method_param_types(ctx, ctx.syms[method_sym].ty);
    let mp_names = state.parameter_name_indices_mp.take();
    let mp_flags = state.parameter_access_flags.take();
    state.all_parameter_access_flags = None;
    let mut param_anns = state.parameter_annotations.take();

    let mut used_names = HashSet::new();
    let mut params = Vec::with_capacity(param_types.len());

    for (idx, param_ty) in param_types.into_iter().enumerate() {
        let mut pflags = flags::PARAMETER;
        if let Some(ref pf) = mp_flags
            && let Some(&f) = pf.get(idx)
            && f != 0
        {
            pflags |= u64::from(f);
        }

        let name = if let Some(ref pn) = mp_names
            && let Some(&name_idx) = pn.get(idx)
            && name_idx != 0
        {
            pflags |= flags::NAME_FILLED;
            pool.get_name(name_idx, &mut ctx.names)?
        } else {
            let mut prefix = String::from("arg");
            loop {
                let candidate = ctx.names.from_str(&format!("{prefix}{}", used_names.len()));
                if !used_names.contains(&candidate) {
                    break candidate;
                }
                prefix.push('$');
            }
        };
        used_names.insert(name);

        let param_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: pflags,
            name,
            owner: Some(method_sym),
            ty: param_ty,
            erasure_field: None,
            completer: Completer::None,
            metadata: SymbolMetadata::default(),
            detail: SymKind::Var(VarSymData {
                is_param: true,
                ..VarSymData::default()
            }),
        });

        if let Some(ref mut all_anns) = param_anns
            && let Some(slot) = all_anns.get_mut(idx)
        {
            let proxies = std::mem::take(slot);
            if !proxies.is_empty() {
                attach_annotations(ctx, state, param_sym, proxies);
            }
        }

        params.push(param_sym);
    }

    if let SymKind::Method(md) = &mut ctx.syms[method_sym].detail {
        md.params = params;
    }
    Ok(())
}

// =========================================================================
// Reading Attributes (Class & Member)
// =========================================================================

fn read_class_attrs(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    c: SymId,
) -> Result<(), BadClassFile> {
    let ac = usize::from(reader.u16()?);
    let mut attrs = Vec::with_capacity(ac);
    for _ in 0..ac {
        let attr_name = pool.get_name(reader.u16()?, &mut ctx.names)?;
        let attr_len = reader.u32()? as usize;
        let start = reader.pos();
        reader.skip(attr_len)?;
        attrs.push((attr_name, start, attr_len));
    }
    let end_bp = reader.pos();

    // Process `Signature` first so class type parameters are in `state.typevars`
    // before `Record`, `EnclosingMethod`, or type annotations read them.
    let sig_attr = ctx.names.signature;
    for &(attr_name, start, attr_len) in &attrs {
        if attr_name == sig_attr {
            reader.set_pos(start)?;
            read_class_attr(ctx, state, pool, reader, c, attr_name, attr_len)?;
        }
    }
    for &(attr_name, start, attr_len) in &attrs {
        if attr_name != sig_attr {
            reader.set_pos(start)?;
            read_class_attr(ctx, state, pool, reader, c, attr_name, attr_len)?;
        }
    }

    reader.set_pos(end_bp)?;
    Ok(())
}

fn read_class_attr(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    c: SymId,
    attr_name: NameId,
    attr_len: usize,
) -> Result<(), BadClassFile> {
    let end = reader.pos() + attr_len;

    if attr_name == ctx.names.signature {
        let sig_bytes = pool.utf8_bytes(reader.u16()?)?;
        read_class_signature(ctx, state, c, sig_bytes)?;
    } else if attr_name == ctx.names.inner_classes {
        let is_module_info = (ctx.syms[c].flags & flags::MODULE) != 0;
        if !is_module_info {
            read_inner_classes(ctx, state, pool, reader, c)?;
        }
    } else if attr_name == ctx.names.enclosing_method {
        read_enclosing_method_attr(ctx, state, pool, reader, c)?;
    } else if attr_name == ctx.names.source_file {
        let sf = pool.get_string(reader.u16()?)?;
        let is_top_level = ctx.syms[c]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Pck);
        if is_top_level
            && let Some(stem) = sf.strip_suffix(".java")
            && stem != ctx.names.as_str(ctx.syms[c].name)
        {
            ctx.syms[c].flags |= flags::AUXILIARY;
        }
        if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
            cd.sourcefile = Some(sf);
        }
    } else if attr_name == ctx.names.deprecated {
        let target = match ctx.syms[c].owner {
            Some(o) if ctx.syms[o].kind == Kind::Mdl => o,
            _ => c,
        };
        ctx.syms[target].flags |= flags::DEPRECATED;
    } else if attr_name == ctx.names.synthetic {
        ctx.syms[c].flags |= flags::SYNTHETIC;
    } else if attr_name == ctx.names.annotation {
        ctx.syms[c].flags |= flags::ANNOTATION;
    } else if attr_name == ctx.names.enum_ {
        ctx.syms[c].flags |= flags::ENUM;
    } else if attr_name == ctx.names.record_attr {
        read_record_attr(ctx, state, pool, reader, c)?;
    } else if attr_name == ctx.names.permitted_subclasses {
        let count = usize::from(reader.u16()?);
        let mut permitted = Vec::with_capacity(count);
        for _ in 0..count {
            permitted.push(pool.get_class(reader.u16()?, ctx, state.current_module)?);
        }
        if !permitted.is_empty() {
            ctx.syms[c].flags |= flags::SEALED;
        }
        if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
            cd.permitted = permitted;
        }
    } else if attr_name == ctx.names.nest_host {
        let host = pool.get_class(reader.u16()?, ctx, state.current_module)?;
        if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
            cd.nest_host = Some(host);
        }
    } else if attr_name == ctx.names.nest_members {
        let count = usize::from(reader.u16()?);
        let mut members = Vec::with_capacity(count);
        for _ in 0..count {
            members.push(pool.get_class(reader.u16()?, ctx, state.current_module)?);
        }
        if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
            cd.nest_members = members;
        }
    } else if attr_name == ctx.names.runtime_visible_annotations
        || attr_name == ctx.names.runtime_invisible_annotations
    {
        let anns = read_annotations(ctx, state, pool, reader)?;
        let target = match ctx.syms[c].owner {
            Some(o) if ctx.syms[o].kind == Kind::Mdl => o,
            _ => c,
        };
        attach_annotations(ctx, state, target, anns);
    } else if attr_name == ctx.names.runtime_visible_type_annotations
        || attr_name == ctx.names.runtime_invisible_type_annotations
    {
        let type_anns = read_type_annotations(ctx, state, pool, reader)?;
        if !type_anns.is_empty() {
            state.pending_type_annotations.push(PendingTypeAnnotations {
                sym: c,
                proxies: type_anns,
            });
        }
    } else if attr_name == ctx.names.module_attr {
        read_module_attr(ctx, state, pool, reader, c)?;
    }

    reader.set_pos(end)?;
    Ok(())
}

fn read_member_attrs(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    sym: SymId,
) -> Result<(), BadClassFile> {
    let ac = usize::from(reader.u16()?);
    for _ in 0..ac {
        let attr_name = pool.get_name(reader.u16()?, &mut ctx.names)?;
        let attr_len = reader.u32()? as usize;
        let end = reader
            .pos()
            .checked_add(attr_len)
            .ok_or_else(|| BadClassFile::new("attribute length overflow"))?;
        if end > reader.bytes.len() {
            return Err(BadClassFile::new("attribute truncated"));
        }

        read_member_attr(ctx, state, pool, reader, sym, attr_name)?;
        reader.set_pos(end)?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "complete JVMS 25 member attribute dispatch"
)]
fn read_member_attr(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    sym: SymId,
    attr_name: NameId,
) -> Result<(), BadClassFile> {
    if attr_name == ctx.names.constant_value {
        let val = pool.get_constant(reader.u16()?)?;
        if (ctx.syms[sym].flags & flags::FINAL) != 0 && ctx.syms[sym].kind == Kind::Var {
            let var_ty = ctx.syms[sym].ty;
            let tag = ctx.types[var_ty].tag;
            let valid = match (tag, &val) {
                (
                    TypeTag::Boolean
                    | TypeTag::Byte
                    | TypeTag::Char
                    | TypeTag::Short
                    | TypeTag::Int,
                    ConstValue::Int(v),
                ) => tag.check_range(*v),
                (TypeTag::Long, ConstValue::Long(_))
                | (TypeTag::Float, ConstValue::Float(_))
                | (TypeTag::Double, ConstValue::Double(_)) => true,
                (TypeTag::Class, ConstValue::String(_) | ConstValue::Utf16(_)) => {
                    ctx.types[var_ty].tsym == ctx.types[ctx.symtab.string_type].tsym
                }
                _ => false,
            };
            if valid && let SymKind::Var(vd) = &mut ctx.syms[sym].detail {
                vd.const_value = Some(val);
            }
        }
    } else if attr_name == ctx.names.signature {
        let sig_bytes = pool.utf8_bytes(reader.u16()?)?;
        let prev_thrown = if ctx.syms[sym].kind == Kind::Mth {
            method_thrown_types(ctx, ctx.syms[sym].ty)
        } else {
            Vec::new()
        };
        let new_ty = parse_sig_type(ctx, state, sig_bytes)?;
        ctx.syms[sym].ty = new_ty;
        if ctx.syms[sym].kind == Kind::Mth
            && !prev_thrown.is_empty()
            && method_thrown_types(ctx, new_ty).is_empty()
        {
            set_method_thrown(ctx, new_ty, prev_thrown);
        }
    } else if attr_name == ctx.names.exceptions {
        let count = usize::from(reader.u16()?);
        let mut thrown = Vec::with_capacity(count);
        for _ in 0..count {
            let ex_sym = pool.get_class(reader.u16()?, ctx, state.current_module)?;
            thrown.push(ctx.syms[ex_sym].ty);
        }
        if ctx.syms[sym].kind == Kind::Mth && method_thrown_types(ctx, ctx.syms[sym].ty).is_empty()
        {
            set_method_thrown(ctx, ctx.syms[sym].ty, thrown);
        }
    } else if attr_name == ctx.names.deprecated {
        ctx.syms[sym].flags |= flags::DEPRECATED;
    } else if attr_name == ctx.names.synthetic {
        ctx.syms[sym].flags |= flags::SYNTHETIC;
    } else if attr_name == ctx.names.bridge {
        ctx.syms[sym].flags |= flags::BRIDGE;
    } else if attr_name == ctx.names.varargs {
        ctx.syms[sym].flags |= flags::VARARGS;
    } else if attr_name == ctx.names.annotation {
        ctx.syms[sym].flags |= flags::ANNOTATION;
    } else if attr_name == ctx.names.enum_ {
        ctx.syms[sym].flags |= flags::ENUM;
    } else if attr_name == ctx.names.method_parameters {
        let num_entries = usize::from(reader.u8()?);
        let mut all_flags = Vec::with_capacity(num_entries);
        let mut real_names = Vec::with_capacity(num_entries);
        let mut real_flags = Vec::with_capacity(num_entries);
        let synth_or_mand = flags::SYNTHETIC | flags::MANDATED;
        for _ in 0..num_entries {
            let name_idx = reader.u16()?;
            let pflags = reader.u16()?;
            all_flags.push(pflags);
            if (u64::from(pflags) & synth_or_mand) == 0 {
                real_names.push(name_idx);
                real_flags.push(pflags);
            }
        }
        state.all_parameter_access_flags = Some(all_flags);
        state.parameter_name_indices_mp = Some(real_names);
        state.parameter_access_flags = Some(real_flags);
    } else if attr_name == ctx.names.annotation_default {
        let val = read_attribute_value(ctx, state, pool, reader)?;
        if ctx.syms[sym].kind == Kind::Mth {
            state.pending_defaults.push(PendingDefaultValue {
                method: sym,
                value: val,
            });
        }
    } else if attr_name == ctx.names.runtime_visible_annotations
        || attr_name == ctx.names.runtime_invisible_annotations
    {
        let anns = read_annotations(ctx, state, pool, reader)?;
        attach_annotations(ctx, state, sym, anns);
    } else if attr_name == ctx.names.runtime_visible_parameter_annotations
        || attr_name == ctx.names.runtime_invisible_parameter_annotations
    {
        read_parameter_annotations(ctx, state, pool, reader)?;
    } else if attr_name == ctx.names.runtime_visible_type_annotations
        || attr_name == ctx.names.runtime_invisible_type_annotations
    {
        let type_anns = read_type_annotations(ctx, state, pool, reader)?;
        if !type_anns.is_empty() {
            state.pending_type_annotations.push(PendingTypeAnnotations {
                sym,
                proxies: type_anns,
            });
        }
    }
    Ok(())
}

fn read_record_attr(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    c: SymId,
) -> Result<(), BadClassFile> {
    ctx.syms[c].flags |= flags::RECORD;
    let count = usize::from(reader.u16()?);
    let mut components = Vec::with_capacity(count);
    for _ in 0..count {
        let name = pool.get_name(reader.u16()?, &mut ctx.names)?;
        let desc_bytes = pool.utf8_bytes(reader.u16()?)?;
        let ty = parse_sig_type(ctx, state, desc_bytes)?;
        let rc = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: 0,
            name,
            owner: Some(c),
            ty,
            erasure_field: None,
            completer: Completer::None,
            metadata: SymbolMetadata::default(),
            detail: SymKind::Var(VarSymData {
                is_record_component: true,
                ..VarSymData::default()
            }),
        });
        read_member_attrs(ctx, state, pool, reader, rc)?;
        components.push(rc);
    }
    if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
        cd.record_components = components;
    }
    Ok(())
}

fn read_inner_classes(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    c: SymId,
) -> Result<(), BadClassFile> {
    let n = usize::from(reader.u16()?);
    for _ in 0..n {
        let _inner_idx = reader.u16()?;
        let outer_idx = reader.u16()?;
        let name_idx = reader.u16()?;
        let inner_flags = adjust_class_flags(u64::from(reader.u16()?));

        if outer_idx == 0 {
            continue;
        }

        let outer = pool.get_class(outer_idx, ctx, state.current_module)?;
        let mut name = if name_idx == 0 {
            ctx.names.empty
        } else {
            pool.get_name(name_idx, &mut ctx.names)?
        };
        if name == ctx.names.empty {
            name = ctx.names.one;
        }

        let outer_module = module_of_symbol(ctx, outer);
        let member = enter_member_class(ctx, outer_module, name, outer);

        if (inner_flags & flags::STATIC) == 0 {
            let outer_ty = ctx.syms[outer].ty;
            let member_ty = ctx.syms[member].ty;
            if let TypeKind::Class(ct) = &mut ctx.types[member_ty].kind {
                ct.outer_field = outer_ty;
            }
            if let Some(member_erasure) = ctx.syms[member].erasure_field {
                let outer_erasure = erasure_of_class(ctx, outer);
                if let TypeKind::Class(ct) = &mut ctx.types[member_erasure].kind {
                    ct.outer_field = outer_erasure;
                }
            }
        }

        if c == outer && ctx.syms[member].owner == Some(c) {
            let preserved = ctx.syms[member].flags & !0xffff;
            ctx.syms[member].flags = inner_flags | preserved;
            enter_member(ctx, c, member);
        } else if member == c && ctx.syms[c].owner == Some(outer) {
            // If `c` was loaded without `outer` setting its inner flags first, apply them now
            // while preserving all internal compiler flags (bits >= 16).
            let preserved = ctx.syms[c].flags & !0xffff;
            ctx.syms[c].flags = inner_flags | preserved;
        }
    }
    Ok(())
}

fn read_enclosing_method_attr(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    c: SymId,
) -> Result<(), BadClassFile> {
    // Remove `c` from its current owner's scope (`ClassReader.java:1357`).
    if let Some(old_owner) = ctx.syms[c].owner {
        let old_name = ctx.syms[c].name;
        if let Some(scope) = symbol_members_scope(ctx, old_owner) {
            ctx.scopes.remove(scope, old_name, c);
        }
    }

    let encl_class_idx = reader.u16()?;
    let method_nt_idx = reader.u16()?;
    let encl_class = pool.get_class(encl_class_idx, ctx, state.current_module)?;

    let encl_method = if method_nt_idx != 0 {
        let (mname_idx, mdesc_idx) = pool.get_name_and_type_raw(method_nt_idx)?;
        let mname = pool.get_name(mname_idx, &mut ctx.names)?;
        let mdesc_bytes = pool.utf8_bytes(mdesc_idx)?;
        let mtype = parse_sig_type(ctx, state, mdesc_bytes)?;
        find_enclosing_method(ctx, encl_class, mname, mtype, ctx.syms[c].flags)
    } else {
        None
    };

    let (self_flat, encl_flat) = match (&ctx.syms[c].detail, &ctx.syms[encl_class].detail) {
        (SymKind::Class(sc), SymKind::Class(ec)) => (sc.flatname, ec.flatname),
        _ => return Ok(()),
    };
    if let Some(simple) = simple_binary_name(ctx, self_flat, encl_flat) {
        ctx.syms[c].name = simple;
    }

    let new_owner = encl_method.unwrap_or(encl_class);
    ctx.syms[c].owner = Some(new_owner);
    let new_name = ctx.syms[c].name;
    let new_fullname = if new_name == ctx.names.empty {
        ctx.names.empty
    } else {
        form_full_name(ctx, new_name, new_owner)
    };
    if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
        cd.fullname = new_fullname;
        cd.enclosing_method = encl_method;
    }

    let new_outer_ty = if let Some(m) = encl_method {
        ctx.syms[m].ty
    } else if (ctx.syms[c].flags & flags::STATIC) == 0 {
        ctx.syms[encl_class].ty
    } else {
        ctx.symtab.no_type
    };
    let cty = ctx.syms[c].ty;
    if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
        ct.outer_field = new_outer_ty;
    }

    enter_typevars(ctx, state.typevars, c, cty);
    if !state.missing_type_variables.is_empty() {
        let mut found = Vec::with_capacity(state.missing_type_variables.len());
        for &tv in &state.missing_type_variables {
            if let Some(tv_sym) = ctx.types[tv].tsym {
                let tv_name = ctx.syms[tv_sym].name;
                if let Some(resolved) = ctx.scopes.find_first(state.typevars, tv_name) {
                    found.push(ctx.syms[resolved].ty);
                } else {
                    found.push(tv);
                }
            } else {
                found.push(tv);
            }
        }
        state.found_type_variables = found;
    }

    Ok(())
}

fn simple_binary_name(
    ctx: &mut CompilerContext<'_>,
    self_flat: NameId,
    encl_flat: NameId,
) -> Option<NameId> {
    let self_str = ctx.names.as_str(self_flat);
    let encl_str = ctx.names.as_str(encl_flat);
    let tail = self_str.strip_prefix(encl_str)?;
    let after_dollar = tail.strip_prefix('$')?;
    let trimmed = after_dollar.trim_start_matches(|ch: char| ch.is_ascii_digit());
    let owned = trimmed.to_owned();
    Some(ctx.names.from_str(&owned))
}

fn find_enclosing_method(
    ctx: &CompilerContext<'_>,
    encl_class: SymId,
    mname: NameId,
    mtype: TypeId,
    self_flags: u64,
) -> Option<SymId> {
    let scope = symbol_members_scope(ctx, encl_class)?;
    let target_params = method_param_types(ctx, mtype);
    let target_ret = method_return_type(ctx, mtype);

    for sym in ctx.scopes.get_symbols_by_name(scope, mname) {
        if ctx.syms[sym].kind == Kind::Mth
            && is_same_binary_method_type(ctx, ctx.syms[sym].ty, &target_params, target_ret)
        {
            return Some(sym);
        }
    }

    // Inner-class constructor: retry with first parameter (`this$0`) stripped.
    if mname == ctx.names.init && (self_flags & flags::INTERFACE) == 0 && !target_params.is_empty()
    {
        let stripped = &target_params[1..];
        for sym in ctx.scopes.get_symbols_by_name(scope, mname) {
            if ctx.syms[sym].kind == Kind::Mth
                && is_same_binary_method_type(ctx, ctx.syms[sym].ty, stripped, target_ret)
            {
                return Some(sym);
            }
        }
    }
    None
}

fn is_same_binary_method_type(
    ctx: &CompilerContext<'_>,
    cand_ty: TypeId,
    target_params: &[TypeId],
    target_ret: TypeId,
) -> bool {
    let cand_params = method_param_types(ctx, cand_ty);
    if cand_params.len() != target_params.len() {
        return false;
    }
    if !same_erased_type(ctx, method_return_type(ctx, cand_ty), target_ret) {
        return false;
    }
    cand_params
        .iter()
        .zip(target_params.iter())
        .all(|(&a, &b)| same_erased_type(ctx, a, b))
}

fn same_erased_type(ctx: &CompilerContext<'_>, a: TypeId, b: TypeId) -> bool {
    let ea = erased_head(ctx, a);
    let eb = erased_head(ctx, b);
    let ta = ctx.types[ea].tag;
    let tb = ctx.types[eb].tag;
    if ta != tb {
        return false;
    }
    match (&ctx.types[ea].kind, &ctx.types[eb].kind) {
        (TypeKind::Array { elemtype: e1 }, TypeKind::Array { elemtype: e2 }) => {
            same_erased_type(ctx, *e1, *e2)
        }
        (TypeKind::Class(_), TypeKind::Class(_)) => ctx.types[ea].tsym == ctx.types[eb].tsym,
        _ => true,
    }
}

fn erased_head(ctx: &CompilerContext<'_>, mut ty: TypeId) -> TypeId {
    for _ in 0..16 {
        match ctx.types[ty].kind {
            TypeKind::TypeVar { bound: Some(b), .. }
            | TypeKind::Captured { bound: Some(b), .. } => ty = b,
            TypeKind::TypeVar { bound: None, .. } | TypeKind::Captured { bound: None, .. } => {
                return ctx.symtab.object_type;
            }
            _ => break,
        }
    }
    ty
}

fn read_module_attr(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
    c: SymId,
) -> Result<(), BadClassFile> {
    let mod_name = pool.get_module_name(reader.u16()?, &mut ctx.names)?;
    let mod_flags = reader.u16()?;
    let ver_idx = reader.u16()?;
    let version = if ver_idx == 0 {
        None
    } else {
        Some(pool.get_name(ver_idx, &mut ctx.names)?)
    };

    let msym = match ctx.syms[c].owner {
        Some(o) if ctx.syms[o].kind == Kind::Mdl => o,
        _ => enter_module(ctx, mod_name),
    };

    let nrequires = usize::from(reader.u16()?);
    let mut requires = Vec::with_capacity(nrequires);
    for _ in 0..nrequires {
        let req_mod = pool.get_module(reader.u16()?, ctx)?;
        let req_flags = reader.u16()?;
        let req_ver_idx = reader.u16()?;
        let req_ver = if req_ver_idx == 0 {
            None
        } else {
            Some(pool.get_name(req_ver_idx, &mut ctx.names)?)
        };
        requires.push(RequiresDirective {
            module: req_mod,
            flags: req_flags,
            version: req_ver,
        });
    }

    let nexports = usize::from(reader.u16()?);
    let mut exports = Vec::with_capacity(nexports);
    for _ in 0..nexports {
        let pkg = pool.get_package(reader.u16()?, ctx, msym)?;
        let exp_flags = reader.u16()?;
        let nto = usize::from(reader.u16()?);
        let modules = if nto == 0 {
            None
        } else {
            let mut to = Vec::with_capacity(nto);
            for _ in 0..nto {
                to.push(pool.get_module(reader.u16()?, ctx)?);
            }
            Some(to)
        };
        exports.push(ExportsDirective {
            package: pkg,
            modules,
            flags: exp_flags,
        });
    }

    let nopens = usize::from(reader.u16()?);
    let mut opens = Vec::with_capacity(nopens);
    for _ in 0..nopens {
        let pkg = pool.get_package(reader.u16()?, ctx, msym)?;
        let open_flags = reader.u16()?;
        let nto = usize::from(reader.u16()?);
        let modules = if nto == 0 {
            None
        } else {
            let mut to = Vec::with_capacity(nto);
            for _ in 0..nto {
                to.push(pool.get_module(reader.u16()?, ctx)?);
            }
            Some(to)
        };
        opens.push(OpensDirective {
            package: pkg,
            modules,
            flags: open_flags,
        });
    }

    let nuses = usize::from(reader.u16()?);
    let mut uses = Vec::with_capacity(nuses);
    for _ in 0..nuses {
        uses.push(pool.get_class(reader.u16()?, ctx, state.current_module)?);
    }

    let nprovides = usize::from(reader.u16()?);
    let mut provides = Vec::with_capacity(nprovides);
    for _ in 0..nprovides {
        let service = pool.get_class(reader.u16()?, ctx, state.current_module)?;
        let nimpls = usize::from(reader.u16()?);
        let mut impls = Vec::with_capacity(nimpls);
        for _ in 0..nimpls {
            impls.push(pool.get_class(reader.u16()?, ctx, state.current_module)?);
        }
        provides.push(ProvidesDirective { service, impls });
    }

    if let SymKind::Module(md) = &mut ctx.syms[msym].detail {
        md.version = version;
        md.module_info = Some(c);
        md.is_open = (mod_flags & MODULE_ACC_OPEN) != 0;
        md.requires = requires;
        md.exports = exports;
        md.opens = opens;
        md.uses = uses;
        md.provides = provides;
    }

    Ok(())
}

// =========================================================================
// JVMS §4.7.9.1 Generic Signature & Descriptor Parser
// =========================================================================

struct SigParser<'a> {
    sig: &'a [u8],
    sigp: usize,
    sig_enter_phase: bool,
}

impl<'a> SigParser<'a> {
    fn new(sig: &'a [u8]) -> Self {
        Self {
            sig,
            sigp: 0,
            sig_enter_phase: false,
        }
    }

    fn peek(&self) -> Result<u8, BadClassFile> {
        self.sig
            .get(self.sigp)
            .copied()
            .ok_or_else(|| BadClassFile::new("truncated signature"))
    }

    fn next(&mut self) -> Result<u8, BadClassFile> {
        let b = self.peek()?;
        self.sigp += 1;
        Ok(b)
    }

    fn has_more(&self) -> bool {
        self.sigp < self.sig.len()
    }

    fn sig_to_type(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        state: &mut ReaderState,
    ) -> Result<TypeId, BadClassFile> {
        match self.peek()? {
            b'T' => {
                self.sigp += 1;
                let start = self.sigp;
                while self.peek()? != b';' {
                    self.sigp += 1;
                }
                let name_bytes = &self.sig[start..self.sigp];
                self.sigp += 1; // skip ';'
                if self.sig_enter_phase {
                    return Ok(ctx.symtab.no_type);
                }
                let name = mutf8_name(name_bytes, &mut ctx.names)?;
                find_type_var(ctx, state, name)
            }
            b'+' => {
                self.sigp += 1;
                let t = self.sig_to_type(ctx, state)?;
                Ok(ctx
                    .types
                    .alloc_wildcard(t, BoundKind::Extends, ctx.symtab.bound_class, None))
            }
            b'*' => {
                self.sigp += 1;
                Ok(ctx.types.alloc_wildcard(
                    ctx.symtab.object_type,
                    BoundKind::Unbound,
                    ctx.symtab.bound_class,
                    None,
                ))
            }
            b'-' => {
                self.sigp += 1;
                let t = self.sig_to_type(ctx, state)?;
                Ok(ctx
                    .types
                    .alloc_wildcard(t, BoundKind::Super, ctx.symtab.bound_class, None))
            }
            b'B' => {
                self.sigp += 1;
                Ok(ctx.symtab.byte_type)
            }
            b'C' => {
                self.sigp += 1;
                Ok(ctx.symtab.char_type)
            }
            b'D' => {
                self.sigp += 1;
                Ok(ctx.symtab.double_type)
            }
            b'F' => {
                self.sigp += 1;
                Ok(ctx.symtab.float_type)
            }
            b'I' => {
                self.sigp += 1;
                Ok(ctx.symtab.int_type)
            }
            b'J' => {
                self.sigp += 1;
                Ok(ctx.symtab.long_type)
            }
            b'S' => {
                self.sigp += 1;
                Ok(ctx.symtab.short_type)
            }
            b'V' => {
                self.sigp += 1;
                Ok(ctx.symtab.void_type)
            }
            b'Z' => {
                self.sigp += 1;
                Ok(ctx.symtab.boolean_type)
            }
            b'[' => {
                self.sigp += 1;
                let elem = self.sig_to_type(ctx, state)?;
                Ok(ctx.types.alloc_array(elem, ctx.symtab.array_class))
            }
            b'L' => self.class_sig_to_type(ctx, state),
            b'(' => self.method_sig_to_type(ctx, state),
            b'<' => {
                let prev_scope = state.typevars;
                state.typevars = ctx.scopes.dup(prev_scope);
                ctx.scopes[state.typevars].owner = state.current_owner;
                let tvars = self.sig_to_type_params(ctx, state)?;
                let qtype = self.sig_to_type(ctx, state)?;
                state.typevars = prev_scope;
                Ok(ctx.types.alloc_forall(tvars, qtype))
            }
            other => Err(BadClassFile::new(format!(
                "unexpected signature character '{}'",
                char::from(other)
            ))),
        }
    }

    fn method_sig_to_type(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        state: &mut ReaderState,
    ) -> Result<TypeId, BadClassFile> {
        if self.next()? != b'(' {
            return Err(BadClassFile::new("expected '(' in method signature"));
        }
        let argtypes = self.sig_to_types(ctx, state, b')')?;
        let restype = self.sig_to_type(ctx, state)?;
        let mut thrown = Vec::new();
        while self.has_more() && self.peek()? == b'^' {
            self.sigp += 1;
            let th = self.sig_to_type(ctx, state)?;
            if ctx.types[th].tag == TypeTag::TypeVar
                && let Some(tsym) = ctx.types[th].tsym
            {
                ctx.syms[tsym].flags |= flags::THROWS;
            }
            thrown.push(th);
        }
        Ok(ctx
            .types
            .alloc_method(argtypes, restype, thrown, ctx.symtab.method_class))
    }

    fn class_sig_to_type(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        state: &mut ReaderState,
    ) -> Result<TypeId, BadClassFile> {
        if self.next()? != b'L' {
            return Err(BadClassFile::new("expected 'L' in class signature"));
        }
        let mut outer = ctx.symtab.no_type;
        let mut name_buf: Vec<u8> = Vec::with_capacity(32);

        loop {
            match self.next()? {
                b';' => {
                    let flatname = mutf8_name(&name_buf, &mut ctx.names)?;
                    let csym = enter_class_for_reader(ctx, state.current_module, flatname);
                    if outer == ctx.symtab.no_type {
                        return Ok(erasure_of_class(ctx, csym));
                    }
                    return Ok(ctx.types.alloc_class(outer, Vec::new(), csym));
                }
                b'<' => {
                    let flatname = mutf8_name(&name_buf, &mut ctx.names)?;
                    let csym = enter_class_for_reader(ctx, state.current_module, flatname);
                    let mut actuals = self.sig_to_types(ctx, state, b'>')?;

                    let formals = match &ctx.types[ctx.syms[csym].ty].kind {
                        TypeKind::Class(ct) => ct.typarams_field.clone(),
                        _ => Vec::new(),
                    };
                    if actuals.is_empty() && !formals.is_empty() {
                        actuals.clone_from(&formals);
                    }
                    if actuals.len() == formals.len() {
                        for (&act, &formal) in actuals.iter().zip(formals.iter()) {
                            if let TypeKind::Wildcard { bound, .. } = &mut ctx.types[act].kind {
                                *bound = Some(formal);
                            }
                        }
                    }

                    outer = ctx.types.alloc_class(outer, actuals, csym);
                    match self.next()? {
                        b';' => {
                            // Support legacy GJC inner class signature syntax:
                            // `Lfoo/Outer<LX;>;.Lfoo/Outer$Inner<LY;>;`
                            if self.has_more() && self.peek()? == b'.' {
                                let skip_len = name_buf.len() + 3; // `.L` + outer + `$`
                                if self.sigp + skip_len > self.sig.len() {
                                    return Err(BadClassFile::new("truncated inner signature"));
                                }
                                self.sigp += skip_len;
                                name_buf.push(b'$');
                            } else {
                                return Ok(outer);
                            }
                        }
                        b'.' => {
                            name_buf.push(b'$');
                        }
                        other => {
                            return Err(BadClassFile::new(format!(
                                "unexpected '{}' after type arguments",
                                char::from(other)
                            )));
                        }
                    }
                }
                b'.' => {
                    if outer != ctx.symtab.no_type {
                        let flatname = mutf8_name(&name_buf, &mut ctx.names)?;
                        let csym = enter_class_for_reader(ctx, state.current_module, flatname);
                        outer = ctx.types.alloc_class(outer, Vec::new(), csym);
                    }
                    name_buf.push(b'$');
                }
                b'/' => {
                    name_buf.push(b'.');
                }
                ch => {
                    name_buf.push(ch);
                }
            }
        }
    }

    fn sig_to_types(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        state: &mut ReaderState,
        terminator: u8,
    ) -> Result<Vec<TypeId>, BadClassFile> {
        let mut out = Vec::new();
        while self.peek()? != terminator {
            out.push(self.sig_to_type(ctx, state)?);
        }
        self.sigp += 1; // consume terminator
        Ok(out)
    }

    fn sig_to_type_params(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        state: &mut ReaderState,
    ) -> Result<Vec<TypeId>, BadClassFile> {
        let mut tvars = Vec::new();
        if self.has_more() && self.peek()? == b'<' {
            self.sigp += 1;
            let start = self.sigp;

            // Pass 1: enter all type variable names into `state.typevars` so F-bounded
            // and mutually recursive bounds can reference any parameter in the list.
            self.sig_enter_phase = true;
            while self.peek()? != b'>' {
                tvars.push(self.sig_to_type_param(ctx, state)?);
            }

            // Pass 2: resolve and attach upper bounds.
            self.sig_enter_phase = false;
            self.sigp = start;
            while self.peek()? != b'>' {
                self.sig_to_type_param(ctx, state)?;
            }
            self.sigp += 1; // consume '>'
        }
        Ok(tvars)
    }

    fn sig_to_type_param(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        state: &mut ReaderState,
    ) -> Result<TypeId, BadClassFile> {
        let start = self.sigp;
        while self.peek()? != b':' {
            self.sigp += 1;
        }
        let name = mutf8_name(&self.sig[start..self.sigp], &mut ctx.names)?;

        let tvar_ty = if self.sig_enter_phase {
            let tv_ty = alloc_type_var(ctx, name, state.current_owner);
            if let Some(tv_sym) = ctx.types[tv_ty].tsym {
                ctx.scopes.enter(state.typevars, name, tv_sym);
            }
            tv_ty
        } else {
            find_type_var(ctx, state, name)?
        };

        let mut all_interfaces = false;
        if self.sig.get(self.sigp) == Some(&b':') && self.sig.get(self.sigp + 1) == Some(&b':') {
            self.sigp += 1;
            all_interfaces = true;
        }

        let mut bounds = Vec::new();
        while self.has_more() && self.peek()? == b':' {
            self.sigp += 1;
            bounds.push(self.sig_to_type(ctx, state)?);
        }

        if !self.sig_enter_phase {
            set_type_var_bounds(ctx, tvar_ty, bounds, all_interfaces);
        }

        Ok(tvar_ty)
    }
}

fn parse_sig_type(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    sig: &[u8],
) -> Result<TypeId, BadClassFile> {
    let mut parser = SigParser::new(sig);
    parser.sig_to_type(ctx, state)
}

fn read_class_signature(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    c: SymId,
    sig: &[u8],
) -> Result<(), BadClassFile> {
    state.reading_class_attr = true;
    let res = (|| {
        let mut parser = SigParser::new(sig);
        let typarams = parser.sig_to_type_params(ctx, state)?;
        let supertype = parser.sig_to_type(ctx, state)?;
        let mut interfaces = Vec::new();
        while parser.has_more() {
            interfaces.push(parser.sig_to_type(ctx, state)?);
        }
        let cty = ctx.syms[c].ty;
        if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
            ct.typarams_field = typarams;
            ct.supertype_field = Some(supertype);
            ct.interfaces_field = Some(interfaces);
        }
        Ok(())
    })();
    state.reading_class_attr = false;
    res
}

fn find_type_var(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    name: NameId,
) -> Result<TypeId, BadClassFile> {
    if let Some(sym) = ctx.scopes.find_first(state.typevars, name) {
        return Ok(ctx.syms[sym].ty);
    }
    if state.reading_class_attr {
        // Placeholder resolved once `EnclosingMethod` provides the enclosing method/class.
        let placeholder = alloc_type_var(ctx, name, state.current_owner);
        state.missing_type_variables.push(placeholder);
        return Ok(placeholder);
    }
    Err(BadClassFile::new(format!(
        "undeclared type variable {}",
        ctx.names.as_str(name)
    )))
}

fn alloc_type_var(ctx: &mut CompilerContext<'_>, name: NameId, owner: SymId) -> TypeId {
    let tvar_sym = ctx.syms.alloc(SymData {
        kind: Kind::Typ,
        flags: 0,
        name,
        owner: Some(owner),
        ty: ctx.symtab.no_type,
        erasure_field: None,
        completer: Completer::None,
        metadata: SymbolMetadata::default(),
        detail: SymKind::TypeVariable,
    });
    let tvar_ty = ctx.types.alloc(TypeData {
        tag: TypeTag::TypeVar,
        tsym: Some(tvar_sym),
        metadata: TypeMetadata::default(),
        kind: TypeKind::TypeVar {
            bound: None,
            lower: ctx.symtab.bot_type,
        },
    });
    ctx.syms[tvar_sym].ty = tvar_ty;
    tvar_ty
}

/// Set upper bound(s) on a `TypeVar`, building an `IntersectionClassType` for compound bounds
/// (`Types.setBounds` + `Types.makeIntersectionType`).
fn set_type_var_bounds(
    ctx: &mut CompilerContext<'_>,
    tvar_ty: TypeId,
    bounds: Vec<TypeId>,
    all_interfaces: bool,
) {
    let upper = if bounds.is_empty() {
        ctx.symtab.object_type
    } else if bounds.len() == 1 {
        bounds[0]
    } else {
        make_intersection_type(ctx, bounds, all_interfaces)
    };
    if let TypeKind::TypeVar { bound, .. } = &mut ctx.types[tvar_ty].kind {
        *bound = Some(upper);
    }
}

fn make_intersection_type(
    ctx: &mut CompilerContext<'_>,
    bounds: Vec<TypeId>,
    all_interfaces: bool,
) -> TypeId {
    let first_explicit = bounds[0];
    let (supertype, interfaces) = if all_interfaces {
        (ctx.symtab.object_type, bounds)
    } else {
        (bounds[0], bounds[1..].to_vec())
    };

    let bc_erasure = if ctx.types[supertype].tag == TypeTag::TypeVar {
        ctx.symtab.object_type
    } else if let Some(tsym) = ctx.types[first_explicit].tsym {
        erasure_of_class(ctx, tsym)
    } else {
        first_explicit
    };

    let bc_sym = ctx.syms.alloc(SymData {
        kind: Kind::Typ,
        flags: flags::ABSTRACT
            | flags::PUBLIC
            | flags::SYNTHETIC
            | flags::COMPOUND
            | flags::ACYCLIC,
        name: ctx.names.empty,
        owner: Some(ctx.symtab.no_symbol),
        ty: ctx.symtab.no_type,
        erasure_field: Some(bc_erasure),
        completer: Completer::None,
        metadata: SymbolMetadata::default(),
        detail: SymKind::Class(ClassSymData {
            members_field: None,
            fullname: ctx.names.empty,
            flatname: ctx.names.empty,
            sourcefile: None,
            is_binary: true,
            trans_local: None,
            record_components: Vec::new(),
            permitted: Vec::new(),
            nest_host: None,
            nest_members: Vec::new(),
            enclosing_method: None,
            annotation_type_metadata: None,
        }),
    });
    let scope = ctx.scopes.create_writeable(bc_sym, None);
    if let SymKind::Class(cd) = &mut ctx.syms[bc_sym].detail {
        cd.members_field = Some(scope);
    }

    let inter_ty = ctx.types.alloc(TypeData {
        tag: TypeTag::Class,
        tsym: Some(bc_sym),
        metadata: TypeMetadata::default(),
        kind: TypeKind::Class(ClassTypeData {
            outer_field: ctx.symtab.no_type,
            typarams_field: Vec::new(),
            allparams_field: None,
            supertype_field: Some(supertype),
            interfaces_field: Some(interfaces),
            all_interfaces_field: None,
            is_erased: false,
            is_intersection: true,
            is_union: false,
            alternatives: Vec::new(),
        }),
    });
    ctx.syms[bc_sym].ty = inter_ty;
    inter_ty
}

fn enter_typevars(ctx: &mut CompilerContext<'_>, typevars_scope: ScopeId, sym: SymId, ty: TypeId) {
    match &ctx.types[ty].kind {
        TypeKind::Class(ct) => {
            let outer = ct.outer_field;
            let typarams = ct.typarams_field.clone();
            if ctx.types[outer].tag != TypeTag::None
                && let Some(owner) = ctx.syms[sym].owner
            {
                enter_typevars(ctx, typevars_scope, owner, outer);
            }
            for tv in typarams {
                if let Some(tv_sym) = ctx.types[tv].tsym {
                    let name = ctx.syms[tv_sym].name;
                    ctx.scopes.enter(typevars_scope, name, tv_sym);
                }
            }
        }
        TypeKind::ForAll { tvars, .. } => {
            let tvars = tvars.clone();
            if ctx.syms[sym].kind == Kind::Mth
                && !ctx.syms[sym].is_static()
                && let Some(owner) = ctx.syms[sym].owner
            {
                let owner_ty = ctx.syms[owner].ty;
                enter_typevars(ctx, typevars_scope, owner, owner_ty);
            }
            for tv in tvars {
                if let Some(tv_sym) = ctx.types[tv].tsym {
                    let name = ctx.syms[tv_sym].name;
                    ctx.scopes.enter(typevars_scope, name, tv_sym);
                }
            }
        }
        TypeKind::Method(_) => {
            if ctx.syms[sym].kind == Kind::Mth
                && !ctx.syms[sym].is_static()
                && let Some(owner) = ctx.syms[sym].owner
            {
                let owner_ty = ctx.syms[owner].ty;
                enter_typevars(ctx, typevars_scope, owner, owner_ty);
            }
        }
        _ => {}
    }
}

fn substitute_class_type_vars(
    ctx: &mut CompilerContext<'_>,
    cty: TypeId,
    missing: &[TypeId],
    found: &[TypeId],
) {
    let (super_ty, ifaces, typarams) = match &ctx.types[cty].kind {
        TypeKind::Class(ct) => (
            ct.supertype_field,
            ct.interfaces_field.clone(),
            ct.typarams_field.clone(),
        ),
        _ => return,
    };

    let new_super = super_ty.map(|t| subst_type(ctx, t, missing, found, 0));
    let new_ifaces = ifaces.map(|list| {
        list.into_iter()
            .map(|t| subst_type(ctx, t, missing, found, 0))
            .collect()
    });
    for &tv in &typarams {
        if let TypeKind::TypeVar { bound: Some(b), .. } = ctx.types[tv].kind {
            let new_b = subst_type(ctx, b, missing, found, 0);
            if let TypeKind::TypeVar { bound, .. } = &mut ctx.types[tv].kind {
                *bound = Some(new_b);
            }
        }
    }

    if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
        ct.supertype_field = new_super;
        ct.interfaces_field = new_ifaces;
    }
}

fn subst_type(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    missing: &[TypeId],
    found: &[TypeId],
    depth: usize,
) -> TypeId {
    if depth > 64 {
        return ty;
    }
    if let Some(pos) = missing.iter().position(|&m| m == ty) {
        return found[pos];
    }
    match ctx.types[ty].kind.clone() {
        TypeKind::Array { elemtype } => {
            let new_elem = subst_type(ctx, elemtype, missing, found, depth + 1);
            if new_elem == elemtype {
                ty
            } else {
                ctx.types.alloc_array(new_elem, ctx.symtab.array_class)
            }
        }
        TypeKind::Wildcard {
            ty: inner,
            kind,
            bound,
        } => {
            let new_inner = subst_type(ctx, inner, missing, found, depth + 1);
            if new_inner == inner {
                ty
            } else {
                ctx.types
                    .alloc_wildcard(new_inner, kind, ctx.symtab.bound_class, bound)
            }
        }
        TypeKind::Class(ct) => {
            let new_outer = subst_type(ctx, ct.outer_field, missing, found, depth + 1);
            let mut changed = new_outer != ct.outer_field;
            let new_params: Vec<TypeId> = ct
                .typarams_field
                .iter()
                .map(|&p| {
                    let np = subst_type(ctx, p, missing, found, depth + 1);
                    if np != p {
                        changed = true;
                    }
                    np
                })
                .collect();
            if !changed {
                ty
            } else if let Some(tsym) = ctx.types[ty].tsym {
                ctx.types.alloc_class(new_outer, new_params, tsym)
            } else {
                ty
            }
        }
        _ => ty,
    }
}

// =========================================================================
// Reading Annotations & Type Annotations
// =========================================================================

fn read_annotations(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
) -> Result<Vec<ProxyCompound>, BadClassFile> {
    let count = usize::from(reader.u16()?);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_compound_annotation(ctx, state, pool, reader)?);
    }
    Ok(out)
}

fn read_compound_annotation(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
) -> Result<ProxyCompound, BadClassFile> {
    let type_desc = pool.utf8_bytes(reader.u16()?)?;
    let ty = parse_sig_type(ctx, state, type_desc)?;
    let num_pairs = usize::from(reader.u16()?);
    let mut values = Vec::with_capacity(num_pairs);
    for _ in 0..num_pairs {
        let name = pool.get_name(reader.u16()?, &mut ctx.names)?;
        let val = read_attribute_value(ctx, state, pool, reader)?;
        values.push((name, val));
    }
    Ok(ProxyCompound { ty, values })
}

fn read_attribute_value(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
) -> Result<ProxyAttr, BadClassFile> {
    let tag = reader.u8()?;
    match tag {
        b'B' => Ok(ProxyAttr::Constant(
            ctx.symtab.byte_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b'C' => Ok(ProxyAttr::Constant(
            ctx.symtab.char_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b'D' => Ok(ProxyAttr::Constant(
            ctx.symtab.double_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b'F' => Ok(ProxyAttr::Constant(
            ctx.symtab.float_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b'I' => Ok(ProxyAttr::Constant(
            ctx.symtab.int_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b'J' => Ok(ProxyAttr::Constant(
            ctx.symtab.long_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b'S' => Ok(ProxyAttr::Constant(
            ctx.symtab.short_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b'Z' => Ok(ProxyAttr::Constant(
            ctx.symtab.boolean_type,
            pool.get_constant(reader.u16()?)?,
        )),
        b's' => {
            let raw = pool.utf8_bytes(reader.u16()?)?;
            let val = decode_const_string(raw)?;
            Ok(ProxyAttr::Constant(ctx.symtab.string_type, val))
        }
        b'e' => {
            let enum_desc = pool.utf8_bytes(reader.u16()?)?;
            let enum_ty = parse_sig_type(ctx, state, enum_desc)?;
            let const_name = pool.get_name(reader.u16()?, &mut ctx.names)?;
            Ok(ProxyAttr::Enum(enum_ty, const_name))
        }
        b'c' => {
            let class_desc = pool.utf8_bytes(reader.u16()?)?;
            let class_ty = parse_sig_type(ctx, state, class_desc)?;
            Ok(ProxyAttr::Class(class_ty))
        }
        b'[' => {
            let n = usize::from(reader.u16()?);
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(read_attribute_value(ctx, state, pool, reader)?);
            }
            Ok(ProxyAttr::Array(items))
        }
        b'@' => Ok(ProxyAttr::Compound(read_compound_annotation(
            ctx, state, pool, reader,
        )?)),
        other => Err(BadClassFile::new(format!(
            "unknown annotation element tag '{}'",
            char::from(other)
        ))),
    }
}

fn read_parameter_annotations(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
) -> Result<(), BadClassFile> {
    let num_params = usize::from(reader.u8()?);
    if let Some(ref existing) = state.parameter_annotations
        && existing.len() != num_params
    {
        for _ in 0..num_params {
            let _ = read_annotations(ctx, state, pool, reader)?;
        }
        state.parameter_annotations = None;
        return Ok(());
    }

    let mut read_slots = Vec::with_capacity(num_params);
    for _ in 0..num_params {
        read_slots.push(read_annotations(ctx, state, pool, reader)?);
    }

    let slots = state
        .parameter_annotations
        .get_or_insert_with(|| vec![Vec::new(); num_params]);
    for (slot, mut anns) in slots.iter_mut().zip(read_slots) {
        slot.append(&mut anns);
    }
    Ok(())
}

fn read_type_annotations(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    pool: &ConstPool<'_>,
    reader: &mut ByteReader<'_>,
) -> Result<Vec<ProxyTypeAnnotation>, BadClassFile> {
    let count = usize::from(reader.u16()?);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let position = read_type_annotation_position(reader)?;
        let compound = read_compound_annotation(ctx, state, pool, reader)?;
        out.push(ProxyTypeAnnotation { compound, position });
    }
    Ok(out)
}

fn read_type_annotation_position(
    reader: &mut ByteReader<'_>,
) -> Result<TypeAnnotationPosition, BadClassFile> {
    let tag = reader.u8()?;
    let target_type = match tag {
        0x00 => TargetType::ClassTypeParameter,
        0x01 => TargetType::MethodTypeParameter,
        0x10 => TargetType::ClassExtends,
        0x11 => TargetType::ClassTypeParameterBound,
        0x12 => TargetType::MethodTypeParameterBound,
        0x13 => TargetType::Field,
        0x14 => TargetType::MethodReturn,
        0x15 => TargetType::MethodReceiver,
        0x16 => TargetType::MethodFormalParameter,
        0x17 => TargetType::Throws,
        0x40 => TargetType::LocalVariable,
        0x41 => TargetType::ResourceVariable,
        0x42 => TargetType::ExceptionParameter,
        0x43 => TargetType::Instanceof,
        0x44 => TargetType::New,
        0x45 => TargetType::ConstructorReference,
        0x46 => TargetType::MethodReference,
        0x47 => TargetType::Cast,
        0x48 => TargetType::ConstructorInvocationTypeArgument,
        0x49 => TargetType::MethodInvocationTypeArgument,
        0x4a => TargetType::ConstructorReferenceTypeArgument,
        0x4b => TargetType::MethodReferenceTypeArgument,
        other => {
            return Err(BadClassFile::new(format!(
                "invalid type annotation target_type 0x{other:02X}"
            )));
        }
    };

    let mut pos = TypeAnnotationPosition {
        target_type,
        ..TypeAnnotationPosition::default()
    };

    match target_type {
        TargetType::ClassTypeParameter
        | TargetType::MethodTypeParameter
        | TargetType::MethodFormalParameter => {
            pos.parameter_index = i32::from(reader.u8()?);
        }
        TargetType::ClassTypeParameterBound | TargetType::MethodTypeParameterBound => {
            pos.parameter_index = i32::from(reader.u8()?);
            pos.bound_index = i32::from(reader.u8()?);
        }
        TargetType::ClassExtends | TargetType::Throws => {
            pos.type_index = i32::from(reader.u16()?);
        }
        TargetType::Field | TargetType::MethodReturn | TargetType::MethodReceiver => {}
        TargetType::LocalVariable | TargetType::ResourceVariable => {
            let table_len = usize::from(reader.u16()?);
            pos.lvar_offset.reserve(table_len);
            pos.lvar_length.reserve(table_len);
            pos.lvar_index.reserve(table_len);
            for _ in 0..table_len {
                pos.lvar_offset.push(i32::from(reader.u16()?));
                pos.lvar_length.push(i32::from(reader.u16()?));
                pos.lvar_index.push(i32::from(reader.u16()?));
            }
        }
        TargetType::ExceptionParameter => {
            pos.exception_index = i32::from(reader.u16()?);
        }
        TargetType::Instanceof
        | TargetType::New
        | TargetType::ConstructorReference
        | TargetType::MethodReference => {
            pos.offset = i32::from(reader.u16()?);
            pos.is_valid_offset = true;
        }
        TargetType::Cast
        | TargetType::ConstructorInvocationTypeArgument
        | TargetType::MethodInvocationTypeArgument
        | TargetType::ConstructorReferenceTypeArgument
        | TargetType::MethodReferenceTypeArgument => {
            pos.offset = i32::from(reader.u16()?);
            pos.is_valid_offset = true;
            pos.type_index = i32::from(reader.u8()?);
        }
        TargetType::Unknown => unreachable!(),
    }

    let path_len = usize::from(reader.u8()?);
    pos.location.reserve(path_len);
    for _ in 0..path_len {
        let kind = reader.u8()?;
        let arg = reader.u8()?;
        pos.location.push(TypePathEntry { kind, arg });
    }

    Ok(pos)
}

/// Inspect special JDK annotations to set compiler flags immediately, and queue remaining
/// annotations for deproxying (`ClassReader.attachAnnotations`).
fn attach_annotations(
    ctx: &mut CompilerContext<'_>,
    state: &mut ReaderState,
    sym: SymId,
    annotations: Vec<ProxyCompound>,
) {
    if annotations.is_empty() {
        return;
    }

    let mut kept = Vec::with_capacity(annotations.len());
    for proxy in annotations {
        let flat = ctx.types[proxy.ty]
            .tsym
            .and_then(|s| match &ctx.syms[s].detail {
                SymKind::Class(cd) => Some(ctx.names.as_str(cd.flatname)),
                _ => None,
            })
            .unwrap_or("");

        match flat {
            "sun.Proprietary+Annotation" => {
                ctx.syms[sym].flags |= flags::PROPRIETARY;
            }
            "jdk.internal.PreviewFeature+Annotation" | "jdk.internal.javac.PreviewFeature" => {
                ctx.syms[sym].flags |= flags::PREVIEW_API;
                if proxy_bool_attr(&proxy, ctx.names.reflective) {
                    ctx.syms[sym].flags |= flags::PREVIEW_REFLECTIVE;
                }
            }
            "jdk.internal.ValueBased+Annotation" => {
                if ctx.syms[sym].kind == Kind::Typ {
                    ctx.syms[sym].flags |= flags::VALUE_BASED;
                }
            }
            "jdk.internal.javac.Restricted+Annotation" => {
                if ctx.syms[sym].kind == Kind::Mth {
                    ctx.syms[sym].flags |= flags::RESTRICTED;
                }
            }
            "jdk.internal.RequiresIdentity+Annotation" => {
                if ctx.syms[sym].kind == Kind::Var {
                    ctx.syms[sym].flags |= flags::REQUIRES_IDENTITY;
                }
            }
            _ => {
                if flat == "java.lang.Deprecated" {
                    ctx.syms[sym].flags |= flags::DEPRECATED | flags::DEPRECATED_ANNOTATION;
                    if proxy_bool_attr(&proxy, ctx.names.for_removal) {
                        ctx.syms[sym].flags |= flags::DEPRECATED_REMOVAL;
                    }
                } else if flat == "jdk.internal.PreviewFeature" {
                    ctx.syms[sym].flags |= flags::PREVIEW_API;
                    if proxy_bool_attr(&proxy, ctx.names.reflective) {
                        ctx.syms[sym].flags |= flags::PREVIEW_REFLECTIVE;
                    }
                } else if flat == "jdk.internal.ValueBased" && ctx.syms[sym].kind == Kind::Typ {
                    ctx.syms[sym].flags |= flags::VALUE_BASED;
                } else if flat == "jdk.internal.javac.Restricted" && ctx.syms[sym].kind == Kind::Mth
                {
                    ctx.syms[sym].flags |= flags::RESTRICTED;
                } else if flat == "jdk.internal.RequiresIdentity" && ctx.syms[sym].kind == Kind::Var
                {
                    ctx.syms[sym].flags |= flags::REQUIRES_IDENTITY;
                }
                kept.push(proxy);
            }
        }
    }

    if !kept.is_empty() {
        state
            .pending_annotations
            .push(PendingAnnotations { sym, proxies: kept });
    }
}

fn proxy_bool_attr(proxy: &ProxyCompound, attr_name: NameId) -> bool {
    proxy.values.iter().any(|(name, val)| {
        *name == attr_name && matches!(val, ProxyAttr::Constant(_, ConstValue::Int(v)) if *v != 0)
    })
}

// =========================================================================
// Annotation Deproxying, AnnotationTypeMeta, and Type-Annotation Attachment
// =========================================================================

fn finish_pending_annotations(ctx: &mut CompilerContext<'_>, c: SymId, state: &mut ReaderState) {
    let pending_defaults = std::mem::take(&mut state.pending_defaults);
    for item in pending_defaults {
        let ret_ty = method_return_type(ctx, ctx.syms[item.method].ty);
        let attr = deproxy_attr(ctx, ret_ty, item.value);
        if let SymKind::Method(md) = &mut ctx.syms[item.method].detail {
            md.default_value = Some(attr);
        }
    }

    let pending_anns = std::mem::take(&mut state.pending_annotations);
    for item in pending_anns {
        let mut compounds = Vec::with_capacity(item.proxies.len());
        for proxy in item.proxies {
            compounds.push(deproxy_compound(ctx, proxy));
        }
        ctx.syms[item.sym].metadata.attributes.extend(compounds);
    }

    if (ctx.syms[c].flags & flags::ANNOTATION) != 0 {
        let meta = build_annotation_type_meta(ctx, c);
        if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
            cd.annotation_type_metadata = Some(meta);
        }
    }

    let pending_type_anns = std::mem::take(&mut state.pending_type_annotations);
    for item in pending_type_anns {
        let mut type_compounds = Vec::with_capacity(item.proxies.len());
        for proxy in item.proxies {
            let compound = deproxy_compound(ctx, proxy.compound);
            type_compounds.push(TypeCompound {
                compound,
                position: proxy.position,
            });
        }
        ctx.syms[item.sym]
            .metadata
            .type_attributes
            .extend(type_compounds.clone());
        attach_type_annotations_to_symbol(ctx, item.sym, &type_compounds);
    }
}

fn deproxy_compound(ctx: &mut CompilerContext<'_>, proxy: ProxyCompound) -> Compound {
    let ann_ty = proxy.ty;
    let mut values = Vec::with_capacity(proxy.values.len());
    for (elem_name, elem_proxy) in proxy.values {
        let meth = find_annotation_access_method(ctx, ann_ty, elem_name);
        let ret_ty = method_return_type(ctx, ctx.syms[meth].ty);
        let attr = deproxy_attr(ctx, ret_ty, elem_proxy);
        values.push((meth, attr));
    }
    Compound {
        ty: ann_ty,
        values,
        synthesized: false,
    }
}

fn deproxy_attr(ctx: &mut CompilerContext<'_>, expected_ty: TypeId, proxy: ProxyAttr) -> Attribute {
    match proxy {
        ProxyAttr::Constant(ty, value) => Attribute::Constant { ty, value },
        ProxyAttr::Class(class_type) => Attribute::Class {
            ty: ctx.symtab.class_type,
            class_type,
        },
        ProxyAttr::Enum(enum_ty, enumerator_name) => {
            let value = find_enum_constant(ctx, enum_ty, enumerator_name);
            let actual_ty = ctx.types[enum_ty].tsym.map_or(enum_ty, |s| ctx.syms[s].ty);
            Attribute::Enum {
                ty: actual_ty,
                value,
            }
        }
        ProxyAttr::Array(items) => {
            let elem_ty = match ctx.types[expected_ty].kind {
                TypeKind::Array { elemtype } => elemtype,
                _ => ctx.symtab.bot_type,
            };
            let values = items
                .into_iter()
                .map(|item| deproxy_attr(ctx, elem_ty, item))
                .collect();
            Attribute::Array {
                ty: expected_ty,
                values,
            }
        }
        ProxyAttr::Compound(c) => Attribute::Compound(deproxy_compound(ctx, c)),
    }
}

fn find_annotation_access_method(
    ctx: &mut CompilerContext<'_>,
    ann_ty: TypeId,
    name: NameId,
) -> SymId {
    if let Some(ann_sym) = ctx.types[ann_ty].tsym {
        ctx.complete(ann_sym);
        if let Some(scope) = symbol_members_scope(ctx, ann_sym) {
            for sym in ctx.scopes.get_symbols_by_name(scope, name) {
                if ctx.syms[sym].kind == Kind::Mth
                    && method_param_types(ctx, ctx.syms[sym].ty).is_empty()
                {
                    return sym;
                }
            }
        }
        // Recovery method symbol if the annotation class is missing from classpath
        // (`ClassReader.java:2091-2095`).
        let mt = ctx.types.alloc_method(
            Vec::new(),
            ctx.symtab.bot_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        return ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::ABSTRACT,
            name,
            owner: Some(ann_sym),
            ty: mt,
            erasure_field: None,
            completer: Completer::None,
            metadata: SymbolMetadata::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
    }
    ctx.symtab.no_symbol
}

fn find_enum_constant(ctx: &mut CompilerContext<'_>, enum_ty: TypeId, enumerator: NameId) -> SymId {
    if let Some(enum_sym) = ctx.types[enum_ty].tsym {
        ctx.complete(enum_sym);
        if let Some(scope) = symbol_members_scope(ctx, enum_sym) {
            for sym in ctx.scopes.get_symbols_by_name(scope, enumerator) {
                if ctx.syms[sym].kind == Kind::Var {
                    return sym;
                }
            }
        }
        // Recovery enum constant if the enum class is missing from classpath.
        return ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: 0,
            name: enumerator,
            owner: Some(enum_sym),
            ty: ctx.symtab.bot_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: SymbolMetadata::default(),
            detail: SymKind::Var(VarSymData::default()),
        });
    }
    ctx.symtab.no_symbol
}

fn build_annotation_type_meta(ctx: &CompilerContext<'_>, c: SymId) -> AnnotationTypeMeta {
    let mut meta = AnnotationTypeMeta::default();
    let retention_tsym = ctx.types[ctx.symtab.retention_type].tsym;
    let target_tsym = ctx.types[ctx.symtab.target_type].tsym;
    let repeatable_tsym = ctx.types[ctx.symtab.repeatable_type].tsym;
    let documented_tsym = ctx.types[ctx.symtab.documented_type].tsym;
    let inherited_tsym = ctx.types[ctx.symtab.inherited_type].tsym;

    for compound in &ctx.syms[c].metadata.attributes {
        let ann_tsym = ctx.types[compound.ty].tsym;
        if ann_tsym == documented_tsym {
            meta.documented = true;
        } else if ann_tsym == inherited_tsym {
            meta.inherited = true;
        } else if ann_tsym == retention_tsym {
            for &(meth, ref val) in &compound.values {
                if ctx.syms[meth].name == ctx.names.value
                    && let Attribute::Enum { value, .. } = val
                {
                    let ename = ctx.syms[*value].name;
                    if ename == ctx.names.ret_source {
                        meta.retention = Some(RetentionPolicy::Source);
                    } else if ename == ctx.names.ret_class {
                        meta.retention = Some(RetentionPolicy::Class);
                    } else if ename == ctx.names.ret_runtime {
                        meta.retention = Some(RetentionPolicy::Runtime);
                    }
                }
            }
        } else if ann_tsym == target_tsym {
            for &(meth, ref val) in &compound.values {
                if ctx.syms[meth].name == ctx.names.value {
                    match val {
                        Attribute::Array { values, .. } => {
                            for elem in values {
                                if let Attribute::Enum { value, .. } = elem {
                                    meta.targets.push(ctx.syms[*value].name);
                                }
                            }
                        }
                        Attribute::Enum { value, .. } => {
                            meta.targets.push(ctx.syms[*value].name);
                        }
                        _ => {}
                    }
                }
            }
        } else if ann_tsym == repeatable_tsym {
            for &(meth, ref val) in &compound.values {
                if ctx.syms[meth].name == ctx.names.value
                    && let Attribute::Class { class_type, .. } = val
                {
                    meta.repeatable_container = ctx.types[*class_type].tsym;
                }
            }
        }
    }

    meta
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac TypeAnnotationSymbolVisitor"
)]
fn attach_type_annotations_to_symbol(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    type_compounds: &[TypeCompound],
) {
    match ctx.syms[sym].kind {
        Kind::Typ => {
            let cty = ctx.syms[sym].ty;
            let (super_ty, ifaces, typarams) = match &ctx.types[cty].kind {
                TypeKind::Class(ct) => (
                    ct.supertype_field,
                    ct.interfaces_field.clone(),
                    ct.typarams_field.clone(),
                ),
                _ => return,
            };

            let new_super = super_ty.map(|st| {
                apply_type_annotations(ctx, st, type_compounds, |pos| {
                    pos.target_type == TargetType::ClassExtends
                        && pos.type_index == SUPERCLASS_TYPE_INDEX
                })
            });

            let new_ifaces = ifaces.map(|list| {
                list.into_iter()
                    .enumerate()
                    .map(|(i, itf)| {
                        let idx = i32::try_from(i).unwrap_or(i32::MAX);
                        apply_type_annotations(ctx, itf, type_compounds, |pos| {
                            pos.target_type == TargetType::ClassExtends && pos.type_index == idx
                        })
                    })
                    .collect()
            });

            rewrite_type_param_bounds(
                ctx,
                &typarams,
                type_compounds,
                TargetType::ClassTypeParameterBound,
            );

            if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
                ct.supertype_field = new_super;
                ct.interfaces_field = new_ifaces;
            }
        }
        Kind::Mth => {
            let mty = ctx.syms[sym].ty;
            let inner_mty = match &ctx.types[mty].kind {
                TypeKind::ForAll { tvars, qtype } => {
                    let tvars = tvars.clone();
                    let qtype = *qtype;
                    rewrite_type_param_bounds(
                        ctx,
                        &tvars,
                        type_compounds,
                        TargetType::MethodTypeParameterBound,
                    );
                    qtype
                }
                _ => mty,
            };

            let params = match &ctx.syms[sym].detail {
                SymKind::Method(md) => md.params.clone(),
                _ => Vec::new(),
            };
            let mut new_args = Vec::with_capacity(params.len());
            for (i, &p) in params.iter().enumerate() {
                let idx = i32::try_from(i).unwrap_or(i32::MAX);
                let pty = apply_type_annotations(ctx, ctx.syms[p].ty, type_compounds, |pos| {
                    pos.target_type == TargetType::MethodFormalParameter
                        && pos.parameter_index == idx
                });
                ctx.syms[p].ty = pty;
                new_args.push(pty);
            }

            let (old_restype, old_thrown, old_recv) = match &ctx.types[inner_mty].kind {
                TypeKind::Method(mt) => (mt.restype, mt.thrown.clone(), mt.recvtype),
                _ => return,
            };

            let new_thrown: Vec<TypeId> = old_thrown
                .into_iter()
                .enumerate()
                .map(|(i, th)| {
                    let idx = i32::try_from(i).unwrap_or(i32::MAX);
                    apply_type_annotations(ctx, th, type_compounds, |pos| {
                        pos.target_type == TargetType::Throws && pos.type_index == idx
                    })
                })
                .collect();

            let new_restype = if ctx.types[old_restype].tag == TypeTag::Void {
                old_restype
            } else {
                apply_type_annotations(ctx, old_restype, type_compounds, |pos| {
                    pos.target_type == TargetType::MethodReturn
                })
            };

            let new_recv = old_recv.map(|r| {
                apply_type_annotations(ctx, r, type_compounds, |pos| {
                    pos.target_type == TargetType::MethodReceiver
                })
            });

            if let TypeKind::Method(mt) = &mut ctx.types[inner_mty].kind {
                if !new_args.is_empty() {
                    mt.argtypes = new_args;
                }
                mt.thrown = new_thrown;
                mt.restype = new_restype;
                mt.recvtype = new_recv;
            }
        }
        Kind::Var => {
            let vty = apply_type_annotations(ctx, ctx.syms[sym].ty, type_compounds, |pos| {
                pos.target_type == TargetType::Field
            });
            ctx.syms[sym].ty = vty;
        }
        _ => {}
    }
}

fn rewrite_type_param_bounds(
    ctx: &mut CompilerContext<'_>,
    tvars: &[TypeId],
    type_compounds: &[TypeCompound],
    target_type: TargetType,
) {
    for (pidx, &tvar) in tvars.iter().enumerate() {
        let pidx_i32 = i32::try_from(pidx).unwrap_or(i32::MAX);
        let Some(bound) = (match ctx.types[tvar].kind {
            TypeKind::TypeVar { bound, .. } => bound,
            _ => None,
        }) else {
            continue;
        };

        let is_intersection =
            matches!(&ctx.types[bound].kind, TypeKind::Class(ct) if ct.is_intersection);
        if is_intersection {
            let (st, itfs) = match &ctx.types[bound].kind {
                TypeKind::Class(ct) => (ct.supertype_field, ct.interfaces_field.clone()),
                _ => continue,
            };
            let mut bidx = 0i32;
            let new_st = st.map(|s| {
                let cur = bidx;
                bidx += 1;
                apply_type_annotations(ctx, s, type_compounds, |pos| {
                    pos.target_type == target_type
                        && pos.parameter_index == pidx_i32
                        && pos.bound_index == cur
                })
            });
            let new_itfs = itfs.map(|list| {
                list.into_iter()
                    .map(|itf| {
                        let cur = bidx;
                        bidx += 1;
                        apply_type_annotations(ctx, itf, type_compounds, |pos| {
                            pos.target_type == target_type
                                && pos.parameter_index == pidx_i32
                                && pos.bound_index == cur
                        })
                    })
                    .collect()
            });
            if let TypeKind::Class(ct) = &mut ctx.types[bound].kind {
                ct.supertype_field = new_st;
                ct.interfaces_field = new_itfs;
            }
        } else {
            let is_iface = ctx.types[bound]
                .tsym
                .is_some_and(|s| ctx.syms[s].is_interface());
            let expected_bidx = i32::from(is_iface);
            let new_bound = apply_type_annotations(ctx, bound, type_compounds, |pos| {
                pos.target_type == target_type
                    && pos.parameter_index == pidx_i32
                    && pos.bound_index == expected_bidx
            });
            if let TypeKind::TypeVar { bound: slot, .. } = &mut ctx.types[tvar].kind {
                *slot = Some(new_bound);
            }
        }
    }
}

fn apply_type_annotations<F>(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    type_compounds: &[TypeCompound],
    filter: F,
) -> TypeId
where
    F: Fn(&TypeAnnotationPosition) -> bool,
{
    let matching: Vec<&TypeCompound> = type_compounds
        .iter()
        .filter(|tc| filter(&tc.position))
        .collect();
    if matching.is_empty() {
        return ty;
    }
    let mut path = Vec::new();
    rewrite_type_with_annotations(ctx, ty, &matching, &mut path)
}

fn rewrite_type_with_annotations(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    anns: &[&TypeCompound],
    path: &mut Vec<TypePathEntry>,
) -> TypeId {
    match ctx.types[ty].kind.clone() {
        TypeKind::Array { elemtype } => {
            path.push(TypePathEntry {
                kind: TYPE_PATH_ARRAY,
                arg: 0,
            });
            let new_elem = rewrite_type_with_annotations(ctx, elemtype, anns, path);
            path.pop();
            let base = if new_elem == elemtype {
                ty
            } else {
                ctx.types.alloc_array(new_elem, ctx.symtab.array_class)
            };
            annotate_type_at_path(ctx, base, anns, path)
        }
        TypeKind::Wildcard {
            ty: inner,
            kind,
            bound,
        } => {
            path.push(TypePathEntry {
                kind: TYPE_PATH_WILDCARD,
                arg: 0,
            });
            let new_inner = rewrite_type_with_annotations(ctx, inner, anns, path);
            path.pop();
            let base = if new_inner == inner {
                ty
            } else {
                ctx.types
                    .alloc_wildcard(new_inner, kind, ctx.symtab.bound_class, bound)
            };
            annotate_type_at_path(ctx, base, anns, path)
        }
        TypeKind::Class(ct) => {
            let outer = ct.outer_field;
            let new_outer = if ctx.types[outer].tag == TypeTag::None {
                outer
            } else {
                rewrite_type_with_annotations(ctx, outer, anns, path)
            };
            let mut inner_steps = 0usize;
            let mut cur = outer;
            while ctx.types[cur].tag == TypeTag::Class {
                path.push(TypePathEntry {
                    kind: TYPE_PATH_INNER_TYPE,
                    arg: 0,
                });
                inner_steps += 1;
                cur = match &ctx.types[cur].kind {
                    TypeKind::Class(oct) => oct.outer_field,
                    _ => break,
                };
            }

            let mut changed = new_outer != outer;
            let new_params: Vec<TypeId> = ct
                .typarams_field
                .iter()
                .enumerate()
                .map(|(i, &arg_ty)| {
                    path.push(TypePathEntry {
                        kind: TYPE_PATH_TYPE_ARGUMENT,
                        arg: u8::try_from(i).unwrap_or(u8::MAX),
                    });
                    let updated = rewrite_type_with_annotations(ctx, arg_ty, anns, path);
                    path.pop();
                    if updated != arg_ty {
                        changed = true;
                    }
                    updated
                })
                .collect();

            let base = if !changed {
                ty
            } else if let Some(tsym) = ctx.types[ty].tsym {
                ctx.types.alloc_class(new_outer, new_params, tsym)
            } else {
                ty
            };
            let result = annotate_type_at_path(ctx, base, anns, path);
            path.truncate(path.len() - inner_steps);
            result
        }
        _ => annotate_type_at_path(ctx, ty, anns, path),
    }
}

fn annotate_type_at_path(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    anns: &[&TypeCompound],
    path: &[TypePathEntry],
) -> TypeId {
    let here: Vec<TypeCompound> = anns
        .iter()
        .filter(|tc| tc.position.location.as_slice() == path)
        .map(|&tc| tc.clone())
        .collect();
    if here.is_empty() {
        return ty;
    }
    // Clone before attaching annotations so shared builtin types are never mutated in place.
    let mut cloned = ctx.types[ty].clone();
    cloned.metadata.annotations.extend(here);
    ctx.types.alloc(cloned)
}

// =========================================================================
// Symbol & Type Helpers
// =========================================================================

fn adjust_class_flags(mut f: u64) -> u64 {
    if (f & flags::ACC_MODULE) != 0 {
        f &= !flags::ACC_MODULE;
        f |= flags::MODULE;
    }
    f & !flags::ACC_SUPER
}

fn adjust_method_flags(mut f: u64) -> u64 {
    if (f & flags::ACC_BRIDGE) != 0 {
        f &= !flags::ACC_BRIDGE;
        f |= flags::BRIDGE;
    }
    if (f & flags::ACC_VARARGS) != 0 {
        f &= !flags::ACC_VARARGS;
        f |= flags::VARARGS;
    }
    f
}

fn mutf8_name(bytes: &[u8], names: &mut Names) -> Result<NameId, BadClassFile> {
    let s = convert::mutf8_to_string(bytes).map_err(BadClassFile::new)?;
    Ok(names.from_str(&s))
}

fn alloc_lazy_class(
    ctx: &mut CompilerContext<'_>,
    short: NameId,
    fullname: NameId,
    flatname: NameId,
    owner: SymId,
) -> SymId {
    let no_type = ctx.symtab.no_type;
    let csym = ctx.syms.alloc(SymData {
        kind: Kind::Typ,
        flags: 0,
        name: short,
        owner: Some(owner),
        ty: no_type,
        erasure_field: None,
        completer: Completer::ClassFinder,
        metadata: SymbolMetadata::default(),
        detail: SymKind::Class(ClassSymData {
            members_field: None,
            fullname,
            flatname,
            sourcefile: None,
            is_binary: true,
            trans_local: None,
            record_components: Vec::new(),
            permitted: Vec::new(),
            nest_host: None,
            nest_members: Vec::new(),
            enclosing_method: None,
            annotation_type_metadata: None,
        }),
    });
    let ctype = ctx.types.alloc_class(no_type, Vec::new(), csym);
    ctx.syms[csym].ty = ctype;
    let scope = ctx.scopes.create_writeable(csym, None);
    if let SymKind::Class(cd) = &mut ctx.syms[csym].detail {
        cd.members_field = Some(scope);
    }
    csym
}

/// Resolve or enter a class symbol by flatname from a classfile constant pool or signature,
/// reusing pre-entered `java.base` symbols so builtin `Symtab` identities remain canonical.
fn enter_class_for_reader(
    ctx: &mut CompilerContext<'_>,
    current_module: SymId,
    flatname: NameId,
) -> SymId {
    let pkg_name = ctx.names.package_part(flatname);

    // 1. If `current_module` reads another module that exports `pkg_name`,
    //    always enter/reuse the class under that canonical exporting module.
    if let SymKind::Module(m) = &ctx.syms[current_module].detail
        && let Some(&pkg_sym) = m.visible_packages.get(&pkg_name)
        && let SymKind::Package(p) = &ctx.syms[pkg_sym].detail
        && let Some(owner_mod) = p.modle
    {
        return ctx.symtab.enter_class(
            owner_mod,
            flatname,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
    }

    // 2. Reuse existing class already entered under `current_module`.
    if let Some(&existing) = ctx.symtab.classes.get(&(current_module, flatname)) {
        return existing;
    }

    // 3. Fallback to `ctx.current_module.visible_packages` (e.g. for modules loaded
    //    lazily during unnamed compilations via `import module`).
    if current_module != ctx.current_module
        && let SymKind::Module(m) = &ctx.syms[ctx.current_module].detail
        && let Some(&pkg_sym) = m.visible_packages.get(&pkg_name)
        && let SymKind::Package(p) = &ctx.syms[pkg_sym].detail
        && let Some(owner_mod) = p.modle
    {
        return ctx.symtab.enter_class(
            owner_mod,
            flatname,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
    }

    // 4. Reuse existing `java.base` class or enter under `java.base` if `pkg_name`
    //    is an exported `java.base` package.
    if let Some(&existing) = ctx.symtab.classes.get(&(ctx.symtab.java_base, flatname)) {
        return existing;
    }

    let in_java_base_exports = match &ctx.syms[ctx.symtab.java_base].detail {
        SymKind::Module(m) => {
            if m.exports.is_empty() {
                ctx.symtab
                    .packages
                    .contains_key(&(ctx.symtab.java_base, pkg_name))
            } else {
                m.exports.iter().any(|exp| {
                    matches!(&ctx.syms[exp.package].detail, SymKind::Package(p) if p.fullname == pkg_name)
                })
            }
        }
        _ => false,
    };
    let target_module = if in_java_base_exports {
        ctx.symtab.java_base
    } else {
        current_module
    };

    ctx.symtab.enter_class(
        target_module,
        flatname,
        &mut ctx.names,
        &mut ctx.types,
        &mut ctx.syms,
        &mut ctx.scopes,
    )
}

/// Enter a member class under `owner` (`Symtab.enterClass(ModuleSymbol, Name, TypeSymbol)`),
/// reassigning `owner`, `name`, and `fullname` if the class was previously entered by flatname.
fn enter_member_class(
    ctx: &mut CompilerContext<'_>,
    msym: SymId,
    name: NameId,
    owner: SymId,
) -> SymId {
    let flatname = form_flat_name(ctx, name, owner);
    let existing = ctx
        .symtab
        .classes
        .get(&(msym, flatname))
        .or_else(|| ctx.symtab.classes.get(&(ctx.symtab.java_base, flatname)))
        .copied();

    if let Some(c) = existing {
        let old_owner = ctx.syms[c].owner;
        let owner_is_class = ctx.syms[owner].kind == Kind::Typ;
        let old_owner_is_pkg = old_owner.is_some_and(|o| ctx.syms[o].kind == Kind::Pck);
        if (ctx.syms[c].name != name || old_owner != Some(owner))
            && owner_is_class
            && old_owner_is_pkg
            && (ctx.syms[c].flags & flags::FROM_SOURCE) == 0
        {
            if let Some(old_pkg) = old_owner
                && let Some(pscope) = symbol_members_scope(ctx, old_pkg)
            {
                let old_name = ctx.syms[c].name;
                ctx.scopes.remove(pscope, old_name, c);
            }
            ctx.syms[c].name = name;
            ctx.syms[c].owner = Some(owner);
            let fullname = form_full_name(ctx, name, owner);
            if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
                cd.fullname = fullname;
            }
        }
        return c;
    }

    let fullname = form_full_name(ctx, name, owner);
    let csym = alloc_lazy_class(ctx, name, fullname, flatname, owner);
    let owner_mod = module_of_symbol(ctx, owner);
    ctx.symtab.classes.insert((owner_mod, flatname), csym);
    csym
}

fn enter_module(ctx: &mut CompilerContext<'_>, name: NameId) -> SymId {
    if let Some(&existing) = ctx.symtab.modules.get(&name) {
        return existing;
    }
    let mtype = ctx.types.alloc(TypeData {
        tag: TypeTag::Module,
        tsym: None,
        metadata: TypeMetadata::default(),
        kind: TypeKind::Module,
    });
    let msym = ctx.syms.alloc(SymData {
        kind: Kind::Mdl,
        flags: 0,
        name,
        owner: None,
        ty: mtype,
        erasure_field: None,
        completer: Completer::Modules,
        metadata: SymbolMetadata::default(),
        detail: SymKind::Module(ModuleSymData::default()),
    });
    ctx.types[mtype].tsym = Some(msym);
    ctx.symtab.modules.insert(name, msym);
    msym
}

fn form_flat_name(ctx: &mut CompilerContext<'_>, name: NameId, owner: SymId) -> NameId {
    match &ctx.syms[owner].detail {
        SymKind::Class(cd) => {
            let base = cd.flatname;
            ctx.names.append_sep(base, '$', name)
        }
        SymKind::Package(pd) => {
            let base = pd.fullname;
            ctx.names.append_sep(base, '.', name)
        }
        _ => name,
    }
}

fn form_full_name(ctx: &mut CompilerContext<'_>, name: NameId, owner: SymId) -> NameId {
    match &ctx.syms[owner].detail {
        SymKind::Class(cd) => {
            let base = cd.fullname;
            if base == ctx.names.empty {
                name
            } else {
                ctx.names.append_sep(base, '.', name)
            }
        }
        SymKind::Package(pd) => {
            let base = pd.fullname;
            ctx.names.append_sep(base, '.', name)
        }
        _ => name,
    }
}

fn module_of_symbol(ctx: &CompilerContext<'_>, sym: SymId) -> SymId {
    let mut cur = Some(sym);
    while let Some(s) = cur {
        match &ctx.syms[s].detail {
            SymKind::Module(_) => return s,
            SymKind::Package(p) => {
                if let Some(m) = p.modle {
                    return m;
                }
                return ctx.symtab.unnamed_module;
            }
            _ => cur = ctx.syms[s].owner,
        }
    }
    ctx.symtab.unnamed_module
}

fn symbol_members_scope(ctx: &CompilerContext<'_>, sym: SymId) -> Option<ScopeId> {
    match &ctx.syms[sym].detail {
        SymKind::Class(cd) => cd.members_field,
        SymKind::Package(pd) => pd.members_field,
        _ => None,
    }
}

/// Non-completing erasure of a `ClassSymbol` (`ClassSymbol.erasure(Types)`).
fn erasure_of_class(ctx: &mut CompilerContext<'_>, csym: SymId) -> TypeId {
    if let Some(er) = ctx.syms[csym].erasure_field {
        return er;
    }
    let cty = ctx.syms[csym].ty;
    let outer_erasure = match &ctx.types[cty].kind {
        TypeKind::Class(ct) if ctx.types[ct.outer_field].tag == TypeTag::Class => {
            match ctx.types[ct.outer_field].tsym {
                Some(outer_sym) => erasure_of_class(ctx, outer_sym),
                None => ctx.symtab.no_type,
            }
        }
        _ => ctx.symtab.no_type,
    };
    let er = ctx.types.alloc(TypeData {
        tag: TypeTag::Class,
        tsym: Some(csym),
        metadata: TypeMetadata::default(),
        kind: TypeKind::Class(ClassTypeData {
            outer_field: outer_erasure,
            typarams_field: Vec::new(),
            allparams_field: None,
            supertype_field: None,
            interfaces_field: None,
            all_interfaces_field: None,
            is_erased: true,
            is_intersection: false,
            is_union: false,
            alternatives: Vec::new(),
        }),
    });
    ctx.syms[csym].erasure_field = Some(er);
    er
}

fn has_outer_instance(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    let ty = ctx.syms[sym].ty;
    matches!(
        &ctx.types[ty].kind,
        TypeKind::Class(ct) if ctx.types[ct.outer_field].tag == TypeTag::Class
    )
}

fn is_directly_or_indirectly_local(ctx: &CompilerContext<'_>, mut sym: SymId) -> bool {
    while let Some(owner) = ctx.syms[sym].owner {
        match ctx.syms[owner].kind {
            Kind::Mth | Kind::Var => return true,
            Kind::Pck | Kind::Mdl => return false,
            _ => sym = owner,
        }
    }
    false
}

fn method_param_types(ctx: &CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    match &ctx.types[ty].kind {
        TypeKind::Method(mt) => mt.argtypes.clone(),
        TypeKind::ForAll { qtype, .. } => method_param_types(ctx, *qtype),
        _ => Vec::new(),
    }
}

fn method_return_type(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    match &ctx.types[ty].kind {
        TypeKind::Method(mt) => mt.restype,
        TypeKind::ForAll { qtype, .. } => method_return_type(ctx, *qtype),
        _ => ctx.symtab.no_type,
    }
}

fn method_thrown_types(ctx: &CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    match &ctx.types[ty].kind {
        TypeKind::Method(mt) => mt.thrown.clone(),
        TypeKind::ForAll { qtype, .. } => method_thrown_types(ctx, *qtype),
        _ => Vec::new(),
    }
}

fn set_method_thrown(ctx: &mut CompilerContext<'_>, ty: TypeId, thrown: Vec<TypeId>) {
    let target = match &ctx.types[ty].kind {
        TypeKind::ForAll { qtype, .. } => *qtype,
        _ => ty,
    };
    if let TypeKind::Method(mt) = &mut ctx.types[target].kind {
        mt.thrown = thrown;
    }
}

// =========================================================================
// Unit Tests Against Real JDK 25
// =========================================================================

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jolt_classpath::ClassPath;

    use super::*;

    fn jdk_classpath() -> ClassPath {
        let java_home =
            std::env::var("JAVA_HOME").expect("JAVA_HOME must be set to JDK 25 for tests");
        ClassPath::new(&PathBuf::from(java_home), &[]).expect("failed to open JDK classpath")
    }

    fn find_methods(ctx: &CompilerContext<'_>, c: SymId, name: &str) -> Vec<SymId> {
        let scope = symbol_members_scope(ctx, c).expect("class should have members scope");
        ctx.scopes
            .local_symbols(scope)
            .into_iter()
            .filter(|&s| {
                ctx.syms[s].kind == Kind::Mth && ctx.names.as_str(ctx.syms[s].name) == name
            })
            .collect()
    }

    fn find_field(ctx: &CompilerContext<'_>, c: SymId, name: &str) -> Option<SymId> {
        let scope = symbol_members_scope(ctx, c)?;
        ctx.scopes
            .local_symbols(scope)
            .into_iter()
            .find(|&s| ctx.syms[s].kind == Kind::Var && ctx.names.as_str(ctx.syms[s].name) == name)
    }

    #[test]
    fn load_java_lang_object() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let obj = load_class_by_flatname(&mut ctx, "java.lang.Object").expect("Object should load");
        assert_eq!(Some(obj), ctx.types[ctx.symtab.object_type].tsym);
        assert_ne!(ctx.syms[obj].flags & flags::PUBLIC, 0);
        assert_ne!(ctx.syms[obj].flags & flags::CLASS_SEEN, 0);
        assert_eq!(ctx.syms[obj].flags & flags::INTERFACE, 0);

        let obj_ty = ctx.syms[obj].ty;
        match &ctx.types[obj_ty].kind {
            TypeKind::Class(ct) => {
                assert_eq!(ct.supertype_field, Some(ctx.symtab.no_type));
                assert_eq!(ct.interfaces_field.as_deref(), Some(&[][..]));
            }
            other => panic!("expected ClassType, got {other:?}"),
        }

        if let SymKind::Class(cd) = &ctx.syms[obj].detail {
            assert_eq!(cd.sourcefile.as_deref(), Some("Object.java"));
        }

        // Check `equals(Object) -> boolean`
        let equals_mths = find_methods(&ctx, obj, "equals");
        assert_eq!(equals_mths.len(), 1);
        let eq = equals_mths[0];
        let eq_params = method_param_types(&ctx, ctx.syms[eq].ty);
        assert_eq!(eq_params.len(), 1);
        assert_eq!(ctx.types[eq_params[0]].tsym, Some(obj));
        assert_eq!(
            ctx.types[method_return_type(&ctx, ctx.syms[eq].ty)].tag,
            TypeTag::Boolean
        );

        // Check `getClass() -> Class<?>`
        let get_class = find_methods(&ctx, obj, "getClass")[0];
        let ret = method_return_type(&ctx, ctx.syms[get_class].ty);
        assert_eq!(ctx.types[ret].tsym, ctx.types[ctx.symtab.class_type].tsym);
        match &ctx.types[ret].kind {
            TypeKind::Class(ct) => {
                assert_eq!(ct.typarams_field.len(), 1);
                assert!(matches!(
                    ctx.types[ct.typarams_field[0]].kind,
                    TypeKind::Wildcard {
                        kind: BoundKind::Unbound,
                        ..
                    }
                ));
            }
            other => panic!("expected Class<?>, got {other:?}"),
        }

        // Check `finalize()` is `@Deprecated`
        let finalize = find_methods(&ctx, obj, "finalize")[0];
        assert_ne!(ctx.syms[finalize].flags & flags::DEPRECATED, 0);
        assert_ne!(ctx.syms[finalize].flags & flags::DEPRECATED_ANNOTATION, 0);
    }

    #[test]
    fn load_java_lang_string() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let str_sym =
            load_class_by_flatname(&mut ctx, "java.lang.String").expect("String should load");
        assert_eq!(Some(str_sym), ctx.types[ctx.symtab.string_type].tsym);
        assert_ne!(ctx.syms[str_sym].flags & flags::PUBLIC, 0);
        assert_ne!(ctx.syms[str_sym].flags & flags::FINAL, 0);

        let str_ty = ctx.syms[str_sym].ty;
        match &ctx.types[str_ty].kind {
            TypeKind::Class(ct) => {
                let super_ty = ct.supertype_field.expect("supertype set");
                assert_eq!(
                    ctx.types[super_ty].tsym,
                    ctx.types[ctx.symtab.object_type].tsym
                );
                let ifaces = ct.interfaces_field.as_ref().expect("interfaces set");
                // String implements Comparable<String>
                let comparable = ifaces.iter().find(|&&itf| {
                    ctx.types[itf].tsym == ctx.types[ctx.symtab.comparable_type].tsym
                });
                let &comparable = comparable.expect("String should implement Comparable<String>");
                match &ctx.types[comparable].kind {
                    TypeKind::Class(cct) => {
                        assert_eq!(cct.typarams_field.len(), 1);
                        assert_eq!(ctx.types[cct.typarams_field[0]].tsym, Some(str_sym));
                    }
                    other => panic!("expected parameterized Comparable, got {other:?}"),
                }
            }
            other => panic!("expected ClassType, got {other:?}"),
        }

        // Check `CASE_INSENSITIVE_ORDER` generic field `Comparator<String>`
        let field =
            find_field(&ctx, str_sym, "CASE_INSENSITIVE_ORDER").expect("CASE_INSENSITIVE_ORDER");
        assert_ne!(
            ctx.syms[field].flags & (flags::PUBLIC | flags::STATIC | flags::FINAL),
            0
        );
        match &ctx.types[ctx.syms[field].ty].kind {
            TypeKind::Class(ct) => {
                assert_eq!(ct.typarams_field.len(), 1);
                assert_eq!(ctx.types[ct.typarams_field[0]].tsym, Some(str_sym));
            }
            other => panic!("expected Comparator<String>, got {other:?}"),
        }

        // Check `format` varargs flag
        let format_mths = find_methods(&ctx, str_sym, "format");
        assert!(!format_mths.is_empty());
        assert!(
            format_mths
                .iter()
                .all(|&m| (ctx.syms[m].flags & flags::VARARGS) != 0)
        );
    }

    #[test]
    fn load_java_util_list() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let list = load_class_by_flatname(&mut ctx, "java.util.List").expect("List should load");
        assert_ne!(ctx.syms[list].flags & flags::PUBLIC, 0);
        assert_ne!(ctx.syms[list].flags & flags::INTERFACE, 0);
        assert_ne!(ctx.syms[list].flags & flags::ABSTRACT, 0);

        let list_ty = ctx.syms[list].ty;
        let e_tvar = match &ctx.types[list_ty].kind {
            TypeKind::Class(ct) => {
                assert_eq!(ct.typarams_field.len(), 1);
                let tv = ct.typarams_field[0];
                assert_eq!(ctx.types[tv].tag, TypeTag::TypeVar);
                let tv_sym = ctx.types[tv].tsym.expect("type var sym");
                assert_eq!(ctx.names.as_str(ctx.syms[tv_sym].name), "E");
                tv
            }
            other => panic!("expected ClassType, got {other:?}"),
        };

        // `get(int) -> E`
        let get_mth = find_methods(&ctx, list, "get")[0];
        assert_eq!(method_return_type(&ctx, ctx.syms[get_mth].ty), e_tvar);

        // `default void sort(Comparator<? super E>)`
        let sort_mth = find_methods(&ctx, list, "sort")[0];
        assert_ne!(ctx.syms[sort_mth].flags & flags::DEFAULT, 0);
        let sort_params = method_param_types(&ctx, ctx.syms[sort_mth].ty);
        assert_eq!(sort_params.len(), 1);
        match &ctx.types[sort_params[0]].kind {
            TypeKind::Class(ct) => {
                assert_eq!(ct.typarams_field.len(), 1);
                match ctx.types[ct.typarams_field[0]].kind {
                    TypeKind::Wildcard {
                        ty,
                        kind: BoundKind::Super,
                        ..
                    } => assert_eq!(ty, e_tvar),
                    ref other => panic!("expected ? super E, got {other:?}"),
                }
            }
            other => panic!("expected Comparator<? super E>, got {other:?}"),
        }

        // `<T> T[] toArray(T[])`
        let to_array = find_methods(&ctx, list, "toArray")
            .into_iter()
            .find(|&m| ctx.types[ctx.syms[m].ty].tag == TypeTag::ForAll)
            .expect("generic toArray method");
        match &ctx.types[ctx.syms[to_array].ty].kind {
            TypeKind::ForAll { tvars, qtype } => {
                assert_eq!(tvars.len(), 1);
                let t_var = tvars[0];
                let ret = method_return_type(&ctx, *qtype);
                assert!(
                    matches!(ctx.types[ret].kind, TypeKind::Array { elemtype } if elemtype == t_var)
                );
            }
            other => panic!("expected ForAll, got {other:?}"),
        }
    }

    #[test]
    fn load_java_util_map_entry() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let entry =
            load_class_by_flatname(&mut ctx, "java.util.Map$Entry").expect("Map$Entry should load");
        let map = load_class_by_flatname(&mut ctx, "java.util.Map").expect("Map should load");

        // InnerClasses properly linked `Entry` to enclosing `Map`
        assert_eq!(ctx.syms[entry].owner, Some(map));
        assert_eq!(ctx.names.as_str(ctx.syms[entry].name), "Entry");
        assert_ne!(ctx.syms[entry].flags & flags::PUBLIC, 0);
        assert_ne!(ctx.syms[entry].flags & flags::STATIC, 0);
        assert_ne!(ctx.syms[entry].flags & flags::INTERFACE, 0);
        if let SymKind::Class(cd) = &ctx.syms[entry].detail {
            assert_eq!(ctx.names.as_str(cd.fullname), "java.util.Map.Entry");
            assert_eq!(ctx.names.as_str(cd.flatname), "java.util.Map$Entry");
        }

        // `Entry` is entered in `Map`'s member scope
        let map_scope = symbol_members_scope(&ctx, map).expect("Map scope");
        let entry_name = ctx.names.from_str("Entry");
        assert_eq!(ctx.scopes.find_first(map_scope, entry_name), Some(entry));

        // Type parameters `[K, V]`
        let (k_var, v_var) = match &ctx.types[ctx.syms[entry].ty].kind {
            TypeKind::Class(ct) => {
                assert_eq!(ct.typarams_field.len(), 2);
                (ct.typarams_field[0], ct.typarams_field[1])
            }
            other => panic!("expected ClassType, got {other:?}"),
        };
        let get_key = find_methods(&ctx, entry, "getKey")[0];
        let get_val = find_methods(&ctx, entry, "getValue")[0];
        assert_eq!(method_return_type(&ctx, ctx.syms[get_key].ty), k_var);
        assert_eq!(method_return_type(&ctx, ctx.syms[get_val].ty), v_var);

        // `comparingByKey()` has bounded type parameter `K extends Comparable<? super K>`
        let cmp_by_key = find_methods(&ctx, entry, "comparingByKey")
            .into_iter()
            .find(|&m| method_param_types(&ctx, ctx.syms[m].ty).is_empty())
            .expect("zero-arg comparingByKey");
        match &ctx.types[ctx.syms[cmp_by_key].ty].kind {
            TypeKind::ForAll { tvars, .. } => {
                assert_eq!(tvars.len(), 2);
                match ctx.types[tvars[0]].kind {
                    TypeKind::TypeVar {
                        bound: Some(bound_ty),
                        ..
                    } => {
                        assert_eq!(
                            ctx.types[bound_ty].tsym,
                            ctx.types[ctx.symtab.comparable_type].tsym
                        );
                    }
                    ref other => panic!("expected bounded TypeVar, got {other:?}"),
                }
            }
            other => panic!("expected ForAll, got {other:?}"),
        }
    }

    #[test]
    fn load_java_lang_record_and_sealed_and_nest() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let rec = load_class_by_flatname(&mut ctx, "java.lang.Record").expect("Record should load");
        assert_eq!(Some(rec), ctx.types[ctx.symtab.record_type].tsym);
        assert_ne!(ctx.syms[rec].flags & flags::PUBLIC, 0);
        assert_ne!(ctx.syms[rec].flags & flags::ABSTRACT, 0);
        assert!(!find_methods(&ctx, rec, "equals").is_empty());
        assert!(!find_methods(&ctx, rec, "hashCode").is_empty());
        assert!(!find_methods(&ctx, rec, "toString").is_empty());

        // Sealed interface in JDK 25: `java.lang.constant.ConstantDesc`
        let cdesc = load_class_by_flatname(&mut ctx, "java.lang.constant.ConstantDesc")
            .expect("ConstantDesc should load");
        assert_ne!(ctx.syms[cdesc].flags & flags::SEALED, 0);
        if let SymKind::Class(cd) = &ctx.syms[cdesc].detail {
            assert!(
                !cd.permitted.is_empty(),
                "ConstantDesc must have permitted subclasses"
            );
        }

        // NestHost / NestMembers: `java.lang.invoke.MethodHandles` and `MethodHandles$Lookup`
        let mh = load_class_by_flatname(&mut ctx, "java.lang.invoke.MethodHandles")
            .expect("MethodHandles should load");
        let lookup = load_class_by_flatname(&mut ctx, "java.lang.invoke.MethodHandles$Lookup")
            .expect("MethodHandles$Lookup should load");
        if let SymKind::Class(cd) = &ctx.syms[mh].detail {
            assert!(cd.nest_members.contains(&lookup));
        }
        if let SymKind::Class(cd) = &ctx.syms[lookup].detail {
            assert_eq!(cd.nest_host, Some(mh));
        }
    }

    #[test]
    fn load_java_lang_deprecated() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let dep = load_class_by_flatname(&mut ctx, "java.lang.Deprecated")
            .expect("Deprecated should load");
        assert_eq!(Some(dep), ctx.types[ctx.symtab.deprecated_type].tsym);
        assert_ne!(ctx.syms[dep].flags & flags::ANNOTATION, 0);

        let meta = match &ctx.syms[dep].detail {
            SymKind::Class(cd) => cd
                .annotation_type_metadata
                .as_ref()
                .expect("Deprecated should have AnnotationTypeMeta"),
            _ => panic!("expected ClassSymData"),
        };
        assert_eq!(meta.retention, Some(RetentionPolicy::Runtime));
        assert!(meta.documented);
        assert!(!meta.inherited);
        assert!(meta.targets.contains(&ctx.names.elem_method));
        assert!(meta.targets.contains(&ctx.names.elem_type));
        assert!(meta.targets.contains(&ctx.names.elem_field));

        // AnnotationDefault values on `since()` -> "" and `forRemoval()` -> false (0)
        let since = find_methods(&ctx, dep, "since")[0];
        if let SymKind::Method(md) = &ctx.syms[since].detail {
            assert!(matches!(
                md.default_value,
                Some(Attribute::Constant {
                    value: ConstValue::String(ref s),
                    ..
                }) if s.is_empty()
            ));
        }
        let for_removal = find_methods(&ctx, dep, "forRemoval")[0];
        if let SymKind::Method(md) = &ctx.syms[for_removal].detail {
            assert!(matches!(
                md.default_value,
                Some(Attribute::Constant {
                    value: ConstValue::Int(0),
                    ..
                })
            ));
        }
    }

    #[test]
    fn load_lambda_metafactory() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let lmf = load_class_by_flatname(&mut ctx, "java.lang.invoke.LambdaMetafactory")
            .expect("LambdaMetafactory should load");
        assert_eq!(
            Some(lmf),
            ctx.types[ctx.symtab.lambda_metafactory_type].tsym
        );

        // ConstantValue fields
        let flag_ser = find_field(&ctx, lmf, "FLAG_SERIALIZABLE").expect("FLAG_SERIALIZABLE");
        let flag_markers = find_field(&ctx, lmf, "FLAG_MARKERS").expect("FLAG_MARKERS");
        let flag_bridges = find_field(&ctx, lmf, "FLAG_BRIDGES").expect("FLAG_BRIDGES");
        for (sym, expected) in [(flag_ser, 1), (flag_markers, 2), (flag_bridges, 4)] {
            if let SymKind::Var(vd) = &ctx.syms[sym].detail {
                assert_eq!(vd.const_value, Some(ConstValue::Int(expected)));
            }
        }

        // `metafactory` throws `LambdaConversionException`
        let mf = find_methods(&ctx, lmf, "metafactory")[0];
        let thrown = method_thrown_types(&ctx, ctx.syms[mf].ty);
        assert_eq!(thrown.len(), 1);
        let thrown_sym = ctx.types[thrown[0]].tsym.expect("thrown class sym");
        if let SymKind::Class(cd) = &ctx.syms[thrown_sym].detail {
            assert_eq!(
                ctx.names.as_str(cd.flatname),
                "java.lang.invoke.LambdaConversionException"
            );
        }
    }

    #[test]
    fn missing_class_and_package_completion() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        // Absent class returns None without panicking.
        assert_eq!(
            load_class_by_flatname(&mut ctx, "no.such.pkg.DoesNotExist"),
            None
        );

        // Package completion sets EXISTS and populates classes in scope.
        let pkg_name = ctx.names.java_lang;
        let pkg = ctx.symtab.enter_package(
            ctx.symtab.java_base,
            pkg_name,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        ctx.complete(pkg);
        assert_ne!(ctx.syms[pkg].flags & flags::EXISTS, 0);
        let pscope = symbol_members_scope(&ctx, pkg).expect("java.lang scope");
        let obj_name = ctx.names.from_str("Object");
        let str_name = ctx.names.from_str("String");
        assert!(ctx.scopes.find_first(pscope, obj_name).is_some());
        assert!(ctx.scopes.find_first(pscope, str_name).is_some());
    }

    #[test]
    fn signature_parser_handles_nested_and_intersection_bounds() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);
        let owner = ctx.symtab.predef_class;
        let jb = ctx.symtab.java_base;
        let mut state = ReaderState::new(&mut ctx, owner, jb);

        // Intersection bound with class + interface + throws typevar
        let sig = b"<T:Ljava/lang/Number;:Ljava/lang/Comparable<TT;>;E:Ljava/lang/Throwable;>(Lpkg/Outer<TT;>.Inner<+Ljava/lang/Object;>;)V^TE;";
        let ty = parse_sig_type(&mut ctx, &mut state, sig).expect("signature should parse");
        match &ctx.types[ty].kind {
            TypeKind::ForAll { tvars, qtype } => {
                assert_eq!(tvars.len(), 2);
                // T has intersection bound Number & Comparable<T>
                let t_bound = match ctx.types[tvars[0]].kind {
                    TypeKind::TypeVar { bound: Some(b), .. } => b,
                    ref other => panic!("expected TypeVar, got {other:?}"),
                };
                match &ctx.types[t_bound].kind {
                    TypeKind::Class(ct) => {
                        assert!(ct.is_intersection);
                        assert!(ct.supertype_field.is_some());
                        assert_eq!(ct.interfaces_field.as_ref().map(Vec::len), Some(1));
                    }
                    other => panic!("expected intersection ClassType, got {other:?}"),
                }

                // Parameter is Outer<T>.Inner<? extends Object>
                let params = method_param_types(&ctx, *qtype);
                assert_eq!(params.len(), 1);
                match &ctx.types[params[0]].kind {
                    TypeKind::Class(inner_ct) => {
                        assert_eq!(ctx.types[inner_ct.outer_field].tag, TypeTag::Class);
                        assert_eq!(inner_ct.typarams_field.len(), 1);
                        assert!(matches!(
                            ctx.types[inner_ct.typarams_field[0]].kind,
                            TypeKind::Wildcard {
                                kind: BoundKind::Extends,
                                ..
                            }
                        ));
                    }
                    other => panic!("expected nested ClassType, got {other:?}"),
                }

                // Thrown typevar E has flags::THROWS
                let e_sym = ctx.types[tvars[1]].tsym.expect("E sym");
                assert_ne!(ctx.syms[e_sym].flags & flags::THROWS, 0);
            }
            other => panic!("expected ForAll, got {other:?}"),
        }

        // Interface-only intersection bound (`::I1;:I2;`) has Object supertype + 2 interfaces
        let iface_sig = b"<U::Ljava/io/Serializable;:Ljava/lang/Cloneable;>()TU;";
        let iface_ty =
            parse_sig_type(&mut ctx, &mut state, iface_sig).expect("interface bound sig");
        match &ctx.types[iface_ty].kind {
            TypeKind::ForAll { tvars, .. } => {
                let u_bound = match ctx.types[tvars[0]].kind {
                    TypeKind::TypeVar { bound: Some(b), .. } => b,
                    ref other => panic!("expected TypeVar, got {other:?}"),
                };
                match &ctx.types[u_bound].kind {
                    TypeKind::Class(ct) => {
                        assert!(ct.is_intersection);
                        assert_eq!(ct.supertype_field, Some(ctx.symtab.object_type));
                        assert_eq!(ct.interfaces_field.as_ref().map(Vec::len), Some(2));
                    }
                    other => panic!("expected intersection ClassType, got {other:?}"),
                }
            }
            other => panic!("expected ForAll, got {other:?}"),
        }
    }

    #[test]
    fn load_method_handle_signature_polymorphic() {
        let mut cp = jdk_classpath();
        let mut ctx = CompilerContext::new(&mut cp);

        let mh = load_class_by_flatname(&mut ctx, "java.lang.invoke.MethodHandle")
            .expect("MethodHandle should load");
        let invoke = find_methods(&ctx, mh, "invoke")[0];
        let invoke_exact = find_methods(&ctx, mh, "invokeExact")[0];
        assert_ne!(ctx.syms[invoke].flags & flags::SIGNATURE_POLYMORPHIC, 0);
        assert_ne!(
            ctx.syms[invoke_exact].flags & flags::SIGNATURE_POLYMORPHIC,
            0
        );
    }
}
