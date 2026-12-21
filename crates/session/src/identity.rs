//! Process and profile identities used by both ends of a session.
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HANDLE, LocalFree},
    Security::{
        Authorization::ConvertSidToStringSidW,
        Isolation::DeriveAppContainerSidFromAppContainerName, *,
    },
    System::Threading::*,
};
#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "Win32 validates an opaque process handle. The pointer value is never dereferenced."
)]
pub fn creation_time(handle: HANDLE) -> io::Result<u64> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}
pub fn current_sid() -> io::Result<Option<String>> {
    // GetCurrentProcessToken is an inline function in processthreadsapi.h.
    // A service checking a path under impersonation must not ask the client
    // to open the service's primary token. This query-only handle is borrowed.
    const PROCESS_TOKEN: HANDLE = -4isize as HANDLE;
    let mut value = 0u32;
    let mut bytes = 0;
    // The pseudo-handle lives for the current process. The query writes a DWORD.
    unsafe {
        check(GetTokenInformation(
            PROCESS_TOKEN,
            TokenIsAppContainer,
            (&raw mut value).cast(),
            size_of_val(&value) as u32,
            &mut bytes,
        ))?;
        if value == 0 {
            Ok(None)
        } else {
            identity(GetCurrentProcess(), true).map(Some)
        }
    }
}
// SAFETY: ptr points to the beginning of a live NUL-terminated OS allocation.
unsafe fn from_wide(ptr: *const u16) -> OsString {
    let mut n = 0;
    unsafe {
        while *ptr.add(n) != 0 {
            n += 1
        }
        OsString::from_wide(std::slice::from_raw_parts(ptr, n))
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
/// # Safety
/// Pass a live SID from token information or a retained package identity.
pub unsafe fn sid_string(sid: PSID) -> io::Result<String> {
    if sid.is_null() {
        return Err(io::Error::other("Missing AppContainer token"));
    }
    let mut buffer = null_mut();
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut buffer))?;
        let value = from_wide(buffer);
        LocalFree(buffer.cast());
        value
            .into_string()
            .map_err(|_| io::Error::other("Invalid SID text"))
    }
}

#[expect(
    clippy::not_unsafe_ptr_arg_deref,
    reason = "Win32 validates an opaque process handle. The pointer value is never dereferenced."
)]
pub fn identity(
    process: windows_sys::Win32::Foundation::HANDLE,
    container: bool,
) -> io::Result<String> {
    let mut token = null_mut();
    // Token information owns all
    // embedded pointers until the word-aligned buffer is dropped.
    unsafe {
        check(OpenProcessToken(process, TOKEN_QUERY, &mut token))?;
        let token = OwnedHandle::from_raw_handle(token);
        let class = if container {
            TokenAppContainerSid
        } else {
            TokenUser
        };
        let mut bytes = 0;
        GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut words = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        let ptr = words.as_mut_ptr();
        check(GetTokenInformation(
            token.as_raw_handle(),
            class,
            ptr.cast(),
            bytes,
            &mut bytes,
        ))?;
        if container {
            sid_string((*ptr.cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer)
        } else {
            sid_string((*ptr.cast::<TOKEN_USER>()).User.Sid)
        }
    }
}
pub fn player_name(base: &Path) -> Option<String> {
    let id = base.file_name()?.to_str()?;
    if base.parent()?.file_name()? != "AC"
        || id.len() != 24
        || !id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return None;
    }
    Some(format!("gatekit.player.{id}"))
}
pub fn controller_parent(target: &Path, parent: &Path) -> io::Result<bool> {
    // An inner AC/<id> inside a mod must not shorten the validated path.
    let Some((base, name)) = target
        .ancestors()
        .filter_map(|base| player_name(base).map(|name| (base, name)))
        .last()
    else {
        return Ok(false);
    };
    if base == parent || !base.starts_with(parent) {
        return Ok(false);
    }
    let Some(token) = current_sid()? else {
        return Ok(false);
    };
    let name: Vec<u16> = std::ffi::OsStr::new(&name)
        .encode_wide()
        .chain([0])
        .collect();
    let mut sid = null_mut();
    // The derived SID belongs to this call even when text conversion fails.
    unsafe {
        let result = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
        if result != 0 || sid.is_null() {
            return Err(io::Error::other(format!(
                "Cannot derive AppContainer SID ({result:#x})"
            )));
        }
        let actual = sid_string(sid);
        FreeSid(sid);
        Ok(actual? == token)
    }
}
