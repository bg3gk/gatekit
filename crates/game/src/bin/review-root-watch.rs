use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, fs::File, io::Read, process::ExitCode};

const WATCH: &str = "Hardware watchpoint 3: -location *(void**)($owner+0x60)";
type Result<T> = std::result::Result<T, String>;

fn load(path: &std::ffi::OsStr) -> Result<(String, String)> {
    const LIMIT: u64 = 128 * 1024;
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("input exceeds 128 KiB".into());
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    // Windows debugger warnings are localized and can contain non-UTF-8 bytes.
    Ok((String::from_utf8_lossy(&bytes).into_owned(), digest))
}

fn fields(input: &str) -> Result<BTreeMap<&str, &str>> {
    let mut fields = BTreeMap::new();
    for line in input.lines() {
        let (key, value) = line.split_once('=').ok_or("invalid receipt field")?;
        if key.is_empty() || value.is_empty() || fields.insert(key, value).is_some() {
            return Err(format!("invalid or repeated field {key}"));
        }
    }
    Ok(fields)
}

fn required<'a>(fields: &BTreeMap<&str, &'a str>, key: &str) -> Result<&'a str> {
    fields
        .get(key)
        .copied()
        .ok_or_else(|| format!("missing {key}"))
}

fn number(value: &str) -> Result<u64> {
    value.parse().map_err(|_| format!("invalid number {value}"))
}

fn hex(value: &str) -> Result<u64> {
    let digits = value
        .strip_prefix("0x")
        .ok_or("missing hexadecimal prefix")?;
    u64::from_str_radix(digits, 16).map_err(|_| format!("invalid address {value}"))
}

fn line_index(lines: &[&str], matches: impl Fn(&str) -> bool, label: &str) -> Result<usize> {
    let mut found = lines.iter().enumerate().filter(|(_, line)| matches(line));
    let (index, _) = found.next().ok_or_else(|| format!("missing {label}"))?;
    if found.next().is_some() {
        return Err(format!("ambiguous {label}"));
    }
    Ok(index)
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [watch_path, session_path, identity_path] = args.as_slice() else {
        return Err("usage: review-root-watch GDB_LOG SESSION.game LOADER_IDENTITY".into());
    };
    let (watch, watch_digest) = load(watch_path)?;
    let (session, session_digest) = load(session_path)?;
    let (identity, identity_digest) = load(identity_path)?;
    let session = fields(&session)?;
    let identity = fields(&identity)?;
    let session_name = required(&session, "session")?;
    let pid = number(required(&session, "game_pid")?)?;
    let start = number(required(&session, "started_unix_ns")?)?;
    let launcher = number(required(&session, "launcher_pid")?)?;
    let renderer = required(&session, "renderer")?;
    let (base, size, build, expected_digest, expected_pid, expected_hits) = match renderer {
        "dx11" => (
            0x7ff746130000,
            106_647_552,
            "6fa3cd43e1ade63c49d7ab9d82231f6e60ff5fc906db62c1be76cd926f37af00",
            "98c1b8aa54edc13bad8716386dab3af47d989558c109b8d48dfe793f94680f29",
            24484,
            1,
        ),
        "vulkan" => (
            0x7ff6a0ff0000,
            109_309_952,
            "e37dacd2fe5e9b781e44de7220266b9228f23f52c20f73099e9facb2e62ecda0",
            "f652f213d6755873332a157b9bab916d58b1cb12cf8124df8fe9fa116a1795d2",
            25508,
            2,
        ),
        _ => return Err("no watch capture is registered for this renderer".into()),
    };
    if required(&session, "schema")? != "1"
        || required(&identity, "schema")? != "gatekit-loader-identity-v1"
        || required(&session, "record_complete")? != "true"
        || required(&identity, "entrypoint_rva_matches")? != "true"
        || required(&identity, "renderer")? != renderer
        || required(&session, "executable_sha256")? != build
        || required(&identity, "executable_sha256")? != build
        || required(&identity, "session")? != session_name
        || session_name != format!("gatekit-run-{start}-{launcher}")
        || number(required(&identity, "pid")?)? != pid
        || pid != expected_pid
        || number(required(&identity, "size_of_image")?)? != size
    {
        return Err("session and verified process identity do not match the capture".into());
    }
    let creation = number(required(&identity, "process_creation_filetime")?)?
        .checked_sub(116_444_736_000_000_000)
        .and_then(|ticks| ticks.checked_mul(100))
        .ok_or("process creation time is outside Unix nanosecond range")?;
    if !creation
        .checked_sub(start)
        .is_some_and(|delta| delta <= 60_000_000_000)
    {
        return Err("process creation does not fit the session launch window".into());
    }

    let lines: Vec<_> = watch.lines().collect();
    let armed = line_index(
        &lines,
        |line| line == WATCH,
        "owner-relative hardware watchpoint",
    )?;
    let hits: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| line.contains(" hit Hardware watchpoint ").then_some(index))
        .collect();
    let detach = line_index(
        &lines,
        |line| line.contains(" detached]"),
        "inferior detach",
    )?;
    if hits.len() != expected_hits
        || hits.iter().any(|hit| *hit <= armed || *hit >= detach)
        || lines[detach] != format!("[Inferior 1 (process {pid}) detached]")
        || lines[detach + 1..].iter().any(|line| !line.is_empty())
    {
        return Err(
            "hardware stop count, arming order or detach does not match the capture".into(),
        );
    }
    let (slot, armed_value) = lines[armed.checked_sub(1).ok_or("missing pre-arm sample")?]
        .split_once(':')
        .ok_or("missing pre-arm slot/value")?;
    let slot = hex(slot)?;
    let armed_value = hex(armed_value.trim())?;
    if slot < 0x60 || armed_value == 0 {
        return Err("invalid pre-arm sample".into());
    }
    let mut preceding = armed_value;
    let mut events = Vec::with_capacity(expected_hits);
    for (&hit, end) in hits
        .iter()
        .zip(hits.iter().copied().skip(1).chain([detach]))
    {
        let event = parse_event(&lines[hit..end], pid, base, size)?;
        if event.original != preceding
            || (event.replacement == 0) == (preceding == 0)
            || events
                .first()
                .is_some_and(|prior: &Event| prior.tid != event.tid)
        {
            return Err("pointer continuity, null transition or Windows thread disagrees".into());
        }
        preceding = event.replacement;
        events.push(event);
    }
    if watch_digest != expected_digest {
        return Err("watch log digest does not match the registered capture".into());
    }
    println!("schema=gatekit-root-write-observation-v1");
    println!(
        "session={session_name}\nrenderer={renderer}\nexecutable_sha256={build}\nwindows_pid={pid}\nwindows_tid={}",
        events[0].tid
    );
    println!(
        "watchpoint=hardware_data_write\nslot={slot:#x}\nowner_offset=0x60\nevent_count={expected_hits}"
    );
    for (index, event) in events.iter().enumerate() {
        let prefix = if expected_hits == 1 {
            String::new()
        } else {
            format!("event_{}_", index + 1)
        };
        println!(
            "{prefix}old_value={:#x}\n{prefix}new_value={:#x}\n{prefix}post_write_pc={:#x}\n{prefix}post_write_rva={:#x}",
            event.original, event.replacement, event.pc, event.rva
        );
    }
    println!("writer_instruction=unverified\nwatchpoint_hit_unix_ns=unavailable\ndetached=true");
    println!(
        "watch_sha256={watch_digest}\nsession_sha256={session_digest}\nidentity_sha256={identity_digest}"
    );
    Ok(())
}

struct Event {
    original: u64,
    replacement: u64,
    tid: u64,
    pc: u64,
    rva: u64,
}

fn parse_event(lines: &[&str], pid: u64, base: u64, size: u64) -> Result<Event> {
    let old = line_index(lines, |line| line.starts_with("Old value = "), "old value")?;
    let new = line_index(lines, |line| line.starts_with("New value = "), "new value")?;
    let instruction = line_index(
        lines,
        |line| line.starts_with("=> "),
        "post-write instruction",
    )?;
    if !(0 < old && old < new && new < instruction) || !lines[0].ends_with(&format!(" hit {WATCH}"))
    {
        return Err("invalid hardware stop".into());
    }
    let thread = lines[0]
        .strip_prefix("Thread ")
        .and_then(|line| line.split_whitespace().next())
        .ok_or("missing GDB thread number")?;
    let current = format!("[Current thread is {thread} (Thread {pid}.");
    let selection = unique_current(&lines[new + 1..instruction], &current)?;
    let tid = hex(selection
        .strip_suffix(")]")
        .ok_or("invalid Windows thread row")?)?;
    if tid == 0 {
        return Err("zero Windows TID".into());
    }
    let pc = hex(lines[instruction][3..]
        .split_whitespace()
        .next()
        .ok_or("missing stopped PC")?)?;
    let stop_pc = lines[new + 1..instruction]
        .iter()
        .find_map(|line| line.split_once(" in bg3!").map(|(pc, _)| pc))
        .ok_or("missing renderer stop frame")?;
    if hex(stop_pc)? != pc {
        return Err("stop frame and disassembly PCs disagree".into());
    }
    let rva = pc
        .checked_sub(base)
        .ok_or("stopped PC below renderer base")?;
    if rva >= size {
        return Err("stopped PC outside renderer image".into());
    }
    let original = hex(lines[old]
        .strip_prefix("Old value = (void *) ")
        .ok_or("invalid old value")?)?;
    let replacement = hex(lines[new]
        .strip_prefix("New value = (void *) ")
        .ok_or("invalid new value")?)?;
    Ok(Event {
        original,
        replacement,
        tid,
        pc,
        rva,
    })
}

fn unique_current<'a>(lines: &[&'a str], prefix: &str) -> Result<&'a str> {
    let index = line_index(
        lines,
        |line| line.starts_with(prefix),
        "selected Windows thread",
    )?;
    Ok(&lines[index][prefix.len()..])
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("review-root-watch: {error}");
            ExitCode::FAILURE
        }
    }
}
