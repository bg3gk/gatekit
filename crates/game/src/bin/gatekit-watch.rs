//! Observe directory changes or run a bounded, process-attributed file trace.
use std::env;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{SystemTime, UNIX_EPOCH};
#[path = "gatekit-watch/access.rs"]
mod access;
#[path = "gatekit-watch/window.rs"]
mod window;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ReadDirectoryChangesW(
        directory: *mut std::ffi::c_void,
        buffer: *mut u32,
        capacity: u32,
        subtree: i32,
        filter: u32,
        returned: *mut u32,
        overlapped: *mut std::ffi::c_void,
        completion: *mut std::ffi::c_void,
    ) -> i32;
}

fn monitor(directory: File, root: PathBuf, events: mpsc::Sender<String>) -> io::Result<()> {
    let mut buffer = vec![0u32; 16384];
    loop {
        let mut used = 0;
        // A synchronous call borrows the open directory and the aligned 64 KiB
        // output buffer until completion. No callback or overlapped state escapes.
        let ok = unsafe {
            ReadDirectoryChangesW(
                directory.as_raw_handle(),
                buffer.as_mut_ptr(),
                65536,
                1,
                0x15f,
                &mut used,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if used == 0 {
            return Err(io::Error::other("Directory change buffer overflow"));
        }
        let mut offset = 0;
        loop {
            let entry = offset / 4;
            let next = buffer[entry] as usize;
            let action = buffer[entry + 1];
            let bytes = buffer[entry + 2] as usize;
            if !bytes.is_multiple_of(2) || offset + 12 + bytes > used as usize {
                return Err(io::Error::other("Invalid directory event"));
            }
            let words: Vec<u16> = buffer[entry + 3..]
                .iter()
                .flat_map(|v| [*v as u16, (*v >> 16) as u16])
                .take(bytes / 2)
                .collect();
            let path = root.join(String::from_utf16_lossy(&words));
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?;
            events
                .send(format!(
                    "{}\t{action}\t{}",
                    time.as_millis(),
                    path.display()
                ))
                .map_err(io::Error::other)?;
            if next == 0 {
                break;
            }
            offset += next;
            if !next.is_multiple_of(4) || offset + 12 > used as usize {
                return Err(io::Error::other("Invalid directory event offset"));
            }
        }
    }
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let output = args
        .next()
        .ok_or_else(|| io::Error::other("Supply new log path"))?;
    if output == "window" {
        return window::run(args);
    }
    if output == "access" {
        return access::run(args);
    }
    if output == "session" {
        return access::session(args);
    }
    let mut log = File::create_new(output)?;
    let (tx, rx) = mpsc::channel();
    for dir in args {
        let root = PathBuf::from(dir).canonicalize()?;
        let handle = OpenOptions::new()
            .access_mode(1)
            .share_mode(7)
            .custom_flags(0x02000000)
            .open(&root)?;
        writeln!(log, "WATCH\t{}", root.display())?;
        let events = tx.clone();
        std::thread::spawn(move || {
            if let Err(err) = monitor(handle, root.clone(), events.clone()) {
                let _ = events.send(format!("ERROR\t{}\t{err}", root.display()));
            }
        });
    }
    drop(tx);
    println!("Watching. PID {}", std::process::id());
    for event in rx {
        writeln!(log, "{event}")?;
        log.flush()?;
    }
    Ok(())
}
