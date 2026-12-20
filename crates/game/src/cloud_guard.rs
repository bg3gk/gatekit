use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    process::Command,
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::Diagnostics::ToolHelp::*,
};

/// Only the private renderer loses an inherited store launch request.
/// A child can still discover a running client, so this is not confinement.
pub(crate) fn private_environment(cmd: &mut Command) {
    for name in [
        "SteamAppId",
        "SteamGameId",
        "SteamOverlayGameId",
        "SteamAppUser",
    ] {
        cmd.env_remove(name);
    }
}

/// Test the private build's possible store channels independently. An
/// AppData redirect changes neither the Cloud API namespace nor the store's
/// pending queue. Keep unqualified connections closed. This snapshot does
/// not establish safety if a client starts after admission.
pub fn check(root: &Path) -> io::Result<()> {
    let base = crate::installation::Base::read(&root.join("Game"))?;
    let steam = base.bin.contains_key("steam_api64.dll");
    let galaxy = base.bin.contains_key("Galaxy64.dll");
    check_stores(steam, galaxy, |image| {
        Ok(running_client(&[image])?.is_some())
    })
}

fn check_stores(
    steam: bool,
    galaxy: bool,
    mut running: impl FnMut(&str) -> io::Result<bool>,
) -> io::Result<()> {
    // An unrecognized local build has no qualified store exclusion.
    if (steam || !galaxy) && running("steam.exe")? {
        return Err(io::Error::other(
            "Private saves could sync to this Steam account. Per-session Steam Cloud isolation is unverified. The selected profile was not launched.",
        ));
    }
    if (galaxy || !steam) && running("GalaxyClient.exe")? {
        return Err(io::Error::other(
            "Private saves could sync to this GOG account. Per-session Galaxy Cloud isolation is unverified. The selected profile was not launched.",
        ));
    }
    Ok(())
}

pub(crate) fn running_client(images: &[&str]) -> io::Result<Option<String>> {
    find_process(|entry| {
        let end = entry
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(entry.szExeFile.len());
        let image = String::from_utf16_lossy(&entry.szExeFile[..end]);
        images
            .iter()
            .any(|name| image.eq_ignore_ascii_case(name))
            .then_some(image)
    })
}

pub fn current_parent() -> io::Result<u32> {
    let pid = std::process::id();
    find_process(|entry| (entry.th32ProcessID == pid).then_some(entry.th32ParentProcessID))?
        .ok_or_else(|| io::Error::other("Could not identify launcher parent"))
}

pub(crate) fn game_count() -> io::Result<u32> {
    let mut count = 0;
    find_process::<()>(|entry| {
        let end = entry
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        if name.eq_ignore_ascii_case("bg3.exe") || name.eq_ignore_ascii_case("bg3_dx11.exe") {
            count += 1;
        }
        None
    })?;
    Ok(count)
}

fn find_process<T>(mut select: impl FnMut(&PROCESSENTRY32W) -> Option<T>) -> io::Result<Option<T>> {
    // A process snapshot needs no target process handle or elevation. After
    // success we own the snapshot until the enumeration has finished.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // The initialized Win32 record is writable and its size matches the API.
    if unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } == 0 {
        return Err(io::Error::last_os_error());
    }
    loop {
        if let Some(value) = select(&entry) {
            return Ok(Some(value));
        }
        if unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn snapshot_distinguishes_running_image_from_absent_image() -> io::Result<()> {
        let executable = env::current_exe()?;
        let name = executable.file_name().unwrap().to_str().unwrap();
        assert!(running_client(&[&name.to_ascii_uppercase()])?.is_some());
        assert!(running_client(&["gatekit-offline-fixture-absent.exe"])?.is_none());
        Ok(())
    }

    #[test]
    fn checks_only_relevant_store_channels_and_propagates_unknowns() {
        let steam = |image: &str| Ok(image == "steam.exe");
        let galaxy = |image: &str| Ok(image == "GalaxyClient.exe");
        assert!(check_stores(true, false, steam).is_err());
        assert!(check_stores(true, false, galaxy).is_ok());
        assert!(check_stores(false, true, steam).is_ok());
        assert!(check_stores(false, true, galaxy).is_err());
        assert!(check_stores(false, false, steam).is_err());
        assert!(check_stores(true, true, galaxy).is_err());
        assert!(check_stores(true, true, |_| Err(io::Error::other("No snapshot"))).is_err());
    }
}

#[cfg(test)]
mod model;
