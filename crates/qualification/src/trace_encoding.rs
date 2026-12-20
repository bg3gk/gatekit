//! Binary blocks for ordered GateKit machine records.

use std::io::{self, Read, Write};

pub const RECORD_BYTES: usize = 32;
pub const BLOCK_RECORDS: usize = 2048;
pub const HEADER_BYTES: usize = 12;
pub const BLOCK_BYTES: usize = HEADER_BYTES + BLOCK_RECORDS * RECORD_BYTES;

const MAGIC: [u8; 4] = *b"GKT2";
const RAW: u8 = 0;
const DELTA: u8 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub pc: u64,
    pub address: u64,
    pub utc_us_since_1601: u64,
    pub width: u32,
    pub kind: u32,
}

impl Record {
    pub fn from_bytes(row: &[u8; RECORD_BYTES]) -> Self {
        Self {
            pc: u64::from_le_bytes(row[0..8].try_into().unwrap()),
            address: u64::from_le_bytes(row[8..16].try_into().unwrap()),
            utc_us_since_1601: u64::from_le_bytes(row[16..24].try_into().unwrap()),
            width: u32::from_le_bytes(row[24..28].try_into().unwrap()),
            kind: u32::from_le_bytes(row[28..32].try_into().unwrap()),
        }
    }

    fn write_bytes(self, row: &mut [u8; RECORD_BYTES]) {
        row[0..8].copy_from_slice(&self.pc.to_le_bytes());
        row[8..16].copy_from_slice(&self.address.to_le_bytes());
        row[16..24].copy_from_slice(&self.utc_us_since_1601.to_le_bytes());
        row[24..28].copy_from_slice(&self.width.to_le_bytes());
        row[28..32].copy_from_slice(&self.kind.to_le_bytes());
    }
}

pub fn pack_raw(mut input: impl Read, mut output: impl Write) -> io::Result<(u64, u64)> {
    let empty = Record {
        pc: 0,
        address: 0,
        utc_us_since_1601: 0,
        width: 0,
        kind: 0,
    };
    let mut records = [empty; BLOCK_RECORDS];
    let mut used = 0;
    let mut row = [0; RECORD_BYTES];
    let mut block = [0; BLOCK_BYTES];
    let mut count = 0;
    let mut bytes = 0;
    while read_next(&mut input, &mut row)? {
        records[used] = Record::from_bytes(&row);
        used += 1;
        if used == BLOCK_RECORDS {
            let encoded = encode_block(&records, &mut block);
            output.write_all(encoded)?;
            count += used as u64;
            bytes += encoded.len() as u64;
            used = 0;
        }
    }
    if used != 0 {
        let encoded = encode_block(&records[..used], &mut block);
        output.write_all(encoded)?;
        count += used as u64;
        bytes += encoded.len() as u64;
    }
    output.flush()?;
    Ok((count, bytes))
}

/// Return the shortest representation of the block. A raw block prevents expansion
/// on poorly compressible records. Each block can be decoded independently.
pub fn encode_block<'a>(records: &[Record], output: &'a mut [u8; BLOCK_BYTES]) -> &'a [u8] {
    assert!(!records.is_empty() && records.len() <= BLOCK_RECORDS);
    let raw_size = records.len() * RECORD_BYTES;
    let payload = &mut output[HEADER_BYTES..HEADER_BYTES + raw_size];
    let encoded = encode_delta(records, payload);
    let (tag, bytes) = match encoded.filter(|&bytes| bytes < raw_size) {
        Some(bytes) => (DELTA, bytes),
        None => {
            for (record, row) in records
                .iter()
                .zip(payload.as_chunks_mut::<RECORD_BYTES>().0)
            {
                record.write_bytes(row);
            }
            (RAW, raw_size)
        }
    };
    output[..4].copy_from_slice(&MAGIC);
    output[4] = tag;
    output[5] = 0;
    output[6..8].copy_from_slice(&(records.len() as u16).to_le_bytes());
    output[8..12].copy_from_slice(&(bytes as u32).to_le_bytes());
    &output[..HEADER_BYTES + bytes]
}

fn encode_delta(records: &[Record], output: &mut [u8]) -> Option<usize> {
    let mut last = [0u64; 3];
    let mut used = 0;
    for record in records {
        if record.kind > 2
            || (record.kind == 0 && record.address != 0 && record.address != record.pc)
        {
            return None;
        }
        let address_is_pc = u64::from(record.kind == 0 && record.address == record.pc);
        put(
            &mut used,
            output,
            u64::from(record.width) << 3 | address_is_pc << 2 | u64::from(record.kind),
        )?;
        let fields = [record.pc, record.utc_us_since_1601, record.address];
        for (index, value) in
            fields
                .into_iter()
                .enumerate()
                .take(if record.kind == 0 { 2 } else { 3 })
        {
            let delta = value.wrapping_sub(last[index]);
            let packed = (delta << 1) ^ ((delta as i64 >> 63) as u64);
            put(&mut used, output, packed)?;
            last[index] = value;
        }
    }
    Some(used)
}

fn put(used: &mut usize, output: &mut [u8], mut value: u64) -> Option<()> {
    loop {
        let next = value >> 7;
        *output.get_mut(*used)? = (value as u8 & 0x7f) | if next == 0 { 0 } else { 0x80 };
        *used += 1;
        if next == 0 {
            return Some(());
        }
        value = next;
    }
}

fn get(payload: &mut &[u8]) -> io::Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let Some((&byte, rest)) = payload.split_first() else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated trace delta",
            ));
        };
        *payload = rest;
        if shift == 63 && byte > 1 {
            return Err(invalid("Trace delta exceeds 64 bits"));
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(invalid("Invalid trace delta"))
}

pub fn visit(input: impl Read, packed: bool, mut record: impl FnMut(Record)) -> io::Result<()> {
    try_visit(input, packed, |row| {
        record(row);
        Ok(())
    })
}

pub fn try_visit(
    mut input: impl Read,
    packed: bool,
    mut record: impl FnMut(Record) -> io::Result<()>,
) -> io::Result<()> {
    if !packed {
        let mut row = [0u8; RECORD_BYTES];
        while read_next(&mut input, &mut row)? {
            record(Record::from_bytes(&row))?;
        }
        return Ok(());
    }
    let mut header = [0; HEADER_BYTES];
    let mut payload_buffer = [0; BLOCK_RECORDS * RECORD_BYTES];
    while read_next(&mut input, &mut header)? {
        let tag = header[4];
        let count = u16::from_le_bytes(header[6..8].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        if header[..4] != MAGIC
            || header[5] != 0
            || count == 0
            || count > BLOCK_RECORDS
            || len == 0
            || len > count * RECORD_BYTES
        {
            return Err(invalid("Invalid trace block header"));
        }
        let payload = &mut payload_buffer[..len];
        input.read_exact(payload)?;
        match tag {
            RAW if len == count * RECORD_BYTES => {
                for row in payload.as_chunks::<RECORD_BYTES>().0 {
                    record(Record::from_bytes(row))?;
                }
            }
            DELTA => visit_delta(payload, count, &mut record)?,
            _ => return Err(invalid("Unsupported trace block encoding")),
        }
    }
    Ok(())
}

fn read_next(input: &mut impl Read, bytes: &mut [u8]) -> io::Result<bool> {
    loop {
        match input.read(&mut bytes[..1]) {
            Ok(0) => return Ok(false),
            Ok(_) => {
                input.read_exact(&mut bytes[1..])?;
                return Ok(true);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn visit_delta(
    mut payload: &[u8],
    count: usize,
    record: &mut impl FnMut(Record) -> io::Result<()>,
) -> io::Result<()> {
    let mut last = [0u64; 3];
    for _ in 0..count {
        let tag = get(&mut payload)?;
        let kind = (tag & 3) as u32;
        let address_is_pc = tag & 4 != 0;
        let width = u32::try_from(tag >> 3).map_err(|_| invalid("Invalid trace width"))?;
        if kind > 2 || (kind != 0 && address_is_pc) {
            return Err(invalid("Invalid trace kind"));
        }
        for previous in last.iter_mut().take(if kind == 0 { 2 } else { 3 }) {
            let packed = get(&mut payload)?;
            let delta = (packed >> 1) ^ 0u64.wrapping_sub(packed & 1);
            *previous = previous.wrapping_add(delta);
        }
        record(Record {
            pc: last[0],
            utc_us_since_1601: last[1],
            address: if kind == 0 {
                if address_is_pc { last[0] } else { 0 }
            } else {
                last[2]
            },
            width,
            kind,
        })?;
    }
    if !payload.is_empty() {
        return Err(invalid("Trailing bytes in trace record block"));
    }
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_blocks_keep_both_instruction_address_forms_and_signed_deltas() -> io::Result<()> {
        let mut records = Vec::new();
        for index in 0..4097 {
            let pc = if index % 7 == 0 {
                u64::MAX - 16
            } else {
                0x1800_0000 + index % 16
            };
            let kind = index as u32 % 3;
            let address = if kind == 0 {
                if index % 2 == 0 { pc } else { 0 }
            } else {
                0x1000 - index % 128
            };
            records.push(Record {
                pc,
                address,
                kind,
                utc_us_since_1601: 13_440_374_703_142_760 - index % 20,
                width: if index % 31 == 0 { u32::MAX } else { 8 },
            });
        }
        let mut raw = vec![0; records.len() * RECORD_BYTES];
        for (&record, row) in records.iter().zip(raw.as_chunks_mut::<RECORD_BYTES>().0) {
            record.write_bytes(row);
        }
        let mut packed = Vec::new();
        let (count, bytes) = pack_raw(raw.as_slice(), &mut packed)?;
        assert_eq!(count, records.len() as u64);
        assert!((bytes as usize) < raw.len() / 2);
        let mut decoded = Vec::new();
        visit(packed.as_slice(), true, |record| decoded.push(record))?;
        assert_eq!(decoded, records);
        assert_eq!(
            visit(&packed[..packed.len() - 1], true, |_| {})
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        Ok(())
    }

    #[test]
    fn raw_block_preserves_an_unusual_instruction_address() -> io::Result<()> {
        let records = [Record {
            pc: 1,
            address: 2,
            width: 1,
            kind: 0,
            utc_us_since_1601: 3,
        }];
        let mut buffer = [0; BLOCK_BYTES];
        let block = encode_block(&records, &mut buffer);
        assert_eq!(block[4], RAW);
        let mut decoded = Vec::new();
        visit(block, true, |record| decoded.push(record))?;
        assert_eq!(decoded, records);
        Ok(())
    }
}
