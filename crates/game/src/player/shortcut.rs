//! Shell Link serialization stays in memory until a new private file is reserved.
use super::*;
use std::io::Write;
use windows::{
    Win32::{
        System::Com::*,
        UI::Shell::{
            FOLDERID_Desktop, IShellLinkW, KNOWN_FOLDER_FLAG, SHCreateMemStream,
            SHGetKnownFolderPath, ShellLink,
        },
    },
    core::{HSTRING, Interface},
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

fn encode(exe: &Path, profile: Option<(&std::ffi::OsStr, &Path)>) -> io::Result<Vec<u8>> {
    let exe = crate::profile_shot::drive_path(exe)?;
    let mut args = Vec::new();
    let icon = if let Some((selector, root)) = profile {
        args.extend("--profile ".encode_utf16());
        crate::inactive::argument(selector, &mut args);
        args.extend(" run".encode_utf16());
        crate::profile_shot::drive_path(root)?.join("GateKit/profile.ico")
    } else {
        exe.clone()
    };
    if args.len() >= 32767 {
        return Err(fail("Profile path is too long for a shortcut"));
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let _com = Apartment;
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(io::Error::other)?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))
            .map_err(io::Error::other)?;
        if icon.is_file() {
            link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)
                .map_err(io::Error::other)?;
        }
        link.SetWorkingDirectory(&HSTRING::from(
            exe.parent()
                .ok_or_else(|| fail("No launcher folder"))?
                .as_os_str(),
        ))
        .map_err(io::Error::other)?;
        link.SetArguments(&HSTRING::from_wide(&args))
            .map_err(io::Error::other)?;
        let stream =
            SHCreateMemStream(None).ok_or_else(|| fail("Cannot create shortcut stream"))?;
        link.cast::<IPersistStream>()
            .map_err(io::Error::other)?
            .Save(&stream, true)
            .map_err(io::Error::other)?;
        let mut len = 0;
        stream
            .Seek(0, STREAM_SEEK_CUR, Some(&mut len))
            .map_err(io::Error::other)?;
        if !(1..=1024 * 1024).contains(&len) {
            return Err(fail("Invalid shortcut length"));
        }
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(io::Error::other)?;
        let mut bytes = vec![0; len as usize];
        let mut read = 0;
        stream
            .Read(bytes.as_mut_ptr().cast(), len as u32, Some(&mut read))
            .ok()
            .map_err(io::Error::other)?;
        if read as u64 != len {
            return Err(fail("Incomplete shell link"));
        }
        let check: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(io::Error::other)?;
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(io::Error::other)?;
        check
            .cast::<IPersistStream>()
            .map_err(io::Error::other)?
            .Load(&stream)
            .map_err(io::Error::other)?;
        let mut restored = vec![0u16; 32768];
        check
            .GetArguments(&mut restored)
            .map_err(io::Error::other)?;
        if restored.split(|c| *c == 0).next() != Some(args.as_slice()) {
            return Err(fail("Truncated shortcut arguments"));
        }
        #[cfg(test)]
        if profile.is_none() {
            use std::os::windows::ffi::OsStringExt;
            let mut index = -1;
            check
                .GetIconLocation(&mut restored, &mut index)
                .map_err(io::Error::other)?;
            let path = std::ffi::OsString::from_wide(restored.split(|c| *c == 0).next().unwrap());
            assert_eq!(Path::new(&path), exe);
            assert_eq!(index, 0);
        }
        Ok(bytes)
    }
}

pub fn shortcut(
    profile: &str,
    game: &Path,
    prepare_icon: impl FnOnce(&Path) -> io::Result<String>,
) -> io::Result<PathBuf> {
    let library = Library::open(profile, game)?;
    let exe = env::current_exe()?.with_file_name("gatekit.exe");
    let _pin = crate::profile_shot::pin(&exe, false)?;
    let id = prepare_icon(&library.root)?;
    let bytes = encode(&exe, Some((std::ffi::OsStr::new(&id), &library.root)))?;
    let path = library.root.join("Play BG3.lnk");
    crate::packages::write_new(&path, |f| f.write_all(&bytes))?;
    Ok(path)
}

/// Only an explicit Manager action targets the user's desktop. Profile links
/// stay inside their own workspace and start the console worker.
pub fn manager_shortcut() -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let exe = env::current_exe()?;
    let bytes = encode(&exe, None)?;
    let desktop = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG::default(), None)
            .map_err(io::Error::other)?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(p.as_wide()));
        CoTaskMemFree(Some(p.as_ptr().cast()));
        path
    };
    let path = desktop.join("GateKit Manager.lnk");
    crate::packages::write_new(&path, |f| f.write_all(&bytes))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_link_round_trips_a_unicode_profile() -> io::Result<()> {
        let exe = env::current_exe()?;
        let bytes = encode(
            &exe,
            Some((std::ffi::OsStr::new("Тест игры Ω"), exe.parent().unwrap())),
        )?;
        assert_eq!(&bytes[..4], &76_u32.to_le_bytes());
        Ok(())
    }
    #[test]
    fn manager_link_uses_the_executable_icon_and_no_arguments() -> io::Result<()> {
        assert_eq!(
            &encode(&env::current_exe()?, None)?[..4],
            &76_u32.to_le_bytes()
        );
        Ok(())
    }
}
