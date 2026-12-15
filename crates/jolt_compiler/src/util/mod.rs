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
// Rust port of OpenJDK javac 25.0.3 com.sun.tools.javac.util.

pub(crate) mod convert;
pub(crate) mod diagnostic;
pub(crate) mod log;
pub(crate) mod names;
pub(crate) mod position;

pub use diagnostic::{Diagnostic, DiagnosticKind, Diagnostics};
pub(crate) use log::Log;
pub(crate) use names::{NameId, Names};
pub(crate) use position::{LineMap, NOPOS, Pos};
