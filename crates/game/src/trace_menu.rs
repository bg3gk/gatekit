//! Local commands from the native pause menu to the startup trace client.

use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::windows::{
        io::{AsRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::WAIT_TIMEOUT,
    System::Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
};

pub struct Menu {
    pub client: PathBuf,
    pub client_hash: String,
    pub record_budget: u64,
    pub byte_budget: u64,
    pub packed: bool,
    pub targets: Vec<String>,
    _held_client: File,
    profile: PathBuf,
    log: PathBuf,
}

pub(super) fn trace_mode(packed: bool, targeted: bool) -> (&'static str, &'static str) {
    let format = if packed {
        "gatekit-instruction-delta"
    } else {
        "gatekit-instruction"
    };
    (format, if targeted { "targeted" } else { "full" })
}

fn ready_line(packed: bool, targeted: bool, pid: u32) -> String {
    let (format, scope) = trace_mode(packed, targeted);
    format!("gatekit_trace=ready schema={format} scope={scope} pid={pid}")
}

impl Menu {
    pub fn open(profile: &Path, output: &Path) -> io::Result<Self> {
        let config = profile.join("GateKit/trace");
        let client =
            super::startup_trace::ordinary_local_path(&config.join("gatekit-manual-trace.dll"))?;
        let mut held = super::startup_trace::pin(&client, false)?;
        crate::validate_private_handle(&held, &client)?;
        let mut hash = Sha256::new();
        io::copy(&mut held, &mut hash)?;
        let client_hash = format!("{:x}", hash.finalize());
        let manifest = config.join("gatekit-manual-trace.sha256");
        super::checked(&manifest)?;
        let expected = fs::read_to_string(manifest)?;
        if client_hash != expected.trim_ascii() {
            return Err(io::Error::other("Manual trace client hash mismatch"));
        }
        let budget_file = config.join("byte-budget.txt");
        let byte_budget = if budget_file.try_exists()? {
            let mut file = super::startup_trace::pin(&budget_file, false)?;
            crate::validate_private_handle(&file, &budget_file)?;
            let mut value = String::new();
            (&mut file).take(32).read_to_string(&mut value)?;
            value
                .trim_ascii()
                .parse::<u64>()
                .ok()
                .filter(|&bytes| bytes >= 32)
                .ok_or_else(|| io::Error::other("Trace byte budget must be at least 32 bytes"))?
        } else {
            512 * 1024 * 1024
        };
        let options = config.join("trace-options.txt");
        let mut packed = false;
        let mut targets = Vec::new();
        if options.try_exists()? {
            let file = super::startup_trace::pin(&options, false)?;
            crate::validate_private_handle(&file, &options)?;
            let mut text = String::new();
            file.take(32_769).read_to_string(&mut text)?;
            if text.len() > 32_768 {
                return Err(io::Error::other("Manual trace options exceed 32768 bytes"));
            }
            for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                if line == "encoding=delta" {
                    packed = true;
                } else if let Some(target) = line.strip_prefix("target=") {
                    if target.is_empty()
                        || !target
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._-+:".contains(&byte))
                    {
                        return Err(io::Error::other("Invalid trace target"));
                    }
                    targets.push(target.to_owned());
                } else {
                    return Err(io::Error::other("Unknown manual trace option"));
                }
            }
        }
        Ok(Self {
            client,
            client_hash,
            record_budget: byte_budget / 32,
            byte_budget,
            packed,
            targets,
            _held_client: held,
            profile: super::startup_trace::ordinary_local_path(profile)?,
            log: output.join("tracer.log"),
        })
    }

    pub fn log_writer(&self) -> io::Result<File> {
        File::create_new(&self.log)
    }

    pub fn drive(
        &self,
        wrapper: &mut Child,
        game: &OwnedHandle,
        pid: u32,
        runner: &Path,
        output: &Path,
    ) -> io::Result<ExitStatus> {
        let mut log = BufReader::new(File::open(&self.log)?);
        let ready = ready_line(self.packed, !self.targets.is_empty(), pid);
        let mut journal = File::create_new(output.join("trace-windows.log"))?;
        let mut phase = "booting";
        let mut window = 0;
        let mut frames = None;
        let mut previous = None;
        loop {
            if let Some(exit) = wrapper.try_wait()? {
                if phase == "recording" {
                    writeln!(
                        journal,
                        "end=process-exit window={window} coverage=incomplete"
                    )?;
                }
                return Ok(exit);
            }
            if phase == "booting" {
                if read_log_line(&mut log)?.as_deref() == Some(ready.as_str()) {
                    phase = "idle";
                    frames = Some(menu_frames(&self.profile, pid, None)?);
                }
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            if let Some(action) = frames
                .as_ref()
                .and_then(|frames| next_action(frames, &mut previous))
                && ((matches!(phase, "idle" | "capped" | "incomplete") && action == "start")
                    || (phase == "recording" && action == "stop"))
            {
                writeln!(journal, "action={action} window={window} origin=pause-menu")?;
                let command = if action == "start" { "1" } else { "2" };
                let expected = if action == "start" {
                    "started"
                } else {
                    "stopped"
                };
                let prefix = format!("gatekit_trace={expected} window={window} timestamp=");
                let result = Self::nudge(game, pid, runner, output, command, &mut log, &prefix);
                phase = match result {
                    Ok(receipt) => {
                        writeln!(journal, "{receipt}")?;
                        if action == "start" {
                            "recording"
                        } else {
                            window += 1;
                            if receipt.ends_with(" capped=1") {
                                "capped"
                            } else if !receipt
                                .split_ascii_whitespace()
                                .any(|field| field == "loss=0")
                            {
                                "incomplete"
                            } else {
                                "idle"
                            }
                        }
                    }
                    Err(error) => {
                        writeln!(
                            journal,
                            "action={action} window={window} coverage=incomplete error={error}"
                        )?;
                        "failed"
                    }
                };
                journal.sync_data()?;
                fs::write(
                    output.join("menu-state.txt"),
                    format!("window={window}\nphase={phase}\n"),
                )?;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn nudge(
        game: &OwnedHandle,
        pid: u32,
        runner: &Path,
        output: &Path,
        arg: &str,
        log: &mut BufReader<File>,
        prefix: &str,
    ) -> io::Result<String> {
        if unsafe { WaitForSingleObject(game.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(io::Error::other("Verified renderer exited"));
        }
        let mut nudge = Command::new(runner)
            .creation_flags(CREATE_NO_WINDOW)
            .env("DYNAMORIO_CONFIGDIR", output)
            .args([
                "-nudge_timeout",
                "5000",
                "-nudge_pid",
                &pid.to_string(),
                "0",
                arg,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if let Some(line) = read_log_line(log)? {
                if line.starts_with(prefix) {
                    return Ok(line);
                }
                continue;
            }
            if nudge.try_wait()?.is_some_and(|status| !status.success()) {
                return Err(io::Error::other("DynamoRIO rejected the command"));
            }
            thread::sleep(Duration::from_millis(25));
        }
        if nudge.try_wait()?.is_none() {
            nudge.kill()?;
            nudge.wait()?;
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Trace client did not acknowledge the command",
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    Neutral,
    Start,
    Stop,
}

fn menu_frames(
    profile: &Path,
    pid: u32,
    inactive_session: Option<String>,
) -> io::Result<Receiver<Option<Signal>>> {
    let target = crate::Target::open(pid, profile)?;
    let (sender, receiver) = channel();
    let interval = Duration::from_millis(if inactive_session.is_some() { 50 } else { 150 });
    thread::Builder::new()
        .name("gatekit-pause-menu".into())
        .spawn(move || {
            let capture = || {
                let mut previous = None;
                loop {
                    // Queue only transitions, including while the writer flushes a trace.
                    let signal = target
                        .window_frame()
                        .ok()
                        .and_then(|bmp| signal_in_frame(&bmp));
                    if previous != Some(signal) {
                        if sender.send(signal).is_err() {
                            return Ok(());
                        }
                        previous = Some(signal);
                    }
                    thread::sleep(interval);
                }
            };
            if let Some(session) = inactive_session {
                let _ = target.on_inactive_desktop(&session, capture);
            } else {
                let _ = capture();
            }
        })?;
    Ok(receiver)
}

fn next_action(
    frames: &Receiver<Option<Signal>>,
    previous: &mut Option<Signal>,
) -> Option<&'static str> {
    let observed = frames.try_recv().ok()?;
    if std::mem::replace(previous, observed) == observed {
        return None;
    }
    match observed {
        Some(Signal::Start) => Some("start"),
        Some(Signal::Stop) => Some("stop"),
        _ => None,
    }
}

pub(super) fn qualify_external_menu(
    profile: &Path,
    pid: u32,
    session: &str,
    output: &Path,
    inactive: bool,
) -> io::Result<()> {
    let profile = super::startup_trace::ordinary_local_path(profile)?;
    let target = crate::Target::open(pid, &profile)?;
    target.verify_loader_session(session)?;
    let exit_record = profile.join("Sessions").join(format!("{session}.exit"));
    let mut journal = File::create_new(output.join("menu-actions.log"))?;
    let events = output.join("events.txt");
    let end = Instant::now() + Duration::from_secs(480);
    let frames = menu_frames(&profile, pid, inactive.then(|| session.to_owned()))?;
    let mut previous = None;
    let prepare_on_pause = output.join("prepare-on-paused-menu").try_exists()?;
    let windows = match fs::read_to_string(output.join("windows.txt")) {
        Ok(count) => count.trim().parse::<usize>().map_err(io::Error::other)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => 2,
        Err(error) => return Err(error),
    };
    let commands = windows
        .checked_mul(2)
        .filter(|&count| count != 0)
        .ok_or_else(|| io::Error::other("Invalid menu qualification window count"))?;
    let action_at = |position: usize| {
        if position.is_multiple_of(2) {
            (position / 2, "start", "started")
        } else {
            (position / 2, "stop", "stopped")
        }
    };
    let mut sent = 0;
    let mut acknowledged = 0;
    let mut prepared = false;
    while acknowledged < commands {
        if exit_record.try_exists()? {
            let window = action_at(acknowledged).0;
            writeln!(
                journal,
                "window={window} coverage=incomplete reason=renderer-exit"
            )?;
            return Err(io::Error::other(
                "Renderer exited during pause control trial",
            ));
        }
        if Instant::now() >= end {
            let waiting = if sent == acknowledged {
                "menu"
            } else {
                "acknowledgement"
            };
            writeln!(
                journal,
                "coverage=incomplete reason=timeout waiting={waiting}"
            )?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Pause control timed out",
            ));
        }
        if sent < commands {
            let (window, action, _) = action_at(sent);
            let observed = next_action(&frames, &mut previous);
            if observed == Some(action) {
                target.verify_loader_session(session)?;
                File::create_new(output.join(format!("{action}-{window}")))?;
                writeln!(journal, "action={action} window={window} origin=pause-menu")?;
                journal.sync_data()?;
                sent += 1;
            } else if prepare_on_pause && !prepared && previous == Some(Signal::Neutral) {
                match File::create_new(output.join("prepare")) {
                    Ok(_) => {
                        writeln!(journal, "action=prepare origin=pause-menu")?;
                        journal.sync_data()?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                prepared = true;
            }
        }
        if acknowledged < sent {
            let (window, _, reply) = action_at(acknowledged);
            let expected = format!("{reply} window={window}");
            if fs::read_to_string(&events)?
                .lines()
                .any(|line| line == expected)
            {
                writeln!(journal, "{expected}")?;
                journal.sync_data()?;
                acknowledged += 1;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

// The DX11 presentation transform can brighten XAML colors before GDI sees them.
// Keep each observed palette together so partial matches cannot issue a command.
const STRIPS: [[[u8; 3]; 8]; 2] = [
    [
        [0xad, 0x29, 0xe9],
        [0xe9, 0xb8, 0x17],
        [0x1d, 0xc2, 0xf6],
        [0xff, 0x29, 0x60],
        [0x5c, 0xe1, 0xee],
        [0x66, 0x59, 0x4a],
        [0x5c, 0xb8, 0x17],
        [0x1d, 0x29, 0xe4],
    ],
    [
        [0xff, 0x52, 0xff],
        [0xff, 0xff, 0x2d],
        [0x3c, 0xff, 0xff],
        [0xff, 0x51, 0xb1],
        [0xaa, 0xff, 0xff],
        [0xbb, 0xa5, 0x8a],
        [0xaa, 0xff, 0x2d],
        [0x3c, 0x52, 0xff],
    ],
];

fn signal_in_frame(bmp: &[u8]) -> Option<Signal> {
    if bmp.get(..2)? != b"BM" || bmp.get(28..30)? != [32, 0] {
        return None;
    }
    let number =
        |offset| Some(u32::from_le_bytes(bmp.get(offset..offset + 4)?.try_into().ok()?) as usize);
    let width = number(18)?;
    let height = number(22)?;
    if !(12..=8192).contains(&width) || !(2..=8192).contains(&height) {
        return None;
    }
    let data = bmp.get(number(10)?..)?;
    let match_color = |pixel: &[u8], color: [u8; 3]| {
        pixel
            .iter()
            .zip(color)
            .all(|(&actual, expected)| actual.abs_diff(expected) <= 8)
    };
    for row in data.chunks_exact(width * 4).take(height).step_by(2) {
        let at = |x| &row[x * 4..x * 4 + 3];
        let mut x = width / 2;
        while x < width - 6 {
            let Some(colors) = STRIPS.iter().find(|colors| match_color(at(x), colors[0])) else {
                x += 1;
                continue;
            };
            let start = x;
            while x < width && match_color(at(x), colors[0]) {
                x += 1;
            }
            let size = x - start;
            if !(3..=128).contains(&size) || start + 6 * size > width {
                continue;
            }
            let center = |cell| at(start + cell * size + size / 2);
            if match_color(center(1), colors[1])
                && match_color(center(2), colors[2])
                && match_color(center(4), colors[3])
                && match_color(center(5), colors[4])
            {
                let dynamic = center(3);
                for (color, signal) in
                    colors[5..]
                        .iter()
                        .zip([Signal::Neutral, Signal::Start, Signal::Stop])
                {
                    if match_color(dynamic, *color) {
                        return Some(signal);
                    }
                }
            }
        }
    }
    None
}

fn read_log_line(log: &mut (impl BufRead + Seek)) -> io::Result<Option<String>> {
    let offset = log.stream_position()?;
    let mut line = Vec::new();
    if log.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
        return Ok(Some(
            String::from_utf8_lossy(&line).trim_ascii_end().to_owned(),
        ));
    }
    log.seek(SeekFrom::Start(offset))?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_readiness_requires_the_selected_renderer_mode_and_complete_line() -> io::Result<()> {
        for (packed, schema) in [
            (false, "gatekit-instruction"),
            (true, "gatekit-instruction-delta"),
        ] {
            for (targeted, scope) in [(false, "full"), (true, "targeted")] {
                let receipt = format!("gatekit_trace=ready schema={schema} scope={scope} pid=42");
                let mut log = io::Cursor::new(receipt.as_bytes().to_vec());
                assert!(read_log_line(&mut log)?.is_none());
                log.get_mut().extend_from_slice(b"\r\n");
                let line = read_log_line(&mut log)?.unwrap();
                assert_eq!(line, ready_line(packed, targeted, 42));
                assert_ne!(line, ready_line(packed, targeted, 41));
                assert_ne!(line, ready_line(!packed, targeted, 42));
                assert_ne!(line, ready_line(packed, !targeted, 42));
            }
        }
        Ok(())
    }

    #[test]
    fn recognizes_only_complete_pause_menu_signals() {
        let width = 100u32;
        let height = 4u32;
        let mut bmp = vec![0u8; 54 + (width * height * 4) as usize];
        bmp[..2].copy_from_slice(b"BM");
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&width.to_le_bytes());
        bmp[22..26].copy_from_slice(&height.to_le_bytes());
        bmp[28] = 32;
        let strip = 54 + 60 * 4;

        for [first, second, third, fifth, sixth, neutral, start, stop] in STRIPS {
            for (color, signal) in [
                (neutral, Signal::Neutral),
                (start, Signal::Start),
                (stop, Signal::Stop),
            ] {
                let cells = [first, second, third, color, fifth, sixth];
                for (pixel, cell) in bmp[strip..strip + 6 * 5 * 4]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .enumerate()
                {
                    cell[..3].copy_from_slice(&cells[pixel / 5]);
                }
                assert_eq!(signal_in_frame(&bmp), Some(signal));
            }
        }

        bmp[strip + 27 * 4..strip + 27 * 4 + 3].fill(0);
        assert_eq!(signal_in_frame(&bmp), None);
        assert_eq!(signal_in_frame(&bmp[..54]), None);
    }
}
