//! Single-disk ZIP without descriptors, padding or comments.
use super::*;

const MAX32: u64 = u32::MAX as u64;
const MAX16: u64 = u16::MAX as u64;
const MAX_DIRECTORY: u64 = 128 << 20;
const MAX_MEMBERS: u64 = 1 << 20;

#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub name: String,
    pub offset: u64,
    pub start: u64,
    pub size: u64,
    pub packed: u64,
    pub crc: u32,
    pub deflate: bool,
}

fn small(n: u64) -> [u8; 4] {
    (n.min(MAX32) as u32).to_le_bytes()
}
fn short(n: u64) -> [u8; 2] {
    (n.min(MAX16) as u16).to_le_bytes()
}

impl Entry {
    pub fn stored(name: &str, offset: u64, size: u64, crc: u32) -> io::Result<Self> {
        crate::path::relative(name)?;
        let mut entry = Self {
            name: name.to_owned(),
            offset,
            start: 0,
            size,
            packed: size,
            crc,
            deflate: false,
        };
        entry.start = add(offset, entry.header(false).len() as u64)?;
        add(entry.start, size)?;
        Ok(entry)
    }

    pub fn header(&self, central: bool) -> Vec<u8> {
        let mut extra = Vec::new();
        for n in [
            self.size,
            self.packed,
            if central { self.offset } else { 0 },
        ] {
            if n >= MAX32 {
                extra.extend(n.to_le_bytes());
            }
        }
        let version: u16 = if self.size.max(self.packed).max(self.offset) >= MAX32 {
            45
        } else {
            20
        };
        let mut h = Vec::new();
        if central {
            h.extend(*b"PK\x01\x02");
            h.extend(version.to_le_bytes());
        } else {
            h.extend(*b"PK\x03\x04");
        }
        h.extend(version.to_le_bytes());
        h.extend(0x800u16.to_le_bytes());
        h.extend(if self.deflate { 8u16 } else { 0 }.to_le_bytes());
        h.extend([0, 0, 33, 0]);
        h.extend(self.crc.to_le_bytes());
        h.extend(small(self.packed));
        h.extend(small(self.size));
        h.extend(short(self.name.len() as u64));
        h.extend(short(if extra.is_empty() {
            0
        } else {
            extra.len() as u64 + 4
        }));
        if central {
            h.extend([0; 10]);
            h.extend(small(self.offset));
        }
        h.extend(self.name.as_bytes());
        if !extra.is_empty() {
            h.extend([1, 0]);
            h.extend(short(extra.len() as u64));
            h.extend(extra);
        }
        h
    }
}

pub fn end(count: u64, size: u64, start: u64) -> io::Result<Vec<u8>> {
    check(count, size)?;
    let mut h = Vec::new();
    if count >= MAX16 || size.max(start) >= MAX32 {
        h.extend(*b"PK\x06\x06");
        h.extend(44u64.to_le_bytes());
        h.extend([45, 0, 45, 0]);
        h.extend([0; 8]);
        h.extend(count.to_le_bytes());
        h.extend(count.to_le_bytes());
        h.extend(size.to_le_bytes());
        h.extend(start.to_le_bytes());
        h.extend(*b"PK\x06\x07");
        h.extend([0; 4]);
        h.extend(add(start, size)?.to_le_bytes());
        h.extend(1u32.to_le_bytes());
    }
    h.extend(*b"PK\x05\x06");
    h.extend([0; 4]);
    h.extend(short(count));
    h.extend(short(count));
    h.extend(small(size));
    h.extend(small(start));
    h.extend([0; 2]);
    Ok(h)
}

fn check(count: u64, size: u64) -> io::Result<()> {
    if !(1..=MAX_MEMBERS).contains(&count) || size > MAX_DIRECTORY || size < count * 47 {
        return Err(invalid("Invalid or oversized ZIP directory"));
    }
    Ok(())
}

fn directory(file: &mut impl Source, len: u64) -> io::Result<(u64, u64, u64)> {
    let eof = len
        .checked_sub(22)
        .ok_or_else(|| invalid("Truncated ZIP"))?;
    let h = read_at::<22>(file, eof)?;
    let count = u16le(&h, 10)? as u64;
    let size = u32le(&h, 12)? as u64;
    let start = u32le(&h, 16)? as u64;
    let (count, size, start, pos) = if count >= MAX16 || size.max(start) >= MAX32 {
        let pos = eof
            .checked_sub(76)
            .ok_or_else(|| invalid("Truncated ZIP64"))?;
        let record = read_at::<76>(file, pos)?;
        (
            u64le(&record, 32)?,
            u64le(&record, 40)?,
            u64le(&record, 48)?,
            pos,
        )
    } else {
        (count, size, start, eof)
    };
    if add(start, size)? != pos {
        return Err(invalid("ZIP directory extent mismatch"));
    }
    let expected = end(count, size, start)?;
    file.seek(SeekFrom::Start(pos))?;
    let mut actual = vec![0; expected.len()];
    file.read_exact(&mut actual)?;
    if actual != expected || add(pos, expected.len() as u64)? != len {
        return Err(invalid("Inconsistent ZIP end records"));
    }
    Ok((count, size, start))
}

fn field(extra: &mut &[u8], n: u32) -> io::Result<u64> {
    if n != u32::MAX {
        return Ok(n as u64);
    }
    let val = u64le(extra, 0)?;
    if val < MAX32 {
        return Err(invalid("Redundant ZIP64 substitution"));
    }
    *extra = &extra[8..];
    Ok(val)
}

pub fn parse(file: &mut impl Source, len: u64, mut budget: u64) -> io::Result<(bool, Vec<Entry>)> {
    let (count, size, start) = directory(file, len)?;
    file.seek(SeekFrom::Start(start))?;
    let mut directory = vec![0; size as usize];
    file.read_exact(&mut directory)?;
    let mut rest = &directory[..];
    let mut entries = Vec::new();
    let mut names = Names::default();
    for _ in 0..count {
        let h = bytes::<46>(rest, 0)?;
        let name_len = u16le(&h, 28)? as usize;
        let extra_len = u16le(&h, 30)? as usize;
        let end = 46 + name_len + extra_len;
        let attributes = u32le(&h, 38)?;
        // ZIP external attributes can describe both DOS and Unix file types.
        // Reject volume labels, directories, reparse points and non-regular files.
        let regular = attributes & 0x418 == 0 && matches!(attributes >> 28, 0 | 8);
        if &h[..4] != b"PK\x01\x02"
            || end > rest.len()
            || name_len > 4096
            || extra_len > 28
            || !matches!(u16le(&h, 8)?, 0 | 0x800)
            || !matches!(u16le(&h, 10)?, 0 | 8)
            || h[32..36] != [0; 4]
            || !regular
        {
            return Err(invalid("Unsafe or unsupported ZIP member"));
        }
        let name = std::str::from_utf8(&rest[46..46 + name_len]).map_err(io::Error::other)?;
        if h[9] == 0 && !name.is_ascii() {
            return Err(invalid("Missing UTF-8 flag"));
        }
        names.insert(name)?;
        let mut extra = &rest[46 + name_len..end];
        if !extra.is_empty() {
            if extra.len() < 12
                || extra[..2] != [1, 0]
                || u16le(extra, 2)? as usize != extra.len() - 4
            {
                return Err(invalid("Invalid ZIP64 extra"));
            }
            extra = &extra[4..];
        }
        let size = field(&mut extra, u32le(&h, 24)?)?;
        let packed = field(&mut extra, u32le(&h, 20)?)?;
        let offset = field(&mut extra, u32le(&h, 42)?)?;
        budget = budget
            .checked_sub(size)
            .ok_or_else(|| invalid("ZIP output exceeds budget"))?;
        let deflate = h[10] == 8;
        if !extra.is_empty()
            || (!deflate && size != packed)
            || (size.max(packed).max(offset) >= MAX32 && u16le(&h, 6)? != 45)
        {
            return Err(invalid("Inconsistent ZIP size or version"));
        }
        let local = read_at::<30>(file, offset)?;
        let local_extra = u16le(&local, 28)? as usize;
        if local[..4] != *b"PK\x03\x04" || local[4..28] != h[6..30] || local_extra > 20 {
            return Err(invalid("ZIP local header mismatch"));
        }
        let mut tail = vec![0; name_len + local_extra];
        file.read_exact(&mut tail)?;
        let entry = Entry {
            name: name.to_owned(),
            offset,
            start: add(offset, 30 + tail.len() as u64)?,
            size,
            packed,
            crc: u32le(&h, 16)?,
            deflate,
        };
        if tail != entry.header(false)[30..] {
            return Err(invalid("ZIP local name or extra mismatch"));
        }
        entries.push(entry);
        rest = &rest[end..];
    }
    entries.sort_unstable_by_key(|e| e.offset);
    let mut pos = entries[0].offset;
    let native = pos == 40;
    if !rest.is_empty() || !matches!(pos, 0 | 40) {
        return Err(invalid("Unexpected ZIP prefix or directory data"));
    }
    for e in &entries {
        if e.offset != pos {
            return Err(invalid("Overlapping or unaccounted ZIP data"));
        }
        pos = add(e.start, e.packed)?;
    }
    if pos != start {
        return Err(invalid("Invalid ZIP data extent"));
    }
    Ok((native, entries))
}
