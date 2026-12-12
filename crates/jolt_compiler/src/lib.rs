//! A native Java-to-JVM compiler. Enter all source declarations before
//! resolving bodies so that input order never affects symbol visibility.

mod annotations;
mod anonymous;
mod batch;
mod body;
mod constants;
mod control;
mod declarations;
mod diagnostic;
mod enum_mapping;
mod enums;
mod expression;
mod files;
mod generics;
mod imports;
mod inner;
mod lambda;
mod literals;
mod local;
mod modules;
mod operators;
mod outer_cache;
mod patterns;
mod records;
mod sealed;
mod symbols;
mod types;
mod validate;

use std::{collections::HashMap, path::PathBuf};

pub use diagnostic::{Diagnostic, DiagnosticKind};
pub use files::{CompileError, compile_files};
pub use jolt_classpath::ClassPath;
use jolt_java_syntax as java;
use jolt_syntax::{ListElement, SyntaxNode, TextSize};

use declarations::{Declaration, Unit};
use symbols::Symbols;

pub struct Source {
    pub path: PathBuf,
    pub text: String,
}

pub struct ClassFile {
    /// JVM internal name, e.g. `example/Main`.
    pub name: String,
    pub bytes: Vec<u8>,
}

struct Error {
    offset: TextSize,
    kind: DiagnosticKind,
    message: String,
    detail: Option<Box<diagnostic::Detail>>,
}

type Result<T> = std::result::Result<T, Error>;
type Node<'a> = SyntaxNode<'a>;

fn error(node: Node<'_>, message: impl Into<String>) -> Error {
    Error {
        offset: node.text_range().start(),
        kind: DiagnosticKind::Error,
        message: message.into(),
        detail: None,
    }
}

fn unsupported(node: Node<'_>, message: impl Into<String>) -> Error {
    Error {
        kind: DiagnosticKind::Unsupported,
        ..error(node, message)
    }
}

fn feature(node: Node<'_>) -> Error {
    unsupported(node, java::JavaSyntaxKind::from_raw(node.kind()).name())
}

trait Required<T> {
    fn at(self, node: Node<'_>) -> Result<T>;
}

impl<T> Required<T> for Option<T> {
    fn at(self, node: Node<'_>) -> Result<T> {
        self.ok_or_else(|| error(node, "incomplete syntax"))
    }
}

// Only called after checking all parser diagnostics and recovery flags.
fn item<T>(element: ListElement<'_, T>) -> Option<T> {
    if let ListElement::Item(value) = element {
        Some(value)
    } else {
        None
    }
}

fn parse(
    source: &Source,
) -> std::result::Result<(java::JavaParse<'_>, declarations::Lexical), Diagnostic> {
    let parse = java::parse(&source.text);
    if let Some(d) = parse.diagnostics().first() {
        let error = annotations::syntax_error(parse.syntax(), d.range.start())
            .unwrap_or_else(|| diagnostic::syntax(d));
        return Err(source.diagnostic(error));
    }
    if !parse.syntax().is_recovery_free() {
        return Err(source.diagnostic(error(parse.syntax(), "malformed Java source")));
    }
    let lexical = declarations::Lexical::new(source, &parse).map_err(|e| source.diagnostic(e))?;
    Ok((parse, lexical))
}

/// Compile a batch in memory. No compiler process or JVM is started.
///
/// # Errors
///
/// Returns a source diagnostic on invalid or unsupported input, including
/// failures to resolve dependencies. No partial batch is returned.
pub fn compile(
    sources: &[Source],
    path: &mut ClassPath,
) -> std::result::Result<Vec<ClassFile>, Diagnostic> {
    // Use source bytes until token counts are available. A floor on
    // each weight accounts for fixed per-file work on tiny inputs.
    let parses = batch::map(sources, 8192, |s| s.text.len().max(512), parse)?;
    let mut units = Vec::with_capacity(sources.len());
    for (source, (parse, lexical)) in sources.iter().zip(&parses) {
        units.push(Unit::new(source, parse.root(), lexical).map_err(|e| source.diagnostic(e))?);
    }
    let (module, mut environment) = modules::enter(&units, path)?.unzip();
    let mut symbols = match &mut environment {
        Some(env) => Symbols::new(&mut env.path, Some(&env.readable)),
        None => Symbols::new(path, None),
    };
    let mut classes = Vec::new();
    for unit in &units {
        for index in 0..unit.classes.len() {
            let class = Declaration::enter(unit, index, &mut symbols)
                .map_err(|e| unit.source.diagnostic(e))?;
            classes.push(class);
        }
    }
    let packages = units
        .iter()
        .filter(|unit| !unit.classes.is_empty())
        .map(|u| u.package.as_str())
        .collect();
    for unit in &units {
        symbols.check_package(unit, &classes)?;
        symbols
            .enter_imports(unit, &packages)
            .map_err(|e| unit.source.diagnostic(e))?;
    }
    enter_members(&mut classes, &mut symbols)?;
    for unit in &units {
        symbols
            .check_imports(unit)
            .map_err(|e| unit.source.diagnostic(e))?;
    }
    annotations::check(&units, &classes, &mut symbols)?;
    annotations::validate(&classes)?;
    visit_classes(&mut classes, &mut symbols, Declaration::validate)?;
    constants::fields(&mut classes, &mut symbols)?;
    validate::bridge_metadata(&mut classes, None, &mut symbols)?;
    let descriptor = module.map(|m| m.finish(&mut symbols)).transpose()?;
    let mut files = emit_classes(&classes, &mut symbols)?;
    files.extend(descriptor);
    // Synthetic package descriptors aren't package members. Enter their
    // annotation scopes only after ordinary source types have been resolved.
    for unit in &units {
        files.extend(
            annotations::package(unit, &mut symbols).map_err(|e| unit.source.diagnostic(e))?,
        );
    }
    Ok(files)
}

fn enter_members(
    classes: &mut [Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<(), Diagnostic> {
    // A bound may depend on any other source class's superclass or
    // interfaces. Check it once every source declaration is complete.
    symbols.pending_bounds = Some(Vec::new());
    let mut pending = vec![];
    // A header such as "extends Derived.Member" may require an inherited
    // member of a later class. Complete that dependency first and discard
    // the interrupted header's provisional bound checks. Each suspension
    // starts one new class, with at most 64 retries of any one header.
    for (index, class) in classes.iter().enumerate() {
        symbols
            .headers
            .pending
            .insert(class.name.clone(), symbols::HeaderState::Waiting(index));
    }
    let mut stack = Vec::new();
    for index in 0..classes.len() {
        if !symbols.headers.pending.contains_key(&classes[index].name) {
            continue;
        }
        stack.push((index, 0));
        while let Some((index, retries)) = stack.pop() {
            let class = &mut classes[index];
            *symbols.headers.pending.get_mut(&class.name).unwrap() =
                symbols::HeaderState::Active(index);
            let result = class.supertypes(symbols);
            match symbols.headers.dependency.take() {
                Some(symbols::HeaderState::Active(start)) => {
                    let root = &classes[start];
                    return Err(root.unit.source.diagnostic(error(
                        root.header.node,
                        format!("cyclic inheritance involving {}", root.name),
                    )));
                }
                Some(symbols::HeaderState::Waiting(next)) if retries < 64 => {
                    symbols.pending_bounds = Some(Vec::new());
                    stack.push((index, retries + 1));
                    stack.push((next, 0));
                    continue;
                }
                _ => (),
            }
            result.map_err(|e| class.unit.source.diagnostic(e))?;
            symbols.headers.pending.remove(&class.name);
            save_bounds(index, symbols, &mut pending);
        }
    }
    symbols.headers = symbols::Headers::default();
    pending.extend(visit_classes(classes, symbols, Declaration::declare)?);
    symbols.pending_bounds = None;
    // A meta-annotation may use a statically imported enum constant.
    // Resolve it against every declared field, independent of partitioning.
    for class in classes.iter() {
        if class.header.flags & jolt_classfile::access::ANNOTATION != 0 {
            let annotation = annotations::annotation_type(class, symbols)
                .map_err(|e| class.unit.source.diagnostic(e))?;
            symbols.source.get_mut(&class.name).unwrap().annotation = Some(annotation);
        }
    }
    sealed::validate(classes, symbols)?;
    for (index, checks) in pending {
        let class = &classes[index];
        let mut declared = HashMap::new();
        for (id, ty) in checks {
            let at = class.header.node.node(id);
            symbols
                .validate_source_arguments(class.unit, &ty, at, &mut declared)
                .map_err(|e| class.unit.source.diagnostic(e))?;
        }
    }
    Ok(())
}

type BoundChecks = Vec<(usize, Vec<(jolt_syntax::NodeId, types::Ty)>)>;

fn save_bounds(index: usize, symbols: &mut Symbols<'_>, pending: &mut BoundChecks) {
    if let Some(checks) = &mut symbols.pending_bounds
        && !checks.is_empty()
    {
        pending.push((index, std::mem::take(checks)));
    }
}

// Checking scales with tokens, so large comments count only during parsing.
// Include a fixed minimum per top-level class.
fn nest_cost(nest: &[Declaration<'_>]) -> usize {
    nest[0].header.node.tokens().size_hint().0.max(80)
}

/// Member signatures read the complete hierarchy. Overrides read the complete
/// signatures. Both passes write only their own declarations. Keep a nest
/// together so each inner constructor sees its enclosing instance depth.
fn visit_classes<'s>(
    classes: &mut [Declaration<'s>],
    symbols: &mut Symbols<'_>,
    visit: fn(&mut Declaration<'s>, &mut Symbols<'_>) -> Result<()>,
) -> std::result::Result<BoundChecks, Diagnostic> {
    let apply = |start: usize, group: &mut [Declaration<'s>], symbols: &mut Symbols<'_>| {
        let mut pending = Vec::new();
        for (index, class) in group.iter_mut().enumerate() {
            visit(class, symbols).map_err(|e| class.unit.source.diagnostic(e))?;
            save_bounds(start + index, symbols, &mut pending);
        }
        Ok::<_, Diagnostic>(pending)
    };
    // Local class entry runs in the lexical scope of the active body.
    if classes.len() < 2 || symbols.body_depth != 0 {
        return apply(0, classes, symbols);
    }
    let nests: Vec<_> = classes
        .chunk_by(|_, next| next.header.outer.is_some())
        .map(|nest| (nest.len(), nest_cost(nest)))
        .collect();
    let Some(chunks) = batch::partition(&nests, 8192, |&(_, cost)| cost) else {
        return apply(0, classes, symbols);
    };
    let mut rest = classes;
    let mut start = 0;
    let groups = chunks.map(|chunk| {
        let len = chunk.iter().map(|&(len, _)| len).sum();
        let (group, tail) = std::mem::take(&mut rest).split_at_mut(len);
        rest = tail;
        let base = start;
        start += len;
        (base, group)
    });
    let changes = batch::run(groups, |(base, group)| {
        let mut path = symbols.path.worker();
        let mut worker = symbols.worker(&mut path);
        let pending = apply(*base, group, &mut worker)?;
        Ok::<_, Diagnostic>(vec![(worker.changes(), pending)])
    })?;
    let mut pending = Vec::new();
    for (changes, checks) in changes {
        symbols.apply(changes);
        pending.extend(checks);
    }
    Ok(pending)
}

fn emit_classes(
    classes: &[Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<Vec<ClassFile>, Diagnostic> {
    let nests: Vec<_> = classes
        .chunk_by(|_, next| next.header.outer.is_some())
        .collect();
    let Some(chunks) = batch::partition(&nests, 1024, |nest| nest_cost(nest)) else {
        return emit_nests(&nests, symbols);
    };
    // Every named type and constant is complete. A worker only mutates
    // its own anonymous classes, enclosing-instance captures and output.
    batch::run(chunks, |chunk| {
        let mut path = symbols.path.worker();
        let mut worker = symbols.worker(&mut path);
        emit_nests(chunk, &mut worker)
    })
}

fn emit_nests(
    nests: &[&[Declaration<'_>]],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<Vec<ClassFile>, Diagnostic> {
    let mut files = Vec::with_capacity(nests.len());
    let mut pending = Vec::new();
    for &nest in nests {
        // Check bodies in declaration order. Delay constructor prefixes
        // and nest attributes until all enclosing-instance uses are known.
        let source = nest[0].unit.source;
        symbols.begin_cache(&nest[0]);
        for class in nest {
            pending.push(class.lower(symbols).map_err(|e| source.diagnostic(e))?);
        }
        symbols
            .emit_cache(&nest[0])
            .map_err(|e| source.diagnostic(e))?;
        for lowered in pending.drain(..) {
            files.push(lowered.finish(symbols).map_err(|e| source.diagnostic(e))?);
        }
        symbols.finish_nest(&mut files);
    }
    Ok(files)
}
