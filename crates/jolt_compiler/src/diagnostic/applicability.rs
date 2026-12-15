/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 *
 * This code is distributed in the hope that it will be useful, but WITHOUT
 * ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or
 * FITNESS FOR A PARTICULAR PURPOSE.  See the GNU General Public License
 * version 2 for more details (a copy is included in the LICENSE file that
 * accompanied this code).
 *
 * You should have received a copy of the GNU General Public License version
 * 2 along with this work; if not, write to the Free Software Foundation,
 * Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301 USA.
 *
 * Please contact Oracle, 500 Oracle Parkway, Redwood Shores, CA 94065 USA
 * or visit www.oracle.com if you need additional information or have any
 * questions.
 */
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Resolve keeps method-check failures until every applicability phase has
//! failed. Only then does the diagnostic need source types and locations.
use super::{Conversion, Detail, Fragment, access::AccessError, lint, symbol};
use crate::{
    Error, Node, Required, Result, Source, error,
    generics::Inference,
    symbols::{Call, Invocation, MethodCandidate, Rejection, Resolved, Symbols, TypeArgumentError},
    types::Ty,
};
use jolt_classfile::access;
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, TextSize};
use std::fmt::{self, Write};

#[derive(Debug, Clone)]
pub(crate) struct Application {
    kind: &'static str,
    name: String,
    actuals: String,
    candidates: Vec<Candidate>,
    deferred: bool,
}

#[derive(Debug, Clone)]
struct Candidate {
    signature: Signature,
    reason: Reason,
}

#[derive(Debug, Clone)]
struct Signature {
    owner_kind: &'static str,
    owner: String,
    formals: String,
    variables: Option<String>,
}

#[derive(Debug, Clone)]
enum Reason {
    Access(AccessError),
    VarargsAccess {
        element: String,
        kind: &'static str,
        caller: String,
    },
    Count(usize),
    Bound(String, String),
    Arity,
    Argument {
        varargs: bool,
        detail: Fragment,
    },
}

impl fmt::Display for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let variables = &self.signature.variables;
        match &self.reason {
            Reason::Access(access) => access.fragment(f),
            Reason::VarargsAccess {
                element,
                kind,
                caller,
            } => write!(
                f,
                "(compiler.misc.inaccessible.varargs.type: {element}, kindname.{kind}, {caller})"
            ),
            Reason::Count(n) => write!(f, "(compiler.misc.wrong.number.type.args: {n})"),
            Reason::Bound(actual, bound) => write!(
                f,
                "(compiler.misc.explicit.param.do.not.conform.to.bounds: {actual}, {bound})"
            ),
            Reason::Arity => match variables {
                None => f.write_str("(compiler.misc.arg.length.mismatch)"),
                Some(vars) => write!(f, "(compiler.misc.infer.arg.length.mismatch: {vars})"),
            },
            Reason::Argument { varargs, detail } => {
                let key = if *varargs {
                    "varargs.argument.mismatch"
                } else {
                    "no.conforming.assignment.exists"
                };
                if let Some(vars) = variables {
                    write!(f, "(compiler.misc.infer.{key}: {vars}, {detail})")
                } else {
                    write!(f, "(compiler.misc.{key}: {detail})")
                }
            }
        }
    }
}

impl fmt::Display for Application {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            kind,
            name,
            actuals,
            candidates,
            deferred,
        } = self;
        if let [c] = candidates.as_slice() {
            if matches!(c.reason, Reason::Count(_) | Reason::Bound(..)) {
                return write!(
                    f,
                    "compiler.err.cant.apply.symbol.noargs: kindname.{kind}, {name}, kindname.{}, {}, {}",
                    c.signature.owner_kind, c.signature.owner, c
                );
            }
            if *deferred && c.signature.variables.is_some() {
                return write!(f, "compiler.err.prob.found.req: {c}");
            }
            return write!(
                f,
                "compiler.err.cant.apply.symbol: kindname.{kind}, {name}, {}, {actuals}, kindname.{}, {}, {}",
                c.signature.formals, c.signature.owner_kind, c.signature.owner, c
            );
        }
        write!(
            f,
            "compiler.err.cant.apply.symbols: kindname.{kind}, {name}, {actuals},{{"
        )?;
        for (i, c) in candidates.iter().enumerate() {
            if i != 0 {
                f.write_str(",")?;
            }
            write!(
                f,
                "(compiler.misc.inapplicable.method: kindname.{kind}, {}, {}, {})",
                c.signature.owner, c.signature.formals, c
            )?;
        }
        f.write_str("}")
    }
}

pub(crate) enum Actual<'a> {
    Typed(&'a Ty),
    Deferred(TextSize),
}

pub(crate) struct Context<'a> {
    pub source: &'a Source,
    pub deferred: bool,
    pub explicit: bool,
    pub argument: usize,
}

struct Failure<'a> {
    method: &'a Resolved,
    params: Vec<Ty>,
    spread: Option<&'a (usize, Ty)>,
    reason: Mismatch<'a>,
}

enum Mismatch<'a> {
    Access,
    VarargsAccess(&'a str),
    Arity,
    Conversion(usize, &'a Ty),
    Functional(usize, &'a Fragment),
    Type(&'a TypeArgumentError),
}

fn position(at: Node<'_>, deferred: bool) -> TextSize {
    if deferred && let Some(expr) = j::Expression::cast(at) {
        return crate::body::expression_pos(expr);
    }
    if let Some(call) = j::ConstructorInvocation::cast(at)
        && let Some(token) = call.dot()
    {
        return token.text_range().start();
    }
    lint::use_position(at)
}

fn join(types: &[String]) -> String {
    if types.is_empty() {
        "compiler.misc.no.args".into()
    } else {
        types.join(",")
    }
}

struct Printer<'s, 'a, 'p> {
    at: Node<'s>,
    symbols: &'a mut Symbols<'p>,
    types: symbol::TypePrinter,
}

impl Printer<'_, '_, '_> {
    fn ty(&mut self, ty: &Ty) -> Result<String> {
        self.types.ty(ty, self.at, self.symbols)
    }

    fn actuals(
        &mut self,
        args: &[Actual<'_>],
        source: Option<&Source>,
        offset: TextSize,
    ) -> Result<Vec<String>> {
        let mut line = None;
        args.iter()
            .map(|arg| match arg {
                Actual::Typed(ty) => self.ty(ty),
                Actual::Deferred(pos) => {
                    // RawDiagnosticPosHelper uses the unexpanded UTF-16 column
                    // and elides the line for nodes on the diagnostic's line.
                    let source = source.ok_or_else(|| error(self.at, "missing argument source"))?;
                    let (row, prefix) = source.position(*pos);
                    let column = prefix.encode_utf16().count() + 1;
                    Ok(
                        if row == *line.get_or_insert_with(|| source.position(offset).0) {
                            format!("@{column}")
                        } else {
                            format!("@{row}:{column}")
                        },
                    )
                }
            })
            .collect()
    }

    fn signature(
        &mut self,
        failure: &Failure<'_>,
        multiple: bool,
        explicit: bool,
    ) -> Result<Signature> {
        let method = failure.method;
        let (owner_kind, owner) = if multiple {
            ("", symbol::class_name(&method.owner, self.at, self.symbols))
        } else {
            symbol::method_location(method, self.at, self.symbols)?
        };
        let variables = method
            .member
            .signature
            .as_deref()
            .filter(|sig| sig.starts_with('<'))
            .and_then(Symbols::diagnostic_parameters)
            .map(|(vars, _)| vars.join(","));
        let formals = &failure.params;
        let mut names = Vec::with_capacity(formals.len());
        for (i, formal) in formals.iter().enumerate() {
            if multiple
                && method.member.access & access::VARARGS != 0
                && i + 1 == formals.len()
                && let Ty::Array(element) = formal
            {
                names.push(format!("{}...", self.ty(element)?));
            } else {
                names.push(self.ty(formal)?);
            }
        }
        let formals = if multiple {
            let prefix = variables
                .as_ref()
                .map_or_else(String::new, |vars| format!("<{vars}>"));
            let name = if method.member.name == "<init>" {
                &owner
            } else {
                &method.member.name
            };
            format!("{prefix}{name}({})", names.join(","))
        } else {
            join(&names)
        };
        let variables = variables.filter(|_| !explicit);
        Ok(Signature {
            owner_kind,
            owner,
            formals,
            variables,
        })
    }

    fn explain(
        &mut self,
        explicit: bool,
        failure: &Failure<'_>,
        args: &[Actual<'_>],
        actuals: &[String],
    ) -> Result<Reason> {
        let varargs;
        let detail = match failure.reason {
            Mismatch::Access => {
                return Ok(Reason::Access(AccessError::member(
                    failure.method,
                    self.at,
                    self.symbols,
                )));
            }
            Mismatch::VarargsAccess(owner) => {
                let (_, element) = failure.spread.at(self.at)?;
                let class = self.symbols.get(owner, self.at)?;
                let kind = symbol::class_kind(class.access, class.record_components.is_some());
                let caller = symbol::class_name(owner, self.at, self.symbols);
                return Ok(Reason::VarargsAccess {
                    element: self.ty(element)?,
                    kind,
                    caller,
                });
            }
            Mismatch::Arity => return Ok(Reason::Arity),
            Mismatch::Type(t) => {
                return Ok(match t {
                    TypeArgumentError::Count(n) => Reason::Count(*n),
                    TypeArgumentError::Bound(actual, bound) => {
                        Reason::Bound(self.ty(actual)?, self.ty(bound)?)
                    }
                });
            }
            Mismatch::Functional(index, detail) => {
                // Resolve.methodCheckResult selects the diagnostic per argument.
                // A functional expression cannot target the varargs array itself.
                varargs = failure.method.member.access & access::VARARGS != 0
                    && index + 1 >= failure.params.len();
                detail.clone()
            }
            Mismatch::Conversion(index, required) => {
                let Actual::Typed(found) = args[index] else {
                    return Err(error(self.at, "expected attributed argument"));
                };
                varargs = failure.spread.is_some_and(|(fixed, _)| index >= *fixed);
                let required = if explicit {
                    required
                } else if varargs && let Some(Ty::Array(t)) = failure.params.last() {
                    t
                } else {
                    failure.params.get(index).unwrap_or(required)
                };
                // The argument list prints the original capture. The
                // conversion error prints the type Resolve checked.
                let upper = self.symbols.method_check_upper(found, required);
                Fragment::Incompatible {
                    found: match upper {
                        Some(ty) => self.ty(&ty)?,
                        None => actuals[index].clone(),
                    },
                    required: self.ty(required)?,
                    lossy: found.numeric() && required.numeric(),
                    context: Conversion::Assignment,
                    branches: Vec::new(),
                }
            }
        };
        Ok(Reason::Argument { varargs, detail })
    }

    fn application(
        &mut self,
        failures: &[Failure<'_>],
        args: &[Actual<'_>],
        explicit: bool,
        context: Option<Context<'_>>,
    ) -> Result<Error> {
        let method = failures[0].method;
        let (kind, name) = if method.member.name == "<init>" {
            let owner = symbol::class_name(&method.owner, self.at, self.symbols);
            (
                "constructor",
                owner.rsplit('.').next().unwrap_or(&owner).to_owned(),
            )
        } else {
            ("method", method.member.name.clone())
        };
        // Resolve.varargsAccessible reports at the invocation position
        // and uses the inference diagnostic for inferred type arguments.
        let deferred = context.as_ref().is_some_and(|c| c.deferred)
            || matches!(failures[0].reason, Mismatch::VarargsAccess(_));
        let offset = position(self.at, deferred);
        // RichDiagnosticFormatter walks each argument in diagnostic order.
        // Single-symbol diagnostics start with formals, multi-symbol ones
        // start with actuals, then list the rejected declarations.
        let mut single = match failures {
            [failure] => Some(self.signature(failure, false, explicit)?),
            _ => None,
        };
        let actuals = self.actuals(args, context.map(|c| c.source), offset)?;
        let mut candidates = Vec::with_capacity(failures.len());
        for failure in failures {
            let signature = match single.take() {
                Some(signature) => signature,
                None => self.signature(failure, true, explicit)?,
            };
            let reason = self.explain(explicit, failure, args, &actuals)?;
            candidates.push(Candidate { signature, reason });
        }
        let mut message = format!("no applicable {kind} {name}({})", actuals.join(", "));
        if let [candidate] = candidates.as_slice() {
            match &candidate.reason {
                Reason::Count(n) => write!(message, ", expected {n} type arguments"),
                Reason::Bound(actual, bound) => {
                    write!(message, ", type argument {actual} violates bound {bound}")
                }
                Reason::Arity => {
                    write!(message, ", expected {} arguments", failures[0].params.len())
                }
                Reason::Argument {
                    detail:
                        Fragment::Incompatible {
                            found, required, ..
                        },
                    ..
                } => write!(message, ", cannot convert {found} to {required}"),
                Reason::VarargsAccess { element, .. } => {
                    write!(message, ", inaccessible varargs element type {element}")
                }
                Reason::Argument { .. } | Reason::Access(_) => Ok(()),
            }
            .unwrap();
        }
        let mut e = error(self.at, message);
        e.offset = offset;
        Ok(e.with_detail(Detail::Application(Application {
            kind,
            name,
            actuals: join(&actuals),
            candidates,
            deferred,
        })))
    }
}

pub(crate) struct FunctionalCandidate<'a> {
    pub method: &'a Resolved,
    pub formals: Vec<Ty>,
    pub wrong_arity: bool,
}

pub(crate) fn functional(
    failure: Error,
    at: Node<'_>,
    candidates: Vec<FunctionalCandidate<'_>>,
    actuals: &[Actual<'_>],
    symbols: &mut Symbols<'_>,
    context: Context<'_>,
) -> Error {
    let Some(Detail::Problem(detail)) = failure.detail.as_deref() else {
        return failure;
    };
    let rejected: Vec<_> = candidates
        .into_iter()
        .map(|c| Failure {
            method: c.method,
            params: c.formals,
            spread: None,
            reason: if c.wrong_arity {
                Mismatch::Arity
            } else {
                Mismatch::Functional(context.argument, detail)
            },
        })
        .collect();
    Printer {
        at,
        symbols,
        types: symbol::TypePrinter::default(),
    }
    // Resolve.reportMC includes the method variables only when this
    // invocation is inferring them. Deferral still determines the position.
    .application(&rejected, actuals, context.explicit, Some(context))
    .unwrap_or_else(|e| e)
}

fn mismatch(e: &Error) -> Option<Mismatch<'_>> {
    let Detail::ArgumentMismatch { index, required } = e.detail.as_deref()? else {
        return None;
    };
    Some(Mismatch::Conversion(*index, required))
}

pub(crate) fn specialization(
    e: Error,
    at: Node<'_>,
    call: &Call,
    types: &[Ty],
    site: Inference<'_>,
    symbols: &mut Symbols<'_>,
    owner: &str,
) -> Error {
    let Some(reason) = mismatch(&e) else {
        return e;
    };
    typed(at, owner, vec![(call, reason)], types, site, symbols).unwrap_or_else(|e| e)
}

pub(crate) fn inaccessible_varargs(
    at: Node<'_>,
    owner: &str,
    call: &Call,
    types: &[Ty],
    site: Inference<'_>,
    symbols: &mut Symbols<'_>,
    caller: &str,
) -> Result<Error> {
    typed(
        at,
        owner,
        vec![(call, Mismatch::VarargsAccess(caller))],
        types,
        site,
        symbols,
    )
}

pub(crate) fn rejected<'a>(
    at: Node<'_>,
    owner: &str,
    choices: impl Iterator<Item = &'a MethodCandidate>,
    invocation: Invocation<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<Option<Error>> {
    let mut failures = Vec::new();
    for candidate in choices {
        let choice = &candidate.call;
        let Some(rejection) = &candidate.rejection else {
            return Ok(None);
        };
        let reason = match rejection {
            Rejection::Access => Mismatch::Access,
            Rejection::TypeArguments(t) => Mismatch::Type(t),
            Rejection::Arity => Mismatch::Arity,
            Rejection::Argument(index) => Mismatch::Conversion(*index, &choice.params[*index]),
            Rejection::Specialization(e) => {
                let Some(mismatch) = mismatch(e) else {
                    return Ok(None);
                };
                mismatch
            }
        };
        failures.push((choice, reason));
    }
    let site = Inference {
        receiver: invocation.receiver,
        explicit: invocation.explicit,
        enclosing: invocation.enclosing,
        ..Inference::default()
    };
    typed(at, owner, failures, invocation.args, site, symbols).map(Some)
}

fn typed(
    at: Node<'_>,
    owner: &str,
    rejected: Vec<(&Call, Mismatch<'_>)>,
    types: &[Ty],
    site: Inference<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<Error> {
    let mut types = types.to_vec();
    symbols.capture_arguments(&mut types, at)?;
    let actuals: Vec<_> = types.iter().map(Actual::Typed).collect();
    let mut receiver = site.receiver.to_vec();
    if receiver
        .iter()
        .any(|t| matches!(t, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
    {
        symbols.capture_parameters(owner, &mut receiver, at)?;
    }
    let site = Inference {
        receiver: &receiver,
        ..site
    };
    let mut failures = Vec::with_capacity(rejected.len());
    for (call, reason) in rejected {
        let params = symbols.diagnostic_member_parameters(owner, site, &call.method, at)?;
        failures.push(Failure {
            method: &call.method,
            params,
            spread: call.spread.as_ref(),
            reason,
        });
    }
    Printer {
        at,
        symbols,
        types: symbol::TypePrinter::default(),
    }
    .application(&failures, &actuals, !site.explicit.is_empty(), None)
}
