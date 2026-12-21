//! Use the same names, limits and digest for archives and installed folders.
use super::*;
use crate::{checked, resolve, validate_private_handle};
use gatekit_packages::projection::Archive;
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fs::{self, File},
    io::{Read, Seek, Write},
    os::windows::fs::OpenOptionsExt,
};
use windows_sys::Win32::{
    Globalization::CompareStringOrdinal,
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
};

const MAX_ENTRIES: usize = 1 << 20;

const MAX_NAMES: usize = 128 << 20;
use gatekit_packages::projection::MAX_OUTPUT;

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
            if size > MAX_OUTPUT - self.total {
                return Err(invalid("Package exceeds its byte budget"));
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
    Gkm(Archive),
    Project(Vec<ProjectFile>),
}

/// Static inputs in delivery order. Hold the same handles used for hashing.
pub enum ProjectFile {
    Pinned(File),
    Generated(Vec<u8>),
}

pub struct Source {
    pub root: PathBuf,
    pub folder_name: String,
    layout: Layout,
    storage: Storage,
}

impl Source {
    pub fn project(root: &Path, layout: Layout, files: Vec<ProjectFile>) -> io::Result<Self> {
        if layout.files.len() != files.len()
            || layout.files.values().any(|(i, _)| *i >= files.len())
        {
            return Err(invalid("Incomplete project file inventory"));
        }
        Ok(Self {
            root: root.to_owned(),
            folder_name: String::new(),
            layout,
            storage: Storage::Project(files),
        })
    }

    pub fn pinned(&self, name: &str) -> io::Result<File> {
        if let Storage::Folder(files) = &self.storage
            && let Some(&(i, _)) = self.layout.files.get(name)
        {
            return files[i].try_clone();
        }
        Err(invalid("Expected a pinned project file"))
    }
    pub fn open(path: &Path) -> io::Result<Self> {
        let path = resolve(path)?;
        if path.is_dir() {
            return Self::folder(&path);
        }
        let _pin = regular(&path)?;
        let archive = Archive::open(&path, MAX_OUTPUT)?;
        let mut layout = Layout::default();
        for (index, (name, size)) in archive.members().enumerate() {
            if name != "index.lspk" {
                layout.add(name, Some((index, size)))?;
            }
        }
        let manifest = super::validate::manifest(&archive.read("manifest.toml", 64 << 10)?)?;
        let folder_name =
            gatekit_sdk::package_name(&manifest.id).ok_or_else(|| invalid("Invalid ID"))?;
        let index =
            gatekit_packages::resources::Index::decode(&archive.read("index.cbor", 64 << 20)?)?;
        archive.verify_projection(&super::pack::paths(&index))?;
        Ok(Self {
            root: path,
            folder_name,
            layout,
            storage: Storage::Gkm(archive),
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
        matches!(self.storage, Storage::Gkm(_))
    }
    pub(super) fn is_folder(&self) -> bool {
        matches!(self.storage, Storage::Folder(_))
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
            Storage::Project(files) => match &mut files[index] {
                ProjectFile::Pinned(file) => {
                    file.rewind()?;
                    io::copy(&mut file.take(size + 1), out)?
                }
                ProjectFile::Generated(bytes) => {
                    out.write_all(bytes)?;
                    bytes.len() as u64
                }
            },
            Storage::Folder(files) => {
                files[index].rewind()?;
                io::copy(&mut (&mut files[index]).take(size + 1), out)?
            }
            Storage::Gkm(archive) => {
                archive.copy_to(name, size, out)?;
                size
            }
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
        if let Storage::Gkm(archive) = &self.storage {
            for (name, digest) in archive.digests() {
                if self.layout.files.contains_key(name) {
                    let hash = sha2::digest::Output::<Sha256>::from(*digest);
                    files.insert(name.to_owned(), format!("{hash:x}"));
                }
            }
        } else {
            for name in self.layout.files.keys().cloned().collect::<Vec<_>>() {
                let mut hash = Sha256::new();
                self.copy(&name, &mut hash)?;
                files.insert(name, format!("{:x}", hash.finalize()));
            }
        }
        Ok(Inventory {
            directories: self.layout.directories.clone(),
            files,
        })
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub directories: BTreeSet<String>,
    pub files: BTreeMap<String, String>,
}

impl Inventory {
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"GateKit/package\0");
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
