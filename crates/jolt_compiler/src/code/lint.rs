/*
 * Copyright (c) 2005, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 code/Lint.java.

#![expect(dead_code, reason = "complete 1:1 javac Lint.java categories")]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum LintCategory {
    Cast,
    Classfile,
    Deprecation,
    DepAnn,
    DivZero,
    Empty,
    Exports,
    Fallthrough,
    Finally,
    LossyConversions,
    MissingExplicitCtor,
    Module,
    Opens,
    Options,
    OutputFileClash,
    Overloads,
    Overrides,
    Path,
    Preview,
    Rawtypes,
    Removal,
    RequiresAutomatic,
    RequiresTransitiveAutomatic,
    Restricted,
    Serial,
    Static,
    Strictfp,
    Synchronization,
    TextBlocks,
    ThisEscape,
    Try,
    Unchecked,
    Varargs,
}

impl LintCategory {
    pub(crate) fn from_option(name: &str) -> Option<Self> {
        match name {
            "cast" => Some(Self::Cast),
            "classfile" => Some(Self::Classfile),
            "deprecation" => Some(Self::Deprecation),
            "dep-ann" => Some(Self::DepAnn),
            "divzero" => Some(Self::DivZero),
            "empty" => Some(Self::Empty),
            "exports" => Some(Self::Exports),
            "fallthrough" => Some(Self::Fallthrough),
            "finally" => Some(Self::Finally),
            "lossy-conversions" => Some(Self::LossyConversions),
            "missing-explicit-ctor" => Some(Self::MissingExplicitCtor),
            "module" => Some(Self::Module),
            "opens" => Some(Self::Opens),
            "options" => Some(Self::Options),
            "output-file-clash" => Some(Self::OutputFileClash),
            "overloads" => Some(Self::Overloads),
            "overrides" => Some(Self::Overrides),
            "path" => Some(Self::Path),
            "preview" => Some(Self::Preview),
            "rawtypes" => Some(Self::Rawtypes),
            "removal" => Some(Self::Removal),
            "requires-automatic" => Some(Self::RequiresAutomatic),
            "requires-transitive-automatic" => Some(Self::RequiresTransitiveAutomatic),
            "restricted" => Some(Self::Restricted),
            "serial" => Some(Self::Serial),
            "static" => Some(Self::Static),
            "strictfp" => Some(Self::Strictfp),
            "synchronization" => Some(Self::Synchronization),
            "text-blocks" => Some(Self::TextBlocks),
            "this-escape" => Some(Self::ThisEscape),
            "try" => Some(Self::Try),
            "unchecked" => Some(Self::Unchecked),
            "varargs" => Some(Self::Varargs),
            _ => None,
        }
    }
}

/// Active lint suppression mask (`Lint`).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Lint {
    suppressed: u64,
}

impl Lint {
    pub(crate) fn suppress(&mut self, cat: LintCategory) {
        self.suppressed |= 1u64 << (cat as u8);
    }

    pub(crate) fn suppress_all(&mut self) {
        self.suppressed = u64::MAX;
    }

    pub(crate) fn is_suppressed(&self, cat: LintCategory) -> bool {
        (self.suppressed & (1u64 << (cat as u8))) != 0
    }
}
