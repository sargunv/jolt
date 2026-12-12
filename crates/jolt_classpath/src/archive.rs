//! Index class names from the ZIP central directory once. Read, inflate and
//! verify only the entries actually referenced by the sources.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Result,
    path::Path,
};

use flate2::read::DeflateDecoder;
use rawzip::{CompressionMethod, FileReader, ZipArchive, ZipArchiveEntryWayfinder};

use crate::{invalid, read_bounded};

type Zip = ZipArchive<FileReader>;

pub(super) struct Archive {
    zip: Zip,
    index: HashMap<String, Entry>,
    packages: Option<HashSet<String>>,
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
            && let Some(manifest) = manifest
            && multi_release(&manifest.read(&zip)?)
        {
            versioned.sort_by_key(|(number, _, _)| *number);
            index.extend(versioned.into_iter().map(|(_, name, entry)| (name, entry)));
        }
        Ok(Self {
            zip,
            index,
            packages: None,
        })
    }

    pub(super) fn is_package(&mut self, name: &str) -> bool {
        self.packages
            .get_or_insert_with(|| {
                let mut packages = HashSet::new();
                for key in self.index.keys() {
                    if let Some((package, _)) = key.rsplit_once('/')
                        && !packages.contains(package)
                    {
                        packages.insert(package.to_owned());
                    }
                }
                packages
            })
            .contains(name)
    }

    pub(super) fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.index
            .get(name)
            .map(|entry| entry.read(&self.zip))
            .transpose()
    }
}

// Only the main section of a manifest controls multi-release behavior.
// Join continuation lines before comparing the header and its value.
fn multi_release(manifest: &[u8]) -> bool {
    let mut header = Vec::new();
    for line in manifest.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(rest) = line.strip_prefix(b" ") {
            header.extend_from_slice(rest);
        } else {
            if header.eq_ignore_ascii_case(b"Multi-Release: true") {
                return true;
            }
            if line.is_empty() {
                return false;
            }
            header.clear();
            header.extend_from_slice(line);
        }
    }
    header.eq_ignore_ascii_case(b"Multi-Release: true")
}
