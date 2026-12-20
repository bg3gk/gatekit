//! Correlate named-file notifications with a subsequent local holder snapshot.
use gatekit_path_probe::FileUsers;
use std::{
    env,
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        ReadDirectoryChangesW,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Threading::{CreateEventW, WaitForSingleObject},
    },
};

fn now() -> io::Result<u128> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_micros())
}

fn actions(buffer: &[u32], used: usize, selected: &OsStr) -> io::Result<Vec<u32>> {
    let expected: Vec<_> = selected.encode_wide().collect();
    let mut offset = 0;
    let mut matches = Vec::new();
    loop {
        if used > size_of_val(buffer) || used < offset + 12 {
            return Err(io::Error::other("Incomplete directory change buffer"));
        }
        let base = offset / 4;
        let next = buffer[base] as usize;
        let bytes = buffer[base + 2] as usize;
        if !bytes.is_multiple_of(2) || bytes > used - offset - 12 {
            return Err(io::Error::other("Invalid directory change filename"));
        }
        // A notification has a 12-byte aligned header, then a counted UTF-16 name.
        let name = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr().add(base + 3).cast::<u16>(), bytes / 2)
        };
        if name == expected {
            matches.push(buffer[base + 1]);
        }
        if next == 0 {
            return Ok(matches);
        }
        if !next.is_multiple_of(4) || next < 12 + bytes || next > used - offset {
            return Err(io::Error::other("Invalid next directory change"));
        }
        offset += next;
    }
}

fn watch(
    target: &Path,
    duration: Duration,
    output: &mut impl Write,
    armed: impl FnOnce(),
) -> io::Result<()> {
    let leaf = target
        .file_name()
        .ok_or_else(|| io::Error::other("Select an exact filename"))?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let path = parent.join(leaf);
    let dir = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED)
        .open(parent)?;
    // Only the immediate parent is observed. Other names are discarded before any holder query or log entry.
    let raw = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let event = unsafe { OwnedHandle::from_raw_handle(raw) };
    let handle = dir.as_raw_handle();
    let mut buffer = [0u32; 4096];
    let mut ready = Some(armed);
    let start = Instant::now();
    while start.elapsed() < duration {
        let mut operation = OVERLAPPED {
            hEvent: event.as_raw_handle(),
            ..Default::default()
        };
        // The kernel borrows the aligned buffer and operation until GetOverlappedResult completes.
        if unsafe {
            ReadDirectoryChangesW(
                handle,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
                ptr::null_mut(),
                &mut operation,
                None,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // Unwind/error paths must cancel and drain before either borrowed stack object drops.
        struct Pending {
            handle: *mut std::ffi::c_void,
            op: *mut OVERLAPPED,
        }
        impl Drop for Pending {
            fn drop(&mut self) {
                unsafe {
                    CancelIoEx(self.handle, self.op);
                    GetOverlappedResult(self.handle, self.op, &mut 0, 1);
                }
            }
        }
        let pending = Pending {
            handle,
            op: &mut operation,
        };
        if let Some(signal) = ready.take() {
            writeln!(
                output,
                "ARMED\t{}\t{}\t{}",
                now()?,
                duration.as_millis(),
                path.display()
            )?;
            output.flush()?;
            signal();
        }
        let ms = duration
            .saturating_sub(start.elapsed())
            .as_millis()
            .max(1)
            .min(u128::from(u32::MAX - 1)) as u32;
        let wait = unsafe { WaitForSingleObject(event.as_raw_handle(), ms) };
        if wait == WAIT_TIMEOUT {
            drop(pending);
            break;
        }
        if wait != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut used = 0;
        if unsafe { GetOverlappedResult(handle, &operation, &mut used, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(pending); // operation has completed
        let received = now()?;
        if used == 0 {
            return Err(io::Error::other(
                "Directory changes overflowed; interval incomplete",
            ));
        }
        for action in actions(&buffer, used as usize, leaf)? {
            let users = FileUsers::register(&path).and_then(|query| query.holders());
            let sampled = now()?;
            match users {
                Ok(holders) => {
                    write!(
                        output,
                        "CHANGE\t{received}\t{action}\t{sampled}\t{}",
                        holders.len()
                    )?;
                    for holder in holders {
                        write!(output, "\t{}@{}", holder.pid, holder.started_filetime)?;
                    }
                    writeln!(output)?;
                }
                Err(error) => writeln!(
                    output,
                    "CHANGE\t{received}\t{action}\t{sampled}\tusers-unavailable={error}"
                )?,
            }
            output.flush()?;
        }
    }
    writeln!(
        output,
        "END\t{}\t{} us",
        now()?,
        start.elapsed().as_micros()
    )
}
fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [file, ms, log] = args.as_slice() else {
        return Err(io::Error::other("Expected EXACT_FILE DURATION_MS NEW_LOG"));
    };
    let ms = ms
        .to_str()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|v| (1..=1_800_000).contains(v))
        .ok_or_else(|| io::Error::other("Expected 1 to 1800000 ms"))?;
    if Path::new(log).parent().and_then(|p| p.canonicalize().ok())
        == Path::new(file).parent().and_then(|p| p.canonicalize().ok())
    {
        return Err(io::Error::other(
            "Keep the output log outside the observed directory",
        ));
    }
    let mut out = File::create_new(log)?;
    watch(Path::new(file), Duration::from_millis(ms), &mut out, || {})?;
    out.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn holding_writer() -> io::Result<()> {
        let Some(path) = env::var_os("GATEKIT_CORRELATE_FIXTURE") else {
            return Ok(());
        };
        let mut stream = OpenOptions::new().append(true).open(path)?;
        writeln!(stream, "controlled change")?;
        stream.sync_all()?;
        // Child::wait closes the parent's pipe after the observation ends.
        io::copy(&mut io::stdin().lock(), &mut io::sink())?;
        Ok(())
    }
    #[test]
    fn controlled_writer_is_a_surviving_holder() -> io::Result<()> {
        let path = env::current_exe()?.with_file_name(format!(
            "gatekit-correlate-{}-{}",
            std::process::id(),
            now()?
        ));
        File::create_new(&path)?;
        let mut child = None;
        let mut out = Vec::new();
        let observation = watch(&path, Duration::from_millis(1500), &mut out, || {
            child = Some(
                std::process::Command::new(env::current_exe().unwrap())
                    .env("GATEKIT_CORRELATE_FIXTURE", &path)
                    .args(["--exact", "tests::holding_writer"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            );
        });
        let status = child.as_mut().map(|child| child.wait()).transpose()?;
        std::fs::remove_file(path)?;
        observation?;
        assert!(status.is_some_and(|exit| exit.success()));
        let pid = child.unwrap().id();
        let report = String::from_utf8(out).map_err(io::Error::other)?;
        assert!(
            report
                .lines()
                .any(|s| s.starts_with("CHANGE\t") && s.contains(&format!("\t{pid}@")))
        );
        Ok(())
    }
}
