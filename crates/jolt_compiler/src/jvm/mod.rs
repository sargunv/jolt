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
// Rust port of OpenJDK javac 25.0.3 com.sun.tools.javac.jvm.

pub(crate) mod bytecodes;
pub(crate) mod class_file;
pub(crate) mod class_reader;
pub(crate) mod class_writer;
pub(crate) mod code;
pub(crate) mod codegen;
pub(crate) mod items;
pub(crate) mod pool_writer;
pub(crate) mod string_concat;
