/*
 * Copyright (c) 2015, 2024, Oracle and/or its affiliates. All rights reserved.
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

//! The call site emitted by javac's StringConcat.IndyConstants.doCall.

use crate::{Bootstrap, BootstrapArg, Code};

impl Code {
    /// Link a string concatenation. The recipe uses U+0001 for each dynamic
    /// parameter and U+0002 for each detached string constant, in order.
    pub fn concat(&mut self, parameters: &str, recipe: Vec<u16>, constants: Vec<BootstrapArg>) {
        const NAME: &str = "makeConcatWithConstants";
        let mut arguments = Vec::with_capacity(constants.len() + 1);
        arguments.push(BootstrapArg::Utf16(recipe));
        arguments.extend(constants);
        self.invoke_dynamic(
            NAME,
            &format!("({parameters})Ljava/lang/String;"),
            Bootstrap {
                owner: "java/lang/invoke/StringConcatFactory".into(),
                name: NAME.into(),
                descriptor: concat!(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                    "Ljava/lang/invoke/MethodType;Ljava/lang/String;[Ljava/lang/Object;",
                    ")Ljava/lang/invoke/CallSite;"
                )
                .into(),
                arguments,
            },
        );
    }
}
