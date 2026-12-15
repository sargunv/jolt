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
// Rust port of OpenJDK javac 25.0.3 util/Convert.java.

/// Encode UTF-8 text into JVM Modified UTF-8 (`CONSTANT_Utf8_info`).
pub(crate) fn string_to_mutf8(s: &str) -> Vec<u8> {
    if s.is_ascii() && !s.as_bytes().contains(&0) {
        return s.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(s.len());
    for unit in s.encode_utf16() {
        encode_utf16_unit(&mut out, unit);
    }
    out
}

/// Encode raw UTF-16 code units (preserving isolated surrogates) into JVM Modified UTF-8.
pub(crate) fn utf16_to_mutf8(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len());
    for &unit in units {
        encode_utf16_unit(&mut out, unit);
    }
    out
}

#[inline]
fn encode_utf16_unit(out: &mut Vec<u8>, unit: u16) {
    if unit >= 0x0001 && unit <= 0x007f {
        out.push(unit as u8);
    } else if unit <= 0x07ff {
        out.push(0xc0 | ((unit >> 6) as u8 & 0x1f));
        out.push(0x80 | (unit as u8 & 0x3f));
    } else {
        out.push(0xe0 | ((unit >> 12) as u8 & 0x0f));
        out.push(0x80 | ((unit >> 6) as u8 & 0x3f));
        out.push(0x80 | (unit as u8 & 0x3f));
    }
}

/// Decode JVM Modified UTF-8 bytes into a UTF-8 `String` (replacing lone surrogates with U+FFFD
/// when decoded as Rust `String`, or use `mutf8_to_utf16` when exact UTF-16 units matter).
pub(crate) fn mutf8_to_string(bytes: &[u8]) -> Result<String, &'static str> {
    if bytes.is_ascii() && !bytes.contains(&0) {
        return Ok(String::from_utf8(bytes.to_vec()).map_err(|_| "invalid utf8")?);
    }
    match simd_cesu8::mutf8::decode(bytes) {
        Ok(cow) => Ok(cow.into_owned()),
        Err(_) => {
            let units = mutf8_to_utf16(bytes)?;
            Ok(String::from_utf16_lossy(&units))
        }
    }
}

/// Decode JVM Modified UTF-8 bytes into exact UTF-16 code units.
pub(crate) fn mutf8_to_utf16(bytes: &[u8]) -> Result<Vec<u16>, &'static str> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 & 0x80 == 0 {
            out.push(u16::from(b0));
            i += 1;
        } else if b0 & 0xe0 == 0xc0 {
            if i + 1 >= bytes.len() {
                return Err("truncated 2-byte modified utf8");
            }
            let b1 = bytes[i + 1];
            let unit = (u16::from(b0 & 0x1f) << 6) | u16::from(b1 & 0x3f);
            out.push(unit);
            i += 2;
        } else if b0 & 0xf0 == 0xe0 {
            if i + 2 >= bytes.len() {
                return Err("truncated 3-byte modified utf8");
            }
            let b1 = bytes[i + 1];
            let b2 = bytes[i + 2];
            let unit = (u16::from(b0 & 0x0f) << 12)
                | (u16::from(b1 & 0x3f) << 6)
                | u16::from(b2 & 0x3f);
            out.push(unit);
            i += 3;
        } else {
            return Err("invalid modified utf8 leading byte");
        }
    }
    Ok(out)
}

/// Convert `.`-separated binary/qualified name to `/`-separated JVM internal name.
pub(crate) fn internalize(name: &str) -> String {
    name.replace('.', "/")
}

/// Convert `/`-separated JVM internal name to `.`-separated binary name.
pub(crate) fn externalize(name: &str) -> String {
    name.replace('/', ".")
}
