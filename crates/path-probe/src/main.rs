//! Read-only Windows path probe. Run in a fresh process with the intended environment.
use std::{env, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

#[repr(C)]
struct Guid {
    a: u32,
    b: u16,
    c: u16,
    d: [u8; 8],
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn SHGetKnownFolderPath(id: &Guid, flags: u32, token: usize, path: *mut *mut u16) -> i32;
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(memory: *mut u16);
}
fn folder(id: Guid) -> Result<PathBuf, String> {
    let mut path = std::ptr::null_mut();
    // DONT_VERIFY requests the resolved path without creating or testing the folder.
    let result = unsafe { SHGetKnownFolderPath(&id, 0x4000, 0, &mut path) };
    if result < 0 {
        return Err(format!("HRESULT {result:08x}"));
    }
    // The shell returns an allocated NUL-terminated UTF-16 string upon success.
    unsafe {
        let mut len = 0;
        while *path.add(len) != 0 {
            len += 1;
        }
        let value = OsString::from_wide(std::slice::from_raw_parts(path, len));
        CoTaskMemFree(path);
        Ok(value.into())
    }
}
fn main() -> Result<(), String> {
    let root = PathBuf::from(env::args_os().nth(1).ok_or("Expected private root")?);
    let mut ok = true;
    for (name, id) in [
        (
            "Local",
            Guid {
                a: 0xf1b32785,
                b: 0x6fba,
                c: 0x4fcf,
                d: [0x9d, 0x55, 0x7b, 0x8e, 0x7f, 0x15, 0x70, 0x91],
            },
        ),
        (
            "Roaming",
            Guid {
                a: 0x3eb685db,
                b: 0x65f9,
                c: 0x4cf6,
                d: [0xa0, 0x3a, 0xe3, 0xef, 0x65, 0x72, 0x9f, 0x3d],
            },
        ),
        (
            "Documents",
            Guid {
                a: 0xfdd39ad0,
                b: 0x238f,
                c: 0x46af,
                d: [0xad, 0xb4, 0x6c, 0x85, 0x48, 0x03, 0x69, 0xc7],
            },
        ),
    ] {
        let path = folder(id)?;
        println!("{name} = {}", path.display());
        ok &= path.starts_with(&root);
    }
    println!("Temp = {}", env::temp_dir().display());
    if ok && env::temp_dir().starts_with(root) {
        Ok(())
    } else {
        Err("Resolved outside profile".into())
    }
}
