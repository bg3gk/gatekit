//! DbgHelp x64 unwind from a paused thread/context, serialized and without remote symbol search.
use crate::{Result, error, memory::Process};
use serde::Serialize;
use std::sync::Mutex;
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::Debug::*, Threading::*},
};
/// Embedders using DbgHelp themselves should share this lock for all DbgHelp calls.
pub static DBGHELP_LOCK: Mutex<()> = Mutex::new(());
#[derive(Debug, Serialize)]
pub struct Frame {
    pub pc: u64,
    pub sp: u64,
    pub module: Option<String>,
    pub rva: Option<u64>,
    pub symbol: Option<String>,
    pub displacement: Option<u64>,
    /// DbgHelp can return a distant nearest export; it is not necessarily this function's name.
    pub symbol_relation: Option<&'static str>,
}
#[derive(Debug, Serialize)]
pub struct StackTrace {
    pub frames: Vec<Frame>,
    pub truncated: bool,
    pub stop_reason: String,
    pub complete: bool,
    pub provenance: &'static str,
}
#[repr(C, align(16))]
struct Aligned(CONTEXT);
struct Symbols {
    handle: HANDLE,
    old_options: u32,
}
impl Drop for Symbols {
    fn drop(&mut self) {
        unsafe {
            SymCleanup(self.handle);
            SymSetOptions(self.old_options);
        }
    }
}
/// Caller must ensure the target thread is stopped for the duration of this call.
pub(crate) fn from_context(
    p: &Process,
    thread: HANDLE,
    context: &CONTEXT,
    limit: usize,
) -> Result<StackTrace> {
    if limit == 0 || limit > 256 {
        return Err(error("stack frame limit must be 1..256"));
    }
    let _lock = DBGHELP_LOCK
        .lock()
        .map_err(|_| error("DbgHelp mutex poisoned"))?;
    unsafe {
        let old_options = SymGetOptions();
        SymSetOptions(
            old_options
                | SYMOPT_DEFERRED_LOADS
                | SYMOPT_PUBLICS_ONLY
                | SYMOPT_NO_PROMPTS
                | SYMOPT_FAIL_CRITICAL_ERRORS
                | SYMOPT_NO_IMAGE_SEARCH
                | SYMOPT_DISABLE_SYMSRV_AUTODETECT,
        );
        let empty = [0u16];
        if SymInitializeW(p.handle(), empty.as_ptr(), 1) == 0 {
            SymSetOptions(old_options);
            return Err(std::io::Error::last_os_error().into());
        }
        let _symbols = Symbols {
            handle: p.handle(),
            old_options,
        };
        let modules = p.modules()?;
        let mut storage = Aligned(*context);
        let c = &mut storage.0;
        let mut frame: STACKFRAME64 = std::mem::zeroed();
        frame.AddrPC.Offset = c.Rip;
        frame.AddrPC.Mode = AddrModeFlat;
        frame.AddrStack.Offset = c.Rsp;
        frame.AddrStack.Mode = AddrModeFlat;
        frame.AddrFrame.Offset = c.Rbp;
        frame.AddrFrame.Mode = AddrModeFlat;
        let mut frames = vec![];
        let mut stop_reason = "frame_limit".to_owned();
        let mut duplicate_seen = false;
        for _ in 0..limit + 1 {
            let pc = frame.AddrPC.Offset;
            let sp = frame.AddrStack.Offset;
            if pc == 0 {
                stop_reason = "zero_pc".into();
                break;
            }
            let duplicate = frames
                .last()
                .is_some_and(|last: &Frame| last.pc == pc && last.sp == sp);
            if duplicate {
                if duplicate_seen {
                    stop_reason = "unwind_no_progress".into();
                    break;
                }
                duplicate_seen = true;
            } else {
                duplicate_seen = false;
                let module = modules
                    .iter()
                    .find(|m| pc >= m.base && pc - m.base < m.size as u64);
                let mut buffer =
                    vec![0u64; (std::mem::size_of::<SYMBOL_INFO>() + 1024).div_ceil(8)];
                let info = buffer.as_mut_ptr() as *mut SYMBOL_INFO;
                (*info).SizeOfStruct = std::mem::size_of::<SYMBOL_INFO>() as u32;
                (*info).MaxNameLen = 1024;
                let mut displacement = 0;
                let named = SymFromAddr(p.handle(), pc, &mut displacement, info) != 0;
                let symbol = if named {
                    let name = std::slice::from_raw_parts(
                        (*info).Name.as_ptr() as *const u8,
                        ((*info).NameLen as usize).min(1023),
                    );
                    Some(String::from_utf8_lossy(name).into_owned())
                } else {
                    None
                };
                frames.push(Frame {
                    pc,
                    sp,
                    module: module.map(|m| m.name.clone()),
                    rva: module.map(|m| pc - m.base),
                    symbol,
                    displacement: if named { Some(displacement) } else { None },
                    symbol_relation: if named {
                        Some(if displacement == 0 {
                            "exact_address"
                        } else {
                            "nearest_preceding_symbol_not_verified_function_owner"
                        })
                    } else {
                        None
                    },
                });
                if frames.len() >= limit {
                    break;
                }
            }
            if StackWalk64(
                0x8664,
                p.handle(),
                thread,
                &mut frame,
                c as *mut CONTEXT as _,
                None,
                Some(SymFunctionTableAccess64),
                Some(SymGetModuleBase64),
                None,
            ) == 0
            {
                stop_reason = "unwind_end_or_metadata_unavailable".into();
                break;
            }
        }
        Ok(StackTrace {
            truncated: frames.len() >= limit,
            frames,
            stop_reason,
            complete: false,
            provenance: "DbgHelp public-symbol/PE unwind; no remote symbol server configured; frame chain can stop on unavailable metadata",
        })
    }
}
pub fn capture(p: &Process, tid: u32, limit: usize) -> Result<StackTrace> {
    if p.pid == std::process::id() {
        return Err(error("stack capture requires an external process"));
    }
    if !crate::memory::threads(p.pid)?.contains(&tid) {
        return Err(error("thread does not belong to process"));
    }
    unsafe {
        let thread = OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
            0,
            tid,
        );
        if thread.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        struct Thread {
            handle: HANDLE,
            suspended: bool,
        }
        impl Drop for Thread {
            fn drop(&mut self) {
                unsafe {
                    if self.suspended {
                        ResumeThread(self.handle);
                    }
                    CloseHandle(self.handle);
                }
            }
        }
        let mut guard = Thread {
            handle: thread,
            suspended: false,
        };
        if SuspendThread(thread) == u32::MAX {
            return Err(std::io::Error::last_os_error().into());
        }
        guard.suspended = true;
        let mut c = Aligned(std::mem::zeroed());
        c.0.ContextFlags = CONTEXT_ALL_AMD64;
        if GetThreadContext(thread, &mut c.0) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        from_context(p, thread, &c.0, limit)
    }
}
