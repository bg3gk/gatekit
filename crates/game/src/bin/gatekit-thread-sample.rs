//! Capture instruction samples for a pinned private renderer.
use gatekit_game::Target;
use std::{
    env, io,
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::Path,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_ITEMS, FILETIME, HANDLE, WAIT_TIMEOUT},
    System::{
        Diagnostics::{
            Debug::{CONTEXT, CONTEXT_CONTROL_AMD64},
            ProcessSnapshotting::*,
        },
        ProcessStatus::*,
        Threading::*,
    },
};
#[path = "thread-sample/overhead.rs"]
mod overhead;
#[path = "thread-sample/series.rs"]
mod series;
#[path = "thread-sample/unwind.rs"]
mod unwind;

const EPOCH_FILETIME: u64 = 116_444_736_000_000_000;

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
        // The API allocated this snapshot in our process.
        unsafe { PssFreeSnapshot(GetCurrentProcess(), self.0) };
    }
}
struct Marker(HPSSWALK);
impl Drop for Marker {
    fn drop(&mut self) {
        // This is our own walk marker.
        unsafe { PssWalkMarkerFree(self.0) };
    }
}

fn ticks(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn contexts(handle: HANDLE, pid: u32, mut visit: impl FnMut(u32, u64, u64)) -> io::Result<()> {
    let mut raw = ptr::null_mut();
    // A live process handle supplies thread control state. No clone or memory
    // pages are requested. Returned register storage belongs to the walk marker.
    status(unsafe {
        PssCaptureSnapshot(
            handle,
            PSS_CAPTURE_THREADS | PSS_CAPTURE_THREAD_CONTEXT,
            CONTEXT_CONTROL_AMD64,
            &mut raw,
        )
    })?;
    let snap = Snapshot(raw);
    let mut marker = ptr::null_mut();
    status(unsafe { PssWalkMarkerCreate(ptr::null(), &mut marker) })?;
    let marker = Marker(marker);
    for _ in 0..4096 {
        let mut entry = PSS_THREAD_ENTRY::default();
        // The buffer is exactly one PSS_THREAD_ENTRY and no pointer escapes.
        let code = unsafe {
            PssWalkSnapshot(
                snap.0,
                PSS_WALK_THREADS,
                marker.0,
                (&raw mut entry).cast(),
                size_of_val(&entry) as u32,
            )
        };
        if code == ERROR_NO_MORE_ITEMS {
            return Ok(());
        }
        status(code)?;
        let context = entry.ContextRecord;
        if entry.ProcessId == pid
            && !context.is_null()
            && usize::from(entry.SizeOfContextRecord) >= size_of::<CONTEXT>()
        {
            // Only read fields the requested control context initialized.
            // PSS keeps the context allocation alive until the marker advances.
            let flags = unsafe { (&raw const (*context).ContextFlags).read_unaligned() };
            if flags & CONTEXT_CONTROL_AMD64 == CONTEXT_CONTROL_AMD64 {
                let pc = unsafe { (&raw const (*context).Rip).read_unaligned() };
                visit(entry.ThreadId, ticks(entry.CaptureTime), pc);
            }
        }
    }
    Err(io::Error::other("PSS thread walk exceeded 4096 entries"))
}

fn leaf_sample(
    raw: HANDLE,
    pid: u32,
    base: u64,
    size: u32,
    thread: Option<u32>,
) -> io::Result<(u32, u64, u64)> {
    leaf_sample_in_range(raw, pid, base, size, thread, None)
}

fn leaf_sample_in_range(
    raw: HANDLE,
    pid: u32,
    base: u64,
    size: u32,
    thread: Option<u32>,
    range: Option<series::RvaRange>,
) -> io::Result<(u32, u64, u64)> {
    let mut selected: Option<(u32, u64, u64)> = None;
    contexts(raw, pid, |tid, captured, pc| {
        let Some(rva) = pc.checked_sub(base).filter(|rva| *rva < u64::from(size)) else {
            return;
        };
        if range.is_none_or(|filter| filter.contains(rva))
            && thread.is_none_or(|requested| requested == tid)
            && selected.is_none_or(|(prior, ..)| tid < prior)
        {
            selected = Some((tid, captured, rva));
        }
    })?;
    selected.ok_or_else(|| match range {
        Some(_) => io::Error::new(
            io::ErrorKind::NotFound,
            "No eligible sampled thread has a PC in the requested RVA range",
        ),
        None => io::Error::other("No sampled thread has a PC in the selected image"),
    })
}

fn format_sample(
    target: &Target,
    session: &str,
    creation: u64,
    sample: (u32, u64, u64),
    callers: Vec<unwind::Frame>,
) -> io::Result<String> {
    format_image_sample(
        target,
        session,
        creation,
        target.image_sha256(),
        sample,
        callers,
    )
}

fn format_image_sample(
    target: &Target,
    session: &str,
    creation: u64,
    leaf_hash: &str,
    sample: (u32, u64, u64),
    callers: Vec<unwind::Frame>,
) -> io::Result<String> {
    use std::fmt::Write;
    let (tid, captured, rva) = sample;
    let timestamp = captured
        .checked_sub(EPOCH_FILETIME)
        .and_then(|n| n.checked_mul(100))
        .ok_or_else(|| io::Error::other("Invalid PSS capture time"))?;
    let hash = target.image_sha256();
    let mut output = format!(
        "gatekit-sampled-stack-v2\n{session}\t{}\t{hash}\t{}\t{tid}\t{timestamp}\tunknown\t{creation}\n{leaf_hash}\t{rva:x}\n",
        target.renderer(),
        target.pid()
    );
    for frame in callers {
        writeln!(output, "{}\t{:x}", frame.module, frame.rva).unwrap();
    }
    output.push_str("?\n");
    Ok(output)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [profile, pid, session, thread @ ..] = args.as_slice() else {
        return Err(io::Error::other(
            "Expected PROFILE PID SESSION [--caller | --dll NAME | --series COUNT INTERVAL_MS NEW_DIR [--measure-overhead] [--mark LABEL] [--rva-range START_HEX LENGTH]] [THREAD_ID]",
        ));
    };
    let (dll, thread) = match thread {
        [flag, name, rest @ ..] if flag == "--dll" => {
            let (_, stock_name) = gatekit_game::stock_dll(name)
                .ok_or_else(|| io::Error::other("DLL is absent from the stock manifest"))?;
            (Some(stock_name), rest)
        }
        [flag] if flag == "--dll" => return Err(io::Error::other("Expected --dll NAME")),
        rest => (None, rest),
    };
    let (series, thread) = match thread {
        [flag, count, interval, directory, rest @ ..] if flag == "--series" => {
            let (measure, rest) = match rest {
                [flag, rest @ ..] if flag == "--measure-overhead" => (true, rest),
                values => (false, values),
            };
            let (mark, rest) = match rest {
                [flag, label, rest @ ..] if flag == "--mark" => (Some(label.as_str()), rest),
                [flag] if flag == "--mark" => {
                    return Err(io::Error::other("Expected --mark LABEL"));
                }
                values => (None, values),
            };
            let (range, rest) = match rest {
                [flag, start, length, rest @ ..] if flag == "--rva-range" => {
                    (Some(series::RvaRange::parse(start, length)?), rest)
                }
                [flag, ..] if flag == "--rva-range" => {
                    return Err(io::Error::other("Expected --rva-range START_HEX LENGTH"));
                }
                values => (None, values),
            };
            let options = series::Options::new(count, interval, Path::new(directory), measure)?
                .with_range(range);
            (Some((options, mark)), rest)
        }
        [flag, ..] if flag == "--series" => {
            return Err(io::Error::other(
                "Expected --series COUNT INTERVAL_MS NEW_DIR",
            ));
        }
        values => (None, values),
    };
    let (caller, thread) = match thread {
        [flag, rest @ ..] if flag == "--caller" => (true, rest),
        values => (false, values),
    };
    if caller && series.is_some() {
        return Err(io::Error::other("Series supports leaf samples only"));
    }
    if dll.is_some() && (caller || series.is_some()) {
        return Err(io::Error::other(
            "DLL selection supports one leaf sample only",
        ));
    }
    let thread: Option<u32> = match thread {
        [] => None,
        [tid] => Some(tid.parse().map_err(io::Error::other)?),
        _ => return Err(io::Error::other("Expected at most one thread ID")),
    };
    let pid = pid.parse().map_err(io::Error::other)?;
    let target = Target::open(pid, Path::new(profile))?;
    let admitted = target.verify_loader_session(session)?;
    // Read rights serve PSAPI and the scoped snapshot. Target pins process identity.
    let rights = PROCESS_QUERY_INFORMATION
        | PROCESS_VM_READ
        | PROCESS_SYNCHRONIZE
        | if caller { PROCESS_CREATE_PROCESS } else { 0 };
    let raw = unsafe { OpenProcess(rights, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let [mut creation, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    // Distinct FILETIME storage and one module slot are valid exports.
    if unsafe { GetProcessTimes(raw, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if ticks(creation) != admitted {
        return Err(io::Error::other("Renderer creation time changed"));
    }
    if let Some(name) = dll {
        let module = target.observe_stock_dll_module(name, session)?;
        if module.creation_filetime() != admitted {
            return Err(io::Error::other(
                "Stock DLL belongs to a different renderer lifetime",
            ));
        }
        let sample = leaf_sample(raw, pid, module.base(), module.size(), thread)
            .map_err(|error| io::Error::new(error.kind(), format!("Stock DLL {name}: {error}")))?;
        let checked = target.observe_stock_dll_module(name, session)?;
        if (
            checked.base(),
            checked.size(),
            checked.digest(),
            checked.creation_filetime(),
        ) != (
            module.base(),
            module.size(),
            module.digest(),
            module.creation_filetime(),
        ) {
            return Err(io::Error::other(
                "Stock DLL mapping changed during sampling",
            ));
        }
        if unsafe { WaitForSingleObject(raw, 0) } != WAIT_TIMEOUT {
            return Err(io::Error::other("Renderer exited during the sample"));
        }
        print!(
            "{}",
            format_image_sample(
                &target,
                session,
                admitted,
                module.digest(),
                sample,
                Vec::new()
            )?
        );
        return Ok(());
    }
    let mut module = ptr::null_mut();
    let mut needed = 0;
    if unsafe { K32EnumProcessModules(raw, &mut module, size_of_val(&module) as u32, &mut needed) }
        == 0
        || module.is_null()
        || needed < size_of_val(&module) as u32
    {
        return Err(io::Error::other("Primary renderer module unavailable"));
    }
    let mut name = [0u16; 32768];
    let count =
        unsafe { K32GetModuleFileNameExW(raw, module, name.as_mut_ptr(), name.len() as u32) }
            as usize;
    let image = match target.renderer() {
        "dx11" => "bg3_dx11.exe",
        _ => "bg3.exe",
    };
    let expected = Path::new(profile)
        .join("Game/bin")
        .join(image)
        .canonicalize()?;
    if count == 0
        || count >= name.len()
        || Path::new(&String::from_utf16_lossy(&name[..count])).canonicalize()? != expected
    {
        return Err(io::Error::other(
            "Primary module is not the pinned renderer",
        ));
    }
    let mut info = MODULEINFO::default();
    if unsafe { K32GetModuleInformation(raw, module, &mut info, size_of_val(&info) as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.lpBaseOfDll != module {
        return Err(io::Error::other("Module base disagrees with loader"));
    }
    if let Some((options, mark)) = series {
        options.validate_range(&target, info.SizeOfImage)?;
        let mark = mark
            .map(|label| gatekit_game::research_mark(&target, session, label))
            .transpose()?;
        return series::run(
            options,
            &target,
            (session, admitted),
            raw,
            &info,
            thread,
            mark.as_deref(),
        );
    }
    let (sample, caller_rvas) = if caller {
        let (tid, time, leaf, caller) = gatekit_game::with_cli_capture_deadline(|| {
            unwind::capture(
                raw,
                pid,
                module as u64,
                info.SizeOfImage,
                thread,
                target.image_sha256(),
                |clone, base| {
                    unwind::verified_module(clone, base, &target, expected.parent().unwrap())
                },
            )
        })?;
        ((tid, time, leaf), caller)
    } else {
        (
            leaf_sample(raw, pid, module as u64, info.SizeOfImage, thread)?,
            Vec::new(),
        )
    };
    if unsafe { WaitForSingleObject(raw, 0) } != WAIT_TIMEOUT {
        return Err(io::Error::other("Renderer exited during the sample"));
    }
    print!(
        "{}",
        format_sample(&target, session, admitted, sample, caller_rvas)?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::*;

    #[test]
    fn captures_control_context_with_owned_snapshot() -> io::Result<()> {
        let mut seen = 0;
        // Capture our own fixture process, without touching another process.
        contexts(
            unsafe { GetCurrentProcess() },
            std::process::id(),
            |tid, time, pc| {
                assert!(tid > 0 && time > EPOCH_FILETIME && pc > 0);
                seen += 1;
            },
        )?;
        assert!(seen > 0);
        Ok(())
    }

    #[test]
    fn owned_thread_has_an_unwindable_clone_stack() -> io::Result<()> {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
        static STOP: AtomicBool = AtomicBool::new(false);
        static TID: AtomicU32 = AtomicU32::new(0);
        #[inline(never)]
        fn leaf() -> usize {
            TID.store(unsafe { GetCurrentThreadId() }, Relaxed);
            while !STOP.load(Relaxed) {
                std::hint::spin_loop();
            }
            7
        }
        #[inline(never)]
        fn caller() -> usize {
            std::hint::black_box(leaf()).wrapping_add(1)
        }
        #[inline(never)]
        fn ancestor() -> usize {
            std::hint::black_box(caller()).wrapping_add(2)
        }
        #[inline(never)]
        fn root() -> usize {
            std::hint::black_box(ancestor()).wrapping_add(3)
        }
        let work = std::thread::spawn(root);
        let result = (|| {
            let ready = std::time::Instant::now();
            while TID.load(Relaxed) == 0 {
                if ready.elapsed().as_secs() > 2 {
                    return Err(io::Error::other("Fixture did not start"));
                }
                std::thread::yield_now();
            }
            let mut base = 0;
            // Function entries are returned by the in-process Windows PE lookup.
            let expected = unsafe {
                RtlLookupFunctionEntry(caller as *const () as u64, &mut base, ptr::null_mut())
            };
            if expected.is_null() {
                return Err(io::Error::other("Missing fixture caller unwind metadata"));
            }
            let mut info = MODULEINFO::default();
            let process = unsafe { GetCurrentProcess() };
            if unsafe {
                K32GetModuleInformation(process, base as _, &mut info, size_of_val(&info) as u32)
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let (_, _, _, callers) = unwind::capture(
                process,
                std::process::id(),
                base,
                info.SizeOfImage,
                Some(TID.load(Relaxed)),
                "fixture",
                |_, _| None,
            )?;
            let entry = |pc| {
                let mut image = 0;
                // The addresses are in the test image, including optional debug helpers.
                unsafe { RtlLookupFunctionEntry(pc, &mut image, ptr::null_mut()) }
            };
            let expected = [caller as fn() -> usize, ancestor, root]
                .map(|function| entry(function as *const () as u64));
            assert!(expected.iter().all(|entry| !entry.is_null()));
            assert!(callers.len() >= expected.len() && callers.len() <= 16);
            let recovered: Vec<_> = callers
                .iter()
                .map(|frame| entry(base + frame.rva))
                .collect();
            // The capture can land inside a debug-build helper called from leaf().
            assert!(
                recovered
                    .windows(expected.len())
                    .any(|chain| chain == expected)
            );
            Ok(())
        })();
        STOP.store(true, Relaxed);
        assert_eq!(work.join().unwrap(), 13);
        result
    }
}
