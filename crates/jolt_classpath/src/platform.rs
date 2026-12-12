//! JDK visibility for unnamed compilations. Ordinary class references need
//! only one package owner and that module's exports. A module import can
//! also name a dependency that exports nothing, requiring the full graph.

use std::{
    collections::{HashMap, HashSet},
    io::{self, Result},
};

use crate::{
    BinaryModule, ClassPath, Descriptor, Loader, Location, invalid, lock, read_platform_module,
    valid_name,
};

#[derive(Default)]
pub(super) struct Platform {
    modules: HashMap<String, Descriptor>,
    packages: HashMap<String, Option<bool>>,
    defaults: Option<HashSet<String>>,
}

impl ClassPath {
    /// Whether another readable module exports this package. Source
    /// declarations cannot extend such a package (JLS §7.4.1).
    ///
    /// # Errors
    ///
    /// Reports invalid package names or unreadable module metadata.
    pub fn exported_package(&mut self, name: &str) -> Result<bool> {
        let mut loader = lock(&self.loader)?;
        if let Some(owners) = &loader.owners {
            return Ok(owners.contains_key(name));
        }
        Ok(loader.platform_package(name)? == Some(true))
    }

    /// Whether a wildcard import in this compilation can see a binary package.
    ///
    /// # Errors
    ///
    /// Reports invalid package names or unreadable class path entries.
    pub fn visible_package(&mut self, name: &str) -> Result<bool> {
        let mut loader = lock(&self.loader)?;
        if let Some(owners) = &loader.owners {
            return Ok(owners.contains_key(name) && loader.is_package(name)?);
        }
        match loader.platform_package(name)? {
            Some(true) => return Ok(true),
            None if name.is_empty() => return Ok(false),
            None => return loader.is_package(name),
            Some(false) => {}
        }
        for location in &loader.locations[loader.platform_count..] {
            if location.is_package(name)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// A system module readable by default from the unnamed module, with
    /// only its unqualified exports. Application modules are excluded.
    ///
    /// # Errors
    ///
    /// Reports malformed module descriptors or unreadable JDK metadata.
    pub fn default_module(&self, name: &str) -> Result<Option<BinaryModule>> {
        let mut loader = lock(&self.loader)?;
        let Some(module) = loader.platform_module(name)? else {
            return Ok(None);
        };
        if module.do_not_resolve_by_default {
            return Ok(None);
        }
        if module.default_root() {
            return Ok(Some(module.visible_to("")));
        }
        if !loader.default_graph()?.contains(name) {
            return Ok(None);
        }
        Ok(Some(loader.platform.modules[name].visible_to("")))
    }
}

impl Loader {
    pub(super) fn platform_module(&mut self, name: &str) -> Result<Option<&Descriptor>> {
        if !self.platform.modules.contains_key(name) {
            let Some(module) = read_platform_module(&self.locations[..self.platform_count], name)?
            else {
                return Ok(None);
            };
            self.platform.modules.insert(name.to_owned(), module);
        }
        Ok(self.platform.modules.get(name))
    }

    pub(super) fn platform_package(&mut self, name: &str) -> Result<Option<bool>> {
        if name.is_empty() {
            return Ok(None);
        }
        if let Some(&visible) = self.platform.packages.get(name) {
            return Ok(visible);
        }
        if !valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid package name",
            ));
        }
        let mut owner = None;
        for location in &self.locations[..self.platform_count] {
            match location {
                Location::Image(image) => {
                    owner = lock(image)?.package_owner(name)?.map(str::to_owned);
                }
                Location::Archive { path, .. } if location.is_package(name)? => {
                    owner = Some(
                        path.file_stem()
                            .and_then(|s| s.to_str())
                            .ok_or_else(|| invalid("invalid JMOD filename"))?
                            .to_owned(),
                    );
                }
                _ => continue,
            }
            break;
        }
        let visible = if let Some(owner) = owner {
            let descriptor = self
                .platform_module(&owner)?
                .ok_or_else(|| invalid("missing package owner"))?;
            Some(
                !descriptor.do_not_resolve_by_default
                    && descriptor
                        .exports
                        .iter()
                        .any(|(package, targets)| package == name && targets.is_empty()),
            )
        } else {
            None
        };
        self.platform.packages.insert(name.to_owned(), visible);
        Ok(visible)
    }

    fn default_graph(&mut self) -> Result<&HashSet<String>> {
        if self.platform.defaults.is_none() {
            let mut names = Vec::new();
            for location in &self.locations[..self.platform_count] {
                match location {
                    Location::Image(image) => names.extend(lock(image)?.module_names()?),
                    Location::Archive { path, .. } => names.push(
                        path.file_stem()
                            .and_then(|s| s.to_str())
                            .ok_or_else(|| invalid("invalid JMOD filename"))?
                            .to_owned(),
                    ),
                    Location::Directory(_) => unreachable!(),
                }
            }
            let mut pending = Vec::new();
            for name in names {
                if self
                    .platform_module(&name)?
                    .is_some_and(Descriptor::default_root)
                {
                    pending.push(name);
                }
            }
            let mut graph = HashSet::new();
            while let Some(name) = pending.pop() {
                if graph.insert(name.clone())
                    && let Some(module) = self.platform.modules.get(&name)
                {
                    pending.extend(module.requires.iter().map(|r| r.name.clone()));
                }
            }
            self.platform.defaults = Some(graph);
        }
        Ok(self.platform.defaults.as_ref().unwrap())
    }
}
