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
// Rust port of OpenJDK javac 25.0.3 util/Position.java.

/// Sentinel matching `Position.NOPOS = -1`.
pub(crate) const NOPOS: Pos = -1;

/// Byte offset in a source file, or `NOPOS` (-1).
pub(crate) type Pos = i32;

/// Maps byte offsets in a UTF-8 source buffer to 1-based line numbers and
/// 1-based UTF-16 column numbers (matching `Position.LineMapImpl`).
#[derive(Debug, Clone)]
pub(crate) struct LineMap {
    /// Byte offsets where each line starts (0-indexed; line `i+1` starts at `starts[i]`).
    starts: Vec<u32>,
    text_len: usize,
}

impl LineMap {
    pub(crate) fn new(text: &str) -> Self {
        let mut starts = vec![0u32];
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\r' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                        i += 1;
                    }
                    starts.push(u32::try_from(i + 1).expect("source exceeds 4 GiB"));
                }
                b'\n' => {
                    starts.push(u32::try_from(i + 1).expect("source exceeds 4 GiB"));
                }
                _ => {}
            }
            i += 1;
        }
        Self {
            starts,
            text_len: text.len(),
        }
    }

    /// 1-based line number for `pos` (returns 0 for `NOPOS`).
    pub(crate) fn line_number(&self, pos: Pos) -> u32 {
        if pos < 0 {
            return 0;
        }
        let target = u32::try_from(pos).unwrap_or(u32::MAX);
        match self.starts.binary_search(&target) {
            Ok(idx) => u32::try_from(idx + 1).unwrap_or(u32::MAX),
            Err(idx) => u32::try_from(idx).unwrap_or(u32::MAX),
        }
    }

    /// 1-based UTF-16 column number, byte column within the line, and line text (without line ending).
    pub(crate) fn location<'a>(&self, text: &'a str, pos: Pos) -> (u32, u32, usize, &'a str) {
        if pos < 0 {
            return (0, 0, 0, "");
        }
        let clamped = usize::try_from(pos).unwrap_or(0).min(self.text_len);
        let line = self.line_number(pos).max(1);
        let idx = (line - 1) as usize;
        let line_start = self.starts[idx] as usize;
        let raw_end = self
            .starts
            .get(idx + 1)
            .map_or(self.text_len, |&s| s as usize);
        let line_slice = text[line_start..raw_end]
            .trim_end_matches('\n')
            .trim_end_matches('\r');
        let byte_col = clamped.saturating_sub(line_start).min(line_slice.len());
        // Ensure char boundary
        let mut safe_col = byte_col;
        while safe_col > 0 && !line_slice.is_char_boundary(safe_col) {
            safe_col -= 1;
        }
        // 1:1 with OpenJDK `Position.LineTabMapImpl.getColumnNumber` (`TabInc = 8`).
        let mut col: usize = 0;
        for ch in line_slice[..safe_col].chars() {
            if ch == '\t' {
                col = (col / 8 + 1) * 8;
            } else {
                col += ch.len_utf16();
            }
        }
        (
            line,
            u32::try_from(col + 1).unwrap_or(u32::MAX),
            safe_col,
            line_slice,
        )
    }
}
