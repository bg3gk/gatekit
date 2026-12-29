//! One pinned generation for character choices, visual resources and their files.
//! A mod may supply just a choice or replace only the mesh of an older resource.
use gatekit_packages::{archive::Directory, changes::valid_uuid, lsf};
use gatekit_session::{digest, hold_route, resolve};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Path, PathBuf},
};

mod records;
#[cfg(test)]
mod tests;

pub type A = BTreeMap<String, String>;
pub type Root = (A, BTreeMap<String, Vec<String>>);

pub struct Item {
    pub a: A,
    pub rows: Vec<(String, A)>,
    pub pack: usize,
    pub bank: String,
}

pub struct Pack {
    pub name: String,
    pub hash: Option<String>,
    path: PathBuf,
    dir: Directory,
    pub(super) identity: [u8; 32],
}

impl Pack {
    pub(super) fn open(path: &Path, custom: bool) -> io::Result<Self> {
        Self::open_with(path, custom, digest)
    }
    pub(super) fn open_with(
        path: &Path,
        custom: bool,
        mut hash_part: impl FnMut(&Path) -> io::Result<String>,
    ) -> io::Result<Self> {
        let path = resolve(path)?;
        let _held = hold_route(
            path.parent()
                .ok_or_else(|| io::Error::other("Expected archive path"))?,
        )?;
        let dir = Directory::open(&path)?;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let mut key = Sha256::new();
        key.update(path.as_os_str().as_encoded_bytes());
        // The installation is verified and immutable for this job. Check *all*
        // parts of mutable inputs by content, independent of module versions.
        let mut hash = None;
        let last = (0..dir.len())
            .filter_map(|i| dir.part(i))
            .max()
            .unwrap_or(0);
        for i in 0..=last {
            let part = if i == 0 {
                path.clone()
            } else {
                let mut stem = path.file_stem().unwrap().to_owned();
                stem.push(format!("_{i}.pak"));
                path.with_file_name(stem)
            };
            if custom {
                let sha = hash_part(&part)?;
                key.update(&sha);
                if i == 0 {
                    hash = Some(sha);
                }
            } else {
                use std::os::windows::fs::MetadataExt;
                let m = fs::metadata(part)?;
                key.update(m.len().to_le_bytes());
                key.update(m.last_write_time().to_le_bytes());
            }
        }
        Ok(Self {
            name,
            hash,
            path,
            dir,
            identity: key.finalize().into(),
        })
    }
}

#[derive(Default)]
pub struct Catalog {
    pub packs: Vec<Pack>,
    pub modules: Vec<Value>,
    pub items: HashMap<String, Item>,
    pub choices: HashMap<String, A>,
    pub roots: HashMap<String, Root>,
    pub settings: HashMap<String, (String, String, String)>,
    pub skipped: Vec<String>,
    files: HashMap<String, (usize, usize)>,
    tiles: BTreeMap<String, Vec<String>>,
    appearances: HashMap<String, Value>,
    visuals: HashMap<String, Value>,
    templates: HashMap<String, Value>,
    revision: String,
    data: PathBuf,
    pub(super) stock: usize,
}

fn key(s: &str) -> String {
    s.replace('\\', "/").to_ascii_lowercase()
}

impl Catalog {
    pub(super) fn stock_paths(data: &Path) -> io::Result<Vec<PathBuf>> {
        let mut stock = Vec::new();
        for name in [
            "Assets",
            "Effects",
            "Engine",
            "Game",
            "Gustav_Textures",
            "Materials",
            "Models",
            "Textures",
            "VirtualTextures",
        ] {
            let path = data.join(format!("{name}.pak"));
            if path.try_exists()? {
                stock.push(path);
            }
        }
        for input in crate::resources::stats::stock(data)? {
            stock.push(input.path);
        }
        Ok(stock)
    }

    /// Pass a verified installation's Data directory and **enabled** PAKs
    /// in Manager content order. Drop this view before replacing a pinned PAK.
    pub fn open(data: &Path, mods: &[PathBuf]) -> io::Result<Self> {
        Self::with_packs(
            data,
            mods.iter()
                .map(|p| Pack::open(p, true))
                .collect::<io::Result<Vec<_>>>()?,
        )
    }
    pub(super) fn open_stock(data: &Path) -> io::Result<Vec<Pack>> {
        let _route = hold_route(data)?;
        let mut stock = Self::stock_paths(data)?
            .iter()
            .map(|p| Pack::open(p, false))
            .collect::<io::Result<Vec<_>>>()?;
        stock.sort_by_key(|pak| pak.dir.priority());
        Ok(stock)
    }
    pub(super) fn with_packs(data: &Path, mods: Vec<Pack>) -> io::Result<Self> {
        let data = resolve(data)?;
        let mut stock = Self::open_stock(&data)?;
        let mut c = Self {
            data,
            stock: stock.len(),
            ..Self::default()
        };
        stock.extend(mods);
        c.install(stock)?;
        Ok(c)
    }

    /// New contributions at the end can be decoded in isolation unless
    /// they mask an existing bank. Replacement must also retract removed IDs.
    pub fn refresh(&mut self, mods: &[PathBuf]) -> io::Result<()> {
        let paths = mods
            .iter()
            .map(|p| resolve(p))
            .collect::<io::Result<Vec<_>>>()?;
        let old = &self.packs[self.stock..];
        if paths.len() >= old.len() && old.iter().zip(&paths).all(|(p, path)| p.path == *path) {
            let extra = paths[old.len()..]
                .iter()
                .map(|p| Pack::open(p, true))
                .collect::<io::Result<Vec<_>>>()?;
            if extra.is_empty() {
                return Ok(());
            }
            let replaces_bank = extra.iter().any(|pak| {
                (0..pak.dir.len()).any(|i| {
                    let (member, size) = pak.dir.member(i).unwrap();
                    let path = key(member);
                    (size.is_none() || path.ends_with(".lsx") || path.ends_with(".lsf"))
                        && self.files.contains_key(&path)
                })
            });
            if !replaces_bank {
                let mut next = Self::default();
                next.install(extra)?;
                let base = self.packs.len();
                for item in next.items.values_mut() {
                    item.pack += base;
                }
                for (k, (p, i)) in next.files {
                    self.files.insert(k, (p + base, i));
                }
                for k in next.items.keys() {
                    self.visuals.remove(k);
                }
                for k in next.roots.keys() {
                    self.templates.remove(k);
                }
                self.items.extend(next.items);
                self.roots.extend(next.roots);
                self.modules.extend(next.modules);
                self.settings.extend(next.settings);
                self.choices.extend(next.choices);
                self.appearances.extend(next.appearances);
                self.templates.extend(next.templates);
                self.visuals.extend(next.visuals);
                self.skipped.extend(next.skipped);
                self.packs.extend(next.packs);
                self.identify();
                self.index_tiles();
                return Ok(());
            }
        }
        *self = Self::open(&self.data, mods)?;
        Ok(())
    }

    fn identify(&mut self) {
        let mut h = Sha256::new();
        for p in &self.packs {
            h.update(p.identity);
        }
        self.revision = format!("{:x}", h.finalize());
    }
    fn install(&mut self, packs: Vec<Pack>) -> io::Result<()> {
        self.packs = packs;
        self.identify();
        let mut banks = Vec::new();
        for (p, pak) in self.packs.iter().enumerate() {
            for i in 0..pak.dir.len() {
                let (path, n) = pak.dir.member(i).unwrap();
                let k = key(path);
                if n.is_none() {
                    self.files.remove(&k);
                    continue;
                }
                if let Some(kind) = records::kind(&k, pak.hash.is_some()) {
                    banks.push((p, kind, i, k.clone()));
                }
                self.files.insert(k, (p, i));
            }
        }
        self.index_tiles();
        banks.sort_unstable();
        for (p, kind, i, k) in banks {
            if self.files.get(&k) != Some(&(p, i)) {
                continue;
            }
            let pak = &self.packs[p];
            let (path, n) = pak.dir.member(i).unwrap();
            let path = path.to_owned();
            match records::decode(pak, i, n.unwrap(), &k) {
                Ok(nodes) => self.index(kind, p, &path, nodes),
                Err(e) if pak.hash.is_none() => self.skipped.push(format!("{path}: {e}")),
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("{} {path}: {e}", pak.name),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn digest(&self) -> &str {
        &self.revision
    }
    /// Approximate payload bytes (decoded records, normalized path index).
    /// Excludes archive directories, spare map capacity, tree node overhead,
    /// allocator metadata, transient decode buffers and the rendered output.
    pub fn index_bytes(&self) -> (usize, usize) {
        fn attrs(a: &A) -> usize {
            a.iter()
                .map(|(k, v)| size_of::<(String, String)>() + k.len() + v.len())
                .sum()
        }
        fn document(v: &Value) -> usize {
            size_of::<Value>()
                + match v {
                    Value::String(s) => s.len(),
                    Value::Array(a) => a.iter().map(document).sum(),
                    Value::Object(m) => m
                        .iter()
                        .map(|(s, v)| size_of::<String>() + s.len() + document(v))
                        .sum(),
                    _ => 0,
                }
        }
        let mut rows = self.modules.iter().map(document).sum::<usize>();
        for (k, v) in self
            .templates
            .iter()
            .chain(&self.appearances)
            .chain(&self.visuals)
        {
            rows += size_of::<String>() + k.len() + document(v);
        }
        for (k, v) in &self.choices {
            rows += size_of::<(String, A)>() + k.len() + attrs(v);
        }
        for (k, v) in &self.items {
            rows += size_of::<(String, Item)>() + k.len() + attrs(&v.a) + v.bank.len();
            for (tag, a) in &v.rows {
                rows += size_of::<(String, A)>() + tag.len() + attrs(a);
            }
        }
        for (k, (a, shapes)) in &self.roots {
            rows += size_of::<(String, Root)>() + k.len() + attrs(a);
            for (id, visuals) in shapes {
                rows += size_of::<(String, Vec<String>)>() + id.len();
                rows += visuals
                    .iter()
                    .map(|v| size_of::<String>() + v.len())
                    .sum::<usize>();
            }
        }
        for (k, (a, b, c)) in &self.settings {
            rows += size_of::<[String; 4]>() + k.len() + a.len() + b.len() + c.len();
        }
        let paths = self.files.len() * size_of::<(String, usize, usize)>()
            + self.files.keys().map(String::len).sum::<usize>()
            + self
                .tiles
                .values()
                .flatten()
                .map(|p| size_of::<String>() + p.len())
                .sum::<usize>();
        (rows, paths)
    }
    pub fn cc(&self, id: &str) -> Option<&Value> {
        self.appearances.get(id)
    }
    pub fn obj(&self, id: &str) -> Option<&Value> {
        self.templates.get(id)
    }
    pub fn cv(&self, id: &str) -> Option<&Value> {
        self.visuals.get(id)
    }
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }
    fn index_tiles(&mut self) {
        self.tiles.clear();
        for path in self.files.keys() {
            if let Some((_, ext @ ("gtp" | "gts"))) = path.rsplit_once('.') {
                self.tiles.entry(ext.into()).or_default().push(path.clone());
            }
        }
        for entries in self.tiles.values_mut() {
            entries.sort_unstable();
        }
    }
    pub fn paths_with_extension(&self, extension: &str) -> impl Iterator<Item = &str> {
        self.tiles
            .get(extension)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }
    pub(super) fn member(&self, path: &str) -> io::Result<(&Pack, usize, u64)> {
        let &(p, i) = self.files.get(&key(path)).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("Missing resource {path}"))
        })?;
        let pak = self
            .packs
            .get(p)
            .ok_or_else(|| io::Error::other("Detached portrait archive"))?;
        Ok((pak, i, pak.dir.member(i).unwrap().1.unwrap()))
    }
    pub fn read_range(&self, path: &str, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let (pak, i, _) = self.member(path)?;
        pak.dir.range(i, offset, length)
    }
    pub fn read(&self, path: &str) -> io::Result<(&Pack, Vec<u8>)> {
        let (pak, i, n) = self.member(path)?;
        if n > 128 << 20 {
            return Err(io::Error::other("Resource exceeds portrait decode limit"));
        }
        let n = n as usize;
        let mut bytes = pak.dir.range(i, 0, n.min(64 << 20))?;
        if bytes.len() < n {
            bytes.extend(pak.dir.range(i, bytes.len() as u64, n - bytes.len())?);
        }
        Ok((pak, bytes))
    }
}
