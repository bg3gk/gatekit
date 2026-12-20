use sha2::{Digest, Sha256};
use std::{
    fs, io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    ptr::null,
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, CompareObjectHandles, DUPLICATE_SAME_ACCESS, DuplicateHandle,
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA,
        GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    },
    System::{
        IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, PostQueuedCompletionStatus},
        JobObjects::*,
        Threading::{
            CREATE_NO_WINDOW, CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, OpenEventW,
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            RegisterWaitForSingleObject, SetEvent, UnregisterWaitEx, WT_EXECUTEDEFAULT,
            WaitForMultipleObjects, WaitForSingleObject,
        },
    },
};

// One worker performs one launch. Its descendants stay in the named job even
// if the worker exits unexpectedly. No player process is killed on handle loss.
#[derive(Debug)]
struct SessionJob {
    job: OwnedHandle,
    keeper: (u32, u64),
}
static SESSION_JOB: OnceLock<SessionJob> = OnceLock::new();
const JOB_OBJECT_QUERY: u32 = 0x0004;

pub(crate) fn keeper() -> Option<(u32, u64)> {
    SESSION_JOB.get().map(|session| session.keeper)
}

pub fn contains(process: windows_sys::Win32::Foundation::HANDLE) -> io::Result<bool> {
    let job = SESSION_JOB
        .get()
        .ok_or_else(|| io::Error::other("Private profile job is unavailable"))?;
    in_job(process, job.job.as_raw_handle())
}

fn in_job(process: HANDLE, job: HANDLE) -> io::Result<bool> {
    let mut member = 0;
    // The caller holds both handles for the duration of the membership query.
    if unsafe { IsProcessInJob(process, job, &mut member) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(member != 0)
}

fn job_name(profile: &Path) -> io::Result<Vec<u16>> {
    object_name(profile, "Game")
}

fn object_name(profile: &Path, kind: &str) -> io::Result<Vec<u16>> {
    let path = profile.join("workspace.id");
    crate::validate_writable_file(&path)?;
    let id = fs::read(path)?;
    if id.is_empty() || id.len() > 4096 {
        return Err(io::Error::other("Invalid profile identity"));
    }
    let name = format!("Global\\GateKit.{kind}.{:x}\0", Sha256::digest(id));
    Ok(name.encode_utf16().collect())
}

fn active(job: HANDLE) -> io::Result<u32> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // The caller keeps the job and this fixed-size output alive for the query.
    if unsafe {
        QueryInformationJobObject(
            job,
            JobObjectBasicAccountingInformation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(info.ActiveProcesses)
}

fn lookup(profile: &Path) -> io::Result<Option<OwnedHandle>> {
    let name = job_name(profile)?;
    let raw = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr()) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(unsafe { OwnedHandle::from_raw_handle(raw) }))
}

/// A live job name also protects asset pins after the last writer exits.
pub fn occupied(profile: &Path) -> io::Result<bool> {
    let Some(job) = lookup(profile)? else {
        return Ok(false);
    };
    // A disconnected Manager may have missed the last exit. Drop our
    // temporary reference before asking the keeper to verify membership.
    if matches!(active(job.as_raw_handle()), Ok(0)) {
        drop(job);
        recheck(profile)?;
    }
    Ok(true)
}

pub(crate) fn recheck(profile: &Path) -> io::Result<()> {
    let name = object_name(profile, "Recheck")?;
    let raw = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            return Ok(());
        }
        return Err(error);
    }
    let event = unsafe { OwnedHandle::from_raw_handle(raw) };
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Check the exact process, not just the existence of the workspace job.
pub(crate) fn member(profile: &Path, process: &OwnedHandle) -> io::Result<bool> {
    match lookup(profile)? {
        Some(job) => in_job(process.as_raw_handle(), job.as_raw_handle()),
        None => Ok(false),
    }
}

/// Only the owning launch worker itself may remain during teardown.
pub fn can_restore() -> bool {
    SESSION_JOB
        .get()
        .is_none_or(|session| matches!(active(session.job.as_raw_handle()), Ok(1)))
}

// Windows drops the job *name* when the last handle closes even if members
// remain. A second instance of this executable keeps a query-only reference
// and the asset pins. It runs outside the job, never opens the game or sends
// input, and exits as soon as the last writer leaves. If it dies first the
// normal worker still owns all pins and the job.
fn inherit(handle: HANDLE, access: u32) -> io::Result<OwnedHandle> {
    let mut copy = std::ptr::null_mut();
    let flags = if access == 0 {
        DUPLICATE_SAME_ACCESS
    } else {
        0
    };
    // The caller owns handle. The duplicate belongs to this process until
    // the single-threaded worker spawns the lease holder.
    if unsafe {
        let current = GetCurrentProcess();
        DuplicateHandle(current, handle, current, &mut copy, access, 1, flags)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(copy) })
}

const LEASE_VIEW: &str = "GATEKIT_LEASE_VIEW";

fn completion_port() -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn notifications(profile: &Path, job: &OwnedHandle) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let name = object_name(profile, "Recheck")?;
    let raw = unsafe { CreateEventW(null(), 0, 0, name.as_ptr()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let existing = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let event = unsafe { OwnedHandle::from_raw_handle(raw) };
    if existing {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Lease recheck already in use",
        ));
    }
    let port = completion_port()?;
    let link = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
        CompletionKey: std::ptr::null_mut(),
        CompletionPort: port.as_raw_handle(),
    };
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectAssociateCompletionPortInformation,
            (&raw const link).cast(),
            size_of_val(&link) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((port, event))
}

/// A descendant may deny OpenProcess. Retain the job and every asset pin
/// until the kernel confirms zero writers. Both job notifications and
/// explicit Manager checks only wake the authoritative count query.
fn wait_for_empty(
    port: HANDLE,
    check: HANDLE,
    count: impl Fn() -> io::Result<u32>,
) -> io::Result<()> {
    unsafe extern "system" fn wake(port: *mut std::ffi::c_void, _: bool) {
        unsafe { PostQueuedCompletionStatus(port, 0, 0, null()) };
    }
    let mut wait = std::ptr::null_mut();
    // The completion port outlives the registration and all callbacks.
    let registered = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            check,
            Some(wake),
            port,
            u32::MAX,
            WT_EXECUTEDEFAULT,
        )
    } != 0;
    if registered {
        while !matches!(count(), Ok(0)) {
            let mut code = 0;
            let mut key = 0;
            let mut entry = std::ptr::null_mut();
            if unsafe { GetQueuedCompletionStatus(port, &mut code, &mut key, &mut entry, u32::MAX) }
                == 0
            {
                break;
            }
        }
        unsafe { UnregisterWaitEx(wait, INVALID_HANDLE_VALUE) };
    }
    // If the completion channel itself failed, explicit admission still
    // wakes the lease without granting a caller permission to release it.
    while !matches!(count(), Ok(0)) {
        if unsafe { WaitForSingleObject(check, u32::MAX) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn keep_lease(job: &OwnedHandle, pins: &[fs::File], profile: &Path) -> io::Result<(u32, u64)> {
    // An event works even for GUI applications with no console. Wait for the
    // event or an early exit, never for data on a possibly inherited pipe.
    let ready = unsafe { CreateEventW(null(), 1, 0, null()) };
    if ready.is_null() {
        return Err(io::Error::last_os_error());
    }
    let ready = unsafe { OwnedHandle::from_raw_handle(ready) };
    let notify = inherit(ready.as_raw_handle(), EVENT_MODIFY_STATE)?;
    let (port, event) = notifications(profile, job)?;
    let port = inherit(port.as_raw_handle(), 0)?;
    let event = inherit(event.as_raw_handle(), PROCESS_SYNCHRONIZE)?;
    let job = inherit(job.as_raw_handle(), JOB_OBJECT_QUERY)?;
    let owner = inherit(unsafe { GetCurrentProcess() }, PROCESS_SYNCHRONIZE)?;
    let handles = format!(
        "{}:{}:{}:{}:{}",
        job.as_raw_handle() as usize,
        owner.as_raw_handle() as usize,
        notify.as_raw_handle() as usize,
        port.as_raw_handle() as usize,
        event.as_raw_handle() as usize,
    );
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.env_remove(LEASE_VIEW);
    if profile.ends_with("GameView/Workspace") {
        cmd.env(LEASE_VIEW, profile);
    }
    #[cfg(not(test))]
    cmd.args(["__lease", &handles]);
    #[cfg(test)]
    cmd.args([
        "--ignored",
        "--exact",
        "process_job::tests::lease_fixture",
        "--nocapture",
    ])
    .env("GATEKIT_TEST_LEASE", &handles);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let copies = pins
        .iter()
        .map(|f| inherit(f.as_raw_handle(), 0))
        .collect::<io::Result<Vec<_>>>()?;
    let keeper = cmd.spawn()?;
    drop(copies);
    drop(job);
    drop(owner);
    drop(notify);
    drop(port);
    drop(event);
    let wait = [keeper.as_raw_handle(), ready.as_raw_handle()];
    // Bound by the preparation budget that also applies to the launch request.
    match unsafe { WaitForMultipleObjects(2, wait.as_ptr(), 0, 120_000) } {
        value if value == WAIT_OBJECT_0 + 1 => Ok((
            keeper.id(),
            crate::launch::creation_time(keeper.as_raw_handle())?,
        )),
        windows_sys::Win32::Foundation::WAIT_FAILED => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other("The profile lease holder did not start")),
    }
}

/// Job completion messages can be dropped. After the launcher exits, wait on
/// a pinned member, then enumerate again to include its surviving descendants.
fn drain(job: HANDLE) -> io::Result<()> {
    loop {
        let count = active(job)?;
        if count == 0 {
            return Ok(());
        }
        let bytes = size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()
            + (count as usize - 1) * size_of::<usize>();
        let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // The flexible array is pointer-aligned. The snapshot can be shorter
        // than the current group if a child joined after the count query.
        let result = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast(),
                bytes.try_into().map_err(io::Error::other)?,
                std::ptr::null_mut(),
            )
        };
        if result == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_MORE_DATA as i32) {
                continue;
            }
            return Err(error);
        }
        let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let length = list.NumberOfProcessIdsInList as usize;
        if length == 0 {
            continue;
        }
        let first = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
            / size_of::<usize>();
        let ids = &buffer[first..first + length];
        for &id in ids {
            let raw = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    u32::try_from(id).map_err(io::Error::other)?,
                )
            };
            if raw.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                    continue;
                }
                return Err(error);
            }
            let member = unsafe { OwnedHandle::from_raw_handle(raw) };
            if !in_job(member.as_raw_handle(), job)?
                || unsafe { WaitForSingleObject(member.as_raw_handle(), 0) } == WAIT_OBJECT_0
            {
                continue;
            }
            if unsafe { WaitForSingleObject(member.as_raw_handle(), u32::MAX) } != WAIT_OBJECT_0 {
                return Err(io::Error::last_os_error());
            }
            break;
        }
    }
}

pub(crate) fn lease_worker(handles: &str) -> io::Result<()> {
    let invalid = || io::Error::other("Invalid profile lease handles");
    let (job, rest) = handles.split_once(':').ok_or_else(invalid)?;
    let (owner, rest) = rest.split_once(':').ok_or_else(invalid)?;
    let (notify, rest) = rest.split_once(':').ok_or_else(invalid)?;
    let (port, check) = rest.split_once(':').ok_or_else(invalid)?;

    let parse = |value: &str| {
        value
            .parse::<usize>()
            .ok()
            .filter(|v| *v > 0 && *v < isize::MAX as usize)
            .map(|v| v as HANDLE)
            .ok_or_else(invalid)
    };
    let (job, owner, notify) = (parse(job)?, parse(owner)?, parse(notify)?);
    let (port, check) = (parse(port)?, parse(check)?);
    active(job)?;
    if unsafe { WaitForSingleObject(owner, 0) } != windows_sys::Win32::Foundation::WAIT_TIMEOUT {
        return Err(invalid());
    }
    if unsafe { SetEvent(notify) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // Inherited file handles keep the admitted files pinned after owner loss.
    if unsafe { WaitForSingleObject(owner, u32::MAX) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    if drain(job).is_err() {
        wait_for_empty(port, check, || active(job))?;
    }
    if let Some(path) = std::env::var_os(LEASE_VIEW) {
        let view = Path::new(&path);
        let name = job_name(view)?;
        let raw = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let expected = unsafe { OwnedHandle::from_raw_handle(raw) };
        if unsafe { CompareObjectHandles(expected.as_raw_handle(), job) } == 0 {
            return Err(invalid());
        }
        // The job name protects the view until the last writer is gone.
        // Ordinary admission performs the same recovery if it wins the race.
        drop(expected);
        if unsafe { CloseHandle(job) } == 0 {
            return Err(io::Error::last_os_error());
        }
        crate::appcontainer::recover_lease(view)?;
    }
    Ok(())
}

pub fn bind_launcher(profile: &Path, pins: &[fs::File]) -> io::Result<()> {
    let name = job_name(profile)?;
    // A null security attributes pointer creates a non-inheritable handle.
    // The NUL-terminated name remains live through CreateJobObjectW.
    let raw = unsafe { CreateJobObjectW(null(), name.as_ptr()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let existing = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // A successful creation/open transfers an owned handle to the caller.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    if existing {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Previous game process group is still active",
        ));
    }
    let keeper = keep_lease(&job, pins, profile)?;
    // Only this launcher is assigned. Its future children enter the job at
    // creation without a suspend/assign race. No breakaway flags are enabled.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    SESSION_JOB
        .set(SessionJob { job, keeper })
        .expect("one game launch per process");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::TestDirectory;
    use std::{
        env,
        process::{Child, Command, Stdio},
    };
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };

    fn helper(root: &Path, role: &str) -> io::Result<Child> {
        Command::new(env::current_exe()?)
            .args(["--exact", "process_job::tests::job_helper", "--nocapture"])
            .env("GATEKIT_JOB_TEST_ROOT", root)
            .env("GATEKIT_JOB_TEST_ROLE", role)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
    }

    #[test]
    #[ignore = "Child of the profile lease test"]
    fn lease_fixture() -> io::Result<()> {
        lease_worker(&env::var("GATEKIT_TEST_LEASE").map_err(io::Error::other)?)
    }

    #[test]
    fn job_helper() -> io::Result<()> {
        let Some(root) = env::var_os("GATEKIT_JOB_TEST_ROOT") else {
            return Ok(());
        };
        let root = Path::new(&root);
        match env::var("GATEKIT_JOB_TEST_ROLE").unwrap().as_str() {
            "outer" => {
                helper(root, "controller")?.wait()?;
            }
            "controller" => {
                // This is also the lock used by the real launcher.
                let _lock = crate::profile::lock(root)?;
                let pin = crate::profile_shot::pin(&root.join("asset"), false)?;
                bind_launcher(root, &[pin])?;
                crate::profiles::write_json(&root.join("keeper"), &keeper().unwrap().0)?;
                crate::profiles::write_json(&root.join("controller"), &std::process::id())?;
                helper(root, "game")?.wait()?;
            }
            "game" => {
                crate::profiles::write_json(&root.join("game"), &std::process::id())?;
                let mut child = helper(root, "descendant")?;
                wait_until(root, "finish-game")?;
                assert!(child.try_wait()?.is_none());
                // Deliberately exit with the helper still writing.
            }
            "descendant" => {
                crate::profiles::write_json(&root.join("descendant"), &std::process::id())?;
                wait_until(root, "finish-helper")?;
                fs::write(root.join("flushed"), "complete")?;
            }
            "new-controller" => {
                let Ok(_lock) = crate::profile::lock(root) else {
                    std::process::exit(42);
                };
                bind_launcher(root, &[])?;
                crate::profiles::write_json(&root.join("new-keeper"), &keeper().unwrap().0)?;
                wait_until(root, "finish-controller")?;
                // At the point a replacement could start its own game, inspect
                // the original PIDs. The test still holds both process handles.
                for name in ["controller", "game", "descendant"] {
                    let old = live_handle(&root.join(name))?;
                    if unsafe { WaitForSingleObject(old.as_raw_handle(), 0) } != WAIT_OBJECT_0 {
                        fs::write(root.join("overlap"), name)?;
                        return Err(io::Error::other(
                            "Replacement admitted before old game group exited",
                        ));
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn wait_until(root: &Path, file: &str) -> io::Result<()> {
        TestDirectory::watch(root, false)?.until(|| root.join(file).try_exists())
    }

    fn live_handle(path: &Path) -> io::Result<OwnedHandle> {
        TestDirectory::watch(path.parent().unwrap(), false)?.until(|| path.try_exists())?;
        let pid: u32 = serde_json::from_slice(&fs::read(path)?)?;
        // Pin this fixture-owned process before interrupting the launcher.
        let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    #[test]
    fn denied_member_access_waits_for_verified_exit_even_if_completion_is_lost() -> io::Result<()> {
        use std::{sync::mpsc, thread, time::Duration};
        for lost in [false, true] {
            let id = crate::profile::unique()?;
            let root = env::temp_dir().join(format!("gatekit-job-recheck-{id}"));
            fs::create_dir(&root)?;
            fs::write(root.join("workspace.id"), id)?;
            let name = job_name(&root)?;
            let raw = unsafe { CreateJobObjectW(null(), name.as_ptr()) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = unsafe { OwnedHandle::from_raw_handle(raw) };
            let (port, check) = notifications(&root, &job)?;
            let mut child = helper(&root, "descendant")?;
            if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0
            {
                return Err(io::Error::last_os_error());
            }
            // An unassociated port reproduces loss of all exit messages.
            let receiver = if lost { completion_port()? } else { port };
            let (observed, updates) = mpsc::channel();
            thread::scope(|scope| -> io::Result<()> {
                let waiter = scope.spawn(|| {
                    wait_for_empty(receiver.as_raw_handle(), check.as_raw_handle(), || {
                        let writers = active(job.as_raw_handle())?;
                        observed.send(writers).map_err(io::Error::other)?;
                        Ok(writers)
                    })
                });
                let next = || {
                    updates
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(io::Error::other)
                };
                let before = next();
                // An early or stale recheck must never discharge a writer.
                recheck(&root)?;
                let checked = next();
                let premature = waiter.is_finished();
                fs::File::create_new(root.join("finish-helper"))?;
                assert!(child.wait()?.success());
                if lost {
                    assert!(occupied(&root)?);
                }
                let result = loop {
                    match next() {
                        Ok(1) => continue,
                        result => break result,
                    }
                };
                if result.is_err() {
                    unsafe { PostQueuedCompletionStatus(receiver.as_raw_handle(), 0, 0, null()) };
                }
                assert_eq!(before?, 1);
                assert_eq!(checked?, 1);
                assert!(!premature);
                assert_eq!(result?, 0);
                waiter.join().unwrap()
            })?;
            drop((job, receiver, check));
            assert!(!occupied(&root)?);
            crate::validate_tree(&root, true)?;
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn controller_loss_preserves_game_and_excludes_all_writers() -> io::Result<()> {
        check_interruption("controller")
    }
    #[test]
    fn outer_loss_preserves_game_and_excludes_all_writers() -> io::Result<()> {
        check_interruption("outer")
    }
    fn check_interruption(role: &str) -> io::Result<()> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("gatekit-job-{}-{stamp}", std::process::id()));
        fs::create_dir_all(&root)?;
        fs::write(root.join("workspace.id"), stamp.to_string())?;
        fs::File::create_new(root.join("session.lock"))?;
        fs::File::create_new(root.join("asset"))?;
        let mut controller = helper(&root, role)?;
        let worker = live_handle(&root.join("controller"))?;
        let lease = live_handle(&root.join("keeper"))?;
        let game = live_handle(&root.join("game"))?;
        let descendant = live_handle(&root.join("descendant"))?;
        assert_eq!(helper(&root, "new-controller")?.wait()?.code(), Some(42));
        controller.kill()?;
        controller.wait()?;
        for process in [&game, &descendant] {
            assert_eq!(
                unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
                windows_sys::Win32::Foundation::WAIT_TIMEOUT
            );
        }
        assert_eq!(
            crate::profile::lock(&root).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(helper(&root, "new-controller")?.wait()?.code(), Some(42));
        fs::File::create_new(root.join("finish-game"))?;
        for process in [&worker, &game] {
            assert_eq!(
                unsafe { WaitForSingleObject(process.as_raw_handle(), 5_000) },
                WAIT_OBJECT_0
            );
        }
        assert_eq!(
            crate::profile::lock(&root).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(
            fs::File::options()
                .write(true)
                .open(root.join("asset"))
                .is_err()
        );
        fs::File::create_new(root.join("finish-helper"))?;
        assert_eq!(
            unsafe { WaitForSingleObject(descendant.as_raw_handle(), 5_000) },
            WAIT_OBJECT_0
        );
        assert_eq!(fs::read(root.join("flushed"))?, b"complete");
        assert_eq!(
            unsafe { WaitForSingleObject(lease.as_raw_handle(), 5000) },
            WAIT_OBJECT_0
        );
        assert!(!occupied(&root)?);
        {
            let mut replacement = helper(&root, "new-controller")?;
            let replacement_lease = live_handle(&root.join("new-keeper"))?;
            fs::File::create_new(root.join("finish-controller"))?;
            assert!(
                replacement.wait()?.success(),
                "Profile did not become available"
            );
            assert_eq!(
                unsafe { WaitForSingleObject(replacement_lease.as_raw_handle(), 5000) },
                WAIT_OBJECT_0
            );
            assert!(!occupied(&root)?);
            assert!(!root.join("overlap").exists(), "Game instances overlapped");
        }
        for process in [worker, game, descendant] {
            // These handles refer to the original processes even if their PIDs are reused.
            assert_eq!(
                unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
                WAIT_OBJECT_0
            );
        }
        fs::remove_dir_all(root)
    }
}
