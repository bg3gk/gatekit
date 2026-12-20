use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
};

const MAX_RECORDS: usize = 16384;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn hex(text: &str) -> io::Result<u64> {
    u64::from_str_radix(
        text.strip_prefix("0x")
            .ok_or_else(|| invalid("Expected 0x address"))?,
        16,
    )
    .map_err(io::Error::other)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Read,
    Write,
    Instruction,
}

struct Record {
    ordinal: u64,
    instruction: u64,
    tid: u32,
    kind: Kind,
    width: u32,
    address: u64,
    pc: u64,
}

fn parse(line: &str) -> io::Result<Record> {
    let mut words = line.split_ascii_whitespace();
    let mut word = || words.next().ok_or_else(|| invalid("Truncated view record"));
    let ordinal = word()?.parse().map_err(io::Error::other)?;
    let instruction = word()?
        .strip_suffix(':')
        .ok_or_else(|| invalid("Missing instruction ordinal"))?
        .parse()
        .map_err(io::Error::other)?;
    let thread = word()?;
    let tid = thread
        .strip_prefix("W0.T")
        .unwrap_or(thread)
        .parse()
        .map_err(io::Error::other)?;
    let kind = match word()? {
        "read" => Kind::Read,
        "write" => Kind::Write,
        "ifetch" => Kind::Instruction,
        _ => return Err(invalid("Expected selected instruction or access record")),
    };
    let width = word()?.parse().map_err(io::Error::other)?;
    if width == 0 || word()? != "byte(s)" || word()? != "@" {
        return Err(invalid("Malformed view record extent"));
    }
    let address = hex(word()?)?;
    let pc = if kind == Kind::Instruction {
        address
    } else {
        if word()? != "by" || word()? != "PC" {
            return Err(invalid("Missing memory access PC"));
        }
        hex(word()?)?
    };
    Ok(Record {
        ordinal,
        instruction,
        tid,
        kind,
        width,
        address,
        pc,
    })
}

struct Fixture {
    tid: u32,
    width: u32,
    data: u64,
    loop_pc: u64,
    loop_end: u64,
    even: u64,
    odd: u64,
    expected: [usize; 5],
}

impl Fixture {
    fn read(path: &Path, loop_length: u64) -> io::Result<Self> {
        if !(1..=4096).contains(&loop_length) {
            return Err(invalid("Expected loop extent in 1–4096 bytes"));
        }
        let mut fields = BTreeMap::new();
        let file = File::open(path)?;
        if file.metadata()?.len() > 65536 {
            return Err(invalid("Fixture receipt exceeds byte limit"));
        }
        for line in BufReader::new(file).lines().take(256) {
            let line = line?;
            if let Some((key, value)) = line.split_once('=')
                && fields.insert(key.to_owned(), value.to_owned()).is_some()
            {
                return Err(invalid("Duplicate fixture field"));
            }
        }
        let value = |key| {
            fields
                .get(key)
                .map(String::as_str)
                .ok_or_else(|| invalid("Missing fixture field"))
        };
        let number = |key| value(key)?.parse::<u64>().map_err(io::Error::other);
        let addr = |key| hex(value(key)?);
        if value("schema")? != "gatekit-trace-fixture-v1"
            || number("actual_final")? != number("expected_final")?
            || number("actual_checksum")? != number("expected_checksum")?
        {
            return Err(invalid(
                "Fixture output did not verify final value and checksum",
            ));
        }
        let base = addr("loaded_image_base")?;
        let (loop_pc, even, odd) = (addr("loop_pc")?, addr("even_pc")?, addr("odd_pc")?);
        for (label, pc) in [("loop_rva", loop_pc), ("even_rva", even), ("odd_rva", odd)] {
            if base.checked_add(addr(label)?) != Some(pc) {
                return Err(invalid(
                    "Fixture RVA does not match the reported loaded address",
                ));
            }
        }
        let loop_end = loop_pc
            .checked_add(loop_length)
            .ok_or_else(|| invalid("Loop range overflow"))?;
        if [even, odd]
            .into_iter()
            .any(|pc| (loop_pc..loop_end).contains(&pc))
            || even == odd
        {
            return Err(invalid("Loop extent overlaps a branch entry"));
        }
        let mut expected = [1; 5];
        for (offset, key) in [
            "expected_loads",
            "expected_stores",
            "expected_even",
            "expected_odd",
        ]
        .into_iter()
        .enumerate()
        {
            expected[offset + 1] = usize::try_from(number(key)?).map_err(io::Error::other)?;
        }
        Ok(Self {
            tid: u32::try_from(number("thread_id")?).map_err(io::Error::other)?,
            width: u32::try_from(number("access_width")?).map_err(io::Error::other)?,
            data: addr("data_address")?,
            loop_pc,
            loop_end,
            even,
            odd,
            expected,
        })
    }

    fn classify(&self, record: &Record) -> io::Result<Option<usize>> {
        if record.tid != self.tid {
            return Ok(None);
        }
        if record.kind == Kind::Instruction {
            return Ok([self.loop_pc, self.even, self.odd]
                .into_iter()
                .zip([0, 3, 4])
                .find(|(pc, _)| *pc == record.pc)
                .map(|(_, index)| index));
        }
        if record.address != self.data || !(self.loop_pc..self.loop_end).contains(&record.pc) {
            return Ok(None);
        }
        if record.width != self.width {
            return Err(invalid("Unexpected access width within the fixture loop"));
        }
        Ok(Some(if record.kind == Kind::Read { 1 } else { 2 }))
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [fixture, selected, length] = args.as_slice() else {
        return Err(invalid(
            "Expected FIXTURE_RECEIPT SELECTED_VIEW_RECORDS LOOP_LENGTH_DECIMAL",
        ));
    };
    let fixture = Fixture::read(
        Path::new(fixture),
        length
            .to_str()
            .ok_or_else(|| invalid("Invalid loop length"))?
            .parse()
            .map_err(io::Error::other)?,
    )?;
    let mut previous = (0, 0);
    let mut counts = [0; 5];
    let mut events = Vec::new();
    let selected = File::open(selected)?;
    if selected.metadata()?.len() > 8 * 1024 * 1024 {
        return Err(invalid("Selected records exceed byte limit"));
    }
    for (index, line) in BufReader::new(selected).lines().enumerate() {
        if index >= MAX_RECORDS {
            return Err(invalid("Selected record limit exceeded"));
        }
        let record = parse(&line?)?;
        if record.ordinal <= previous.0 || record.instruction < previous.1 {
            return Err(invalid("View record ordinals are not ordered"));
        }
        previous = (record.ordinal, record.instruction);
        if let Some(kind) = fixture.classify(&record)? {
            counts[kind] += 1;
            events.push((kind, record));
        }
    }
    let labels = ["loop-entry", "read", "write", "even-entry", "odd-entry"];
    let matched = counts == fixture.expected;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "schema=gatekit-selected-drmemtrace-fixture-v1\nscope=selected-view-records-only\nthread_id={}\ncounts_match={matched}",
        fixture.tid
    )?;
    for (index, label) in labels.iter().enumerate() {
        writeln!(out, "{label}={}/{}", counts[index], fixture.expected[index])?;
    }
    writeln!(
        out,
        "event\trecord_ordinal\tinstruction_ordinal\ttid\tbytes\taddress\tpc"
    )?;
    for (kind, event) in events {
        writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t0x{:x}\t0x{:x}",
            labels[kind],
            event.ordinal,
            event.instruction,
            event.tid,
            event.width,
            event.address,
            event.pc
        )?;
    }
    if !matched {
        return Err(invalid(
            "Selected fixture counts differ from expected counts",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_exact_instruction_and_memory_scope() -> io::Result<()> {
        let fixture = Fixture {
            tid: 12,
            width: 8,
            data: 0x48,
            loop_pc: 0x100,
            loop_end: 0x140,
            even: 0x150,
            odd: 0x160,
            expected: [1, 2, 2, 1, 1],
        };
        for (line, expected) in [
            ("1 1: W0.T12 ifetch 2 byte(s) @ 0x100 push %r15", Some(0)),
            ("2 2: 12 read 8 byte(s) @ 0x48 by PC 0x13f", Some(1)),
            ("3 2: 12 write 8 byte(s) @ 0x48 by PC 0x101", Some(2)),
            ("4 3: W0.T12 ifetch 2 byte(s) @ 0x150", Some(3)),
            ("5 4: 12 ifetch 2 byte(s) @ 0x160", Some(4)),
            ("6 5: 12 write 8 byte(s) @ 0x48 by PC 0x140", None),
            ("7 6: 13 read 8 byte(s) @ 0x48 by PC 0x110", None),
        ] {
            assert_eq!(fixture.classify(&parse(line)?)?, expected);
        }
        assert!(
            fixture
                .classify(&parse("8 7: 12 write 4 byte(s) @ 0x48 by PC 0x110")?)
                .is_err()
        );
        assert!(parse("8 7: 12 write 8 byte(s) @ 0x48").is_err());
        Ok(())
    }
}
