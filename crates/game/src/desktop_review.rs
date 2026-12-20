//! Review a bounded observer trace without opening any game or desktop handles.
use std::{
    fmt,
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    path::Path,
};

const HEADER: &str = "phase\tunix_ms\telapsed_us\tstation\tthread_desktop\tinput_before\tinput_after\tforeground_hwnd\tforeground_pid\tforeground_tid\tcursor_x\tcursor_y\tclip_left\tclip_top\tclip_right\tclip_bottom\tlast_input_tick";

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[derive(Default)]
struct Summary {
    rows: usize,
    incomplete: usize,
    foreground_changes: usize,
    game_foreground: usize,
    desktop_changes: usize,
    cursor_changes: usize,
    clip_changes: usize,
    input_tick_changes: usize,
    first_ms: u64,
    last_ms: u64,
    span_us: u64,
    longest_gap_us: u64,
    ended: bool,
}

impl Summary {
    fn verdict(&self, minimum_us: u64, max_gap_us: u64) -> &'static str {
        if self.game_foreground
            + self.foreground_changes
            + self.desktop_changes
            + self.cursor_changes
            + self.clip_changes
            + self.input_tick_changes
            > 0
        {
            "observed change or game foreground"
        } else if !self.ended
            || self.rows < 2
            || self.incomplete != 0
            || self.span_us < minimum_us
            || self.longest_gap_us > max_gap_us
        {
            "incomplete interval"
        } else {
            "stable at sampled times"
        }
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "UTC epoch milliseconds {} through {}",
            self.first_ms, self.last_ms
        )?;
        writeln!(
            f,
            "{} rows, {} incomplete; span {} us; largest sample spacing {} us; end row {}",
            self.rows, self.incomplete, self.span_us, self.longest_gap_us, self.ended
        )?;
        write!(
            f,
            "Game foreground samples {}, foreground changes {}, desktop changes {}, cursor changes {}, clip changes {}, last-input tick changes {}",
            self.game_foreground,
            self.foreground_changes,
            self.desktop_changes,
            self.cursor_changes,
            self.clip_changes,
            self.input_tick_changes
        )
    }
}

fn summarize(reader: impl BufRead, pid: u32) -> io::Result<Summary> {
    let mut lines = reader.lines();
    if lines.next().transpose()?.as_deref() != Some(HEADER) {
        return Err(invalid("Unexpected input-observer header"));
    }
    let mut result = Summary::default();
    let mut previous: Option<String> = None;
    let mut first_us = 0;
    let mut last_us = 0;
    for line in lines {
        let line = line?;
        let row: Vec<_> = line.split('\t').collect();
        if matches!(row.first(), Some(&"gap" | &"error")) && row.len() == 3 {
            result.incomplete += 1;
            continue;
        }
        if row.len() != 17 || result.ended {
            return Err(invalid("Unexpected input-observer row"));
        }
        let first = previous.is_none();
        match (row[0], first) {
            ("start", true) | ("sample", false) => (),
            ("end", false) => result.ended = true,
            _ => return Err(invalid("Unexpected sample phase")),
        }
        let parse = |i: usize| {
            row[i]
                .parse::<u64>()
                .map_err(|_| invalid("Malformed sample time or identity"))
        };
        let ms = parse(1)?;
        let us = parse(2)?;
        let owner = parse(8)?;
        let thread = parse(9)?;
        let hwnd = row[7]
            .strip_prefix("0x")
            .and_then(|v| u64::from_str_radix(v, 16).ok())
            .ok_or_else(|| invalid("Malformed foreground window handle"))?;
        for field in &row[10..16] {
            field
                .parse::<i32>()
                .map_err(|_| invalid("Malformed cursor or clip coordinate"))?;
        }
        row[16]
            .parse::<u32>()
            .map_err(|_| invalid("Malformed input tick"))?;
        if row[3..7].contains(&"")
            || row[4] != row[5]
            || row[5] != row[6]
            || hwnd == 0
            || owner == 0
            || thread == 0
        {
            result.incomplete += 1;
        }
        if owner == u64::from(pid) {
            result.game_foreground += 1;
        }
        if let Some(old) = &previous {
            let old: Vec<_> = old.split('\t').collect();
            if us < last_us || ms < result.last_ms {
                return Err(invalid("Sample clock moved backwards"));
            }
            result.longest_gap_us = result.longest_gap_us.max(us - last_us);
            result.desktop_changes += usize::from(row[3..7] != old[3..7]);
            result.foreground_changes += usize::from(row[7..10] != old[7..10]);
            result.cursor_changes += usize::from(row[10..12] != old[10..12]);
            result.clip_changes += usize::from(row[12..16] != old[12..16]);
            result.input_tick_changes += usize::from(row[16] != old[16]);
        } else {
            result.first_ms = ms;
            first_us = us;
        }
        result.rows += 1;
        result.last_ms = ms;
        result.span_us = us - first_us;
        last_us = us;
        previous = Some(line);
    }
    Ok(result)
}

pub fn run(path: &Path, pid: u32, minimum_ms: u64, maximum_gap_ms: u64) -> io::Result<()> {
    if pid == 0 || minimum_ms == 0 || maximum_gap_ms == 0 {
        return Err(invalid("Expected positive PID and timing bounds"));
    }
    let to_us = |ms: u64| {
        ms.checked_mul(1000)
            .ok_or_else(|| invalid("Timing bound too large"))
    };
    let summary = summarize(BufReader::new(File::open(path)?), pid)?;
    let verdict = summary.verdict(to_us(minimum_ms)?, to_us(maximum_gap_ms)?);
    println!("{summary}\nReview: {verdict}. Changes have no causal attribution.");
    if verdict == "stable at sampled times" {
        Ok(())
    } else {
        Err(io::Error::other(verdict))
    }
}

// Carry the nearest sample before launch through the first sample after exit.
// This preserves endpoint transitions and any evidence gaps between them.
fn session_samples(reader: impl BufRead, first: u64, last: u64) -> io::Result<Vec<u8>> {
    let mut lines = reader.lines();
    if lines.next().transpose()?.as_deref() != Some(HEADER) {
        return Err(invalid("Unexpected observer header"));
    }
    let mut selected = Vec::new();
    writeln!(selected, "{HEADER}")?;
    let mut prior = None;
    let mut active = false;
    let mut pending_gap = false;
    let mut previous_time = 0;
    for line in lines {
        let line = line?;
        let (phase, payload) = line
            .split_once('\t')
            .ok_or_else(|| invalid("Invalid observer row"))?;
        if matches!(phase, "error" | "gap") {
            if active {
                writeln!(selected, "{line}")?;
            } else {
                pending_gap = true;
            }
            continue;
        }
        if !matches!(phase, "start" | "sample" | "end") {
            return Err(invalid("Unexpected observer phase"));
        }
        let ms = payload
            .split('\t')
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| invalid("Missing sample time"))?;
        if ms < previous_time {
            return Err(invalid("Sample clock moved backwards"));
        }
        previous_time = ms;
        if ms <= first {
            prior = Some(payload.to_owned());
            pending_gap = false;
            continue;
        }
        if !active {
            let prior = prior
                .take()
                .ok_or_else(|| invalid("Monitor began after the renderer session"))?;
            writeln!(selected, "start\t{prior}")?;
            if pending_gap {
                writeln!(selected, "gap\t0\tIncomplete sample at session boundary")?;
            }
            active = true;
        }
        if ms >= last {
            writeln!(selected, "end\t{payload}")?;
            return Ok(selected);
        }
        writeln!(selected, "sample\t{payload}")?;
    }
    Err(invalid(
        "Monitor did not cover the end of the renderer session",
    ))
}

fn field<'a>(record: &'a str, key: &str) -> io::Result<&'a str> {
    let mut matches = record
        .lines()
        .filter_map(|s| s.split_once('='))
        .filter(|(k, _)| *k == key);
    let (_, value) = matches
        .next()
        .ok_or_else(|| invalid("Missing session field"))?;
    if matches.next().is_some() {
        return Err(invalid("Duplicate session field"));
    }
    Ok(value)
}

pub fn session(trace: &Path, game: &Path, maximum_gap_ms: u64) -> io::Result<()> {
    if game.extension().and_then(|ext| ext.to_str()) != Some("game") || maximum_gap_ms == 0 {
        return Err(invalid(
            "Supply a completed private .game session and positive maximum sample gap",
        ));
    }
    let opened = fs::read_to_string(game)?;
    let ended = fs::read_to_string(game.with_extension("exit"))?;
    if !opened.ends_with("record_complete=true\n") || !ended.ends_with("record_complete=true\n") {
        return Err(invalid("Incomplete session records"));
    }
    for key in [
        "session",
        "renderer",
        "executable_sha256",
        "game_pid",
        "launcher_pid",
        "started_unix_ns",
    ] {
        if field(&opened, key)? != field(&ended, key)? {
            return Err(invalid("Renderer session records disagree"));
        }
    }
    let id = field(&opened, "session")?;
    if game.file_stem().and_then(|v| v.to_str()) != Some(id) {
        return Err(invalid("Session identity disagrees with filename"));
    }
    let pid = field(&opened, "game_pid")?
        .parse::<u32>()
        .map_err(|_| invalid("Invalid game PID"))?;
    let begin = field(&opened, "started_unix_ns")?
        .parse::<u64>()
        .map_err(|_| invalid("Invalid start time"))?;
    let end = field(&ended, "ended_unix_ns")?
        .parse::<u64>()
        .map_err(|_| invalid("Invalid end time"))?;
    if end <= begin || pid == 0 {
        return Err(invalid("Invalid renderer interval"));
    }
    let samples = session_samples(
        BufReader::new(File::open(trace)?),
        begin / 1_000_000,
        end.div_ceil(1_000_000),
    )?;
    let summary = summarize(samples.as_slice(), pid)?;
    let gap_us = maximum_gap_ms
        .checked_mul(1000)
        .ok_or_else(|| invalid("Timing bound too large"))?;
    // UTC timestamps have millisecond resolution; the first and last rows bracket
    // the session in that clock. Spacing and gap rejection use monotonic time.
    let verdict = summary.verdict(1, gap_us);
    println!(
        "Session {id} PID {pid}; launch record {begin} ns, exit record {end} ns\n{summary}\nReview: {verdict}. Changes have no causal attribution."
    );
    if verdict == "stable at sampled times" {
        Ok(())
    } else {
        Err(io::Error::other(verdict))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_samples_and_short_intervals_do_not_qualify() {
        let trace = |end, gap, cursor| {
            format!(
                "{HEADER}\nstart\t10\t0\ts\td\td\td\t0x2\t9\t4\t0\t0\t0\t0\t20\t30\t7\n{gap}{end}\t20\t10000\ts\td\td\td\t0x2\t9\t4\t{cursor}\t0\t0\t0\t20\t30\t7\n"
            )
        };
        let review = |text: String| summarize(text.as_bytes(), 8).unwrap();
        assert_eq!(
            review(trace("end", "", "0")).verdict(10000, 10000),
            "stable at sampled times"
        );
        assert_eq!(
            review(trace("sample", "", "0")).verdict(10000, 10000),
            "incomplete interval"
        );
        assert_eq!(
            review(trace("end", "gap\t12\tfailed\n", "0")).verdict(10000, 10000),
            "incomplete interval"
        );
        assert_eq!(
            review(trace("end", "", "0")).verdict(20000, 10000),
            "incomplete interval"
        );
        assert_eq!(
            review(trace("end", "", "0")).verdict(10000, 9999),
            "incomplete interval"
        );
        assert_eq!(
            review(trace("end", "", "1")).verdict(10000, 10000),
            "observed change or game foreground"
        );
    }

    #[test]
    fn private_session_includes_both_neighboring_samples() {
        let mut source = format!("{HEADER}\n");
        for ms in [10, 20, 30, 40, 50] {
            let phase = match ms {
                10 => "start",
                50 => "end",
                _ => "sample",
            };
            let x = u32::from(ms == 50);
            source.push_str(&format!(
                "{phase}\t{ms}\t{}\ts\td\td\td\t0x2\t9\t4\t{x}\t0\t0\t0\t20\t30\t7\n",
                ms * 1000
            ));
        }
        let clipped = session_samples(source.as_bytes(), 23, 38).unwrap();
        let data = summarize(clipped.as_slice(), 8).unwrap();
        assert_eq!(
            (data.rows, data.first_ms, data.last_ms, data.cursor_changes),
            (3, 20, 40, 0)
        );
        assert!(session_samples(source.as_bytes(), 3, 38).is_err());
        assert!(session_samples(source.as_bytes(), 23, 51).is_err());
    }
}
