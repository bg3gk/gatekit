//! Explicit renderer launch and monitoring on an inactive desktop. No input APIs.
use std::{
    cmp::Ordering,
    env,
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    process::{Child, Command, ExitStatus},
    ptr,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::{LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Globalization::CompareStringOrdinal,
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    },
    System::{StationsAndDesktops::*, Threading::*},
};

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

fn user_object_name(handle: HDESK) -> io::Result<String> {
    let mut text = [0u16; 256];
    let mut size = 0;
    // Fixed UTF-16 buffer, byte length expected by Win32.
    if handle.is_null()
        || unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_NAME,
                text.as_mut_ptr().cast(),
                size_of_val(&text) as u32,
                &mut size,
            )
        } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let end = text
        .iter()
        .position(|n| *n == 0)
        .ok_or_else(|| io::Error::other("User object name too long"))?;
    String::from_utf16(&text[..end]).map_err(io::Error::other)
}

pub struct Desktop {
    handle: HDESK,
    name: String,
    package: Option<String>,
    pub input: bool,
    pub diagnostic_stdio: bool,
    pub worker_inherited: bool,
    pub owner_pid: Option<u32>,
}
impl Drop for Desktop {
    fn drop(&mut self) {
        // handle is solely owned and the creating thread is restored beforehand.
        unsafe {
            CloseDesktop(self.handle);
        }
    }
}
impl Desktop {
    pub fn create() -> io::Result<Self> {
        Self::create_with(None, ptr::null())
    }

    pub(crate) fn for_container(owner: &str, sid: &str) -> io::Result<Self> {
        // Only this new desktop permits low-integrity windows. Do not modify
        // WinSta0 or grant switch, journal, or hook access to the renderer.
        let rights = DESKTOP_CREATEWINDOW
            | DESKTOP_CREATEMENU
            | DESKTOP_READOBJECTS
            | DESKTOP_WRITEOBJECTS
            | DESKTOP_ENUMERATE;
        let sddl = format!(
            "O:{owner}D:P(A;;{rights:#x};;;SY)(A;;{rights:#x};;;{owner})(A;;{rights:#x};;;{sid})S:(ML;;NW;;;LW)"
        );
        let mut descriptor = ptr::null_mut();
        // Both SIDs come from Windows. The descriptor is needed only during
        // CreateDesktopW and has no effect on the caller's current desktop.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(sddl.as_ref()).as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let created = Self::create_with(Some(sid), &attributes);
        unsafe {
            LocalFree(descriptor);
        }
        created
    }

    fn create_with(
        package: Option<&str>,
        security: *const SECURITY_ATTRIBUTES,
    ) -> io::Result<Self> {
        if user_object_name(unsafe { GetProcessWindowStation() })? != "WinSta0" {
            return Err(io::Error::other("Expected interactive window station"));
        }
        let stamp = if package.is_some() {
            use std::hash::{BuildHasher, RandomState};
            let hash = RandomState::new();
            (u128::from(hash.hash_one(0u8)) << 64) | u128::from(hash.hash_one(1u8))
        } else {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos()
        };
        let name = format!("GateKit-Private-{}-{stamp}", std::process::id());
        // No switch rights, inherited handles, active desktop mutation or global ACL changes.
        let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        if original.is_null() {
            return Err(io::Error::last_os_error());
        }
        // The renderer-window unit test exercises its thread-local focus
        // guard on a private fixture. Never grant this to a game desktop.
        let fixture_rights = if cfg!(test) && package.is_none() {
            DESKTOP_HOOKCONTROL
        } else {
            0
        };
        let handle = unsafe {
            CreateDesktopW(
                wide(name.as_ref()).as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                DESKTOP_CREATEWINDOW
                    | DESKTOP_READOBJECTS
                    | DESKTOP_WRITEOBJECTS
                    | DESKTOP_ENUMERATE
                    | fixture_rights,
                security,
            )
        };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let desk = Self {
            handle,
            name,
            package: package.map(str::to_owned),
            input: false,
            diagnostic_stdio: false,
            worker_inherited: false,
            owner_pid: Some(std::process::id()),
        };
        if unsafe { SetThreadDesktop(original) } == 0 {
            return Err(io::Error::last_os_error());
        }
        desk.verify()?;
        Ok(desk)
    }
    pub fn full_name(&self) -> String {
        format!(r"WinSta0\{}", self.name)
    }
    pub(crate) fn container_name(&self, sid: &str) -> io::Result<String> {
        if self.package.as_deref() != Some(sid)
            || self.input
            || self.owner_pid != Some(std::process::id())
            || self.worker_inherited
        {
            return Err(io::Error::other("Unrelated AppContainer desktop"));
        }
        self.verify()?;
        Ok(self.full_name())
    }

    pub fn on_thread<T: Send>(
        &self,
        action: impl FnOnce() -> io::Result<T> + Send,
    ) -> io::Result<T> {
        self.verify()?;
        if self.input {
            return Err(io::Error::other("Expected an inactive desktop"));
        }
        let expected = self.name();
        // Scoped join retains the owned desktop until this fresh thread
        // exits. Its association ends at thread exit, even on panic.
        let handle = self.handle as usize;
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("Private desktop monitor".into())
                .spawn_scoped(scope, move || {
                    if unsafe { SetThreadDesktop(handle as HDESK) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Self::verify_thread(expected)?;
                    action()
                })?
                .join()
                .map_err(|_| io::Error::other("Private desktop monitor panicked"))?
        })
    }

    pub(crate) fn verify_thread(expected: &str) -> io::Result<()> {
        let handle = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        let mut input = 1i32;
        if user_object_name(unsafe { GetProcessWindowStation() })? != "WinSta0"
            || user_object_name(handle)? != expected
            || unsafe {
                GetUserObjectInformationW(
                    handle,
                    UOI_IO,
                    (&raw mut input).cast(),
                    size_of_val(&input) as u32,
                    ptr::null_mut(),
                )
            } == 0
            || input != 0
        {
            return Err(io::Error::other("Private desktop worker identity mismatch"));
        }
        Ok(())
    }
    pub fn from_current_worker(expected: &str) -> io::Result<Self> {
        let name = user_object_name(unsafe { GetThreadDesktop(GetCurrentThreadId()) })?;
        let parent = super::cloud_guard::current_parent()?;
        let prefix = format!("GateKit-Private-{parent}-");
        if name != expected
            || !name
                .strip_prefix(&prefix)
                .is_some_and(|s| s.parse::<u128>().is_ok_and(|n| n != 0))
            || user_object_name(unsafe { GetProcessWindowStation() })? != "WinSta0"
        {
            return Err(io::Error::other(
                "Worker is not on the requested private desktop",
            ));
        }
        // Own a read-only reference to this exact desktop and check its input flag.
        let handle =
            unsafe { OpenDesktopW(wide(name.as_ref()).as_ptr(), 0, 0, DESKTOP_READOBJECTS) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let desk = Self {
            handle,
            name,
            package: None,
            input: false,
            diagnostic_stdio: false,
            worker_inherited: true,
            owner_pid: Some(parent),
        };
        desk.verify()?;
        Ok(desk)
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn verify(&self) -> io::Result<()> {
        let mut input = 1_i32;
        // The BOOL output is written for the explicit desktop handle, never the active desktop.
        if user_object_name(self.handle)? != self.name
            || unsafe {
                GetUserObjectInformationW(
                    self.handle,
                    UOI_IO,
                    (&raw mut input).cast(),
                    4,
                    ptr::null_mut(),
                )
            } == 0
            || (input != 0) != self.input
        {
            return Err(io::Error::other(
                "Requested desktop identity or input state unverified",
            ));
        }
        Ok(())
    }
}

// Encode one argv element using Microsoft's backslash-before-quote rules.
pub(crate) fn argument(s: &OsStr, line: &mut Vec<u16>) {
    let slash = u16::from(b'\\');
    let quote = u16::from(b'"');
    line.push(quote);
    let mut pending = 0;
    for ch in s.encode_wide() {
        if ch == slash {
            pending += 1;
            continue;
        }
        let escape = if ch == quote {
            pending * 2 + 1
        } else {
            pending
        };
        line.extend(std::iter::repeat_n(slash, escape));
        line.push(ch);
        pending = 0;
    }
    line.extend(std::iter::repeat_n(slash, pending * 2));
    line.push(quote);
}

fn key_order(a: &[u16], b: &[u16]) -> Ordering {
    // A Windows environment is keyed and sorted with case-insensitive ordinal comparisons.
    let value =
        unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) };
    value.cmp(&2)
}

// Match std::process::Command's short local-drive CWD spelling. Legacy
// relative-path consumers see this value via GetCurrentDirectoryW.
fn renderer_directory(path: &std::path::Path) -> io::Result<Vec<u16>> {
    if let Some(text) = path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        let bytes = text.as_bytes();
        if bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes.get(1..3) == Some(b":\\")
            && text.encode_utf16().count() < 260
        {
            let local = std::path::Path::new(text);
            if !same_file::is_same_file(local, path)? {
                return Err(io::Error::other(
                    "Private renderer working directory identity mismatch",
                ));
            }
            return Ok(wide(local.as_os_str()));
        }
    }
    Ok(wide(path.as_os_str()))
}

fn environment(command: &Command) -> Vec<u16> {
    let mut pairs: Vec<(Vec<u16>, Vec<u16>)> = env::vars_os()
        .map(|(k, v)| (k.encode_wide().collect(), v.encode_wide().collect()))
        .collect();
    for (key, value) in command.get_envs() {
        let key: Vec<_> = key.encode_wide().collect();
        pairs.retain(|(k, _)| key_order(k, &key) != Ordering::Equal);
        if let Some(value) = value {
            pairs.push((key, value.encode_wide().collect()));
        }
    }
    pairs.sort_by(|a, b| key_order(&a.0, &b.0));
    let mut block = Vec::new();
    for (k, v) in pairs {
        block.extend(k);
        block.push(u16::from(b'='));
        block.extend(v);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

pub enum Renderer {
    Ordinary(Child),
    Private { pid: u32, process: OwnedHandle },
}
impl AsRawHandle for Renderer {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        match self {
            Self::Ordinary(child) => child.as_raw_handle(),
            Self::Private { process, .. } => process.as_raw_handle(),
        }
    }
}
impl Renderer {
    /// A long-lived worker must not inherit any of a shell's pipe handles.
    pub fn host(
        cmd: &Command,
        report: &std::path::Path,
        channel: &[OwnedHandle],
    ) -> io::Result<Self> {
        Self::spawn_explicit(cmd, None, report, channel)
    }

    pub fn spawn(
        cmd: &mut Command,
        desk: Option<&Desktop>,
        session: &std::path::Path,
    ) -> io::Result<Self> {
        let Some(desk) = desk else {
            return cmd.spawn().map(Self::Ordinary);
        };
        desk.verify()?;
        if desk.worker_inherited {
            return cmd.spawn().map(Self::Ordinary);
        }
        Self::spawn_explicit(cmd, Some(desk), session, &[])
    }

    fn spawn_explicit(
        cmd: &Command,
        desk: Option<&Desktop>,
        session: &std::path::Path,
        channel: &[OwnedHandle],
    ) -> io::Result<Self> {
        let app = wide(cmd.get_program());
        let mut line = Vec::new();
        argument(cmd.get_program(), &mut line);
        for arg in cmd.get_args() {
            line.push(u16::from(b' '));
            argument(arg, &mut line);
        }
        if line.contains(&0) {
            return Err(io::Error::other("Invalid process arguments"));
        }
        line.push(0);
        let cwd = renderer_directory(
            cmd.get_current_dir()
                .ok_or_else(|| io::Error::other("Missing private renderer directory"))?,
        )?;
        let mut name = desk.map(|desk| wide(desk.full_name().as_ref()));
        let block = environment(cmd);
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: name.as_mut().map_or(ptr::null_mut(), Vec::as_mut_ptr),
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        // Private environment block and UTF-16 buffers outlive CreateProcessW. The
        // extended variant points to a live STARTUPINFOEXW with an explicit
        // handle allowlist.
        let mut spawn = |startup: &STARTUPINFOW, inherit: bool, flags: u32| {
            if unsafe {
                CreateProcessW(
                    app.as_ptr(),
                    line.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    i32::from(inherit),
                    CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | flags,
                    block.as_ptr().cast(),
                    cwd.as_ptr(),
                    startup,
                    &mut info,
                )
            } == 0
            {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        };
        if desk.is_none_or(|desk| desk.diagnostic_stdio) {
            super::diagnostic_stdio::create(session, desk.is_some(), startup, channel, spawn)?;
        } else {
            spawn(&startup, false, 0)?;
        }
        drop(unsafe { OwnedHandle::from_raw_handle(info.hThread) });
        Ok(Self::Private {
            pid: info.dwProcessId,
            process: unsafe { OwnedHandle::from_raw_handle(info.hProcess) },
        })
    }
    pub fn id(&self) -> u32 {
        match self {
            Self::Ordinary(child) => child.id(),
            Self::Private { pid, .. } => *pid,
        }
    }
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            Self::Ordinary(child) => child.try_wait(),
            Self::Private { process, .. } => {
                match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
                    WAIT_TIMEOUT => Ok(None),
                    WAIT_OBJECT_0 => self.wait().map(Some),
                    _ => Err(io::Error::last_os_error()),
                }
            }
        }
    }
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        let raw = match self {
            Self::Private { process, .. } => process.as_raw_handle(),
            Self::Ordinary(child) => return child.wait(),
        };
        let mut code = 0;
        // Wait once for this owned process. GetExitCodeProcess writes an unsigned status.
        if unsafe { WaitForSingleObject(raw, u32::MAX) } != WAIT_OBJECT_0
            || unsafe { GetExitCodeProcess(raw, &mut code) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(ExitStatus::from_raw(code))
    }
}

#[cfg(test)]
mod desktop_metrics;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_excludes_callers_extra_inheritable_pipe() -> io::Result<()> {
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
        let (_reader, writer) = io::pipe()?;
        let pipe = writer.as_raw_handle();
        if unsafe { SetHandleInformation(pipe, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let folder = env::temp_dir();
        let report = folder.join(format!("host-{}", crate::profile::unique()?));
        let mut cmd = Command::new(env::current_exe()?);
        cmd.current_dir(&folder)
            .args([
                "--ignored",
                "--exact",
                "inactive::tests::host_fixture",
                "--nocapture",
            ])
            .env("GATEKIT_TEST_PIPE", (pipe as usize).to_string());
        let mut child = Renderer::host(&cmd, &report, &[])?;
        drop(writer);
        let status = child.wait()?;
        assert_eq!(child.try_wait()?, Some(status));
        let path = report.with_extension("log");
        let log = std::fs::read_to_string(&path)?;
        std::fs::remove_file(path)?;
        assert!(status.success() && log.contains("host stderr"), "{log}");
        assert!(!report.with_extension("stdout").exists());
        Ok(())
    }

    #[test]
    #[ignore = "Child verifying the detached host handle allowlist"]
    fn host_fixture() {
        use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
        let extra = env::var("GATEKIT_TEST_PIPE")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        // Probe the inherited slot only. It may be unused or already re-allocated.
        assert_ne!(unsafe { GetFileType(extra as _) }, FILE_TYPE_PIPE);
        eprintln!("host stderr");
    }

    #[test]
    fn explicit_desktop_and_private_environment_reach_inert_child() -> io::Result<()> {
        let mut desk = Desktop::create()?;
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let report = folder.join(format!("{}.txt", desk.name));
        let mut command = Command::new(env::current_exe()?);
        command
            .current_dir(&folder)
            .args(["--exact", "inactive::tests::child", "--ignored"])
            .env("GATEKIT_TEST_DESKTOP", &desk.name)
            .env("GATEKIT_TEST_REPORT", &report);
        for capture in [false, true] {
            desk.diagnostic_stdio = capture;
            let mut child = Renderer::spawn(&mut command, Some(&desk), &report)?;
            assert!(child.wait()?.success());
            assert_eq!(std::fs::read_to_string(&report)?, desk.name);
            std::fs::remove_file(&report)?;
            if capture {
                for (ext, content) in [("stdout", "Captured stdout"), ("stderr", "Captured stderr")]
                {
                    let path = report.with_extension(ext);
                    assert!(std::fs::read_to_string(&path)?.contains(content));
                    std::fs::remove_file(path)?;
                }
            }
        }
        desk.verify()?;
        Ok(())
    }
    use std::path::Path;
    #[test]
    fn standard_grandchild_inherits_workers_private_desktop() -> io::Result<()> {
        let desk = Desktop::create()?;
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let report = root.join(format!("{}-grandchild.txt", desk.name));
        let mut command = Command::new(env::current_exe()?);
        command
            .current_dir(&root)
            .args(["--exact", "inactive::tests::worker_fixture", "--ignored"])
            .env("GATEKIT_TEST_DESKTOP", &desk.name)
            .env("GATEKIT_TEST_REPORT", &report);
        let status = Renderer::spawn(&mut command, Some(&desk), &report)?.wait()?;
        assert!(status.success(), "{status}");
        assert_eq!(std::fs::read_to_string(&report)?, desk.name);
        desk.verify()?;
        std::fs::remove_file(report)
    }
    #[test]
    #[ignore = "Child launching a second inert process from its own desktop"]
    fn worker_fixture() -> io::Result<()> {
        let name = env::var("GATEKIT_TEST_DESKTOP").map_err(io::Error::other)?;
        let desktop = Desktop::from_current_worker(&name)?;
        assert_eq!(
            desktop.owner_pid,
            Some(crate::cloud_guard::current_parent()?)
        );
        assert!(desktop.worker_inherited && !desktop.input);
        let status = Command::new(env::current_exe()?)
            .args(["--exact", "inactive::tests::child", "--ignored"])
            .status()?;
        assert!(status.success(), "{status}");
        Ok(())
    }
    #[test]
    fn native_and_standard_startup_fields() -> io::Result<()> {
        let folder =
            std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        let program = std::fs::canonicalize(env::current_exe()?)?;
        let desk = Desktop::create()?;
        let mut ordinary_cwd = None;
        for (backend, desktop) in [("standard", None), ("native", Some(&desk))] {
            let report = folder.join(format!("{}-{backend}.startup", desk.name));
            let mut cmd = Command::new(&program);
            cmd.args(["--ignored", "--exact", "inactive::tests::startup_child"])
                .env("GATEKIT_TEST_REPORT", &report)
                .current_dir(&folder);
            let status = Renderer::spawn(&mut cmd, desktop, &report)?.wait()?;
            assert!(status.success());
            let data = std::fs::read_to_string(&report)?;
            println!("backend={backend}\n{data}");
            assert!(data.contains("inactive::tests::startup_child"));
            let cwd = data.lines().next().unwrap();
            if let Some(expected) = &ordinary_cwd {
                assert_eq!(cwd, expected);
            } else {
                ordinary_cwd = Some(cwd.to_owned());
            }
        }
        Ok(())
    }
    #[test]
    #[ignore = "Child reporting its own startup fields"]
    fn startup_child() -> io::Result<()> {
        use std::io::Write;
        use windows_sys::Win32::System::Environment::GetCommandLineW;
        // Windows owns this process's NUL-terminated command line for its lifetime.
        let line = unsafe {
            let ptr = GetCommandLineW();
            let mut n = 0;
            while *ptr.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(ptr, n))
        };
        let mut output = std::fs::File::create_new(env::var_os("GATEKIT_TEST_REPORT").unwrap())?;
        writeln!(
            output,
            "cwd={}\ncommand_line={line}",
            env::current_dir()?.display()
        )
    }
    #[test]
    #[ignore = "Child of inactive desktop fixture, no window or input"]
    fn child() -> io::Result<()> {
        use std::io::Write;
        let name = env::var("GATEKIT_TEST_DESKTOP").map_err(io::Error::other)?;
        let current = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        assert!(name.starts_with("GateKit-Private-"));
        assert_eq!(user_object_name(current)?, name);
        let mut input = 1i32;
        assert_ne!(
            unsafe {
                GetUserObjectInformationW(
                    current,
                    UOI_IO,
                    (&raw mut input).cast(),
                    4,
                    ptr::null_mut(),
                )
            },
            0
        );
        assert_eq!(input, 0);
        std::io::stdout().write_all(b"Captured stdout")?;
        std::io::stderr().write_all(b"Captured stderr")?;
        std::fs::File::create_new(env::var_os("GATEKIT_TEST_REPORT").unwrap())?
            .write_all(name.as_bytes())
    }
}
