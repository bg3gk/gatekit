//! Exact image pair required by both Story consumers.
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io,
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Foundation::HMODULE,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW},
};
pub(crate) const OSIRIS: &str = "340d688aca31cc399c4639529a3381f1a7e57e489d7501dbc337eff90a91e6fc";
#[derive(Clone, Copy)]
pub struct Image {
    pub name: &'static str,
    pub digest: &'static str,
    pub mappings: (u32, u32),
    pub event: (u32, u32),
    pub server: usize,
    pub running_table: usize,
    pub adapter: usize,
    pub query: usize,
    pub reset: (u32, u32, u32),
    /// Shared Noesis update call site and its original target.
    pub ui: (u32, usize),
}

// Each Story import has a slot and a verified call site in the main image.
const IMAGES: [Image; 2] = [
    Image {
        name: "bg3_dx11.exe",
        digest: "96c77045bd06acf4821a0e3c7a44938b51adba19b41d696289693878177c2791",
        mappings: (0x524b9c0, 0x3820d44),
        event: (0x524bad8, 0x382580b),
        server: 0x5ff13f0,
        running_table: 0x57e7878,
        adapter: 0x5fd51d0,
        query: 0x3824960,
        reset: (0x524b9d0, 0x2aaad1e, 0x2aa99ec),
        ui: (0x20c310f, 0x2109030),
    },
    Image {
        name: "bg3.exe",
        digest: "0df32923e017924500ffb0cf7434075fb0dbc9bec8d17c24e08147674e5990d8",
        mappings: (0x52629b8, 0x3820c74),
        event: (0x5262ad0, 0x382573b),
        server: 0x627ad40,
        running_table: 0x57fc468,
        adapter: 0x625e4d0,
        query: 0x3824890,
        reset: (0x52629c8, 0x2aaac2e, 0x2aa98fc),
        ui: (0x20c3fff, 0x2109f50),
    },
];

pub struct Session {
    pub image: Image,
    pub digest: [u8; 32],
    pub base: usize,
    pub osiris: usize,
    _story: File,
}

impl Session {
    pub fn resolve(digest: [u8; 32]) -> Option<Self> {
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let image = *IMAGES.iter().find(|image| image.digest == hex)?;
        let base = unsafe { GetModuleHandleW(ptr::null()) } as usize;
        let osiris = unsafe { GetModuleHandleW(windows_sys::w!("Osiris.dll")) };
        let path = std::env::current_exe().ok()?;
        if base == 0 || !path.file_name()?.to_str()?.eq_ignore_ascii_case(image.name) {
            return None;
        }
        let (file, _) = module(osiris, &path.with_file_name("Osiris.dll"), OSIRIS)?;
        Some(Self {
            image,
            digest,
            base,
            osiris: osiris as usize,
            _story: file,
        })
    }
}

fn open(path: &Path) -> Option<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0).then_some(file)
}

fn module(handle: HMODULE, path: &Path, expected: &str) -> Option<(File, [u8; 32])> {
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 32768];
    let len =
        unsafe { GetModuleFileNameW(handle, buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return None;
    }
    let loaded = PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len]));
    if loaded.canonicalize().ok()? != path.canonicalize().ok()? {
        return None;
    }
    let mut file = open(path)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).ok()?;
    let digest = hash.finalize();
    (format!("{digest:x}") == expected).then(|| (file, digest.into()))
}
