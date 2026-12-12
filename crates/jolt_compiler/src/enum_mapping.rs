/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 *
 * This code is distributed in the hope that it will be useful, but WITHOUT
 * ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or
 * FITNESS FOR A PARTICULAR PURPOSE.  See the GNU General Public License
 * version 2 for more details (a copy is included in the LICENSE file that
 * accompanied this code).
 *
 * You should have received a copy of the GNU General Public License version
 * 2 along with this work; if not, write to the Free Software Foundation,
 * Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301 USA.
 *
 * Please contact Oracle, 500 Oracle Parkway, Redwood Shores, CA 94065 USA
 * or visit www.oracle.com if you need additional information or have any
 * questions.
 */
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Runtime ordinal tables for switches on separately compiled enum types.
//! Each top-level class shares one table per enum across all its switches.

use hashbrown::HashMap;
use jolt_classfile::{Class, Code, Error, Field, Invoke, Kind, MemberClass, Op, access};

use crate::ClassFile;

#[derive(Default)]
pub(super) struct EnumMappings {
    indices: HashMap<String, usize>,
    tables: Vec<Mapping>,
}

struct Mapping {
    owner: String,
    field: String,
    position: jolt_syntax::TextSize,
    line: u16,
    keys: HashMap<String, usize>,
}

impl EnumMappings {
    pub(super) fn contains(&self, owner: &str) -> bool {
        self.indices.contains_key(owner)
    }

    /// `Lower.RuntimeEnumMapping.caseValue` assigns positive keys in order
    /// of first appearance. Zero sends unmentioned constants to default.
    pub(super) fn enter<'a>(
        &mut self,
        owner: &str,
        position: jolt_syntax::TextSize,
        line: u16,
        names: impl Iterator<Item = &'a str>,
    ) -> (String, Vec<i32>) {
        let index = self.indices.entry_ref(owner).or_insert_with(|| {
            let index = self.tables.len();
            self.tables.push(Mapping {
                owner: owner.into(),
                field: format!("$SwitchMap${}", owner.replace('/', "$")),
                position,
                line,
                keys: HashMap::new(),
            });
            index
        });
        let table = &mut self.tables[*index];
        if position < table.position {
            table.position = position;
            table.line = line;
        }
        let keys = names
            .map(|name| {
                let next = table.keys.len();
                let index = table.keys.entry_ref(name).or_insert(next);
                i32::try_from(*index + 1).expect("enum constant count fits in a class file")
            })
            .collect();
        (table.field.clone(), keys)
    }

    pub(super) fn emit(
        mut self,
        holder: &str,
        host: &str,
        source_file: &str,
        assertions: Option<u16>,
        resolve: impl FnMut(&str) -> Result<Option<MemberClass>, Error>,
    ) -> Result<ClassFile, Error> {
        let mut helper = Class::new(
            access::SUPER | access::SYNTHETIC,
            holder,
            "java/lang/Object",
        );
        helper.source_file(source_file);
        helper.enclosing_method(host, None);
        // Resolve the holder in constant pool order. A nested enum can
        // precede the holder itself through its values() invocation.
        helper.nest(host, &[]);
        let flag =
            assertions.map(|line| (line, crate::body::assertion_flag(&mut helper, host, holder)));
        // Lower translates nested switches before their parent. Sorting by
        // the end of each first switch recovers this order across classes
        // and initializers, whose bodies are compiled separately.
        self.tables.sort_unstable_by_key(|table| table.position);
        for table in &self.tables {
            helper.field(
                access::STATIC | access::FINAL | access::SYNTHETIC,
                &table.field,
                "[I",
                None,
            );
        }
        // Lower prepends each table initializer to the holder's body.
        // This reverses their execution order while fields stay in entry order.
        let mut init = Code::new();
        for table in self.tables.into_iter().rev() {
            table.translate(holder, &mut init);
        }
        if let Some((line, code)) = flag {
            init.line(line);
            init.append(code);
        }
        init.return_value(Kind::Void);
        helper.method(access::STATIC, "<clinit>", "()V", Some(init));
        Ok(ClassFile {
            name: holder.into(),
            bytes: helper.finish_with(resolve)?,
        })
    }
}

impl Mapping {
    fn translate(self, holder: &str, code: &mut Code) {
        code.line(self.line);
        let ty = format!("L{};", self.owner);
        code.invoke(Invoke::Static, &self.owner, "values", &format!("()[{ty}"));
        code.emit(Op::ArrayLength);
        code.new_array("I");
        code.field(Field::PutStatic, holder, &self.field, "[I");

        // The keys form a dense permutation. Recover first-use order in
        // one pass without copying the names or depending on hash order.
        let mut constants = vec![""; self.keys.len()];
        for (name, &index) in &self.keys {
            constants[index] = name;
        }
        for (key, name) in (1..).zip(constants) {
            // A constant can disappear after compilation. Give each store
            // its own handler so the remaining entries still initialize.
            let start = code.label();
            let end = code.label();
            let missing = code.label();
            let next = code.label();
            code.bind(start);
            code.field(Field::GetStatic, holder, &self.field, "[I");
            code.field(Field::GetStatic, &self.owner, name, &ty);
            code.invoke(Invoke::Virtual, &self.owner, "ordinal", "()I");
            code.int(key);
            code.emit(Op::IAStore);
            code.bind(end);
            code.goto(next);
            code.bind(missing);
            code.store(Kind::Ref, 0);
            code.bind(next);
            code.catch(start, end, missing, Some("java/lang/NoSuchFieldError"));
        }
    }
}
