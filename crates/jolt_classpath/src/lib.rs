//! Native Java 25 binary symbol lookup. A class path belongs to one compilation
//! session. It caches hits and misses, so its inputs must remain unchanged.

mod archive;
mod class;
mod image;

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Result},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use archive::Archive;
pub use class::{
    AnnotationType, Class, Constant, Member, PlatformModule, RecordComponent, Retention,
};

/// Platform classes followed by class directories and JARs in command-line order.
pub struct ClassPath {
    loader: Arc<Mutex<Loader>>,
    // Keep hot lookups local. Only the first probe per worker takes the lock.
    classes: HashMap<String, Option<Arc<Class>>>,
}

struct Loader {
    locations: Vec<Location>,
    classes: HashMap<String, Option<Arc<Class>>>,
    packages: HashMap<String, bool>,
}

enum Location {
    Image(image::Image),
    Directory(PathBuf),
    Archive {
        path: PathBuf,
        jmod: bool,
        index: Option<Archive>,
    },
}

impl Location {
    fn archive(path: PathBuf, jmod: bool) -> Self {
        Self::Archive {
            path,
            jmod,
            index: None,
        }
    }

    fn is_package(&mut self, name: &str) -> Result<bool> {
        match self {
            Self::Image(image) => image.is_package(name),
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
                let archive = match index {
                    Some(archive) => archive,
                    None => index.insert(Archive::open(path, *jmod).map_err(|e| at(path, &e))?),
                };
                Ok(archive.is_package(name))
            }
        }
    }

    fn find(&mut self, name: &str) -> Result<Option<Class>> {
        let (path, bytes) = match self {
            Self::Image(image) => return image.lookup(name),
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
                let archive = match index {
                    Some(archive) => archive,
                    None => index.insert(Archive::open(path, *jmod).map_err(|e| at(path, &e))?),
                };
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

impl ClassPath {
    /// Use the JDK image or `jmods` and explicit class path entries. Empty
    /// entries denote the working directory. Archives open on first use.
    ///
    /// # Errors
    ///
    /// Fails if the JDK is missing its base module or directories are unreadable.
    pub fn new(java_home: &Path, entries: &[PathBuf]) -> Result<Self> {
        let image = java_home.join("lib/modules");
        let mut locations =
            if let Some(image) = image::Image::open(&image).map_err(|e| at(&image, &e))? {
                vec![Location::Image(image)]
            } else {
                Self::jmods(java_home)?
            };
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
        Ok(Self {
            loader: Arc::new(Mutex::new(Loader {
                locations,
                classes: HashMap::new(),
                packages: HashMap::new(),
            })),
            classes: HashMap::new(),
        })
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
            classes: HashMap::new(),
        }
    }

    /// Read the platform module's version, transitive dependencies and
    /// packages exported to `target`. Only the JDK supplies named modules.
    ///
    /// # Errors
    ///
    /// Reports malformed module descriptors or unreadable JDK data.
    pub fn platform_module(&self, name: &str, target: &str) -> Result<Option<PlatformModule>> {
        let mut loader = self
            .loader
            .lock()
            .map_err(|_| io::Error::other("class path lock poisoned"))?;
        for location in &mut loader.locations {
            let bytes = match location {
                Location::Image(image) => image.descriptor(name)?,
                Location::Archive {
                    path,
                    jmod: true,
                    index,
                } if path.file_stem().is_some_and(|stem| stem == name) => {
                    let archive = match index {
                        Some(archive) => archive,
                        None => index.insert(Archive::open(path, true).map_err(|e| at(path, &e))?),
                    };
                    archive.read("module-info").map_err(|e| at(path, &e))?
                }
                _ => continue,
            };
            return bytes
                .map(|b| PlatformModule::parse(&b, name, target))
                .transpose();
        }
        Ok(None)
    }

    /// Whether an on-demand import of this slash-separated package can
    /// see any directly declared class. Subpackages do not count.
    ///
    /// # Errors
    ///
    /// Reports invalid package names or unreadable class path entries.
    pub fn is_package(&mut self, name: &str) -> Result<bool> {
        self.loader
            .lock()
            .map_err(|_| io::Error::other("class path lock poisoned"))?
            .is_package(name)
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
            let class = self
                .loader
                .lock()
                .map_err(|_| io::Error::other("class path lock poisoned"))?
                .lookup(name)?;
            self.classes.insert(name.to_owned(), class);
        }
        Ok(self.classes[name].as_deref())
    }
}

impl Loader {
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
        for location in &mut self.locations {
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
        for location in &mut self.locations {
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
