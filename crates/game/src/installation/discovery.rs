use crate::{fail, profile};
use std::{
    env,
    ffi::OsString,
    fs, io,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::System::Registry::*;

fn registry(key: HKEY, path: &str, value: &str, flags: u32) -> Option<PathBuf> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut buf = [0u16; 32768];
    let mut bytes = size_of_val(&buf) as u32;
    // Both terminated UTF-16 strings and the output buffer outlive the synchronous query.
    let status = unsafe {
        RegGetValueW(
            key,
            wide(path).as_ptr(),
            wide(value).as_ptr(),
            flags | RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (status == 0 && bytes > 2).then(|| OsString::from_wide(&buf[..bytes as usize / 2 - 1]).into())
}

fn libraries(vdf: &str) -> impl Iterator<Item = PathBuf> + '_ {
    vdf.lines()
        .filter_map(|line| {
            let value = line
                .trim()
                .strip_prefix("\"path\"")?
                .trim()
                .strip_prefix('"')?
                .strip_suffix('"')?;
            Some(PathBuf::from(value.replace("\\\\", "\\")))
        })
        .filter(|path| path.is_absolute())
}

fn is_game(root: &Path) -> bool {
    root.join("bin/bg3.exe").is_file()
        && root.join("bin/bg3_dx11.exe").is_file()
        && root.join("Data/Game.pak").is_file()
}

/// Explicit paths take precedence. Avoid silently selecting a store when both are installed.
pub fn discover() -> io::Result<PathBuf> {
    if let Some(path) = env::var_os("BG3_INSTALL") {
        return profile::resolve(Path::new(&path));
    }
    let mut candidates = Vec::new();
    for steam in [
        registry(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath", 0),
        registry(
            HKEY_LOCAL_MACHINE,
            r"Software\Valve\Steam",
            "InstallPath",
            RRF_SUBKEY_WOW6432KEY,
        ),
        env::var_os("ProgramFiles(x86)").map(|p| PathBuf::from(p).join("Steam")),
    ]
    .into_iter()
    .flatten()
    {
        let vdf =
            fs::read_to_string(steam.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
        candidates.extend(
            std::iter::once(steam)
                .chain(libraries(&vdf))
                .map(|root| root.join("steamapps/common/Baldurs Gate 3")),
        );
    }
    for view in [RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY] {
        candidates.extend(registry(
            HKEY_LOCAL_MACHINE,
            r"Software\GOG.com\Games\1456460669",
            "path",
            view,
        ));
    }
    candidates.extend(
        env::var_os("ProgramFiles(x86)")
            .map(|path| PathBuf::from(path).join("GOG Galaxy/Games/Baldurs Gate 3")),
    );
    candidates.push(PathBuf::from(r"C:\GOG Games\Baldurs Gate 3"));
    let mut found = Vec::new();
    for path in candidates.iter().filter(|p| p.is_absolute() && is_game(p)) {
        let Ok(path) = profile::resolve(path) else {
            continue;
        };
        if !found.contains(&path) {
            found.push(path);
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(fail(
            "No BG3 installation found. Set BG3_INSTALL or specify the game directory.",
        )),
        _ => Err(fail(&format!(
            "Multiple BG3 installations found: {found:?}. Set BG3_INSTALL or specify the game directory."
        ))),
    }
}

#[test]
fn steam_libraries_decode_paths() {
    let text = "\"label\" \"test\"\n \"path\"  \"E:\\\\Other Steam\"\n\"path\" \"relative\"";
    assert_eq!(
        libraries(text).collect::<Vec<_>>(),
        [PathBuf::from(r"E:\Other Steam")]
    );
}
