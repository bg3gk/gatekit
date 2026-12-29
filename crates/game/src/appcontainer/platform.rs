//! The inert lab and the game launcher use the same Win32 process boundary.
//! [AppContainer setup](https://learn.microsoft.com/windows/win32/secauthz/implementing-an-appcontainer)
use super::{checked, profile, validate_tree};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_INSUFFICIENT_BUFFER, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation,
    },
    Security::{Authorization::*, Isolation::*, *},
    Storage::FileSystem::CreateDirectoryW,
    System::{Com::CoTaskMemFree, Threading::*},
};

#[cfg(test)]
use gatekit_session::current_sid as token_sid;
pub(super) use gatekit_session::{identity, sid_string};

pub(super) fn observe_identity(child: HANDLE, exe: &Path, sid: &str) -> io::Result<u32> {
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    // Use the original handle exclusively. Never search for a new process.
    let pid = unsafe { GetProcessId(child) };
    check(unsafe { QueryFullProcessImageNameW(child, 0, path.as_mut_ptr(), &mut len) })?;
    let actual = PathBuf::from(OsString::from_wide(&path[..len as usize]));
    if pid == 0
        || profile::resolve(&actual)? != profile::resolve(exe)?
        || !same_file::is_same_file(actual, exe)?
        || identity(child, true)? != sid
    {
        return Err(io::Error::other("Container process identity mismatch"));
    }
    Ok(pid)
}

pub(super) fn reject_saves(root: &Path) -> io::Result<()> {
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if checked(&path)?.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("lsv"))
            {
                return Err(io::Error::other(
                    "Unexpected game save. Preserve the test profile.",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain([0]).collect()
}

// SAFETY: ptr points to the beginning of a live NUL-terminated OS allocation.
pub(super) unsafe fn from_wide(ptr: *const u16) -> OsString {
    let mut n = 0;
    unsafe {
        while *ptr.add(n) != 0 {
            n += 1
        }
        OsString::from_wide(std::slice::from_raw_parts(ptr, n))
    }
}

pub(super) fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) struct Package {
    pub(super) sid: PSID,
    pub(super) name: String,
    pub(super) folder: PathBuf,
    pub(super) active: bool,
}
impl Package {
    pub(super) fn scope(name: &str, id: u64) -> io::Result<Self> {
        let authority = SID_IDENTIFIER_AUTHORITY {
            Value: [0, 0, 0, 0, 0, 5],
        };
        let mut sid = null_mut();
        unsafe {
            check(AllocateAndInitializeSid(
                &authority,
                5,
                21,
                0x474b,
                id as u32,
                (id >> 32) as u32,
                1000,
                0,
                0,
                0,
                &mut sid,
            ))?;
        }
        Ok(Self {
            name: name.into(),
            sid,
            folder: PathBuf::new(),
            active: false,
        })
    }

    /// Derive the security identifier without registering a Windows profile.
    /// This object owns the SID allocation only, never a package directory.
    pub(super) fn ephemeral(name: &str) -> io::Result<Self> {
        if name.is_empty() || name.contains('\0') {
            return Err(io::Error::other("Invalid AppContainer name"));
        }
        let mut sid = null_mut();
        let hr =
            unsafe { DeriveAppContainerSidFromAppContainerName(wide(name).as_ptr(), &mut sid) };
        if hr != 0 || sid.is_null() {
            return Err(io::Error::other(format!(
                "Cannot derive AppContainer SID ({hr:#x})"
            )));
        }
        Ok(Self {
            sid,
            name: name.to_owned(),
            folder: PathBuf::new(),
            active: false,
        })
    }

    pub(super) fn location(name: &str) -> io::Result<PathBuf> {
        let packages = PathBuf::from(
            env::var_os("LOCALAPPDATA")
                .ok_or_else(|| io::Error::other("Missing local application data"))?,
        )
        .join("Packages");
        Ok(profile::resolve(&packages)?.join(name.to_ascii_lowercase()))
    }

    pub(super) fn register(name: String) -> io::Result<Self> {
        let folder = Self::location(&name)?;
        let expected = Self::ephemeral(&name)?;
        unregistered(&folder, &unsafe { sid_string(expected.sid)? })?;
        let mut sid = null_mut();
        // S_OK is required. In particular, an existing profile is never ours.
        let moniker = wide(&name);
        let hr = unsafe {
            CreateAppContainerProfile(
                moniker.as_ptr(),
                moniker.as_ptr(),
                moniker.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
        if hr != 0 || sid.is_null() {
            return Err(io::Error::other(format!(
                "Cannot create package SID ({hr:#x})"
            )));
        }
        let package = Self {
            sid,
            name,
            folder,
            active: true,
        };
        let actual = package_home(&unsafe { sid_string(sid)? })?;
        if unsafe { EqualSid(expected.sid, sid) } == 0
            || profile::resolve(&actual)? != package.folder.join("AC")
        {
            return Err(io::Error::other(format!(
                "AppContainer profile location mismatch: {}",
                actual.display()
            )));
        }
        Ok(package)
    }
    pub(super) fn existing(name: &str) -> io::Result<Self> {
        let folder = Self::location(name)?;
        // Only the controller can retire the package.
        let mut package = Self::ephemeral(name)?;
        package.folder = folder;
        if profile::resolve(&package_home(&unsafe { sid_string(package.sid)? })?)?
            != package.folder.join("AC")
        {
            return Err(io::Error::other("Package route changed"));
        }
        Ok(package)
    }
    pub(super) fn retire(&mut self) -> io::Result<()> {
        if !self.active {
            return Ok(());
        }
        self.delete_verified()?;
        self.active = false;
        Ok(())
    }

    // Only for a fresh registration or after validating the controller's
    // durable proof. Reopened packages never retry a failed deletion in Drop.
    pub(super) fn delete_verified(&self) -> io::Result<()> {
        if self.folder.try_exists()? {
            validate_tree(&self.folder, true)?;
            reject_saves(&self.folder)?;
        }
        // This is the exact new moniker from our successful registration.
        let hr = unsafe { DeleteAppContainerProfile(wide(&self.name).as_ptr()) };
        if hr < 0 || self.folder.try_exists()? {
            return Err(io::Error::other(format!(
                "Cannot remove temporary profile {} ({hr:#x})",
                self.name
            )));
        }
        unregistered(&self.folder, &unsafe { sid_string(self.sid)? })
    }
}

// Read-only postconditions. Registration and cleanup always go through
// Windows, never through registry edits or removal of a package directory.
pub(super) fn registry(sid: &str) -> io::Result<[bool; 2]> {
    use windows_sys::Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*};
    let mut present = [false; 2];
    for (i, section) in ["Mappings", "Storage"].into_iter().enumerate() {
        let key = wide(format!(
            r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\{section}\{sid}"
        ));
        let mut handle = null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut handle,
            )
        };
        if status == 0 {
            unsafe { RegCloseKey(handle) };
            present[i] = true;
        } else if status != ERROR_FILE_NOT_FOUND {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
    }
    Ok(present)
}

pub(super) fn unregistered(path: &Path, sid: &str) -> io::Result<()> {
    if !fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        || registry(sid)? != [false, false]
    {
        return Err(io::Error::other("Unexpected Windows package state"));
    }
    Ok(())
}
impl Drop for Package {
    fn drop(&mut self) {
        if let Err(e) = self.retire() {
            eprintln!("Retained AppContainer {}: {e}", self.name);
        }
        unsafe {
            FreeSid(self.sid);
        }
    }
}

pub(super) fn package_home(sid: &str) -> io::Result<PathBuf> {
    let mut raw = null_mut();
    unsafe {
        let hr = GetAppContainerFolderPath(wide(sid).as_ptr(), &mut raw);
        if hr < 0 || raw.is_null() {
            return Err(io::Error::other(format!(
                "Cannot query package home ({hr:#x})"
            )));
        }
        let home = PathBuf::from(from_wide(raw));
        CoTaskMemFree(raw.cast());
        Ok(home)
    }
}

pub(super) fn directory(path: &Path, owner: &str, access: &str) -> io::Result<()> {
    // DACL and integrity label are attached at creation, never via a change
    // to an existing path. Protect the fixture from ambient inherited grants.
    let descriptor = wide(format!(
        "O:{owner}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{owner}){access}S:(ML;OICI;NW;;;LW)"
    ));
    let mut sd = null_mut();
    unsafe {
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        ))?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let result = check(CreateDirectoryW(wide(path).as_ptr(), &sa));
        LocalFree(sd);
        result
    }
}

pub(super) use gatekit_session::saves::local_data;
pub(super) fn environment(dir: &Path, extra: &[(&str, &OsStr)]) -> io::Result<Vec<u16>> {
    let system = env::var_os("SystemRoot").ok_or_else(|| io::Error::other("Missing SystemRoot"))?;
    let path = dir
        .to_str()
        .ok_or_else(|| io::Error::other("A Unicode profile path is required"))?;
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if path.as_bytes().get(1..3) != Some(b":\\") || !path.as_bytes()[0].is_ascii_alphabetic() {
        return Err(io::Error::other("A local profile is required"));
    }
    let dir = Path::new(path);
    let mut block = Vec::new();
    let home = dir.to_owned();
    let roaming = home.join("AppData").join("Roaming");
    // Windows appends Packages/<moniker>/AC to this input and derives TEMP
    // from that directory. Supplying the final path would append it twice.
    let local = home.join("AppData").join("Local");
    let temp = dir.join("Temp");
    let home_str = home.to_str().unwrap();
    let system_vars = [
        "CommonProgramFiles",
        "CommonProgramFiles(x86)",
        "ComSpec",
        "NUMBER_OF_PROCESSORS",
        "OS",
        "PROCESSOR_ARCHITECTURE",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "SystemDrive",
    ]
    .map(|key| (key, env::var_os(key).unwrap_or_default()))
    .into_iter()
    .collect::<std::collections::BTreeMap<_, _>>();
    let system32 = Path::new(&system).join("System32");
    let defaults = [
        ("APPDATA", roaming.as_os_str()),
        (
            "CommonProgramFiles",
            system_vars["CommonProgramFiles"].as_os_str(),
        ),
        (
            "CommonProgramFiles(x86)",
            system_vars["CommonProgramFiles(x86)"].as_os_str(),
        ),
        ("ComSpec", system_vars["ComSpec"].as_os_str()),
        ("HOME", home.as_os_str()),
        ("HOMEDRIVE", OsStr::new(&home_str[..2])),
        ("HOMEPATH", OsStr::new(&home_str[2..])),
        ("LOCALAPPDATA", local.as_os_str()),
        (
            "NUMBER_OF_PROCESSORS",
            system_vars["NUMBER_OF_PROCESSORS"].as_os_str(),
        ),
        ("OS", system_vars["OS"].as_os_str()),
        ("PATH", system32.as_os_str()),
        (
            "PROCESSOR_ARCHITECTURE",
            system_vars["PROCESSOR_ARCHITECTURE"].as_os_str(),
        ),
        ("ProgramData", system_vars["ProgramData"].as_os_str()),
        ("ProgramFiles", system_vars["ProgramFiles"].as_os_str()),
        (
            "ProgramFiles(x86)",
            system_vars["ProgramFiles(x86)"].as_os_str(),
        ),
        ("ProgramW6432", system_vars["ProgramW6432"].as_os_str()),
        ("SystemDrive", system_vars["SystemDrive"].as_os_str()),
        ("SystemRoot", system.as_os_str()),
        ("TEMP", temp.as_os_str()),
        ("TMP", temp.as_os_str()),
        ("USERPROFILE", home.as_os_str()),
        ("windir", system.as_os_str()),
    ];
    let mut pairs = defaults.iter().chain(extra).collect::<Vec<_>>();
    pairs.sort_by_key(|(key, _)| key.to_ascii_uppercase());
    for &(key, value) in pairs {
        if value.is_empty() {
            continue;
        }
        block.extend(key.encode_utf16());
        block.push(b'=' as u16);
        block.extend(wide(value));
    }
    block.push(0);
    Ok(block)
}

pub(super) fn create_child(
    exe: &Path,
    command: &str,
    dir: &Path,
    package: &Package,
    vars: &[u16],
    lpac: bool,
) -> io::Result<OwnedHandle> {
    create_child_on(exe, command, dir, package, vars, lpac, None)
}

pub(super) fn create_child_on(
    exe: &Path,
    command: &str,
    dir: &Path,
    package: &Package,
    vars: &[u16],
    lpac: bool,
    desktop: Option<&str>,
) -> io::Result<OwnedHandle> {
    spawn(
        exe,
        command,
        dir,
        Boundary::Container {
            package,
            lpac,
            lan: false,
            internet: false,
        },
        vars,
        desktop,
    )
}

pub(super) fn restrict(sid: PSID, desktop: bool) -> io::Result<OwnedHandle> {
    restricted_token(sid, desktop, Some(WinBuiltinUsersSid))
}

// The registryRead ACLs admit Windows configuration reads without
// including the general Restricted Code group on the user's own keys.
fn registry_filter(out: &mut [usize; 16]) -> io::Result<()> {
    let (mut groups, mut capabilities) = (null_mut(), null_mut());
    let (mut group_count, mut count) = (0, 0);
    unsafe {
        check(DeriveCapabilitySidsFromName(
            wide("registryRead").as_ptr(),
            &mut groups,
            &mut group_count,
            &mut capabilities,
            &mut count,
        ))?;
        let result = if count == 1 && !capabilities.is_null() {
            check(CopySid(
                size_of_val(out) as u32,
                out.as_mut_ptr().cast(),
                *capabilities,
            ))
        } else {
            Err(io::Error::other("Unexpected registryRead capability"))
        };
        for (array, n) in [(groups, group_count), (capabilities, count)] {
            if !array.is_null() {
                for i in 0..n {
                    LocalFree(*array.add(i as usize));
                }
                LocalFree(array.cast());
            }
        }
        result
    }
}

pub(super) fn restricted_token(
    sid: PSID,
    desktop: bool,
    access: Option<WELL_KNOWN_SID_TYPE>,
) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    let mut restricted = null_mut();
    let mut system_sid = [0usize; 16];
    let mut size = size_of_val(&system_sid) as u32;
    if let Some(access) = access {
        unsafe {
            check(CreateWellKnownSid(
                access,
                null_mut(),
                system_sid.as_mut_ptr().cast(),
                &mut size,
            ))?;
        }
    } else {
        // Restrict the second ACL check to Windows servicing-owned resources.
        // No service identity enters the user's groups or privileges. Every
        // access must also pass the unmodified caller's normal DACL check.
        let filter = wide("S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464");
        let mut acl_filter = null_mut();
        unsafe {
            check(ConvertStringSidToSidW(filter.as_ptr(), &mut acl_filter))?;
            let copy = check(CopySid(size, system_sid.as_mut_ptr().cast(), acl_filter));
            LocalFree(acl_filter);
            copy?;
        }
    }
    // The package owns the SID and remains live while Windows copies it.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        let mut logon = [0usize; 128];
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenLogonSid,
            logon.as_mut_ptr().cast(),
            size_of_val(&logon) as u32,
            &mut size,
        ))?;
        let logon = &*logon.as_ptr().cast::<TOKEN_GROUPS>();
        let mut rc = [0usize; 16];
        size = size_of_val(&rc) as u32;
        if access.is_none() {
            registry_filter(&mut rc)
                .map_err(|e| io::Error::other(format!("Registry filter: {e}")))?;
        } else {
            check(CreateWellKnownSid(
                WinRestrictedCodeSid,
                null_mut(),
                rc.as_mut_ptr().cast(),
                &mut size,
            ))?;
        }
        let entries = [
            SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: rc.as_mut_ptr().cast(),
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: logon.Groups[0].Sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: system_sid.as_mut_ptr().cast(),
                Attributes: 0,
            },
        ];
        let flags = DISABLE_MAX_PRIVILEGE | if desktop { WRITE_RESTRICTED } else { 0 };
        let entries = if desktop { &entries[..3] } else { &entries[..] };
        check(CreateRestrictedToken(
            token.as_raw_handle(),
            flags,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            entries.len() as u32,
            entries.as_ptr(),
            &mut restricted,
        ))
        .map_err(|e| io::Error::other(format!("Create restricted token: {e}")))?;
        let restricted = OwnedHandle::from_raw_handle(restricted);
        use windows_sys::Win32::{Foundation::LocalFree, Security::Authorization::*};
        let owner = identity(GetCurrentProcess(), false)?;
        let acl = format!(
            "D:(A;;GA;;;SY)(A;;GA;;;{owner})(A;;GA;;;{})",
            sid_string(sid)?
        );
        let mut descriptor = null_mut();
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(acl).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ))?;
        let mut dacl = TOKEN_DEFAULT_DACL::default();
        let mut present = 0;
        let mut defaulted = 0;
        let result = check(GetSecurityDescriptorDacl(
            descriptor,
            &mut present,
            &mut dacl.DefaultDacl,
            &mut defaulted,
        ))
        .and_then(|_| {
            if present == 0 || dacl.DefaultDacl.is_null() {
                return Err(io::Error::other("Invalid DACL"));
            }
            check(SetTokenInformation(
                restricted.as_raw_handle(),
                TokenDefaultDacl,
                (&raw const dacl).cast(),
                size_of_val(&dacl) as u32,
            ))
        });
        LocalFree(descriptor);
        result?;
        Ok(restricted)
    }
}

pub(super) enum Boundary<'a> {
    Container {
        package: &'a Package,
        lpac: bool,
        lan: bool,
        internet: bool,
    },
    Restricted(&'a OwnedHandle),
}

pub(super) fn spawn(
    exe: &Path,
    command: &str,
    dir: &Path,
    boundary: Boundary<'_>,
    vars: &[u16],
    desktop: Option<&str>,
) -> io::Result<OwnedHandle> {
    let stdin = File::open(r"\\.\NUL")?;
    let (reader, writer) = io::pipe()?;
    diagnostics(reader)?;
    spawn_with_io(
        exe,
        command,
        dir,
        boundary,
        vars,
        desktop,
        &[stdin.as_raw_handle(), writer.as_raw_handle()],
    )
}

pub(super) fn diagnostics(mut reader: io::PipeReader) -> io::Result<()> {
    std::thread::Builder::new()
        .name("Child diagnostics".into())
        .spawn(move || {
            let mut remaining = 8192;
            let mut bytes = [0; 1024];
            while let Ok(n) = reader.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                let size = remaining.min(n);
                if size != 0 {
                    eprint!("{}", String::from_utf8_lossy(&bytes[..size]));
                    remaining -= size;
                }
            }
        })?;

    Ok(())
}

pub(super) fn spawn_with_io(
    exe: &Path,
    command: &str,
    dir: &Path,
    boundary: Boundary<'_>,
    vars: &[u16],
    desktop: Option<&str>,
    handles: &[HANDLE],
) -> io::Result<OwnedHandle> {
    if !(2..=3).contains(&handles.len()) {
        return Err(io::Error::other("Invalid standard handles"));
    }
    let mut desktop = desktop.map(wide);
    let mut status = PROCESS_INFORMATION::default();
    let (package_sid, lpac, token, lan, internet) = match boundary {
        Boundary::Container {
            package,
            lpac,
            lan,
            internet,
        } => (package.sid, lpac, null_mut(), lan, internet),
        Boundary::Restricted(token) => (null_mut(), false, token.as_raw_handle(), false, false),
    };
    let mut caps = SECURITY_CAPABILITIES {
        AppContainerSid: package_sid,
        ..Default::default()
    };
    // The attribute list borrows both the entry and its aligned SID until
    // CreateProcessW returns. Never grant this capability to the display.
    let mut sids = [[0u32; 17]; 2];
    let mut entries = [SID_AND_ATTRIBUTES::default(); 2];
    for (enabled, kind) in [
        (lan, WinCapabilityPrivateNetworkClientServerSid),
        (internet, WinCapabilityInternetClientSid),
    ] {
        if !enabled {
            continue;
        }
        let index = caps.CapabilityCount as usize;
        let network_sid = &mut sids[index];
        let entry = &mut entries[index];
        let mut size = size_of_val(network_sid) as u32;
        entry.Sid = network_sid.as_mut_ptr().cast();
        check(unsafe { CreateWellKnownSid(kind, null_mut(), entry.Sid, &mut size) })?;
        entry.Attributes = windows_sys::Win32::System::SystemServices::SE_GROUP_ENABLED as u32;
        caps.Capabilities = entries.as_mut_ptr();
        caps.CapabilityCount += 1;
    }
    for &handle in handles {
        check(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) })?;
    }
    let count = 1 + u32::from(lpac) + u32::from(token.is_null());
    // PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT from winbase.h.
    let opt_out = 1u32;
    let mut bytes = 0;
    unsafe {
        InitializeProcThreadAttributeList(null_mut(), count, 0, &mut bytes);
    }
    if bytes == 0
        || io::Error::last_os_error().raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
    {
        return Err(io::Error::last_os_error());
    }
    let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let list = storage.as_mut_ptr().cast();
    struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for Attributes {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.0);
            }
        }
    }
    // The environment, capabilities, SID and attribute backing allocation all
    // outlive CreateProcess. Only the private stdio handles are inherited.
    unsafe {
        check(InitializeProcThreadAttributeList(
            list, count, 0, &mut bytes,
        ))?;
        let _attributes = Attributes(list);
        if lpac {
            check(UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY as usize,
                (&raw const opt_out).cast(),
                size_of_val(&opt_out),
                null_mut(),
                null(),
            ))?;
        }
        if token.is_null() {
            check(UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&raw const caps).cast(),
                size_of_val(&caps),
                null_mut(),
                null(),
            ))?;
        }
        check(UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(handles),
            null_mut(),
            null(),
        ))?;
        let startup = STARTUPINFOEXW {
            StartupInfo: STARTUPINFOW {
                cb: size_of::<STARTUPINFOEXW>() as u32,
                lpDesktop: desktop.as_mut().map_or(null_mut(), Vec::as_mut_ptr),
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: handles[0],
                hStdOutput: handles[1],
                hStdError: *handles.last().unwrap(),
                ..Default::default()
            },
            lpAttributeList: list,
        };
        let environment = if vars.is_empty() {
            null()
        } else {
            vars.as_ptr().cast()
        };
        let flags = CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
        if token.is_null() {
            check(CreateProcessW(
                wide(exe).as_ptr(),
                wide(command).as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                environment,
                wide(dir).as_ptr(),
                &startup.StartupInfo,
                &mut status,
            ))?;
        } else {
            check(CreateProcessAsUserW(
                token,
                wide(exe).as_ptr(),
                wide(command).as_mut_ptr(),
                null(),
                null(),
                1,
                flags,
                environment,
                wide(dir).as_ptr(),
                &startup.StartupInfo,
                &mut status,
            ))?;
        }
        let process = OwnedHandle::from_raw_handle(status.hProcess);
        let _thread = OwnedHandle::from_raw_handle(status.hThread);
        Ok(process)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_session::player_name;
    use std::{
        hash::{BuildHasher, RandomState},
        io::Write,
        os::windows::fs::OpenOptionsExt,
    };
    use windows_sys::Win32::{
        Foundation::WAIT_OBJECT_0,
        Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
        },
        UI::Shell::*,
    };

    #[test]
    fn short_paths_preserve_the_player_moniker() -> io::Result<()> {
        let id = "0123456789abcdef01234567";
        let ac = Path::new("lab/AC");
        let base = ac.join(id);
        assert_eq!(player_name(&base), Some(format!("gatekit.player.{id}")));
        assert!(player_name(&ac.join(id.to_uppercase())).is_none());
        assert!(player_name(&ac.join(&id[..23])).is_none());
        assert!(player_name(&Path::new("lab/other").join(id)).is_none());
        let home = base.join("Home");
        assert_eq!(
            local_data(&home)?,
            home.join(format!("AppData/Local/Packages/gatekit.player.{id}/AC"))
        );
        assert!(local_data(Path::new("lab/Probe/Home"))?.ends_with("Packages/Probe/AC"));
        Ok(())
    }

    #[test]
    #[ignore = "Child of the private AppContainer check"]
    fn ephemeral_child() -> io::Result<()> {
        let base = env::current_dir()?;
        let name = player_name(&base).ok_or_else(|| io::Error::other("Invalid fixture base"))?;
        let package = Package::ephemeral(&name)?;
        let sid = unsafe { sid_string(package.sid)? };
        assert_eq!(token_sid()?.as_ref(), Some(&sid));
        let home = base.join("Home");
        let local = local_data(&home)?;
        let mut report = File::create_new(local.join("known.txt"))?;
        writeln!(report, "token and private write verified")?;
        for (key, path) in [
            ("USERPROFILE", &home),
            ("LOCALAPPDATA", &local),
            ("APPDATA", &home.join("AppData/Roaming")),
            ("TMP", &local.join("Temp")),
            ("TEMP", &local.join("Temp")),
        ] {
            let actual = PathBuf::from(env::var_os(key).unwrap_or_default());
            let exact = same_file::is_same_file(&actual, path).unwrap_or(false);
            writeln!(report, "{key} private={exact}")?;
        }
        // Only a synthetic control file is tested. No store data is opened.
        let control = base
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("Control/fixture");
        let denied = |result: io::Result<File>| result.is_err_and(|e| e.raw_os_error() == Some(5));
        writeln!(
            report,
            "private control isolated={}",
            denied(File::open(&control)) && denied(File::options().write(true).open(&control))
        )?;
        for path in home.ancestors().collect::<Vec<_>>().into_iter().rev() {
            // Query only. Do not create missing ancestors or change an ACL.
            let attr = unsafe { GetFileAttributesW(wide(path).as_ptr()) };
            let attrs = if attr == INVALID_FILE_ATTRIBUTES {
                io::Error::last_os_error().raw_os_error().unwrap_or(-1)
            } else {
                0
            };
            let read = File::options()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .err()
                .and_then(|e| e.raw_os_error())
                .unwrap_or(0);
            writeln!(report, "{} attr={attrs} read={read}", path.display())?;
        }
        for (label, id, expected) in [
            ("local", FOLDERID_LocalAppData, local.clone()),
            ("low", FOLDERID_LocalAppDataLow, local.clone()),
            (
                "roaming",
                FOLDERID_RoamingAppData,
                home.join("AppData/Roaming"),
            ),
            ("documents", FOLDERID_Documents, home.join("Documents")),
        ] {
            let mut raw = null_mut();
            // No directory verification or creation by the shell.
            let hr = unsafe {
                SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut raw)
            };
            let actual =
                (hr >= 0 && !raw.is_null()).then(|| PathBuf::from(unsafe { from_wide(raw) }));
            unsafe { CoTaskMemFree(raw.cast()) };
            let matches = actual
                .as_ref()
                .is_some_and(|p| same_file::is_same_file(p, &expected).unwrap_or(false));
            writeln!(report, "{label} exact={matches} hr={hr:#x}")?;
            if matches {
                File::create_new(expected.join(format!("{label}.fixture")))?
                    .write_all(b"private")?;
            }
        }
        report.sync_all()
    }

    #[test]
    #[ignore = "Starts a disposable process beside the test binary without OS registration"]
    fn ephemeral_launch() -> io::Result<()> {
        launch(false)
    }

    #[test]
    #[ignore = "Registers and retires a unique temporary AppContainer to verify private writes"]
    fn temporary_registration() -> io::Result<()> {
        launch(true)
    }

    fn launch(register: bool) -> io::Result<()> {
        let id = format!(
            "{:016x}{:08x}",
            RandomState::new().hash_one(1u32),
            std::process::id()
        );
        let temp = profile::resolve(std::env::current_exe()?.parent().unwrap())?
            .join(format!("fixture-{}", profile::unique()?));
        let fixture = temp.join(format!("check-{id}"));
        let base = fixture.join("AC").join(&id);
        let name = player_name(&base).unwrap();
        let package = Package::ephemeral(&name)?;
        let sid = unsafe { sid_string(package.sid)? };
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let external = PathBuf::from(env::var_os("LOCALAPPDATA").unwrap())
            .join("Packages")
            .join(&name);
        unregistered(&external, &sid)?;
        let mut package = if register {
            let registered = Package::register(name.clone())?;
            let reopened = Package::existing(&name)?;
            assert_eq!(unsafe { sid_string(reopened.sid)? }, sid);
            assert!(same_file::is_same_file(
                &registered.folder,
                &reopened.folder
            )?);
            eprintln!(
                "Registered {name}, [Mappings, Storage]={:?}",
                registry(&sid)?
            );
            registered
        } else {
            package
        };
        let created = match fs::create_dir(&temp) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e),
        };
        assert_eq!(profile::resolve(&temp)?, temp);
        let readable = format!("(A;OICI;GRGX;;;{sid})");
        directory(&fixture, &owner, &readable)?;
        let result = (|| {
            directory(&fixture.join("Control"), &owner, "")?;
            fs::write(fixture.join("Control/fixture"), b"preserve")?;
            fs::create_dir(fixture.join("AC"))?;
            directory(&base, &owner, &readable)?;
            let home = base.join("Home");
            directory(&home, &owner, &format!("(A;OICI;0x1301bf;;;{sid})"))?;
            let local = local_data(&home)?;
            for path in ["Temp", "Documents", "AppData/LocalLow", "AppData/Roaming"] {
                fs::create_dir_all(home.join(path))?;
            }
            fs::create_dir_all(local.join("Temp"))?;
            let cwd = PathBuf::from(base.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
            let exe = cwd.join("fixture.exe");
            io::copy(
                &mut File::open(env::current_exe()?)?,
                &mut File::create_new(&exe)?,
            )?;
            let selector = module_path!().split_once("::").unwrap().1;
            let cmd =
                format!("fixture.exe --ignored --exact {selector}::ephemeral_child --nocapture");
            // The same local image and working directory must be usable by
            // the controller before diagnosing a native process startup error.
            let control = std::process::Command::new(&exe)
                .arg("--list")
                .current_dir(&cwd)
                .output()?;
            if !control.status.success()
                || !String::from_utf8_lossy(&control.stdout)
                    .contains(&format!("{selector}::ephemeral_child: test"))
            {
                return Err(io::Error::other("Cannot run the inert control image"));
            }
            eprintln!(
                "Image and working directory verified. Package folder API: {:?}",
                package_home(&sid)
            );
            let vars = environment(&home, &[])?;
            let child = create_child(&exe, &cmd, &cwd, &package, &vars, false)?;
            let handle = child.as_raw_handle();
            observe_identity(handle, &exe, &sid)?;
            let mut code = 0;
            unsafe {
                if WaitForSingleObject(handle, 15000) != WAIT_OBJECT_0 {
                    return Err(io::Error::other("Inert process did not finish"));
                }
                check(GetExitCodeProcess(handle, &mut code))?;
            }
            eprintln!("child={code:#x} [Mappings, Storage]={:?}", registry(&sid)?);
            let report = fs::read_to_string(local.join("known.txt"))?;
            eprintln!("{report}");
            if register {
                assert!(!package.folder.join("AC/known.txt").try_exists()?);
                let mut pending = vec![package.folder.clone()];
                while let Some(dir) = pending.pop() {
                    for entry in fs::read_dir(dir)? {
                        let path = entry?.path();
                        if checked(&path)?.is_dir() {
                            pending.push(path);
                        } else {
                            eprintln!(
                                "System package file: {:?}",
                                path.strip_prefix(&package.folder)
                            );
                        }
                    }
                }
            }
            assert_eq!(fs::read(fixture.join("Control/fixture"))?, b"preserve");
            if code != 0 {
                return Err(io::Error::other("Unexpected private process result"));
            }
            Ok(report)
        })();
        package.retire()?;
        unregistered(&external, &sid)?;
        eprintln!("No Windows package directory or registry entry for {name}");
        validate_tree(&fixture, true)?;
        reject_saves(&fixture)?;
        assert_eq!(profile::resolve(&fixture)?, fixture);
        assert_eq!(fixture.parent(), Some(temp.as_path()));
        fs::remove_dir_all(&fixture)?;
        if created && fs::read_dir(&temp)?.next().is_none() {
            fs::remove_dir(temp)?;
        }
        let report = result?;
        assert_eq!(report.matches("private=true").count(), 5, "{report}");
        assert!(report.contains("private control isolated=true"), "{report}");
        assert_eq!(report.matches("exact=true").count(), 4, "{report}");
        Ok(())
    }
}
