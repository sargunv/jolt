//! Java literal values (JLS §3.10). A decimal minimum value is only
//! permitted as the immediate operand of unary minus.
use crate::{Node, Required, Result, error, types::Ty, unsupported};
use jolt_classfile::Constant as C;
use jolt_classpath::Constant as Value;
use jolt_java_syntax::{JavaSyntaxKind as K, LiteralExpression, lexical_text, literal_utf16};
use jolt_syntax::AstNode;

pub(super) fn constant(v: &Value) -> C {
    match v {
        Value::Integer(n) => C::Int(*n),
        Value::Long(n) => C::Long(*n),
        Value::Float(n) => C::Float(*n),
        Value::Double(n) => C::Double(*n),
        Value::String(s) => C::String(s.clone()),
        Value::Utf16(u) => C::Utf16(u.clone()),
    }
}

pub(super) fn literal(expr: LiteralExpression<'_>, negative: bool) -> Result<(Ty, Option<Value>)> {
    let at = expr.syntax();
    let token = expr.literal().at(at)?;
    let (ty, value) = match K::from_raw(token.kind()) {
        K::NullLiteral => return Ok((Ty::Null, None)),
        K::BooleanLiteral => (
            Ty::Boolean,
            Value::Integer(i32::from(lexical_text(token) == "true")),
        ),
        K::CharacterLiteral => {
            let units = literal_utf16(token);
            let value = unescape(quoted(&units, at)?, false, at)?;
            let [unit] = value[..] else {
                return Err(error(at, "character must fit one UTF-16 code unit"));
            };
            (Ty::Char, Value::Integer(i32::from(unit)))
        }
        K::StringLiteral if !token.text().contains('\\') => {
            let text = token
                .text()
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .at(at)?;
            (Ty::string(), Value::String(text.to_owned()))
        }
        K::StringLiteral | K::TextBlockLiteral => {
            let units = literal_utf16(token);
            let value = if token.kind() == K::TextBlockLiteral.to_raw() {
                unescape(&text_block(&units, at)?, true, at)?
            } else {
                unescape(quoted(&units, at)?, false, at)?
            };
            let value = match String::from_utf16(&value) {
                Ok(text) => Value::String(text),
                Err(_) => Value::Utf16(value),
            };
            (Ty::string(), value)
        }
        K::IntegerLiteral => integer(&lexical_text(token), negative, at)?,
        K::FloatingPointLiteral => floating(&lexical_text(token), at)?,
        _ => return Err(unsupported(at, "literal")),
    };
    Ok((ty, Some(value)))
}

fn digits(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.contains('_') {
        raw.replace('_', "").into()
    } else {
        raw.into()
    }
}

fn integer(raw: &str, negative: bool, at: Node<'_>) -> Result<(Ty, Value)> {
    let long = raw.ends_with(['l', 'L']);
    let number = digits(raw.trim_end_matches(['l', 'L']));
    let (digits, radix) = if number.starts_with("0x") || number.starts_with("0X") {
        (&number[2..], 16)
    } else if number.starts_with("0b") || number.starts_with("0B") {
        (&number[2..], 2)
    } else if number.len() > 1 && number.starts_with('0') {
        (&number[1..], 8)
    } else {
        (number.as_ref(), 10)
    };
    let range = || error(at, "integer literal out of range");
    let value = u64::from_str_radix(digits, radix).map_err(|_| range())?;
    if long {
        if radix == 10 && value > i64::MAX.cast_unsigned() + u64::from(negative) {
            return Err(range());
        }
        Ok((Ty::Long, Value::Long(value.cast_signed())))
    } else {
        let n = u32::try_from(value).map_err(|_| range())?;
        if radix == 10 && n > i32::MAX.cast_unsigned() + u32::from(negative) {
            return Err(range());
        }
        Ok((Ty::Int, Value::Integer(n.cast_signed())))
    }
}

fn floating(raw: &str, at: Node<'_>) -> Result<(Ty, Value)> {
    let single = raw.ends_with(['f', 'F']);
    let raw = raw.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(raw);
    if raw.ends_with('_') {
        return Err(error(at, "underscore before floating-point suffix"));
    }
    let number = digits(raw);
    let invalid = || error(at, "floating-point literal out of range");
    let hex = number
        .strip_prefix("0x")
        .or_else(|| number.strip_prefix("0X"));
    if let Some(hex) = hex {
        if single {
            let bits = hex_bits(hex, 23, 127)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(invalid)?;
            return Ok((Ty::Float, Value::Float(f32::from_bits(bits))));
        }
        let bits = hex_bits(hex, 52, 1023).ok_or_else(invalid)?;
        return Ok((Ty::Double, Value::Double(f64::from_bits(bits))));
    }

    // JLS §3.10.2 rejects both overflow and a nonzero value rounded to zero.
    let nonzero = || {
        number
            .bytes()
            .take_while(|b| !matches!(b, b'e' | b'E'))
            .any(|b| matches!(b, b'1'..=b'9'))
    };
    if single {
        let n = number.parse::<f32>().map_err(|_| invalid())?;
        if !n.is_finite() || n == 0.0 && nonzero() {
            return Err(invalid());
        }
        Ok((Ty::Float, Value::Float(n)))
    } else {
        let n = number.parse::<f64>().map_err(|_| invalid())?;
        if !n.is_finite() || n == 0.0 && nonzero() {
            return Err(invalid());
        }
        Ok((Ty::Double, Value::Double(n)))
    }
}

// Round the original hexadecimal significand directly to the destination
// format. A detour through f64 can round f32 halfway cases twice. Keep at
// least 57 significant bits and record any nonzero low bits in a sticky bit.
fn hex_bits(hex: &str, fraction: i64, bias: i64) -> Option<u64> {
    let (digits, exponent) = hex.split_once(['p', 'P'])?;
    let mut mantissa = 0u64;
    let mut scale = 0i64;
    let mut sticky = false;
    let mut point = false;
    for ch in digits.chars() {
        if ch == '.' {
            point = true;
            continue;
        }
        let digit = u64::from(ch.to_digit(16)?);
        if point {
            scale -= 4;
        }
        if mantissa < 1 << 56 {
            mantissa = mantissa << 4 | digit;
        } else {
            scale += 4;
            sticky |= digit != 0;
        }
    }
    if mantissa == 0 {
        return Some(0);
    }
    scale = scale.checked_add(exponent.parse::<i64>().ok()?)?;
    if !(-2048..=1024).contains(&scale) {
        return None;
    }
    let top = 63 - i64::from(mantissa.leading_zeros()) + scale;
    // Subnormals have the same unit of least precision as the minimum normal.
    let biased = (top + bias).max(1);
    let shift = biased - bias - fraction - scale;
    let rounded = if shift <= 0 {
        mantissa << -shift
    } else if shift >= 64 {
        return None;
    } else {
        let half = 1 << (shift - 1);
        let lost = mantissa & ((half << 1) - 1);
        let kept = mantissa >> shift;
        kept + u64::from(lost > half || lost == half && (sticky || kept & 1 == 1))
    };
    // Adding the implicit leading bit to exponent-1 handles both subnormals
    // and carries from rounding a significand up to the next power of two.
    let encoded = (u64::try_from(biased - 1).ok()? << fraction) + rounded;
    let infinity = u64::try_from(2 * bias + 1).ok()? << fraction;
    (encoded != 0 && encoded < infinity).then_some(encoded)
}

fn quoted<'a>(units: &'a [u16], at: Node<'_>) -> Result<&'a [u16]> {
    if let [_, contents @ .., _] = units {
        Ok(contents)
    } else {
        Err(error(at, "unterminated literal"))
    }
}

// Character.isWhitespace excludes non-breaking spaces and includes the four
// ASCII information separators. All Java whitespace is in the BMP.
fn whitespace(unit: u16) -> bool {
    matches!(unit, 9..=13 | 0x1c..=0x20 | 0x1680 | 0x2000..=0x2006 | 0x2008..=0x200a | 0x2028..=0x2029 | 0x205f | 0x3000)
}

// JLS §3.10.6: normalize line terminators and strip incidental indentation
// before interpreting escapes. The closing delimiter participates in the
// minimum, including when the last line contains no text.
fn text_block(units: &[u16], at: Node<'_>) -> Result<Vec<u16>> {
    let [_, _, _, body @ .., _, _, _] = units else {
        return Err(error(at, "unterminated text block"));
    };
    let mut lines = Vec::with_capacity(body.len());
    let mut prev = None;
    for &unit in body {
        match unit {
            10 if prev == Some(13) => (),
            13 => lines.push(10),
            n => lines.push(n),
        }
        prev = Some(unit);
    }
    let first = lines.iter().position(|&c| c == 10).at(at)?;
    let lines = lines[first + 1..].split(|&c| c == 10);
    let indent = lines
        .clone()
        .rev()
        .enumerate()
        .filter_map(|(i, line)| {
            let n = line.iter().take_while(|&&c| whitespace(c)).count();
            (i == 0 || n < line.len()).then_some(n)
        })
        .min()
        .unwrap_or_default();

    let mut out = Vec::with_capacity(body.len());
    for (i, line) in lines.enumerate() {
        if i != 0 {
            out.push(10);
        }
        if let Some(end) = line.iter().rposition(|&c| !whitespace(c)) {
            out.extend_from_slice(&line[indent..=end]);
        }
    }
    Ok(out)
}

fn unescape(units: &[u16], block: bool, at: Node<'_>) -> Result<Vec<u16>> {
    let mut out = Vec::with_capacity(units.len());
    let mut chars = units.iter().copied().peekable();
    while let Some(unit) = chars.next() {
        if unit != u16::from(b'\\') {
            out.push(unit);
            continue;
        }
        let c = chars.next().and_then(|c| u8::try_from(c).ok()).at(at)?;
        out.push(u16::from(match c {
            b'b' => 8,
            b'f' => 12,
            b'n' => 10,
            b'r' => 13,
            b's' => 32,
            b't' => 9,
            b'\'' | b'"' | b'\\' => c,
            b'\n' if block => continue,
            b'0'..=b'7' => {
                let mut n = c - b'0';
                for _ in 0..if n < 4 { 2 } else { 1 } {
                    let Some(next @ b'0'..=b'7') = chars.peek().and_then(|&n| u8::try_from(n).ok())
                    else {
                        break;
                    };
                    chars.next();
                    n = n * 8 + (next - b'0');
                }
                n
            }
            _ => return Err(error(at, "invalid escape sequence")),
        }));
    }
    Ok(out)
}
