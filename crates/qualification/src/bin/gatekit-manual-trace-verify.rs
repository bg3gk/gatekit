//! Verify two separately saved capture windows in one owned fixture process.

use gatekit_qualification::trace_encoding::visit;
use std::{
    env, fs,
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [runner, client, fixture, output, flags @ ..] = args.as_slice() else {
        return Err(io::Error::other(
            "Expected DRRUN CLIENT FIXTURE NEW_OUTPUT_DIRECTORY [--attach] [--disk-budget] [--packed] [--targeted] [--ab]",
        ));
    };
    let mut attach = false;
    let mut disk_budget = false;
    let mut packed = false;
    let mut targeted = false;
    let mut ab = false;
    for flag in flags {
        match flag.to_str() {
            Some("--attach") => attach = true,
            Some("--disk-budget") => disk_budget = true,
            Some("--packed") => packed = true,
            Some("--targeted") => targeted = true,
            Some("--ab") => ab = true,
            _ => return Err(io::Error::other("Unknown trace fixture option")),
        }
    }
    if ab && disk_budget {
        return Err(io::Error::other(
            "A/B qualification requires uncapped test windows",
        ));
    }
    let windows = if ab {
        (1..=3)
            .flat_map(|pair| [format!("control-{pair}"), format!("action-{pair}")])
            .collect::<Vec<_>>()
    } else {
        vec!["first".to_owned(), "second".to_owned()]
    };
    let output = env::current_dir()?.join(output);
    fs::create_dir(&output)?;
    let log = output.join("tracer.log");
    let phases = output.join("fixture.txt");
    let pidfile = output.join("child.pid");
    let mut launch = if attach {
        let mut command = Command::new(fixture);
        command.env("DYNAMORIO_CONFIGDIR", &output);
        command
    } else {
        let mut command = Command::new(runner);
        command
            .env("DYNAMORIO_CONFIGDIR", &output)
            .args(["-s", "60", "-pidfile"])
            .arg(&pidfile)
            .args([
                "-ops",
                "-no_follow_children -msgbox_mask 0 -stderr_mask 15",
                "-c",
            ])
            .arg(client)
            .arg("-outdir")
            .arg(&output);
        client_options(&mut command, fixture, disk_budget, packed, targeted);
        command.arg("--").arg(fixture);
        command
    };
    let mut child = launch
        .arg(if ab { "--ab-windows" } else { "--two-windows" })
        .stdin(Stdio::piped())
        .stdout(fs::File::create_new(&phases)?)
        .stderr(fs::File::create_new(&log)?)
        .spawn()?;
    let result: io::Result<()> = (|| {
        await_line(&mut child, &phases, &format!("phase={}-ready", windows[0]))?;
        let pid = if attach {
            let pid = child.id().to_string();
            let mut command = Command::new(runner);
            command
                .env("DYNAMORIO_CONFIGDIR", &output)
                .args([
                    "-attach",
                    &pid,
                    "-no_wait",
                    "-ops",
                    "-no_follow_children -msgbox_mask 0 -stderr_mask 15",
                    "-c",
                ])
                .arg(client)
                .arg("-outdir")
                .arg(&output);
            client_options(&mut command, fixture, disk_budget, packed, targeted);
            let status = command.status()?;
            if !status.success() {
                return Err(io::Error::other(format!("Fixture attach exited {status}")));
            }
            pid
        } else {
            fs::read_to_string(&pidfile)?
        };
        let receipt = await_line(&mut child, &log, "gatekit_trace=ready ")?;
        let schema = if packed {
            "gatekit-instruction-delta"
        } else {
            "gatekit-instruction"
        };
        let scope = if targeted { "targeted" } else { "full" };
        if receipt
            != format!(
                "gatekit_trace=ready schema={schema} scope={scope} pid={}",
                pid.trim()
            )
        {
            return Err(io::Error::other(format!(
                "Unexpected trace client receipt: {receipt}"
            )));
        }
        for (window, label) in windows.iter().enumerate() {
            control(Path::new(runner), &output, pid.trim(), "1")?;
            await_line(
                &mut child,
                &log,
                &format!("gatekit_trace=started window={window} "),
            )?;
            advance(&mut child)?;
            await_line(&mut child, &phases, &format!("phase={label}-complete"))?;
            control(Path::new(runner), &output, pid.trim(), "2")?;
            await_line(
                &mut child,
                &log,
                &format!("gatekit_trace=stopped window={window} "),
            )?;
            if disk_budget {
                verify_disk_budget(&output, &log, window, packed)?;
            } else {
                let receipt = fs::read_to_string(&phases)?;
                let receipt = receipt
                    .split_once(&format!("phase={label}-ready"))
                    .and_then(|(_, rest)| rest.split_once(&format!("phase={label}-complete")))
                    .ok_or_else(|| io::Error::other("Fixture phase receipt is missing"))?
                    .0;
                verify(&output, window, receipt, pid.trim(), packed)?;
            }
            if targeted {
                verify_scope(&output, &log, window, packed)?;
            }
            advance(&mut child)?;
            if let Some(next) = windows.get(window + 1) {
                await_line(&mut child, &phases, &format!("phase={next}-ready"))?;
            }
        }
        Ok(())
    })();
    drop(child.stdin.take());
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(io::Error::other(format!("Fixture exited {status}")));
    }
    if ab {
        verify_ab(&output, &phases)?;
    }
    Ok(())
}

fn verify_ab(output: &Path, phases: &Path) -> io::Result<()> {
    let receipt = fs::read_to_string(phases)?;
    let action_pc = receipt
        .lines()
        .find_map(|line| line.strip_prefix("action_pc="))
        .ok_or_else(|| io::Error::other("Missing fixture action address"))?;
    let ab = env::current_exe()?.with_file_name("gatekit-trace-ab.exe");
    let report = Command::new(ab)
        .arg(output)
        .args(["0:1", "2:3", "4:5"])
        .output()?;
    if !report.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&report.stderr).into_owned(),
        ));
    }
    let body = String::from_utf8(report.stdout).map_err(io::Error::other)?;
    let action = body
        .lines()
        .find(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            fields.len() == 9
                && fields[1] == action_pc
                && fields[4] == "0"
                && fields[6] == "0"
                && fields[7] == "192"
        })
        .ok_or_else(|| {
            io::Error::other("A/B report did not recover the exact action count in all three pairs")
        })?;
    println!("ab_pairs=3 matched_action={action}");
    fs::write(output.join("ab.tsv"), body)
}

fn client_options(
    command: &mut Command,
    fixture: &std::ffi::OsStr,
    disk_budget: bool,
    packed: bool,
    targeted: bool,
) {
    if packed {
        command.args(["-encoding", "delta"]);
    }
    if disk_budget {
        command.args(if packed {
            ["-max-bytes", "4096"]
        } else {
            ["-max-records", "128"]
        });
    }
    if targeted {
        command
            .arg("-target")
            .arg(Path::new(fixture).file_name().unwrap_or(fixture));
    }
}

fn verify_disk_budget(output: &Path, log: &Path, window: usize, packed: bool) -> io::Result<()> {
    let mut bytes = 0;
    let mut records = 0u64;
    let prefix = format!("window-{window}-thread-");
    for entry in fs::read_dir(output)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            bytes += entry.metadata()?.len();
            visit(
                BufReader::new(fs::File::open(entry.path())?),
                packed,
                |_| records += 1,
            )?;
        }
    }
    let receipt = fs::read_to_string(log)?;
    let stopped = format!("gatekit_trace=stopped window={window} ");
    let size_matches = if packed {
        (4040..=4096).contains(&bytes) && records > 128
    } else {
        bytes == 4096 && records == 128
    };
    let cap = if packed {
        " reasons=100 capped=1"
    } else {
        " reasons=20 capped=1"
    };
    if !size_matches
        || !receipt.lines().any(|line| {
            line.starts_with(&stopped)
                && line.contains(&format!(" records={records} "))
                && (!packed || line.contains(&format!(" bytes={bytes} ")))
                && line.ends_with(cap)
        })
    {
        return Err(io::Error::other(format!(
            "Disk budget receipt mismatch for interval {window}, saved {bytes} bytes"
        )));
    }
    println!("window={window} records={records} bytes={bytes} capped=true");
    Ok(())
}

fn advance(child: &mut Child) -> io::Result<()> {
    child
        .stdin
        .as_mut()
        .ok_or_else(|| io::Error::other("Fixture stdin unavailable"))?
        .write_all(b"\n")
}

fn await_line(child: &mut Child, path: &Path, prefix: &str) -> io::Result<String> {
    let end = Instant::now() + Duration::from_secs(15);
    while Instant::now() < end {
        if let Some(line) = fs::read_to_string(path)?
            .split_inclusive('\n')
            .find(|line| line.ends_with('\n') && line.starts_with(prefix))
        {
            return Ok(line.trim_ascii_end().to_owned());
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "Fixture exited {status} before {prefix}"
            )));
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("Missing {prefix}"),
    ))
}

fn control(runner: &Path, output: &Path, pid: &str, action: &str) -> io::Result<()> {
    let status = Command::new(runner.with_file_name("drconfig.exe"))
        .env("DYNAMORIO_CONFIGDIR", output)
        .args(["-nudge_timeout", "5000", "-nudge_pid", pid, "0", action])
        .stdin(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("Trace nudge exited {status}")));
    }
    Ok(())
}

fn verify(output: &Path, window: usize, receipt: &str, pid: &str, packed: bool) -> io::Result<()> {
    let field = |key| {
        receipt
            .lines()
            .find_map(|line| {
                let (label, value) = line.split_once('=')?;
                (label == key).then_some(value)
            })
            .ok_or_else(|| io::Error::other(format!("Missing fixture field {key}")))
    };
    let hex = |key| {
        u64::from_str_radix(field(key)?.trim_start_matches("0x"), 16).map_err(io::Error::other)
    };
    if field("pid")? != pid {
        return Err(io::Error::other(
            "Fixture PID differs from the traced child",
        ));
    }
    let tid = field("thread_id")?;
    let extension = if packed { "gkt" } else { "bin" };
    let file = PathBuf::from(output).join(format!("window-{window}-thread-{tid}.{extension}"));
    let reader = BufReader::new(fs::File::open(file)?);
    let [loop_pc, read_address, even, odd] =
        ["loop_pc", "data_address", "even_pc", "odd_pc"].map(hex);
    let (loop_pc, read_address, even, odd) = (loop_pc?, read_address?, even?, odd?);
    let mut counts = [0u64; 5];
    visit(reader, packed, |row| {
        let (pc, address, width, kind) = (row.pc, row.address, row.width, row.kind);
        match kind {
            0 if pc == loop_pc => counts[0] += 1,
            0 if pc == even => counts[3] += 1,
            0 if pc == odd => counts[4] += 1,
            1 if address == read_address && width == 8 && (loop_pc..loop_pc + 96).contains(&pc) => {
                counts[1] += 1
            }
            2 if address == read_address && width == 8 && (loop_pc..loop_pc + 96).contains(&pc) => {
                counts[2] += 1
            }
            _ => {}
        }
    })?;
    println!("window={window} tid={tid} selected={counts:?}");
    if counts != [1, 256, 256, 128, 128] {
        return Err(io::Error::other("Selected fixture counts differ"));
    }
    Ok(())
}

fn verify_scope(output: &Path, log: &Path, window: usize, packed: bool) -> io::Result<()> {
    let log = fs::read_to_string(log)?;
    let target = log
        .lines()
        .find(|line| line.starts_with("gatekit_trace=target "))
        .ok_or_else(|| io::Error::other("Targeted trace did not bind the fixture module"))?;
    let bound = |key| {
        let value = target
            .split_ascii_whitespace()
            .find_map(|field| field.strip_prefix(key))
            .ok_or_else(|| io::Error::other("Missing trace target bound"))?;
        u64::from_str_radix(value.trim_start_matches("0x"), 16).map_err(io::Error::other)
    };
    let range = bound("start=")?..bound("end=")?;
    let prefix = format!("window-{window}-thread-");
    let mut total = 0;
    let mut outside = 0;
    for entry in fs::read_dir(output)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            visit(
                BufReader::new(fs::File::open(entry.path())?),
                packed,
                |row| {
                    total += 1;
                    outside += u64::from(!range.contains(&row.pc));
                },
            )?;
        }
    }
    if total == 0 || outside != 0 {
        return Err(io::Error::other(format!(
            "Targeted window {window} retained {outside} out of {total} records outside the requested range"
        )));
    }
    println!("window={window} scope=targeted records={total} outside={outside}");
    Ok(())
}
