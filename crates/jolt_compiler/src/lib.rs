//! A native Java-to-JVM compiler. Enter all source declarations before
//! resolving bodies so that input order never affects symbol visibility.

mod annotations;
mod anonymous;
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
mod operators;
mod patterns;
mod records;
mod sealed;
mod symbols;
mod types;
mod validate;

use std::{collections::HashMap, path::PathBuf, thread};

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
    let parses = map_batch(sources, 16, |source| {
        let parse = java::parse(&source.text);
        if let Some(d) = parse.diagnostics().first() {
            return Err(source.diagnostic(Error {
                offset: d.range.start(),
                kind: DiagnosticKind::Error,
                message: d.message.clone(),
            }));
        }
        if !parse.syntax().is_recovery_free() {
            return Err(source.diagnostic(error(parse.syntax(), "malformed Java source")));
        }
        let names = declarations::translated_names(&parse).map_err(|e| source.diagnostic(e))?;
        Ok((parse, names))
    })?;
    let mut units = Vec::with_capacity(sources.len());
    for (source, (parse, names)) in sources.iter().zip(&parses) {
        units.push(Unit::new(source, parse.root(), names).map_err(|e| source.diagnostic(e))?);
    }
    let mut symbols = Symbols {
        body_depth: 0,
        pending_bounds: Some(Vec::new()),
        path,
        nests: HashMap::new(),
        anonymous_bases: HashMap::new(),
        generated: Vec::new(),
        source: HashMap::new(),
        type_parameters: HashMap::new(),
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
    // A bound may depend on any other source class's superclass or
    // interfaces. Check it once every source declaration is complete.
    let mut pending = vec![];
    // Complete every hierarchy before looking up inherited member types.
    for phase in [Declaration::supertypes, Declaration::declare] {
        for class in &mut classes {
            phase(class, &mut symbols).map_err(|e| class.unit.source.diagnostic(e))?;
            if let Some(checks) = &mut symbols.pending_bounds
                && !checks.is_empty()
            {
                pending.push((class.unit.source, class.header.node, std::mem::take(checks)));
            }
        }
    }
    symbols.pending_bounds = None;
    sealed::validate(&classes, &mut symbols)?;
    for (source, node, checks) in pending {
        for (offset, ty) in checks {
            symbols
                .validate_arguments(&ty, node)
                .map_err(|e| source.diagnostic(Error { offset, ..e }))?;
        }
    }
    for unit in &units {
        symbols
            .check_imports(unit)
            .map_err(|e| unit.source.diagnostic(e))?;
    }
    annotations::validate(&classes)?;
    for class in &mut classes {
        class
            .validate(&mut symbols)
            .map_err(|e| class.unit.source.diagnostic(e))?;
    }
    constants::fields(&mut classes, &mut symbols)?;
    let mut files = Vec::with_capacity(classes.len());
    let mut pending = Vec::new();
    for nest in classes.chunk_by(|_, next| next.header.outer.is_some()) {
        // Check bodies in declaration order. Delay constructor prefixes
        // and nest attributes until all enclosing-instance uses are known.
        let source = nest[0].unit.source;
        for class in nest {
            pending.push(
                class
                    .lower(&mut symbols)
                    .map_err(|e| source.diagnostic(e))?,
            );
        }
        for lowered in pending.drain(..) {
            files.push(
                lowered
                    .finish(&mut symbols)
                    .map_err(|e| source.diagnostic(e))?,
            );
        }
        files.append(&mut symbols.generated);
    }
    Ok(files)
}

/// Reads and parses are independent. Keep results and diagnostics in input
/// order, including on systems that cannot create additional worker threads.
fn map_batch<'a, T: Sync, U: Send, E: Send>(
    items: &'a [T],
    min_chunk: usize,
    map: impl Fn(&'a T) -> std::result::Result<U, E> + Sync,
) -> std::result::Result<Vec<U>, E> {
    let run = |chunk: &'a [T]| {
        chunk
            .iter()
            .map(&map)
            .collect::<std::result::Result<Vec<_>, _>>()
    };
    if items.len() < 2 * min_chunk {
        return run(items);
    }
    let workers = (items.len() / min_chunk)
        .min(8)
        .min(thread::available_parallelism().map_or(1, usize::from));
    if workers == 1 {
        return run(items);
    }
    thread::scope(|scope| {
        let size = items.len().div_ceil(workers);
        let (first, rest) = items.split_at(size);
        let jobs: Vec<_> = rest
            .chunks(size)
            .map(|chunk| {
                thread::Builder::new()
                    .spawn_scoped(scope, || run(chunk))
                    .map_err(|_| chunk)
            })
            .collect();
        let mut results = Vec::with_capacity(items.len());
        results.extend(run(first)?);
        for job in jobs {
            results.extend(match job {
                Ok(handle) => handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                Err(chunk) => run(chunk),
            }?);
        }
        Ok(results)
    })
}
