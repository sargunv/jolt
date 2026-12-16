//! Native Java 25 binary symbol lookup. A class path belongs to one compilation
//! session. It caches hits and misses, so its inputs must remain unchanged.

mod archive;
mod class;
mod image;
mod modules;
mod platform;

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Result},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use archive::Archive;
use class::Descriptor;
pub use class::{
    AnnotationType, BinaryModule, Class, Constant, Deprecation, Member, ModuleRequirement,
    RecordComponent, Retention,
};
use hashbrown::hash_map::EntryRef;
use modules::ModulePath;

const UNSUPPORTED_MODULE: &str = "jdk.unsupported";

/// Raw `.class` bytes located on the platform, module, or class path.
#[derive(Clone)]
pub struct RawClass {
    pub bytes: Vec<u8>,
    pub visible: bool,
    pub proprietary: bool,
    pub module: Option<String>,
}

/// Platform classes followed by class directories and JARs in command-line order.
pub struct ClassPath {
    loader: Arc<Mutex<Loader>>,
    modules: Arc<ModulePath>,
    // Keep hot lookups local. Only the first probe per worker takes the lock.
    classes: hashbrown::HashMap<String, Option<Arc<Loaded>>>,
    raw_classes: hashbrown::HashMap<String, Option<Arc<RawClass>>>,
    package_classes: hashbrown::HashMap<String, Arc<[String]>>,
}

struct Loaded {
    class: Class,
    visible: bool,
}

struct Loader {
    locations: Vec<Location>,
    platform_count: usize,
    // Package ownership is fixed before the first class lookup in each view.
    owners: Option<HashMap<String, usize>>,
    platform: platform::Platform,
    classes: hashbrown::HashMap<String, Option<Arc<Loaded>>>,
    raw_classes: hashbrown::HashMap<String, Option<Arc<RawClass>>>,
    packages: hashbrown::HashMap<String, bool>,
    package_classes: hashbrown::HashMap<String, Arc<[String]>>,
}

#[derive(Clone)]
enum Location {
    Image(Arc<Mutex<image::Image>>),
    Directory(PathBuf),
    Archive {
        path: PathBuf,
        jmod: bool,
        index: Arc<OnceLock<Archive>>,
    },
}

// Share lazily indexed JMODs across compilation views. An I/O error leaves
// the cell empty so a subsequent lookup can retry opening the file.
fn indexed<'a>(index: &'a OnceLock<Archive>, path: &Path, jmod: bool) -> Result<&'a Archive> {
    if let Some(archive) = index.get() {
        return Ok(archive);
    }
    let archive = Archive::open(path, jmod).map_err(|e| at(path, &e))?;
    Ok(index.get_or_init(|| archive))
}

type RawClassEntry = (Vec<u8>, Option<String>, bool);

impl Location {
    fn archive(path: PathBuf, jmod: bool) -> Self {
        Self::Archive {
            path,
            jmod,
            index: Arc::default(),
        }
    }

    fn is_package(&self, name: &str) -> Result<bool> {
        match self {
            Self::Image(image) => Ok(lock(image)?.package_owner(name)?.is_some()),
            Self::Directory(root) => {
                let path = root.join(name);
                match fs::read_dir(&path) {
                    Ok(entries) => {
                        for entry in entries {
                            let entry = entry.map_err(|e| at(&path, &e))?;
                            if entry.path().extension().is_some_and(|e| e == "class")
                                && entry.path().is_file()
                            {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(false)
                    }
                    Err(e) => Err(at(&path, &e)),
                }
            }
            Self::Archive { path, jmod, index } => {
                let archive = indexed(index, path, *jmod)?;
                Ok(archive.packages().contains(name))
            }
        }
    }

    fn find(&self, name: &str) -> Result<Option<Class>> {
        let (path, bytes) = match self {
            Self::Image(image) => return lock(image)?.lookup(name),
            Self::Directory(root) => {
                let path = root.join(format!("{name}.class"));
                match File::open(&path) {
                    Ok(file) => {
                        let bytes = read_bounded(file).map_err(|e| at(&path, &e))?;
                        (path, bytes)
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        return Ok(None);
                    }
                    Err(e) => return Err(at(&path, &e)),
                }
            }
            Self::Archive { path, jmod, index } => {
                let archive = indexed(index, path, *jmod)?;
                let Some(bytes) = archive.read(name).map_err(|e| at(path, &e))? else {
                    return Ok(None);
                };
                (path.clone(), bytes)
            }
        };
        let module = match self {
            Self::Archive { jmod: true, .. } => path.file_stem().and_then(|s| s.to_str()),
            _ => None,
        };
        match Class::parse(&bytes, name, module == Some(UNSUPPORTED_MODULE)) {
            Ok(class) => Ok(Some(class)),
            Err(_) if matches!(self, Self::Directory(root) if misspelled(root, &path)) => Ok(None),
            Err(e) => Err(at(&path, &e)),
        }
    }

    fn read_raw(&self, name: &str) -> Result<Option<RawClassEntry>> {
        match self {
            Self::Image(image) => Ok(lock(image)?.read_raw_class(name)?.map(|(bytes, module)| {
                let proprietary = module == UNSUPPORTED_MODULE;
                (bytes, Some(module), proprietary)
            })),
            Self::Directory(root) => {
                let path = root.join(format!("{name}.class"));
                match File::open(&path) {
                    Ok(file) => {
                        if misspelled(root, &path) {
                            return Ok(None);
                        }
                        let bytes = read_bounded(file).map_err(|e| at(&path, &e))?;
                        Ok(Some((bytes, None, false)))
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(None)
                    }
                    Err(e) => Err(at(&path, &e)),
                }
            }
            Self::Archive { path, jmod, index } => {
                let archive = indexed(index, path, *jmod)?;
                let Some(bytes) = archive.read(name).map_err(|e| at(path, &e))? else {
                    return Ok(None);
                };
                let module = if *jmod {
                    path.file_stem().and_then(|s| s.to_str()).map(str::to_owned)
                } else {
                    None
                };
                let proprietary = module.as_deref() == Some(UNSUPPORTED_MODULE);
                Ok(Some((bytes, module, proprietary)))
            }
        }
    }

    fn list_package_classes(&self, package: &str) -> Result<Vec<String>> {
        match self {
            Self::Image(image) => lock(image)?.list_package_classes(package),
            Self::Directory(root) => {
                let path = if package.is_empty() {
                    root.clone()
                } else {
                    root.join(package)
                };
                let mut names = Vec::new();
                match fs::read_dir(&path) {
                    Ok(entries) => {
                        for entry in entries {
                            let entry = entry.map_err(|e| at(&path, &e))?;
                            let p = entry.path();
                            if p.extension().is_some_and(|e| e == "class")
                                && p.is_file()
                                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                            {
                                names.push(stem.to_owned());
                            }
                        }
                        Ok(names)
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        Ok(names)
                    }
                    Err(e) => Err(at(&path, &e)),
                }
            }
            Self::Archive { path, jmod, index } => {
                let archive = indexed(index, path, *jmod)?;
                Ok(archive.list_package_classes(package))
            }
        }
    }
}

// On a case-insensitive volume a probe for p/internal can open p/Internal.class.
// Only inspect directory entries after a parse failure, and only suppress that
// error if a complete listing proves a class or package component is absent.
#[cold]
fn misspelled(root: &Path, path: &Path) -> bool {
    for part in path.ancestors().take_while(|&p| p != root) {
        if let (Some(parent), Some(name)) = (part.parent(), part.file_name())
            && let Ok(mut entries) = fs::read_dir(parent)
            && entries.all(|entry| entry.is_ok_and(|e| e.file_name() != name))
        {
            return true;
        }
    }
    false
}

fn lock<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| io::Error::other("class path lock poisoned"))
}

fn read_platform_module(locations: &[Location], name: &str) -> Result<Option<Descriptor>> {
    for location in locations {
        let bytes = match location {
            Location::Image(image) => lock(image)?.descriptor(name)?,
            Location::Archive {
                path,
                jmod: true,
                index,
            } if path.file_stem().is_some_and(|stem| stem == name) => {
                let archive = indexed(index, path, true)?;
                archive.read("module-info").map_err(|e| at(path, &e))?
            }
            _ => continue,
        };
        let Some(bytes) = bytes else { return Ok(None) };
        let descriptor = Descriptor::parse(&bytes)?;
        if descriptor.name != name {
            return Err(invalid("unexpected platform module name"));
        }
        return Ok(Some(descriptor));
    }
    Ok(None)
}

impl ClassPath {
    /// Use the JDK image or `jmods` and explicit class path entries. Empty
    /// entries denote the working directory. Archives open on first use.
    ///
    /// # Errors
    ///
    /// Fails if the JDK is missing its base module or directories are unreadable.
    pub fn new(java_home: &Path, entries: &[PathBuf]) -> Result<Self> {
        Self::with_modules(java_home, entries, &[])
    }

    /// Discover application modules separately from the ordinary class path.
    /// Only a [named view](Self::named) searches them for classes.
    ///
    /// # Errors
    ///
    /// Also reports unreadable or malformed modules and duplicate modules
    /// in a single directory on the module path.
    pub fn with_modules(
        java_home: &Path,
        entries: &[PathBuf],
        module_path: &[PathBuf],
    ) -> Result<Self> {
        let image = java_home.join("lib/modules");
        let mut locations =
            if let Some(image) = image::Image::open(&image).map_err(|e| at(&image, &e))? {
                vec![Location::Image(Arc::new(Mutex::new(image)))]
            } else {
                Self::jmods(java_home)?
            };
        let platform_count = locations.len();
        let modules = Arc::new(ModulePath::discover(module_path, &locations)?);
        for entry in entries {
            let path = if entry.as_os_str().is_empty() {
                Path::new(".")
            } else {
                entry
            };
            match fs::metadata(path) {
                Ok(meta) if meta.is_dir() => locations.push(Location::Directory(path.to_owned())),
                Ok(_) => locations.push(Location::archive(path.to_owned(), false)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(at(path, &e)),
            }
        }
        Ok(Self::view(modules, locations, platform_count, None))
    }

    fn view(
        modules: Arc<ModulePath>,
        locations: Vec<Location>,
        platform_count: usize,
        owners: Option<HashMap<String, usize>>,
    ) -> Self {
        Self {
            modules,
            loader: Arc::new(Mutex::new(Loader {
                locations,
                owners,
                platform_count,
                platform: platform::Platform::default(),
                classes: hashbrown::HashMap::new(),
                raw_classes: hashbrown::HashMap::new(),
                packages: hashbrown::HashMap::new(),
                package_classes: hashbrown::HashMap::new(),
            })),
            classes: hashbrown::HashMap::new(),
            raw_classes: hashbrown::HashMap::new(),
            package_classes: hashbrown::HashMap::new(),
        }
    }

    fn jmods(java_home: &Path) -> Result<Vec<Location>> {
        let dir = java_home.join("jmods");
        let base = dir.join("java.base.jmod");
        let mut modules = fs::read_dir(&dir)
            .map_err(|e| at(&dir, &e))?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<Result<Vec<_>>>()?;
        modules.retain(|path| path.extension().is_some_and(|s| s == "jmod"));
        modules.sort_unstable_by(|a, b| (a != &base, a).cmp(&(b != &base, b)));
        if modules.first() != Some(&base) {
            return Err(at(&base, &io::ErrorKind::NotFound.into()));
        }
        Ok(modules
            .into_iter()
            .map(|path| Location::archive(path, true))
            .collect())
    }

    /// Share the ordered class path and decoded binary classes with a
    /// compilation worker. Each worker has its own cache of references.
    #[must_use]
    pub fn worker(&self) -> Self {
        Self {
            loader: Arc::clone(&self.loader),
            modules: Arc::clone(&self.modules),
            classes: hashbrown::HashMap::new(),
            raw_classes: hashbrown::HashMap::new(),
            package_classes: hashbrown::HashMap::new(),
        }
    }

    /// Observable automatic modules in search order.
    #[must_use]
    pub fn automatic_modules(&self) -> &[String] {
        &self.modules.automatic
    }

    /// Read a named module's version, dependencies and exports to `target`.
    ///
    /// # Errors
    ///
    /// Reports malformed platform module descriptors or unreadable JDK data.
    pub fn module(&self, name: &str, target: &str) -> Result<Option<BinaryModule>> {
        if let Some((descriptor, _)) = self.modules.entries.get(name) {
            return Ok(Some(descriptor.visible_to(target)));
        }
        Ok(lock(&self.loader)?
            .platform_module(name)?
            .map(|module| module.visible_to(target)))
    }

    /// Create a fresh lookup cache for a named compilation. Include the JDK
    /// and only the resolved application modules, in the supplied order.
    /// Each exported package maps to its sole readable owner. Unexported
    /// packages stay available for linking dependencies of public classes.
    ///
    /// # Errors
    ///
    /// Reports unknown modules and exports whose owners are not resolved.
    pub fn named(&self, resolved: &[String], owners: &HashMap<String, String>) -> Result<Self> {
        let loader = lock(&self.loader)?;
        let count = loader.platform_count;
        let mut locations = loader.locations[..count].to_vec();
        drop(loader);
        let mut indices = HashMap::new();
        for name in resolved {
            if indices.contains_key(name) {
                continue;
            }
            let index = if let Some((_, location)) = self.modules.entries.get(name) {
                locations.push(location.clone());
                locations.len() - 1
            } else {
                let mut found = None;
                for (i, location) in locations[..count].iter().enumerate() {
                    let matches = match location {
                        Location::Image(image) => lock(image)?.has_module(name)?,
                        Location::Archive { path, .. } => {
                            path.file_stem().is_some_and(|stem| stem == name.as_str())
                        }
                        Location::Directory(_) => false,
                    };
                    if matches {
                        found = Some(i);
                        break;
                    }
                }
                found.ok_or_else(|| invalid(format!("module not found: {name}")))?
            };
            indices.insert(name, index);
        }
        let mut routes = HashMap::with_capacity(owners.len());
        for (package, name) in owners {
            let index = indices
                .get(name)
                .ok_or_else(|| invalid(format!("unresolved owner {name} of package {package}")))?;
            routes.insert(package.clone(), *index);
        }
        Ok(Self::view(
            Arc::clone(&self.modules),
            locations,
            count,
            Some(routes),
        ))
    }

    /// Whether an on-demand import of this slash-separated package can
    /// see any directly declared class. Subpackages do not count.
    ///
    /// # Errors
    ///
    /// Reports invalid package names or unreadable class path entries.
    pub fn is_package(&mut self, name: &str) -> Result<bool> {
        lock(&self.loader)?.is_package(name)
    }

    /// Borrow a class already resolved by this worker. Does no I/O,
    /// allowing a traversal to hold references to multiple declarations.
    /// A miss here must be resolved with [`Self::lookup`].
    #[must_use]
    pub fn cached(&self, name: &str) -> Option<&Class> {
        Some(&self.classes.get(name)?.as_ref()?.class)
    }

    /// Resolve a JVM internal name such as `java/lang/String`. Returns
    /// `Ok(None)` when no class declares that binary name.
    ///
    /// # Errors
    ///
    /// Reports invalid names, malformed declarations and unreadable class path data.
    pub fn lookup(&mut self, name: &str) -> Result<Option<&Class>> {
        Ok(self.loaded(name)?.map(|loaded| &loaded.class))
    }

    /// A class available by name in Java source. Binary resolution through
    /// [`Self::lookup`] also sees inaccessible supertypes of exported classes.
    ///
    /// # Errors
    ///
    /// Reports invalid names, malformed declarations and unreadable dependencies.
    pub fn visible_class(&mut self, name: &str) -> Result<Option<&Class>> {
        Ok(self
            .loaded(name)?
            .filter(|loaded| loaded.visible)
            .map(|loaded| &loaded.class))
    }

    /// Read raw `.class` bytes for a JVM internal name such as `java/lang/String`.
    ///
    /// # Errors
    ///
    /// Reports invalid names or unreadable class path entries.
    pub fn read_raw_class(&mut self, name: &str) -> Result<Option<Arc<RawClass>>> {
        let cached = match self.raw_classes.entry_ref(name) {
            EntryRef::Occupied(entry) => entry.into_mut(),
            EntryRef::Vacant(entry) => entry.insert(lock(&self.loader)?.read_raw_class(name)?),
        };
        Ok(cached.clone())
    }

    /// List direct `.class` simple names declared in a slash-separated package.
    ///
    /// # Errors
    ///
    /// Reports invalid package names or unreadable class path entries.
    pub fn list_package_classes(&mut self, package: &str) -> Result<Arc<[String]>> {
        let cached = match self.package_classes.entry_ref(package) {
            EntryRef::Occupied(entry) => entry.into_mut(),
            EntryRef::Vacant(entry) => {
                entry.insert(lock(&self.loader)?.list_package_classes(package)?)
            }
        };
        Ok(Arc::clone(cached))
    }

    fn loaded(&mut self, name: &str) -> Result<Option<&Loaded>> {
        let cached = match self.classes.entry_ref(name) {
            EntryRef::Occupied(entry) => entry.into_mut(),
            EntryRef::Vacant(entry) => entry.insert(lock(&self.loader)?.lookup(name)?),
        };
        Ok(cached.as_deref())
    }
}

impl Loader {
    fn locations(&self, package: &str) -> &[Location] {
        match self.owners.as_ref().and_then(|owners| owners.get(package)) {
            Some(&index) => std::slice::from_ref(&self.locations[index]),
            None => &self.locations,
        }
    }

    fn is_package(&mut self, name: &str) -> Result<bool> {
        if let Some(found) = self.packages.get(name) {
            return Ok(*found);
        }
        if !valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid package name",
            ));
        }
        let mut found = false;
        for location in self.locations(name) {
            if location.is_package(name)? {
                found = true;
                break;
            }
        }
        self.packages.insert(name.to_owned(), found);
        Ok(found)
    }

    fn lookup(&mut self, name: &str) -> Result<Option<Arc<Loaded>>> {
        if let Some(class) = self.classes.get(name) {
            return Ok(class.clone());
        }
        if !valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid JVM class name",
            ));
        }
        let package = name.rsplit_once('/').map_or("", |(p, _)| p);
        let (class, visible) = if let Some(owners) = &self.owners {
            (
                find(self.locations(package), name)?,
                owners.contains_key(package),
            )
        } else if self.platform_count == self.locations.len() {
            // No ordinary class path. Avoid package resolution on misses.
            let class = find(&self.locations, name)?;
            let visible = class.is_some() && self.platform_package(package)? == Some(true);
            (class, visible)
        } else {
            // An unnamed compilation cannot extend an exported JDK package.
            // A hidden package can contain class path declarations, even ones
            // sharing binary names with JDK internals. Keep those internals
            // available for linkage when there is no class path declaration.
            let visibility = self.platform_package(package)?;
            let (jdk, entries) = self.locations.split_at(self.platform_count);
            match visibility {
                Some(true) => (find(jdk, name)?, true),
                None => (find(entries, name)?, true),
                Some(false) => match find(entries, name)? {
                    Some(class) => (Some(class), true),
                    None => (find(jdk, name)?, false),
                },
            }
        };
        let result = class.map(|class| Arc::new(Loaded { class, visible }));
        self.classes.insert(name.to_owned(), result.clone());
        Ok(result)
    }

    fn read_raw_class(&mut self, name: &str) -> Result<Option<Arc<RawClass>>> {
        if let Some(cached) = self.raw_classes.get(name) {
            return Ok(cached.clone());
        }
        if !valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid JVM class name",
            ));
        }
        let package = name.rsplit_once('/').map_or("", |(p, _)| p);
        let (found, visible) = if let Some(owners) = &self.owners {
            (
                find_raw(self.locations(package), name)?,
                owners.contains_key(package),
            )
        } else if self.platform_count == self.locations.len() {
            let found = find_raw(&self.locations, name)?;
            let visible = found.is_some() && self.platform_package(package)? == Some(true);
            (found, visible)
        } else {
            let visibility = self.platform_package(package)?;
            let (jdk, entries) = self.locations.split_at(self.platform_count);
            match visibility {
                Some(true) => (find_raw(jdk, name)?, true),
                None => (find_raw(entries, name)?, true),
                Some(false) => match find_raw(entries, name)? {
                    Some(raw) => (Some(raw), true),
                    None => (find_raw(jdk, name)?, false),
                },
            }
        };
        let result = found.map(|(bytes, module, proprietary)| {
            Arc::new(RawClass {
                bytes,
                visible,
                proprietary,
                module,
            })
        });
        self.raw_classes.insert(name.to_owned(), result.clone());
        Ok(result)
    }

    fn list_package_classes(&mut self, package: &str) -> Result<Arc<[String]>> {
        if let Some(cached) = self.package_classes.get(package) {
            return Ok(Arc::clone(cached));
        }
        if !package.is_empty() && !valid_name(package) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid package name",
            ));
        }
        let mut names = Vec::new();
        let mut seen = hashbrown::HashSet::new();
        let locations: &[Location] = if self.owners.is_some() {
            self.locations(package)
        } else {
            let visibility = self.platform_package(package)?;
            let (jdk, entries) = self.locations.split_at(self.platform_count);
            match visibility {
                Some(true) => jdk,
                None | Some(false) => entries,
            }
        };
        for location in locations {
            for name in location.list_package_classes(package)? {
                if seen.insert(name.clone()) {
                    names.push(name);
                }
            }
        }
        let result: Arc<[String]> = names.into();
        self.package_classes
            .insert(package.to_owned(), Arc::clone(&result));
        Ok(result)
    }
}

fn find_raw(locations: &[Location], name: &str) -> Result<Option<RawClassEntry>> {
    for location in locations {
        if let Some(raw) = location.read_raw(name)? {
            return Ok(Some(raw));
        }
    }
    Ok(None)
}

fn find(locations: &[Location], name: &str) -> Result<Option<Class>> {
    for location in locations {
        if let Some(class) = location.find(name)? {
            return Ok(Some(class));
        }
    }
    Ok(None)
}

// Binary names must be safe to use as relative paths on every supported OS.
fn valid_name(name: &str) -> bool {
    !name.contains(['.', '\\', ';', '[', ':', '\0']) && !name.split('/').any(str::is_empty)
}

fn at(path: &Path, error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn invalid(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Bound extraction independently of the archive's claimed uncompressed size.
fn read_bounded(reader: impl Read) -> Result<Vec<u8>> {
    const LIMIT: u64 = 64 << 20;
    let mut bytes = Vec::new();
    reader.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid("unsupported: class or manifest exceeds 64 MiB"));
    }
    Ok(bytes)
}
