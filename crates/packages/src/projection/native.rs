use super::*;

const LIMIT: usize = 64 << 20;
// The Larian block decoder needs both buffers resident. Keep verification
// bounded independently of the total package budget. Store has no such cost.
const BLOCK_WORKSPACE: u64 = 512 << 20;
const ROW: usize = 272;
const MAX_OFFSET: u64 = (1 << 48) - 1;
pub const TABLE: &str = "index.lspk";
pub const PAK: &str = "content.pak";

/// Physical replacements that need to win against retail assets. The
/// priority applies to every path in the volume, independently of mapping.
pub fn direct_override(path: &str) -> bool {
    let Some((stem, ext)) = path.rsplit_once('.') else {
        return false;
    };
    let mut parts = stem.splitn(5, '/');
    let root = parts.next().unwrap_or_default();
    let Some(module) = parts.next() else {
        return false;
    };
    if root.eq_ignore_ascii_case("Generated") {
        return module.eq_ignore_ascii_case("Public")
            && parts.next().is_some()
            && (ext.eq_ignore_ascii_case("dds") || ext.eq_ignore_ascii_case("gr2"));
    }
    let (Some(section), Some(group)) = (parts.next(), parts.next()) else {
        return false;
    };
    let Some(file) = parts.next() else {
        return root.eq_ignore_ascii_case("Public")
            && ext.eq_ignore_ascii_case("lsx")
            && [
                ("ClassDescriptions", "ClassDescriptions"),
                ("Progressions", "Progressions"),
                ("Lists", "SpellLists"),
            ]
            .iter()
            .any(|(dir, name)| {
                section.eq_ignore_ascii_case(dir) && group.eq_ignore_ascii_case(name)
            });
    };
    if root.eq_ignore_ascii_case("Mods") && section.eq_ignore_ascii_case("Story") {
        return (group.eq_ignore_ascii_case("Dialogs") && ext.eq_ignore_ascii_case("lsj"))
            || (group.eq_ignore_ascii_case("DialogsBinary") && ext.eq_ignore_ascii_case("lsf"));
    }
    if !root.eq_ignore_ascii_case("Public") {
        return false;
    }
    if section.eq_ignore_ascii_case("Assets") {
        return (group.eq_ignore_ascii_case("Characters") && ext.eq_ignore_ascii_case("gr2"))
            || (group.eq_ignore_ascii_case("Sound")
                && (ext.eq_ignore_ascii_case("bnk") || ext.eq_ignore_ascii_case("wem")))
            || (group.eq_ignore_ascii_case("Materials")
                && (ext.eq_ignore_ascii_case("lsf") || ext.eq_ignore_ascii_case("bshd")));
    }
    section.eq_ignore_ascii_case("Timeline")
        && group.eq_ignore_ascii_case("Generated")
        && ext.eq_ignore_ascii_case("lsf")
        && !file.contains('/')
        && file
            .rsplit_once('_')
            .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("Default"))
}

pub(super) fn direct_priority(members: &[Member<'_>]) -> u8 {
    if members
        .iter()
        .filter_map(|m| m.game_path)
        .any(direct_override)
    {
        100
    } else {
        0
    }
}

pub(super) fn required_flags(path: &str) -> u8 {
    if path
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("bk2"))
    {
        2
    } else {
        0
    }
}

fn position(row: &mut [u8], offset: u64) -> io::Result<()> {
    if offset > MAX_OFFSET || offset == 0xbeef_dead_beef {
        return Err(invalid("Unrepresentable LSPK offset"));
    }
    row[256..262].copy_from_slice(&offset.to_le_bytes()[..6]);
    Ok(())
}

fn path(row: &[u8]) -> io::Result<&str> {
    let n = row[..256]
        .iter()
        .position(|&c| c == 0)
        .ok_or_else(|| invalid("Missing LSPK path terminator"))?;
    std::str::from_utf8(&row[..n]).map_err(io::Error::other)
}

#[derive(Default, Clone)]
pub struct Table {
    rows: Vec<u8>,
    names: Names,
}

impl Table {
    pub fn direct(&mut self, entry: &Entry, name: &str) -> io::Result<()> {
        if entry.deflate
            || matches!(
                entry.name.to_ascii_lowercase().as_str(),
                TABLE | PAK | "manifest.toml" | "index.cbor"
            )
        {
            return Err(invalid("A native row requires a dedicated Store member"));
        }
        self.names.insert(name)?;
        if name.len() > 255 || self.rows.len() + ROW > LIMIT {
            return Err(invalid("LSPK path or table too large"));
        }
        let size = u32::try_from(entry.size).map_err(|_| invalid("LSPK member exceeds 32 bits"))?;
        let mut row = [0u8; ROW];
        row[..name.len()].copy_from_slice(name.as_bytes());
        position(&mut row, entry.start)?;
        row[264..268].copy_from_slice(&size.to_le_bytes());
        self.rows.extend(row);
        Ok(())
    }

    pub fn import(
        &mut self,
        source: &mut (impl Source + ?Sized),
        entry: &Entry,
        base: u64,
        budget: u64,
    ) -> io::Result<(u8, u8)> {
        if entry.deflate {
            return Err(invalid("content.pak requires Store"));
        }
        let mut rows = decode(source, base, entry.size, None, budget)?;
        if self.rows.len() + rows.len() > LIMIT {
            return Err(invalid("Combined native table too large"));
        }
        let header = read_at::<40>(source, base)?;
        let mut flags = header[20];
        for row in rows.as_chunks_mut::<ROW>().0 {
            let name = path(row)?.replace('\\', "/");
            self.names.insert(&name)?;
            let required = required_flags(&name);
            if required != 0 {
                if row[263] & 15 != 0 {
                    return Err(invalid(
                        "Direct Bink playback requires an uncompressed video member",
                    ));
                }
                flags |= required;
            }
            let offset = add(entry.start, u64le(row, 256)? & MAX_OFFSET)?;
            position(row, offset)?;
        }
        self.rows.extend(rows);
        Ok((flags, header[21]))
    }

    pub fn encode(self) -> io::Result<Vec<u8>> {
        if self.rows.is_empty() {
            return Err(invalid("Empty native projection"));
        }
        let packed = lz4_flex::block::compress(&self.rows);
        if packed.len() + 8 > LIMIT {
            return Err(invalid("Oversized compressed native table"));
        }
        let mut data = Vec::with_capacity(packed.len() + 8);
        data.extend(((self.rows.len() / ROW) as u32).to_le_bytes());
        data.extend((packed.len() as u32).to_le_bytes());
        data.extend(packed);
        Ok(data)
    }

    pub fn verify(self, actual: &[u8]) -> io::Result<()> {
        if self.rows.len() != actual.len() {
            return Err(invalid("Unexpected native row count"));
        }
        if self.rows != actual {
            let mut rows: Vec<_> = self.rows.as_chunks::<ROW>().0.iter().collect();
            let mut other: Vec<_> = actual.as_chunks::<ROW>().0.iter().collect();
            rows.sort_unstable();
            other.sort_unstable();
            if rows != other {
                return Err(invalid(
                    "Native rows disagree with declared paths and Store ranges",
                ));
            }
        }
        Ok(())
    }
}

pub fn header(entry: &Entry, flags: u8, priority: u8) -> io::Result<[u8; 40]> {
    if flags & 4 != 0 {
        return Err(invalid("Cannot project solid LSPK"));
    }
    let mut h = [0; 40];
    h[..4].copy_from_slice(b"LSPK");
    h[4] = 18;
    h[8..16].copy_from_slice(&entry.start.to_le_bytes());
    h[16..20].copy_from_slice(&(entry.size as u32).to_le_bytes());
    h[20] = flags;
    h[21] = priority;
    h[38] = 1;
    Ok(h)
}

/// Decode relative to the inner PAK or to the entire ZIP. Reject aliases even
/// if all referenced bytes are otherwise within the enclosing file.
pub fn decode(
    source: &mut (impl Source + ?Sized),
    base: u64,
    len: u64,
    table: Option<&Entry>,
    mut budget: u64,
) -> io::Result<Vec<u8>> {
    if len < 40 {
        return Err(invalid("Short native package"));
    }
    let h = read_at::<40>(source, base)?;
    if &h[..4] != b"LSPK" || u32le(&h, 4)? != 18 || h[20] & 4 != 0 || u16le(&h, 38)? != 1 {
        return Err(invalid(
            "Projection requires a non-solid, single-part LSPK v18",
        ));
    }
    let start = u64le(&h, 8)?;
    let size = u32le(&h, 16)? as usize;
    if !(8..=LIMIT).contains(&size)
        || start < 40
        || add(start, size as u64)? > len
        || table.is_some_and(|e| e.deflate || e.start != start || e.size != size as u64)
    {
        return Err(invalid("Invalid native table range"));
    }
    let mut data = vec![0; size];
    source.seek(SeekFrom::Start(add(base, start)?))?;
    source.read_exact(&mut data)?;
    let count = u32le(&data, 0)? as usize;
    if !(1..=LIMIT / ROW).contains(&count) || u32le(&data, 4)? as usize != size - 8 {
        return Err(invalid("Invalid native row count or packed size"));
    }
    let rows = crate::archive::decompress(&data[8..], count * ROW, 2, false)?;
    let mut ranges = vec![(start, start + size as u64)];
    let mut block_bytes = 0;
    let mut names = Names::default();
    for row in rows.as_chunks::<ROW>().0 {
        let name = path(row)?.replace('\\', "/");
        names.insert(&name)?;
        if table.is_some() && required_flags(&name) & !h[20] != 0 {
            return Err(invalid(format!("Missing native delivery flags for {name}")));
        }
        let offset = u64le(row, 256)? & MAX_OFFSET;
        let stored = u32le(row, 264)? as u64;
        let raw = u32le(row, 268)? as u64;
        let method = row[263] & 15;
        let end = add(offset, stored)?;
        if offset < 40
            || offset == 0xbeef_dead_beef
            || end > len
            || row[262] != 0
            || method > 3
            || (method == 0 && raw != 0)
            || (method != 0 && stored == 0)
        {
            return Err(invalid("Invalid LSPK member representation"));
        }
        if table.is_none() && method == 2 {
            block_bytes = block_bytes.max(stored + raw);
            if block_bytes > BLOCK_WORKSPACE {
                return Err(invalid(format!(
                    "Compressed member {} exceeds projection verification workspace",
                    path(row)?
                )));
            }
        }
        budget = budget
            .checked_sub(if method == 0 { stored } else { raw })
            .ok_or_else(|| invalid("Native output exceeds budget"))?;
        ranges.push((offset, end));
    }
    ranges.sort_unstable();
    if ranges.windows(2).any(|w| w[0].1 > w[1].0) {
        return Err(invalid("Overlapping LSPK ranges"));
    }
    // Only the inner package may introduce compressed members. The outer
    // table must reproduce their descriptors byte for byte after rebasing.
    if table.is_none() {
        for row in rows.as_chunks::<ROW>().0 {
            let method = row[263] & 15;
            if !matches!(method, 1 | 3) {
                continue;
            }
            let stored = u32le(row, 264)? as u64;
            let raw = u32le(row, 268)? as u64;
            source.seek(SeekFrom::Start(add(base, u64le(row, 256)? & MAX_OFFSET)?))?;
            if method == 1 {
                inflate((&mut *source).take(stored), stored, raw, true, io::sink())?;
                continue;
            }
            let mut decoder = zstd::stream::read::Decoder::new((&mut *source).take(stored))?;
            decoder.window_log_max(BLOCK_WORKSPACE.ilog2())?;
            transfer(decoder, io::sink(), raw)?;
        }
        // Allocate once after releasing the streaming decoders. A growing
        // buffer could temporarily retain both old and new workspaces.
        let mut workspace = vec![0; block_bytes as usize];
        for row in rows
            .as_chunks::<ROW>()
            .0
            .iter()
            .filter(|r| r[263] & 15 == 2)
        {
            let stored = u32le(row, 264)? as u64;
            let raw = u32le(row, 268)? as u64;
            source.seek(SeekFrom::Start(add(base, u64le(row, 256)? & MAX_OFFSET)?))?;
            let required = (stored + raw) as usize;
            let (packed, decoded) = workspace[..required].split_at_mut(stored as usize);
            source.read_exact(packed)?;
            let n = lz4_flex::block::decompress_into(packed, decoded).map_err(io::Error::other)?;
            if n != decoded.len() {
                return Err(invalid("Unexpected uncompressed member size"));
            }
        }
    }
    Ok(rows)
}
