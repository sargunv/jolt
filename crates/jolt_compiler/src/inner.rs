//! Enclosing instances (JLS §§8.1.3, 8.8.1, 15.9.2). Keep JVM descriptors
//! intact. Overload resolution and generic signatures see source parameters.
use crate::{
    Node, Required, Result,
    body::Body,
    declarations::{Declaration, Method},
    error, feature, item,
    symbols::{Symbols, qualified},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Class as Writer, Code, Field, Invoke, Kind, Op, access};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::cell::Cell;

pub(super) struct Inner {
    owner: String,
    field: String,
    retained: Cell<bool>,
}

impl Inner {
    pub(super) fn new(owner: String) -> Self {
        Self {
            owner,
            field: "this$0".into(),
            retained: Cell::new(false),
        }
    }

    pub(super) fn prepare(&mut self, methods: &mut [Method<'_>], fields: &[Member]) {
        while fields.iter().any(|f| f.name == self.field) {
            self.field.push('$');
        }
        let descriptor = format!("L{};", self.owner);
        for m in methods {
            if m.member.name == "<init>" {
                m.member.descriptor.insert_str(1, &descriptor);
            }
        }
    }

    pub(super) fn emit(
        &self,
        class: &Declaration<'_>,
        symbols: &mut Symbols<'_>,
        out: &mut Writer,
        constructors: Vec<(&Method<'_>, Code)>,
    ) -> Result<()> {
        // javac preserves this field for serialization compatibility, even
        // if the class only needs its enclosing instance during construction.
        let retain = self.retained.get()
            || symbols.hierarchy(&class.name, class.header.node, |c| {
                c.name == "java/io/Serializable"
            })?;
        let descriptor = format!("L{};", self.owner);
        if retain {
            out.field(
                access::FINAL | access::SYNTHETIC,
                &self.field,
                &descriptor,
                None,
            );
        }
        for (m, body) in constructors {
            let mut code = Code::new();
            if m.delegates_to.get().is_none() {
                if retain {
                    code.load(Kind::Ref, 0);
                }
                code.load(Kind::Ref, 1);
                check_qualifier(&mut code);
                if retain {
                    // Must precede super(): it may call an overridden method.
                    code.field(Field::PutField, &class.name, &self.field, &descriptor);
                } else {
                    code.emit(Op::Pop);
                }
            }
            code.append(body);
            out.method_with_metadata(
                m.member.access,
                "<init>",
                &m.member.descriptor,
                Some(code),
                &m.member.exceptions,
                &crate::annotations::method(class, m, symbols)?,
            );
        }
        Ok(())
    }
}

pub(super) fn check_qualifier(code: &mut Code) {
    code.emit(Op::Dup);
    code.invoke(
        Invoke::Static,
        "java/util/Objects",
        "requireNonNull",
        "(Ljava/lang/Object;)Ljava/lang/Object;",
    );
    code.emit(Op::Pop);
}

impl Symbols<'_> {
    pub(super) fn source_parameters(
        &mut self,
        owner: &str,
        name: &str,
        desc: &str,
        at: Node<'_>,
    ) -> Result<(Vec<Ty>, Ty)> {
        let (mut params, ret) = Ty::method(desc, at)?;
        if name == "<init>"
            && let Some(outer) = &self.get(owner, at)?.enclosing_class
        {
            if params.first().and_then(Ty::class_name) != Some(outer.as_str()) {
                return Err(unsupported(
                    at,
                    "inner constructor missing enclosing argument",
                ));
            }
            params.remove(0);
        }
        Ok((params, ret))
    }
}

impl<'s> Body<'s, '_, '_> {
    /// Evaluate the given qualifier once. Java checks for null before
    /// evaluating constructor arguments, including a varargs array.
    pub(super) fn qualified_new(
        &mut self,
        q: j::Expression<'s>,
        ty: j::Type<'s>,
    ) -> Result<(Ty, Code)> {
        let at = ty.syntax();
        let j::Type::ClassType(c) = ty else {
            return Err(feature(at));
        };
        let mut segments = c.segments().at(at)?.elements().filter_map(item);
        let segment = segments.next().at(at)?;
        let simple = qualified(segment.name().at(at)?);
        if segments.next().is_some() || simple.contains('/') {
            return Err(error(at, "qualified new requires a simple member name"));
        }
        let (value, mut code) = self.fragment(q)?;
        let owner = value
            .class_name()
            .ok_or_else(|| error(at, "expected an enclosing instance"))?;
        let name = self
            .symbols
            .member_type_name(owner, &simple, at)?
            .ok_or_else(|| error(at, format!("cannot find member class {simple}")))?;
        self.symbols.check_type_access(self.class.unit, &name, at)?;
        let Some(enclosing) = self.symbols.get(&name, at)?.enclosing_class.clone() else {
            return Err(error(at, "qualified new requires an inner class"));
        };
        if !self.symbols.hierarchy(owner, at, |c| c.name == enclosing)? {
            return Err(error(at, "incompatible enclosing instance"));
        }
        let allocated = if let Some(args) = segment.type_arguments() {
            self.symbols.applied_type(self.class.unit, name, args, at)?
        } else {
            Ty::Class(name)
        };
        let projected = self.symbols.supertype_arguments(&value, &enclosing, at)?;
        let allocated = if projected.is_empty() {
            if segment.type_arguments().is_some()
                && self.symbols.raw_receiver(&enclosing, &[], at)?
            {
                return Err(error(at, "type arguments on a member of a raw type"));
            }
            allocated
        } else {
            allocated.with_owner(Ty::Applied(enclosing, projected))
        };
        check_qualifier(&mut code);
        Ok((allocated, code))
    }

    /// The constructor's implicit first argument is available before `super()`.
    /// Initializers, ordinary methods and lambda bodies need a field instead.
    pub(super) fn load_outer(&mut self, at: Node<'_>) -> Result<()> {
        let inner = self
            .class
            .inner
            .as_ref()
            .ok_or_else(|| error(at, "no enclosing instance"))?;
        if self.is_static() {
            return Err(error(at, "instance member in static context"));
        }
        if self.method.member.name == "<init>" && self.initializing.is_none() {
            self.code.load(Kind::Ref, 1);
        } else {
            inner.retained.set(true);
            self.code.load(Kind::Ref, 0);
            self.code.field(
                Field::GetField,
                &self.class.name,
                &inner.field,
                &format!("L{};", inner.owner),
            );
        }
        Ok(())
    }

    pub(super) fn implicit_outer(&mut self, owner: &str, at: Node<'_>) -> Result<Option<String>> {
        let Some(outer) = self.symbols.get(owner, at)?.enclosing_class.clone() else {
            return Ok(None);
        };
        if !self.before_super
            && self
                .symbols
                .hierarchy(&self.class.name, at, |c| c.name == outer)?
        {
            self.load_this(at)?;
        } else if let Some(inner) = &self.class.inner
            && self
                .symbols
                .hierarchy(&inner.owner, at, |c| c.name == outer)?
        {
            self.load_outer(at)?;
        } else {
            return Err(error(at, format!("no enclosing instance of {outer}")));
        }
        Ok(Some(outer))
    }

    pub(super) fn qualified_this(&mut self, t: j::ThisExpression<'s>) -> Result<Ty> {
        let at = t.syntax();
        let Some(j::Expression::NameExpression(q)) = t.qualifier() else {
            return Err(feature(at));
        };
        let name = self.class.unit.text(q.identifier().at(at)?);
        if self.class.header.name == name {
            self.load_this(at)?;
            return Ok(self.this_type(&self.class.name));
        }
        if self.class.header.outer != Some(name) {
            return Err(error(at, "no such enclosing instance"));
        }
        self.load_outer(at)?;
        Ok(self.this_type(&self.class.inner.as_ref().at(at)?.owner))
    }
}
