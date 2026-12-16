//! `OpenJDK`'s `lib/modules` (JIMAGE v1). Keep only the index resident and
//! query its perfect hash, including the /packages table for module ownership.
//! This avoids enumerating every JMOD when probing application class names.

use std::{
    fs::File,
    io::{self, Read, Result, Seek, SeekFrom},
    path::Path,
};

use crate::{Class, invalid};

pub(super) struct Image {
    file: File,
    index: Vec<u8>,
    slots: usize,
    strings: usize,
    /// Cache `/packages/<dot_pkg>` -> owning module names (empty if not a JDK package).
    package_modules: hashbrown::HashMap<String, Vec<String>>,
}

impl Image {
    pub(super) fn open(path: &Path) -> Result<Option<Self>> {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        // Seven native-endian u32s. Use JMODs for non-native and newer formats.
        let mut header = [0; 28];
        file.read_exact(&mut header)?;
        if word(&header, 0)? != 0xcafe_dada || word(&header, 4)? != 0x0001_0000 {
            return Ok(None);
        }
        let slots = word(&header, 16)? as usize;
        let strings = slots * 8 + word(&header, 20)? as usize;
        let size = strings + word(&header, 24)? as usize;
        if slots == 0 || size > 64 << 20 {
            return Err(malformed());
        }
        let mut index = vec![0; size];
        file.read_exact(&mut index)?;
        let image = Self {
            file,
            index,
            slots,
            strings,
            package_modules: hashbrown::HashMap::new(),
        };
        // A jlink image may compress its resources. Let JMODs handle that case.
        if let Some(row) = image.find("/java.base/java/lang/Object.class")?
            && row[6] == 0
        {
            Ok(Some(image))
        } else {
            Ok(None)
        }
    }

    pub(super) fn package_owner(&mut self, name: &str) -> Result<Option<&str>> {
        let Some(row) = self.find(&format!("/packages/{}", name.replace('/', ".")))? else {
            return Ok(None);
        };
        for owner in self.read(&row)?.chunks_exact(8) {
            // A module with only subpackages cannot satisfy an on-demand import.
            if word(owner, 0)? == 0 {
                return self.string(word(owner, 4)? as usize).map(Some);
            }
        }
        Ok(None)
    }

    // /modules is a list of offsets into the location table. Read this
    // directory only when a module import needs the complete default graph.
    pub(super) fn module_names(&mut self) -> Result<Vec<String>> {
        let root = self.find("/modules")?.ok_or_else(malformed)?;
        let directory = self.read(&root)?;
        if !directory.len().is_multiple_of(4) || directory.len() / 4 > self.slots {
            return Err(malformed());
        }
        directory
            .chunks_exact(4)
            .map(|offset| {
                let row = self.row(word(offset, 0)? as usize)?;
                let name = self.string(row[3])?;
                if name.is_empty() || name.contains('/') {
                    return Err(malformed());
                }
                Ok(name.to_owned())
            })
            .collect()
    }

    pub(super) fn has_module(&self, name: &str) -> Result<bool> {
        Ok(self.find(&format!("/{name}/module-info.class"))?.is_some())
    }

    pub(super) fn descriptor(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        self.find(&format!("/{name}/module-info.class"))?
            .map(|row| self.read(&row))
            .transpose()
    }

    pub(super) fn lookup(&mut self, name: &str) -> Result<Option<Class>> {
        let Some((bytes, module)) = self.read_raw_class(name)? else {
            return Ok(None);
        };
        let proprietary = module == crate::UNSUPPORTED_MODULE;
        Class::parse(&bytes, name, proprietary).map(Some)
    }

    fn package_owner_modules(&mut self, package: &str) -> Result<&[String]> {
        if !self.package_modules.contains_key(package) {
            let mut mods = Vec::new();
            if let Some(row) = self.find(&format!("/packages/{}", package.replace('/', ".")))? {
                let owners = self.read(&row)?;
                for owner in owners.chunks_exact(8) {
                    if word(owner, 0)? != 0 {
                        // This module contains only subpackages.
                        continue;
                    }
                    mods.push(self.string(word(owner, 4)? as usize)?.to_owned());
                }
            }
            self.package_modules.insert(package.to_owned(), mods);
        }
        Ok(self.package_modules[package].as_slice())
    }

    pub(super) fn read_raw_class(&mut self, name: &str) -> Result<Option<(Vec<u8>, String)>> {
        let Some((package, _)) = name.rsplit_once('/') else {
            return Ok(None);
        };
        let modules: Vec<String> = self.package_owner_modules(package)?.to_vec();
        for module in modules {
            let key = format!("/{module}/{name}.class");
            if let Some(row) = self.find(&key)? {
                return Ok(Some((self.read(&row)?, module)));
            }
        }
        Ok(None)
    }

    /// List direct `.class` simple names in a slash-separated package inside the JDK image.
    pub(super) fn list_package_classes(&mut self, package: &str) -> Result<Vec<String>> {
        let modules: Vec<String> = self.package_owner_modules(package)?.to_vec();
        let mut names = Vec::new();
        for module in modules {
            let dir_key = format!("/{module}/{package}");
            if let Some(dir_row) = self.find(&dir_key)? {
                let directory = self.read(&dir_row)?;
                if !directory.len().is_multiple_of(4) || directory.len() / 4 > self.slots {
                    return Err(malformed());
                }
                for offset in directory.chunks_exact(4) {
                    let entry = self.row(word(offset, 0)? as usize)?;
                    if entry[4] != 0 && self.string(entry[4])? == "class" {
                        names.push(self.string(entry[3])?.to_owned());
                    }
                }
            }
        }
        Ok(names)
    }

    fn read(&mut self, row: &[usize; 8]) -> Result<Vec<u8>> {
        if row[6] != 0 || row[7] > 64 << 20 {
            return Err(invalid(
                "unsupported: compressed or oversized JDK image entry",
            ));
        }
        let offset = row[5]
            .checked_add(28 + self.index.len())
            .ok_or_else(malformed)?;
        self.file.seek(SeekFrom::Start(offset as u64))?;
        let mut data = vec![0; row[7]];
        self.file.read_exact(&mut data)?;
        Ok(data)
    }

    fn string(&self, offset: usize) -> Result<&str> {
        let from = self.strings.checked_add(offset).ok_or_else(malformed)?;
        let bytes = self.index.get(from..).ok_or_else(malformed)?;
        let len = bytes.iter().position(|&b| b == 0).ok_or_else(malformed)?;
        str::from_utf8(&bytes[..len]).map_err(invalid)
    }

    fn hash(&self, key: &str, seed: u32) -> usize {
        let value = key
            .bytes()
            .fold(seed, |v, b| v.wrapping_mul(0x0100_0193) ^ u32::from(b));
        (value & 0x7fff_ffff) as usize % self.slots
    }

    fn find(&self, key: &str) -> Result<Option<[usize; 8]>> {
        let redirect = word(&self.index, 4 * self.hash(key, 0x0100_0193))?;
        let slot = match redirect {
            0 => return Ok(None),
            // A negative redirect encodes the slot as -(slot + 1).
            0x8000_0000.. => (!redirect) as usize,
            seed => self.hash(key, seed),
        };
        if slot >= self.slots {
            return Err(malformed());
        }
        let offset = word(&self.index, 4 * (self.slots + slot))? as usize;
        let row = self.row(offset)?;

        // The root directories store the entire path, including its slash,
        // in the base-name field. Other resources store separate components.
        if row[1] == 0 && row[2] == 0 && row[4] == 0 {
            return Ok((key == self.string(row[3])?).then_some(row));
        }
        // Keys absent from the image may hash to an occupied slot.
        let mut rest = key;
        for (field, prefix) in row[1..=4].iter().zip(["/", "/", "/", "."]) {
            if *field != 0 {
                let Some(part) = rest.strip_prefix(prefix) else {
                    return Ok(None);
                };
                let Some(tail) = part.strip_prefix(self.string(*field)?) else {
                    return Ok(None);
                };
                rest = tail;
            }
        }
        Ok(rest.is_empty().then_some(row))
    }

    fn row(&self, offset: usize) -> Result<[usize; 8]> {
        let mut attrs = self
            .index
            .get(self.slots * 8 + offset..self.strings)
            .ok_or_else(malformed)?;
        let mut row = [0; 8];
        // The upper five bits select an attribute. The low three encode the
        // length minus one. Values are big-endian regardless of host order.
        while let Some(&tag) = attrs.split_off_first() {
            let kind = usize::from(tag >> 3);
            if kind == 0 {
                break;
            }
            let bytes = attrs
                .split_off(..=usize::from(tag & 7))
                .ok_or_else(malformed)?;
            *row.get_mut(kind).ok_or_else(malformed)? =
                bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b));
        }
        Ok(row)
    }
}

fn word(bytes: &[u8], offset: usize) -> Result<u32> {
    let bytes = bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk)
        .ok_or_else(malformed)?;
    Ok(u32::from_ne_bytes(*bytes))
}

fn malformed() -> io::Error {
    invalid("invalid JDK image index")
}
