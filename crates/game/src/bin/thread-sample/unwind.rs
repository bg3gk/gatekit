use super::*;
use gatekit_game::stock_dll;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
};
use windows_sys::Win32::System::Diagnostics::Debug::*;

const GIB: u64 = 1024 * 1024 * 1024;

pub(super) struct Frame {
    pub module: String,
    pub rva: u64,
}

pub(super) struct VerifiedModule {
    size: u32,
    digest: String,
    _held: File,
}

fn matches_pin(file: &mut File, digest: &str, size_limit: u64) -> bool {
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    if metadata.len() > size_limit || file.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut hash = Sha256::new();
    io::copy(file, &mut hash).is_ok() && format!("{:x}", hash.finalize()) == digest
}

pub(super) fn verified_module(
    clone: HANDLE,
    base: u64,
    target: &Target,
    bin: &Path,
) -> Option<VerifiedModule> {
    let module = base as _;
    let mut name = [0u16; 32768];
    // A module base supplied by DbgHelp on the same clone determines the path.
    // The buffer receives at most its declared capacity.
    let count =
        unsafe { K32GetModuleFileNameExW(clone, module, name.as_mut_ptr(), name.len() as u32) }
            as usize;
    if count == 0 || count >= name.len() {
        return None;
    }
    let name = String::from_utf16(&name[..count]).ok()?;
    let path = Path::new(&name);
    let (digest, stock) = stock_dll(path.file_name()?.to_str()?)?;
    let mut file = target.pin_bin_file(stock).ok()?;
    if path.canonicalize().ok()? != bin.join(stock).canonicalize().ok()? {
        return None;
    }
    if !matches_pin(&mut file, digest, 128 * 1024 * 1024) {
        return None;
    }
    let mut info = MODULEINFO::default();
    // Only loader metadata and the fixed DOS header are queried from the clone.
    if unsafe { K32GetModuleInformation(clone, module, &mut info, size_of_val(&info) as u32) } == 0
        || info.lpBaseOfDll != module
        || info.SizeOfImage == 0
    {
        return None;
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let (mut disk, mut loaded) = ([0u8; 64], [0u8; 64]);
    file.read_exact(&mut disk).ok()?;
    let mut count = 0;
    if unsafe {
        ReadProcessMemory(
            clone,
            info.lpBaseOfDll,
            loaded.as_mut_ptr().cast(),
            loaded.len(),
            &mut count,
        )
    } == 0
        || count != loaded.len()
        || disk != loaded
        || &disk[..2] != b"MZ"
    {
        return None;
    }
    let offset = u32::from_le_bytes(disk[60..64].try_into().ok()?);
    if !(64..=4096).contains(&offset) {
        return None;
    }
    file.seek(SeekFrom::Start(u64::from(offset))).ok()?;
    let mut header = [0u8; 84];
    file.read_exact(&mut header).ok()?;
    if &header[..6] != b"PE\0\0\x64\x86"
        || &header[24..26] != b"\x0b\x02"
        || u32::from_le_bytes(header[80..84].try_into().ok()?) != info.SizeOfImage
    {
        return None;
    }
    Some(VerifiedModule {
        size: info.SizeOfImage,
        digest: digest.into(),
        _held: file,
    })
}

fn admit_memory(process: HANDLE) -> io::Result<()> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let mut process_memory = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // Both APIs receive correctly sized initialized output buffers.
    if unsafe { GlobalMemoryStatusEx(&mut memory) } == 0
        || unsafe {
            K32GetProcessMemoryInfo(process, (&raw mut process_memory).cast(), process_memory.cb)
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let private = process_memory.PrivateUsage as u64;
    if private > 16 * GIB
        || memory.ullAvailPhys < 2 * GIB
        || memory.ullAvailPageFile < private.saturating_add(2 * GIB)
    {
        return Err(io::Error::other(
            "Insufficient memory headroom for a process snapshot clone",
        ));
    }
    Ok(())
}

struct Symbols(HANDLE);
impl Drop for Symbols {
    fn drop(&mut self) {
        // The symbol session was initialized with this same valid clone handle.
        unsafe { SymCleanup(self.0) };
    }
}

pub(super) fn capture(
    process: HANDLE,
    pid: u32,
    base: u64,
    size: u32,
    thread: Option<u32>,
    primary_hash: &str,
    mut verify: impl FnMut(HANDLE, u64) -> Option<VerifiedModule>,
) -> io::Result<(u32, u64, u64, Vec<Frame>)> {
    admit_memory(process)?;
    let relative = |pc: u64| pc.checked_sub(base).filter(|rva| *rva < u64::from(size));
    let mut raw = ptr::null_mut();
    // PSS creates a private COW clone and captures contexts in the same call.
    // The process stays pinned and no state is written by this client.
    status(unsafe {
        PssCaptureSnapshot(
            process,
            PSS_CAPTURE_VA_CLONE | PSS_CAPTURE_THREADS | PSS_CAPTURE_THREAD_CONTEXT,
            CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64,
            &mut raw,
        )
    })?;
    let snap = Snapshot(raw);
    let mut clone = PSS_VA_CLONE_INFORMATION::default();
    status(unsafe {
        PssQuerySnapshot(
            snap.0,
            PSS_QUERY_VA_CLONE_INFORMATION,
            (&raw mut clone).cast(),
            size_of_val(&clone) as u32,
        )
    })?;
    let handle = clone.VaCloneHandle;
    if handle.is_null() {
        return Err(io::Error::other("PSS clone handle unavailable"));
    }
    let mut marker = ptr::null_mut();
    status(unsafe { PssWalkMarkerCreate(ptr::null(), &mut marker) })?;
    let marker = Marker(marker);
    let mut candidates = Vec::with_capacity(8);
    for n in 0..=4096 {
        let mut row = PSS_THREAD_ENTRY::default();
        // The walk initializes one thread row, with context lifetime tied to the marker.
        let code = unsafe {
            PssWalkSnapshot(
                snap.0,
                PSS_WALK_THREADS,
                marker.0,
                (&raw mut row).cast(),
                size_of_val(&row) as u32,
            )
        };
        if code == ERROR_NO_MORE_ITEMS {
            break;
        }
        status(code)?;
        if n == 4096 {
            return Err(io::Error::other("PSS thread walk exceeded 4096 entries"));
        }
        if row.ProcessId != pid
            || thread.is_some_and(|wanted| row.ThreadId != wanted)
            || row.ContextRecord.is_null()
            || usize::from(row.SizeOfContextRecord) < size_of::<CONTEXT>()
        {
            continue;
        }
        let source = row.ContextRecord;
        let mut context = CONTEXT::default();
        // Copy only the control and integer fields initialized by the requested flags.
        macro_rules! copy_fields {
            ($($field:ident),*) => { $(context.$field = unsafe { (&raw const (*source).$field).read_unaligned() };)* };
        }
        copy_fields!(ContextFlags);
        let wanted = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
        if context.ContextFlags & wanted != wanted {
            continue;
        }
        context.ContextFlags = wanted;
        copy_fields!(
            Rip, Rsp, Rbp, SegCs, SegSs, EFlags, Rax, Rbx, Rcx, Rdx, Rsi, Rdi, R8, R9, R10, R11,
            R12, R13, R14, R15
        );
        if let Some(rva) = relative(context.Rip) {
            candidates.push((row.ThreadId, ticks(row.CaptureTime), rva, context));
            if candidates.len() == 8 {
                break;
            }
        }
    }
    let &(tid, time, leaf, _) = candidates
        .first()
        .ok_or_else(|| io::Error::other("No sampled thread has a PC in the primary image"))?;
    let local_path = [b'.' as u16, 0];
    // Only this standalone CLI uses DbgHelp. Keep its search path local and
    // target all stack reads at the clone, never the evolving game process.
    unsafe {
        SymSetOptions(
            SYMOPT_DEFERRED_LOADS
                | SYMOPT_IGNORE_CVREC
                | SYMOPT_IGNORE_NT_SYMPATH
                | SYMOPT_DISABLE_SYMSRV_AUTODETECT
                | SYMOPT_NO_PROMPTS
                | SYMOPT_FAIL_CRITICAL_ERRORS,
        );
    }
    if unsafe { SymInitializeW(handle, local_path.as_ptr(), 1) } == 0 {
        eprintln!("Caller unavailable: local DbgHelp initialization failed");
        return Ok((tid, time, leaf, Vec::new()));
    }
    let _symbols = Symbols(handle);
    let mut pinned = BTreeMap::new();
    let mut resolve = |pc| {
        if let Some(rva) = relative(pc) {
            return Some(Frame {
                module: primary_hash.into(),
                rva,
            });
        }
        // Only an identified and admitted module is allowed to continue the walk.
        let base = unsafe { SymGetModuleBase64(handle, pc) };
        if base == 0 {
            return None;
        }
        let module = pinned
            .entry(base)
            .or_insert_with(|| verify(handle, base))
            .as_ref()?;
        let rva = pc
            .checked_sub(base)
            .filter(|rva| *rva < u64::from(module.size))?;
        Some(Frame {
            module: module.digest.clone(),
            rva,
        })
    };
    let mut first_stop = None;
    for (tid, time, leaf, context) in candidates {
        let (callers, stop) = walk_callers(handle, context, &mut resolve);
        if !callers.is_empty() {
            eprintln!("Caller chain stopped: {stop}");
            return Ok((tid, time, leaf, callers));
        }
        first_stop.get_or_insert(stop);
    }
    eprintln!(
        "Caller unavailable for emitted thread: {}",
        first_stop.unwrap_or("no candidate")
    );
    Ok((tid, time, leaf, Vec::new()))
}

fn walk_callers(
    handle: HANDLE,
    mut context: CONTEXT,
    mut resolve: impl FnMut(u64) -> Option<Frame>,
) -> (Vec<Frame>, &'static str) {
    let mut frame = STACKFRAME64::default();
    for (address, offset) in [
        (&mut frame.AddrPC, context.Rip),
        (&mut frame.AddrFrame, context.Rbp),
        (&mut frame.AddrStack, context.Rsp),
    ] {
        address.Offset = offset;
        address.Mode = AddrModeFlat;
    }
    let mut previous = (context.Rip, context.Rsp);
    let mut callers = Vec::with_capacity(16);
    for step in 0..17 {
        // A missing runtime-function entry leaves this unwind step unknown.
        if unsafe { SymFunctionTableAccess64(handle, previous.0) }.is_null() {
            return (callers, "runtime function unavailable");
        }
        // DbgHelp receives its owned mutable copies and a valid clone handle.
        if unsafe {
            StackWalk64(
                0x8664,
                handle,
                ptr::null_mut(),
                &mut frame,
                (&raw mut context).cast(),
                None,
                Some(SymFunctionTableAccess64),
                Some(SymGetModuleBase64),
                None,
            )
        } == 0
        {
            return (callers, "DbgHelp could not unwind the captured stack");
        }
        let next = (frame.AddrPC.Offset, frame.AddrStack.Offset);
        if step == 0 && next == previous {
            continue;
        }
        if next.1 <= previous.1 {
            return (callers, "unwind did not advance the stack");
        }
        let Some(caller) = resolve(next.0) else {
            return (
                callers,
                if next.0 == 0 {
                    "caller PC unavailable"
                } else {
                    "caller PC outside verified images"
                },
            );
        };
        callers.push(caller);
        if callers.len() == 16 {
            return (callers, "16 caller limit reached");
        }
        previous = next;
    }
    (callers, "unwind step limit reached")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_manifest_and_digest_gate_reject_unpinned_modules() -> io::Result<()> {
        assert_eq!(stock_dll("osiris.DLL").unwrap().1, "Osiris.dll");
        for unknown in [
            "kernel32.dll",
            "dxgi.dll",
            "dwrite.dll",
            "bg3.exe",
            "other\\Osiris.dll",
        ] {
            assert!(stock_dll(unknown).is_none(), "{unknown}");
        }
        let path = env::current_exe()?;
        let hash = format!("{:x}", Sha256::digest(std::fs::read(&path)?));
        let mut file = File::open(path)?;
        assert!(matches_pin(&mut file, &hash, 128 * 1024 * 1024));
        assert!(!matches_pin(
            &mut file,
            stock_dll("Osiris.dll").unwrap().0,
            128 * 1024 * 1024
        ));
        assert!(!matches_pin(&mut file, &hash, 1));
        Ok(())
    }
}
