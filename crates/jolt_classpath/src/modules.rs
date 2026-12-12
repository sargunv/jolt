//! Discover one level of JPMS module-path entries. A directory with its
//! own descriptor is an exploded module, never a container of modules.

use crate::{
    Archive, Location, ModuleRequirement, at, class::Descriptor, invalid, read_bounded,
    read_platform_module, valid_name,
};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Result},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Default)]
pub(super) struct ModulePath {
    pub automatic: Vec<String>,
    pub entries: HashMap<String, (Descriptor, Location)>,
}

impl ModulePath {
    pub(super) fn discover(entries: &[PathBuf], jdk: &[Location]) -> Result<Self> {
        let mut modules = Self::default();
        for path in entries {
            let metadata = match fs::metadata(path) {
                Ok(metadata) => metadata,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(at(path, &e)),
            };
            if metadata.is_dir() && !exploded(path)? {
                let mut children = fs::read_dir(path)
                    .map_err(|e| at(path, &e))?
                    .map(|entry| entry.map(|e| e.path()))
                    .collect::<Result<Vec<_>>>()?;
                children.sort_unstable();
                let mut siblings = HashSet::new();
                for child in children {
                    let directory = child.is_dir();
                    if directory && !exploded(&child)? || !directory && !archive(&child) {
                        continue;
                    }
                    modules.add(&child, directory, &mut siblings, jdk)?;
                }
            } else {
                modules.add(path, metadata.is_dir(), &mut HashSet::new(), jdk)?;
            }
        }
        Ok(modules)
    }

    fn add(
        &mut self,
        path: &Path,
        directory: bool,
        siblings: &mut HashSet<String>,
        jdk: &[Location],
    ) -> Result<()> {
        let (descriptor, location) = read_module(path, directory).map_err(|e| at(path, &e))?;
        let name = &descriptor.name;
        if !siblings.insert(name.clone()) {
            return Err(at(
                path,
                &invalid(format!("duplicate module {name} in module directory")),
            ));
        }
        // The system modules precede the application module path. Each
        // top-level path entry shadows all subsequent entries of that name.
        if !self.entries.contains_key(name) && read_platform_module(jdk, name)?.is_none() {
            if descriptor.automatic {
                self.automatic.push(name.clone());
            }
            self.entries.insert(name.clone(), (descriptor, location));
        }
        Ok(())
    }
}

fn exploded(dir: &Path) -> Result<bool> {
    let descriptor = dir.join("module-info.class");
    descriptor.try_exists().map_err(|e| at(&descriptor, &e))
}

fn archive(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jar" || e == "jmod")
}

fn read_module(path: &Path, directory: bool) -> Result<(Descriptor, Location)> {
    if directory {
        let bytes = read_bounded(File::open(path.join("module-info.class"))?)?;
        return Ok((Descriptor::parse(&bytes)?, Location::Directory(path.into())));
    }
    if !archive(path) {
        return Err(invalid(
            "expected an exploded module, modular archive or directory of modules",
        ));
    }
    let jmod = path.extension().is_some_and(|e| e == "jmod");
    let archive = Archive::open(path, jmod)?;
    let descriptor = if let Some(bytes) = archive.read("module-info")? {
        Descriptor::parse(&bytes)?
    } else if jmod {
        return Err(invalid("missing module-info.class in JMOD"));
    } else {
        automatic(path, &archive)?
    };
    Ok((
        descriptor,
        Location::Archive {
            path: path.into(),
            jmod,
            index: Arc::new(archive.into()),
        },
    ))
}

fn automatic(path: &Path, jar: &Archive) -> Result<Descriptor> {
    let name = if let Some(name) = jar.automatic_name()? {
        name
    } else {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid("invalid automatic module filename"))?;
        // Strip the first hyphen followed by digits and a dot or end of
        // name. Fold each run of non-alphanumeric bytes to a single dot.
        let base = stem
            .match_indices('-')
            .find_map(|(i, _)| {
                let suffix = &stem[i + 1..];
                let digits = suffix.bytes().take_while(u8::is_ascii_digit).count();
                (digits > 0 && (digits == suffix.len() || suffix[digits..].starts_with('.')))
                    .then_some(&stem[..i])
            })
            .unwrap_or(stem);
        base.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(".")
    };
    if !name.split('.').all(jolt_java_syntax::is_identifier) {
        return Err(invalid(format!("invalid automatic module name {name:?}")));
    }
    let mut packages: Vec<_> = jar
        .packages()
        .iter()
        .filter(|p| valid_name(p) && p.split('/').all(jolt_java_syntax::is_identifier))
        .cloned()
        .collect();
    packages.sort_unstable();
    Ok(Descriptor {
        name,
        version: None,
        requires: vec![ModuleRequirement {
            name: "java.base".into(),
            transitive: false,
            optional: false,
        }],
        exports: packages.into_iter().map(|p| (p, vec![])).collect(),
        automatic: true,
        do_not_resolve_by_default: false,
    })
}
