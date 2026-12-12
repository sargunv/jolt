//! Static imports (JLS §§7.5.3–4). Enclosing declarations take precedence
//! over imports. A single-member import takes precedence over a wildcard.
use crate::{
    Node, Required, Result,
    declarations::Unit,
    error,
    symbols::{Resolved, Symbols},
    unsupported,
};
use jolt_classfile::access;

pub(super) struct StaticImport<'s> {
    at: Node<'s>,
    ty: String,
    member: Option<String>,
}

impl<'s> StaticImport<'s> {
    pub(super) fn new(mut ty: String, wildcard: bool, at: Node<'s>) -> Result<Self> {
        let member = if wildcard {
            None
        } else {
            let name = ty.rfind('/').at(at)?;
            let member = ty.split_off(name + 1);
            ty.pop();
            Some(member)
        };
        Ok(Self { at, ty, member })
    }
    fn accepts(&self, name: &str, wildcard: bool) -> bool {
        match &self.member {
            Some(n) => !wildcard && n == name,
            None => wildcard,
        }
    }
    fn owner(&self, unit: &Unit<'_>, symbols: &mut Symbols<'_>) -> Result<String> {
        symbols
            .resolve(unit, &self.ty, self.at)?
            .ok_or_else(|| error(self.at, format!("cannot find class {}", self.ty)))
    }
}

impl Symbols<'_> {
    pub(super) fn check_imports(&mut self, unit: &Unit<'_>) -> Result<()> {
        for import in &unit.statics {
            let owner = import.owner(unit, self)?;
            if let Some(name) = &import.member {
                let found = self.hierarchy(&owner, import.at, |c| {
                    c.fields.iter().chain(&c.methods).any(|m| {
                        m.name == *name
                            && m.access & (access::STATIC | access::PRIVATE) == access::STATIC
                            && (m.access & access::PUBLIC != 0
                                || crate::symbols::package(&c.name) == unit.package)
                    })
                })?;
                if !found {
                    if self
                        .resolve(unit, &format!("{owner}${name}"), import.at)?
                        .is_some()
                    {
                        return Err(unsupported(import.at, "static import of a member type"));
                    }
                    return Err(error(
                        import.at,
                        format!("cannot import static member {name}"),
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn simple_field(
        &mut self,
        unit: &Unit<'_>,
        caller: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Resolved>> {
        if let Some(r) = self.field(caller, caller, name, at)? {
            return Ok(Some(r));
        }
        let mut found: Option<Resolved> = None;
        for wildcard in [false, true] {
            for import in unit.statics.iter().filter(|i| i.accepts(name, wildcard)) {
                let owner = import.owner(unit, self)?;
                if let Some(field) = self.field(caller, &owner, name, at)?
                    && field.member.access & access::STATIC != 0
                {
                    if found
                        .as_ref()
                        .is_some_and(|other| other.owner != field.owner)
                    {
                        return Err(error(at, format!("ambiguous static import {name}")));
                    }
                    found = Some(field);
                }
            }
            if found.is_some() {
                break;
            }
        }
        Ok(found)
    }

    pub(super) fn imported_method(
        &mut self,
        unit: &Unit<'_>,
        caller: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        if unit.statics.is_empty()
            || self.hierarchy(caller, at, |c| c.methods.iter().any(|m| m.name == name))?
        {
            return Ok(None);
        }
        let mut found = None;
        for wildcard in [false, true] {
            for import in unit.statics.iter().filter(|i| i.accepts(name, wildcard)) {
                let owner = import.owner(unit, self)?;
                if self.hierarchy(&owner, at, |c| {
                    c.methods
                        .iter()
                        .any(|m| m.name == name && m.access & access::STATIC != 0)
                })? {
                    if found.as_ref().is_some_and(|other| *other != owner) {
                        return Err(unsupported(
                            at,
                            "static overloads imported from multiple types",
                        ));
                    }
                    found = Some(owner);
                }
            }
            if found.is_some() {
                break;
            }
        }
        Ok(found)
    }
}
