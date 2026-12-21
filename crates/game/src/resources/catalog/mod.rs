//! A retained directory generation. Member numbers are scoped to its lifetime.
//! The last physical candidate is a queue fact, not proof of engine consumption.
use super::{Index, stats::Input};
use crate::fail;
use gatekit_packages::archive::{Directory, MAX};
use gatekit_session::packages::source;
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

mod keys;
mod query;
pub use query::Query;

#[cfg(test)]
mod tests;

enum Data {
    Pak(Directory),
    Loose(Vec<(String, std::sync::Mutex<File>, u64)>),
}

struct Source {
    provider: String,
    path: PathBuf,
    data: Data,
}
impl Source {
    fn len(&self) -> usize {
        match &self.data {
            Data::Pak(d) => d.len(),
            Data::Loose(d) => d.len(),
        }
    }
    fn member(&self, i: usize) -> (&str, Option<u64>) {
        match &self.data {
            Data::Pak(d) => d.member(i).unwrap(),
            Data::Loose(d) => (&d[i].0, Some(d[i].2)),
        }
    }
    fn range(&self, i: usize, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        match &self.data {
            Data::Pak(d) => d.range(i, offset, length),
            Data::Loose(d) => {
                let (_, f, len) = &d[i];
                if length > 64 << 20
                    || offset
                        .checked_add(length as u64)
                        .is_none_or(|end| end > *len)
                {
                    return Err(fail("Invalid loose range"));
                }
                let mut file = f.lock().map_err(|_| fail("Interrupted loose read"))?;
                file.seek(SeekFrom::Start(offset))?;
                let mut result = vec![0; length];
                file.read_exact(&mut result)?;
                Ok(result)
            }
        }
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Row {
    source: u32,
    member: u32,
}

#[derive(Default)]
pub struct Catalog {
    sources: Vec<Source>,
    rows: Vec<Row>,
    indexes: Vec<Index>,
    generation: String,
    stock: usize,
}

/// A reference borrows the generation retaining all backing files.
#[derive(Clone, Copy)]
pub struct Member<'a> {
    cat: &'a Catalog,
    row: Row,
}
impl<'a> Member<'a> {
    fn source(self) -> &'a Source {
        &self.cat.sources[self.row.source as usize]
    }
    fn data(self) -> (&'a str, Option<u64>) {
        self.source().member(self.row.member as usize)
    }
    pub fn path(self) -> &'a str {
        self.data().0
    }
    pub fn size(self) -> Option<u64> {
        self.data().1
    }
    pub fn provider(self) -> &'a str {
        &self.source().provider
    }
    pub(super) fn archive_priority(self) -> Option<u8> {
        match &self.source().data {
            Data::Pak(d) => Some(d.priority()),
            Data::Loose(_) => None,
        }
    }
    pub(super) fn stored(self) -> Option<(&'a Path, std::ops::Range<u64>)> {
        let Data::Pak(dir) = &self.source().data else {
            return None;
        };
        Some((
            &self.source().path,
            dir.stored_range(self.row.member as usize)?,
        ))
    }
    pub fn part(self) -> Option<u32> {
        match &self.source().data {
            Data::Pak(d) => d.part(self.row.member as usize),
            Data::Loose(_) => None,
        }
    }
    pub fn range(self, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        self.source()
            .range(self.row.member as usize, offset, length)
    }
    fn describe(self) -> Value {
        json!({"source":self.row.source,"member":self.row.member,"part":self.part(),"provider":self.provider(),"path":self.path(),"length":self.size(),"operation":if self.size().is_some(){"supply"}else{"delete"}})
    }
}

fn compare(a: &str, b: &str) -> Ordering {
    a.as_bytes()
        .iter()
        .map(u8::to_ascii_lowercase)
        .cmp(b.as_bytes().iter().map(u8::to_ascii_lowercase))
}

// Avoid comparing long common path prefixes during sorting. This value is
// local to a generation. Exact comparison always breaks hash ties.
fn bucket(path: &str) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut state = DefaultHasher::new();
    let mut buffer = [0u8; 256];
    for block in path.as_bytes().chunks(buffer.len()) {
        let bytes = &mut buffer[..block.len()];
        bytes.copy_from_slice(block);
        bytes.make_ascii_lowercase();
        state.write(bytes);
    }
    state.finish()
}

fn extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn stock(data: &Path) -> io::Result<Vec<PathBuf>> {
    use gatekit_session::media::{ARCHIVES, locales, patch};
    let mut paths = Vec::new();
    for name in ARCHIVES.lines().map(String::from).chain(locales()) {
        let path = data.join(name);
        // Continuations are resolved and pinned by the primary directory.
        if path.file_stem().and_then(|n| n.to_str()).is_some_and(|s| {
            s.rsplit_once('_')
                .is_some_and(|(_, suffix)| suffix.parse::<u32>().is_ok())
        }) {
            continue;
        }
        if path.try_exists()? {
            paths.push(path);
        }
    }
    let _guard = gatekit_session::hold_route(data)?;
    for entry in fs::read_dir(data)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(patch) {
            paths.push(entry.path())
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn loose(root: &Path, include: impl Fn(&str) -> bool) -> io::Result<Data> {
    let mut pending = vec![root.to_owned()];
    let mut rows = Vec::new();
    while let Some(dir) = pending.pop() {
        let _held = gatekit_session::hold_route(&dir)?;
        for e in fs::read_dir(&dir)? {
            let path = e?.path();
            if crate::checked(&path)?.is_dir() {
                pending.push(path);
                continue;
            }
            let name = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .to_str()
                .ok_or_else(|| fail("Invalid loose path"))?
                .replace('\\', "/");
            if !include(&name) {
                continue;
            }
            let file = source::regular(&path)?;
            let len = file.metadata()?.len();
            rows.push((name, std::sync::Mutex::new(file), len));
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Data::Loose(rows))
}

impl Catalog {
    fn archive(&mut self, provider: &str, path: &Path) -> io::Result<()> {
        let _guard =
            gatekit_session::hold_route(path.parent().ok_or_else(|| fail("Missing parent"))?)?;
        let directory = Directory::open(path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        self.sources.push(Source {
            provider: provider.into(),
            path: path.into(),
            data: Data::Pak(directory),
        });
        Ok(())
    }

    /// Caller supplies selected, verified mod inputs in resolved content order.
    pub fn open(data: Option<&Path>, inputs: &[Input], indexes: Vec<Index>) -> io::Result<Self> {
        let mut catalog = Self::load(data, inputs, &indexes, |_| true)?;
        catalog.indexes = indexes;
        Ok(catalog)
    }

    pub(super) fn load(
        data: Option<&Path>,
        inputs: &[Input],
        indexes: &[Index],
        include: impl Fn(&str) -> bool + Copy,
    ) -> io::Result<Self> {
        let mut cat = Self {
            generation: crate::profile::unique()?,
            ..Default::default()
        };
        if let Some(data) = data {
            let modules = super::stats::stock(data)?;
            for path in stock(data)? {
                cat.archive(gatekit_packages::stats::OWNER, &path)?;
            }
            cat.sources.sort_by_cached_key(|s| {
                let priority = match &s.data {
                    Data::Pak(d) => d.priority(),
                    _ => 0,
                };
                (
                    priority,
                    modules.iter().position(|input| input.path == s.path),
                )
            });
            cat.stock = cat.sources.len();
        }
        for input in inputs {
            let path = &input.path;
            let provider = &input.provider;
            let index = indexes.iter().find(|i| i.package == *provider);
            if crate::checked(path)?.is_dir() {
                if path.join("content.pak").try_exists()? {
                    cat.archive(provider, &path.join("content.pak"))?;
                }
                let data = path.join("Data");
                let root = if data.try_exists()? {
                    Some(data)
                } else if path.join("manifest.toml").try_exists()? {
                    None
                } else {
                    Some(path.clone())
                };
                cat.sources.push(Source {
                    provider: provider.clone(),
                    path: root.clone().unwrap_or_else(|| path.clone()),
                    data: match root {
                        Some(root) => loose(&root, include)?,
                        None => Data::Loose(vec![]),
                    },
                });
            } else if !extension(path, "gkm")
                || index
                    .is_some_and(|i| i.files.iter().any(|f| f.path.is_some() || f.role == "pak"))
            {
                cat.archive(provider, path)?;
            } else {
                cat.sources.push(Source {
                    provider: provider.clone(),
                    path: path.clone(),
                    data: Data::Loose(vec![]),
                });
            }
        }
        // The retail inventory is large and unfiltered. A direct projection
        // only indexes matching paths among user inputs.
        let mut slots = Vec::with_capacity(if data.is_some() {
            cat.sources.iter().map(Source::len).sum()
        } else {
            0
        });
        for (i, source) in cat.sources.iter().enumerate() {
            slots.extend(
                (0..source.len())
                    .filter(|&j| include(source.member(j).0))
                    .map(|j| {
                        (
                            bucket(source.member(j).0),
                            Row {
                                source: i as u32,
                                member: j as u32,
                            },
                        )
                    }),
            );
        }
        slots.sort_unstable_by(|(ha, a), (hb, b)| {
            ha.cmp(hb)
                .then_with(|| compare(cat.get(*a).path(), cat.get(*b).path()))
                .then_with(|| a.cmp(b))
        });
        cat.rows = slots.iter().map(|s| s.1).collect();
        Ok(cat)
    }
    fn get(&self, row: Row) -> Member<'_> {
        Member { cat: self, row }
    }
    fn matches(&self, path: &str) -> &[Row] {
        let slot = bucket(path);
        let start = self.rows.partition_point(|r| {
            let name = self.get(*r).path();
            bucket(name)
                .cmp(&slot)
                .then_with(|| compare(name, path))
                .is_lt()
        });
        let n =
            self.rows[start..].partition_point(|r| self.get(*r).path().eq_ignore_ascii_case(path));
        &self.rows[start..start + n]
    }
    pub fn lookup(&self, path: &str) -> impl Iterator<Item = Member<'_>> {
        self.matches(path).iter().map(|r| self.get(*r))
    }
    pub fn members(&self) -> impl ExactSizeIterator<Item = Member<'_>> {
        self.rows.iter().map(|r| self.get(*r))
    }
    pub(super) fn groups(&self) -> impl Iterator<Item = impl Iterator<Item = Member<'_>>> {
        self.rows
            .chunk_by(|a, b| {
                self.get(*a)
                    .path()
                    .eq_ignore_ascii_case(self.get(*b).path())
            })
            .filter(|rows| rows.len() > 1)
            .map(|rows| self.providers(rows))
    }

    fn providers<'a>(&'a self, rows: &'a [Row]) -> impl Iterator<Item = Member<'a>> {
        rows.iter()
            .filter(|r| r.source as usize >= self.stock)
            .map(|r| self.get(*r))
    }
}

pub fn inspect(root: &Path, query: &Query) -> io::Result<Value> {
    let lib = super::library(root)?;
    let active = lib.catalog()?.packages;
    let inputs = crate::content::stats_inputs(root, &active)?;
    let indexes = active.iter().map(super::index).collect::<io::Result<_>>()?;
    Catalog::open(
        Some(&crate::profile::verify(root)?.join("Data")),
        &inputs,
        indexes,
    )?
    .query(query)
}
