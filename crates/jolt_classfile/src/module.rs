//! Module descriptors (JVMS §§4.1, 4.4.11–12, 4.7.25).
use super::{Class, Pool, Result, access, count};

/// A module descriptor. Module names use dots. Package, service and
/// implementation names use the class file's slash-separated spelling.
#[derive(Debug, Default)]
pub struct Module {
    pub name: String,
    pub flags: u16,
    pub version: Option<String>,
    pub requires: Vec<Requires>,
    pub exports: Vec<Exports>,
    pub opens: Vec<Exports>,
    pub uses: Vec<String>,
    pub provides: Vec<Provides>,
}

#[derive(Debug, Default)]
pub struct Requires {
    pub name: String,
    pub flags: u16,
    /// The version of the required module at compile time, if known.
    pub version: Option<String>,
}

/// An exports or opens directive. Empty targets grant access to all modules.
#[derive(Debug, Default)]
pub struct Exports {
    pub package: String,
    pub flags: u16,
    pub targets: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Provides {
    pub service: String,
    /// Provider order is observable through `ServiceLoader`.
    pub implementations: Vec<String>,
}

impl Class {
    /// Build a module-info class with its single required Module attribute.
    /// Add source and annotation metadata before calling [`Class::finish`].
    #[must_use]
    pub fn module(descriptor: &Module) -> Self {
        let mut class = Self::header(access::MODULE, "module-info", None);
        match descriptor.encode(&mut class.pool) {
            Ok(words) => class.attribute("Module", &words),
            Err(e) => class.error = Some(e),
        }
        class
    }
}

impl Module {
    fn encode(&self, pool: &mut Pool) -> Result<Vec<u16>> {
        if self.flags & access::OPEN != 0 && !self.opens.is_empty() {
            return Err("open module cannot declare opens".into());
        }
        let mut words = vec![
            pool.module(&self.name),
            self.flags,
            self.version.as_ref().map_or(0, |v| pool.utf8(v)),
            count(self.requires.len(), "too many requires directives")?,
        ];
        for dependency in &self.requires {
            words.extend([
                pool.module(&dependency.name),
                dependency.flags,
                dependency.version.as_ref().map_or(0, |v| pool.utf8(v)),
            ]);
        }
        for directives in [&self.exports, &self.opens] {
            words.push(count(
                directives.len(),
                "too many exports or opens directives",
            )?);
            for directive in directives {
                words.extend([
                    pool.package(&directive.package),
                    directive.flags,
                    count(directive.targets.len(), "too many target modules")?,
                ]);
                words.extend(directive.targets.iter().map(|name| pool.module(name)));
            }
        }
        words.push(count(self.uses.len(), "too many uses directives")?);
        words.extend(self.uses.iter().map(|name| pool.class(name)));
        words.push(count(self.provides.len(), "too many provides directives")?);
        for provider in &self.provides {
            if provider.implementations.is_empty() {
                return Err("missing service provider".into());
            }
            words.extend([
                pool.class(&provider.service),
                count(provider.implementations.len(), "too many providers")?,
            ]);
            words.extend(provider.implementations.iter().map(|name| pool.class(name)));
        }
        Ok(words)
    }
}
