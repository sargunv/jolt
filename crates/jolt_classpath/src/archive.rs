//! Index class names from the ZIP central directory once. Read, inflate and
//! verify only the entries actually referenced by the sources.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Result,
    path::Path,
    sync::OnceLock,
};

use flate2::read::DeflateDecoder;
use rawzip::{CompressionMethod, FileReader, ZipArchive, ZipArchiveEntryWayfinder};

use crate::{invalid, read_bounded};

type Zip = ZipArchive<FileReader>;

pub(super) struct Archive {
    zip: Zip,
    index: HashMap<String, Entry>,
    packages: OnceLock<HashSet<String>>,
    manifest: Option<Entry>,
}

struct Entry {
    position: ZipArchiveEntryWayfinder,
    method: CompressionMethod,
}

impl Entry {
    fn read(&self, zip: &Zip) -> Result<Vec<u8>> {
        let entry = zip.get_entry(self.position).map_err(invalid)?;
        match self.method {
            CompressionMethod::STORE => read_bounded(entry.verifying_reader(entry.reader())),
            CompressionMethod::DEFLATE => {
                read_bounded(entry.verifying_reader(DeflateDecoder::new(entry.reader())))
            }
            _ => Err(invalid("unsupported: archive compression method")),
        }
    }
}

impl Archive {
    pub(super) fn open(path: &Path, jmod: bool) -> Result<Self> {
        let mut buffer = vec![0; rawzip::RECOMMENDED_BUFFER_SIZE];
        let zip = ZipArchive::from_file(File::open(path)?, &mut buffer).map_err(invalid)?;
        // The size is just a hint. Never trust an arbitrary ZIP count for allocation.
        let mut index = HashMap::with_capacity(zip.entries_hint().min(16384) as usize);
        let mut versioned = Vec::new();
        let mut manifest = None;

        let mut entries = zip.entries(&mut buffer);
        let mut count = 0;
        while let Some(record) = entries.next_entry().map_err(invalid)? {
            count += 1;
            let raw = record.file_path().as_bytes();
            let entry = Entry {
                position: record.wayfinder(),
                method: record.compression_method(),
            };
            if !jmod && raw.eq_ignore_ascii_case(b"META-INF/MANIFEST.MF") {
                manifest = Some(entry);
                continue;
            }

            let Some(raw) = raw.strip_suffix(b".class") else {
                continue;
            };
            let name = str::from_utf8(raw).map_err(invalid)?;
            if jmod {
                if let Some(name) = name.strip_prefix("classes/") {
                    index.insert(name.to_owned(), entry);
                }
            } else if let Some(version) = name.strip_prefix("META-INF/versions/") {
                if let Some((release, class)) = version.split_once('/')
                    && let Ok(number @ 9..=25) = release.parse::<u8>()
                    && !release.starts_with(['0', '+'])
                {
                    versioned.push((number, class.to_owned(), entry));
                }
            } else {
                index.insert(name.to_owned(), entry);
            }
        }
        if count != zip.entries_hint() {
            return Err(invalid("wrong archive entry count"));
        }

        // The manifest need not precede the class entries. Apply overlays
        // from older to newer versions (JAR specification, Multi-Release).
        if !versioned.is_empty()
            && let Some(manifest) = &manifest
            && attribute(&manifest.read(&zip)?, b"Multi-Release")
                .is_some_and(|value| value.eq_ignore_ascii_case(b"true"))
        {
            versioned.sort_by_key(|(number, _, _)| *number);
            index.extend(versioned.into_iter().map(|(_, name, entry)| (name, entry)));
        }
        Ok(Self {
            zip,
            index,
            packages: OnceLock::new(),
            manifest,
        })
    }

    pub(super) fn automatic_name(&self) -> Result<Option<String>> {
        let Some(manifest) = &self.manifest else {
            return Ok(None);
        };
        attribute(&manifest.read(&self.zip)?, b"Automatic-Module-Name")
            .map(|name| String::from_utf8(name).map_err(invalid))
            .transpose()
    }

    pub(super) fn packages(&self) -> &HashSet<String> {
        self.packages.get_or_init(|| {
            let mut packages = HashSet::new();
            for key in self.index.keys() {
                if let Some((package, _)) = key.rsplit_once('/')
                    && !key.starts_with("META-INF/")
                    && !packages.contains(package)
                {
                    packages.insert(package.to_owned());
                }
            }
            packages
        })
    }

    pub(super) fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.index
            .get(name)
            .map(|entry| entry.read(&self.zip))
            .transpose()
    }

    pub(super) fn list_package_classes(&self, package: &str) -> Vec<String> {
        let mut out = Vec::new();
        for key in self.index.keys() {
            let matches = if package.is_empty() {
                !key.contains('/')
            } else if let Some(rest) = key.strip_prefix(package) {
                rest.starts_with('/') && !rest[1..].contains('/')
            } else {
                false
            };
            if matches {
                let simple = key.rsplit_once('/').map_or(key.as_str(), |(_, s)| s);
                out.push(simple.to_owned());
            }
        }
        out
    }
}

// Only the main section of a manifest controls the archive. Join
// continuation lines before comparing either the key or the value.
fn attribute(manifest: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    let mut header = Vec::new();
    let mut value = None;
    for line in manifest.split(|&b| b == b'\n').chain([&[][..]]) {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(rest) = line.strip_prefix(b" ") {
            header.extend_from_slice(rest);
            continue;
        }
        if let Some((name, text)) = header.split_at_checked(key.len())
            && name.eq_ignore_ascii_case(key)
            && let Some(text) = text.strip_prefix(b": ")
        {
            value = Some(text.to_vec());
        }
        if line.is_empty() {
            break;
        }
        header.clear();
        header.extend_from_slice(line);
    }
    value
}
