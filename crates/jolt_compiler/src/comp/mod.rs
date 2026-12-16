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
// Rust port of OpenJDK javac 25.0.3 com.sun.tools.javac.comp.

pub(crate) mod annotate;
pub(crate) mod attr;
pub(crate) mod check;
pub(crate) mod const_fold;
pub(crate) mod deferred_attr;
pub(crate) mod enter;
pub(crate) mod env;
pub(crate) mod flow;
pub(crate) mod infer;
pub(crate) mod lambda_to_method;
pub(crate) mod lower;
pub(crate) mod member_enter;
pub(crate) mod modules;
pub(crate) mod operators;
pub(crate) mod resolve;
pub(crate) mod trans_patterns;
pub(crate) mod trans_types;
pub(crate) mod type_enter;
