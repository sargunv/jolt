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
use symbols::{Symbols, Table};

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
}

type Result<T> = std::result::Result<T, Error>;
type Node<'a> = SyntaxNode<'a>;

fn error(node: Node<'_>, message: impl Into<String>) -> Error {
    Error {
        offset: node.text_range().start(),
        kind: DiagnosticKind::Error,
        message: message.into(),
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
        let error =
            annotations::syntax_error(parse.syntax(), d.range.start()).unwrap_or_else(|| Error {
                offset: d.range.start(),
                kind: DiagnosticKind::Error,
                message: d.message.clone(),
            });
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
    let (module, exports) = modules::enter(&units, path)?.unzip();
    let mut symbols = Symbols {
        readable: exports.as_ref(),
        body_depth: 0,
        pending_bounds: Some(Vec::new()),
        headers: symbols::Headers::default(),
        path,
        nests: Table::new(),
        accessors: HashMap::new(),
        local_scopes: HashMap::new(),
        local_types: local::LocalTypes::default(),
        captures: generics::Captures::default(),
        generated: Vec::new(),
        source: Table::new(),
        type_parameters: Table::new(),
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
    for class in &mut classes {
        class
            .validate(&mut symbols)
            .map_err(|e| class.unit.source.diagnostic(e))?;
    }
    constants::fields(&mut classes, &mut symbols)?;
    validate::bridge_metadata(&mut classes, None, &mut symbols)?;
    let descriptor = module.map(|m| m.finish(&mut symbols)).transpose()?;
    let mut files = emit_classes(&classes, &mut symbols)?;
    files.extend(descriptor);
    Ok(files)
}

fn enter_members(
    classes: &mut [Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<(), Diagnostic> {
    // A bound may depend on any other source class's superclass or
    // interfaces. Check it once every source declaration is complete.
    let mut pending = vec![];
    let mut save_bounds = |index, symbols: &mut Symbols<'_>| {
        if let Some(checks) = &mut symbols.pending_bounds
            && !checks.is_empty()
        {
            pending.push((index, std::mem::take(checks)));
        }
    };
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
            save_bounds(index, symbols);
        }
    }
    symbols.headers = symbols::Headers::default();
    for (index, class) in classes.iter_mut().enumerate() {
        class
            .declare(symbols)
            .map_err(|e| class.unit.source.diagnostic(e))?;
        save_bounds(index, symbols);
    }
    symbols.pending_bounds = None;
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

fn emit_classes(
    classes: &[Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<Vec<ClassFile>, Diagnostic> {
    let nests: Vec<_> = classes
        .chunk_by(|_, next| next.header.outer.is_some())
        .collect();
    // Body checks scale with tokens. Large comments cost little once
    // parsing has finished. Include a fixed minimum per class nest.
    let cost = |nest: &&[Declaration<'_>]| nest[0].header.node.tokens().size_hint().0.max(80);
    let Some(chunks) = batch::partition(&nests, 1024, cost) else {
        return emit_nests(&nests, symbols);
    };
    // Every named type and constant is complete. A worker only mutates
    // its own anonymous classes, enclosing-instance captures and output.
    batch::run(chunks, |chunk| {
        let mut path = symbols.path.worker();
        let mut worker = Symbols {
            readable: symbols.readable,
            body_depth: 0,
            pending_bounds: None,
            headers: symbols::Headers::default(),
            path: &mut path,
            nests: symbols.nests.worker(),
            accessors: HashMap::new(),
            local_scopes: HashMap::new(),
            local_types: local::LocalTypes::default(),
            captures: generics::Captures::default(),
            generated: Vec::new(),
            source: symbols.source.worker(),
            type_parameters: symbols.type_parameters.worker(),
        };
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
        for class in nest {
            pending.push(class.lower(symbols).map_err(|e| source.diagnostic(e))?);
        }
        for lowered in pending.drain(..) {
            files.push(lowered.finish(symbols).map_err(|e| source.diagnostic(e))?);
        }
        symbols.finish_nest(&mut files);
    }
    Ok(files)
}
