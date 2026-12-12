//! Single-module compilation (JLS §7.7). Resolve the platform graph before
//! imports, then check services once every source member has been entered.
use crate::{
    ClassFile, ClassPath, Diagnostic, Node, Required, Result,
    declarations::{Declaration, Header, Unit},
    error, feature, item,
    symbols::{Symbols, qualified},
    unsupported,
};
use jolt_classfile::{Class, Exports, Module, Provides, Requires, access};
use jolt_java_syntax::{self as j, ModuleDirective as D};
use jolt_syntax::AstNode;
use std::collections::HashSet;

pub(super) struct Named<'a> {
    unit: &'a Unit<'a>,
    descriptor: Module,
    syntax: j::ModuleDeclaration<'a>,
}

pub(super) struct Readable {
    target: String,
    names: HashSet<String>,
    pub packages: HashSet<String>,
}

pub(super) fn enter<'a>(
    units: &'a [Unit<'a>],
    path: &ClassPath,
) -> std::result::Result<Option<(Named<'a>, Readable)>, Diagnostic> {
    let mut modules = units
        .iter()
        .filter_map(|unit| unit.module.map(|m| (unit, m)));
    let Some((unit, syntax)) = modules.next() else {
        return Ok(None);
    };
    if let Some((other, second)) = modules.next() {
        return Err(other
            .source
            .diagnostic(error(second.syntax(), "multiple module declarations")));
    }
    let packages = units
        .iter()
        .filter(|u| !u.classes.is_empty())
        .map(|u| u.package.as_str())
        .collect();
    let (descriptor, exports) =
        resolve(syntax, path, &packages).map_err(|e| unit.source.diagnostic(e))?;
    for source in units {
        if let Some(h) = source.classes.first() {
            if source.package.is_empty() {
                return Err(source
                    .source
                    .diagnostic(error(h.node, "unnamed package in named module")));
            }
            if exports.packages.contains(&source.package) {
                return Err(source.source.diagnostic(error(
                    source.package_site.unwrap_or(h.node),
                    "package belongs to another readable module",
                )));
            }
        }
    }
    Ok(Some((
        Named {
            unit,
            descriptor,
            syntax,
        },
        exports,
    )))
}

fn module_name(name: j::NameSyntax<'_>) -> String {
    qualified(name).replace('/', ".")
}

fn exports(
    package: j::NameSyntax<'_>,
    targets: Option<j::ModuleTargetClause<'_>>,
    seen: &mut HashSet<String>,
) -> Result<Exports> {
    let name = qualified(package);
    if !seen.insert(name.clone()) {
        return Err(error(package.syntax(), "duplicate package directive"));
    }
    let mut entry = Exports {
        package: name,
        ..Exports::default()
    };
    let mut unique = HashSet::new();
    if let Some(to) = targets {
        for target in to.targets().at(to.syntax())?.elements().filter_map(item) {
            let name = module_name(target);
            if !unique.insert(name.clone()) {
                return Err(error(target.syntax(), "duplicate target module"));
            }
            entry.targets.push(name);
        }
    }
    Ok(entry)
}

fn resolve(
    syntax: j::ModuleDeclaration<'_>,
    path: &ClassPath,
    packages: &HashSet<&str>,
) -> Result<(Module, Readable)> {
    let at = syntax.syntax();
    let mut descriptor = Module {
        name: module_name(syntax.name().at(at)?),
        flags: if syntax.open_keyword().is_some() {
            access::OPEN
        } else {
            0
        },
        ..Module::default()
    };
    if descriptor.name == "java.base" {
        return Err(unsupported(at, "compiling java.base itself"));
    }
    let mut seen = HashSet::new();
    let mut exported = HashSet::new();
    let mut opened = HashSet::new();
    let mut readable = HashSet::new();
    let mut pending = Vec::new();
    for directive in syntax.directives().at(at)?.items() {
        let node = directive.syntax();
        match directive {
            D::RequiresDirective(req) => {
                let name = module_name(req.module().at(node)?);
                if !seen.insert(name.clone()) || name == descriptor.name {
                    return Err(error(node, "duplicate or cyclic requires directive"));
                }
                let mut flags = 0;
                for token in req
                    .modifiers()
                    .into_iter()
                    .flat_map(j::RequiresModifierList::elements)
                    .filter_map(item)
                {
                    let flag = match j::lexical_text(token).as_ref() {
                        "static" => access::STATIC_PHASE,
                        "transitive" => access::TRANSITIVE,
                        _ => return Err(feature(node)),
                    };
                    if flags & flag != 0 || (name == "java.base" && flag == access::STATIC_PHASE) {
                        return Err(error(node, "invalid requires modifier"));
                    }
                    flags |= flag;
                }
                let dep = platform(path, &name, &descriptor.name, node)?;
                pending.extend(dep.transitive);
                readable.extend(dep.exports);
                descriptor.requires.push(Requires {
                    name,
                    flags,
                    version: dep.version,
                });
            }
            D::ExportsDirective(e) => {
                let entry = exports(e.package().at(node)?, e.targets(), &mut exported)?;
                if !packages.contains(entry.package.as_str()) {
                    return Err(error(node, "exported package is empty or missing"));
                }
                descriptor.exports.push(entry);
            }
            D::OpensDirective(o) => {
                if descriptor.flags & access::OPEN != 0 {
                    return Err(error(node, "opens in open module"));
                }
                descriptor
                    .opens
                    .push(exports(o.package().at(node)?, o.targets(), &mut opened)?);
            }
            D::UsesDirective(_) | D::ProvidesDirective(_) => (),
            D::Bogus(_) => return Err(feature(node)),
        }
    }
    if seen.insert("java.base".into()) {
        let base = platform(path, "java.base", &descriptor.name, at)?;
        readable.extend(base.exports);
        descriptor.requires.insert(
            0,
            Requires {
                name: "java.base".into(),
                flags: access::MANDATED,
                version: base.version,
            },
        );
    }
    let mut graph = Readable {
        target: descriptor.name.clone(),
        names: seen,
        packages: readable,
    };
    graph.follow(path, pending, at)?;
    Ok((descriptor, graph))
}

impl Readable {
    fn follow(&mut self, path: &ClassPath, mut pending: Vec<String>, at: Node<'_>) -> Result<()> {
        while let Some(name) = pending.pop() {
            if self.names.insert(name.clone()) {
                let dep = platform(path, &name, &self.target, at)?;
                self.packages.extend(dep.exports);
                pending.extend(dep.transitive);
            }
        }
        Ok(())
    }
}

/// Module imports bring the packages of the specified module and of
/// modules it reads transitively into scope (JLS §7.5.5).
pub(super) fn imported(
    path: &ClassPath,
    readable: Option<&Readable>,
    names: Vec<(String, Node<'_>)>,
) -> Result<Vec<String>> {
    let mut graph = Readable {
        target: readable.map_or_else(String::new, |r| r.target.clone()),
        names: HashSet::new(),
        packages: HashSet::new(),
    };
    for (name, at) in names {
        if let Some(r) = readable
            && !r.names.contains(&name)
        {
            if name == r.target {
                return Err(unsupported(at, "import of the source module"));
            }
            return Err(error(at, format!("module {name} is not readable")));
        }
        graph.follow(path, vec![name], at)?;
    }
    let mut packages: Vec<_> = graph.packages.into_iter().collect();
    packages.sort_unstable();
    Ok(packages)
}

fn platform(
    path: &ClassPath,
    name: &str,
    target: &str,
    at: Node<'_>,
) -> Result<jolt_classpath::PlatformModule> {
    path.platform_module(name, target)
        .map_err(|e| unsupported(at, format!("reading module {name}: {e}")))?
        .ok_or_else(|| error(at, format!("module not found: {name}")))
}

fn service(unit: &Unit<'_>, symbols: &mut Symbols<'_>, name: j::NameSyntax<'_>) -> Result<String> {
    let at = name.syntax();
    let ty = symbols
        .resolve(unit, &qualified(name), at)?
        .ok_or_else(|| error(at, "unknown service type"))?;
    if symbols.get(&ty, at)?.access & access::ENUM != 0 {
        return Err(error(at, "enum service type"));
    }
    Ok(ty)
}

// JLS §7.7.4. A provider either exposes a public static provider()
// factory or implements the service and has a public no-arg constructor.
fn provider(symbols: &mut Symbols<'_>, name: &str, service: &str, at: Node<'_>) -> Result<()> {
    let class = symbols
        .source
        .get(name)
        .ok_or_else(|| error(at, "provider must belong to this module"))?;
    if class.enclosing_class.is_some() || class.access & access::PUBLIC == 0 {
        return Err(error(at, "inaccessible or inner service provider"));
    }
    let factory = class.methods.iter().find(|m| {
        m.name == "provider"
            && m.descriptor.starts_with("()")
            && m.access & (access::PUBLIC | access::STATIC) == access::PUBLIC | access::STATIC
    });
    let actual = if let Some(method) = factory {
        method
            .descriptor
            .strip_prefix("()L")
            .and_then(|s| s.strip_suffix(';'))
            .ok_or_else(|| error(at, "invalid provider method result"))?
    } else {
        if class.access & access::ABSTRACT != 0
            || !class.methods.iter().any(|m| {
                m.name == "<init>" && m.descriptor == "()V" && m.access & access::PUBLIC != 0
            })
        {
            return Err(error(
                at,
                "service provider needs a public no-arg constructor",
            ));
        }
        name
    }
    .to_owned();
    if !symbols.hierarchy(&actual, at, |c| c.name == service)? {
        return Err(error(at, "provider does not implement service"));
    }
    Ok(())
}

impl Named<'_> {
    fn emit(mut self, symbols: &mut Symbols<'_>) -> Result<ClassFile> {
        let at = self.syntax.syntax();
        let mut used = HashSet::new();
        let mut supplied = HashSet::new();
        for directive in self.syntax.directives().at(at)?.items() {
            let node = directive.syntax();
            match directive {
                D::UsesDirective(u) => {
                    let ty = service(self.unit, symbols, u.service().at(node)?)?;
                    if !used.insert(ty.clone()) {
                        return Err(error(node, "duplicate uses directive"));
                    }
                    self.descriptor.uses.push(ty);
                }
                D::ProvidesDirective(p) => {
                    let ty = service(self.unit, symbols, p.service().at(node)?)?;
                    if !supplied.insert(ty.clone()) {
                        return Err(error(node, "duplicate provides directive"));
                    }
                    let mut implementations = Vec::new();
                    let mut seen = HashSet::new();
                    for implementation in p
                        .implementation()
                        .and_then(j::ModuleImplementationClause::implementations)
                        .at(node)?
                        .elements()
                        .filter_map(item)
                    {
                        let site = implementation.syntax();
                        let name = symbols
                            .resolve(self.unit, &qualified(implementation), site)?
                            .ok_or_else(|| error(site, "unknown service provider"))?;
                        if !seen.insert(name.clone()) {
                            return Err(error(site, "duplicate service provider"));
                        }
                        provider(symbols, &name, &ty, site)?;
                        implementations.push(name);
                    }
                    self.descriptor.provides.push(Provides {
                        service: ty,
                        implementations,
                    });
                }
                _ => (),
            }
        }
        let mut writer = Class::module(&self.descriptor);
        writer.source_file("module-info.java");
        if let Some(list) = self.syntax.annotations()
            && list.elements().next().is_some()
        {
            // Attribute element values in the descriptor's own import scope.
            // The module-info class has no Java members and never participates
            // in ordinary type checking or class emission.
            let header = Header {
                node: at,
                name: "module-info",
                flags: access::MODULE,
                source_flags: access::MODULE,
                sealing: crate::sealed::Sealing::Ordinary,
                parent: None,
                interfaces: None,
                members: self.syntax.directives().at(at)?.syntax(),
                outer: None,
            };
            let mut path = symbols.path.worker();
            let mut worker = symbols.worker(&mut path);
            let scope =
                Declaration::enter_as(self.unit, header, header.name.into(), None, &mut worker)?;
            writer.annotations(&crate::annotations::module(&scope, list, &mut worker)?);
        }
        let bytes = writer
            .finish()
            .map_err(|e| crate::diagnostic::encoding(at, e))?;
        Ok(ClassFile {
            name: "module-info".into(),
            bytes,
        })
    }

    pub(super) fn finish(
        self,
        symbols: &mut Symbols<'_>,
    ) -> std::result::Result<ClassFile, Diagnostic> {
        let source = self.unit.source;
        self.emit(symbols).map_err(|e| source.diagnostic(e))
    }
}
