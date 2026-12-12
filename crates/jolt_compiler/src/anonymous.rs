//! Anonymous classes (JLS §15.9.5). Attribution happens at the allocation
//! site, where the target type and the values in lexical scope are known.
use crate::{
    Required, Result,
    body::{Assignment, Body},
    declarations::{Declaration, Finals, Header, Implementation, Method},
    error, feature,
    generics::Inference,
    symbols::Resolved,
    types::Ty,
    unsupported,
};
use jolt_classfile::{Code, Field, Invoke, Kind, Op, access as a};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

struct SuperCall {
    parent: Member,
    arguments: Code,
    qualifier: Option<(Ty, Code)>,
}

pub(super) struct Enclosing {
    pub owner: String,
    pub parent: Member,
    pub diamond: bool,
    pub method: Option<(String, String)>,
    pub captures: Vec<Capture>,
    pub finals: Finals,
}

#[derive(Clone)]
pub(super) struct Capture {
    pub name: String,
    field: String,
    pub ty: Ty,
}

impl Capture {
    fn member(&self) -> Member {
        Member {
            name: self.field.clone(),
            descriptor: self.ty.descriptor(),
            access: a::FINAL | a::SYNTHETIC,
            constant: None,
            signature: None,
            exceptions: vec![],
        }
    }
    pub(super) fn resolved(&self, owner: &str) -> Resolved {
        Resolved {
            owner: owner.into(),
            member: self.member(),
            interface: false,
        }
    }
}

impl Declaration<'_> {
    /// Number bodies in source order even though initializers lower with
    /// their constructor or `<clinit>`. Nested types have a separate sequence.
    pub(super) fn anonymous_name(&self, body: Option<j::ClassBody<'_>>) -> String {
        let sites = self.anonymous_sites.get_or_init(|| {
            let mut sites = HashMap::new();
            let root = j::EnumDeclaration::cast(self.header.node)
                .and_then(j::EnumDeclaration::body)
                .map_or(self.header.members, AstNode::syntax);
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                if j::ClassBody::cast(node).is_some() {
                    if node.parent().is_some_and(|p| {
                        j::ObjectCreationExpression::cast(p).is_some()
                            || j::EnumConstant::cast(p).is_some()
                    }) {
                        sites.insert(node.id(), sites.len() + 1);
                    }
                } else if let Some(o) = j::ObjectCreationExpression::cast(node)
                    && let Some(body) = o.body()
                    && !crate::expression::uses_diamond(o)
                {
                    // With an explicit base, javac enters the class before
                    // attributing diamond arguments that need a target type.
                    // Other arguments and the qualifier precede its body.
                    let start = stack.len();
                    let mut deferred = Vec::new();
                    for expr in o.arguments().and_then(j::ArgumentList::arguments)
                        .into_iter().flat_map(j::ExpressionList::elements).filter_map(crate::item)
                    {
                        if matches!(expr, j::Expression::ObjectCreationExpression(c) if crate::expression::uses_diamond(c)) {
                            deferred.push(expr.syntax());
                        } else {
                            stack.push(expr.syntax());
                        }
                    }
                    stack.push(body.syntax());
                    stack.extend(deferred);
                    stack[start..].reverse();
                    stack.extend(o.qualifier().map(AstNode::syntax));
                } else if node == root
                    || (j::EnumBody::cast(node).is_none()
                        && j::InterfaceBody::cast(node).is_none()
                        && j::RecordBody::cast(node).is_none())
                {
                    stack.extend(
                        node.children()
                            .rev()
                            .filter_map(jolt_syntax::SyntaxElement::as_node),
                    );
                }
            }
            sites
        });
        // Interface assertions use an additional compiler-generated class.
        let index = body.map_or_else(|| sites.len() + 1, |b| sites[&b.syntax().id()]);
        format!("{}${index}", self.name)
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn anonymous(
        &mut self,
        expr: j::ObjectCreationExpression<'s>,
        body: j::ClassBody<'s>,
        allocated: &Ty,
        site: Inference<'_>,
        qualifier: Option<(Ty, Code)>,
    ) -> Result<Ty> {
        let at = expr.syntax();
        self.check_anonymous_site(at)?;
        let parent = allocated.class_name().at(at)?;
        let supertype = self.symbols.get(parent, at)?;
        if !supertype.permitted_subclasses.is_empty() {
            return Err(error(at, "anonymous class cannot extend a sealed type"));
        }
        let flags = supertype.access;
        if flags & a::FINAL != 0 {
            return Err(error(at, "cannot extend final class"));
        }
        if allocated.enclosing_type().is_some_and(|outer| {
            outer
                .arguments()
                .iter()
                .any(|ty| matches!(ty, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
        }) {
            return Err(error(
                at,
                "anonymous superclass cannot capture its enclosing type",
            ));
        }
        let interface = flags & a::INTERFACE != 0;
        let diamond = site.diamond;
        if interface && !site.explicit.is_empty() {
            return Err(error(at, "interface has no constructor type parameters"));
        }
        let owner = if interface {
            "java/lang/Object"
        } else {
            parent
        };
        let (method, arguments, inferred) = self.arguments(
            crate::symbols::MethodLookup::Type(owner),
            "<init>",
            expr.arguments(),
            Inference {
                diamond: diamond && !interface,
                ..site
            },
            at,
        )?;
        let base = if diamond {
            let inferred = if interface {
                self.symbols
                    .complete_diamond(parent, site.receiver, &HashMap::new(), at)?
            } else if let Some(outer) = allocated.enclosing_type() {
                inferred.with_owner(outer.clone())
            } else {
                inferred
            };
            self.check_diamond(&inferred, at)?;
            inferred
        } else {
            allocated.clone()
        };
        let name = self.class.anonymous_name(Some(body));
        let (mut decl, mut class) = self.enter_anonymous(at, body, name, &base, flags)?;
        let ctor = self.anonymous_constructor(
            body,
            &base,
            &mut decl,
            &mut class,
            diamond,
            SuperCall {
                parent: method.member,
                arguments,
                qualifier,
            },
        )?;
        // The creation expression has the anonymous class's own type.
        // Its declared members are selectable, its parent's private ones
        // are not inherited (JLS §15.9.1).
        // Diamond in an invocation context participates in inference as
        // the parameterized base (JLS §18.5.2). A standalone expression
        // or explicit class arguments keep the anonymous type.
        let ty = if diamond
            && std::iter::successors(at.parent(), |n| n.parent())
                .find(|&n| j::ParenthesizedExpression::cast(n).is_none())
                .is_some_and(|n| n.kind() == j::JavaSyntaxKind::ExpressionList.to_raw())
        {
            base.clone()
        } else {
            Ty::Class(decl.name.clone())
        };
        self.symbols
            .enter_anonymous_scope(self.class.unit, &decl.name, base, at)?;
        self.finish_anonymous(decl, class, ctor)?;
        Ok(ty)
    }

    /// An anonymous diamond records its inferred base in a classfile
    /// signature. A capture variable cannot be named there (JLS §15.9.3).
    fn check_diamond(&mut self, base: &Ty, at: crate::Node<'_>) -> Result<()> {
        let mut pending: Vec<_> = base.arguments().iter().collect();
        while let Some(ty) = pending.pop() {
            match ty {
                Ty::Variable(name, _) if name.starts_with("capture#") => {
                    return Err(error(
                        at,
                        "cannot express captured type in anonymous superclass",
                    ));
                }
                Ty::Array(t) | Ty::Extends(t) | Ty::Super(t) => pending.push(t),
                _ => {
                    self.symbols
                        .check_reference_access(self.class.unit, ty, at)?;
                    pending.extend(ty.arguments());
                    pending.extend(ty.enclosing_type());
                }
            }
        }
        Ok(())
    }

    fn check_anonymous_site(&self, at: crate::Node<'_>) -> Result<()> {
        if self.before_super {
            return Err(unsupported(
                at,
                "anonymous class before superclass initialization",
            ));
        }
        // Instance initializers are lowered separately in each nondelegating
        // constructor. A class declared there must be emitted only once.
        if self.initializing == Some(false)
            && self
                .class
                .methods
                .iter()
                .filter(|m| m.member.name == "<init>")
                .nth(1)
                .is_some()
        {
            return Err(unsupported(
                at,
                "anonymous class in repeated instance initializer",
            ));
        }
        Ok(())
    }

    pub(super) fn enter_anonymous(
        &mut self,
        at: crate::Node<'s>,
        body: j::ClassBody<'s>,
        name: String,
        base: &Ty,
        flags: u16,
    ) -> Result<(Declaration<'s>, jolt_classpath::Class)> {
        let parent = base.class_name().at(at)?;
        let members = body.members().at(at)?;
        for m in members.items() {
            match m {
                j::ClassBodyMember::MethodDeclaration(_)
                | j::ClassBodyMember::EmptyDeclaration(_)
                | j::ClassBodyMember::InstanceInitializer(_)
                | j::ClassBodyMember::StaticInitializer(_)
                | j::ClassBodyMember::FieldDeclaration(_) => {}
                _ => return Err(feature(m.syntax())),
            }
        }
        let owner = &self.class.name;
        let header = Header {
            node: at,
            sealing: crate::sealed::Sealing::Ordinary,
            name: "",
            flags: a::SUPER
                | if flags & a::ENUM != 0 {
                    a::ENUM | a::FINAL
                } else {
                    0
                },
            source_flags: 0,
            parent: None,
            outer: None,
            interfaces: None,
            members: members.syntax(),
        };
        let mut decl = Declaration::enter_as(self.class.unit, header, name, self.symbols)?;
        let mut class = self.symbols.source[&decl.name].clone();
        if flags & a::INTERFACE != 0 {
            class.interfaces.push(parent.to_owned());
            if !base.arguments().is_empty() {
                class.signature = Some(format!("Ljava/lang/Object;{}", base.signature()));
            }
        } else {
            parent.clone_into(&mut decl.parent);
            class.super_name = Some(parent.to_owned());
            if !base.arguments().is_empty() || base.enclosing_type().is_some() {
                class.signature = Some(base.signature());
            }
        }
        self.symbols.enter_nest(&decl.name, owner);
        decl.members(&mut class, self.symbols)?;
        Ok((decl, class))
    }

    pub(super) fn finish_anonymous(
        &mut self,
        mut decl: Declaration<'s>,
        mut class: jolt_classpath::Class,
        ctor: Method<'s>,
    ) -> Result<()> {
        decl.methods.push(ctor);
        decl.declare_static_initializer();
        class.methods = decl.methods.iter().map(|m| m.member.clone()).collect();
        self.symbols.source.insert(decl.name.clone(), class);
        crate::constants::fields(std::slice::from_mut(&mut decl), self.symbols).map_err(|d| {
            crate::Error {
                offset: decl.header.node.text_range().start(),
                kind: d.kind,
                message: d.message,
            }
        })?;
        decl.validate(self.symbols)?;
        let file = decl.lower(self.symbols)?.finish(self.symbols)?;
        self.symbols.generated.push(file);
        Ok(())
    }

    fn anonymous_constructor(
        &mut self,
        body: j::ClassBody<'s>,
        base: &Ty,
        decl: &mut Declaration<'s>,
        class: &mut jolt_classpath::Class,
        diamond: bool,
        SuperCall {
            parent,
            arguments,
            qualifier,
        }: SuperCall,
    ) -> Result<Method<'s>> {
        let at = decl.header.node;
        let owner = &self.class.name;
        let mut ctor = Method::new(at, "<init>", 0, Ty::Void, Implementation::Anonymous);
        self.code.new_object(&decl.name);
        self.code.emit(Op::Dup);
        let mut descriptor = String::from("(");
        if !self.is_static() {
            self.code.load(Kind::Ref, 0);
            descriptor.push_str(&Ty::Class(owner.clone()).descriptor());
            class.enclosing_class = Some(owner.clone());
            decl.is_inner = true;
            self.symbols
                .prepare_inner(&decl.name, &class.fields, &mut []);
        }
        if let Some((ty, code)) = qualifier {
            descriptor.push_str(&ty.descriptor());
            self.code.append(code);
        }
        self.code.append(arguments);
        let (params, thrown) = self
            .symbols
            .anonymous_signature(&decl.parent, &parent, base, at)?;
        // JLS §15.9.5.1. An anonymous constructor declares only the
        // checked exceptions it can throw, and preserves variable arity.
        ctor.member.access |= parent.access & a::VARARGS;
        for exception in thrown {
            if !self.unchecked(&exception, at)? {
                ctor.member
                    .exceptions
                    .push(exception.class_name().at(at)?.to_owned());
            }
        }
        // The forwarding constructor can narrow reference types. Its
        // invokespecial must still link to the erased superclass descriptor.
        for param in params {
            descriptor.push_str(&param.descriptor());
        }
        let captures = self.capture_values(body, &class.fields, base.class_name().at(at)?)?;
        for c in &captures {
            descriptor.push_str(&c.ty.descriptor());
        }
        descriptor.push_str(")V");
        ctor.member.descriptor = descriptor;
        // Explicit interface implementations expose source constructor
        // arity in the generic signature, excluding captured locals.
        if !diamond && !class.interfaces.is_empty() && !captures.is_empty() {
            ctor.member.signature = Some("()V".into());
        }
        self.code.invoke(
            Invoke::Special,
            &decl.name,
            "<init>",
            &ctor.member.descriptor,
        );
        class.fields.extend(captures.iter().map(Capture::member));
        // Lambda implementation methods are synthetic. EnclosingMethod
        // names the source method or constructor that encloses the lambda.
        let method = if self.initializing.is_some() {
            None
        } else if matches!(self.method.body, Implementation::Lambda(_)) {
            let node = std::iter::successors(at.parent(), |n| n.parent()).find(|&n| {
                j::MethodDeclaration::cast(n).is_some()
                    || j::ConstructorDeclaration::cast(n).is_some()
                    || j::CompactConstructorDeclaration::cast(n).is_some()
            });
            self.class.methods.iter().find(|m| Some(m.node) == node)
        } else {
            Some(self.method)
        };
        decl.anonymous = Some(Enclosing {
            owner: owner.clone(),
            parent,
            diamond,
            method: method.map(|m| (m.member.name.clone(), m.member.descriptor.clone())),
            captures,
            finals: self.finals.clone(),
        });
        Ok(ctor)
    }

    fn capture_values(
        &mut self,
        body: j::ClassBody<'s>,
        fields: &[Member],
        base: &str,
    ) -> Result<Vec<Capture>> {
        let mut result = Vec::new();
        let inherited = self.class.anonymous.as_ref();
        let mut names: HashSet<_> = self.locals.iter().map(|l| l.name).collect();
        if let Some(info) = inherited {
            names.extend(info.captures.iter().map(|c| c.name.as_str()));
        }
        for field in fields {
            names.remove(field.name.as_str());
        }
        let mut shadows: HashMap<_, jolt_syntax::TextRange> = HashMap::new();
        // Constructor arguments and fields follow first use, which need
        // not coincide with the declaration order of the enclosing locals.
        for t in body.syntax().tokens() {
            if names.is_empty() {
                break;
            }
            if t.kind() != j::JavaSyntaxKind::Identifier.to_raw() {
                continue;
            }
            let name = self.class.unit.text(t);
            if !names.contains(name)
                || shadows.get(name).is_some_and(|scope| {
                    scope.start() <= t.text_range().start() && t.text_range().end() <= scope.end()
                })
            {
                continue;
            }
            if j::NameExpression::cast(t.parent()).is_none() {
                if let Some(scope) = shadow_scope(t.parent()) {
                    shadows.insert(name, scope.text_range());
                }
                continue;
            }
            names.remove(name);
            // Inherited fields shadow enclosing locals (JLS §6.4.1).
            if let Some(field) = self.symbols.find_field(base, name, t.parent())?
                && field.member.access & a::PRIVATE == 0
                && (field.member.access & (a::PUBLIC | a::PROTECTED) != 0
                    || crate::symbols::package(&field.owner) == self.class.unit.package)
            {
                continue;
            }
            if let Some(local) = self.locals.iter_mut().find(|l| l.name == name) {
                if local.assigned != Assignment::Always || local.reassigned {
                    return Err(error(
                        body.syntax(),
                        format!("{} must be assigned and effectively final", local.name),
                    ));
                }
                local.is_final = true;
                self.code.load(local.ty.kind(), local.slot);
                result.push(Capture {
                    name: local.name.into(),
                    field: format!("val${}", local.name),
                    ty: local.ty.clone(),
                });
            } else if let Some(info) = &self.class.anonymous
                && let Some(c) = info.captures.iter().find(|c| c.name == name)
            {
                self.load_this(body.syntax())?;
                self.code.field(
                    Field::GetField,
                    &self.class.name,
                    &c.field,
                    &c.ty.descriptor(),
                );
                result.push(c.clone());
            }
        }
        Ok(result)
    }
}

/// A declaration inside an anonymous class can shadow a local at the
/// creation site. Its scope ends at the enclosing block or parameter body.
fn shadow_scope(node: crate::Node<'_>) -> Option<crate::Node<'_>> {
    use j::JavaSyntaxKind as K;
    let scope = match K::from_raw(node.kind()) {
        K::FormalParameter => K::MethodDeclaration,
        K::LambdaParameter => K::LambdaExpression,
        K::CatchParameter => K::CatchClause,
        K::EnhancedForVariable => {
            // The sequence expression still sees the outer variable.
            return Some(
                j::EnhancedForStatement::cast(node.parent()?)?
                    .body()?
                    .syntax(),
            );
        }
        K::VariableDeclarator => K::Block,
        _ => return None,
    };
    std::iter::successors(node.parent(), |n| n.parent()).find(|n| {
        n.kind() == scope.to_raw() || scope == K::Block && n.kind() == K::BasicForStatement.to_raw()
    })
}

fn qualified(at: crate::Node<'_>) -> bool {
    j::ObjectCreationExpression::cast(at)
        .and_then(j::ObjectCreationExpression::qualifier)
        .is_some()
}

pub(super) fn constructor(b: &mut Body<'_, '_, '_>) -> Result<Code> {
    let at = b.method.node;
    let info = b.class.anonymous.as_ref().at(at)?;
    // A qualified superclass receives a dedicated constructor parameter.
    // An unqualified inner superclass uses the lexical enclosing instance.
    let (params, _) = if qualified(at) {
        Ty::method(&info.parent.descriptor, at)?
    } else {
        b.symbols
            .source_parameters(&b.class.parent, "<init>", &info.parent.descriptor, at)?
    };
    let start = b.next_slot;
    for p in &params {
        b.temp(p, at)?;
    }
    for c in &info.captures {
        let slot = b.temp(&c.ty, at)?;
        b.code.load(Kind::Ref, 0);
        b.code.load(c.ty.kind(), slot);
        b.code
            .field(Field::PutField, &b.class.name, &c.field, &c.ty.descriptor());
    }
    b.code.load(Kind::Ref, 0);
    if !qualified(at) {
        b.implicit_outer(&b.class.parent, true, at)?;
    }
    let mut slot = start;
    for p in &params {
        b.code.load(p.kind(), slot);
        slot += 1 + u16::from(p.wide());
    }
    b.code.invoke(
        Invoke::Special,
        &b.class.parent,
        "<init>",
        &info.parent.descriptor,
    );
    b.initialize(false)?;
    b.finals.complete(at)?;

    b.code.return_value(Kind::Void);
    Ok(std::mem::take(&mut b.code))
}
