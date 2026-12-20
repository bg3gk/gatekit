//! Use the same names, limits and digest for archives and installed folders.
use super::*;
use crate::{checked, resolve, validate_private_handle};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::windows::fs::OpenOptionsExt,
};
use windows_sys::Win32::{
    Globalization::CompareStringOrdinal,
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
};
use zip::{ZipArchive, read::HasZipMetadata};

const MAX_ENTRIES: usize = 16_384;
const MAX_DATA: u64 = 2 << 30;
const MAX_NAMES: usize = 4 << 20;
const MAX_DIRECTORY: u64 = 16 << 20;

pub use gatekit_packages::path::{component, relative};

pub fn directory(path: &Path) -> io::Result<File> {
    // An atomic rename opens the destination directory for write. Prevent
    // removal of this directory while allowing publication of its children.
    let handle = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if !handle.metadata()?.is_dir() || !checked(path)?.is_dir() {
        return Err(invalid(format!(
            "Expected package directory: {}",
            path.display()
        )));
    }
    Ok(handle)
}

pub fn regular(path: &Path) -> io::Result<File> {
    let handle = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    validate_private_handle(&handle, path)?;
    Ok(handle)
}

// CompareStringOrdinal uses Windows' uppercase table. Reject ambiguous names
// even on directories configured to allow case-sensitive lookups.
struct WindowsName(Vec<u16>);
impl Ord for WindowsName {
    fn cmp(&self, other: &Self) -> Ordering {
        // Both slices are nonempty, bounded and live for this synchronous call.
        let order = unsafe {
            CompareStringOrdinal(
                self.0.as_ptr(),
                self.0.len() as i32,
                other.0.as_ptr(),
                other.0.len() as i32,
                1,
            )
        };
        order.cmp(&2)
    }
}
impl PartialOrd for WindowsName {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for WindowsName {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for WindowsName {}

#[derive(Default)]
pub struct Layout {
    directories: BTreeSet<String>,
    files: BTreeMap<String, (usize, u64)>,
    keys: BTreeSet<WindowsName>,
    total: u64,
    name_bytes: usize,
}

impl Layout {
    pub fn add(&mut self, name: &str, file: Option<(usize, u64)>) -> io::Result<()> {
        relative(name)?;
        if let Some((parent, _)) = name.rsplit_once('/')
            && !self.directories.contains(parent)
        {
            self.add(parent, None)?;
        }
        if file.is_none() && self.directories.contains(name) {
            // A ZIP writer may emit an explicit directory after its children.
            return Ok(());
        }
        self.name_bytes += name.len();
        if self.keys.len() >= MAX_ENTRIES || self.name_bytes > MAX_NAMES {
            return Err(invalid("Package file or path inventory exceeds its limit"));
        }
        if !self.keys.insert(WindowsName(name.encode_utf16().collect())) {
            return Err(invalid(format!(
                "Duplicate or conflicting Windows path: {name}"
            )));
        }
        if let Some((index, size)) = file {
            if size > MAX_DATA - self.total {
                return Err(invalid("Package exceeds 2 GiB"));
            }
            self.total += size;
            self.files.insert(name.to_owned(), (index, size));
        } else {
            self.directories.insert(name.to_owned());
        }
        Ok(())
    }
}

enum Storage {
    Folder(Vec<File>),
    Zip(ZipArchive<File>),
}

pub struct Source {
    pub root: PathBuf,
    pub folder_name: String,
    layout: Layout,
    storage: Storage,
}

impl Source {
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = resolve(path)?;
        if path.is_dir() {
            return Self::folder(&path);
        }
        let mut file = regular(&path)?;
        let (count, start) = zip_directory(&mut file)?;
        let mut zip = ZipArchive::new(regular(&path)?)?;
        // zip 4.x indexes by decoded name, silently combining exact duplicates.
        if zip.len() != count || zip.central_directory_start() != start || zip.offset() != 0 {
            return Err(invalid(
                "Duplicate, overlapping or inconsistent ZIP records",
            ));
        }
        let mut layout = Layout::default();
        let mut extents = Vec::with_capacity(count);
        let mut folder_name = String::new();
        for index in 0..count {
            let entry = zip.by_index_raw(index)?;
            let name = entry.name();
            if name.as_bytes() != entry.name_raw()
                || entry.encrypted()
                || entry.enclosed_name().is_none()
                || entry.is_symlink()
                || entry.get_metadata().external_attributes & 0x400 != 0
                || entry
                    .unix_mode()
                    .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000 | 0o040000))
            {
                return Err(invalid("Invalid, encrypted or linked package member"));
            }
            let end = entry
                .data_start()
                .checked_add(entry.compressed_size())
                .filter(|end| *end <= start)
                .ok_or_else(|| invalid("Invalid ZIP member extent"))?;
            extents.push((entry.header_start(), end));
            // Some extraction tools use local names while others use the
            // directory. A preview must not endorse two different layouts.
            file.seek(SeekFrom::Start(entry.header_start()))?;
            let mut local = [0; 30];
            file.read_exact(&mut local)?;
            if !local.starts_with(b"PK\x03\x04")
                || local[6] & 1 != 0
                || u16::from_le_bytes([local[26], local[27]]) as usize != name.len()
                || name.len() > 4352
            {
                return Err(invalid("Inconsistent ZIP local header"));
            }
            let mut local_name = vec![0; name.len()];
            file.read_exact(&mut local_name)?;
            if local_name != name.as_bytes() {
                return Err(invalid("Inconsistent ZIP local filename"));
            }
            let (folder, tail) = name
                .split_once('/')
                .ok_or_else(|| invalid("ZIP needs one package folder"))?;
            if folder_name.is_empty() {
                component(folder)?;
                folder_name = folder.to_owned();
            }
            if folder != folder_name {
                return Err(invalid("ZIP contains more than one package root"));
            }
            if entry.is_dir() {
                if entry.size() != 0 {
                    return Err(invalid("ZIP directory contains data"));
                }
                if !tail.is_empty() {
                    layout.add(
                        tail.strip_suffix('/')
                            .ok_or_else(|| invalid("Invalid ZIP directory"))?,
                        None,
                    )?;
                }
            } else {
                layout.add(tail, Some((index, entry.size())))?;
            }
        }
        extents.sort_unstable();
        if extents.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(invalid("Overlapping ZIP members"));
        }
        Ok(Self {
            root: path,
            folder_name,
            layout,
            storage: Storage::Zip(zip),
        })
    }

    pub fn folder(path: &Path) -> io::Result<Self> {
        let root = resolve(path)?;
        let folder_name = root
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("Expected a named package directory"))?
            .to_owned();
        component(&folder_name)?;
        let mut layout = Layout::default();
        let mut handles = vec![directory(&root)?];
        let mut pending = vec![String::new()];
        while let Some(parent) = pending.pop() {
            for child in fs::read_dir(root.join(&parent))? {
                let child = child?;
                let leaf = child
                    .file_name()
                    .into_string()
                    .map_err(|_| invalid("Non-Unicode package filename"))?;
                let name = if parent.is_empty() {
                    leaf
                } else {
                    format!("{parent}/{leaf}")
                };
                let path = child.path();
                if checked(&path)?.is_dir() {
                    handles.push(directory(&path)?);
                    layout.add(&name, None)?;
                    pending.push(name);
                } else {
                    let handle = regular(&path)?;
                    layout.add(&name, Some((handles.len(), handle.metadata()?.len())))?;
                    handles.push(handle);
                }
            }
        }
        Ok(Self {
            root,
            folder_name,
            layout,
            storage: Storage::Folder(handles),
        })
    }

    pub fn is_archive(&self) -> bool {
        matches!(self.storage, Storage::Zip(_))
    }
    pub fn is_dir(&self, name: &str) -> bool {
        self.layout.directories.contains(name)
    }
    pub fn files(&self) -> impl Iterator<Item = &String> {
        self.layout.files.keys()
    }
    pub fn size(&self, name: &str) -> io::Result<u64> {
        self.layout
            .files
            .get(name)
            .map(|(_, size)| *size)
            .ok_or_else(|| invalid(format!("Missing package file: {name}")))
    }

    pub fn copy(&mut self, name: &str, out: &mut impl Write) -> io::Result<()> {
        let (index, size) = self
            .layout
            .files
            .get(name)
            .copied()
            .ok_or_else(|| invalid("Unknown package member"))?;
        let count = match &mut self.storage {
            Storage::Folder(files) => {
                files[index].rewind()?;
                io::copy(&mut (&mut files[index]).take(size + 1), out)?
            }
            Storage::Zip(zip) => io::copy(&mut zip.by_index(index)?.take(size + 1), out)?,
        };
        if count != size {
            return Err(invalid(format!("Unexpected package file length: {name}")));
        }
        Ok(())
    }

    pub fn bytes(&mut self, name: &str, max: u64) -> io::Result<Vec<u8>> {
        if self.size(name)? > max {
            return Err(invalid(format!("{name} exceeds {max} bytes")));
        }
        let mut bytes = Vec::new();
        self.copy(name, &mut bytes)?;
        Ok(bytes)
    }

    pub fn inventory(&mut self) -> io::Result<Inventory> {
        let mut files = BTreeMap::new();
        for name in self.layout.files.keys().cloned().collect::<Vec<_>>() {
            let mut hash = Sha256::new();
            self.copy(&name, &mut hash)?;
            files.insert(name, format!("{:x}", hash.finalize()));
        }
        Ok(Inventory {
            directories: self.layout.directories.clone(),
            files,
        })
    }
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub directories: BTreeSet<String>,
    pub files: BTreeMap<String, String>,
}

impl Inventory {
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"GateKit/package/v1\0");
        for dir in &self.directories {
            hash.update(dir.as_bytes());
            hash.update(b"/\0");
        }
        for (name, digest) in &self.files {
            hash.update(name.as_bytes());
            hash.update([0]);
            hash.update(digest.as_bytes());
        }
        format!("{:x}", hash.finalize())
    }
}

// Bound the central directory *before* the ZIP library allocates an index.
// Only single-volume archives fitting the classic ZIP limits are accepted.
fn zip_directory(file: &mut File) -> io::Result<(usize, u64)> {
    let len = file.metadata()?.len();
    if !(22..=MAX_DATA + MAX_DIRECTORY).contains(&len) {
        return Err(invalid("Package ZIP size outside limits"));
    }
    let mut tail = vec![0; len.min(65535 + 22) as usize];
    file.seek(SeekFrom::End(-(tail.len() as i64)))?;
    file.read_exact(&mut tail)?;
    file.rewind()?;
    for index in (0..=tail.len() - 22).rev() {
        let end = &tail[index..];
        let word = |i| u16::from_le_bytes([end[i], end[i + 1]]) as usize;
        if !end.starts_with(b"PK\x05\x06") || word(20) + 22 != end.len() {
            continue;
        }
        let size = u32::from_le_bytes(end[12..16].try_into().unwrap()) as u64;
        let offset = u32::from_le_bytes(end[16..20].try_into().unwrap()) as u64;
        if word(4) != 0
            || word(6) != 0
            || word(8) != word(10)
            || !(1..=MAX_ENTRIES + 1).contains(&word(10))
            || size > MAX_DIRECTORY
            || offset + size + end.len() as u64 != len
        {
            return Err(invalid("Invalid or oversized ZIP directory"));
        }
        return Ok((word(10), offset));
    }
    Err(invalid("Missing ZIP directory"))
}
