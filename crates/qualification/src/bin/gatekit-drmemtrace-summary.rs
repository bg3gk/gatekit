use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::{self, BufRead, BufReader, Write},
    ops::Range,
    path::Path,
};

const MAX_UNIQUE: usize = 262_144;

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
    Instruction,
    Read,
    Write,
}

impl Kind {
    fn index(self) -> usize {
        self as usize
    }
}

fn event(line: &str) -> io::Result<Option<(Kind, u64)>> {
    let mut tokens = line.split_ascii_whitespace();
    let [Some(record), Some(instruction), Some(thread), Some(kind)] =
        std::array::from_fn(|_| tokens.next())
    else {
        return Ok(None);
    };
    let kind = match kind {
        "ifetch" => Kind::Instruction,
        "read" => Kind::Read,
        "write" => Kind::Write,
        _ => return Ok(None),
    };
    let thread = thread
        .split_once(".T")
        .filter(|(workload, _)| {
            workload
                .strip_prefix('W')
                .is_some_and(|value| value.parse::<u32>().is_ok())
        })
        .map_or(thread, |(_, tid)| tid);
    let need = || invalid("Malformed supported DynamoRIO view record");
    if record.parse::<u64>().is_err()
        || instruction
            .strip_suffix(':')
            .is_none_or(|value| value.parse::<u64>().is_err())
        || thread.parse::<u32>().is_err()
        || tokens
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            .is_none_or(|width| width == 0)
        || tokens.next() != Some("byte(s)")
        || tokens.next() != Some("@")
    {
        return Err(need());
    }
    let address = hex(tokens.next().ok_or_else(need)?)?;
    if kind == Kind::Instruction {
        return Ok(Some((kind, address)));
    }
    if tokens.next() != Some("by") || tokens.next() != Some("PC") {
        return Err(need());
    }
    Ok(Some((kind, hex(tokens.next().ok_or_else(need)?)?)))
}

#[derive(Default)]
struct Summary {
    total: [u64; 3],
    selected: [u64; 3],
    skipped: u64,
    unranked: u64,
    locations: BTreeMap<u64, [u64; 3]>,
}

fn summarize(input: impl BufRead, image: &Range<u64>) -> io::Result<Summary> {
    let mut summary = Summary::default();
    for line in input.lines() {
        let line = line?;
        let Some((kind, pc)) = event(&line)? else {
            summary.skipped += 1;
            continue;
        };
        let kind = kind.index();
        summary.total[kind] += 1;
        if !image.contains(&pc) {
            continue;
        }
        summary.selected[kind] += 1;
        let rva = pc - image.start;
        if summary.locations.len() < MAX_UNIQUE || summary.locations.contains_key(&rva) {
            summary.locations.entry(rva).or_default()[kind] += 1;
        } else {
            summary.unranked += 1;
        }
    }
    if summary.total == [0; 3] {
        return Err(invalid("No instruction or access records in retained view"));
    }
    Ok(summary)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [view, base, end, rest @ ..] = args.as_slice() else {
        return Err(invalid("Expected VIEW BASE_HEX END_EXCLUSIVE_HEX [TOP]"));
    };
    let limit: usize = match rest {
        [] => 20,
        [top] => top
            .to_str()
            .ok_or_else(|| invalid("Invalid ranking limit"))?
            .parse()
            .map_err(io::Error::other)?,
        _ => return Err(invalid("Expected at most one ranking limit")),
    };
    if !(1..=200).contains(&limit) {
        return Err(invalid("Expected ranking limit 1–200"));
    }
    let address = |value: &std::ffi::OsStr| {
        hex(value
            .to_str()
            .ok_or_else(|| invalid("Non-Unicode address"))?)
    };
    let image = address(base)?..address(end)?;
    if image.is_empty() || image.end - image.start > u64::from(u32::MAX) {
        return Err(invalid(
            "Expected a nonempty primary-image PE address range",
        ));
    }
    let summary = summarize(BufReader::new(File::open(Path::new(view))?), &image)?;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "schema=gatekit-drmemtrace-view-summary-v1\nscope=retained-view-records-only\ncoverage=unknown\nimage_base_supplied=0x{:x}\nimage_end_exclusive_supplied=0x{:x}\nskipped_view_lines={}\nmain_unique_ranked_pcs={}\nmain_records_unranked={}",
        image.start,
        image.end,
        summary.skipped,
        summary.locations.len(),
        summary.unranked
    )?;
    // The textual view uses `ifetch` for both fetched and non-fetched instruction records.
    for (index, name) in ["instruction_view", "read", "write"].iter().enumerate() {
        writeln!(
            out,
            "{name}_total={}\n{name}_main={}\n{name}_outside_main={}",
            summary.total[index],
            summary.selected[index],
            summary.total[index] - summary.selected[index]
        )?;
    }
    let mut ranked: Vec<_> = summary.locations.into_iter().collect();
    ranked.sort_unstable_by_key(|(rva, counts)| {
        (std::cmp::Reverse(counts.iter().sum::<u64>()), *rva)
    });
    writeln!(out, "rva\tinstruction_view\tread_by_pc\twrite_by_pc")?;
    for (rva, [fetch, read, write]) in ranked.into_iter().take(limit) {
        writeln!(out, "0x{rva:x}\t{fetch}\t{read}\t{write}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_by_instruction_pc_not_data_address() -> io::Result<()> {
        let data = concat!(
            "Output format:\n",
            "1 1: W0.T2 ifetch 4 byte(s) @ 0x1008 nop\n",
            "2 1: 2 read 8 byte(s) @ 0x4000 by PC 0x1008\n",
            "3 2: 2 write 8 byte(s) @ 0x1008 by PC 0x2000\n"
        );
        let summary = summarize(data.as_bytes(), &(0x1000..0x2000))?;
        assert_eq!(summary.total, [1, 1, 1]);
        assert_eq!(summary.selected, [1, 1, 0]);
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.locations[&8], [1, 1, 0]);
        assert!(event("4 3: 2 write 8 byte(s) @ 0x1000 without PC").is_err());
        Ok(())
    }
}
