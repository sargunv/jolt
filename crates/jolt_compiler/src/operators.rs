//! Java numeric promotion, comparisons, short-circuiting and conversions.
use jolt_classfile::{Code, Condition as C, Invoke, Kind, Op};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::borrow::Cow;

use crate::{Node, Required, Result, body::Body, error, types::Ty};

impl<'s> Body<'s, '_, '_> {
    /// Retain the arguments of the first bound when comparing a type
    /// variable to a concrete type. Its JVM erasure alone loses, for example,
    /// the `T` in `T extends Comparable<T>`.
    pub(super) fn cast_bound<'t>(&mut self, ty: &'t Ty, at: Node<'_>) -> Result<Cow<'t, Ty>> {
        if let Ty::Variable(name, owner) = ty {
            let args = self.symbols.bound_arguments(self.class.unit, name, at)?;
            if !args.is_empty() {
                return Ok(Cow::Owned(Ty::Applied(owner.clone(), args)));
            }
            return Ok(Cow::Owned(Ty::Class(owner.clone())));
        }
        Ok(Cow::Borrowed(ty))
    }

    /// A value of type T can be read through any of T's interface
    /// bounds. Its descriptor retains only the first bound (§4.9).
    pub(super) fn secondary_assignment(
        &mut self,
        source: &Ty,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        let Ty::Variable(name, _) = source else {
            return Ok(false);
        };
        let Some(list) = crate::generics::variable(name, at).and_then(j::TypeParameter::bounds)
        else {
            return Ok(false);
        };
        for ty in crate::generics::bounds(list)?.into_iter().skip(1) {
            let bound = self.symbols.ty(self.class.unit, ty)?;
            if self.symbols.assignable(&bound, target, at)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// When assigning X to a parameterized type, its erasure proves only
    /// the raw relation. Check containment using the declared bound. Each
    /// '? super X' argument can introduce another obligation on X itself.
    /// A circular proof supplies no evidence of a subtype (§4.10.2).
    pub(super) fn variable_assignment(
        &mut self,
        source: &Ty,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        if self.symbols.intersection_bounds(source).is_some() {
            return self.symbols.assignable(source, target, at);
        }
        let bound = self.cast_bound(source, at)?;
        if bound.arguments().is_empty() {
            return self.symbols.assignable(source, target, at);
        }
        self.check_lower_bounds(source, &bound, target, &mut Vec::new(), &mut 128, at)
    }

    fn check_lower_bounds(
        &mut self,
        source: &Ty,
        bound: &Ty,
        target: &Ty,
        active: &mut Vec<Ty>,
        budget: &mut usize,
        at: Node<'_>,
    ) -> Result<bool> {
        // Bound both depth and total work for branching recursive bounds.
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| crate::unsupported(at, "complex type variable bounds"))?;
        if active.contains(target) || !self.symbols.assignable(bound, target, at)? {
            return Ok(false);
        }
        if !target
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Super(t) if **t == *source))
        {
            return Ok(true);
        }
        if active.len() == 16 {
            return Err(crate::unsupported(at, "recursive type variable bounds"));
        }
        active.push(target.clone());
        let args = self
            .symbols
            .supertype_arguments(bound, target.class_name().at(at)?, at)?;
        for (actual, required) in args.iter().zip(target.arguments()) {
            if matches!(required, Ty::Super(t) if **t == *source)
                && !actual.arguments().is_empty()
                && !self.check_lower_bounds(source, bound, actual, active, budget, at)?
            {
                return Ok(false);
            }
        }
        active.pop();
        Ok(true)
    }

    pub(super) fn cast(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<()> {
        if from.numeric() && to.numeric() {
            from.convert(to, &mut self.code);
            match to {
                Ty::Byte => self.code.emit(Op::I2B),
                Ty::Char => self.code.emit(Op::I2C),
                Ty::Short => self.code.emit(Op::I2S),
                _ => (),
            }
        } else if from.kind() == Kind::Ref && to.kind() == Kind::Ref {
            let source = self.cast_bound(from, at)?;
            let target = self.cast_bound(to, at)?;
            if !self.symbols.assignable(&source, &target, at)? {
                self.symbols.check_cast(&source, &target, at)?;
                let descriptor = to.descriptor();
                let name = descriptor
                    .strip_prefix('L')
                    .and_then(|s| s.strip_suffix(';'))
                    .unwrap_or(&descriptor);
                self.code.checkcast(name);
            }
        } else if *to != Ty::Void && self.symbols.convertible(from, to, at)? {
            // JLS §5.5 permits boxing with reference widening, and
            // unboxing with primitive widening.
            from.adapt(to, &mut self.code);
        } else if from.kind() == Kind::Ref
            && *from != Ty::Null
            && let Some(wrapper) = to.wrapper()
        {
            // A cast from Object to int checks specifically for Integer.
            // Calling Number.intValue() would incorrectly accept Long.
            let boxed = Ty::Class(wrapper.into());
            let source = self.cast_bound(from, at)?;
            if !self.symbols.assignable(&boxed, &source, at)?
                || source
                    .arguments()
                    .iter()
                    .any(|a| matches!(a, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
            {
                return Err(error(at, format!("invalid cast from {from} to {to}")));
            }
            self.code.checkcast(wrapper);
            boxed.unbox(&mut self.code);
        } else {
            return Err(error(at, format!("invalid cast from {from} to {to}")));
        }
        Ok(())
    }

    pub(super) fn unary(&mut self, e: j::Expression<'s>, op: &str) -> Result<Ty> {
        let at = e.syntax();
        let ty = if op == "-"
            && let j::Expression::LiteralExpression(l) = e
        {
            self.literal(l, true)?
        } else {
            self.expr(e)?
        };
        let ty = ty.unbox(&mut self.code);
        if op == "!" && ty == Ty::Boolean {
            self.code.int(1);
            self.code.emit(Op::IXor);
            return Ok(ty);
        }
        let result = ty.promote(&Ty::Int, at)?;
        match (op, &result) {
            ("+", _) => (),
            ("-", Ty::Int) => self.code.emit(Op::INeg),
            ("-", Ty::Long) => self.code.emit(Op::LNeg),
            ("-", Ty::Float) => self.code.emit(Op::FNeg),
            ("-", Ty::Double) => self.code.emit(Op::DNeg),
            ("~", Ty::Int) => {
                self.code.int(-1);
                self.code.emit(Op::IXor);
            }
            ("~", Ty::Long) => {
                self.code.constant(jolt_classfile::Constant::Long(-1));
                self.code.emit(Op::LXor);
            }
            _ => return Err(error(at, format!("invalid unary operator {op} for {ty}"))),
        }
        Ok(result)
    }

    pub(super) fn binary(&mut self, b: j::BinaryExpression<'s>) -> Result<Ty> {
        let at = b.syntax();
        let op = &*j::lexical_text(b.operator().at(at)?);
        let mut l = b.left().at(at)?;
        let r = b.right().at(at)?;
        if matches!(op, "&&" | "||") {
            return self.boolean_value(j::Expression::BinaryExpression(b));
        }
        // Evaluate the left spine iteratively, retaining Java's promotion
        // and evaluation order at each operator. Stop at a constant prefix
        // so a folded String still has the required interned identity.
        let mut spine = Vec::new();
        while let j::Expression::BinaryExpression(inner) = l {
            let op = j::lexical_text(inner.operator().at(at)?);
            if matches!(op.as_ref(), "&&" | "||") {
                break;
            }
            spine.push(inner);
            l = inner.left().at(at)?;
        }
        let mut left = if let Some((ty, value)) = crate::constants::prefix(self, l, &mut spine)? {
            self.code.constant(crate::literals::constant(&value));
            ty
        } else {
            self.expr(l)?
        };
        for inner in spine.into_iter().rev() {
            let op = j::lexical_text(inner.operator().at(at)?);
            let (right, fragment) = self.fragment(inner.right().at(at)?)?;
            left = self.combine(&left, &op, &right, fragment, inner.syntax())?;
        }
        let (right, fragment) = self.fragment(r)?;
        self.combine(&left, op, &right, fragment, at)
    }

    pub(super) fn combine(
        &mut self,
        l: &Ty,
        op: &str,
        r: &Ty,
        fragment: Code,
        at: Node<'_>,
    ) -> Result<Ty> {
        if op == "+"
            && (matches!(l,Ty::Class(s) if s=="java/lang/String")
                || matches!(r,Ty::Class(s) if s=="java/lang/String"))
        {
            if *l == Ty::Void || *r == Ty::Void {
                return Err(error(at, "void in string concatenation"));
            }
            // Convert a mutable reference before evaluating the right
            // operand, which may change it (JLS §15.18.1).
            let left = if l.kind() == Kind::Ref && *l != Ty::string() {
                self.code.invoke(
                    Invoke::Static,
                    "java/lang/String",
                    "valueOf",
                    "(Ljava/lang/Object;)Ljava/lang/String;",
                );
                Ty::string().descriptor()
            } else {
                l.descriptor()
            };
            self.code.append(fragment);
            self.code.concat(&left, &r.descriptor());
            return Ok(Ty::string());
        }
        if matches!(op, "==" | "!=") && l.kind() == Kind::Ref && r.kind() == Kind::Ref {
            let left = self.cast_bound(l, at)?;
            let right = self.cast_bound(r, at)?;
            self.symbols.check_cast(&left, &right, at)?;
            self.code.append(fragment);
            self.boolean(if op == "==" { C::RefEq } else { C::RefNe });
            return Ok(Ty::Boolean);
        }
        let mut fragment = fragment;
        let l = &l.unbox(&mut self.code);
        let r = &r.unbox(&mut fragment);
        if matches!(op, "<<" | ">>" | ">>>") {
            if !l.integral() || !r.integral() {
                return Err(error(at, "shift requires integers"));
            }
            self.code.append(fragment);
            r.convert(&Ty::Int, &mut self.code);
            let ty = l.promote(&Ty::Int, at)?;
            self.code.emit(arithmetic(&ty, op, at)?);
            return Ok(ty);
        }
        let ty = if l == &Ty::Boolean && r == l && matches!(op, "==" | "!=" | "&" | "|" | "^") {
            Ty::Boolean
        } else {
            l.promote(r, at)?
        };
        l.convert(&ty, &mut self.code);
        self.code.append(fragment);
        r.convert(&ty, &mut self.code);
        if matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=") {
            let lower = matches!(op, "<" | "<=");
            match ty {
                Ty::Double => self.code.emit(if lower { Op::DCmpG } else { Op::DCmpL }),
                Ty::Float => self.code.emit(if lower { Op::FCmpG } else { Op::FCmpL }),
                Ty::Long => self.code.emit(Op::LCmp),
                _ => (),
            }
            let (unary, binary) = match op {
                "==" => (C::Eq, C::IntEq),
                "!=" => (C::Ne, C::IntNe),
                "<" => (C::Lt, C::IntLt),
                ">" => (C::Gt, C::IntGt),
                "<=" => (C::Le, C::IntLe),
                _ => (C::Ge, C::IntGe),
            };
            self.boolean(if ty.kind() == Kind::Int {
                binary
            } else {
                unary
            });
            return Ok(Ty::Boolean);
        }
        self.code.emit(arithmetic(&ty, op, at)?);
        Ok(ty)
    }

    fn boolean(&mut self, condition: C) {
        let yes = self.code.label();
        let done = self.code.label();
        self.code.jump(condition, yes);
        self.code.int(0);
        self.code.goto(done);
        self.code.bind(yes);
        self.code.int(1);
        self.code.bind(done);
    }
}

fn arithmetic(ty: &Ty, op: &str, at: Node<'_>) -> Result<Op> {
    let options = match op {
        "+" => [Op::IAdd, Op::LAdd, Op::FAdd, Op::DAdd],
        "-" => [Op::ISub, Op::LSub, Op::FSub, Op::DSub],
        "*" => [Op::IMul, Op::LMul, Op::FMul, Op::DMul],
        "/" => [Op::IDiv, Op::LDiv, Op::FDiv, Op::DDiv],
        "%" => [Op::IRem, Op::LRem, Op::FRem, Op::DRem],
        _ if ty.integral() || *ty == Ty::Boolean => {
            let (int, long) = match op {
                "&" => (Op::IAnd, Op::LAnd),
                "|" => (Op::IOr, Op::LOr),
                "^" => (Op::IXor, Op::LXor),
                "<<" => (Op::IShl, Op::LShl),
                ">>" => (Op::IShr, Op::LShr),
                ">>>" => (Op::IUShr, Op::LUShr),
                _ => return Err(error(at, format!("invalid operator {op}"))),
            };
            return Ok(if *ty == Ty::Long { long } else { int });
        }
        _ => return Err(error(at, "integral operands required")),
    };
    Ok(options[match ty {
        Ty::Long => 1,
        Ty::Float => 2,
        Ty::Double => 3,
        _ => 0,
    }])
}
