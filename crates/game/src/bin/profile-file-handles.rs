//! A single handle-name snapshot for a verified renderer. No memory capture.
use std::{
    collections::BTreeSet,
    env, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_ITEMS, HANDLE},
    System::{Diagnostics::ProcessSnapshotting::*, Threading::*},
};

fn status(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}
struct Snapshot(HPSS);
impl Drop for Snapshot {
    fn drop(&mut self) {
        // Capture creates the descriptor in this diagnostic's own process.
        unsafe { PssFreeSnapshot(GetCurrentProcess(), self.0) };
    }
}
struct Marker(HPSSWALK);
impl Drop for Marker {
    fn drop(&mut self) {
        unsafe { PssWalkMarkerFree(self.0) };
    }
}

fn name(pointer: *const u16, bytes: u16) -> Option<String> {
    if pointer.is_null() || bytes == 0 || !bytes.is_multiple_of(2) {
        return None;
    }
    // The walk marker owns this counted UTF-16 buffer until it advances.
    let units = unsafe { std::slice::from_raw_parts(pointer, usize::from(bytes) / 2) };
    Some(String::from_utf16_lossy(
        units.strip_suffix(&[0]).unwrap_or(units),
    ))
}

#[derive(Default)]
struct Files {
    handles: usize,
    named: usize,
    files_typed: usize,
    paths: BTreeSet<String>,
}
fn snapshot(process: HANDLE, mut inspect: impl FnMut(&PSS_HANDLE_ENTRY)) -> io::Result<Files> {
    let mut raw = ptr::null_mut();
    // Capture only handle values and names. No address spaces, stacks, or contexts.
    status(unsafe {
        PssCaptureSnapshot(
            process,
            PSS_CAPTURE_HANDLES | PSS_CAPTURE_HANDLE_NAME_INFORMATION,
            0,
            &mut raw,
        )
    })?;
    let snap = Snapshot(raw);
    let mut marker = ptr::null_mut();
    status(unsafe { PssWalkMarkerCreate(ptr::null(), &mut marker) })?;
    let marker = Marker(marker);
    let mut report = Files::default();
    loop {
        let mut entry = PSS_HANDLE_ENTRY::default();
        // PSS_WALK_HANDLES writes exactly the specified size; pointers belong to the marker.
        let code = unsafe {
            PssWalkSnapshot(
                snap.0,
                PSS_WALK_HANDLES,
                marker.0,
                (&raw mut entry).cast(),
                size_of_val(&entry) as u32,
            )
        };
        if code == ERROR_NO_MORE_ITEMS {
            return Ok(report);
        }
        status(code)?;
        inspect(&entry);
        report.handles += 1;
        if report.handles > 65_536 {
            return Err(io::Error::other("Handle walk exceeded limit"));
        }
        if name(entry.TypeName, entry.TypeNameLength).as_deref() == Some("File") {
            report.files_typed += 1;
        }
        if entry.Flags & PSS_HANDLE_HAVE_NAME == 0 {
            continue;
        }
        if let Some(path) = name(entry.ObjectName, entry.ObjectNameLength) {
            report.named += 1;
            if path.starts_with(r"\Device\HarddiskVolume") && path.contains('\\') {
                report.paths.insert(path);
            }
        }
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [pid, profile] = args.as_slice() else {
        return Err(io::Error::other(
            "Expected private renderer PID and PROFILE",
        ));
    };
    let pid = pid
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid PID"))?
        .parse::<u32>()
        .map_err(io::Error::other)?;
    // Target pins the profile chain, verified stock image and process object, preventing PID reuse.
    let _target = gatekit_game::Target::open(pid, Path::new(profile))?;
    let raw = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_DUP_HANDLE, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let object = unsafe { OwnedHandle::from_raw_handle(raw) };
    let files = snapshot(object.as_raw_handle(), |_| {})?;
    println!(
        "pid={pid} handles={} named={} file_type={} volume_names={}",
        files.handles,
        files.named,
        files.files_typed,
        files.paths.len()
    );
    for path in files.paths {
        println!("{path}");
    }
    println!("scope=point-in-time handle names; absence does not exclude an open file or a write");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn held_file_and_named_event_controls() -> io::Result<()> {
        let name = format!("gatekit-pss-{}-fixture", std::process::id());
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(&name);
        let held = std::fs::File::create_new(&path)?;
        let event_name = format!("Local\\{name}-event");
        let wide: Vec<_> = event_name.encode_utf16().chain([0]).collect();
        // The test owns this inert, uniquely named manual-reset event.
        let raw = unsafe { CreateEventW(ptr::null(), 1, 0, wide.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let event = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut saw_file = false;
        let mut saw_event = false;
        let report = snapshot(unsafe { GetCurrentProcess() }, |entry| {
            if entry.Handle == held.as_raw_handle() || entry.Handle == event.as_raw_handle() {
                let object_name = super::name(entry.ObjectName, entry.ObjectNameLength);
                println!(
                    "control={} flags={} type={} type_name={:?} object_name={object_name:?}",
                    if entry.Handle == held.as_raw_handle() {
                        "held-file"
                    } else {
                        "named-event"
                    },
                    entry.Flags,
                    entry.ObjectType,
                    super::name(entry.TypeName, entry.TypeNameLength)
                );
                if entry.Handle == held.as_raw_handle() {
                    saw_file = true;
                }
                if entry.Handle == event.as_raw_handle() {
                    saw_event = object_name.is_some_and(|s| s.ends_with(&format!("{name}-event")));
                }
            }
        })?;
        drop(held);
        std::fs::remove_file(path)?;
        println!(
            "handles={} named={} files={} volume_names={}",
            report.handles,
            report.named,
            report.files_typed,
            report.paths.len()
        );
        assert!(
            saw_file && saw_event,
            "Snapshot missed file handle value or known named event"
        );
        Ok(())
    }
}
