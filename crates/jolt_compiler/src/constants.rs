//! JLS §15.29 compile-time expressions. A failed probe hands the original
//! tree to normal type checking. Only a complete, well-typed expression may
//! bypass lowering, since even skipped branches have to type-check.
use jolt_classfile::access;
use jolt_classpath::Constant as C;
use jolt_java_syntax::{self as j, Expression as E};
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

use crate::{
    Required, Result,
    body::{Body, Local},
    declarations::{Declaration, Implementation, Initializer},
    error,
    expression::Receiver,
    literals,
    symbols::{Resolved, Symbols},
    types::Ty,
    unsupported,
};

type Value = (Ty, C);
type Key<'a> = (&'a str, &'a str);

// Bound both recursion and the number of times a dynamic subtree can be
// revisited by an enclosing probe. String growth is separately bounded by
// the class file's u16 modified UTF-8 length.
const DEPTH: usize = 64;

struct Field<'a> {
    class: &'a Declaration<'a>,
    ty: &'a Ty,
    expression: Option<E<'a>>,
    index: usize,
}

struct Eval<'a, 'p> {
    symbols: &'a mut Symbols<'p>,
    locals: &'a [Local<'a>],
    pending: HashMap<&'a str, HashMap<&'a str, Field<'a>>>,
    failure: Option<crate::Diagnostic>,
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    initializer: Option<bool>,
    class: &'a Declaration<'a>,
    index: Option<usize>,
    is_static: bool,
}

/// Resolve field dependencies before emitting any class. Enqueue each final
/// field once, then consume it on the first visit. Qualified cyclic references
/// remain ordinary runtime initializers (§8.3.3).
pub(super) fn fields(
    classes: &mut [Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<(), crate::Diagnostic> {
    let mut pending: HashMap<_, HashMap<_, _>> = HashMap::new();
    let mut order = vec![];
    for class in classes.iter() {
        let definitions = &symbols.source[&class.name].fields;
        if !definitions.iter().any(|f| f.access & access::FINAL != 0) {
            continue;
        }
        let indices: HashMap<_, _> = definitions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.as_str(), i))
            .collect();
        for init in &class.initializers {
            let Initializer::Field {
                name, ty, value, ..
            } = init
            else {
                continue;
            };
            let index = indices[name];
            if definitions[index].access & access::FINAL == 0 {
                continue;
            }
            if let Some(expression) = value.value().and_then(|v| E::cast(v.syntax())) {
                let key = (class.name.as_str(), *name);
                pending.entry(key.0).or_default().insert(
                    key.1,
                    Field {
                        class,
                        ty,
                        expression: Some(expression),
                        index,
                    },
                );
                order.push(key);
            }
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    let mut eval = Eval {
        symbols,
        locals: &[],
        pending,
        failure: None,
    };
    for key in order {
        eval.field(key, DEPTH);
        if let Some(message) = eval.failure {
            return Err(message);
        }
    }
    // A static constant is initialized by the JVM, before <clinit>. Instance
    // constants still need their putfield in every constructor.
    for class in classes {
        let definitions = &symbols.source[&class.name].fields;
        let folded: HashSet<_> = definitions
            .iter()
            .filter(|f| f.constant.is_some())
            .map(|f| f.name.as_str())
            .collect();
        class.initializers.retain(|init| match init {
            Initializer::Field {
                name,
                is_static: true,
                ..
            } => !folded.contains(name),
            _ => true,
        });
        // Enum constants are constructed by <clinit> independently of
        // ordinary field initializers, including when all of those fold.
        if class.header.flags & access::ENUM == 0
            && !class.finals.iter().any(|(_, is_static)| *is_static)
            && !class.initializers.iter().any(|init| {
                matches!(
                    init,
                    Initializer::Field {
                        is_static: true,
                        ..
                    } | Initializer::Block(_, true)
                )
            })
        {
            class
                .methods
                .retain(|m| !matches!(m.body, Implementation::StaticInit));
        }
    }
    Ok(())
}

/// Annotation element values have assignment context but no method body.
pub(super) fn annotation(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    locals: &[Local<'_>],
    expr: E<'_>,
    ty: &Ty,
) -> Result<C> {
    let scope = Scope {
        initializer: None,
        class,
        index: None,
        is_static: true,
    };
    let mut eval = Eval {
        symbols,
        locals,
        pending: HashMap::new(),
        failure: None,
    };
    eval.eval(scope, expr, DEPTH)
        .and_then(|value| assigned(value, ty))
        .ok_or_else(|| {
            error(
                expr.syntax(),
                format!("expected a compile-time constant of type {ty}"),
            )
        })
}

pub(super) fn expression(body: &mut Body<'_, '_, '_>, expr: E<'_>) -> Result<Option<Value>> {
    match expr {
        E::LiteralExpression(lit) => return Ok(literal(lit, false)),
        E::NameExpression(_)
        | E::FieldAccessExpression(_)
        | E::ParenthesizedExpression(_)
        | E::BinaryExpression(_)
        | E::ConditionalExpression(_)
        | E::UnaryExpression(_)
        | E::CastExpression(_) => (),
        _ => return Ok(None),
    }
    let scope = Scope {
        initializer: body.initializing,
        class: body.class,
        index: None,
        // An instance constant still denotes a forbidden receiver when
        // read before the constructor invocation (JLS §8.8.7.1).
        is_static: body.is_static() || body.early_receiver(),
    };
    let mut eval = Eval {
        symbols: body.symbols,
        locals: &body.locals,
        pending: HashMap::new(),
        failure: None,
    };
    let value = eval.eval(scope, expr, DEPTH);
    if eval.failure.is_some() {
        return Err(error(expr.syntax(), "constant string too long"));
    }
    Ok(value)
}

/// Fold the constant prefix of a dynamic binary chain once. Probing
/// every successively shorter prefix separately would take quadratic time.
pub(super) fn prefix<'s>(
    body: &mut Body<'_, '_, '_>,
    mut left: E<'s>,
    spine: &mut Vec<j::BinaryExpression<'s>>,
) -> Result<Option<Value>> {
    if spine.is_empty() {
        return Ok(None);
    }
    let Some(mut value) = expression(body, left)? else {
        return Ok(None);
    };
    while let Some(&node) = spine.last() {
        let at = node.syntax();
        let Some(right) = expression(body, node.right().at(at)?)? else {
            break;
        };
        let op = j::lexical_text(node.operator().at(at)?);
        let Some(next) = binary(value, &op, right) else {
            // For example, integer division by zero is a runtime operation.
            // Recover the consumed prefix and leave that operator in place.
            return expression(body, left);
        };
        if matches!(&next.1, C::Utf16(s) if s.len() > usize::from(u16::MAX)) {
            return Err(error(at, "constant string too long"));
        }
        value = next;
        left = E::BinaryExpression(node);
        spine.pop();
    }
    Ok(Some(value))
}

impl Eval<'_, '_> {
    fn field(&mut self, key: Key<'_>, depth: usize) -> Option<Value> {
        let (owner, name) = key;
        let field = self.pending.get_mut(owner)?.get_mut(name)?;
        let expression = field.expression.take()?;
        let (class, index, ty) = (field.class, field.index, field.ty);
        if depth == 0 {
            self.failure = Some(class.unit.source.diagnostic(unsupported(
                expression.syntax(),
                "constant dependency depth",
            )));
            return None;
        }
        let scope = Scope {
            initializer: None,
            class,
            index: Some(index),
            is_static: self.symbols.source[owner].fields[index].access & access::STATIC != 0,
        };
        let value = self.eval(scope, expression, depth)?;
        let c = assigned(value, ty)?;
        self.symbols.source.get_mut(owner)?.fields[index].constant = Some(c.clone());
        Some((ty.clone(), c))
    }

    fn eval(&mut self, scope: Scope<'_>, expr: E<'_>, depth: usize) -> Option<Value> {
        let depth = depth.checked_sub(1)?;
        let at = expr.syntax();
        match expr {
            E::LiteralExpression(lit) => literal(lit, false),
            E::ParenthesizedExpression(p) => self.eval(scope, p.expression()?, depth),
            E::NameExpression(n) => {
                let name = scope.class.unit.text(n.identifier()?);
                if let Some(local) = self.locals.iter().rev().find(|l| l.name == name) {
                    return Some((local.ty.clone(), local.constant.clone()?));
                }
                if let Some(index) = scope.class.lexical_capture(name) {
                    if scope.is_static {
                        return None;
                    }
                    let c = &scope.class.captures[index];
                    return Some((c.ty.clone(), c.constant.clone()?));
                }
                if scope
                    .initializer
                    .is_some_and(|mode| scope.class.forward_read(name, at, mode))
                {
                    // The ordinary read path diagnoses this simple name.
                    return None;
                }
                self.simple_constant(scope, name, at, depth)
            }
            E::FieldAccessExpression(f) => self.qualified_field(scope, f, depth),
            E::UnaryExpression(u) => {
                let op = j::lexical_text(u.operator()?);
                let operand = u.operand()?;
                let value = if op == "-"
                    && let E::LiteralExpression(l) = operand
                {
                    literal(l, true)?
                } else {
                    self.eval(scope, operand, depth)?
                };
                unary(&op, value)
            }
            E::BinaryExpression(b) => {
                // The parser constructs long additive chains iteratively.
                // Fold in source order with one growing UTF-16 buffer,
                // charging depth only for nested expressions.
                let mut left = b.left()?;
                let mut spine = Vec::new();
                while let E::BinaryExpression(inner) = left {
                    spine.push(inner);
                    left = inner.left()?;
                }
                let mut result = self.eval(scope, left, depth)?;
                for node in spine.into_iter().rev().chain(std::iter::once(b)) {
                    let right = self.eval(scope, node.right()?, depth)?;
                    result = binary(result, &j::lexical_text(node.operator()?), right)?;
                    if let C::Utf16(s) = &result.1
                        && s.len() > usize::from(u16::MAX)
                    {
                        self.failure = Some(
                            scope
                                .class
                                .unit
                                .source
                                .diagnostic(error(node.syntax(), "constant string too long")),
                        );
                        return None;
                    }
                }
                Some(result)
            }
            E::ConditionalExpression(c) => {
                let (Ty::Boolean, C::Integer(test)) = self.eval(scope, c.condition()?, depth)?
                else {
                    return None;
                };
                let yes = self.eval(scope, c.then_expression()?, depth)?;
                let no = self.eval(scope, c.else_expression()?, depth)?;
                conditional(test != 0, yes, no, at)
            }
            E::CastExpression(c) => {
                let target = self.symbols.ty(scope.class.unit, c.r#type()?).ok()?;
                let value = self.eval(scope, c.expression()?, depth)?;
                let result = convert(value, &target)?;
                if scope.class.unit.lexical.annotated.contains(&at.id()) {
                    crate::annotations::constant_cast(scope.class, self.symbols, self.locals, c)
                        .ok()?;
                }
                Some((target, result))
            }
            _ => None,
        }
    }

    fn qualified_field(
        &mut self,
        scope: Scope<'_>,
        f: j::FieldAccessExpression<'_>,
        depth: usize,
    ) -> Option<Value> {
        let at = f.syntax();
        let mut head = f.receiver()?;
        let mut parts = Vec::new();
        while let E::FieldAccessExpression(part) = head {
            // Match the limit on speculative type prefixes in receiver_head.
            if parts.len() == 32 {
                return None;
            }
            parts.push(scope.class.unit.text(part.name()?));
            head = part.receiver()?;
        }
        let E::NameExpression(n) = head else {
            return None;
        };
        let name = scope.class.unit.text(n.identifier()?);
        if self.locals.iter().any(|l| l.name == name)
            || scope.class.lexical_capture(name).is_some()
            || self
                .symbols
                .simple_field(scope.class.unit, &scope.class.name, name, at)
                .ok()?
                .is_some()
        {
            return None;
        }
        parts.push(name);
        parts.reverse();
        let qualifier = self
            .symbols
            .expression_qualifier(scope.class.unit, &parts.join("/"), at)
            .ok()??;
        let name = scope.class.unit.text(f.name()?);
        let field = match qualifier {
            Receiver::Type(owner) => self
                .symbols
                .field(&scope.class.name, &owner, name, true, at),
            Receiver::TypeVariable(variable, owner) => self.symbols.variable_field(
                scope.class.unit,
                &scope.class.name,
                &variable,
                &owner,
                name,
                at,
            ),
            _ => return None,
        }
        .ok()??;
        self.constant_field(field, true, at, depth)
    }

    fn simple_constant(
        &mut self,
        scope: Scope<'_>,
        name: &str,
        at: crate::Node<'_>,
        depth: usize,
    ) -> Option<Value> {
        let owner = scope.class.name.as_str();
        if let Some(index) = scope.index
            && let Some(field) = self.pending.get(owner).and_then(|map| map.get(name))
        {
            let fields = &self.symbols.source[&scope.class.name].fields;
            let target = &fields[field.index];
            if (fields[index].access ^ target.access) & access::STATIC == 0 && field.index >= index
            {
                self.failure = Some(
                    scope
                        .class
                        .unit
                        .source
                        .diagnostic(error(at, "illegal forward reference")),
                );
                return None;
            }
            if target.access & access::STATIC == 0 && scope.is_static {
                return None;
            }
            if let Some(c) = &target.constant {
                return Some((field.ty.clone(), c.clone()));
            }
            return self.field((owner, name), depth);
        }
        let field = self
            .symbols
            .simple_field(scope.class.unit, owner, name, at)
            .ok()??;
        self.constant_field(field, scope.is_static, at, depth)
    }

    fn constant_field(
        &mut self,
        r: Resolved,
        require_static: bool,
        at: crate::Node<'_>,
        depth: usize,
    ) -> Option<Value> {
        if r.member.access & access::FINAL == 0
            || (r.member.access & access::STATIC == 0 && require_static)
        {
            return None;
        }
        if let Some(c) = r.member.constant {
            return Some((Ty::parse(&r.member.descriptor, at).ok()?, c));
        }
        self.field((&r.owner, &r.member.name), depth)
    }
}

// JLS §15.25 table 15.25-B gives constants of type int a special
// narrowing conversion. A conditional can therefore select a char overload.
fn conditional(test: bool, yes: Value, no: Value, at: crate::Node<'_>) -> Option<Value> {
    if yes.0 == no.0 {
        return Some(if test { yes } else { no });
    }
    let ty = match (&yes.0, &no.0) {
        (Ty::Short, Ty::Byte) | (Ty::Byte, Ty::Short) => Ty::Short,
        (Ty::Int, other) if fits(&yes, other) => other.clone(),
        (other, Ty::Int) if fits(&no, other) => other.clone(),
        _ => yes.0.promote(&no.0, at).ok()?,
    };
    let c = convert(if test { yes } else { no }, &ty)?;
    Some((ty, c))
}

fn literal(lit: j::LiteralExpression<'_>, negative: bool) -> Option<Value> {
    let (ty, c) = literals::literal(lit, negative).ok()?;
    Some((ty, c?))
}

pub(super) fn assigned(value: Value, target: &Ty) -> Option<C> {
    if !value.0.widens_to(target) && !fits(&value, target) {
        return None;
    }
    convert(value, target)
}

pub(super) fn fits(value: &Value, target: &Ty) -> bool {
    let (Ty::Byte | Ty::Short | Ty::Char | Ty::Int, C::Integer(n)) = value else {
        return false;
    };
    match target {
        Ty::Byte => i8::try_from(*n).is_ok(),
        Ty::Char => u16::try_from(*n).is_ok(),
        Ty::Short => i16::try_from(*n).is_ok(),
        _ => false,
    }
}

// Java primitive casts deliberately truncate integers, round floating point,
// and saturate float-to-integer conversions (§5.1.2 and §5.1.3).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "JLS primitive conversions"
)]
fn convert((from, c): Value, target: &Ty) -> Option<C> {
    if &from == target {
        return Some(c);
    }
    if !from.numeric() || !target.numeric() {
        return None;
    }
    macro_rules! to {
        ($t:ty) => {
            match c {
                C::Integer(i) => i as $t,
                C::Long(i) => i as $t,
                C::Float(f) => f as $t,
                C::Double(f) => f as $t,
                _ => return None,
            }
        };
    }
    Some(match target {
        Ty::Byte => C::Integer(i32::from(to!(i32) as i8)),
        Ty::Short => C::Integer(i32::from(to!(i32) as i16)),
        Ty::Char => C::Integer(i32::from(to!(i32) as u16)),
        Ty::Int => C::Integer(to!(i32)),
        Ty::Long => C::Long(to!(i64)),
        Ty::Float => C::Float(to!(f32)),
        Ty::Double => C::Double(to!(f64)),
        _ => return None,
    })
}

fn boolean(value: bool) -> Value {
    (Ty::Boolean, C::Integer(i32::from(value)))
}

fn unary(op: &str, (ty, c): Value) -> Option<Value> {
    if ty == Ty::Boolean {
        return (op == "!").then_some(boolean(c == C::Integer(0)));
    }
    if !ty.numeric() {
        return None;
    }
    let ty = if matches!(ty, Ty::Byte | Ty::Short | Ty::Char) {
        Ty::Int
    } else {
        ty
    };
    let result = match (op, c) {
        ("+", v) => v,
        ("-", C::Integer(n)) => C::Integer(n.wrapping_neg()),
        ("-", C::Long(n)) => C::Long(n.wrapping_neg()),
        ("-", C::Float(f)) => C::Float(-f),
        ("-", C::Double(f)) => C::Double(-f),
        ("~", C::Integer(n)) => C::Integer(!n),
        ("~", C::Long(n)) => C::Long(!n),
        _ => return None,
    };
    Some((ty, result))
}

/// Concatenation is defined on UTF-16 code units. Carry a growable buffer
/// through the left spine, including lone surrogates.
pub(super) fn text((ty, c): Value) -> Option<Vec<u16>> {
    let s = match c {
        C::Utf16(units) => return Some(units),
        C::String(s) => s,
        C::Integer(n) if ty == Ty::Char => return Some(vec![u16::try_from(n).ok()?]),
        C::Integer(n) if ty == Ty::Boolean => (n != 0).to_string(),
        C::Integer(n) => n.to_string(),
        C::Long(n) => n.to_string(),
        C::Float(f) => decimal(f),
        C::Double(f) => decimal(f),
    };
    Some(s.encode_utf16().collect())
}

// Float.toString and Double.toString require a closest shortest decimal,
// with at least two significant digits considered. Rust gives the shortest
// length. Round at that precision (ties to even), keeping the original if
// the adjacent decimal would not round back at a power-of-two boundary.
fn decimal<T: std::fmt::LowerExp + Copy + PartialEq + std::str::FromStr>(value: T) -> String {
    let shortest = format!("{value:e}");
    let Some((mantissa, _)) = shortest.split_once('e') else {
        return shortest.replace("inf", "Infinity");
    };
    let precision = mantissa
        .split_once('.')
        .map_or(1, |(_, fraction)| fraction.len());
    let rounded = format!("{value:.precision$e}");
    let rep = if rounded.parse::<T>().ok() == Some(value) {
        &rounded
    } else {
        &shortest
    };
    let Some((mantissa, exp)) = rep.split_once('e') else {
        return shortest;
    };
    let Ok(exponent) = exp.parse::<i32>() else {
        return shortest;
    };
    if !(-3..7).contains(&exponent) {
        return format!("{mantissa}E{exponent}");
    }
    let sign = if mantissa.starts_with('-') { "-" } else { "" };
    let digits = mantissa.trim_start_matches('-').replace('.', "");
    let digits = digits.trim_end_matches('0');
    if digits.is_empty() {
        return format!("{sign}0.0");
    }
    if exponent < 0 {
        return format!(
            "{sign}0.{}{digits}",
            "0".repeat(exponent.unsigned_abs() as usize - 1)
        );
    }
    let point = exponent.unsigned_abs() as usize + 1;
    if point >= digits.len() {
        return format!("{sign}{digits}{}.0", "0".repeat(point - digits.len()));
    }
    format!("{sign}{}.{}", &digits[..point], &digits[point..])
}

fn binary(left: Value, op: &str, right: Value) -> Option<Value> {
    if matches!(left.1, C::String(_) | C::Utf16(_)) || matches!(right.1, C::String(_) | C::Utf16(_))
    {
        if op == "+" {
            let mut result = text(left)?;
            result.extend(text(right)?);
            return Some((Ty::string(), C::Utf16(result)));
        }
        if matches!(op, "==" | "!=") && left.0 == right.0 {
            return Some(boolean((text(left)? == text(right)?) == (op == "==")));
        }
        return None;
    }
    if left.0 == Ty::Boolean && right.0 == Ty::Boolean {
        let a = left.1 != C::Integer(0);
        let b = right.1 != C::Integer(0);
        return Some(boolean(match op {
            "&&" | "&" => a && b,
            "||" | "|" => a || b,
            "^" | "!=" => a != b,
            "==" => a == b,
            _ => return None,
        }));
    }
    if !left.0.numeric() || !right.0.numeric() {
        return None;
    }
    if matches!(op, "<<" | ">>" | ">>>") {
        return shift(&left.1, op, &right.1);
    }
    let ty = [Ty::Double, Ty::Float, Ty::Long]
        .into_iter()
        .find(|t| *t == left.0 || *t == right.0)
        .unwrap_or(Ty::Int);
    let a = convert(left, &ty)?;
    let b = convert(right, &ty)?;
    if matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=") {
        let order = match (a, b) {
            (C::Integer(a), C::Integer(b)) => a.partial_cmp(&b),
            (C::Long(a), C::Long(b)) => a.partial_cmp(&b),
            (C::Float(a), C::Float(b)) => a.partial_cmp(&b),
            (C::Double(a), C::Double(b)) => a.partial_cmp(&b),
            _ => return None,
        };
        return Some(boolean(order.map_or(op == "!=", |o| match op {
            "==" => o.is_eq(),
            "!=" => o.is_ne(),
            "<" => o.is_lt(),
            ">" => o.is_gt(),
            "<=" => o.is_le(),
            _ => o.is_ge(),
        })));
    }
    macro_rules! integer {
        ($a:expr,$b:expr) => {
            match op {
                "+" => $a.wrapping_add($b),
                "-" => $a.wrapping_sub($b),
                "*" => $a.wrapping_mul($b),
                "/" if $b != 0 => $a.wrapping_div($b),
                "%" if $b != 0 => $a.wrapping_rem($b),
                "&" => $a & $b,
                "|" => $a | $b,
                "^" => $a ^ $b,
                _ => return None,
            }
        };
    }
    macro_rules! float {
        ($a:expr,$b:expr) => {
            match op {
                "+" => $a + $b,
                "-" => $a - $b,
                "*" => $a * $b,
                "/" => $a / $b,
                "%" => $a % $b,
                _ => return None,
            }
        };
    }
    let result = match (a, b) {
        (C::Integer(a), C::Integer(b)) => C::Integer(integer!(a, b)),
        (C::Long(a), C::Long(b)) => C::Long(integer!(a, b)),
        (C::Float(a), C::Float(b)) => C::Float(float!(a, b)),
        (C::Double(a), C::Double(b)) => C::Double(float!(a, b)),
        _ => return None,
    };
    Some((ty, result))
}

fn shift(left: &C, op: &str, right: &C) -> Option<Value> {
    let shift = match right {
        C::Integer(i) => i.cast_unsigned(),
        C::Long(n) => u32::try_from(n & 63).ok()?,
        _ => return None,
    };
    macro_rules! shift {
        ($n:expr) => {
            match op {
                "<<" => $n.wrapping_shl(shift),
                ">>" => $n.wrapping_shr(shift),
                _ => $n.cast_unsigned().wrapping_shr(shift).cast_signed(),
            }
        };
    }
    match left {
        C::Integer(i) => Some((Ty::Int, C::Integer(shift!(i)))),
        C::Long(n) => Some((Ty::Long, C::Long(shift!(n)))),
        _ => None,
    }
}
