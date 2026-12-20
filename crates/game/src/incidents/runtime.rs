//! The launch worker owns notice monitoring, DbgHelp and dump publication.
use super::*;
use gatekit_session::fault::{LENGTH, Record};
use std::{
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, HANDLE, WAIT_OBJECT_0},
    Storage::FileSystem::*,
    System::{Diagnostics::Debug::*, Threading::*},
};

pub(crate) struct Notice {
    signal: HANDLE,
    path: PathBuf,
}

impl Drop for Notice {
    fn drop(&mut self) {
        if self.signal != INVALID_HANDLE_VALUE {
            unsafe { FindCloseChangeNotification(self.signal) };
        }
    }
}

impl Notice {
    #[cfg(test)]
    pub(crate) fn fixture(pid: u32) -> [u8; LENGTH] {
        Record {
            pid,
            tid: 1,
            info: 1,
            event: 1,
            code: 0,
            pc: 0,
            filter_qpc: 0,
        }
        .encode()
    }

    pub(crate) fn belongs_to(mut file: &File, pid: u32) -> io::Result<bool> {
        if file.metadata()?.len() != LENGTH as u64 {
            return Ok(false);
        }
        let mut bytes = [0; LENGTH];
        file.read_exact(&mut bytes)?;
        Ok(Record::belongs_to(&bytes, pid))
    }

    pub(crate) fn new(state: &Path, token: &str) -> Self {
        let name: Vec<_> = state.as_os_str().encode_wide().chain([0]).collect();
        let signal = unsafe {
            FindFirstChangeNotificationW(
                name.as_ptr(),
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        };
        Self {
            signal,
            path: state.join(format!("{token}.fault")),
        }
    }
    pub(crate) fn handle(&self) -> Option<HANDLE> {
        (self.signal != INVALID_HANDLE_VALUE).then_some(self.signal)
    }
    pub(crate) fn pending(&mut self) -> bool {
        if let Some(h) = self.handle() {
            if unsafe { WaitForSingleObject(h, 0) } != WAIT_OBJECT_0 {
                return false;
            }
            if unsafe { FindNextChangeNotification(h) } == 0 {
                unsafe { FindCloseChangeNotification(h) };
                self.signal = INVALID_HANDLE_VALUE;
            }
        }
        self.path.is_file()
    }
    pub(crate) fn collect(
        &self,
        process: HANDLE,
        file: &Path,
        evidence: &mut Evidence,
        observer: Option<&crate::capture::Observer>,
    ) -> io::Result<()> {
        let bytes = document(&self.path, LENGTH as u64)?;
        let Record {
            pid,
            tid,
            info,
            event,
            code,
            pc,
            filter_qpc,
        } = Record::decode(&bytes, unsafe { GetProcessId(process) })?;
        let thread = unsafe { OpenThread(THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, 0, tid) };
        if thread.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _thread = unsafe { OwnedHandle::from_raw_handle(thread) };
        if unsafe { GetProcessIdOfThread(thread) } != pid {
            return Err(fail("Invalid crash thread"));
        }
        let mut done = null_mut();
        let signal = unsafe {
            DuplicateHandle(
                process,
                event as HANDLE,
                GetCurrentProcess(),
                &mut done,
                EVENT_MODIFY_STATE,
                0,
                0,
            )
        };
        struct Resume(OwnedHandle);
        impl Drop for Resume {
            fn drop(&mut self) {
                unsafe { SetEvent(self.0.as_raw_handle()) };
            }
        }
        let _resume = (signal != 0).then(|| Resume(unsafe { OwnedHandle::from_raw_handle(done) }));
        // Dump collection can take several seconds. Preserve the two
        // validated reports while the handler and other threads still run.
        if let Some(observer) = observer {
            observer.freeze();
        }
        evidence.snapshot(pid);
        let info = MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: tid,
            ExceptionPointers: info as *mut EXCEPTION_POINTERS,
            ClientPointers: 1,
        };
        let context = info.ExceptionPointers;
        let mut stack = vec![];
        // Each worker has just one game. DbgHelp is called serially, only here.
        use std::os::windows::fs::OpenOptionsExt;
        let dump = File::options()
            .access_mode(FILE_GENERIC_WRITE | DELETE)
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(file)
            .and_then(|output| {
                let ok = unsafe {
                    MiniDumpWriteDump(
                        process,
                        pid,
                        output.as_raw_handle(),
                        MiniDumpNormal,
                        &info,
                        null(),
                        null(),
                    )
                };
                let result = if ok == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    output.sync_all()
                };
                if result.is_err() {
                    crate::profiles::remove_artifact(output)?;
                }
                result
            });
        if dump.is_ok() {
            evidence.dumps.push(file.to_owned());
        }
        if let Some(context) = exception_context(process, context) {
            stack = unwind(process, thread, context);
        }
        evidence.fault = Some(Fault {
            code,
            tid,
            pc,
            filter_qpc,
            stack,
        });
        if let Some(notice) = crate::profiles::closed_artifact(&self.path) {
            crate::profiles::remove_artifact(notice)?;
        }
        dump
    }
}

pub(super) struct Fault {
    pub code: u32,
    pub tid: u32,
    pub pc: u64,
    pub filter_qpc: u64,
    pub stack: Vec<u64>,
}

fn exception_context(process: HANDLE, info: *const EXCEPTION_POINTERS) -> Option<CONTEXT> {
    let mut pointers = EXCEPTION_POINTERS::default();
    let mut ctx = CONTEXT::default();
    // These are remote addresses in the pinned game, never local pointers.
    unsafe {
        if ReadProcessMemory(
            process,
            info.cast(),
            (&raw mut pointers).cast(),
            size_of_val(&pointers),
            null_mut(),
        ) == 0
            || ReadProcessMemory(
                process,
                pointers.ContextRecord.cast(),
                (&raw mut ctx).cast(),
                size_of_val(&ctx),
                null_mut(),
            ) == 0
        {
            return None;
        }
    }
    Some(ctx)
}

fn unwind(process: HANDLE, thread: HANDLE, context: CONTEXT) -> Vec<u64> {
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let mut input = Aligned(context);
    let ctx = &mut input.0;
    let mut trace = vec![];
    let address = |offset| ADDRESS64 {
        Offset: offset,
        Mode: AddrModeFlat,
        Segment: 0,
    };
    let mut frame = STACKFRAME64 {
        AddrPC: address(ctx.Rip),
        AddrStack: address(ctx.Rsp),
        AddrFrame: address(ctx.Rbp),
        ..Default::default()
    };
    unsafe {
        let options = SymGetOptions();
        SymSetOptions(
            options
                | SYMOPT_NO_PROMPTS
                | SYMOPT_DEFERRED_LOADS
                | SYMOPT_NO_IMAGE_SEARCH
                | SYMOPT_FAIL_CRITICAL_ERRORS
                | SYMOPT_DISABLE_SYMSRV_AUTODETECT,
        );
        if SymInitializeW(process, [0u16].as_ptr(), 1) != 0 {
            let mut last = (0, 0);
            for _ in 0..64 {
                let pair = (frame.AddrPC.Offset, frame.AddrStack.Offset);
                if pair.0 == 0 {
                    break;
                }
                if last != pair {
                    trace.push(pair.0);
                    last = pair;
                }
                if StackWalk64(
                    0x8664,
                    process,
                    thread,
                    &mut frame,
                    (ctx as *mut CONTEXT).cast(),
                    None,
                    Some(SymFunctionTableAccess64),
                    Some(SymGetModuleBase64),
                    None,
                ) == 0
                {
                    break;
                }
            }
            SymCleanup(process);
        }
        SymSetOptions(options);
    }
    trace
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, os::windows::process::CommandExt, process::Command};

    const STATE: &str = "GATEKIT_CRASH_FIXTURE_ROOT";
    const SESSION: &str = "0123456789abcdef0123456789abcdef";
    const CODE: u32 = 0xe0474b01;

    #[test]
    #[ignore = "Launched by the external dump and unwind test"]
    fn fixture() -> io::Result<()> {
        let root = PathBuf::from(env::var_os(STATE).unwrap());
        unsafe extern "system" fn previous(info: *const EXCEPTION_POINTERS) -> i32 {
            // The fixture owns this previous filter. End this child directly
            // so Windows never invokes a debugger, dialog or WER reporter.
            unsafe { ExitProcess((*(*info).ExceptionRecord).ExceptionCode as u32) }
        }
        unsafe {
            SetErrorMode(SEM_NOGPFAULTERRORBOX);
            SetUnhandledExceptionFilter(Some(previous))
        };
        gatekit_session::fault::enable_runtime_dump(&root, SESSION)?;
        gatekit_session::fault::enable_runtime_dump(&root, SESSION)?;
        assert!(gatekit_session::fault::enable_runtime_dump(&root, &"f".repeat(32)).is_err());
        unsafe { RaiseException(CODE, 1, 0, null()) };
        Err(fail(
            "The crash fixture resumed after an unhandled exception",
        ))
    }

    #[test]
    fn worker_collects_a_matching_dump_and_unwinds_before_exit() -> io::Result<()> {
        let root = env::current_exe()?
            .parent()
            .unwrap()
            .canonicalize()?
            .join(format!("gatekit-crash-{}", crate::profile::unique()?));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("Incidents"))?;
        let mut notice = Notice::new(&root, SESSION);
        let before = crate::capture::color::counter_time()? as u64;
        let mut child = Command::new(env::current_exe()?)
            .args(["--exact", "--ignored", "incidents::runtime::tests::fixture"])
            .env(STATE, &root)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let process = child.as_raw_handle();
        let pid = child.id();
        let created = crate::launch::creation_time(process)?;
        let staged = root.join("test.dmp");
        let mut evidence = Evidence::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
        loop {
            assert!(std::time::Instant::now() < deadline);
            if unsafe { WaitForSingleObject(notice.handle().unwrap(), 5000) } != WAIT_OBJECT_0 {
                if child.try_wait()?.is_none() {
                    continue;
                }
                panic!("Capture fixture exited without a notice");
            }
            if notice.pending() {
                match notice.collect(process, &staged, &mut evidence, None) {
                    Err(e) if e.raw_os_error() == Some(32) => continue,
                    result => {
                        result?;
                        break;
                    }
                }
            }
        }
        let exit = child.wait()?;
        evidence.observed_exit();
        assert_eq!(exit.code(), Some(CODE as i32));
        assert!(!notice.path.exists());
        drop(notice);
        let id = "gatekit-run-1300-1";
        let record = format!(
            "session={id}\ngame_pid={pid}\nprocess_creation_filetime={created}\nrenderer=fixture\nexit_code={}\n",
            CODE as i32
        );
        evidence.collect_dumps(&record);
        assert_eq!(evidence.dumps, std::slice::from_ref(&staged));
        assert_eq!(evidence.outcome(exit), "crash");
        evidence.publish(&root, id, &record, evidence.outcome(exit))?;
        assert!(!staged.exists());
        let report = read(&root, id)?;
        assert_eq!(report["age_reference"], "exception_filter");
        assert!(
            (before..=evidence.exit_qpc.unwrap())
                .contains(&report["incident_qpc_100ns"].as_u64().unwrap())
        );
        assert!(report["report_delay_ms"].is_number());
        assert_eq!(report["exception"], "0xE0474B01");
        assert_eq!(report["reason"], "before-first-frame");
        assert!(report["module"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(report["dump"].is_string());
        assert!(report["dump_reason"].is_null() && report["stack_reason"].is_null());
        assert!(report["stack"].as_array().unwrap().len() > 1);
        assert_eq!(list(&root)?["incidents"][0]["id"], id);
        assert!(read(&root, "../gatekit-run-1300-1").is_err());
        fs::remove_dir_all(root)
    }
}
