//! Single-module compilation (JLS §7.7). Resolve the dependency graph before
//! imports, then check services once every source member has been entered.
use crate::{
    ClassFile, ClassPath, Diagnostic, Node, Required, Result,
    declarations::{Declaration, Header, Unit},
    error, feature, item,
    symbols::{Symbols, qualified},
    unsupported,
};
use jolt_classfile::{Class, Exports, Module, Provides, Requires, access};
use jolt_classpath::{BinaryModule, ModuleRequirement};
use jolt_java_syntax::{self as j, ModuleDirective as D};
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) struct Named<'a> {
    unit: &'a Unit<'a>,
    descriptor: Module,
    syntax: j::ModuleDeclaration<'a>,
}

pub(super) struct Readable {
    modules: HashMap<String, BinaryModule>,
    owners: HashMap<String, String>,
}

pub(super) struct Environment {
    pub path: ClassPath,
    pub readable: Readable,
}

pub(super) fn enter<'a>(
    units: &'a [Unit<'a>],
    path: &ClassPath,
) -> std::result::Result<Option<(Named<'a>, Environment)>, Diagnostic> {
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
    let (descriptor, environment) =
        resolve(syntax, path, &packages).map_err(|e| unit.source.diagnostic(e))?;
    for source in units {
        if let Some(h) = source.classes.first() {
            if source.package.is_empty() {
                return Err(source
                    .source
                    .diagnostic(error(h.node, "unnamed package in named module")));
            }
            if environment.readable.exports(&source.package) {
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
        environment,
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
) -> Result<(Module, Environment)> {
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
    let mut sites = Vec::new();
    for directive in syntax.directives().at(at)?.items() {
        let node = directive.syntax();
        match directive {
            D::RequiresDirective(req) => {
                let module = req.module().at(node)?;
                let name = module_name(module);
                if !seen.insert(name.clone()) || name == descriptor.name {
                    return Err(error(
                        module.syntax(),
                        "duplicate or cyclic requires directive",
                    ));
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
                sites.push(module.syntax());
                descriptor.requires.push(Requires {
                    name,
                    flags,
                    version: None,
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
        sites.insert(0, at);
        descriptor.requires.insert(
            0,
            Requires {
                name: "java.base".into(),
                flags: access::MANDATED,
                version: None,
            },
        );
    }
    let environment = dependencies(path, &mut descriptor, sites, at)?;
    Ok((descriptor, environment))
}

impl Readable {
    pub(super) fn exports(&self, package: &str) -> bool {
        self.owners.contains_key(package)
    }
}

// The source module can import itself (JLS §7.5.5). Only exports to
// itself and transitive requirements participate in that import.
fn source_scope(source: &Module) -> BinaryModule {
    BinaryModule {
        version: None,
        automatic: false,
        exports: source
            .exports
            .iter()
            .filter(|e| e.targets.is_empty() || e.targets.contains(&source.name))
            .map(|e| e.package.clone())
            .collect(),
        requires: source
            .requires
            .iter()
            .filter(|r| r.flags & access::TRANSITIVE != 0)
            .map(|r| ModuleRequirement {
                name: r.name.clone(),
                transitive: true,
                optional: r.flags & access::STATIC_PHASE != 0,
            })
            .collect(),
    }
}

// Visit the readable closure first. Other dependencies can supply e.g.
// a superclass of a library type, but never contribute source imports.
// Both queues share a visited set, so a diamond or binary cycle costs
// one descriptor read per vertex and one enqueue per edge.
fn dependencies<'a>(
    path: &ClassPath,
    source: &mut Module,
    sites: Vec<Node<'a>>,
    at: Node<'a>,
) -> Result<Environment> {
    let mut visible: VecDeque<_> = source
        .requires
        .iter()
        .map(|r| r.name.clone())
        .zip(sites)
        .collect();
    let mut linkage = VecDeque::new();
    let mut seen = HashSet::new();
    let mut resolved = Vec::new();
    let mut modules = HashMap::new();
    let mut owners = HashMap::new();
    let mut automatic = false;
    while let Some((name, site, readable)) = visible
        .pop_front()
        .map(|(n, s)| (n, s, true))
        .or_else(|| linkage.pop_front().map(|(n, s)| (n, s, false)))
    {
        if name == source.name {
            return Err(error(site, format!("cyclic dependence on {name}")));
        }
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(module) = binary(path, &name, &source.name, site)? else {
            if readable {
                return Err(error(site, format!("module not found: {name}")));
            }
            continue;
        };
        for edge in &module.requires {
            if readable && edge.transitive {
                visible.push_back((edge.name.clone(), site));
            } else {
                linkage.push_back((edge.name.clone(), site));
            }
        }
        if module.automatic && !automatic {
            automatic = true;
            // Automatic modules implicitly re-export one another.
            let peers = path
                .automatic_modules()
                .iter()
                .filter(|n| **n != source.name)
                .map(|n| (n.clone(), site));
            if readable {
                visible.extend(peers);
            } else {
                linkage.extend(peers);
            }
        }
        if readable {
            for package in &module.exports {
                if let Some(other) = owners.insert(package.clone(), name.clone()) {
                    return Err(error(
                        at,
                        format!(
                            "package {} is exported by both {other} and {name}",
                            package.replace('/', ".")
                        ),
                    ));
                }
            }
            modules.insert(name.clone(), module);
        }
        resolved.push(name);
    }
    for req in &mut source.requires {
        req.version = modules.get(&req.name).at(at)?.version.clone();
    }
    modules.insert(source.name.clone(), source_scope(source));
    let path = path
        .named(&resolved, &owners)
        .map_err(|e| unsupported(at, format!("opening module path: {e}")))?;
    Ok(Environment {
        path,
        readable: Readable { modules, owners },
    })
}

/// A module import brings in the exports of that module and its
/// transitive requirements. Multiple imports share the traversal.
pub(super) fn imported(
    path: &ClassPath,
    readable: Option<&Readable>,
    mut pending: Vec<(String, Node<'_>)>,
) -> Result<Vec<String>> {
    let mut visited = HashSet::new();
    let mut packages = Vec::new();
    let mut automatic = false;
    pending.reverse();
    while let Some((name, at)) = pending.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let platform;
        let module = if let Some(r) = readable {
            r.modules.get(&name)
        } else if path.is_application_module(&name) {
            None
        } else {
            platform = binary(path, &name, "", at)?;
            platform.as_ref()
        }
        .ok_or_else(|| error(at, format!("module {name} is not readable")))?;
        packages.extend(module.exports.iter().cloned());
        pending.extend(
            module
                .requires
                .iter()
                .filter(|e| e.transitive)
                .map(|e| (e.name.clone(), at)),
        );
        if module.automatic && !automatic {
            automatic = true;
            pending.extend(path.automatic_modules().iter().map(|n| (n.clone(), at)));
        }
    }
    packages.sort_unstable();
    packages.dedup();
    Ok(packages)
}

fn binary(
    path: &ClassPath,
    name: &str,
    target: &str,
    at: Node<'_>,
) -> Result<Option<BinaryModule>> {
    path.module(name, target)
        .map_err(|e| unsupported(at, format!("reading module {name}: {e}")))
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
