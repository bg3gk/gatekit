//! One user-started, session-scoped ETW controller for repeated tests.
//! It never opens a report, accepts a path or starts a process. The unelevated
//! client owns all output. Only the current local user and session can connect.
use super::{audit::Audit, trace};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::PathBuf,
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
        INVALID_HANDLE_VALUE, LocalFree,
    },
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    },
    System::{Pipes::*, RemoteDesktop::ProcessIdToSessionId},
};

const TARGETS: &[&str] = &[
    "GateKit Manager.exe",
    "GateKit-Manager.exe",
    "gatekit.exe",
    "gatekit-appcontainer.exe",
    "bg3.exe",
    "bg3_dx11.exe",
];
const STATUS: u8 = 0;
const END: u8 = 255;
const USAGE: &str = "Expected session serve | status | stop | access NEW_REPORT SECONDS IMAGE.exe";

fn number() -> io::Result<u32> {
    let mut id = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(id)
}

fn address(id: u32) -> String {
    format!(r"\\.\pipe\GateKit.Watch.v1.{id}")
}

fn listener(id: u32) -> io::Result<File> {
    let user = gatekit_game::appcontainer::current_user_sid()?;
    let descriptor: Vec<_> = format!("D:P(A;;GA;;;SY)(A;;GRGW;;;{user})S:(ML;;NW;;;ME)")
        .encode_utf16()
        .chain([0])
        .collect();
    let address: Vec<_> = address(id).encode_utf16().chain([0]).collect();
    let mut sd = null_mut();
    // The explicit medium label allows a normal desktop client. The DACL
    // restricts it to this account. Remote transports are rejected by the OS.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attr = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let handle = CreateNamedPipeW(
            address.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            64,
            0,
            &attr,
        );
        let err = io::Error::last_os_error();
        LocalFree(sd);
        if handle == INVALID_HANDLE_VALUE {
            return Err(err);
        }
        Ok(File::from_raw_handle(handle))
    }
}

fn available(pipe: &File) -> io::Result<usize> {
    let mut bytes = 0;
    if unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut bytes,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(bytes as usize)
}

fn target(index: u8, seconds: u16) -> io::Result<&'static str> {
    let entry = index.checked_sub(1).and_then(|i| TARGETS.get(i as usize));
    entry
        .copied()
        .filter(|_| (1..=600).contains(&seconds))
        .ok_or_else(|| io::Error::other("Invalid trace request"))
}

fn serve_one(pipe: &mut File, session: u32) -> io::Result<bool> {
    let mut peer = 0;
    if unsafe { GetNamedPipeClientSessionId(pipe.as_raw_handle(), &mut peer) } == 0
        || peer != session
    {
        return Err(io::Error::other("Different Windows session"));
    }
    let start = Instant::now();
    while available(pipe)? < 3 {
        if start.elapsed() > Duration::from_secs(3) {
            return Err(io::Error::other("Incomplete request"));
        }
        thread::sleep(Duration::from_millis(10));
    }
    let mut message = [0; 3];
    pipe.read_exact(&mut message)?;
    let [action, lo, hi] = message;
    if (action == STATUS || action == END) && lo == 0 && hi == 0 {
        writeln!(
            pipe,
            "{} pid={}",
            if action == END { "stopping" } else { "ready" },
            std::process::id()
        )?;
        return Ok(action == END);
    }
    let seconds = u16::from_le_bytes([lo, hi]);
    let mut audit = Audit::new(target(action, seconds)?.into())?;
    audit.session = Some(session);
    let control = pipe.try_clone()?;
    trace(
        pipe,
        || available(&control).map(|n| n > 0),
        seconds.into(),
        Some(audit),
    )?;
    writeln!(pipe, "complete")?;
    Ok(false)
}

fn serve() -> io::Result<()> {
    let id = number()?;
    let mut pipe = listener(id)?;
    loop {
        let handle = pipe.as_raw_handle();
        if unsafe { ConnectNamedPipe(handle, null_mut()) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                if err.kind() == io::ErrorKind::BrokenPipe
                    || err.raw_os_error() == Some(ERROR_NO_DATA as i32)
                {
                    unsafe { DisconnectNamedPipe(handle) };
                    continue;
                }
                return Err(err);
            }
        }
        let done = match serve_one(&mut pipe, id) {
            Ok(close) => close,
            Err(e) => {
                let _ = writeln!(pipe, "error {e}");
                false
            }
        };
        // A disconnect discards unread bytes. Drain the result first.
        unsafe {
            FlushFileBuffers(handle);
            DisconnectNamedPipe(handle);
        }
        if done {
            return Ok(());
        }
    }
}

fn connect(message: [u8; 3]) -> io::Result<File> {
    let mut pipe = File::options()
        .read(true)
        .write(true)
        .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
        .open(address(number()?))?;
    pipe.write_all(&message)?;
    Ok(pipe)
}

fn capture(output: &OsString, duration: &OsString, image: &OsString) -> io::Result<()> {
    let secs = duration
        .to_str()
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| io::Error::other(USAGE))?;
    let index = TARGETS
        .iter()
        .position(|s| image.eq_ignore_ascii_case(s))
        .ok_or_else(|| io::Error::other("Expected a GateKit or BG3 executable name"))?
        as u8
        + 1;
    target(index, secs)?;
    let path = PathBuf::from(output);
    let stop = path.with_extension("stop");
    if path == stop || stop.try_exists()? {
        return Err(io::Error::other("Choose a fresh trace path"));
    }
    let mut log = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?;
    let [lo, hi] = secs.to_le_bytes();
    let mut pipe = connect([index, lo, hi])?;
    let mut buf = [0; 65536];
    let mut sent = false;
    let mut remaining = 128u64 << 20;
    loop {
        let pending = match available(&pipe) {
            Ok(n) => n,
            Err(err)
                if matches!(
                    err.raw_os_error().map(|n| n as u32),
                    Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA)
                ) =>
            {
                break;
            }
            Err(err) => return Err(err),
        };
        if pending == 0 {
            if !sent && stop.try_exists()? {
                pipe.write_all(&[0])?;
                sent = true
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let n = pipe.read(&mut buf[..pending.min(65536)])?;
        if n == 0 {
            break;
        }
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other("Oversized report"))?;
        log.write_all(&buf[..n])?;
    }
    log.flush()?;
    use std::io::{Seek, SeekFrom};
    let report = &mut log;
    let mut tail = [0; 9];
    if report.metadata()?.len() >= 9 {
        report.seek(SeekFrom::End(-9))?;
        report.read_exact(&mut tail)?;
    }
    if tail != *b"complete\n" {
        return Err(io::Error::other("Incomplete capture. Inspect the report."));
    }
    Ok(())
}

pub(crate) fn session(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let args = args.collect::<Vec<_>>();
    match args.as_slice() {
        [cmd] if cmd == "serve" => serve(),
        [cmd] if cmd == "status" || cmd == "stop" => {
            let mut line = String::new();
            use std::io::{BufRead, BufReader};
            let pipe = connect([if cmd == "stop" { END } else { STATUS }, 0, 0])?;
            BufReader::new(pipe.take(256)).read_line(&mut line)?;
            if !line.starts_with(if cmd == "stop" {
                "stopping pid="
            } else {
                "ready pid="
            }) {
                return Err(io::Error::other("Unexpected controller response"));
            }
            print!("{line}");
            Ok(())
        }
        [cmd, output, seconds, image] if cmd == "access" => capture(output, seconds, image),
        _ => Err(io::Error::other(USAGE)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_bounded_captures_of_known_targets_are_supported() {
        assert_eq!(target(1, 600).unwrap(), "GateKit Manager.exe");
        for index in [STATUS, END, TARGETS.len() as u8 + 1] {
            assert!(target(index, 15).is_err())
        }
        for seconds in [0, 601, u16::MAX] {
            assert!(target(1, seconds).is_err())
        }
    }
}
