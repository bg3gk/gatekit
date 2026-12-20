use crate::{Result, error};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Diagnostics::{Debug::*, ToolHelp::*},
        Memory::*,
        Threading::*,
    },
};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Region {
    pub base: u64,
    pub size: u64,
    pub protect: u32,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Module {
    pub name: String,
    pub path: String,
    pub base: u64,
    pub size: u32,
}
pub struct Process {
    handle: HANDLE,
    pub pid: u32,
    pub creation_filetime: u64,
}
unsafe impl Send for Process {}
impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}
fn fail() -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::last_os_error().into()
}
fn wide(v: &[u16]) -> String {
    String::from_utf16_lossy(&v[..v.iter().position(|x| *x == 0).unwrap_or(v.len())])
}
impl Process {
    pub(crate) fn private_allocation_base(&self, address: u64) -> Result<u64> {
        let mut memory = unsafe { std::mem::zeroed::<MEMORY_BASIC_INFORMATION>() };
        let bytes = unsafe {
            VirtualQueryEx(
                self.handle,
                address as _,
                &mut memory,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if bytes != std::mem::size_of_val(&memory) || memory.Type != MEM_PRIVATE {
            return Err(error("patch location has no private allocation anchor"));
        }
        Ok(memory.AllocationBase as u64)
    }

    pub fn open(pid: u32, write: bool) -> Result<Self> {
        let rights = PROCESS_QUERY_INFORMATION
            | PROCESS_VM_READ
            | if write {
                PROCESS_VM_WRITE | PROCESS_VM_OPERATION
            } else {
                0
            };
        let handle = unsafe { OpenProcess(rights, 0, pid) };
        if handle.is_null() {
            Err(fail())
        } else {
            let mut process_machine = 0;
            let mut native_machine = 0;
            if unsafe { IsWow64Process2(handle, &mut process_machine, &mut native_machine) } == 0 {
                let e = fail();
                unsafe {
                    CloseHandle(handle);
                }
                return Err(e);
            }
            if process_machine != 0 || native_machine != 0x8664 {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(error(
                    "Tadpole requires native AMD64; WOW64/ARM64 unsupported",
                ));
            }
            let mut creation: FILETIME = unsafe { std::mem::zeroed() };
            let mut exit: FILETIME = unsafe { std::mem::zeroed() };
            let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
            let mut user: FILETIME = unsafe { std::mem::zeroed() };
            if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
                == 0
            {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(fail());
            }
            let creation_filetime =
                ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
            Ok(Self {
                handle,
                pid,
                creation_filetime,
            })
        }
    }
    pub(crate) fn handle(&self) -> HANDLE {
        self.handle
    }
    pub fn read(&self, address: u64, len: usize) -> Result<Vec<u8>> {
        if len > 256 * 1024 * 1024 {
            return Err(error("read exceeds 256 MiB; use chunked snapshots"));
        }
        address
            .checked_add(len as u64)
            .ok_or_else(|| error("address overflow"))?;
        let mut data = vec![0; len];
        let mut n = 0;
        let ok = unsafe {
            ReadProcessMemory(
                self.handle,
                address as _,
                data.as_mut_ptr() as _,
                len,
                &mut n,
            )
        };
        if ok == 0 || n != len {
            return Err(error(format!(
                "read 0x{address:x}: {n}/{len}: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(data)
    }
    /// Compare before writing and verify after. This is not an atomic compare-exchange.
    pub fn write(&self, address: u64, expected: &[u8], replacement: &[u8]) -> Result<()> {
        if expected.len() != replacement.len() {
            return Err(error("expected and replacement lengths differ"));
        }
        if self.read(address, expected.len())? != expected {
            return Err(error("precondition mismatch; nothing written"));
        }
        let mut n = 0;
        let ok = unsafe {
            WriteProcessMemory(
                self.handle,
                address as _,
                replacement.as_ptr() as _,
                replacement.len(),
                &mut n,
            )
        };
        if ok == 0 || n != replacement.len() {
            return Err(error(format!(
                "write incomplete {n}/{}: {}",
                replacement.len(),
                std::io::Error::last_os_error()
            )));
        }
        if unsafe { FlushInstructionCache(self.handle, address as _, n) } == 0 {
            return Err(error(format!(
                "bytes were written but instruction-cache flush failed: {}; target state is modified",
                std::io::Error::last_os_error()
            )));
        }
        if self.read(address, n)? != replacement {
            return Err(error("post-write verification failed"));
        }
        Ok(())
    }
    pub fn regions(&self) -> Result<Vec<Region>> {
        let mut out = vec![];
        let mut info: windows_sys::Win32::System::SystemInformation::SYSTEM_INFO =
            unsafe { std::mem::zeroed() };
        unsafe {
            windows_sys::Win32::System::SystemInformation::GetSystemInfo(&mut info);
        };
        let maximum = info.lpMaximumApplicationAddress as u64;
        let mut addr = 0u64;
        while addr <= maximum {
            let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { VirtualQueryEx(self.handle, addr as _, &mut m, std::mem::size_of_val(&m)) }
                == 0
            {
                return Err(fail());
            }
            let p = m.Protect;
            let valid = m.State == MEM_COMMIT && p & (PAGE_GUARD | PAGE_NOACCESS) == 0;
            out.push(Region {
                base: m.BaseAddress as u64,
                size: m.RegionSize as u64,
                protect: p,
                readable: valid
                    && p & (PAGE_READONLY
                        | PAGE_READWRITE
                        | PAGE_WRITECOPY
                        | PAGE_EXECUTE_READ
                        | PAGE_EXECUTE_READWRITE
                        | PAGE_EXECUTE_WRITECOPY)
                        != 0,
                writable: valid
                    && p & (PAGE_READWRITE
                        | PAGE_WRITECOPY
                        | PAGE_EXECUTE_READWRITE
                        | PAGE_EXECUTE_WRITECOPY)
                        != 0,
                executable: valid
                    && p & (PAGE_EXECUTE
                        | PAGE_EXECUTE_READ
                        | PAGE_EXECUTE_READWRITE
                        | PAGE_EXECUTE_WRITECOPY)
                        != 0,
            });
            let Some(next) = (m.BaseAddress as u64).checked_add(m.RegionSize as u64) else {
                return Err(error("virtual region extent overflow"));
            };
            if next <= addr {
                return Err(error("VirtualQueryEx did not advance"));
            }
            addr = next;
        }
        Ok(out)
    }
    pub fn modules(&self) -> Result<Vec<Module>> {
        unsafe {
            let mut h = INVALID_HANDLE_VALUE;
            for attempt in 0..8 {
                h = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, self.pid);
                if h != INVALID_HANDLE_VALUE || GetLastError() != ERROR_BAD_LENGTH || attempt == 7 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if h == INVALID_HANDLE_VALUE {
                return Err(fail());
            }
            let mut m: MODULEENTRY32W = std::mem::zeroed();
            m.dwSize = std::mem::size_of_val(&m) as _;
            let mut out = vec![];
            let mut ok = Module32FirstW(h, &mut m);
            while ok != 0 {
                out.push(Module {
                    name: wide(&m.szModule),
                    path: wide(&m.szExePath),
                    base: m.modBaseAddr as u64,
                    size: m.modBaseSize,
                });
                ok = Module32NextW(h, &mut m);
            }
            let end_error = GetLastError();
            CloseHandle(h);
            if end_error != ERROR_NO_MORE_FILES {
                return Err(std::io::Error::from_raw_os_error(end_error as i32).into());
            }
            Ok(out)
        }
    }
    pub fn pointer(&self, base: u64, offsets: &[i64]) -> Result<u64> {
        let mut a = base;
        for off in offsets {
            let p = u64::from_le_bytes(self.read(a, 8)?.try_into().unwrap());
            a = p
                .checked_add_signed(*off)
                .ok_or_else(|| error("pointer overflow"))?;
        }
        Ok(a)
    }
}
pub fn processes() -> Result<Vec<(u32, String)>> {
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if h == INVALID_HANDLE_VALUE {
            return Err(fail());
        }
        let mut p: PROCESSENTRY32W = std::mem::zeroed();
        p.dwSize = std::mem::size_of_val(&p) as _;
        let mut out = vec![];
        let mut ok = Process32FirstW(h, &mut p);
        while ok != 0 {
            out.push((p.th32ProcessID, wide(&p.szExeFile)));
            ok = Process32NextW(h, &mut p);
        }
        let end_error = GetLastError();
        CloseHandle(h);
        if end_error != ERROR_NO_MORE_FILES {
            return Err(std::io::Error::from_raw_os_error(end_error as i32).into());
        }
        Ok(out)
    }
}

pub fn threads(pid: u32) -> Result<Vec<u32>> {
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if h == INVALID_HANDLE_VALUE {
            return Err(fail());
        }
        let mut t: THREADENTRY32 = std::mem::zeroed();
        t.dwSize = std::mem::size_of_val(&t) as _;
        let mut result = vec![];
        let mut ok = Thread32First(h, &mut t);
        while ok != 0 {
            if t.th32OwnerProcessID == pid {
                result.push(t.th32ThreadID)
            }
            ok = Thread32Next(h, &mut t);
        }
        let end_error = GetLastError();
        CloseHandle(h);
        if end_error != ERROR_NO_MORE_FILES {
            return Err(std::io::Error::from_raw_os_error(end_error as i32).into());
        }
        Ok(result)
    }
}

impl Process {
    /// Temporarily permit a bounded single-region code patch, then restore page protection.
    /// Caller must arrange a quiescent execution point. Multi-byte writes are not atomic.
    pub(crate) fn patch(&self, address: u64, expected: &[u8], replacement: &[u8]) -> Result<()> {
        if expected.is_empty()
            || expected.len() != replacement.len()
            || expected.len() > 1024 * 1024
        {
            return Err(error("patch requires equal nonempty buffers <=1 MiB"));
        }
        let end = address
            .checked_add(expected.len() as u64)
            .ok_or_else(|| error("patch overflow"))?;
        let region = self
            .regions()?
            .into_iter()
            .find(|r| r.base <= address && end <= r.base + r.size && r.readable)
            .ok_or_else(|| error("patch must fit one committed readable region"))?;
        if self.read(address, expected.len())? != expected {
            return Err(error("patch precondition mismatch"));
        }
        unsafe {
            let mut old = 0;
            if VirtualProtectEx(
                self.handle,
                address as _,
                expected.len(),
                PAGE_EXECUTE_READWRITE,
                &mut old,
            ) == 0
            {
                return Err(fail());
            }
            let result = self.write(address, expected, replacement);
            let mut ignored = 0;
            let restored =
                VirtualProtectEx(self.handle, address as _, expected.len(), old, &mut ignored);
            if restored == 0 {
                return Err(error(format!(
                    "PROTECTION RESTORE FAILED at {address:#x}, original {old:#x}, region {:#x}; write result {result:?}: {}",
                    region.base,
                    std::io::Error::last_os_error()
                )));
            }
            result
        }
    }
}
