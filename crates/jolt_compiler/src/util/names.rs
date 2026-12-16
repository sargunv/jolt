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
// Rust port of OpenJDK javac 25.0.3 util/Name.java and util/Names.java.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Names.java interned name table"
)]

use hashbrown::HashMap;
use std::fmt;

/// Interned identifier handle (1:1 with `com.sun.tools.javac.util.Name`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) struct NameId(pub(crate) u32);

impl fmt::Debug for NameId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NameId({})", self.0)
    }
}

/// Compiler string interner & pre-interned standard javac names (`util/Names.java`).
pub(crate) struct Names {
    strings: Vec<String>,
    index: HashMap<String, NameId>,

    // Operators and punctuation
    pub(crate) asterisk: NameId,
    pub(crate) comma: NameId,
    pub(crate) empty: NameId,
    pub(crate) hyphen: NameId,
    pub(crate) one: NameId,
    pub(crate) slash: NameId,

    // Keywords
    pub(crate) _class: NameId,
    pub(crate) _super: NameId,
    pub(crate) _this: NameId,
    pub(crate) var: NameId,
    pub(crate) exports: NameId,
    pub(crate) opens: NameId,
    pub(crate) module: NameId,
    pub(crate) provides: NameId,
    pub(crate) requires: NameId,
    pub(crate) to: NameId,
    pub(crate) transitive: NameId,
    pub(crate) uses: NameId,
    pub(crate) open: NameId,
    pub(crate) underscore: NameId,
    pub(crate) when: NameId,
    pub(crate) with: NameId,
    pub(crate) yield_: NameId,

    // Field and method names
    pub(crate) _name: NameId,
    pub(crate) add_suppressed: NameId,
    pub(crate) any: NameId,
    pub(crate) append: NameId,
    pub(crate) clinit: NameId,
    pub(crate) clone: NameId,
    pub(crate) close: NameId,
    pub(crate) deserialize_lambda: NameId,
    pub(crate) desired_assertion_status: NameId,
    pub(crate) equals: NameId,
    pub(crate) error: NameId,
    pub(crate) finalize: NameId,
    pub(crate) for_removal: NameId,
    pub(crate) reflective: NameId,
    pub(crate) get_class: NameId,
    pub(crate) has_next: NameId,
    pub(crate) hash_code: NameId,
    pub(crate) init: NameId,
    pub(crate) invoke: NameId,
    pub(crate) iterator: NameId,
    pub(crate) length: NameId,
    pub(crate) next: NameId,
    pub(crate) of: NameId,
    pub(crate) ordinal: NameId,
    pub(crate) provider: NameId,
    pub(crate) serial_version_uid: NameId,
    pub(crate) to_string: NameId,
    pub(crate) value: NameId,
    pub(crate) value_of: NameId,
    pub(crate) values: NameId,
    pub(crate) read_resolve: NameId,
    pub(crate) read_object: NameId,
    pub(crate) dollar_this: NameId,

    // Class names
    pub(crate) java_io_serializable: NameId,
    pub(crate) java_lang_class: NameId,
    pub(crate) java_lang_cloneable: NameId,
    pub(crate) java_lang_enum: NameId,
    pub(crate) java_lang_object: NameId,

    // Builtin class names
    pub(crate) array: NameId,
    pub(crate) bound: NameId,
    pub(crate) method: NameId,

    // Package names
    pub(crate) java: NameId,
    pub(crate) java_lang: NameId,
    pub(crate) jdk_internal_javac: NameId,

    // Module names
    pub(crate) java_base: NameId,
    pub(crate) java_se: NameId,
    pub(crate) jdk_unsupported: NameId,

    // Attribute names
    pub(crate) annotation: NameId,
    pub(crate) annotation_default: NameId,
    pub(crate) bootstrap_methods: NameId,
    pub(crate) bridge: NameId,
    pub(crate) character_range_table: NameId,
    pub(crate) code: NameId,
    pub(crate) compilation_id: NameId,
    pub(crate) constant_value: NameId,
    pub(crate) deprecated: NameId,
    pub(crate) enclosing_method: NameId,
    pub(crate) enum_: NameId,
    pub(crate) exceptions: NameId,
    pub(crate) inner_classes: NameId,
    pub(crate) line_number_table: NameId,
    pub(crate) local_variable_table: NameId,
    pub(crate) local_variable_type_table: NameId,
    pub(crate) method_parameters: NameId,
    pub(crate) module_attr: NameId,
    pub(crate) module_resolution: NameId,
    pub(crate) nest_host: NameId,
    pub(crate) nest_members: NameId,
    pub(crate) record_attr: NameId,
    pub(crate) runtime_invisible_annotations: NameId,
    pub(crate) runtime_invisible_parameter_annotations: NameId,
    pub(crate) runtime_invisible_type_annotations: NameId,
    pub(crate) runtime_visible_annotations: NameId,
    pub(crate) runtime_visible_parameter_annotations: NameId,
    pub(crate) runtime_visible_type_annotations: NameId,
    pub(crate) signature: NameId,
    pub(crate) source_file: NameId,
    pub(crate) source_id: NameId,
    pub(crate) stack_map: NameId,
    pub(crate) stack_map_table: NameId,
    pub(crate) synthetic: NameId,
    pub(crate) value_attr: NameId,
    pub(crate) varargs: NameId,
    pub(crate) permitted_subclasses: NameId,

    // java.lang.annotation.ElementType members
    pub(crate) elem_annotation_type: NameId,
    pub(crate) elem_constructor: NameId,
    pub(crate) elem_field: NameId,
    pub(crate) elem_local_variable: NameId,
    pub(crate) elem_method: NameId,
    pub(crate) elem_module: NameId,
    pub(crate) elem_package: NameId,
    pub(crate) elem_parameter: NameId,
    pub(crate) elem_type: NameId,
    pub(crate) elem_type_parameter: NameId,
    pub(crate) elem_type_use: NameId,
    pub(crate) elem_record_component: NameId,

    // java.lang.annotation.RetentionPolicy members
    pub(crate) ret_class: NameId,
    pub(crate) ret_runtime: NameId,
    pub(crate) ret_source: NameId,

    // Other identifiers
    pub(crate) cap_t: NameId,
    pub(crate) ex: NameId,
    pub(crate) module_info: NameId,
    pub(crate) package_info: NameId,
    pub(crate) require_non_null: NameId,
    pub(crate) main: NameId,

    // Lambda
    pub(crate) lambda: NameId,
    pub(crate) metafactory: NameId,
    pub(crate) alt_metafactory: NameId,

    // String concat
    pub(crate) make_concat: NameId,
    pub(crate) make_concat_with_constants: NameId,

    // Record / serialization
    pub(crate) bootstrap: NameId,
    pub(crate) record: NameId,
    pub(crate) non: NameId,
    pub(crate) serial_persistent_fields: NameId,
    pub(crate) write_object: NameId,
    pub(crate) write_replace: NameId,
    pub(crate) read_object_no_data: NameId,

    // Sealed types
    pub(crate) permits: NameId,
    pub(crate) sealed: NameId,

    // Pattern switches
    pub(crate) type_switch: NameId,
    pub(crate) enum_switch: NameId,
    pub(crate) enum_constant: NameId,

    // Special annotations
    pub(crate) requires_identity_internal: NameId,
}

impl Names {
    #[expect(
        clippy::too_many_lines,
        reason = "1:1 table of javac Names.java constants"
    )]
    pub(crate) fn new() -> Self {
        let mut strings = Vec::with_capacity(512);
        let mut index = HashMap::with_capacity(512);
        let mut intern = |s: &str| -> NameId {
            if let Some(&id) = index.get(s) {
                return id;
            }
            let id = NameId(u32::try_from(strings.len()).expect("name table overflow"));
            strings.push(s.to_owned());
            index.insert(s.to_owned(), id);
            id
        };

        let empty = intern("");
        let asterisk = intern("*");
        let comma = intern(",");
        let hyphen = intern("-");
        let one = intern("1");
        let slash = intern("/");

        let _class = intern("class");
        let _super = intern("super");
        let _this = intern("this");
        let var = intern("var");
        let exports = intern("exports");
        let opens = intern("opens");
        let module = intern("module");
        let provides = intern("provides");
        let requires = intern("requires");
        let to = intern("to");
        let transitive = intern("transitive");
        let uses = intern("uses");
        let open = intern("open");
        let underscore = intern("_");
        let when = intern("when");
        let with = intern("with");
        let yield_ = intern("yield");

        let _name = intern("name");
        let add_suppressed = intern("addSuppressed");
        let any = intern("<any>");
        let append = intern("append");
        let clinit = intern("<clinit>");
        let clone = intern("clone");
        let close = intern("close");
        let deserialize_lambda = intern("$deserializeLambda$");
        let desired_assertion_status = intern("desiredAssertionStatus");
        let equals = intern("equals");
        let error = intern("<error>");
        let finalize = intern("finalize");
        let for_removal = intern("forRemoval");
        let reflective = intern("reflective");
        let get_class = intern("getClass");
        let has_next = intern("hasNext");
        let hash_code = intern("hashCode");
        let init = intern("<init>");
        let invoke = intern("invoke");
        let iterator = intern("iterator");
        let length = intern("length");
        let next = intern("next");
        let of = intern("of");
        let ordinal = intern("ordinal");
        let provider = intern("provider");
        let serial_version_uid = intern("serialVersionUID");
        let to_string = intern("toString");
        let value = intern("value");
        let value_of = intern("valueOf");
        let values = intern("values");
        let read_resolve = intern("readResolve");
        let read_object = intern("readObject");
        let dollar_this = intern("$this");

        let java_io_serializable = intern("java.io.Serializable");
        let java_lang_class = intern("java.lang.Class");
        let java_lang_cloneable = intern("java.lang.Cloneable");
        let java_lang_enum = intern("java.lang.Enum");
        let java_lang_object = intern("java.lang.Object");

        let array = intern("Array");
        let bound = intern("Bound");
        let method = intern("Method");

        let java = intern("java");
        let java_lang = intern("java.lang");
        let jdk_internal_javac = intern("jdk.internal.javac");

        let java_base = intern("java.base");
        let java_se = intern("java.se");
        let jdk_unsupported = intern("jdk.unsupported");

        let annotation = intern("Annotation");
        let annotation_default = intern("AnnotationDefault");
        let bootstrap_methods = intern("BootstrapMethods");
        let bridge = intern("Bridge");
        let character_range_table = intern("CharacterRangeTable");
        let code = intern("Code");
        let compilation_id = intern("CompilationID");
        let constant_value = intern("ConstantValue");
        let deprecated = intern("Deprecated");
        let enclosing_method = intern("EnclosingMethod");
        let enum_ = intern("Enum");
        let exceptions = intern("Exceptions");
        let inner_classes = intern("InnerClasses");
        let line_number_table = intern("LineNumberTable");
        let local_variable_table = intern("LocalVariableTable");
        let local_variable_type_table = intern("LocalVariableTypeTable");
        let method_parameters = intern("MethodParameters");
        let module_attr = intern("Module");
        let module_resolution = intern("ModuleResolution");
        let nest_host = intern("NestHost");
        let nest_members = intern("NestMembers");
        let record_attr = intern("Record");
        let runtime_invisible_annotations = intern("RuntimeInvisibleAnnotations");
        let runtime_invisible_parameter_annotations =
            intern("RuntimeInvisibleParameterAnnotations");
        let runtime_invisible_type_annotations = intern("RuntimeInvisibleTypeAnnotations");
        let runtime_visible_annotations = intern("RuntimeVisibleAnnotations");
        let runtime_visible_parameter_annotations = intern("RuntimeVisibleParameterAnnotations");
        let runtime_visible_type_annotations = intern("RuntimeVisibleTypeAnnotations");
        let signature = intern("Signature");
        let source_file = intern("SourceFile");
        let source_id = intern("SourceID");
        let stack_map = intern("StackMap");
        let stack_map_table = intern("StackMapTable");
        let synthetic = intern("Synthetic");
        let value_attr = intern("Value");
        let varargs = intern("Varargs");
        let permitted_subclasses = intern("PermittedSubclasses");

        let elem_annotation_type = intern("ANNOTATION_TYPE");
        let elem_constructor = intern("CONSTRUCTOR");
        let elem_field = intern("FIELD");
        let elem_local_variable = intern("LOCAL_VARIABLE");
        let elem_method = intern("METHOD");
        let elem_module = intern("MODULE");
        let elem_package = intern("PACKAGE");
        let elem_parameter = intern("PARAMETER");
        let elem_type = intern("TYPE");
        let elem_type_parameter = intern("TYPE_PARAMETER");
        let elem_type_use = intern("TYPE_USE");
        let elem_record_component = intern("RECORD_COMPONENT");

        let ret_class = intern("CLASS");
        let ret_runtime = intern("RUNTIME");
        let ret_source = intern("SOURCE");

        let cap_t = intern("T");
        let ex = intern("ex");
        let module_info = intern("module-info");
        let package_info = intern("package-info");
        let require_non_null = intern("requireNonNull");
        let main = intern("main");

        let lambda = intern("lambda$");
        let metafactory = intern("metafactory");
        let alt_metafactory = intern("altMetafactory");

        let make_concat = intern("makeConcat");
        let make_concat_with_constants = intern("makeConcatWithConstants");

        let bootstrap = intern("bootstrap");
        let record = intern("record");
        let non = intern("non");
        let serial_persistent_fields = intern("serialPersistentFields");
        let write_object = intern("writeObject");
        let write_replace = intern("writeReplace");
        let read_object_no_data = intern("readObjectNoData");

        let permits = intern("permits");
        let sealed = intern("sealed");

        let type_switch = intern("typeSwitch");
        let enum_switch = intern("enumSwitch");
        let enum_constant = intern("enumConstant");

        let requires_identity_internal = intern("jdk.internal.RequiresIdentity+Annotation");

        Self {
            strings,
            index,
            asterisk,
            comma,
            empty,
            hyphen,
            one,
            slash,
            _class,
            _super,
            _this,
            var,
            exports,
            opens,
            module,
            provides,
            requires,
            to,
            transitive,
            uses,
            open,
            underscore,
            when,
            with,
            yield_,
            _name,
            add_suppressed,
            any,
            append,
            clinit,
            clone,
            close,
            deserialize_lambda,
            desired_assertion_status,
            equals,
            error,
            finalize,
            for_removal,
            reflective,
            get_class,
            has_next,
            hash_code,
            init,
            invoke,
            iterator,
            length,
            next,
            of,
            ordinal,
            provider,
            serial_version_uid,
            to_string,
            value,
            value_of,
            values,
            read_resolve,
            read_object,
            dollar_this,
            java_io_serializable,
            java_lang_class,
            java_lang_cloneable,
            java_lang_enum,
            java_lang_object,
            array,
            bound,
            method,
            java,
            java_lang,
            jdk_internal_javac,
            java_base,
            java_se,
            jdk_unsupported,
            annotation,
            annotation_default,
            bootstrap_methods,
            bridge,
            character_range_table,
            code,
            compilation_id,
            constant_value,
            deprecated,
            enclosing_method,
            enum_,
            exceptions,
            inner_classes,
            line_number_table,
            local_variable_table,
            local_variable_type_table,
            method_parameters,
            module_attr,
            module_resolution,
            nest_host,
            nest_members,
            record_attr,
            runtime_invisible_annotations,
            runtime_invisible_parameter_annotations,
            runtime_invisible_type_annotations,
            runtime_visible_annotations,
            runtime_visible_parameter_annotations,
            runtime_visible_type_annotations,
            signature,
            source_file,
            source_id,
            stack_map,
            stack_map_table,
            synthetic,
            value_attr,
            varargs,
            permitted_subclasses,
            elem_annotation_type,
            elem_constructor,
            elem_field,
            elem_local_variable,
            elem_method,
            elem_module,
            elem_package,
            elem_parameter,
            elem_type,
            elem_type_parameter,
            elem_type_use,
            elem_record_component,
            ret_class,
            ret_runtime,
            ret_source,
            cap_t,
            ex,
            module_info,
            package_info,
            require_non_null,
            main,
            lambda,
            metafactory,
            alt_metafactory,
            make_concat,
            make_concat_with_constants,
            bootstrap,
            record,
            non,
            serial_persistent_fields,
            write_object,
            write_replace,
            read_object_no_data,
            permits,
            sealed,
            type_switch,
            enum_switch,
            enum_constant,
            requires_identity_internal,
        }
    }

    #[expect(
        clippy::wrong_self_convention,
        reason = "matches javac Names.fromString interning method"
    )]
    pub(crate) fn from_str(&mut self, s: &str) -> NameId {
        if let Some(&id) = self.index.get(s) {
            return id;
        }
        let id = NameId(u32::try_from(self.strings.len()).expect("name table overflow"));
        self.strings.push(s.to_owned());
        self.index.insert(s.to_owned(), id);
        id
    }

    pub(crate) fn as_str(&self, id: NameId) -> &str {
        &self.strings[id.0 as usize]
    }

    pub(crate) fn is_empty(&self, id: NameId) -> bool {
        id == self.empty
    }

    /// `a.append(sep, b)` matching `Name.append(char, Name)`.
    pub(crate) fn append_sep(&mut self, a: NameId, sep: char, b: NameId) -> NameId {
        if a == self.empty {
            return b;
        }
        let s = format!("{}{sep}{}", self.as_str(a), self.as_str(b));
        self.from_str(&s)
    }

    /// `a.append(b)` matching `Name.append(Name)`.
    pub(crate) fn append(&mut self, a: NameId, b: NameId) -> NameId {
        let s = format!("{}{}", self.as_str(a), self.as_str(b));
        self.from_str(&s)
    }

    /// `Convert.shortName(Name)`: substring after last `.`.
    pub(crate) fn short_name(&mut self, id: NameId) -> NameId {
        let s = self.as_str(id);
        match s.rfind('.') {
            Some(i) => {
                let tail = s[i + 1..].to_owned();
                self.from_str(&tail)
            }
            None => id,
        }
    }

    /// `Convert.packagePart(Name)`: substring before last `.`, or empty.
    pub(crate) fn package_part(&mut self, id: NameId) -> NameId {
        let s = self.as_str(id);
        match s.rfind('.') {
            Some(i) => {
                let head = s[..i].to_owned();
                self.from_str(&head)
            }
            None => self.empty,
        }
    }
}
