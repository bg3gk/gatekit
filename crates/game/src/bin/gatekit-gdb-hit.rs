use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

const STOCK: &str = include_str!("../../../session/fixtures/stock-bin-27290467.sha256");
const EPOCH_FILETIME: u64 = 116_444_736_000_000_000;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn hex(value: &str) -> Option<u64> {
    if value.is_empty() || value.len() > 16 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(value, 16).ok()
}

fn address(value: &str) -> Option<u64> {
    hex(value.strip_prefix("0x")?)
}

fn record(path: &Path, max: u64) -> io::Result<String> {
    let mut data = String::new();
    File::open(path)?.take(max + 1).read_to_string(&mut data)?;
    if data.len() as u64 > max {
        return Err(invalid("Evidence exceeds input limit"));
    }
    Ok(data)
}

struct Game<'a> {
    session: &'a str,
    renderer: &'a str,
    digest: &'a str,
    pid: u32,
    started: u64,
}

fn game(text: &str) -> io::Result<Game<'_>> {
    let mut fields = BTreeMap::new();
    for line in text.lines() {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| invalid("Malformed workspace game record"))?;
        if fields.insert(key, value).is_some() {
            return Err(invalid("Duplicate workspace game field"));
        }
    }
    let get = |key| {
        fields
            .get(key)
            .copied()
            .ok_or_else(|| invalid("Missing workspace game field"))
    };
    let session = get("session")?;
    if get("schema")? != "1"
        || text.lines().last() != Some("record_complete=true")
        || session.is_empty()
        || session.len() > 96
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        return Err(invalid("Incomplete or invalid workspace game record"));
    }
    let renderer = get("renderer")?;
    let image = match renderer {
        "dx11" => "bg3_dx11.exe",
        "vulkan" => "bg3.exe",
        _ => return Err(invalid("Unsupported renderer")),
    };
    let digest = get("executable_sha256")?;
    if !STOCK
        .lines()
        .any(|line| line.split_once(' ') == Some((digest, image)))
    {
        return Err(invalid(
            "Game record is absent from the stock build manifest",
        ));
    }
    let pid = get("game_pid")?
        .parse()
        .ok()
        .filter(|pid| *pid != 0)
        .ok_or_else(|| invalid("Invalid game PID"))?;
    let started = get("started_unix_ns")?
        .parse()
        .ok()
        .filter(|time| *time != 0)
        .ok_or_else(|| invalid("Invalid game launch time"))?;
    Ok(Game {
        session,
        renderer,
        digest,
        pid,
        started,
    })
}

struct Hit {
    tid: u32,
    frames: Vec<Option<u64>>,
}

fn parse_hit(text: &str, pid: u32, selected: u64) -> io::Result<Hit> {
    let mut hardware_index = None;
    let mut hit_thread = None;
    let mut tid = None;
    let mut frames = Vec::new();
    let mut detached = false;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Hardware assisted breakpoint ") {
            let (index, pc) = rest
                .split_once(" at ")
                .ok_or_else(|| invalid("Malformed hardware breakpoint declaration"))?;
            let index: u32 = index
                .parse()
                .map_err(|_| invalid("Invalid breakpoint index"))?;
            if detached || hardware_index.replace(index).is_some() || address(pc) != Some(selected)
            {
                return Err(invalid(
                    "Hardware breakpoint declaration did not uniquely match the target",
                ));
            }
        } else if let Some((thread, rest)) = line
            .strip_prefix("Thread ")
            .and_then(|line| line.split_once(" hit Temporary breakpoint "))
        {
            let (index, pc) = rest
                .split_once(", ")
                .ok_or_else(|| invalid("Malformed temporary breakpoint hit"))?;
            let index: u32 = index
                .parse()
                .map_err(|_| invalid("Invalid hit breakpoint index"))?;
            let thread: u32 = thread
                .parse()
                .map_err(|_| invalid("Invalid GDB thread index"))?;
            if detached
                || hit_thread.replace(thread).is_some()
                || Some(index) != hardware_index
                || pc.split_ascii_whitespace().next().and_then(address) != Some(selected)
            {
                return Err(invalid(
                    "Hit did not uniquely match the declared hardware breakpoint",
                ));
            }
        } else if let Some(rest) = line.strip_prefix("[Current thread is ") {
            let (thread, os) = rest
                .split_once(" (Thread ")
                .ok_or_else(|| invalid("Malformed thread evidence"))?;
            let (owner, id) = os
                .strip_suffix(")]")
                .and_then(|os| os.split_once('.'))
                .ok_or_else(|| invalid("Missing Win32 thread evidence"))?;
            let owner: u32 = owner.parse().map_err(|_| invalid("Invalid thread PID"))?;
            let id = address(id)
                .and_then(|id| u32::try_from(id).ok())
                .filter(|id| *id != 0)
                .ok_or_else(|| invalid("Invalid Win32 thread ID"))?;
            if detached
                || owner != pid
                || thread.parse::<u32>().ok() != hit_thread
                || hit_thread.is_none()
                || tid.replace(id).is_some()
            {
                return Err(invalid(
                    "Current thread evidence does not match the controlled hit",
                ));
            }
        } else if let Some(frame) = line.strip_prefix('#') {
            let mut fields = frame.split_ascii_whitespace();
            let index = fields.next().and_then(|value| value.parse::<usize>().ok());
            if detached || tid.is_none() || index != Some(frames.len()) || frames.len() >= 128 {
                return Err(invalid("Invalid or excessive GDB frame sequence"));
            }
            frames.push(fields.next().and_then(address));
        } else if let Some(rest) = line
            .strip_prefix("[Inferior ")
            .and_then(|line| line.strip_suffix(") detached]"))
        {
            let owner = rest
                .split_once(" (process ")
                .and_then(|(_, owner)| owner.parse().ok());
            if detached || owner != Some(pid) || frames.first() != Some(&Some(selected)) {
                return Err(invalid(
                    "Detach or first frame does not match the captured target",
                ));
            }
            detached = true;
        }
    }
    if !detached {
        return Err(invalid("Missing matching GDB detach receipt"));
    }
    Ok(Hit {
        tid: tid.expect("matched detach requires a captured frame"),
        frames,
    })
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [
        log,
        session,
        base,
        size,
        target,
        creation,
        window_start,
        window_end,
    ] = args.as_slice()
    else {
        return Err(invalid(
            "Expected LOG GAME BASE_HEX SIZE_DEC RVA_HEX CREATION_FILETIME WINDOW_START_UNIX_NS WINDOW_END_UNIX_NS",
        ));
    };
    let parse_address = |raw: &std::ffi::OsStr| {
        raw.to_str()
            .and_then(|value| hex(value.strip_prefix("0x").unwrap_or(value)))
            .ok_or_else(|| invalid("Invalid hexadecimal argument"))
    };
    let decimal = |raw: &std::ffi::OsStr| {
        raw.to_str()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| invalid("Invalid decimal argument"))
    };
    let (base, size, target) = (parse_address(base)?, decimal(size)?, parse_address(target)?);
    let (creation, window_start, window_end) = (
        decimal(creation)?,
        decimal(window_start)?,
        decimal(window_end)?,
    );
    let selected = base
        .checked_add(target)
        .filter(|_| {
            target < size
                && base != 0
                && size <= u64::from(u32::MAX)
                && base.checked_add(size).is_some()
        })
        .ok_or_else(|| invalid("Target is outside the supplied renderer mapping"))?;
    let game_text = record(Path::new(session), 4096)?;
    let game = game(&game_text)?;
    let created = creation
        .checked_sub(EPOCH_FILETIME)
        .and_then(|time| time.checked_mul(100))
        .filter(|time| *time >= game.started && *time - game.started <= 10_000_000_000)
        .ok_or_else(|| invalid("Process creation does not match the game launch interval"))?;
    if window_start < created
        || window_end <= window_start
        || window_end - window_start > 60_000_000_000
    {
        return Err(invalid(
            "Expected a caller-supplied post-launch capture window of at most 60 seconds",
        ));
    }
    let raw = record(Path::new(log), 65536)?;
    let hit = parse_hit(&raw, game.pid, selected)?;
    let mut out = io::stdout().lock();
    writeln!(
        out,
        "schema=gatekit-gdb-hardware-hit-v1\nsession={}\nrenderer={}\npid={}\nthread_id={}\nexecutable_sha256={}\nprocess_creation_filetime={creation}\nraw_gdb_sha256={:x}\ngame_record_sha256={:x}\nloaded_base_supplied=0x{base:x}\nloaded_size_supplied={size}\nwindow_start_unix_ns_supplied={window_start}\nwindow_end_unix_ns_supplied={window_end}\nevent_time=unknown\ntarget_rva=0x{target:x}\nscope=one-controlled-hardware-hit\ndetached=true\nframe\tlocation",
        game.session,
        game.renderer,
        game.pid,
        hit.tid,
        game.digest,
        Sha256::digest(raw.as_bytes()),
        Sha256::digest(game_text.as_bytes())
    )?;
    for (index, frame) in hit.frames.into_iter().enumerate() {
        if let Some(rva) = frame
            .and_then(|pc| pc.checked_sub(base))
            .filter(|rva| *rva < size)
        {
            writeln!(out, "{index}\tsampled-frame.{}.{rva:08x}", game.digest)?;
        } else {
            writeln!(out, "{index}\t?")?;
        }
    }
    writeln!(out, "tail\t?")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "Hardware assisted breakpoint 1 at 0x1200\nThread 41 hit Temporary breakpoint 1, 0x1200 in WrongSymbol ()\n[Current thread is 41 (Thread 23.0x12)]\n#0  0x01200 in WrongSymbol ()\n#1  0xff23 in ?? ()\n#2  ?? ()\n[Inferior 1 (process 23) detached]\n";

    #[test]
    fn accepts_exact_hardware_hit_and_leaves_unknown_addresses() -> io::Result<()> {
        let hit = parse_hit(LOG, 23, 0x1200)?;
        assert_eq!(hit.tid, 18);
        assert_eq!(hit.frames, [Some(0x1200), Some(0xff23), None]);
        Ok(())
    }

    #[test]
    fn rejects_unbound_or_incomplete_evidence() {
        assert!(parse_hit(LOG, 24, 0x1200).is_err());
        assert!(parse_hit(LOG, 23, 0x2000).is_err());
        for fragment in [
            "Hardware assisted breakpoint 1 at 0x1200\n",
            "[Inferior 1 (process 23) detached]\n",
            " hit Temporary",
            "#0 ",
        ] {
            assert!(parse_hit(&LOG.replace(fragment, ""), 23, 0x1200).is_err());
        }
    }
}
