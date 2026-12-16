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
// Rust port of OpenJDK javac 25.0.3 code/Kinds.java.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Kinds.java enum and selector set"
)]

/// Ordered symbol kinds (`Kinds.Kind`). Ordering matters for overload/resolution precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Kind {
    Nil,
    Pck,
    Typ,
    Var,
    Mth,
    Poly,
    Mdl,
    Err,
    Ambiguous,
    Hidden,
    StaticErr,
    BadRestrictedType,
    AbsentVar,
    WrongMths,
    WrongMth,
    AbsentMth,
    AbsentTyp,
}

impl Kind {
    pub(crate) fn is_resolution_error(self) -> bool {
        matches!(
            self,
            Self::Ambiguous
                | Self::Hidden
                | Self::StaticErr
                | Self::BadRestrictedType
                | Self::AbsentVar
                | Self::WrongMths
                | Self::WrongMth
                | Self::AbsentMth
                | Self::AbsentTyp
        )
    }

    pub(crate) fn matches(self, selector: KindSelector) -> bool {
        match self {
            Self::Nil => selector.contains(KindSelector::NIL),
            Self::Pck => selector.contains(KindSelector::PCK),
            Self::Typ => selector.contains(KindSelector::TYP),
            Self::Var => selector.contains(KindSelector::VAR),
            Self::Mth => selector.contains(KindSelector::MTH),
            Self::Poly => selector.contains(KindSelector::POLY),
            Self::Mdl => selector.contains(KindSelector::MDL),
            Self::Err => selector.contains(KindSelector::ERR),
            _ => false,
        }
    }
}

/// Bitset of acceptable symbol kinds (`Kinds.KindSelector`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct KindSelector(pub(crate) u8);

impl KindSelector {
    pub(crate) const NIL: Self = Self(0);
    pub(crate) const PCK: Self = Self(1 << 0);
    pub(crate) const TYP: Self = Self(1 << 1);
    pub(crate) const VAR: Self = Self(1 << 2);
    pub(crate) const VAL: Self = Self(1 << 3);
    pub(crate) const MTH: Self = Self(1 << 4);
    pub(crate) const POLY: Self = Self(1 << 5);
    pub(crate) const MDL: Self = Self(1 << 6);
    pub(crate) const ERR: Self = Self(0x7f);

    pub(crate) const VAL_TYP: Self = Self(Self::VAL.0 | Self::TYP.0);
    pub(crate) const VAL_PCK: Self = Self(Self::VAL.0 | Self::PCK.0);
    pub(crate) const TYP_PCK: Self = Self(Self::TYP.0 | Self::PCK.0);
    pub(crate) const VAL_TYP_PCK: Self = Self(Self::VAL.0 | Self::TYP.0 | Self::PCK.0);
    pub(crate) const VAR_VAL: Self = Self(Self::VAR.0 | Self::VAL.0);

    pub(crate) fn contains(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}
