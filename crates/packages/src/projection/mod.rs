//! Physical GKM layout. Validate the ZIP before reading declarations, then
//! verify the complete projection against those declarations before deployment.
use crate::{
    archive::{bytes, open_file, u32le},
    invalid,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::Mutex,
};

mod native;
pub use native::direct_override;
pub mod standalone;
mod zip;
use native::{PAK, TABLE, Table};
use zip::Entry;

/// Default expanded byte budget shared by package creation and inspection.
pub const MAX_OUTPUT: u64 = 64 << 30;

trait Source: Read + Seek {}
impl<T: Read + Seek> Source for T {}

fn add(a: u64, b: u64) -> io::Result<u64> {
    a.checked_add(b)
        .ok_or_else(|| invalid("Archive offset overflow"))
}
fn u16le(s: &[u8], i: usize) -> io::Result<u16> {
    Ok(u16::from_le_bytes(bytes(s, i)?))
}
fn u64le(s: &[u8], i: usize) -> io::Result<u64> {
    Ok(u64::from_le_bytes(bytes(s, i)?))
}
fn read_at<const N: usize>(file: &mut (impl Source + ?Sized), pos: u64) -> io::Result<[u8; N]> {
    file.seek(SeekFrom::Start(pos))?;
    let mut h = [0; N];
    file.read_exact(&mut h)?;
    Ok(h)
}

#[derive(Default, Clone)]
struct Names(BTreeSet<String>);
impl Names {
    fn insert(&mut self, name: &str) -> io::Result<()> {
        crate::path::relative(name)?;
        let key = name.to_uppercase();
        let prefix = format!("{key}/");
        if key
            .match_indices('/')
            .any(|(i, _)| self.0.contains(&key[..i]))
            || self
                .0
                .range(prefix.clone()..)
                .next()
                .is_some_and(|n| n.starts_with(&prefix))
            || !self.0.insert(key)
        {
            return Err(invalid(format!("Conflicting member path {name}")));
        }
        Ok(())
    }
}

pub enum Data<'a> {
    Bytes(&'a [u8]),
    File(&'a Path),
    /// An uncompressed member of a pinned source, in absolute file offsets.
    Range(&'a Path, std::ops::Range<u64>),
}

struct Segment {
    file: File,
    start: u64,
    length: u64,
    position: u64,
}

impl Read for Segment {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = Read::by_ref(&mut self.file)
            .take(self.length - self.position)
            .read(buf)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for Segment {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let pos = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        }
        .filter(|&pos| pos <= self.length)
        .ok_or_else(|| invalid("Seek outside native member"))?;
        self.file.seek(SeekFrom::Start(self.start + pos))?;
        self.position = pos;
        Ok(pos)
    }
}
pub struct Member<'a> {
    pub name: &'a str,
    pub data: Data<'a>,
    /// Full game path for a directly projected Store member.
    pub game_path: Option<&'a str>,
}
impl Data<'_> {
    fn source(&self) -> io::Result<Box<dyn Source + '_>> {
        match self {
            Self::Bytes(b) => Ok(Box::new(Cursor::new(*b))),
            Self::File(p) => Ok(Box::new(open_file(p)?)),
            Self::Range(path, range) => {
                let mut file = open_file(path)?;
                if range.start > range.end || range.end > file.metadata()?.len() {
                    return Err(invalid("Native member outside source file"));
                }
                file.seek(SeekFrom::Start(range.start))?;
                Ok(Box::new(Segment {
                    file,
                    start: range.start,
                    length: range.end - range.start,
                    position: 0,
                }))
            }
        }
    }
}

fn transfer(mut src: impl Read, mut out: impl Write, size: u64) -> io::Result<u32> {
    let mut crc = crc32fast::Hasher::new();
    let mut left = size;
    let mut buf = [0u8; 32768];
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        left = left
            .checked_sub(n as u64)
            .ok_or_else(|| invalid("Member longer than declared"))?;
        crc.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    if left != 0 {
        return Err(invalid("Truncated member"));
    }
    Ok(crc.finalize())
}

/// Write to a fresh staging destination. Each file is streamed twice and
/// checked for changes before the directory can be committed.
pub fn write(
    mut output: impl Write,
    members: &[Member<'_>],
    mut flags: u8,
    mut priority: u8,
) -> io::Result<()> {
    let native = members
        .iter()
        .any(|m| m.game_path.is_some() || m.name == PAK);
    let mut pos = if native { 40 } else { 0 };
    let explicit_priority = priority != 0;
    if !explicit_priority {
        priority = native::direct_priority(members);
    }
    let mut names = Names::default();
    names.insert(TABLE)?;
    let mut table = Table::default();
    let mut entries = Vec::new();
    for member in members {
        names.insert(member.name)?;
        let mut source = member.data.source()?;
        let len = source.seek(SeekFrom::End(0))?;
        source.rewind()?;
        let crc = transfer(&mut source, io::sink(), len)?;
        let entry = Entry::stored(member.name, pos, len, crc)?;
        if let Some(name) = member.game_path {
            table.direct(&entry, name)?;
            flags |= native::required_flags(name);
        }
        if member.name == PAK {
            let (inner_flags, inner_priority) =
                table.import(&mut *source, &entry, 0, MAX_OUTPUT)?;
            flags |= inner_flags;
            if !explicit_priority {
                priority = priority.max(inner_priority);
            }
        }
        pos = add(entry.start, len)?;
        entries.push(entry);
    }
    let mut index = Vec::new();
    if native {
        index = table.encode()?;
        let entry = Entry::stored(TABLE, pos, index.len() as u64, crc32fast::hash(&index))?;
        pos = add(entry.start, entry.size)?;
        output.write_all(&native::header(&entry, flags, priority)?)?;
        entries.push(entry);
    }
    let size = entries.iter().map(|e| e.header(true).len() as u64).sum();
    let end = zip::end(entries.len() as u64, size, pos)?;
    for (i, e) in entries.iter().enumerate() {
        output.write_all(&e.header(false))?;
        if let Some(m) = members.get(i) {
            if transfer(m.data.source()?, &mut output, e.size)? != e.crc {
                return Err(invalid("Source changed during packaging"));
            }
        } else {
            output.write_all(&index)?;
        }
    }
    for e in &entries {
        output.write_all(&e.header(true))?;
    }
    output.write_all(&end)
}

fn inflate(
    input: impl Read,
    packed: u64,
    size: u64,
    zlib: bool,
    mut out: impl Write,
) -> io::Result<u32> {
    use flate2::{Decompress, FlushDecompress, Status};
    use std::io::{BufRead, BufReader};
    let mut input = BufReader::new(input);
    let mut decoder = Decompress::new(zlib);
    let mut buf = [0; 32768];
    let mut crc = crc32fast::Hasher::new();
    loop {
        let before = decoder.total_in();
        let written = decoder.total_out();
        let status = decoder.decompress(input.fill_buf()?, &mut buf, FlushDecompress::None)?;
        let used = (decoder.total_in() - before) as usize;
        let n = (decoder.total_out() - written) as usize;
        if decoder.total_out() > size {
            return Err(invalid("Deflate output exceeds declared size"));
        }
        input.consume(used);
        out.write_all(&buf[..n])?;
        crc.update(&buf[..n]);
        if status == Status::StreamEnd {
            if decoder.total_in() != packed || decoder.total_out() != size {
                return Err(invalid("Inconsistent Deflate lengths"));
            }
            return Ok(crc.finalize());
        }
        if n == 0 && used == 0 {
            return Err(invalid("Incomplete Deflate stream"));
        }
    }
}

fn extract(src: &mut impl Source, e: &Entry, out: impl Write) -> io::Result<()> {
    src.seek(SeekFrom::Start(e.start))?;
    let input = src.take(e.packed);
    let crc = if e.deflate {
        inflate(input, e.packed, e.size, false, out)?
    } else {
        transfer(input, out, e.size)?
    };
    if crc != e.crc {
        return Err(invalid(format!("CRC mismatch for {}", e.name)));
    }
    Ok(())
}

/// Retain this handle (or an Arc around it) for the lifetime of every reader.
pub struct Archive {
    source: Mutex<File>,
    entries: BTreeMap<String, (Entry, [u8; 32])>,
    rows: Vec<u8>,
    inner: Table,
}

impl Archive {
    /// The budget limits total ZIP output and, separately, total native output.
    pub fn open(path: &Path, budget: u64) -> io::Result<Self> {
        let mut source = open_file(path)?;
        let len = source.metadata()?.len();
        let (native, entries) = zip::parse(&mut source, len, budget)?;
        let mut map = BTreeMap::new();
        let mut inner = Table::default();
        for e in entries {
            // Consume each member once for both its ZIP CRC and its logical
            // content digest. The file stays pinned for this entire view.
            let mut digest = Sha256::new();
            extract(&mut source, &e, &mut digest)?;
            if e.name == PAK {
                inner.import(&mut source, &e, e.start, budget)?;
            }
            map.insert(e.name.clone(), (e, digest.finalize().into()));
        }
        if native != map.contains_key(TABLE) || (!native && map.contains_key(PAK)) {
            return Err(invalid("Missing or unexpected native table"));
        }
        let rows = if native {
            native::decode(&mut source, 0, len, map.get(TABLE).map(|(e, _)| e), budget)?
        } else {
            Vec::new()
        };
        Ok(Self {
            source: Mutex::new(source),
            entries: map,
            rows,
            inner,
        })
    }

    /// Supply only directly mapped ZIP names and their full game paths.
    /// content.pak declares its own rows through its embedded native table.
    pub fn verify_projection(&self, paths: &BTreeMap<String, String>) -> io::Result<()> {
        let mut expected = self.inner.clone();
        for (member, path) in paths {
            expected.direct(self.entry(member)?, path)?;
        }
        expected.verify(&self.rows)
    }

    pub fn members(&self) -> impl Iterator<Item = (&str, u64)> {
        self.entries
            .values()
            .map(|(e, _)| (e.name.as_str(), e.size))
    }

    pub fn digests(&self) -> impl Iterator<Item = (&str, &[u8; 32])> {
        self.entries
            .iter()
            .map(|(name, (_, digest))| (name.as_str(), digest))
    }

    fn entry(&self, name: &str) -> io::Result<&Entry> {
        self.entries
            .get(name)
            .map(|(entry, _)| entry)
            .ok_or_else(|| invalid(format!("Unknown member {name}")))
    }
    fn file(&self) -> io::Result<std::sync::MutexGuard<'_, File>> {
        self.source
            .lock()
            .map_err(|_| invalid("Archive lock poisoned"))
    }
    pub fn read(&self, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.copy_to(name, limit, &mut bytes)?;
        Ok(bytes)
    }

    pub fn copy_to(&self, name: &str, limit: u64, out: impl Write) -> io::Result<()> {
        let e = self.entry(name)?;
        if e.size > limit {
            return Err(invalid("Member exceeds extraction limit"));
        }
        extract(&mut *self.file()?, e, out)
    }

    pub fn range(&self, name: &str, offset: u64, length: u64) -> io::Result<std::ops::Range<u64>> {
        let e = self.entry(name)?;
        if e.deflate || offset > e.size || length > e.size - offset {
            return Err(invalid("Unavailable Store range"));
        }
        let start = add(e.start, offset)?;
        Ok(start..add(start, length)?)
    }
    pub fn read_range(&self, name: &str, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let range = self.range(name, offset, buf.len() as u64)?;
        let mut file = self.file()?;
        file.seek(SeekFrom::Start(range.start))?;
        file.read_exact(buf)
    }
}

#[cfg(test)]
mod tests;
