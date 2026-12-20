//! The LOCA index records byte counts, including the trailing NUL of each UTF-8 string.
use crate::Entry;

const HEADER: usize = 12;
const RECORD: usize = 70;

fn u32_at(bytes: &[u8]) -> usize {
    u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize
}

pub fn read(bytes: &[u8]) -> Result<Vec<Entry>, String> {
    read_bounded(bytes, usize::MAX)
}

pub fn read_bounded(bytes: &[u8], max_entries: usize) -> Result<Vec<Entry>, String> {
    if bytes.len() < HEADER || !bytes.starts_with(b"LOCA") {
        return Err("Invalid LOCA header".into());
    }
    let count = u32_at(&bytes[4..]);
    if count > max_entries {
        return Err("LOCA entry limit exceeded".into());
    }
    let offset = u32_at(&bytes[8..]);
    if offset > bytes.len() || count > offset.saturating_sub(HEADER) / RECORD || offset < HEADER {
        return Err("Invalid LOCA table or text offset".into());
    }
    let mut strings = &bytes[offset..];
    let mut entries = Vec::with_capacity(count);
    for (i, record) in bytes[HEADER..HEADER + count * RECORD]
        .as_chunks::<RECORD>()
        .0
        .iter()
        .enumerate()
    {
        let end = record[..64].iter().position(|&b| b == 0).unwrap_or(64);
        let handle = std::str::from_utf8(&record[..end])
            .map_err(|_| format!("LOCA record {i}: invalid UTF-8 handle"))?;
        let version = u16::from_le_bytes([record[64], record[65]]);
        let len = u32_at(&record[66..]);
        let raw = strings
            .get(..len)
            .and_then(|s| s.strip_suffix(&[0]))
            .ok_or_else(|| format!("LOCA record {i}: invalid length or missing terminator"))?;
        let text =
            std::str::from_utf8(raw).map_err(|_| format!("LOCA record {i}: invalid UTF-8 text"))?;
        let entry = Entry {
            handle: handle.to_owned(),
            version,
            text: text.to_owned(),
        };
        entry.validate()?;
        entries.push(entry);
        strings = &strings[len..];
    }
    if !strings.is_empty() {
        return Err("Trailing bytes after LOCA strings".into());
    }
    Ok(entries)
}

pub fn write(entries: &[Entry]) -> Result<Vec<u8>, String> {
    let offset = entries
        .len()
        .checked_mul(RECORD)
        .and_then(|n| n.checked_add(HEADER))
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("LOCA index exceeds 4 GiB")?;
    let mut out = Vec::with_capacity(offset as usize);
    out.extend(b"LOCA");
    out.extend((entries.len() as u32).to_le_bytes());
    out.extend(offset.to_le_bytes());
    for entry in entries {
        entry.validate()?;
        out.extend(entry.handle.as_bytes());
        out.resize(out.len() + 64 - entry.handle.len(), 0);
        out.extend(entry.version.to_le_bytes());
        let len = u32::try_from(entry.text.len() + 1).map_err(|_| "LOCA string exceeds 4 GiB")?;
        out.extend(len.to_le_bytes());
    }
    for entry in entries {
        out.extend(entry.text.as_bytes());
        out.push(0);
    }
    Ok(out)
}
