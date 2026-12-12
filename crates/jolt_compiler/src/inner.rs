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

/// Lexical lookup follows the direct owner, private access the nest host.
/// Only an inner class has an edge to an enclosing instance.
#[derive(Clone)]
pub(super) struct Nest {
    host: String,
    pub owner: String,
    capture: Option<Capture>,
}

#[derive(Clone)]
struct Capture {
    level: usize,
    field: String,
    retained: bool,
}

impl Symbols<'_> {
    pub(super) fn nest_host<'a>(&'a self, name: &'a str) -> &'a str {
        self.nests.get(name).map_or(name, |n| &n.host)
    }

    pub(super) fn enter_nest(&mut self, name: &str, owner: &str) {
        self.nests.insert(
            name.into(),
            Nest {
                owner: owner.into(),
                host: self.nest_host(owner).into(),
                capture: None,
            },
        );
    }

    pub(super) fn instance_depth(&self, name: &str) -> usize {
        self.nests
            .get(name)
            .and_then(|n| n.capture.as_ref())
            .map_or(0, |c| c.level + 1)
    }

    /// Parent declarations precede children, so the enclosing instance
    /// depth is known even before we know which captures survive lowering.
    pub(super) fn prepare_inner(
        &mut self,
        name: &str,
        fields: &[Member],
        methods: &mut [Method<'_>],
    ) {
        let owner = &self.nests[name].owner;
        let level = self.instance_depth(owner);
        let mut field = format!("this${level}");
        while fields.iter().any(|f| f.name == field) {
            field.push('$');
        }
        let descriptor = format!("L{owner};");
        for m in methods {
            if m.member.name == "<init>" {
                m.member.descriptor.insert_str(1, &descriptor);
            }
        }
        self.nests.get_mut(name).unwrap().capture = Some(Capture {
            level,
            field,
            retained: false,
        });
    }
}

impl Declaration<'_> {
    pub(super) fn emit_inner(
        &self,
        symbols: &mut Symbols<'_>,
        out: &mut Writer,
        constructors: Vec<(&Method<'_>, Code)>,
    ) -> Result<()> {
        // javac preserves this field for serialization compatibility, even
        // if the class only needs its enclosing instance during construction.
        let at = self.header.node;
        let retain = symbols.nests[&self.name].capture.as_ref().at(at)?.retained
            || symbols.hierarchy(&self.name, at, |c| c.name == "java/io/Serializable")?;
        let nest = &symbols.nests[&self.name];
        let descriptor = format!("L{};", nest.owner);
        let field = &nest.capture.as_ref().at(at)?.field;
        if retain {
            out.field(access::FINAL | access::SYNTHETIC, field, &descriptor, None);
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
                    let field = &symbols.nests[&self.name].capture.as_ref().at(at)?.field;
                    code.field(Field::PutField, &self.name, field, &descriptor);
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
                &crate::annotations::method(self, m, symbols)?,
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
        if owner == enclosing && value.enclosing_type().is_some() {
            check_qualifier(&mut code);
            return Ok((allocated.with_owner(value), code));
        }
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

    /// Only the first hop can use a constructor's hidden parameter.
    /// Every further hop needs a field, including before `super()`.
    pub(super) fn load_outer(&mut self, owner: &str, at: Node<'_>) -> Result<()> {
        if self.is_static() {
            return Err(error(at, "instance member in static context"));
        }
        let mut current = self.class.name.as_str();
        if self.method.member.name == "<init>" && self.initializing.is_none() {
            self.code.load(Kind::Ref, 1);
            current = self.symbols.source[current]
                .enclosing_class
                .as_deref()
                .ok_or_else(|| error(at, "no enclosing instance"))?;
        } else {
            self.load_this(at)?;
        }
        while current != owner {
            let capture = self
                .symbols
                .nests
                .get_mut(current)
                .and_then(|n| n.capture.as_mut())
                .ok_or_else(|| error(at, "no enclosing instance"))?;
            let parent = self.symbols.source[current]
                .enclosing_class
                .as_deref()
                .at(at)?;
            capture.retained = true;
            self.code.field(
                Field::GetField,
                current,
                &capture.field,
                &format!("L{parent};"),
            );
            current = parent;
        }
        Ok(())
    }

    /// An explicit `this()` or `super()` invocation passes a surrounding
    /// instance. A new-expression instead selects the nearest matching
    /// receiver, even when using it would violate early construction.
    pub(super) fn implicit_outer(
        &mut self,
        owner: &str,
        constructor_chain: bool,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let Some(outer) = self.symbols.get(owner, at)?.enclosing_class.clone() else {
            return Ok(None);
        };
        if !constructor_chain
            && self
                .symbols
                .hierarchy(&self.class.name, at, |c| c.name == outer)?
        {
            self.load_this(at)?;
            return Ok(Some(outer));
        }
        let mut next = self.symbols.source[&self.class.name]
            .enclosing_class
            .clone();
        while let Some(name) = next.take() {
            if self.symbols.hierarchy(&name, at, |c| c.name == outer)? {
                self.load_outer(&name, at)?;
                return Ok(Some(outer));
            }
            next.clone_from(&self.symbols.source[&name].enclosing_class);
        }
        Err(error(at, format!("no enclosing instance of {outer}")))
    }

    pub(super) fn qualified_this(&mut self, t: j::ThisExpression<'s>) -> Result<Ty> {
        let at = t.syntax();
        let mut q = t.qualifier().at(at)?;
        let mut parts = vec![];
        while let j::Expression::FieldAccessExpression(f) = q {
            parts.push(self.class.unit.text(f.name().at(at)?));
            q = f.receiver().at(at)?;
        }
        let j::Expression::NameExpression(n) = q else {
            return Err(feature(at));
        };
        parts.push(self.class.unit.text(n.identifier().at(at)?));
        parts.reverse();
        let name = self
            .symbols
            .resolve(self.class.unit, &parts.join("/"), at)?
            .ok_or_else(|| error(at, "no such enclosing instance"))?;
        if self.class.name == name {
            self.load_this(at)?;
        } else {
            self.load_outer(&name, at)?;
        }
        Ok(self.this_type(&name))
    }
}
