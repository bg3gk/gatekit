//! Read a bounded index and selected members only. Archive names never become paths.
use crate::invalid as fail;
use std::path::Path;
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};
#[cfg(windows)]
pub(crate) fn open_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(fail("Expected a regular archive"));
    }
    Ok(file)
}

#[cfg(not(windows))]
pub(crate) fn open_file(path: &Path) -> io::Result<File> {
    if !path.symlink_metadata()?.is_file() {
        return Err(fail("Expected a regular archive"));
    }
    File::open(path)
}

pub const MAX: usize = 16 << 20;

pub fn bytes<const N: usize>(s: &[u8], at: usize) -> io::Result<[u8; N]> {
    s.get(at..)
        .and_then(|s| s.first_chunk())
        .copied()
        .ok_or_else(|| fail("Truncated Larian resource"))
}
pub fn u32le(s: &[u8], at: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(bytes(s, at)?))
}
fn large(s: &[u8], at: usize) -> io::Result<u64> {
    Ok(u64::from_le_bytes(bytes(s, at)?))
}

pub fn decompress(input: &[u8], expected: usize, method: u8, framed: bool) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    match method & 15 {
        0 => buffer.extend_from_slice(input),
        1 => {
            flate2::read::ZlibDecoder::new(input)
                .take(expected as u64 + 1)
                .read_to_end(&mut buffer)?;
        }
        2 if framed => {
            lz4_flex::frame::FrameDecoder::new(input)
                .take(expected as u64 + 1)
                .read_to_end(&mut buffer)?;
        }
        2 => {
            buffer.resize(expected, 0);
            let n =
                lz4_flex::block::decompress_into(input, &mut buffer).map_err(io::Error::other)?;
            buffer.truncate(n);
        }
        3 => buffer = zstd::bulk::decompress(input, expected)?,
        _ => return Err(fail("Unsupported Larian compression method")),
    }
    if buffer.len() != expected {
        return Err(fail("Unexpected uncompressed member size"));
    }
    Ok(buffer)
}

struct Entry {
    name: String,
    offset: u64,
    packed: u64,
    raw: u64,
    flags: u8,
    part: u32,
}
/// A pinned inspection view. The secondary index of a retail bank is
/// framing-checked but never interpreted or used as stock authentication.
pub struct Directory {
    archive: Archive,
    parts: Vec<File>,
    solid: Option<usize>,
    cursor: std::sync::Mutex<()>,
}

impl Directory {
    /// The caller holds the parent route for the duration of opening all parts.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_checked(path, |_, _| Ok(()))
    }

    /// Check the pinned primary and each declared continuation, in order.
    /// Hold the parent route until all checks and the open have completed.
    pub fn open_checked(
        path: &Path,
        mut check: impl FnMut(&Path, &File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut file = open_file(path)?;
        check(path, &file)?;
        file.rewind()?;
        let mut archive = Archive::parse(file, None, true)?;
        let h = &archive.header;
        let count = if h[4] == 15 {
            1
        } else {
            u16::from_le_bytes([h[38], h[39]])
        };
        if !(1..=256).contains(&count) {
            return Err(fail("Invalid LSPK part count"));
        }
        let mut parts = Vec::new();
        let mut bounds = vec![(if h[4] == 15 { 38 } else { 40 }, archive.list)];
        for i in 1..count {
            let mut name = path
                .file_stem()
                .ok_or_else(|| fail("Missing archive stem"))?
                .to_owned();
            name.push(format!("_{i}"));
            if let Some(ext) = path.extension() {
                name.push(".");
                name.push(ext)
            }
            let part_path = path.with_file_name(name);
            let part = open_file(&part_path)?;
            check(&part_path, &part)?;
            bounds.push((0, part.metadata()?.len()));
            parts.push(part);
        }
        for entry in &archive.entries {
            let &(start, end) = bounds
                .get(entry.part as usize)
                .ok_or_else(|| fail("Invalid LSPK part"))?;
            if entry.offset < start
                || entry.offset.saturating_add(entry.packed) > end
                || entry.flags & 15 > 3
            {
                return Err(fail(format!("Invalid LSPK span for {}", entry.name)));
            }
        }
        let solid = if h[20] & 4 != 0 {
            if h[4] != 18 || count != 1 || !archive.deletions.is_empty() || archive.list > 256 << 20
            {
                return Err(fail("Unsupported solid archive"));
            }
            // The frame starts at 40. Its seven-byte header precedes a
            // sequence of spans in disk order, independent of table order.
            let mut spans = archive.entries.iter_mut().collect::<Vec<_>>();
            spans.sort_unstable_by_key(|e| e.offset);
            let (mut pos, mut size) = (47, 0u64);
            for e in spans {
                if e.offset != pos {
                    return Err(fail("Discontinuous solid archive"));
                }
                pos += e.packed;
                e.offset = size;
                size += e.raw;
            }
            if pos != archive.list || size > 256 << 20 {
                return Err(fail("Invalid solid archive size"));
            }
            Some(size as usize)
        } else {
            None
        };
        Ok(Self {
            archive,
            parts,
            solid,
            cursor: std::sync::Mutex::new(()),
        })
    }

    pub fn priority(&self) -> u8 {
        self.archive.header[21]
    }
    /// Absolute Store bytes in the pinned primary file. Opening the directory
    /// checked both ends against the header and table. Never copy compressed,
    /// solid, deleted or continuation data as a direct member.
    pub fn stored_range(&self, i: usize) -> Option<std::ops::Range<u64>> {
        let entry = self.archive.entries.get(i)?;
        (self.archive.header[4] == 18
            && self.parts.is_empty()
            && self.solid.is_none()
            && entry.part == 0
            && entry.flags & 15 == 0)
            .then(|| entry.offset..entry.offset + entry.packed)
    }
    pub fn part(&self, i: usize) -> Option<u32> {
        self.archive.entries.get(i).map(|e| e.part)
    }
    pub fn len(&self) -> usize {
        self.archive.entries.len() + self.archive.deletions.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// A missing length denotes an explicit deletion marker.
    pub fn member(&self, i: usize) -> Option<(&str, Option<u64>)> {
        if let Some(e) = self.archive.entries.get(i) {
            return Some((&e.name, Some(e.raw)));
        }
        self.archive
            .deletions
            .get(i - self.archive.entries.len())
            .map(|s| (s.as_str(), None))
    }

    pub fn range(&self, i: usize, offset: u64, length: usize) -> io::Result<Vec<u8>> {
        let e = self
            .archive
            .entries
            .get(i)
            .ok_or_else(|| fail("Missing live member"))?;
        if length > 64 << 20
            || offset
                .checked_add(length as u64)
                .is_none_or(|end| end > e.raw)
        {
            return Err(fail("Invalid member range"));
        }
        if length == 0 {
            return Ok(Vec::new());
        }
        let _guard = self
            .cursor
            .lock()
            .map_err(|_| fail("Interrupted archive read"))?;
        let mut file = if e.part == 0 {
            &self.archive.file
        } else {
            &self.parts[e.part as usize - 1]
        };
        if let Some(size) = self.solid {
            file.seek(SeekFrom::Start(40))?;
            let mut frame = lz4_flex::frame::FrameDecoder::new(file.take(self.archive.list - 40));
            let mut raw = vec![0; size];
            frame.read_exact(&mut raw)?;
            if frame.read(&mut [0])? != 0 || frame.into_inner().limit() != 0 {
                return Err(fail("Unexpected solid frame length"));
            }
            let from = (e.offset + offset) as usize;
            return Ok(raw[from..from + length].to_vec());
        }
        if e.flags & 15 == 0 {
            file.seek(SeekFrom::Start(e.offset + offset))?;
            let mut bytes = vec![0; length];
            file.read_exact(&mut bytes)?;
            return Ok(bytes);
        }
        if e.raw > 256 << 20 || e.packed > 256 << 20 {
            return Err(fail("Compressed member exceeds decode budget"));
        }
        file.seek(SeekFrom::Start(e.offset))?;
        let mut packed = vec![0; e.packed as usize];
        file.read_exact(&mut packed)?;
        let raw = decompress(&packed, e.raw as usize, e.flags, false)?;
        if length == raw.len() {
            return Ok(raw);
        }
        Ok(raw[offset as usize..offset as usize + length].to_vec())
    }
}

pub struct Archive {
    file: File,
    list: u64,
    entries: Vec<Entry>,
    header: [u8; 40],
    deletions: Vec<String>,
}
impl Archive {
    #[cfg(windows)]
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::from_file(open_file(path)?)
    }

    pub fn from_file(file: File) -> io::Result<Self> {
        Self::parse(file, None, false)
    }

    /// Retail model and material banks carry a second opaque directory block.
    /// Authenticate the 40-byte header and both blocks against a known stock
    /// digest before decoding the member table. This does not hash the payloads.
    #[cfg(windows)]
    pub fn verified_stock_index(path: &Path, sha256: &str) -> io::Result<Self> {
        Self::parse(open_file(path)?, Some(sha256), false)
    }

    fn parse(mut file: File, stock: Option<&str>, inventory: bool) -> io::Result<Self> {
        let mut h = [0; 40];
        file.read_exact(&mut h)?;
        let version = u32le(&h, 4)?;
        let solid = h[20] & 4 != 0;
        if &h[0..4] != b"LSPK" || !matches!(version, 15 | 16 | 18) || (solid && !inventory) {
            return Err(fail("Expected a non-solid LSPK version 15, 16 or 18"));
        }
        let list = large(&h, 8)?;
        let size = u32le(&h, 16)? as usize;
        if !(8..=64 << 20).contains(&size)
            || list < 38
            || list.saturating_add(size as u64) > file.metadata()?.len()
        {
            return Err(fail("Invalid LSPK file table"));
        }
        file.seek(SeekFrom::Start(list))?;
        let mut info = [0; 8];
        file.read_exact(&mut info)?;
        let count = u32le(&info, 0)? as usize;
        let packed = u32le(&info, 4)? as usize;
        let stride = if version == 18 { 272 } else { 296 };
        // English animation banks carry 286,895 v18 rows. The larger
        // bound is confined to inventory of these secondary-index banks.
        let limit = if inventory && version == 18 && h[20] == 0x10 && packed < size - 8 {
            80 << 20
        } else {
            64 << 20
        };
        if count == 0
            || count * stride > limit
            || packed > size - 8
            || (!inventory && stock.is_none() && packed != size - 8)
        {
            return Err(fail("Invalid LSPK file count or size"));
        }
        let mut input = vec![0; packed];
        file.read_exact(&mut input)?;
        if stock.is_some() || packed != size - 8 {
            use sha2::{Digest, Sha256};
            let mut tail = vec![0; size - 8 - packed];
            file.read_exact(&mut tail)?;
            if version != 18
                || !(h[20] == 0x12 || inventory && h[20] == 0x10)
                || (!inventory && h[38..] != [1, 0])
                || list + size as u64 != file.metadata()?.len()
                || tail.len() <= 4
                || u32le(&tail, 0)? as usize != tail.len() - 4
            {
                return Err(fail("Invalid stock LSPK directory"));
            }
            let fingerprint = Sha256::new()
                .chain_update(h)
                .chain_update(info)
                .chain_update(&input)
                .chain_update(tail)
                .finalize();
            if stock.is_some_and(|expected| format!("{fingerprint:x}") != expected) {
                return Err(fail("Unexpected stock LSPK directory hash"));
            }
        }
        let index = decompress(&input, count * stride, 2, false)?;
        drop(input);
        let mut entries = Vec::with_capacity(count);
        let mut deletions = Vec::new();
        for row in index.chunks_exact(stride) {
            let end = row[..256].iter().position(|&v| v == 0).unwrap_or(256);
            let name = std::str::from_utf8(&row[..end])
                .map_err(io::Error::other)?
                .replace('\\', "/");
            let descriptor = &row[256..];
            let (offset, packed, raw, part, flags) = if version == 18 {
                (
                    large(descriptor, 0)? & 0xffff_ffff_ffff,
                    u32le(descriptor, 8)? as u64,
                    u32le(descriptor, 12)? as u64,
                    descriptor[6] as u32,
                    descriptor[7],
                )
            } else {
                (
                    large(descriptor, 0)?,
                    large(descriptor, 8)?,
                    large(descriptor, 16)?,
                    u32le(descriptor, 24)?,
                    descriptor[28],
                )
            };
            if offset & 0xffff_ffff_ffff == 0xbeef_dead_beef {
                if inventory {
                    deletions.push(name);
                }
                continue;
            }
            entries.push(Entry {
                name,
                offset,
                packed,
                raw: if !solid && flags & 15 == 0 {
                    packed
                } else {
                    raw
                },
                flags,
                part,
            });
        }
        Ok(Self {
            file,
            list,
            entries,
            header: h,
            deletions,
        })
    }
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }
    pub fn read(&mut self, name: &str) -> io::Result<Vec<u8>> {
        self.read_bounded(name, MAX)
    }
    fn member<'a>(entries: &'a [Entry], name: &str) -> io::Result<&'a Entry> {
        let mut entries = entries.iter().filter(|e| e.name.eq_ignore_ascii_case(name));
        let e = entries
            .next()
            .ok_or_else(|| fail(format!("Missing {name} in LSPK")))?;
        if entries.next().is_some() {
            return Err(fail("Ambiguous archive member"));
        }
        Ok(e)
    }
    pub fn read_bounded(&mut self, name: &str, limit: usize) -> io::Result<Vec<u8>> {
        let e = Self::member(&self.entries, name)?;
        Self::unpack(&mut self.file, self.list, e, limit)
    }
    pub fn member_size(&self, name: &str, limit: usize) -> io::Result<usize> {
        Self::checked_size(self.list, Self::member(&self.entries, name)?, limit)
    }
    fn checked_size(list: u64, e: &Entry, limit: usize) -> io::Result<usize> {
        if e.part != 0
            || e.offset < 38
            || e.packed > limit as u64
            || e.raw > limit as u64
            || e.offset.saturating_add(e.packed) > list
        {
            return Err(fail(format!("Invalid or oversized member {}", e.name)));
        }
        Ok(e.raw as usize)
    }
    fn unpack(file: &mut File, list: u64, e: &Entry, limit: usize) -> io::Result<Vec<u8>> {
        let size = Self::checked_size(list, e, limit)?;
        file.seek(SeekFrom::Start(e.offset))?;
        let mut packed = vec![0; e.packed as usize];
        file.read_exact(&mut packed)?;
        decompress(&packed, size, e.flags, false)
    }

    /// Keep the original payload and offsets for untouched entries. Only
    /// replaced members and the compressed directory need new encodings.
    /// This writes exclusively to a new private deployment staging file.
    pub fn derive(
        &mut self,
        output: &mut File,
        replacements: &std::collections::BTreeMap<String, Vec<u8>>,
    ) -> io::Result<()> {
        use md5::{Digest, Md5};
        use std::io::Write;
        let mut header = [0u8; 40];
        self.file.rewind()?;
        self.file.read_exact(&mut header)?;
        let n = self.entries.len();
        if u32le(&header, 4)? != 18
            || header[38..] != [1, 0]
            || self.list < 40
            || self.list + u32le(&header, 16)? as u64 != self.file.metadata()?.len()
            || self.entries.iter().any(|e| {
                e.part != 0 || e.offset < 40 || e.offset.saturating_add(e.packed) > self.list
            })
        {
            return Err(fail(
                "Mixed localization requires a single non-solid version 18 PAK",
            ));
        }
        self.file.seek(SeekFrom::Start(self.list))?;
        let mut count = [0; 4];
        self.file.read_exact(&mut count)?;
        if u32::from_le_bytes(count) as usize != n {
            return Err(fail("Cannot project a PAK containing deletion markers"));
        }
        let mut directory = Vec::with_capacity(n * 272);
        let mut offset = self.list;
        let mut changes = 0;
        let mut checksum = header[22..38].iter().any(|&b| b != 0).then(Md5::new);
        let mut budget = 4u64 << 30;
        self.file.rewind()?;
        if io::copy(&mut (&mut self.file).take(self.list), output)? != self.list {
            return Err(fail("Truncated PAK payload"));
        }
        for e in &self.entries {
            let mut row = [0u8; 272];
            if e.name.len() > 256 {
                return Err(fail("Invalid PAK name length"));
            }
            row[..e.name.len()].copy_from_slice(e.name.as_bytes());
            if let Some(bytes) = replacements.get(&e.name) {
                changes += 1;
                let size = u32::try_from(bytes.len()).map_err(io::Error::other)?;
                row[256..264].copy_from_slice(&offset.to_le_bytes());
                row[264..268].copy_from_slice(&size.to_le_bytes());
                output.write_all(bytes)?;
                offset += u64::from(size);
                if let Some(hash) = &mut checksum {
                    hash.update(bytes);
                }
            } else {
                row[256..264].copy_from_slice(&e.offset.to_le_bytes());
                row[263] = e.flags;
                row[264..268].copy_from_slice(&(e.packed as u32).to_le_bytes());
                if e.flags & 15 != 0 {
                    row[268..].copy_from_slice(&(e.raw as u32).to_le_bytes());
                }
                if let Some(hash) = &mut checksum {
                    budget = budget
                        .checked_sub(e.raw)
                        .ok_or_else(|| fail("PAK hash budget exceeded"))?;
                    hash.update(Self::unpack(&mut self.file, self.list, e, 128 << 20)?);
                }
            }
            directory.extend_from_slice(&row);
        }
        if changes != replacements.len() {
            return Err(fail("PAK replacement count mismatch"));
        }
        let packed = lz4_flex::block::compress(&directory);
        if packed.len() + 8 > 64 << 20 {
            return Err(fail("Oversized projected PAK directory"));
        }
        output.write_all(&(n as u32).to_le_bytes())?;
        output.write_all(&(packed.len() as u32).to_le_bytes())?;
        output.write_all(&packed)?;
        header[8..16].copy_from_slice(&offset.to_le_bytes());
        header[16..20].copy_from_slice(&(packed.len() as u32 + 8).to_le_bytes());
        if let Some(hash) = checksum {
            // BG3's v18 package checksum uses uncompressed members in table
            // order, with every digest byte incremented modulo 256.
            for (dst, b) in header[22..38].iter_mut().zip(hash.finalize()) {
                *dst = b.wrapping_add(1);
            }
        }
        output.rewind()?;
        output.write_all(&header)
    }
}
