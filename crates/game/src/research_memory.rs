//! Streaming memory operations on a verified private DX11 process.

use std::{
    ffi::c_void,
    fs::File,
    io::{self, Read, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    System::{
        Diagnostics::{
            Debug::{FlushInstructionCache, ReadProcessMemory, WriteProcessMemory},
            ToolHelp::{
                CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW,
                TH32CS_SNAPMODULE,
            },
        },
        Memory::*,
        Threading::*,
    },
};

use crate::Target;

const CHUNK: usize = 64 * 1024;

pub(crate) fn run(
    target: &Target,
    session: &str,
    operation: &str,
    location: &str,
    path: &Path,
    tail: &[String],
) -> io::Result<()> {
    let writable = operation == "memory-write";
    let length = match tail {
        [] if writable => None,
        [length] if !writable => Some(parse_number(length)?),
        _ => {
            return Err(io::Error::other(
                "Expected memory-read ADDRESS NEW_OUTPUT LENGTH or memory-write ADDRESS INPUT",
            ));
        }
    };
    let address = if let Some((name, offset)) = location.rsplit_once('+') {
        MemoryAddress::Module {
            name,
            offset: parse_number(offset)?,
        }
    } else {
        MemoryAddress::Absolute(parse_number(location)?)
    };
    let mut memory = ResearchMemory::open(target, session, writable)?;
    let mut report = io::stdout().lock();
    writeln!(
        report,
        "schema=gatekit-research-memory-v1\nsession={session}\npid={}\nprocess_creation_filetime={}\nrenderer=dx11\nexecutable_sha256={}",
        target.pid(),
        memory.creation,
        target.image_sha256()
    )?;
    let progress = if let Some(length) = length {
        let mut file = File::options().write(true).create_new(true).open(path)?;
        let progress = memory.read(address, length, &mut file)?;
        file.sync_all()?;
        progress
    } else {
        let mut file = File::open(path)?;
        let length = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
        memory.write(address, length, &mut file, |event| {
            writeln!(
                report,
                "chunk={:#x}\nwritten={}",
                event.address, event.written
            )?;
            write_hex(&mut report, "before", event.before)?;
            write_hex(&mut report, "requested", event.requested)?;
            write_hex(&mut report, "after", event.after)
        })?
    };
    writeln!(
        report,
        "address={:#x}\nrequested_bytes={}\ntransferred_bytes={}",
        progress.address, progress.requested, progress.transferred
    )?;
    if let Some(error) = progress.error {
        writeln!(
            report,
            "status=partial-or-failed\nreason={}\nrecord_complete=true",
            error.to_string().replace(['\r', '\n'], " ")
        )?;
        return Err(error);
    }
    writeln!(report, "status=success\nrecord_complete=true")
}

fn parse_number(text: &str) -> io::Result<usize> {
    text.strip_prefix("0x")
        .map_or_else(|| text.parse(), |hex| usize::from_str_radix(hex, 16))
        .map_err(io::Error::other)
}

fn write_hex(output: &mut impl Write, label: &str, bytes: &[u8]) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut line = Vec::with_capacity(label.len() + 1 + bytes.len() * 2 + 1);
    line.extend_from_slice(label.as_bytes());
    line.push(b'=');
    for byte in bytes {
        line.push(HEX[usize::from(byte >> 4)]);
        line.push(HEX[usize::from(byte & 15)]);
    }
    line.push(b'\n');
    output.write_all(&line)
}

#[derive(Clone, Copy)]
pub enum MemoryAddress<'a> {
    Absolute(usize),
    Module { name: &'a str, offset: usize },
}

/// Requested and transferred ranges share the same start address. A partial
/// transfer ends at `address + transferred`.
#[derive(Debug)]
pub struct MemoryProgress {
    pub address: usize,
    pub requested: usize,
    pub transferred: usize,
    pub error: Option<io::Error>,
}

pub struct WriteObservation<'a> {
    pub address: usize,
    pub before: &'a [u8],
    pub requested: &'a [u8],
    pub written: usize,
    pub after: &'a [u8],
}

pub struct ResearchMemory {
    pid: u32,
    creation: u64,
    process: OwnedHandle,
    writable: bool,
}

impl ResearchMemory {
    pub fn open(target: &Target, session: &str, writable: bool) -> io::Result<Self> {
        if target.renderer() != "dx11" {
            return Err(io::Error::other(
                "Research memory requires the private DX11 renderer",
            ));
        }
        let creation = target.verify_loader_session(session)?;
        let mut access = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE;
        if writable {
            access |= PROCESS_VM_WRITE | PROCESS_VM_OPERATION;
        }
        let handle = unsafe { OpenProcess(access, 0, target.pid()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let process = unsafe { OwnedHandle::from_raw_handle(handle) };
        let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        if unsafe { GetProcessTimes(handle, &mut created, &mut exit, &mut kernel, &mut user) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let actual = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        if actual != creation {
            return Err(io::Error::other("Renderer lifetime changed"));
        }
        let memory = Self {
            pid: target.pid(),
            creation,
            process,
            writable,
        };
        memory.check_alive()?;
        Ok(memory)
    }

    pub fn read(
        &self,
        address: MemoryAddress<'_>,
        length: usize,
        output: &mut impl Write,
    ) -> io::Result<MemoryProgress> {
        self.transfer(address, length, |start, protection, buffer, progress| {
            check_readable(protection)?;
            let (count, result) = read_bytes(self.process.as_raw_handle(), start, buffer);
            progress.transferred += count;
            output.write_all(&buffer[..count])?;
            result
        })
    }

    pub fn write(
        &mut self,
        address: MemoryAddress<'_>,
        length: usize,
        input: &mut impl Read,
        mut observe: impl FnMut(WriteObservation<'_>) -> io::Result<()>,
    ) -> io::Result<MemoryProgress> {
        if !self.writable {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Memory was opened read-only",
            ));
        }
        let mut before = vec![0; CHUNK];
        let mut after = vec![0; CHUNK];
        self.transfer(address, length, |start, protection, requested, progress| {
            check_readable(protection)?;
            input.read_exact(requested)?;
            let handle = self.process.as_raw_handle();
            let before = &mut before[..requested.len()];
            read_bytes(handle, start, before).1?;
            let (written, result) = write_bytes(handle, start, protection, requested);
            progress.transferred += written;
            let after = &mut after[..requested.len()];
            let (verified, readback) = read_bytes(handle, start, after);
            observe(WriteObservation {
                address: start,
                before,
                requested,
                written,
                after: &after[..verified],
            })?;
            result?;
            readback?;
            if after != requested {
                return Err(io::Error::other("Readback differs from requested bytes"));
            }
            Ok(())
        })
    }

    fn transfer(
        &self,
        address: MemoryAddress<'_>,
        length: usize,
        mut operation: impl FnMut(usize, u32, &mut [u8], &mut MemoryProgress) -> io::Result<()>,
    ) -> io::Result<MemoryProgress> {
        self.check_alive()?;
        let (address, module_base) = match address {
            MemoryAddress::Absolute(address) => (address, None),
            MemoryAddress::Module { name, offset } => {
                let (address, base) = module_address(self.pid, name, offset, length)?;
                self.check_alive()?;
                (address, Some(base))
            }
        };
        let end = address
            .checked_add(length)
            .ok_or_else(|| io::Error::other("Range overflows address space"))?;
        let mut progress = MemoryProgress {
            address,
            requested: length,
            transferred: 0,
            error: None,
        };
        if length == 0 {
            return Ok(progress);
        }
        let mut buffer = vec![0; length.min(CHUNK)];
        let mut start = address;
        while start < end {
            let result = (|| {
                let region = query(self.process.as_raw_handle(), start)?;
                if module_base.is_some_and(|base| {
                    region.Type != MEM_IMAGE || region.AllocationBase as usize != base
                }) {
                    return Err(io::Error::other("Module mapping changed"));
                }
                let region_end = (region.BaseAddress as usize)
                    .checked_add(region.RegionSize)
                    .filter(|limit| *limit > start)
                    .ok_or_else(|| io::Error::other("Invalid virtual memory region"))?;
                let length = (end.min(region_end) - start).min(buffer.len());
                operation(start, region.Protect, &mut buffer[..length], &mut progress)?;
                start += length;
                Ok(())
            })();
            if let Err(error) = result {
                progress.error = Some(error);
                break;
            }
        }
        Ok(progress)
    }

    fn check_alive(&self) -> io::Result<()> {
        if unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(io::Error::other("Verified renderer is no longer running"));
        }
        Ok(())
    }
}

fn module_address(
    pid: u32,
    name: &str,
    offset: usize,
    length: usize,
) -> io::Result<(usize, usize)> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = MODULEENTRY32W {
        dwSize: size_of::<MODULEENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Module32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut found = None;
    loop {
        let end = entry
            .szModule
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szModule.len());
        if String::from_utf16_lossy(&entry.szModule[..end]).eq_ignore_ascii_case(name)
            && found
                .replace((entry.modBaseAddr as usize, entry.modBaseSize as usize))
                .is_some()
        {
            return Err(io::Error::other("Module name is ambiguous"));
        }
        if unsafe { Module32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(error);
        }
    }
    let (base, size) = found.ok_or_else(|| io::Error::other("Module is not loaded"))?;
    if !offset.checked_add(length).is_some_and(|end| end <= size) {
        return Err(io::Error::other("Range extends beyond the loaded module"));
    }
    let address = base
        .checked_add(offset)
        .ok_or_else(|| io::Error::other("Module address overflow"))?;
    Ok((address, base))
}

fn query(process: HANDLE, address: usize) -> io::Result<MEMORY_BASIC_INFORMATION> {
    let mut region = MEMORY_BASIC_INFORMATION::default();
    let size = size_of_val(&region);
    if unsafe { VirtualQueryEx(process, address as *const c_void, &mut region, size) } != size {
        return Err(io::Error::last_os_error());
    }
    if region.State != MEM_COMMIT {
        return Err(io::Error::other("Memory is not committed"));
    }
    Ok(region)
}

fn check_readable(protection: u32) -> io::Result<()> {
    if protection & PAGE_GUARD != 0 || protection & 0xff == PAGE_NOACCESS {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Memory is guarded or inaccessible",
        ));
    }
    Ok(())
}

fn read_bytes(process: HANDLE, address: usize, bytes: &mut [u8]) -> (usize, io::Result<()>) {
    let mut count = 0;
    let ok = unsafe {
        ReadProcessMemory(
            process,
            address as _,
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            &mut count,
        )
    };
    (count, transfer_result(ok, count, bytes.len()))
}

fn transfer_result(ok: i32, count: usize, expected: usize) -> io::Result<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if count != expected {
        return Err(io::Error::other(
            "Windows reported a partial memory transfer",
        ));
    }
    Ok(())
}

fn write_bytes(
    process: HANDLE,
    address: usize,
    protection: u32,
    bytes: &[u8],
) -> (usize, io::Result<()>) {
    let pointer = address as *mut c_void;
    let executable = matches!(
        protection & 0xff,
        PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    );
    let writable = matches!(
        protection & 0xff,
        PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    );
    let mut previous = 0;
    if !writable {
        let desired = if executable {
            PAGE_EXECUTE_READWRITE
        } else {
            PAGE_READWRITE
        };
        if unsafe { VirtualProtectEx(process, pointer, bytes.len(), desired, &mut previous) } == 0 {
            return (0, Err(io::Error::last_os_error()));
        }
    }
    let mut count = 0;
    let ok = unsafe {
        WriteProcessMemory(
            process,
            pointer,
            bytes.as_ptr().cast(),
            bytes.len(),
            &mut count,
        )
    };
    let write = transfer_result(ok, count, bytes.len());
    let flush = if executable
        && count != 0
        && unsafe { FlushInstructionCache(process, pointer, count) } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    };
    let mut replaced = 0;
    if !writable
        && unsafe { VirtualProtectEx(process, pointer, bytes.len(), previous, &mut replaced) } == 0
    {
        let error = io::Error::last_os_error();
        return (
            count,
            Err(io::Error::other(format!(
                "Could not restore page protection: {error}"
            ))),
        );
    }
    (count, write.and(flush))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

    struct Pages(*mut c_void);

    impl Drop for Pages {
        fn drop(&mut self) {
            unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn cross_page_operations_report_prefix_and_restore_protection() -> io::Result<()> {
        let mut system = SYSTEM_INFO::default();
        unsafe { GetSystemInfo(&mut system) };
        let page = system.dwPageSize as usize;
        let pages = Pages(unsafe {
            VirtualAlloc(
                ptr::null(),
                3 * page,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        });
        assert!(!pages.0.is_null());
        let base = pages.0 as usize;
        let mut original = 0;
        assert_ne!(
            unsafe { VirtualProtect((base + page) as _, page, PAGE_READONLY, &mut original) },
            0
        );
        assert_ne!(
            unsafe { VirtualProtect((base + 2 * page) as _, page, PAGE_NOACCESS, &mut original) },
            0
        );

        let mut memory = fixture_memory();
        let start = base + page - 2;
        let size = page + 4;
        let mut input = vec![0x5a; size];
        let write = memory.write(
            MemoryAddress::Absolute(start),
            size,
            &mut input.as_slice(),
            |chunk| {
                assert!(chunk.before.iter().all(|&byte| byte == 0));
                assert_eq!(chunk.after, chunk.requested);
                assert_eq!(chunk.written, chunk.requested.len());
                Ok(())
            },
        )?;
        assert_eq!(write.transferred, page + 2);
        assert!(write.error.is_some());
        assert_eq!(
            query(memory.process.as_raw_handle(), base + page)?.Protect,
            PAGE_READONLY
        );

        let mut output = Vec::new();
        let read = memory.read(MemoryAddress::Absolute(start), size, &mut output)?;
        assert_eq!(read.transferred, page + 2);
        assert!(read.error.is_some());
        input.truncate(page + 2);
        assert_eq!(output, input);
        assert!(
            memory
                .read(MemoryAddress::Absolute(usize::MAX), 2, &mut output)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn verification_streams_executable_bytes_across_chunks() -> io::Result<()> {
        let size = 3 * CHUNK + 7;
        let pages = Pages(unsafe {
            VirtualAlloc(
                ptr::null(),
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READ,
            )
        });
        assert!(!pages.0.is_null());
        let start = pages.0 as usize;
        let mut memory = fixture_memory();
        let pattern: Vec<_> = (0..size).map(|index| (index % 251) as u8).collect();
        let mut offset = 0;
        let result = memory.write(
            MemoryAddress::Absolute(start),
            size,
            &mut pattern.as_slice(),
            |chunk| {
                assert_eq!(chunk.address, start + offset);
                assert!(chunk.before.iter().all(|&byte| byte == 0));
                assert_eq!(chunk.after, &pattern[offset..offset + chunk.written]);
                offset += chunk.written;
                Ok(())
            },
        )?;
        assert!(result.error.is_none());
        assert_eq!(result.transferred, size);
        assert_eq!(offset, size);
        assert_eq!(
            query(memory.process.as_raw_handle(), start)?.Protect,
            PAGE_EXECUTE_READ
        );

        let mut output = Vec::new();
        let result = memory.read(MemoryAddress::Absolute(start), size, &mut output)?;
        assert!(result.error.is_none());
        assert_eq!(output, pattern);
        Ok(())
    }

    fn fixture_memory() -> ResearchMemory {
        let pid = std::process::id();
        let raw = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION
                    | PROCESS_VM_READ
                    | PROCESS_VM_WRITE
                    | PROCESS_VM_OPERATION
                    | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        assert!(!raw.is_null());
        ResearchMemory {
            pid,
            creation: 0,
            process: unsafe { OwnedHandle::from_raw_handle(raw) },
            writable: true,
        }
    }
}
