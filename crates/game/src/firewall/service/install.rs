//! Read-only client verification and elevated service maintenance.
//! The registered image name commits to its bytes,
//! so an update can keep the previous image until the new process is running.
use super::*;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Seek,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt},
    ptr::null,
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, INVALID_HANDLE_VALUE, LocalFree},
        Security::Authorization::*,
        Storage::FileSystem::*,
        System::{Com::CoTaskMemFree, SystemServices::ACCESS_ALLOWED_ACE_TYPE},
        UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath},
    },
    core::w,
};

const DISPLAY: &str = "GateKit Network Service";
const ACCESS: u32 = SERVICE_QUERY_CONFIG
    | SERVICE_QUERY_STATUS
    | SERVICE_START
    | SERVICE_STOP
    | SERVICE_CHANGE_CONFIG
    | DELETE;
const PRIVILEGES: &str = "SeChangeNotifyPrivilege\0SeImpersonatePrivilege\0";
const WAIT_MS: u32 = 60_000;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

// The shell and SCM supply NUL-terminated strings valid for the lifetime
// of the containing allocation.
unsafe fn string(p: *const u16) -> OsString {
    if p.is_null() {
        return OsString::new();
    }
    unsafe {
        let mut n = 0;
        while *p.add(n) != 0 {
            n += 1;
        }
        OsString::from_wide(std::slice::from_raw_parts(p, n))
    }
}

fn program_files() -> io::Result<PathBuf> {
    let mut raw = null_mut();
    let (hr, path) = unsafe {
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, null_mut(), &mut raw);
        let path = if hr >= 0 {
            string(raw)
        } else {
            OsString::new()
        };
        CoTaskMemFree(raw.cast());
        (hr, PathBuf::from(path))
    };
    if hr < 0
        || !path.is_absolute()
        || drive_path(&path)? != path
        || path.to_str().is_none_or(|p| p.contains(['%', '"']))
    {
        return Err(fail("Expected a physical Program Files directory"));
    }
    Ok(path)
}

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn protected() -> io::Result<Descriptor> {
    let mut d = null_mut();
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            // Clients inspect the DACL and hash the image. No execution,
            // creation, deletion or write permission is needed.
            w!("O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;IU)"),
            SDDL_REVISION_1,
            &mut d,
            null_mut(),
        )
    })?;
    Ok(Descriptor(d))
}

impl Descriptor {
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

fn trusted(sid: &str) -> bool {
    matches!(
        sid,
        "S-1-5-18" | "S-1-5-32-544" |
        // Windows Modules Installer owns Program Files on a stock system.
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
    )
}

fn verify_access(file: &File, private: bool) -> io::Result<()> {
    let mut owner = null_mut();
    let mut acl = null_mut();
    let mut d = null_mut();
    let invalid = || fail("The network service location is not protected");
    // The owner, DACL and ACEs point into the OS allocation retained here.
    unsafe {
        let code = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut d,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let _allocation = Descriptor(d);
        let mut control = 0;
        let mut revision = 0;
        check(GetSecurityDescriptorControl(d, &mut control, &mut revision))?;
        if !trusted(&gatekit_session::sid_string(owner)?)
            || acl.is_null()
            || IsValidAcl(acl) == 0
            || private && control & SE_DACL_PROTECTED == 0
        {
            return Err(invalid());
        }
        for index in 0..u32::from((*acl).AceCount) {
            let mut ace = null_mut();
            check(GetAce(acl, index, &mut ace))?;
            let header = &*ace.cast::<ACE_HEADER>();
            if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
                continue;
            }
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE
                || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>()
            {
                return Err(invalid());
            }
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            if (*ace).Mask & !(FILE_GENERIC_READ | FILE_GENERIC_EXECUTE) != 0
                && !trusted(&gatekit_session::sid_string(
                    (&raw mut (*ace).SidStart).cast(),
                )?)
            {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

fn image(root: &Path, digest: &str) -> PathBuf {
    root.join(format!("gatekit-network-{digest}.exe"))
}

fn command(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

fn registered(root: &Path, cmd: &str) -> io::Result<(PathBuf, String)> {
    if let Some(hash) = cmd
        .strip_prefix(&format!("\"{}\\gatekit-network-", root.display()))
        .and_then(|s| s.strip_suffix(".exe\""))
        && hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Ok((image(root, hash), hash.into()));
    }
    Err(fail("Unexpected GateKitNetwork service command"))
}

fn source() -> io::Result<(File, String)> {
    use windows_sys::Win32::System::{
        LibraryLoader::GetModuleHandleW, ProcessStatus::K32GetMappedFileNameW,
    };
    let path = std::env::current_exe()?;
    let _route = gatekit_session::hold_route(
        path.parent()
            .ok_or_else(|| fail("Missing installer directory"))?,
    )?;
    let mut handle = pin(&path, false)?;
    // Match the opened file to the loaded main module in the NT device
    // namespace. Hash and copy through that same non-shareable source.
    let mut mapped = vec![0u16; 32768];
    let mut opened = vec![0u16; 32768];
    let (a, b) = unsafe {
        let module = GetModuleHandleW(null());
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        (
            K32GetMappedFileNameW(
                GetCurrentProcess(),
                module.cast(),
                mapped.as_mut_ptr(),
                mapped.len() as u32,
            ),
            GetFinalPathNameByHandleW(
                handle.as_raw_handle(),
                opened.as_mut_ptr(),
                opened.len() as u32,
                VOLUME_NAME_NT,
            ),
        )
    };
    if a == 0
        || a != b
        || a as usize >= mapped.len()
        || mapped[..a as usize] != opened[..b as usize]
    {
        return Err(fail("Installer file does not match the loaded executable"));
    }
    let mut digest = Sha256::new();
    io::copy(&mut handle, &mut digest)?;
    handle.rewind()?;
    Ok((handle, format!("{:x}", digest.finalize())))
}

fn inspect(path: &Path) -> io::Result<(File, String)> {
    let handle = pin(path, false)?;
    validate_private_handle(&handle, path)?;
    verify_access(&handle, true)?;
    Ok((handle, crate::digest(path)?))
}

fn verified(path: &Path, hash: &str) -> io::Result<File> {
    let (handle, actual) = inspect(path)?;
    if actual != hash {
        return Err(fail(
            "Network service image does not match its registered digest",
        ));
    }
    Ok(handle)
}

fn copy_new(path: &Path, source: File, hash: &str) -> io::Result<File> {
    let d = protected()?;
    let handle = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            FILE_GENERIC_WRITE,
            0,
            &d.attributes(),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut output = unsafe { File::from_raw_handle(handle) };
    let result = io::copy(&mut &source, &mut output).and_then(|_| output.sync_all());
    drop(output);
    let result = result.and_then(|_| verified(path, hash));
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn config(service: &Sc, root: &Path) -> io::Result<(PathBuf, String)> {
    // QueryServiceConfigW limits the complete result to 8 KiB.
    let mut storage = [0usize; 8192 / size_of::<usize>()];
    let cfg = storage.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    let mut needed = 0;
    unsafe {
        check(QueryServiceConfigW(
            service.0,
            cfg,
            size_of_val(&storage) as u32,
            &mut needed,
        ))?;
        let cfg = &*cfg;
        if cfg.dwServiceType != SERVICE_WIN32_OWN_PROCESS
            || string(cfg.lpDisplayName) != DISPLAY
            || string(cfg.lpServiceStartName) != "LocalSystem"
            || !string(cfg.lpDependencies).is_empty()
            || !string(cfg.lpLoadOrderGroup).is_empty()
            || cfg.dwStartType != SERVICE_AUTO_START
        {
            return Err(fail("Unexpected GateKitNetwork service configuration"));
        }
        let cmd = string(cfg.lpBinaryPathName);
        registered(
            root,
            cmd.to_str()
                .ok_or_else(|| fail("Invalid service command"))?,
        )
    }
}

fn privileges(service: &Sc) -> io::Result<()> {
    let mut storage = [0usize; 8192 / size_of::<usize>()];
    let mut needed = 0;
    unsafe {
        check(QueryServiceConfig2W(
            service.0,
            SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
            storage.as_mut_ptr().cast(),
            size_of_val(&storage) as u32,
            &mut needed,
        ))?;
        let mut p =
            (*storage.as_ptr().cast::<SERVICE_REQUIRED_PRIVILEGES_INFOW>()).pmszRequiredPrivileges;
        let mut actual = Vec::new();
        while !p.is_null() && *p != 0 {
            let s = string(p);
            p = p.add(s.encode_wide().count() + 1);
            actual.push(s);
        }
        actual.sort();
        if actual
            != PRIVILEGES
                .split_terminator('\0')
                .map(OsString::from)
                .collect::<Vec<_>>()
        {
            return Err(fail("Unexpected network service privileges"));
        }
    }
    Ok(())
}

fn select(service: &Sc, path: &Path) -> io::Result<()> {
    check(unsafe {
        ChangeServiceConfigW(
            service.0,
            SERVICE_NO_CHANGE,
            SERVICE_AUTO_START,
            SERVICE_NO_CHANGE,
            wide(command(path)).as_ptr(),
            null(),
            null_mut(),
            null(),
            null(),
            null(),
            null(),
        )
    })
}

fn create(scm: &Sc, path: &Path) -> io::Result<Sc> {
    let service = Sc::new(unsafe {
        CreateServiceW(
            scm.0,
            NAME,
            wide(DISPLAY).as_ptr(),
            ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_DISABLED,
            SERVICE_ERROR_NORMAL,
            wide(command(path)).as_ptr(),
            null(),
            null_mut(),
            null(),
            null(),
            null(),
        )
    })?;
    let mut names = wide(PRIVILEGES);
    let info = SERVICE_REQUIRED_PRIVILEGES_INFOW {
        pmszRequiredPrivileges: names.as_mut_ptr(),
    };
    // Never enable the service with the default LocalSystem privilege set.
    let result = check(unsafe {
        ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
            (&raw const info).cast(),
        )
    })
    .and_then(|_| privileges(&service))
    .and_then(|_| select(&service, path));
    if let Err(error) = result {
        check(unsafe { DeleteService(service.0) })?;
        return Err(error);
    }
    Ok(service)
}

fn wait_state(service: &Sc, expected: u32) -> io::Result<()> {
    let mask = if expected == SERVICE_RUNNING {
        SERVICE_NOTIFY_RUNNING | SERVICE_NOTIFY_STOPPED
    } else {
        SERVICE_NOTIFY_STOPPED
    };
    let observed = unsafe { WaitServiceState(service.0, mask, WAIT_MS, null_mut()) };
    let status = service.status()?;
    if observed != expected || status.dwCurrentState != expected {
        return Err(io::Error::other(format!(
            "Network service transition unconfirmed (notification {observed}, state {}, exit code {})",
            status.dwCurrentState, status.dwWin32ExitCode
        )));
    }
    Ok(())
}

struct ProcessAcl(*mut ACL);

impl Drop for ProcessAcl {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0.cast());
        }
    }
}

// The original process DACL remains in force. Add only the permission that
// QueryFullProcessImageNameW needs for an interactive Manager or CLI.
unsafe fn with_image_query(old: *const ACL) -> io::Result<ProcessAcl> {
    if old.is_null() || unsafe { IsValidAcl(old) } == 0 {
        return Err(fail("Missing service process DACL"));
    }
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let mut size = size_of_val(&sid) as u32;
    let mut entry = EXPLICIT_ACCESS_W {
        grfAccessMode: GRANT_ACCESS,
        grfAccessPermissions: PROCESS_QUERY_LIMITED_INFORMATION,
        ..Default::default()
    };
    let mut acl = null_mut();
    let code = unsafe {
        check(CreateWellKnownSid(
            WinInteractiveSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        ))?;
        BuildTrusteeWithSidW(&mut entry.Trustee, sid.as_mut_ptr().cast());
        SetEntriesInAclW(1, &entry, old, &mut acl)
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(ProcessAcl(acl))
}

/// Called only by the SCM entry point, before publishing the pipe. This
/// grant expires with our process and never changes the SCM object or token.
pub(super) fn allow_image_query() -> io::Result<()> {
    unsafe {
        let raw = OpenProcess(
            PROCESS_READ_CONTROL | PROCESS_WRITE_DAC,
            0,
            GetCurrentProcessId(),
        );
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _process = OwnedHandle::from_raw_handle(raw);
        let mut d = null_mut();
        let mut old = null_mut();
        let code = GetSecurityInfo(
            raw,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut old,
            null_mut(),
            &mut d,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let _descriptor = Descriptor(d);
        let acl = with_image_query(old)?;
        let code = SetSecurityInfo(
            raw,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl.0,
            null(),
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        Ok(())
    }
}

fn process_image(pid: u32, wait: bool) -> io::Result<(OwnedHandle, OsString)> {
    let rights = PROCESS_QUERY_LIMITED_INFORMATION | if wait { PROCESS_SYNCHRONIZE } else { 0 };
    let raw = unsafe { OpenProcess(rights, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut name = vec![0u16; 32768];
    let mut len = name.len() as u32;
    check(unsafe { QueryFullProcessImageNameW(raw, 0, name.as_mut_ptr(), &mut len) })?;
    Ok((process, OsString::from_wide(&name[..len as usize])))
}

fn process(service: &Sc, path: &Path, wait: bool) -> io::Result<(u32, OwnedHandle)> {
    let pid = service.running_pid()?;
    let (process, name) = process_image(pid, wait)?;
    if service.running_pid()? != pid || name != path.as_os_str() {
        return Err(fail("Network service process changed"));
    }
    Ok((pid, process))
}

struct ClientImage {
    path: PathBuf,
    pins: Vec<File>,
}

fn location() -> io::Result<(PathBuf, Vec<File>)> {
    let parent = program_files()?;
    let route = gatekit_session::hold_route(&parent)?;
    verify_access(
        route
            .last()
            .ok_or_else(|| fail("Missing Program Files directory"))?,
        false,
    )?;
    Ok((parent.join(DISPLAY), route))
}

// Only damage to a recognized installation permits suggesting repair.
// Unknown configuration, inaccessible files and untrusted ACLs fail closed.
fn client_image(service: &Sc) -> io::Result<Option<ClientImage>> {
    let (root, mut pins) = location()?;
    let (path, expected) = config(service, &root)?;
    privileges(service)?;
    // Do not race the maintenance writer while it switches the registered
    // image. The client only needs to share this route with other readers.
    let directory = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(&root)?;
    if !crate::checked(&root)?.is_dir() {
        return Err(fail("Expected a service directory"));
    }
    verify_access(&directory, true)?;
    pins.push(directory);
    match inspect(&path) {
        Ok((image, actual)) if actual == expected => {
            pins.push(image);
            Ok(Some(ClientImage { path, pins }))
        }
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn client_status(service: &Sc) -> io::Result<&'static str> {
    let Some(image) = client_image(service)? else {
        return Ok("damaged");
    };
    match service.status()?.dwCurrentState {
        SERVICE_STOPPED => Ok("stopped"),
        SERVICE_RUNNING => {
            process(service, &image.path, false)?;
            Ok("running")
        }
        _ => Ok("unknown"),
    }
}

pub(super) fn endpoint(service: &Sc) -> io::Result<(u32, OwnedHandle, Vec<File>)> {
    let image = client_image(service)?
        .ok_or_else(|| fail("Network service image is damaged. Run repair."))?;
    let (pid, handle) = process(service, &image.path, false)?;
    Ok((pid, handle, image.pins))
}

fn start(service: &Sc, path: &Path) -> io::Result<()> {
    if service.status()?.dwCurrentState == SERVICE_STOPPED {
        check(unsafe { StartServiceW(service.0, 0, null()) })?;
        wait_state(service, SERVICE_RUNNING)?;
    }
    process(service, path, false).map(drop)
}

fn stop(service: &Sc, path: &Path) -> io::Result<bool> {
    if service.status()?.dwCurrentState == SERVICE_STOPPED {
        return Ok(false);
    }
    let (_, running) = process(service, path, true)?;
    let mut status = SERVICE_STATUS::default();
    check(unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) })?;
    wait_state(service, SERVICE_STOPPED)?;
    if unsafe { WaitForSingleObject(running.as_raw_handle(), WAIT_MS) } != WAIT_OBJECT_0 {
        return Err(fail("Network service process exit unconfirmed"));
    }
    Ok(true)
}

fn lookup(scm: &Sc) -> io::Result<Option<Sc>> {
    match scm.service(ACCESS) {
        Err(e) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => Ok(None),
        result => result.map(Some),
    }
}

fn remove(scm: &Sc, service: Sc, old: &Path, pin: File) -> io::Result<()> {
    let running = stop(&service, old)?;
    // Check only after the last policy writer has exited.
    let result = super::ensure_no_rules().and_then(|_| check(unsafe { DeleteService(service.0) }));
    if let Err(e) = result {
        if running {
            start(&service, old)?;
        }
        return Err(e);
    }
    drop(service);
    if lookup(scm)?.is_some() {
        return Err(fail("Network service deletion unconfirmed"));
    }
    drop(pin);
    fs::remove_file(old)
}

fn activate(service: &Sc, root: &Path, path: &Path) -> io::Result<()> {
    if config(service, root)?.0 != path {
        return Err(fail("Network service image registration changed"));
    }
    privileges(service)?;
    start(service, path)
}

fn change_image(service: &Sc, root: &Path, old: &Path, new: &Path) -> io::Result<()> {
    let running = stop(service, old)?;
    let result = select(service, new).and_then(|_| activate(service, root, new));
    if let Err(error) = result {
        stop(service, new)?;
        select(service, old)?;
        if running {
            activate(service, root, old)?;
        }
        return Err(error);
    }
    Ok(())
}

fn maintain_locked(scm: &Sc, root: &Path, action: &str) -> io::Result<()> {
    let service = lookup(scm)?;
    let old = service
        .as_ref()
        .map(|s| {
            let (path, hash) = config(s, root)?;
            privileges(s)?;
            Ok::<_, io::Error>((path, hash))
        })
        .transpose()?;
    let mut current = None;
    let mut damaged = None;
    if let Some((path, expected)) = &old {
        match inspect(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && action == "repair" => {}
            Ok((file, actual)) if actual == *expected => current = Some(file),
            Ok((_, actual)) if action == "repair" => damaged = Some(actual),
            Ok(_) => return Err(fail("Network service image is damaged. Run repair.")),
            Err(e) => return Err(e),
        }
    }
    let old = old.map(|(p, _)| p);
    if action == "remove" {
        return match (service, old, current) {
            (Some(s), Some(path), Some(pin)) => remove(scm, s, &path, pin),
            _ => Err(fail("GateKit Network Service is not installed")),
        };
    }
    if let (Some(s), Some(path)) = (&service, &old)
        && action == "install"
    {
        // A second Manager must not upgrade or downgrade a shared installation.
        return start(s, path);
    }
    let (source, hash) = source()?;
    let path = image(root, &hash);
    if let (Some(s), Some(old)) = (&service, &old)
        && old == &path
        && current.is_some()
    {
        return activate(s, root, old);
    }
    if let (Some(s), Some(old), Some(digest)) = (&service, &old, damaged) {
        stop(s, old)?;
        // MoveFileW refuses an existing destination. Preserve unverified
        // bytes and never use them as an executable rollback candidate.
        let backup = root.join(format!("damaged-{digest}-{}.bin", std::process::id()));
        check(unsafe { MoveFileW(wide(old).as_ptr(), wide(backup).as_ptr()) })?;
    }
    let installed = copy_new(&path, source, &hash)?;
    let result = if let (Some(s), Some(old)) = (&service, &old) {
        change_image(s, root, old, &path)
    } else {
        create(scm, &path).and_then(|s| {
            if let Err(error) = activate(&s, root, &path) {
                stop(&s, &path)?;
                check(unsafe { DeleteService(s.0) })?;
                return Err(error);
            }
            Ok(())
        })
    };
    if let Err(error) = result {
        drop(installed);
        // A failed rollback may leave the new image registered. Never
        // remove its executable without checking the current SCM entry.
        match lookup(scm)? {
            Some(s) if config(&s, root)?.0 == path => {}
            _ => fs::remove_file(&path)?,
        }
        return Err(error);
    }
    if let Some(old) = old
        && old != path
        && current.is_some()
    {
        drop(current);
        fs::remove_file(old)?;
    }
    Ok(())
}

pub fn maintain(action: &str) -> io::Result<()> {
    if !matches!(action, "install" | "repair" | "remove") {
        return Err(fail("Unknown network service maintenance operation"));
    }
    let (root, _route) = location()?;
    let scm = Sc::manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    let created = !root.try_exists()?;
    if created {
        if action == "remove" || lookup(&scm)?.is_some() {
            return Err(fail("Missing network service directory"));
        }
        let d = protected()?;
        check(unsafe { CreateDirectoryW(wide(&root).as_ptr(), &d.attributes()) })?;
    }
    // One maintenance writer per installation. Deny write and delete
    // sharing on the directory itself while preserving child file access.
    let guard = File::options()
        .access_mode(FILE_GENERIC_READ | FILE_ADD_FILE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&root)?;
    if !crate::checked(&root)?.is_dir() {
        return Err(fail("Expected a service directory"));
    }
    verify_access(&guard, true)?;
    let result = maintain_locked(&scm, &root, action);
    drop(guard);
    if action == "remove" && result.is_ok() {
        if fs::read_dir(&root)?.next().transpose()?.is_none() {
            fs::remove_dir(&root)?;
        }
    } else if created && result.is_err() {
        let _ = fs::remove_dir(&root);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_reads_the_mapped_executable() -> io::Result<()> {
        let (_, digest) = source()?;
        assert_eq!(digest, crate::digest(&std::env::current_exe()?)?);
        Ok(())
    }

    #[test]
    #[ignore = "Requires read access to the Windows SCM and a stock Program Files ACL"]
    fn read_only_windows_maintenance_prerequisites() -> io::Result<()> {
        assert_eq!(unsafe { IsUserAnAdmin() }, 0, "Run as an ordinary user");
        let (root, _pins) = location()?;
        let scm = Sc::manager(SC_MANAGER_CONNECT)?;
        // Task Scheduler runs as LocalSystem. Only query rights are requested.
        let schedule = Sc::new(unsafe { OpenServiceW(scm.0, w!("Schedule"), CLIENT_ACCESS) })
            .expect("OpenServiceW with query rights");
        let status = schedule.status().expect("QueryServiceStatusEx");
        assert_eq!(status.dwCurrentState, SERVICE_RUNNING);
        wait_state(&schedule, SERVICE_RUNNING)?;
        assert_eq!(
            config(&schedule, &root).unwrap_err().to_string(),
            "Unexpected GateKitNetwork service configuration"
        );
        assert!(endpoint(&schedule).is_err());
        let (_, name) = process_image(std::process::id(), false)?;
        assert_eq!(name, std::env::current_exe()?.as_os_str());
        Ok(())
    }

    #[test]
    #[ignore = "Requires the installed GateKit Network Service running as LocalSystem"]
    fn ordinary_client_verifies_installed_service() -> io::Result<()> {
        assert_eq!(unsafe { IsUserAnAdmin() }, 0, "Run as an ordinary user");
        let service = client_service()?;
        let (pid, _handle, _pins) = endpoint(&service)?;
        assert_eq!(pid, service.running_pid()?);
        assert_eq!(client_status(&service)?, "running");
        Ok(())
    }

    #[test]
    fn interactive_clients_get_only_read_access() -> io::Result<()> {
        let descriptor = protected()?;
        let (mut acl, mut present, mut defaulted) = (null_mut(), 0, 0);
        unsafe {
            check(GetSecurityDescriptorDacl(
                descriptor.0,
                &mut present,
                &mut acl,
                &mut defaulted,
            ))?;
            assert!(present != 0 && !acl.is_null());
            let mut readers = 0;
            for i in 0..u32::from((*acl).AceCount) {
                let mut raw = null_mut();
                check(GetAce(acl, i, &mut raw))?;
                let entry = raw.cast::<ACCESS_ALLOWED_ACE>();
                assert_eq!(u32::from((*entry).Header.AceType), ACCESS_ALLOWED_ACE_TYPE);
                let sid = gatekit_session::sid_string((&raw mut (*entry).SidStart).cast())?;
                if !trusted(&sid) {
                    assert_eq!(sid, "S-1-5-4");
                    assert_eq!((*entry).Mask, FILE_GENERIC_READ);
                    readers += 1;
                }
            }
            assert_eq!(readers, 1);
        }
        Ok(())
    }

    #[test]
    fn interactive_process_grant_is_limited_to_query() -> io::Result<()> {
        let mut empty = ACL::default();
        unsafe {
            check(InitializeAcl(
                &mut empty,
                size_of::<ACL>() as u32,
                ACL_REVISION,
            ))?;
            let acl = with_image_query(&empty)?;
            assert_eq!((*acl.0).AceCount, 1);
            let mut raw = null_mut();
            check(GetAce(acl.0, 0, &mut raw))?;
            let entry = raw.cast::<ACCESS_ALLOWED_ACE>();
            assert_eq!(u32::from((*entry).Header.AceType), ACCESS_ALLOWED_ACE_TYPE);
            assert_eq!((*entry).Mask, PROCESS_QUERY_LIMITED_INFORMATION);
            assert_eq!((*entry).Header.AceFlags, 0);
            assert_eq!(
                gatekit_session::sid_string((&raw mut (*entry).SidStart).cast())?,
                "S-1-5-4"
            );
        }
        Ok(())
    }

    #[test]
    fn only_the_exact_protected_service_command_is_accepted() {
        let root = Path::new(r"C:\Program Files\GateKit Network Service");
        let hash = "ab".repeat(32);
        let exe = image(root, &hash);
        let cmd = command(&exe);
        assert_eq!(registered(root, &cmd).unwrap(), (exe, hash.clone()));
        for other in [
            cmd.trim_matches('"').to_owned(),
            format!("{cmd} --action"),
            cmd.replace("Program Files", "Users"),
            cmd.replace(&hash, "..\\other"),
            cmd.replace(&hash, &"z".repeat(64)),
            cmd.replace(&hash, &"a".repeat(63)),
        ] {
            assert!(registered(root, &other).is_err());
        }
    }

    #[test]
    fn maintenance_is_closed_to_unknown_actions_and_untrusted_owners() {
        assert!(maintain("start").is_err());
        assert!(!trusted("S-1-5-32-545"));
        assert!(!trusted("S-1-5-11"));
        assert!(trusted("S-1-5-32-544"));
        assert!(trusted("S-1-5-18"));
        assert!(wide(PRIVILEGES).ends_with(&[0, 0]));
    }
}
