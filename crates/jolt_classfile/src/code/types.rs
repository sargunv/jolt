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

//! Verification types, borrowed from the descriptors in the code.

use super::{Constant, Kind};
use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ty<'a> {
    Top,
    Int,
    Float,
    Double,
    Long,
    Null,
    This,
    Object(&'a str),
    /// The instruction index uniquely identifies the allocation site.
    Uninit(usize),
}

impl<'a> Ty<'a> {
    pub(super) fn slots(self) -> usize {
        if matches!(self, Self::Double | Self::Long) {
            2
        } else {
            1
        }
    }

    pub(super) fn kind(self) -> Kind {
        match self {
            Self::Top => Kind::Void,
            Self::Int => Kind::Int,
            Self::Float => Kind::Float,
            Self::Double => Kind::Double,
            Self::Long => Kind::Long,
            Self::Object(_) | Self::Null | Self::This | Self::Uninit(_) => Kind::Ref,
        }
    }

    /// Widen initialized references to the local's declared type.
    /// A missing local stays Top and a new
    /// object remains tied to its allocation site until invokespecial.
    pub(super) fn declared(self, name: Option<&'a str>) -> Self {
        match (self, name) {
            (Self::Null | Self::Object(_), Some(name)) => Self::Object(name),
            _ => self,
        }
    }

    /// Code.State.commonSuperClass keeps equal types and treats null as
    /// the bottom type. Use the common class from attribution only when
    /// distinct references meet.
    pub(super) fn merge(self, other: Self, common: Option<&'a str>) -> Self {
        match (self, other) {
            (left, right) if left == right => left,
            (Self::Null, obj @ Self::Object(_)) | (obj @ Self::Object(_), Self::Null) => obj,
            (Self::Object(_), Self::Object(_)) => {
                Self::Object(common.unwrap_or("java/lang/Object"))
            }
            _ => Self::Top,
        }
    }
}

fn parse<'a>(text: &mut &'a str) -> Result<Ty<'a>> {
    let full = *text;
    let element = full.trim_start_matches('[');
    if full.len() - element.len() > 255 {
        return Err("array type has more than 255 dimensions".into());
    }
    let Some((&first, _)) = element.as_bytes().split_first() else {
        return Err("missing type in descriptor".into());
    };
    let mut suffix = element.get(1..).ok_or("invalid descriptor")?;
    let ty = match first {
        b'I' | b'Z' | b'B' | b'S' | b'C' => Ty::Int,
        b'F' => Ty::Float,
        b'J' => Ty::Long,
        b'D' => Ty::Double,
        b'L' => {
            let Some((class, tail)) = suffix.split_once(';') else {
                return Err("unterminated class name in descriptor".into());
            };
            if class.is_empty() || class.contains(['.', '[']) {
                return Err("invalid class name in descriptor".into());
            }
            suffix = tail;
            Ty::Object(class)
        }
        _ => return Err("invalid type in descriptor".into()),
    };
    *text = suffix;
    Ok(if element.len() == full.len() {
        ty
    } else {
        Ty::Object(&full[..full.len() - suffix.len()])
    })
}

pub(super) fn descriptor(mut text: &str) -> Result<Ty<'_>> {
    let ty = parse(&mut text)?;
    if text.is_empty() {
        Ok(ty)
    } else {
        Err("trailing characters in descriptor".into())
    }
}

pub(crate) fn field(text: &str, value: Option<&Constant>) -> Result<()> {
    let ty = descriptor(text)?;
    if matches!(
        (ty, value),
        (_, None)
            | (Ty::Int, Some(Constant::Int(_)))
            | (Ty::Long, Some(Constant::Long(_)))
            | (Ty::Float, Some(Constant::Float(_)))
            | (Ty::Double, Some(Constant::Double(_)))
            | (
                Ty::Object("java/lang/String"),
                Some(Constant::String(_) | Constant::Utf16(_))
            )
    ) {
        Ok(())
    } else {
        Err("constant does not match field descriptor".into())
    }
}

pub(super) struct Signature<'a> {
    pub(super) args: Vec<Ty<'a>>,
    pub(super) result: Option<Ty<'a>>,
    pub(super) slots: u8,
}

pub(super) fn signature(text: &str, receiver: bool) -> Result<Signature<'_>> {
    let Some(mut args) = text.strip_prefix('(') else {
        return Err("invalid method descriptor".into());
    };
    let mut params = Vec::new();
    let mut slots = usize::from(receiver);
    while !args.starts_with(')') {
        let arg = parse(&mut args)?;
        slots += arg.slots();
        if slots > 255 {
            return Err("method parameters exceed 255 slots".into());
        }
        params.push(arg);
    }
    let result = match &args[1..] {
        "V" => None,
        ret => Some(descriptor(ret)?),
    };
    Ok(Signature {
        args: params,
        result,
        slots: u8::try_from(slots).map_err(|_| crate::Error::limit("too many method arguments"))?,
    })
}
