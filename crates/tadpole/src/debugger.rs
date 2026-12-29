//! Bounded hardware data watch. Captures post-instruction RIP (x86 data breakpoint semantics).
use crate::{Result, error};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::Debug::*, Threading::*},
};
#[derive(Debug, Serialize)]
pub struct Hit {
    pub kind: &'static str,
    pub sequence: u64,
    pub observed_unix_ns: String,
    pub since_arm_ns: String,
    pub tid: u32,
    pub rip: u64,
    pub rsp: u64,
    pub rax: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub r8: u64,
    pub r9: u64,
    pub rflags: u32,
    pub registers: BTreeMap<String, u64>,
    pub floating: FloatingContext,
    pub stack: Option<crate::stacks::StackTrace>,
    pub stack_error: Option<String>,
    pub memory: Vec<CapturedMemory>,
    pub code: CapturedCode,
    pub watched: Option<WatchedValue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub watch_slots: Vec<WatchSlotHit>,
    pub next_code: Option<CapturedCode>,
}
#[derive(Debug, Serialize)]
pub struct WatchSlotHit {
    pub slot: usize,
    pub value: WatchedValue,
}
#[derive(Debug, Serialize)]
pub struct WatchedValue {
    pub address: u64,
    pub bytes: Option<Vec<u8>>,
    pub hex: Option<String>,
    pub error: Option<String>,
}
fn watched_value(process: &crate::memory::Process, address: u64, size: usize) -> WatchedValue {
    match process.read(address, size) {
        Ok(bytes) => WatchedValue {
            address,
            hex: Some(crate::analysis::hex(&bytes)),
            bytes: Some(bytes),
            error: None,
        },
        Err(e) => WatchedValue {
            address,
            bytes: None,
            hex: None,
            error: Some(e.to_string()),
        },
    }
}
#[derive(Debug, Serialize)]
pub struct CapturedCode {
    pub address: Option<u64>,
    pub bytes: Option<Vec<u8>>,
    pub hex: Option<String>,
    pub instruction: Option<crate::analysis::Instruction>,
    pub error: Option<String>,
    pub semantics: &'static str,
}
fn capture_code(process: &crate::memory::Process, rip: u64, execute: bool) -> CapturedCode {
    let semantics = if execute {
        "instruction at captured RIP before execution"
    } else {
        "up to 15 bytes before post-access RIP; instruction boundary ambiguous"
    };
    for len in (1..=15).rev() {
        let address = if execute {
            Some(rip)
        } else {
            rip.checked_sub(len as u64)
        };
        if let Some(address) = address
            && let Ok(bytes) = process.read(address, len)
        {
            let instruction = if execute {
                crate::analysis::instruction(&bytes, address)
            } else {
                None
            };
            return CapturedCode {
                address: Some(address),
                hex: Some(crate::analysis::hex(&bytes)),
                bytes: Some(bytes),
                instruction,
                error: None,
                semantics,
            };
        }
    }
    CapturedCode {
        address: None,
        bytes: None,
        hex: None,
        instruction: None,
        error: Some("code bytes unavailable at debug stop".into()),
        semantics,
    }
}
#[derive(Clone, Debug, serde::Deserialize, Serialize)]
pub struct MemoryProbe {
    pub register: String,
    #[serde(default)]
    pub offset: i64,
    pub size: usize,
}
#[derive(Debug, Serialize)]
pub struct CapturedMemory {
    pub register: String,
    pub address: Option<u64>,
    pub bytes: Option<Vec<u8>>,
    pub hex: Option<String>,
    pub error: Option<String>,
}
fn capture_memory(
    p: &crate::memory::Process,
    c: &CONTEXT,
    probes: &[MemoryProbe],
) -> Vec<CapturedMemory> {
    let registers = integer_registers(c);
    probes
        .iter()
        .map(|probe| {
            let address = registers
                .get(&probe.register.to_ascii_lowercase())
                .and_then(|value| value.checked_add_signed(probe.offset));
            let read = address
                .ok_or_else(|| error("unknown register or address overflow"))
                .and_then(|at| p.read(at, probe.size));
            match read {
                Ok(bytes) => CapturedMemory {
                    register: probe.register.clone(),
                    address,
                    hex: Some(crate::analysis::hex(&bytes)),
                    bytes: Some(bytes),
                    error: None,
                },
                Err(e) => CapturedMemory {
                    register: probe.register.clone(),
                    address,
                    bytes: None,
                    hex: None,
                    error: Some(e.to_string()),
                },
            }
        })
        .collect()
}
#[repr(C, align(16))]
struct AlignedContext(CONTEXT);
#[derive(Clone, Copy, Serialize)]
pub struct WatchPoint {
    pub address: u64,
    pub size: u64,
    pub read_write: bool,
}

struct HardwareSlots {
    points: Vec<WatchPoint>,
    enabled: u64,
    settings: u64,
    settings_mask: u64,
}

impl HardwareSlots {
    fn new(points: Vec<WatchPoint>, execute: bool) -> Result<Self> {
        if points.is_empty() || points.len() > 4 {
            return Err(error("hardware watch requires 1..4 slots"));
        }
        let mut enabled = 0;
        let mut settings = 0;
        let mut settings_mask = 0;
        for (index, point) in points.iter().enumerate() {
            if execute {
                if point.size != 1 || point.read_write {
                    return Err(error("execution points require size=1, read_write=false"));
                }
                if points[..index]
                    .iter()
                    .any(|other| other.address == point.address)
                {
                    return Err(error("execution points must be distinct"));
                }
            }
            if ![1, 2, 4, 8].contains(&point.size) || !point.address.is_multiple_of(point.size) {
                return Err(error("watch requires aligned size 1/2/4/8"));
            }
            let mode = if execute {
                0
            } else if point.read_write {
                3
            } else {
                1
            };
            let length = match point.size {
                1 => 0,
                2 => 1,
                4 => 3,
                _ => 2,
            };
            let shift = 16 + index * 4;
            settings |= (mode | (length << 2)) << shift;
            settings_mask |= 15 << shift;
            enabled |= 1 << (index * 2);
        }
        Ok(Self {
            points,
            enabled,
            settings,
            settings_mask,
        })
    }

    fn matches(&self, context: &CONTEXT) -> bool {
        let addresses = [context.Dr0, context.Dr1, context.Dr2, context.Dr3];
        context.Dr7 & 0xff == self.enabled
            && context.Dr7 & self.settings_mask == self.settings
            && self
                .points
                .iter()
                .zip(addresses)
                .all(|(point, address)| point.address == address)
    }

    fn arm(&self, context: &mut CONTEXT) {
        let registers = [
            &mut context.Dr0,
            &mut context.Dr1,
            &mut context.Dr2,
            &mut context.Dr3,
        ];
        for (register, point) in registers.into_iter().zip(&self.points) {
            *register = point.address;
        }
        context.Dr6 = 0;
        context.Dr7 = (context.Dr7 & !self.settings_mask) | self.enabled | self.settings;
    }

    fn hit_mask(&self) -> u64 {
        (1 << self.points.len()) - 1
    }
}

struct SavedDebugRegisters {
    addresses: [u64; 4],
    status: u64,
    control: u64,
    flags: u32,
}

struct Debugger {
    pid: u32,
    saved: BTreeMap<u32, SavedDebugRegisters>,
    pending: Option<(u32, u32, i32)>,
}
impl Debugger {
    unsafe fn arm(&mut self, tid: u32, slots: &HardwareSlots) -> Result<()> {
        unsafe {
            let h = OpenThread(
                THREAD_GET_CONTEXT
                    | THREAD_SET_CONTEXT
                    | THREAD_SUSPEND_RESUME
                    | THREAD_QUERY_LIMITED_INFORMATION,
                0,
                tid,
            );
            if h.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let result = (|| {
                if GetProcessIdOfThread(h) != self.pid {
                    return Err(error("debug event thread identity changed"));
                }
                let mut storage = AlignedContext(std::mem::zeroed());
                let c = &mut storage.0;
                c.ContextFlags = CONTEXT_ALL_AMD64;
                if GetThreadContext(h, c) == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                if c.EFlags & 0x100 != 0
                    || (c.Dr7 & 0xff != 0 && !(self.saved.contains_key(&tid) && slots.matches(c)))
                {
                    return Err(error("active debug registers belong to another owner"));
                }
                self.saved.entry(tid).or_insert(SavedDebugRegisters {
                    addresses: [c.Dr0, c.Dr1, c.Dr2, c.Dr3],
                    status: c.Dr6,
                    control: c.Dr7,
                    flags: c.EFlags,
                });
                slots.arm(c);
                c.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
                if SetThreadContext(h, c) == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                Ok(())
            })();
            CloseHandle(h);
            result
        }
    }
}
struct Suspended {
    tid: u32,
    handle: HANDLE,
}
struct Interrupt {
    handle: HANDLE,
    tid: u32,
}
impl Drop for Interrupt {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}
impl Interrupt {
    /// A known-TID CREATE_THREAD debug event interrupts a blocked user thread without
    /// leaving a future INT3 behind. The helper merely returns GetCurrentThreadId.
    fn start(process: &crate::memory::Process) -> Result<Self> {
        let export = crate::exports::resolve(process, "kernel32.dll", "GetCurrentThreadId")?;
        unsafe {
            let h = OpenProcess(
                PROCESS_CREATE_THREAD
                    | PROCESS_QUERY_INFORMATION
                    | PROCESS_VM_OPERATION
                    | PROCESS_VM_WRITE
                    | PROCESS_VM_READ,
                0,
                process.pid,
            );
            if h.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let mut tid = 0;
            let start: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
                std::mem::transmute(export.address as usize);
            let handle = CreateRemoteThread(
                h,
                std::ptr::null(),
                0,
                Some(start),
                std::ptr::null(),
                0,
                &mut tid,
            );
            let error = if handle.is_null() {
                Some(std::io::Error::last_os_error())
            } else {
                None
            };
            CloseHandle(h);
            if let Some(e) = error {
                return Err(e.into());
            }
            Ok(Self { handle, tid })
        }
    }
}
impl Drop for Suspended {
    fn drop(&mut self) {
        unsafe {
            ResumeThread(self.handle);
            CloseHandle(self.handle);
        }
    }
}
#[derive(Default)]
struct Cleanup {
    detached: bool,
    registers_restored: bool,
    errors: Vec<String>,
    exited_threads: Vec<CleanupExit>,
}

#[derive(Debug, Serialize)]
pub struct CleanupExit {
    pub tid: u32,
    pub suspension_error: String,
    pub exit_confirmed: bool,
}
impl Debugger {
    fn pending_owned(&self, event: &DEBUG_EVENT, _threads: &[Suspended]) -> bool {
        unsafe {
            if event.dwDebugEventCode != EXCEPTION_DEBUG_EVENT
                || event.u.Exception.ExceptionRecord.ExceptionCode != EXCEPTION_SINGLE_STEP
                || !self.saved.contains_key(&event.dwThreadId)
            {
                return false;
            }
            // All hardware slots and TF were unowned before arm. During teardown
            // context restoration can already have cleared DR6 of a queued trap.
            true
        }
    }
    fn drain(&mut self, threads: &[Suspended], errors: &mut Vec<String>) {
        unsafe {
            for _ in 0..10000 {
                let mut event: DEBUG_EVENT = std::mem::zeroed();
                if WaitForDebugEvent(&mut event, 0) == 0 {
                    if GetLastError() != ERROR_SEM_TIMEOUT {
                        errors.push(format!(
                            "cleanup event drain: {}",
                            std::io::Error::last_os_error()
                        ));
                    }
                    return;
                }
                let status = if event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT
                    && !self.pending_owned(&event, threads)
                {
                    DBG_EXCEPTION_NOT_HANDLED
                } else {
                    DBG_CONTINUE
                };
                if event.dwDebugEventCode == LOAD_DLL_DEBUG_EVENT
                    && !event.u.LoadDll.hFile.is_null()
                {
                    CloseHandle(event.u.LoadDll.hFile);
                }
                if event.dwDebugEventCode == CREATE_PROCESS_DEBUG_EVENT
                    && !event.u.CreateProcessInfo.hFile.is_null()
                {
                    CloseHandle(event.u.CreateProcessInfo.hFile);
                }
                self.pending = Some((event.dwProcessId, event.dwThreadId, status));
                if ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status) == 0 {
                    errors.push(format!(
                        "cleanup continue: {}",
                        std::io::Error::last_os_error()
                    ));
                    return;
                }
                self.pending = None;
            }
            errors.push("cleanup event drain exceeded 10000 events".into());
        }
    }
    /// Keep every owned thread suspended until registers are restored, queued owned traps
    /// are consumed and native detach completes. Restoring/resuming threads one by one
    /// leaves an in-flight single-step race at the deadline.
    fn finish(&mut self) -> Cleanup {
        if self.pid == 0 {
            return Cleanup {
                detached: true,
                registers_restored: true,
                errors: vec![],
                exited_threads: vec![],
            };
        }
        let mut result = Cleanup::default();
        let mut suspended = vec![];
        let mut exiting = vec![];
        unsafe {
            for tid in self.saved.keys() {
                let h = OpenThread(
                    THREAD_GET_CONTEXT
                        | THREAD_SET_CONTEXT
                        | THREAD_SUSPEND_RESUME
                        | THREAD_QUERY_LIMITED_INFORMATION
                        | THREAD_SYNCHRONIZE,
                    0,
                    *tid,
                );
                if h.is_null() {
                    let e = GetLastError();
                    if e != ERROR_INVALID_PARAMETER && e != ERROR_INVALID_HANDLE {
                        result.errors.push(format!(
                            "open cleanup thread {tid}: {}",
                            std::io::Error::from_raw_os_error(e as i32)
                        ));
                    }
                    continue;
                }
                if GetProcessIdOfThread(h) != self.pid {
                    CloseHandle(h);
                    continue;
                }
                if SuspendThread(h) == u32::MAX {
                    let code = GetLastError();
                    let message = std::io::Error::from_raw_os_error(code as i32).to_string();
                    if code == ERROR_ACCESS_DENIED {
                        // Keep this exact thread object alive through the pending debug
                        // event and detach. A thread in its exit notification may be
                        // unable to suspend before Windows signals handle completion.
                        exiting.push((*tid, h, message));
                    } else {
                        result
                            .errors
                            .push(format!("suspend cleanup thread {tid}: {message}"));
                        CloseHandle(h);
                    }
                    continue;
                }
                suspended.push(Suspended {
                    tid: *tid,
                    handle: h,
                });
            }
            if self.pending.is_none() {
                result.errors.push("cleanup began outside a global debug stop; target restoration is not fully qualified".into());
            }
            for thread in &suspended {
                let Some(saved) = self.saved.get(&thread.tid) else {
                    continue;
                };
                let mut context = AlignedContext(std::mem::zeroed());
                let c = &mut context.0;
                c.ContextFlags = CONTEXT_ALL_AMD64;
                if GetThreadContext(thread.handle, c) == 0 {
                    result.errors.push(format!(
                        "read cleanup context {}: {}",
                        thread.tid,
                        std::io::Error::last_os_error()
                    ));
                    continue;
                }
                [c.Dr0, c.Dr1, c.Dr2, c.Dr3] = saved.addresses;
                c.Dr6 = saved.status;
                c.Dr7 = saved.control;
                c.EFlags = (c.EFlags & !0x10100) | (saved.flags & 0x10100);
                if SetThreadContext(thread.handle, c) == 0 {
                    result.errors.push(format!(
                        "restore cleanup context {}: {}",
                        thread.tid,
                        std::io::Error::last_os_error()
                    ));
                }
            }
            let restore_errors = result.errors.len();
            if let Some((pid, tid, status)) = self.pending {
                if ContinueDebugEvent(pid, tid, status) != 0 {
                    self.pending = None;
                } else {
                    result.errors.push(format!(
                        "cleanup pending continue: {}",
                        std::io::Error::last_os_error()
                    ));
                }
            }
            if self.pending.is_none() {
                self.drain(&suspended, &mut result.errors);
            }
            if DebugActiveProcessStop(self.pid) != 0 {
                result.detached = true;
                self.pid = 0;
            } else {
                result.errors.push(format!(
                    "native debugger detach: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let deadline = Instant::now() + Duration::from_millis(50);
            let mut unresolved = false;
            for (tid, handle, suspension_error) in exiting {
                let confirm_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u32;
                let status = WaitForSingleObject(handle, confirm_ms);
                let exit_confirmed = status == WAIT_OBJECT_0;
                if !exit_confirmed {
                    unresolved = true;
                    result.errors.push(format!(
                        "suspend cleanup thread {tid}: {suspension_error}; exact thread exit unconfirmed (wait result {status:#x})"
                    ));
                }
                result.exited_threads.push(CleanupExit {
                    tid,
                    suspension_error,
                    exit_confirmed,
                });
                CloseHandle(handle);
            }
            result.registers_restored = restore_errors == 0 && !unresolved;
        }
        // Every added suspend count is removed only after detach, preserving pre-existing counts.
        drop(suspended);
        result
    }
}
impl Drop for Debugger {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

#[derive(Debug, Serialize)]
pub struct StopProof {
    pub checked_threads: usize,
    pub detached: bool,
    pub cleanup_errors: Vec<String>,
}

/// Run a short operation during Windows' initial global debug stop after checking
/// the current instruction pointers of all target threads against the patch range.
pub(crate) fn with_patch_stop<T>(
    process: &crate::memory::Process,
    address: u64,
    end: u64,
    operation: impl FnOnce() -> Result<T>,
) -> Result<(T, StopProof)> {
    let pid = process.pid;
    let current = crate::memory::Process::open(pid, false)?;
    if current.creation_filetime != process.creation_filetime {
        return Err(error("patch target process lifetime changed before stop"));
    }
    let remote_breakin =
        crate::exports::resolve(process, "ntdll.dll", "DbgUiRemoteBreakin")?.address;
    let breakpoint = crate::exports::resolve(process, "ntdll.dll", "DbgBreakPoint")?.address;
    unsafe {
        if DebugActiveProcess(pid) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut debugger = Debugger {
            pid,
            saved: BTreeMap::new(),
            pending: None,
        };
        if DebugSetProcessKillOnExit(0) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut attach_thread = None;
        while Instant::now() < deadline {
            let mut event: DEBUG_EVENT = std::mem::zeroed();
            if WaitForDebugEvent(&mut event, 50) == 0 {
                if GetLastError() == ERROR_SEM_TIMEOUT {
                    continue;
                }
                return Err(std::io::Error::last_os_error().into());
            }
            if event.dwDebugEventCode == CREATE_THREAD_DEBUG_EVENT
                && event
                    .u
                    .CreateThread
                    .lpStartAddress
                    .map(|entry| entry as usize as u64)
                    == Some(remote_breakin)
            {
                attach_thread = Some(event.dwThreadId);
            }
            let is_exception = event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT;
            let initial_stop = is_exception
                && attach_thread == Some(event.dwThreadId)
                && event.u.Exception.dwFirstChance != 0
                && event.u.Exception.ExceptionRecord.ExceptionCode == EXCEPTION_BREAKPOINT
                && event.u.Exception.ExceptionRecord.ExceptionAddress as u64 == breakpoint;
            let status = if is_exception && !initial_stop {
                DBG_EXCEPTION_NOT_HANDLED
            } else {
                DBG_CONTINUE
            };
            debugger.pending = Some((event.dwProcessId, event.dwThreadId, status));
            let file = match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => event.u.CreateProcessInfo.hFile,
                LOAD_DLL_DEBUG_EVENT => event.u.LoadDll.hFile,
                _ => std::ptr::null_mut(),
            };
            if !file.is_null() {
                CloseHandle(file);
            }
            if initial_stop {
                let result = verify_patch_threads(pid, address, end)
                    .and_then(|checked_threads| operation().map(|value| (value, checked_threads)));
                let cleanup = debugger.finish();
                return match result {
                    Ok((value, checked_threads)) => Ok((
                        value,
                        StopProof {
                            checked_threads,
                            detached: cleanup.detached,
                            cleanup_errors: cleanup.errors,
                        },
                    )),
                    Err(e) if cleanup.detached && cleanup.errors.is_empty() => Err(e),
                    Err(e) => Err(error(format!(
                        "{e}; patch stop cleanup: {:?}",
                        cleanup.errors
                    ))),
                };
            }
            if event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT {
                return Err(error("patch target exited before global stop"));
            }
            if ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            debugger.pending = None;
        }
    }
    Err(error("timed out waiting for patch target global stop"))
}

fn verify_patch_threads(pid: u32, address: u64, end: u64) -> Result<usize> {
    let threads = crate::memory::threads(pid)?;
    if threads.is_empty() {
        return Err(error("patch stop found no live target threads"));
    }
    for tid in &threads {
        unsafe {
            let thread = OpenThread(
                THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                0,
                *tid,
            );
            if thread.is_null() {
                return Err(error(format!(
                    "cannot inspect stopped thread {tid}: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let mut context = AlignedContext(std::mem::zeroed());
            context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
            let valid = GetProcessIdOfThread(thread) == pid
                && GetThreadContext(thread, &mut context.0) != 0;
            let status = std::io::Error::last_os_error();
            CloseHandle(thread);
            if !valid {
                return Err(error(format!(
                    "cannot confirm stopped thread {tid} context: {status}"
                )));
            }
            if (address..end).contains(&context.0.Rip) {
                return Err(error(format!(
                    "stopped thread {tid} RIP {:#x} is inside the patch range",
                    context.0.Rip
                )));
            }
        }
    }
    Ok(threads.len())
}
#[derive(Debug, Serialize)]
pub struct WatchResult {
    pub thread_diagnostics: Vec<serde_json::Value>,
    pub coverage_lost_threads: Vec<u32>,
    pub coverage_complete: bool,
    pub lifecycle: Vec<(u32, u32, u32)>,
    pub lifecycle_events: u64,
    pub hits: Vec<Hit>,
    pub elapsed_ms: u128,
    pub stop_reason: String,
    pub semantics: &'static str,
    pub detached: bool,
    pub registers_restored: bool,
    pub cleanup_errors: Vec<String>,
    pub cleanup_thread_exits: Vec<CleanupExit>,
    pub interruption_thread: Option<u32>,
    pub interruption_thread_exited: Option<bool>,
    pub ignored_other_thread_entries: u64,
    pub condition_skipped: u64,
    pub stop_error: Option<String>,
    pub invocation_return: Option<ReturnBoundary>,
}
#[derive(Debug, Serialize)]
pub struct ReturnBoundary {
    pub address: u64,
    pub entry_rsp: u64,
    pub caller_rsp: u64,
    pub observed: bool,
    pub assumption: &'static str,
}
pub fn watch(
    pid: u32,
    address: u64,
    size: u64,
    read_write: bool,
    duration_ms: u64,
    max_hits: usize,
) -> Result<WatchResult> {
    run(
        pid,
        DebugOptions {
            address,
            size,
            read_write,
            duration_ms,
            max_hits,
            trace: false,
            stack_frames: 0,
            execute: false,
            memory_probes: vec![],
        }
        .into(),
        None,
        None,
        None,
    )
}
pub fn trace(pid: u32, address: u64, duration_ms: u64, max_steps: usize) -> Result<WatchResult> {
    run(
        pid,
        DebugOptions {
            address,
            size: 1,
            read_write: false,
            duration_ms,
            max_hits: max_steps,
            trace: true,
            stack_frames: 0,
            execute: false,
            memory_probes: vec![],
        }
        .into(),
        None,
        None,
        None,
    )
}
#[derive(Clone, Serialize)]
pub struct DebugOptions {
    pub address: u64,
    pub size: u64,
    pub read_write: bool,
    pub duration_ms: u64,
    pub max_hits: usize,
    pub trace: bool,
    pub execute: bool,
    pub memory_probes: Vec<MemoryProbe>,
    pub stack_frames: usize,
}
#[derive(Clone, Default, Serialize)]
pub struct TraceControl {
    pub data_trigger: bool,
    pub until_return: bool,
    pub stop_at: Option<u64>,
    pub condition: Option<crate::conditions::Condition>,
    pub watch_points: Vec<WatchPoint>,
}
#[derive(Clone, Serialize)]
pub struct CapturePlan {
    pub options: DebugOptions,
    pub control: TraceControl,
}
impl From<DebugOptions> for CapturePlan {
    fn from(options: DebugOptions) -> Self {
        Self {
            options,
            control: TraceControl::default(),
        }
    }
}
pub fn watch_with_ready<'a>(
    pid: u32,
    address: u64,
    size: u64,
    read_write: bool,
    duration_ms: u64,
    max_hits: usize,
    ready: impl FnOnce() -> Result<()> + 'a,
) -> Result<WatchResult> {
    run(
        pid,
        DebugOptions {
            address,
            size,
            read_write,
            duration_ms,
            max_hits,
            trace: false,
            stack_frames: 0,
            execute: false,
            memory_probes: vec![],
        }
        .into(),
        Some(Box::new(ready)),
        None,
        None,
    )
}
pub fn capture_with_ready<'a>(
    pid: u32,
    options: DebugOptions,
    ready: impl FnOnce() -> Result<()> + 'a,
) -> Result<WatchResult> {
    run(pid, options.into(), Some(Box::new(ready)), None, None)
}
pub fn capture_cancelable<'a>(
    pid: u32,
    options: DebugOptions,
    ready: impl FnOnce() -> Result<()> + 'a,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<WatchResult> {
    run(
        pid,
        options.into(),
        Some(Box::new(ready)),
        Some(cancel),
        None,
    )
}
pub fn capture_controlled<'a>(
    pid: u32,
    options: DebugOptions,
    ready: impl FnOnce() -> Result<()> + 'a,
    cancel: &std::sync::atomic::AtomicBool,
    hits: &std::sync::atomic::AtomicU64,
) -> Result<WatchResult> {
    run(
        pid,
        options.into(),
        Some(Box::new(ready)),
        Some(cancel),
        Some(hits),
    )
}
pub fn capture_plan<'a>(
    pid: u32,
    plan: CapturePlan,
    ready: impl FnOnce() -> Result<()> + 'a,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: Option<&std::sync::atomic::AtomicU64>,
) -> Result<WatchResult> {
    run(pid, plan, Some(Box::new(ready)), cancel, progress)
}
fn run(
    pid: u32,
    plan: CapturePlan,
    mut ready: Option<Box<dyn FnOnce() -> Result<()> + '_>>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    progress: Option<&std::sync::atomic::AtomicU64>,
) -> Result<WatchResult> {
    let CapturePlan { options, control } = plan;
    let cancelled = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire));
    let DebugOptions {
        address,
        size,
        read_write,
        duration_ms,
        max_hits,
        trace,
        stack_frames,
        execute,
        memory_probes,
    } = options;
    if memory_probes.len() > 16
        || memory_probes
            .iter()
            .any(|probe| probe.size == 0 || probe.size > 4096)
    {
        return Err(error("at most 16 memory probes of 1..4096 bytes allowed"));
    }
    let data_watch = !execute && (!trace || control.data_trigger);
    if !control.watch_points.is_empty() && trace {
        return Err(error("single-step traces require one trigger"));
    }
    let mut watch_points = vec![WatchPoint {
        address,
        size,
        read_write,
    }];
    watch_points.extend_from_slice(&control.watch_points);
    let slots = HardwareSlots::new(watch_points, !data_watch)?;
    let multiple = slots.points.len() > 1;
    if control.data_trigger && !trace
        || control.until_return && (!trace || control.data_trigger)
        || control.stop_at.is_some() && !trace
    {
        return Err(error(
            "data-trigger/stop controls require trace; until_return requires a function-entry execution trace",
        ));
    }
    let predicate = control
        .condition
        .as_ref()
        .map(crate::conditions::Condition::compile)
        .transpose()?;
    if !data_watch && predicate.as_ref().is_some_and(|p| p.requires_watched) {
        return Err(error("watched condition requires data watch/watch_trace"));
    }
    if multiple && predicate.as_ref().is_some_and(|p| p.requires_watched) {
        return Err(error(
            "watched-value condition requires a single data watch",
        ));
    }
    if stack_frames > 256 {
        return Err(error("stack_frames must be 0..256"));
    }
    let _target = crate::memory::Process::open(pid, false)?;
    if duration_ms == 0 || duration_ms > 60000 || max_hits == 0 || max_hits > 100000 {
        return Err(error(
            "watch duration 1..60000 ms and max_hits 1..100000 required",
        ));
    }
    unsafe {
        if DebugActiveProcess(pid) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut debugger = Debugger {
            pid,
            saved: BTreeMap::new(),
            pending: None,
        };
        if DebugSetProcessKillOnExit(0) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let attached = Instant::now();
        let mut start = Instant::now();
        let mut hits = vec![];
        let mut lifecycle = vec![];
        let mut lifecycle_events = 0;
        let mut thread_diagnostics = vec![];
        let mut coverage_lost_threads = vec![];
        let mut initial_break = true;
        let mut announced = std::collections::BTreeSet::new();
        let mut failure = None;
        let mut exited = false;
        let mut trace_tid = None;
        let mut traced_thread_exited = false;
        let mut ignored_other_thread_entries = 0;
        let mut condition_skipped = 0;
        let mut invocation_return: Option<ReturnBoundary> = None;
        let mut reached_address = false;
        let mut interrupt = None;
        let mut cleanup = None;
        loop {
            if initial_break && attached.elapsed() >= Duration::from_secs(5) {
                failure = Some(error("debugger initialization timed out"));
                break;
            }
            if !initial_break
                && (start.elapsed() >= Duration::from_millis(duration_ms) || cancelled())
                && interrupt.is_none()
                && (!trace || trace_tid.is_none())
            {
                match Interrupt::start(&_target) {
                    Ok(value) => interrupt = Some(value),
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            let mut event: DEBUG_EVENT = std::mem::zeroed();
            if WaitForDebugEvent(&mut event, 50) == 0 {
                if GetLastError() == ERROR_SEM_TIMEOUT {
                    continue;
                }
                failure = Some(error(format!(
                    "debug wait: {}",
                    std::io::Error::last_os_error()
                )));
                break;
            }
            debugger.pending = Some((event.dwProcessId, event.dwThreadId, DBG_CONTINUE));
            let observed_unix_ns = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_string();
            let since_arm_ns = start.elapsed().as_nanos().to_string();
            let mut status = DBG_CONTINUE;
            lifecycle_events += 1;
            if lifecycle.len() < 2048 {
                lifecycle.push((
                    event.dwDebugEventCode,
                    event.dwThreadId,
                    if event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT {
                        event.u.Exception.ExceptionRecord.ExceptionCode as u32
                    } else {
                        0
                    },
                ));
            }
            match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => {
                    let p = event.u.CreateProcessInfo;
                    if !p.hFile.is_null() {
                        CloseHandle(p.hFile);
                    }
                    announced.insert(event.dwThreadId);
                    if !initial_break && let Err(e) = debugger.arm(event.dwThreadId, &slots) {
                        failure = Some(e)
                    }
                }
                CREATE_THREAD_DEBUG_EVENT => {
                    announced.insert(event.dwThreadId);
                    if !initial_break
                        && (!trace || trace_tid.is_none())
                        && interrupt
                            .as_ref()
                            .is_none_or(|value| value.tid != event.dwThreadId)
                        && let Err(e) = debugger.arm(event.dwThreadId, &slots)
                    {
                        failure = Some(e)
                    }
                }
                LOAD_DLL_DEBUG_EVENT => {
                    let h = event.u.LoadDll.hFile;
                    if !h.is_null() {
                        CloseHandle(h);
                    }
                }
                EXIT_THREAD_DEBUG_EVENT => {
                    if trace_tid == Some(event.dwThreadId) {
                        traced_thread_exited = true;
                    }
                    debugger.saved.remove(&event.dwThreadId);
                    announced.remove(&event.dwThreadId);
                }
                EXIT_PROCESS_DEBUG_EVENT => {
                    exited = true;
                }
                EXCEPTION_DEBUG_EVENT => {
                    let e = event.u.Exception;
                    status = DBG_EXCEPTION_NOT_HANDLED;
                    if e.ExceptionRecord.ExceptionCode == EXCEPTION_BREAKPOINT && initial_break {
                        // Attachment's synthetic CREATE_THREAD events may precede loader context restoration.
                        // Re-establish owned slots at the actual initial break before publishing readiness.
                        for tid in announced.iter().copied() {
                            if let Err(e) = debugger.arm(tid, &slots) {
                                failure = Some(e);
                                break;
                            }
                        }
                        initial_break = false;
                        start = Instant::now();
                        if failure.is_none()
                            && let Some(callback) = ready.take()
                            && let Err(e) = callback()
                        {
                            failure = Some(e);
                        }
                        status = DBG_CONTINUE;
                    } else if e.ExceptionRecord.ExceptionCode == EXCEPTION_SINGLE_STEP {
                        let h = OpenThread(
                            THREAD_GET_CONTEXT | THREAD_SET_CONTEXT,
                            0,
                            event.dwThreadId,
                        );
                        if !h.is_null() {
                            let mut storage = AlignedContext(std::mem::zeroed());
                            let c = &mut storage.0;
                            c.ContextFlags = CONTEXT_ALL_AMD64;
                            if GetThreadContext(h, c) != 0
                                && (c.Dr6 & slots.hit_mask() != 0
                                    || (trace && trace_tid == Some(event.dwThreadId)))
                            {
                                let selected = !trace
                                    || trace_tid.is_none()
                                    || trace_tid == Some(event.dwThreadId);
                                let mut qualifies = true;
                                if selected
                                    && (!trace || trace_tid.is_none())
                                    && let Some(predicate) = &predicate
                                {
                                    match predicate.matches(
                                        &_target,
                                        &integer_registers(c),
                                        data_watch.then_some(address),
                                    ) {
                                        Ok(value) => qualifies = value,
                                        Err(e) => {
                                            qualifies = false;
                                            failure =
                                                Some(error(format!("breakpoint condition: {e}")));
                                        }
                                    }
                                }
                                let record = selected && qualifies;
                                let first_data_trigger =
                                    trace && control.data_trigger && trace_tid.is_none();
                                if selected && !qualifies {
                                    condition_skipped += 1;
                                }
                                if record {
                                    if trace && trace_tid.is_none() && control.until_return {
                                        match _target.read(c.Rsp, 8).and_then(|bytes| {
                                            Ok((
                                                u64::from_le_bytes(bytes.try_into().unwrap()),
                                                c.Rsp.checked_add(8).ok_or_else(|| {
                                                    error("return stack arithmetic overflow")
                                                })?,
                                            ))
                                        }) {
                                            Ok((return_address, caller_rsp)) => {
                                                invocation_return = Some(ReturnBoundary {
                                                    address: return_address,
                                                    entry_rsp: c.Rsp,
                                                    caller_rsp,
                                                    observed: false,
                                                    assumption: "caller asserts trigger is a function entry; standard AMD64 stack return (RSP+8); observed return does not prove every instruction was trapped",
                                                })
                                            }
                                            Err(e) => {
                                                failure = Some(error(format!(
                                                    "cannot establish invocation return boundary: {e}"
                                                )))
                                            }
                                        }
                                    }
                                    if let Some(boundary) = invocation_return.as_mut()
                                        && c.Rip == boundary.address
                                        && c.Rsp == boundary.caller_rsp
                                    {
                                        boundary.observed = true;
                                    }
                                    reached_address = control.stop_at == Some(c.Rip);
                                    let (stack, stack_error) = if stack_frames > 0 {
                                        match crate::stacks::from_context(
                                            &_target,
                                            h,
                                            c,
                                            stack_frames,
                                        ) {
                                            Ok(stack) => (Some(stack), None),
                                            Err(e) => (None, Some(e.to_string())),
                                        }
                                    } else {
                                        (None, None)
                                    };
                                    hits.push(Hit {
                                        kind: if first_data_trigger {
                                            "data_trigger"
                                        } else if trace && trace_tid.is_some() {
                                            "single_step"
                                        } else if trace {
                                            "execution_trigger"
                                        } else if execute {
                                            "execution_breakpoint"
                                        } else {
                                            "data_breakpoint"
                                        },
                                        sequence: hits.len() as u64,
                                        observed_unix_ns,
                                        since_arm_ns,
                                        tid: event.dwThreadId,
                                        rip: c.Rip,
                                        rsp: c.Rsp,
                                        rax: c.Rax,
                                        rcx: c.Rcx,
                                        rdx: c.Rdx,
                                        r8: c.R8,
                                        r9: c.R9,
                                        rflags: c.EFlags,
                                        registers: integer_registers(c),
                                        floating: floating_context(c),
                                        stack,
                                        stack_error,
                                        memory: capture_memory(&_target, c, &memory_probes),
                                        code: capture_code(
                                            &_target,
                                            c.Rip,
                                            execute || (trace && !first_data_trigger),
                                        ),
                                        watched: if data_watch && !multiple {
                                            Some(watched_value(&_target, address, size as usize))
                                        } else {
                                            None
                                        },
                                        watch_slots: if multiple {
                                            slots
                                                .points
                                                .iter()
                                                .enumerate()
                                                .filter(|(index, _)| c.Dr6 & (1 << index) != 0)
                                                .map(|(slot, point)| WatchSlotHit {
                                                    slot,
                                                    value: watched_value(
                                                        &_target,
                                                        point.address,
                                                        point.size as usize,
                                                    ),
                                                })
                                                .collect()
                                        } else {
                                            vec![]
                                        },
                                        next_code: if first_data_trigger {
                                            Some(capture_code(&_target, c.Rip, true))
                                        } else {
                                            None
                                        },
                                    });
                                    if let Some(progress) = progress {
                                        progress.store(
                                            hits.len() as u64,
                                            std::sync::atomic::Ordering::Release,
                                        );
                                    }
                                } else if !selected {
                                    ignored_other_thread_entries += 1;
                                }
                                c.Dr6 &= !(slots.hit_mask() | (1 << 14));
                                if execute && !trace {
                                    c.EFlags |= 1 << 16;
                                }
                                if trace {
                                    if qualifies && trace_tid.is_none() {
                                        trace_tid = Some(event.dwThreadId);
                                    }
                                    if trace_tid == Some(event.dwThreadId) {
                                        c.Dr7 &= !3;
                                        if hits.len() < max_hits
                                            && start.elapsed() < Duration::from_millis(duration_ms)
                                            && !reached_address
                                            && !invocation_return
                                                .as_ref()
                                                .is_some_and(|b| b.observed)
                                        {
                                            c.EFlags |= 0x100;
                                        } else {
                                            c.EFlags &= !0x100;
                                        }
                                    } else if trace_tid.is_some() {
                                        c.Dr7 &= !3;
                                        c.EFlags |= 1 << 16;
                                    } else if !control.data_trigger {
                                        c.EFlags |= 1 << 16;
                                    }
                                }
                                if SetThreadContext(h, c) == 0 {
                                    failure = Some(std::io::Error::last_os_error().into())
                                }
                                status = DBG_CONTINUE;
                            }
                            CloseHandle(h);
                        }
                    }
                }
                _ => {}
            }
            // Once TF is active, stop only while that same thread's trap is held.
            // A helper-thread event cannot prove that the selected thread has no pending #DB.
            let trace_stop_safe = !trace
                || trace_tid.is_none()
                || (trace_tid == Some(event.dwThreadId)
                    && event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT
                    && event.u.Exception.ExceptionRecord.ExceptionCode == EXCEPTION_SINGLE_STEP);
            let stopping = (cancelled() && trace_stop_safe)
                || (!initial_break
                    && start.elapsed() >= Duration::from_millis(duration_ms)
                    && trace_stop_safe)
                || hits.len() >= max_hits
                || failure.is_some()
                || reached_address
                || invocation_return.as_ref().is_some_and(|b| b.observed)
                || exited
                || traced_thread_exited;
            debugger.pending = Some((event.dwProcessId, event.dwThreadId, status));
            if stopping && !initial_break {
                {
                    for tid in crate::memory::threads(pid).unwrap_or_default() {
                        let thread = OpenThread(THREAD_GET_CONTEXT, 0, tid);
                        if thread.is_null() {
                            continue;
                        }
                        let mut ctx = AlignedContext(std::mem::zeroed());
                        ctx.0.ContextFlags = CONTEXT_ALL_AMD64;
                        let ok = GetThreadContext(thread, &mut ctx.0);
                        if ok != 0
                            && trace_tid.is_none()
                            && debugger.saved.contains_key(&tid)
                            && !slots.matches(&ctx.0)
                        {
                            coverage_lost_threads.push(tid);
                        }
                        thread_diagnostics.push(serde_json::json!({"tid":tid,"armed":debugger.saved.contains_key(&tid),"ok":ok,"rip":ctx.0.Rip,"dr0":ctx.0.Dr0,"dr1":ctx.0.Dr1,"dr2":ctx.0.Dr2,"dr3":ctx.0.Dr3,"dr6":ctx.0.Dr6,"dr7":ctx.0.Dr7}));
                        CloseHandle(thread);
                    }
                }
                if !coverage_lost_threads.is_empty() && failure.is_none() {
                    failure = Some(error(format!(
                        "hardware watch coverage lost on threads {:?}; startup context restoration can clear debug slots; partial evidence retained",
                        coverage_lost_threads
                    )));
                }
                cleanup = Some(debugger.finish());
                break;
            }
            if ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status) == 0 {
                failure = Some(std::io::Error::last_os_error().into());
            } else {
                debugger.pending = None;
            }
            if exited {
                break;
            }
        }
        let cleanup = cleanup.unwrap_or_else(|| debugger.finish());
        let stop_error = failure.map(|e| e.to_string());
        let reason = if stop_error.is_some() {
            "error"
        } else if initial_break {
            "initialization_timeout"
        } else if exited {
            "process_exit"
        } else if traced_thread_exited {
            "selected_thread_exit"
        } else if cancelled() {
            "cancelled"
        } else if invocation_return.as_ref().is_some_and(|b| b.observed) {
            "return_reached"
        } else if reached_address {
            "address_reached"
        } else if hits.len() >= max_hits {
            "hit_limit"
        } else {
            "deadline"
        };
        Ok(WatchResult {
            thread_diagnostics,
            coverage_lost_threads,
            coverage_complete: false,
            lifecycle,
            lifecycle_events,
            hits,
            elapsed_ms: attached.elapsed().as_millis(),
            stop_reason: reason.into(),
            detached: cleanup.detached,
            registers_restored: cleanup.registers_restored,
            cleanup_errors: cleanup.errors,
            cleanup_thread_exits: cleanup.exited_threads,
            interruption_thread: interrupt.as_ref().map(|value| value.tid),
            interruption_thread_exited: interrupt
                .as_ref()
                .map(|value| WaitForSingleObject(value.handle, 1000) == WAIT_OBJECT_0),
            ignored_other_thread_entries,
            condition_skipped,
            stop_error,
            invocation_return,
            semantics: if trace {
                if control.data_trigger {
                    "first matching data access (post-instruction context) then bounded selected-thread user-mode single-step events; kernel execution and other threads excluded"
                } else {
                    "bounded selected-thread user-mode single-step events from an execution breakpoint; kernel execution, other threads and hardware-suppressed traps are not claimed complete"
                }
            } else if execute {
                "hardware execution breakpoints; RIP points to the instruction start; resume flag skips one instruction on continue"
            } else {
                "hardware data breakpoints; RIP is AFTER instruction; attempted on debugger-announced threads; inspect coverage_lost_threads; startup context restoration may clear slots; not complete execution coverage"
            },
        })
    }
}

/// Suspend a thread briefly and capture its complete integer-register view.
/// `patch` is compare-before-write; this never edits RIP/RSP/EFlags implicitly.
pub fn registers(tid: u32, patch: Option<(&str, u64, u64)>) -> Result<BTreeMap<String, u64>> {
    Ok(registers_full(tid, patch)?.integer)
}
#[derive(Serialize)]
pub struct RegisterContext {
    pub integer: BTreeMap<String, u64>,
    pub floating: FloatingContext,
}
#[derive(Debug, Serialize)]
pub struct FloatingContext {
    pub mxcsr: u32,
    pub x87_control: u16,
    pub x87_status: u16,
    pub x87_tag: u8,
    pub xmm: BTreeMap<String, String>,
    pub x87_raw: Vec<String>,
    pub coverage: &'static str,
}
fn floating_context(context: &CONTEXT) -> FloatingContext {
    // CONTEXT_ALL_AMD64 requests FXSAVE fields. No interpretation of OS XSTATE/YMM/ZMM is implied.
    let save = unsafe { context.Anonymous.FltSave };
    let raw = |value: &M128A| {
        let mut bytes = value.Low.to_le_bytes().to_vec();
        bytes.extend(value.High.to_le_bytes());
        bytes
    };
    FloatingContext {
        mxcsr: context.MxCsr,
        x87_control: save.ControlWord,
        x87_status: save.StatusWord,
        x87_tag: save.TagWord,
        xmm: save
            .XmmRegisters
            .iter()
            .enumerate()
            .map(|(i, r)| (format!("xmm{i}"), crate::analysis::hex(&raw(r))))
            .collect(),
        x87_raw: save
            .FloatRegisters
            .iter()
            .map(|r| crate::analysis::hex(&raw(r)[..10]))
            .collect(),
        coverage: "FXSAVE XMM0..15 and raw 80-bit x87 slots; x87 TOP/tag interpretation required; upper YMM/ZMM, AMX and OS extended XSTATE excluded",
    }
}
pub fn registers_full(tid: u32, patch: Option<(&str, u64, u64)>) -> Result<RegisterContext> {
    registers_scoped(tid, patch, None)
}
pub fn registers_for_process(
    pid: u32,
    tid: u32,
    patch: Option<(&str, u64, u64)>,
) -> Result<RegisterContext> {
    registers_scoped(tid, patch, Some(pid))
}
fn registers_scoped(
    tid: u32,
    patch: Option<(&str, u64, u64)>,
    expected_pid: Option<u32>,
) -> Result<RegisterContext> {
    if tid == unsafe { GetCurrentThreadId() } {
        return Err(error("cannot suspend current thread"));
    }
    unsafe {
        let handle = OpenThread(
            THREAD_SUSPEND_RESUME
                | THREAD_GET_CONTEXT
                | THREAD_SET_CONTEXT
                | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            tid,
        );
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        struct ThreadGuard(windows_sys::Win32::Foundation::HANDLE, bool);
        impl Drop for ThreadGuard {
            fn drop(&mut self) {
                unsafe {
                    if self.1 {
                        ResumeThread(self.0);
                    }
                    CloseHandle(self.0);
                }
            }
        }
        let mut guard = ThreadGuard(handle, false);
        if expected_pid.is_some_and(|pid| GetProcessIdOfThread(handle) != pid) {
            return Err(error("thread no longer belongs to attached process"));
        }
        if SuspendThread(handle) == u32::MAX {
            return Err(std::io::Error::last_os_error().into());
        }
        guard.1 = true;
        let mut storage = AlignedContext(std::mem::zeroed());
        let c = &mut storage.0;
        c.ContextFlags = CONTEXT_ALL_AMD64;
        if GetThreadContext(handle, c) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if let Some((name, expected, value)) = patch {
            let field = match name {
                "rax" => &mut c.Rax,
                "rbx" => &mut c.Rbx,
                "rcx" => &mut c.Rcx,
                "rdx" => &mut c.Rdx,
                "rsi" => &mut c.Rsi,
                "rdi" => &mut c.Rdi,
                "rbp" => &mut c.Rbp,
                "rsp" => &mut c.Rsp,
                "rip" => &mut c.Rip,
                "r8" => &mut c.R8,
                "r9" => &mut c.R9,
                "r10" => &mut c.R10,
                "r11" => &mut c.R11,
                "r12" => &mut c.R12,
                "r13" => &mut c.R13,
                "r14" => &mut c.R14,
                "r15" => &mut c.R15,
                _ => return Err(error("unsupported register")),
            };
            if *field != expected {
                return Err(error("register precondition mismatch"));
            }
            *field = value;
            if SetThreadContext(handle, c) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            if GetThreadContext(handle, c) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        let result: BTreeMap<String, u64> = [
            ("rax", c.Rax),
            ("rbx", c.Rbx),
            ("rcx", c.Rcx),
            ("rdx", c.Rdx),
            ("rsi", c.Rsi),
            ("rdi", c.Rdi),
            ("rbp", c.Rbp),
            ("rsp", c.Rsp),
            ("rip", c.Rip),
            ("r8", c.R8),
            ("r9", c.R9),
            ("r10", c.R10),
            ("r11", c.R11),
            ("r12", c.R12),
            ("r13", c.R13),
            ("r14", c.R14),
            ("r15", c.R15),
            ("rflags", c.EFlags as u64),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
        if let Some((name, _, value)) = patch
            && result.get(name) != Some(&value)
        {
            return Err(error("register post-write verification failed"));
        }
        Ok(RegisterContext {
            integer: result,
            floating: floating_context(c),
        })
    }
}

fn integer_registers(c: &CONTEXT) -> BTreeMap<String, u64> {
    [
        ("rax", c.Rax),
        ("rbx", c.Rbx),
        ("rcx", c.Rcx),
        ("rdx", c.Rdx),
        ("rsi", c.Rsi),
        ("rdi", c.Rdi),
        ("rbp", c.Rbp),
        ("rsp", c.Rsp),
        ("rip", c.Rip),
        ("r8", c.R8),
        ("r9", c.R9),
        ("r10", c.R10),
        ("r11", c.R11),
        ("r12", c.R12),
        ("r13", c.R13),
        ("r14", c.R14),
        ("r15", c.R15),
        ("rflags", c.EFlags as u64),
    ]
    .into_iter()
    .map(|(k, v)| (k.into(), v))
    .collect()
}
