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
// Rust port of OpenJDK javac 25.0.3 code/Symtab.java.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Symtab.java builtin symbol and type table"
)]

use hashbrown::HashMap;

use crate::code::{
    ClassSymData, Completer, Kind, ModuleSymData, PackageSymData, ScopeArena, SymArena, SymData,
    SymId, SymKind, TypeArena, TypeData, TypeId, TypeKind, TypeMetadata, TypeTag, VarSymData,
    flags,
};
use crate::util::{NameId, Names};

/// Predefined types, packages, modules, classes, and operators (`code/Symtab.java`).
pub(crate) struct Symtab {
    // Primitive and special types
    pub(crate) byte_type: TypeId,
    pub(crate) char_type: TypeId,
    pub(crate) short_type: TypeId,
    pub(crate) int_type: TypeId,
    pub(crate) long_type: TypeId,
    pub(crate) float_type: TypeId,
    pub(crate) double_type: TypeId,
    pub(crate) boolean_type: TypeId,
    pub(crate) bot_type: TypeId,
    pub(crate) void_type: TypeId,
    pub(crate) no_type: TypeId,
    pub(crate) unknown_type: TypeId,
    pub(crate) err_type: TypeId,

    // Special builtin symbols
    pub(crate) root_package: SymId,
    pub(crate) no_module: SymId,
    pub(crate) unnamed_module: SymId,
    pub(crate) java_base: SymId,
    pub(crate) unnamed_package: SymId,
    pub(crate) no_symbol: SymId,
    pub(crate) err_symbol: SymId,
    pub(crate) unknown_symbol: SymId,
    pub(crate) predef_class: SymId,
    pub(crate) array_class: SymId,
    pub(crate) bound_class: SymId,
    pub(crate) method_class: SymId,
    pub(crate) length_var: SymId,
    pub(crate) array_clone_method: SymId,

    // Standard library class types (lazily completed via ClassFinder)
    pub(crate) object_type: TypeId,
    pub(crate) class_type: TypeId,
    pub(crate) string_type: TypeId,
    pub(crate) string_buffer_type: TypeId,
    pub(crate) string_builder_type: TypeId,
    pub(crate) cloneable_type: TypeId,
    pub(crate) serializable_type: TypeId,
    pub(crate) throwable_type: TypeId,
    pub(crate) error_type: TypeId,
    pub(crate) exception_type: TypeId,
    pub(crate) runtime_exception_type: TypeId,
    pub(crate) class_not_found_exception_type: TypeId,
    pub(crate) no_class_def_found_error_type: TypeId,
    pub(crate) assertion_error_type: TypeId,
    pub(crate) incompatible_class_change_error_type: TypeId,
    pub(crate) match_exception_type: TypeId,
    pub(crate) no_such_field_error_type: TypeId,
    pub(crate) enum_type: TypeId,
    pub(crate) record_type: TypeId,
    pub(crate) annotation_type: TypeId,
    pub(crate) auto_closeable_type: TypeId,
    pub(crate) iterable_type: TypeId,
    pub(crate) iterator_type: TypeId,
    pub(crate) comparable_type: TypeId,
    pub(crate) override_type: TypeId,
    pub(crate) deprecated_type: TypeId,
    pub(crate) suppress_warnings_type: TypeId,
    pub(crate) functional_interface_type: TypeId,
    pub(crate) safe_varargs_type: TypeId,
    pub(crate) retention_type: TypeId,
    pub(crate) target_type: TypeId,
    pub(crate) repeatable_type: TypeId,
    pub(crate) documented_type: TypeId,
    pub(crate) inherited_type: TypeId,
    pub(crate) objects_type: TypeId,
    pub(crate) serialized_lambda_type: TypeId,
    pub(crate) method_handle_type: TypeId,
    pub(crate) method_handles_lookup_type: TypeId,
    pub(crate) method_type_type: TypeId,
    pub(crate) call_site_type: TypeId,
    pub(crate) lambda_metafactory_type: TypeId,
    pub(crate) string_concat_factory_type: TypeId,
    pub(crate) object_methods_type: TypeId,
    pub(crate) switch_bootstraps_type: TypeId,
    pub(crate) constant_bootstraps_type: TypeId,
    pub(crate) enum_desc_type: TypeId,
    pub(crate) class_desc_type: TypeId,

    // Boxed primitive class types
    pub(crate) boxed_byte_type: TypeId,
    pub(crate) boxed_char_type: TypeId,
    pub(crate) boxed_short_type: TypeId,
    pub(crate) boxed_int_type: TypeId,
    pub(crate) boxed_long_type: TypeId,
    pub(crate) boxed_float_type: TypeId,
    pub(crate) boxed_double_type: TypeId,
    pub(crate) boxed_boolean_type: TypeId,
    pub(crate) boxed_void_type: TypeId,

    /// All packages indexed by `(module_sym, full_package_name)` (`packages`).
    pub(crate) packages: HashMap<(SymId, NameId), SymId>,
    /// All classes indexed by `(module_sym, flatname)` (`classes`).
    pub(crate) classes: HashMap<(SymId, NameId), SymId>,
    /// All modules indexed by module name (`modules`).
    pub(crate) modules: HashMap<NameId, SymId>,
}

impl Symtab {
    #[expect(
        clippy::too_many_lines,
        reason = "1:1 initialization of javac Symtab.java"
    )]
    pub(crate) fn new(
        names: &mut Names,
        types: &mut TypeArena,
        syms: &mut SymArena,
        scopes: &mut ScopeArena,
    ) -> Self {
        let byte_type = types.alloc_primitive(TypeTag::Byte);
        let char_type = types.alloc_primitive(TypeTag::Char);
        let short_type = types.alloc_primitive(TypeTag::Short);
        let int_type = types.alloc_primitive(TypeTag::Int);
        let long_type = types.alloc_primitive(TypeTag::Long);
        let float_type = types.alloc_primitive(TypeTag::Float);
        let double_type = types.alloc_primitive(TypeTag::Double);
        let boolean_type = types.alloc_primitive(TypeTag::Boolean);

        let void_type = types.alloc(TypeData {
            tag: TypeTag::Void,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::Void,
        });
        let bot_type = types.alloc(TypeData {
            tag: TypeTag::Bot,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::Bottom,
        });
        let no_type = types.alloc(TypeData {
            tag: TypeTag::None,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::NoType,
        });
        let unknown_type = types.alloc(TypeData {
            tag: TypeTag::None,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::NoType,
        });

        // Root package
        let root_pkg_type = types.alloc(TypeData {
            tag: TypeTag::Package,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::Package,
        });
        let root_package = syms.alloc(SymData {
            kind: Kind::Pck,
            flags: flags::EXISTS,
            name: names.empty,
            owner: None,
            ty: root_pkg_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Package(PackageSymData {
                members_field: None,
                fullname: names.empty,
                package_info: None,
                modle: None,
                is_root: true,
            }),
        });
        types[root_pkg_type].tsym = Some(root_package);
        let root_scope = scopes.create_writeable(root_package, None);
        if let SymKind::Package(p) = &mut syms[root_package].detail {
            p.members_field = Some(root_scope);
        }

        // Builtin modules: noModule, unnamedModule, java.base
        let no_module = alloc_module(names.empty, false, true, types, syms);
        let unnamed_module = alloc_module(names.empty, false, true, types, syms);
        let java_base = alloc_module(names.java_base, false, false, types, syms);
        syms[java_base].flags |= flags::SYSTEM_MODULE;

        // Unnamed package inside unnamedModule
        let unnamed_pkg_type = types.alloc(TypeData {
            tag: TypeTag::Package,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::Package,
        });
        let unnamed_package = syms.alloc(SymData {
            kind: Kind::Pck,
            flags: flags::EXISTS,
            name: names.empty,
            owner: Some(root_package),
            ty: unnamed_pkg_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Package(PackageSymData {
                members_field: None,
                fullname: names.empty,
                package_info: None,
                modle: Some(unnamed_module),
                is_root: false,
            }),
        });
        types[unnamed_pkg_type].tsym = Some(unnamed_package);
        let unnamed_scope = scopes.create_writeable(unnamed_package, None);
        if let SymKind::Package(p) = &mut syms[unnamed_package].detail {
            p.members_field = Some(unnamed_scope);
        }

        // Special sentinel symbols
        let no_symbol = syms.alloc(SymData {
            kind: Kind::Nil,
            flags: 0,
            name: names.empty,
            owner: Some(root_package),
            ty: no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::TypeVariable,
        });
        let err_symbol = syms.alloc(SymData {
            kind: Kind::Err,
            flags: flags::PUBLIC | flags::STATIC | flags::ACYCLIC,
            name: names.any,
            owner: Some(root_package),
            ty: no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Class(ClassSymData {
                members_field: None,
                fullname: names.any,
                flatname: names.any,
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
        let err_type = types.alloc_error(err_symbol, None);
        syms[err_symbol].ty = err_type;
        let err_scope = scopes.create_writeable(err_symbol, None);
        if let SymKind::Class(c) = &mut syms[err_symbol].detail {
            c.members_field = Some(err_scope);
        }

        let unknown_symbol = syms.alloc(SymData {
            kind: Kind::Err,
            flags: flags::PUBLIC | flags::STATIC | flags::ACYCLIC,
            name: names.error,
            owner: Some(root_package),
            ty: unknown_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::TypeVariable,
        });

        let predef_class = alloc_builtin_class(
            names.empty,
            root_package,
            flags::PUBLIC | flags::ACYCLIC,
            no_type,
            types,
            syms,
            scopes,
        );
        let array_class = alloc_builtin_class(
            names.array,
            no_symbol,
            flags::PUBLIC | flags::ACYCLIC,
            no_type,
            types,
            syms,
            scopes,
        );
        let bound_class = alloc_builtin_class(
            names.bound,
            no_symbol,
            flags::PUBLIC | flags::ACYCLIC,
            no_type,
            types,
            syms,
            scopes,
        );
        let method_class = alloc_builtin_class(
            names.method,
            no_symbol,
            flags::PUBLIC | flags::ACYCLIC,
            no_type,
            types,
            syms,
            scopes,
        );

        // `Array.length` field
        let length_var = syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::PUBLIC | flags::FINAL,
            name: names.length,
            owner: Some(array_class),
            ty: int_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData::default()),
        });
        if let SymKind::Class(c) = &syms[array_class].detail
            && let Some(scope) = c.members_field
        {
            scopes.enter(scope, names.length, length_var);
        }

        let mut symtab = Self {
            byte_type,
            char_type,
            short_type,
            int_type,
            long_type,
            float_type,
            double_type,
            boolean_type,
            bot_type,
            void_type,
            no_type,
            unknown_type,
            err_type,
            root_package,
            no_module,
            unnamed_module,
            java_base,
            unnamed_package,
            no_symbol,
            err_symbol,
            unknown_symbol,
            predef_class,
            array_class,
            bound_class,
            method_class,
            length_var,
            array_clone_method: no_symbol,
            object_type: no_type,
            class_type: no_type,
            string_type: no_type,
            string_buffer_type: no_type,
            string_builder_type: no_type,
            cloneable_type: no_type,
            serializable_type: no_type,
            throwable_type: no_type,
            error_type: no_type,
            exception_type: no_type,
            runtime_exception_type: no_type,
            class_not_found_exception_type: no_type,
            no_class_def_found_error_type: no_type,
            assertion_error_type: no_type,
            incompatible_class_change_error_type: no_type,
            match_exception_type: no_type,
            no_such_field_error_type: no_type,
            enum_type: no_type,
            record_type: no_type,
            annotation_type: no_type,
            auto_closeable_type: no_type,
            iterable_type: no_type,
            iterator_type: no_type,
            comparable_type: no_type,
            override_type: no_type,
            deprecated_type: no_type,
            suppress_warnings_type: no_type,
            functional_interface_type: no_type,
            safe_varargs_type: no_type,
            retention_type: no_type,
            target_type: no_type,
            repeatable_type: no_type,
            documented_type: no_type,
            inherited_type: no_type,
            objects_type: no_type,
            serialized_lambda_type: no_type,
            method_handle_type: no_type,
            method_handles_lookup_type: no_type,
            method_type_type: no_type,
            call_site_type: no_type,
            lambda_metafactory_type: no_type,
            string_concat_factory_type: no_type,
            object_methods_type: no_type,
            switch_bootstraps_type: no_type,
            constant_bootstraps_type: no_type,
            enum_desc_type: no_type,
            class_desc_type: no_type,
            boxed_byte_type: no_type,
            boxed_char_type: no_type,
            boxed_short_type: no_type,
            boxed_int_type: no_type,
            boxed_long_type: no_type,
            boxed_float_type: no_type,
            boxed_double_type: no_type,
            boxed_boolean_type: no_type,
            boxed_void_type: no_type,
            packages: HashMap::new(),
            classes: HashMap::new(),
            modules: HashMap::new(),
        };

        symtab.modules.insert(names.java_base, java_base);
        symtab
            .packages
            .insert((unnamed_module, names.empty), unnamed_package);

        // Enter standard java.base classes (lazily completed by ClassFinder on first use)
        let jb = java_base;
        symtab.object_type =
            symtab.enter_class_str(jb, "java.lang.Object", names, types, syms, scopes);
        symtab.class_type =
            symtab.enter_class_str(jb, "java.lang.Class", names, types, syms, scopes);
        symtab.string_type =
            symtab.enter_class_str(jb, "java.lang.String", names, types, syms, scopes);
        symtab.string_buffer_type =
            symtab.enter_class_str(jb, "java.lang.StringBuffer", names, types, syms, scopes);
        symtab.string_builder_type =
            symtab.enter_class_str(jb, "java.lang.StringBuilder", names, types, syms, scopes);
        symtab.cloneable_type =
            symtab.enter_class_str(jb, "java.lang.Cloneable", names, types, syms, scopes);
        symtab.serializable_type =
            symtab.enter_class_str(jb, "java.io.Serializable", names, types, syms, scopes);
        symtab.throwable_type =
            symtab.enter_class_str(jb, "java.lang.Throwable", names, types, syms, scopes);
        symtab.error_type =
            symtab.enter_class_str(jb, "java.lang.Error", names, types, syms, scopes);
        symtab.exception_type =
            symtab.enter_class_str(jb, "java.lang.Exception", names, types, syms, scopes);
        symtab.runtime_exception_type =
            symtab.enter_class_str(jb, "java.lang.RuntimeException", names, types, syms, scopes);
        symtab.class_not_found_exception_type = symtab.enter_class_str(
            jb,
            "java.lang.ClassNotFoundException",
            names,
            types,
            syms,
            scopes,
        );
        symtab.no_class_def_found_error_type = symtab.enter_class_str(
            jb,
            "java.lang.NoClassDefFoundError",
            names,
            types,
            syms,
            scopes,
        );
        symtab.assertion_error_type =
            symtab.enter_class_str(jb, "java.lang.AssertionError", names, types, syms, scopes);
        symtab.incompatible_class_change_error_type = symtab.enter_class_str(
            jb,
            "java.lang.IncompatibleClassChangeError",
            names,
            types,
            syms,
            scopes,
        );
        symtab.match_exception_type =
            symtab.enter_class_str(jb, "java.lang.MatchException", names, types, syms, scopes);
        symtab.no_such_field_error_type =
            symtab.enter_class_str(jb, "java.lang.NoSuchFieldError", names, types, syms, scopes);
        symtab.enum_type = symtab.enter_class_str(jb, "java.lang.Enum", names, types, syms, scopes);
        symtab.record_type =
            symtab.enter_class_str(jb, "java.lang.Record", names, types, syms, scopes);
        symtab.annotation_type = symtab.enter_class_str(
            jb,
            "java.lang.annotation.Annotation",
            names,
            types,
            syms,
            scopes,
        );
        symtab.auto_closeable_type =
            symtab.enter_class_str(jb, "java.lang.AutoCloseable", names, types, syms, scopes);
        symtab.iterable_type =
            symtab.enter_class_str(jb, "java.lang.Iterable", names, types, syms, scopes);
        symtab.iterator_type =
            symtab.enter_class_str(jb, "java.util.Iterator", names, types, syms, scopes);
        symtab.comparable_type =
            symtab.enter_class_str(jb, "java.lang.Comparable", names, types, syms, scopes);
        symtab.override_type =
            symtab.enter_class_str(jb, "java.lang.Override", names, types, syms, scopes);
        symtab.deprecated_type =
            symtab.enter_class_str(jb, "java.lang.Deprecated", names, types, syms, scopes);
        symtab.suppress_warnings_type =
            symtab.enter_class_str(jb, "java.lang.SuppressWarnings", names, types, syms, scopes);
        symtab.functional_interface_type = symtab.enter_class_str(
            jb,
            "java.lang.FunctionalInterface",
            names,
            types,
            syms,
            scopes,
        );
        symtab.safe_varargs_type =
            symtab.enter_class_str(jb, "java.lang.SafeVarargs", names, types, syms, scopes);
        symtab.retention_type = symtab.enter_class_str(
            jb,
            "java.lang.annotation.Retention",
            names,
            types,
            syms,
            scopes,
        );
        symtab.target_type = symtab.enter_class_str(
            jb,
            "java.lang.annotation.Target",
            names,
            types,
            syms,
            scopes,
        );
        symtab.repeatable_type = symtab.enter_class_str(
            jb,
            "java.lang.annotation.Repeatable",
            names,
            types,
            syms,
            scopes,
        );
        symtab.documented_type = symtab.enter_class_str(
            jb,
            "java.lang.annotation.Documented",
            names,
            types,
            syms,
            scopes,
        );
        symtab.inherited_type = symtab.enter_class_str(
            jb,
            "java.lang.annotation.Inherited",
            names,
            types,
            syms,
            scopes,
        );
        symtab.objects_type =
            symtab.enter_class_str(jb, "java.util.Objects", names, types, syms, scopes);
        symtab.serialized_lambda_type = symtab.enter_class_str(
            jb,
            "java.lang.invoke.SerializedLambda",
            names,
            types,
            syms,
            scopes,
        );
        symtab.method_handle_type = symtab.enter_class_str(
            jb,
            "java.lang.invoke.MethodHandle",
            names,
            types,
            syms,
            scopes,
        );
        symtab.method_handles_lookup_type = symtab.enter_class_str(
            jb,
            "java.lang.invoke.MethodHandles$Lookup",
            names,
            types,
            syms,
            scopes,
        );
        symtab.method_type_type = symtab.enter_class_str(
            jb,
            "java.lang.invoke.MethodType",
            names,
            types,
            syms,
            scopes,
        );
        symtab.call_site_type =
            symtab.enter_class_str(jb, "java.lang.invoke.CallSite", names, types, syms, scopes);
        symtab.lambda_metafactory_type = symtab.enter_class_str(
            jb,
            "java.lang.invoke.LambdaMetafactory",
            names,
            types,
            syms,
            scopes,
        );
        symtab.string_concat_factory_type = symtab.enter_class_str(
            jb,
            "java.lang.invoke.StringConcatFactory",
            names,
            types,
            syms,
            scopes,
        );
        symtab.object_methods_type = symtab.enter_class_str(
            jb,
            "java.lang.runtime.ObjectMethods",
            names,
            types,
            syms,
            scopes,
        );
        symtab.switch_bootstraps_type = symtab.enter_class_str(
            jb,
            "java.lang.runtime.SwitchBootstraps",
            names,
            types,
            syms,
            scopes,
        );
        symtab.constant_bootstraps_type = symtab.enter_class_str(
            jb,
            "java.lang.invoke.ConstantBootstraps",
            names,
            types,
            syms,
            scopes,
        );
        symtab.enum_desc_type =
            symtab.enter_class_str(jb, "java.lang.Enum$EnumDesc", names, types, syms, scopes);
        symtab.class_desc_type = symtab.enter_class_str(
            jb,
            "java.lang.constant.ClassDesc",
            names,
            types,
            syms,
            scopes,
        );

        symtab.boxed_byte_type =
            symtab.enter_class_str(jb, "java.lang.Byte", names, types, syms, scopes);
        symtab.boxed_char_type =
            symtab.enter_class_str(jb, "java.lang.Character", names, types, syms, scopes);
        symtab.boxed_short_type =
            symtab.enter_class_str(jb, "java.lang.Short", names, types, syms, scopes);
        symtab.boxed_int_type =
            symtab.enter_class_str(jb, "java.lang.Integer", names, types, syms, scopes);
        symtab.boxed_long_type =
            symtab.enter_class_str(jb, "java.lang.Long", names, types, syms, scopes);
        symtab.boxed_float_type =
            symtab.enter_class_str(jb, "java.lang.Float", names, types, syms, scopes);
        symtab.boxed_double_type =
            symtab.enter_class_str(jb, "java.lang.Double", names, types, syms, scopes);
        symtab.boxed_boolean_type =
            symtab.enter_class_str(jb, "java.lang.Boolean", names, types, syms, scopes);
        symtab.boxed_void_type =
            symtab.enter_class_str(jb, "java.lang.Void", names, types, syms, scopes);

        // Configure arrayClass supertype = Object, interfaces = [Cloneable, Serializable], clone() method
        let array_ty = syms[array_class].ty;
        if let TypeKind::Class(c) = &mut types[array_ty].kind {
            c.supertype_field = Some(symtab.object_type);
            c.interfaces_field = Some(vec![symtab.cloneable_type, symtab.serializable_type]);
        }
        let clone_mtype =
            types.alloc_method(Vec::new(), symtab.object_type, Vec::new(), method_class);
        let array_clone_method = syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC,
            name: names.clone,
            owner: Some(array_class),
            ty: clone_mtype,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(Default::default()),
        });
        if let SymKind::Class(c) = &syms[array_class].detail
            && let Some(scope) = c.members_field
        {
            scopes.enter(scope, names.clone, array_clone_method);
        }
        symtab.array_clone_method = array_clone_method;

        symtab
    }

    pub(crate) fn enter_package(
        &mut self,
        msym: SymId,
        fullname: NameId,
        names: &mut Names,
        types: &mut TypeArena,
        syms: &mut SymArena,
        scopes: &mut ScopeArena,
    ) -> SymId {
        if fullname == names.empty {
            if msym == self.unnamed_module {
                return self.unnamed_package;
            }
            return self.root_package;
        }
        if let Some(&existing) = self.packages.get(&(msym, fullname)) {
            return existing;
        }
        let parent_name = names.package_part(fullname);
        let short = names.short_name(fullname);
        let owner = if parent_name == names.empty {
            self.root_package
        } else {
            self.enter_package(msym, parent_name, names, types, syms, scopes)
        };
        let ptype = types.alloc(TypeData {
            tag: TypeTag::Package,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::Package,
        });
        let pkg = syms.alloc(SymData {
            kind: Kind::Pck,
            flags: 0,
            name: short,
            owner: Some(owner),
            ty: ptype,
            erasure_field: None,
            completer: Completer::ClassFinder,
            metadata: Default::default(),
            detail: SymKind::Package(PackageSymData {
                members_field: None,
                fullname,
                package_info: None,
                modle: Some(msym),
                is_root: false,
            }),
        });
        types[ptype].tsym = Some(pkg);
        let scope = scopes.create_writeable(pkg, None);
        if let SymKind::Package(p) = &mut syms[pkg].detail {
            p.members_field = Some(scope);
        }
        if let SymKind::Package(parent_p) = &syms[owner].detail
            && let Some(parent_scope) = parent_p.members_field
        {
            scopes.enter_if_absent(parent_scope, short, pkg);
        }
        self.packages.insert((msym, fullname), pkg);
        pkg
    }

    pub(crate) fn enter_class(
        &mut self,
        msym: SymId,
        flatname: NameId,
        names: &mut Names,
        types: &mut TypeArena,
        syms: &mut SymArena,
        scopes: &mut ScopeArena,
    ) -> SymId {
        if let Some(&existing) = self.classes.get(&(msym, flatname)) {
            return existing;
        }
        let pkg_name = names.package_part(flatname);
        let short = names.short_name(flatname);
        let owner = self.enter_package(msym, pkg_name, names, types, syms, scopes);
        let csym = syms.alloc(SymData {
            kind: Kind::Typ,
            flags: 0,
            name: short,
            owner: Some(owner),
            ty: self.no_type,
            erasure_field: None,
            completer: Completer::ClassFinder,
            metadata: Default::default(),
            detail: SymKind::Class(ClassSymData {
                members_field: None,
                fullname: flatname,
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
        let ctype = types.alloc_class(self.no_type, Vec::new(), csym);
        syms[csym].ty = ctype;
        let scope = scopes.create_writeable(csym, None);
        if let SymKind::Class(c) = &mut syms[csym].detail {
            c.members_field = Some(scope);
        }
        if let SymKind::Package(p) = &syms[owner].detail
            && let Some(pscope) = p.members_field
        {
            scopes.enter_if_absent(pscope, short, csym);
        }
        self.classes.insert((msym, flatname), csym);
        csym
    }

    fn enter_class_str(
        &mut self,
        msym: SymId,
        name: &str,
        names: &mut Names,
        types: &mut TypeArena,
        syms: &mut SymArena,
        scopes: &mut ScopeArena,
    ) -> TypeId {
        let flat = names.from_str(name);
        let sym = self.enter_class(msym, flat, names, types, syms, scopes);
        syms[sym].ty
    }

    pub(crate) fn boxed_type(&self, tag: TypeTag) -> Option<TypeId> {
        match tag {
            TypeTag::Byte => Some(self.boxed_byte_type),
            TypeTag::Char => Some(self.boxed_char_type),
            TypeTag::Short => Some(self.boxed_short_type),
            TypeTag::Int => Some(self.boxed_int_type),
            TypeTag::Long => Some(self.boxed_long_type),
            TypeTag::Float => Some(self.boxed_float_type),
            TypeTag::Double => Some(self.boxed_double_type),
            TypeTag::Boolean => Some(self.boxed_boolean_type),
            TypeTag::Void => Some(self.boxed_void_type),
            _ => None,
        }
    }

    pub(crate) fn unboxed_type(&self, ty: TypeId, types: &TypeArena) -> Option<TypeId> {
        let tsym = types[ty].tsym?;
        if Some(tsym) == types[self.boxed_byte_type].tsym {
            Some(self.byte_type)
        } else if Some(tsym) == types[self.boxed_char_type].tsym {
            Some(self.char_type)
        } else if Some(tsym) == types[self.boxed_short_type].tsym {
            Some(self.short_type)
        } else if Some(tsym) == types[self.boxed_int_type].tsym {
            Some(self.int_type)
        } else if Some(tsym) == types[self.boxed_long_type].tsym {
            Some(self.long_type)
        } else if Some(tsym) == types[self.boxed_float_type].tsym {
            Some(self.float_type)
        } else if Some(tsym) == types[self.boxed_double_type].tsym {
            Some(self.double_type)
        } else if Some(tsym) == types[self.boxed_boolean_type].tsym {
            Some(self.boolean_type)
        } else {
            None
        }
    }

    pub(crate) fn primitive_type(&self, tag: TypeTag) -> Option<TypeId> {
        match tag {
            TypeTag::Byte => Some(self.byte_type),
            TypeTag::Char => Some(self.char_type),
            TypeTag::Short => Some(self.short_type),
            TypeTag::Int => Some(self.int_type),
            TypeTag::Long => Some(self.long_type),
            TypeTag::Float => Some(self.float_type),
            TypeTag::Double => Some(self.double_type),
            TypeTag::Boolean => Some(self.boolean_type),
            TypeTag::Void => Some(self.void_type),
            _ => None,
        }
    }
}

fn alloc_module(
    name: NameId,
    is_open: bool,
    is_unnamed: bool,
    types: &mut TypeArena,
    syms: &mut SymArena,
) -> SymId {
    let mtype = types.alloc(TypeData {
        tag: TypeTag::Module,
        tsym: None,
        metadata: TypeMetadata::default(),
        kind: TypeKind::Module,
    });
    let sym = syms.alloc(SymData {
        kind: Kind::Mdl,
        flags: 0,
        name,
        owner: None,
        ty: mtype,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Module(ModuleSymData {
            is_open,
            is_unnamed,
            ..Default::default()
        }),
    });
    types[mtype].tsym = Some(sym);
    sym
}

fn alloc_builtin_class(
    name: NameId,
    owner: SymId,
    class_flags: u64,
    no_type: TypeId,
    types: &mut TypeArena,
    syms: &mut SymArena,
    scopes: &mut ScopeArena,
) -> SymId {
    let sym = syms.alloc(SymData {
        kind: Kind::Typ,
        flags: class_flags,
        name,
        owner: Some(owner),
        ty: no_type,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Class(ClassSymData {
            members_field: None,
            fullname: name,
            flatname: name,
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
    let ty = types.alloc_class(no_type, Vec::new(), sym);
    syms[sym].ty = ty;
    let scope = scopes.create_writeable(sym, None);
    if let SymKind::Class(c) = &mut syms[sym].detail {
        c.members_field = Some(scope);
    }
    sym
}
