//! Native Java 25 binary symbol lookup. A class path belongs to one compilation
//! session. It caches hits and misses, so its inputs must remain unchanged.

mod archive;
mod class;
mod image;
mod modules;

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
    AnnotationType, BinaryModule, Class, Constant, Member, ModuleRequirement, RecordComponent,
    Retention,
};
use modules::ModulePath;

/// Platform classes followed by class directories and JARs in command-line order.
pub struct ClassPath {
    loader: Arc<Mutex<Loader>>,
    modules: Arc<ModulePath>,
    // Keep hot lookups local. Only the first probe per worker takes the lock.
    classes: HashMap<String, Option<Arc<Class>>>,
}

struct Loader {
    locations: Vec<Location>,
    platform_count: usize,
    // Package ownership is fixed before the first class lookup in each view.
    owners: HashMap<String, usize>,
    classes: HashMap<String, Option<Arc<Class>>>,
    packages: HashMap<String, bool>,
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
            Self::Image(image) => lock(image)?.is_package(name),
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
        Class::parse(&bytes, name)
            .map(Some)
            .map_err(|e| at(&path, &e))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| io::Error::other("class path lock poisoned"))
}

fn platform(locations: &[Location], name: &str) -> Result<Option<Descriptor>> {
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
        Ok(Self::view(
            modules,
            locations,
            platform_count,
            HashMap::new(),
        ))
    }

    fn view(
        modules: Arc<ModulePath>,
        locations: Vec<Location>,
        platform_count: usize,
        owners: HashMap<String, usize>,
    ) -> Self {
        Self {
            modules,
            loader: Arc::new(Mutex::new(Loader {
                locations,
                owners,
                platform_count,
                classes: HashMap::new(),
                packages: HashMap::new(),
            })),
            classes: HashMap::new(),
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
            classes: HashMap::new(),
        }
    }

    /// Observable automatic modules in search order.
    #[must_use]
    pub fn automatic_modules(&self) -> &[String] {
        &self.modules.automatic
    }

    /// Whether an observable module comes from the application module path.
    #[must_use]
    pub fn is_application_module(&self, name: &str) -> bool {
        self.modules.entries.contains_key(name)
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
        let loader = lock(&self.loader)?;
        let count = loader.platform_count;
        Ok(platform(&loader.locations[..count], name)?.map(|module| module.visible_to(target)))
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
            routes,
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
        self.classes.get(name)?.as_deref()
    }

    /// Resolve a JVM internal name such as `java/lang/String`. Returns
    /// `Ok(None)` when no class declares that binary name.
    ///
    /// # Errors
    ///
    /// Reports invalid names, malformed declarations and unreadable class path data.
    pub fn lookup(&mut self, name: &str) -> Result<Option<&Class>> {
        if !self.classes.contains_key(name) {
            let class = lock(&self.loader)?.lookup(name)?;
            self.classes.insert(name.to_owned(), class);
        }
        Ok(self.classes[name].as_deref())
    }
}

impl Loader {
    fn locations(&self, package: &str) -> &[Location] {
        match self.owners.get(package) {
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

    fn lookup(&mut self, name: &str) -> Result<Option<Arc<Class>>> {
        if let Some(class) = self.classes.get(name) {
            return Ok(class.clone());
        }
        if !valid_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid JVM class name",
            ));
        }
        let mut result = None;
        let package = name.rsplit_once('/').map_or("", |(p, _)| p);
        for location in self.locations(package) {
            if let Some(class) = location.find(name)? {
                result = Some(Arc::new(class));
                break;
            }
        }
        self.classes.insert(name.to_owned(), result.clone());
        Ok(result)
    }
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
