//! Route exact PAK names in the selected media and player Mods directories.
mod native;
use super::Base;
use crate::fail;
use std::{
    io,
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, GENERIC_READ, GetLastError, HANDLE, SetLastError,
    },
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{
        CreateFileA, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_DELETE_ON_CLOSE,
        FILE_FLAG_OPEN_REPARSE_POINT, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
    },
    System::{
        LibraryLoader::GetModuleHandleW,
        Memory::{PAGE_READWRITE, VirtualProtect},
    },
};

struct Archive {
    name: Vec<u16>,
    source: Vec<u16>,
    projected: bool,
}

struct Index(Vec<Archive>);

fn normalized(c: u16) -> u16 {
    match u8::try_from(c) {
        Ok(b'/') => u16::from(b'\\'),
        Ok(byte) => u16::from(byte.to_ascii_lowercase()),
        Err(_) => c,
    }
}

impl Index {
    fn new(media: &Path, base: &Base) -> Self {
        let mut paths = Vec::with_capacity(base.archives.len());
        for name in base.archives.keys() {
            let key = media
                .join(name)
                .as_os_str()
                .encode_wide()
                .map(normalized)
                .collect();
            let stock = base.source.join("Data").join(name);
            let value = stock.as_os_str().encode_wide().chain([0]).collect();
            paths.push(Archive {
                name: key,
                source: value,
                projected: false,
            });
        }
        paths.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Self(paths)
    }

    fn lookup(&self, path: &[u16]) -> Option<&[u16]> {
        Some(&self.archive(path)?.source)
    }

    fn archive(&self, path: &[u16]) -> Option<&Archive> {
        if path.len() < 4
            || !path[path.len() - 4..]
                .iter()
                .copied()
                .map(normalized)
                .eq(".pak".encode_utf16())
        {
            return None;
        }
        let path = path.strip_prefix(&[92, 92, 63, 92]).unwrap_or(path);
        let key = path.iter().copied().map(normalized);
        let pos = self
            .0
            .binary_search_by(|a| a.name.iter().copied().cmp(key.clone()))
            .ok()?;
        Some(&self.0[pos])
    }
}

static INDEX: OnceLock<Index> = OnceLock::new();

// BG3 walks from the volume root when creating each new save. The private
// process can traverse the controller's directories but cannot inspect them.
// Expose just their existence. No enumeration, open or write is rerouted.
struct Parents(Vec<Vec<u16>>);
static PARENTS: OnceLock<Parents> = OnceLock::new();

impl Parents {
    fn pinned(game: &Path) -> io::Result<Self> {
        let mut paths = Vec::new();
        for parent in game.ancestors() {
            if crate::controller_parent(game, parent)? {
                paths.push(
                    crate::drive_path(parent)?
                        .as_os_str()
                        .encode_wide()
                        .map(normalized)
                        .collect(),
                );
            }
        }
        Ok(Self(paths))
    }

    fn contains(&self, path: &[u16]) -> bool {
        let path = path.strip_prefix(&[92, 92, 63, 92]).unwrap_or(path);
        let path = if path.len() > 3 && path.last().is_some_and(|v| normalized(*v) == 92) {
            &path[..path.len() - 1]
        } else {
            path
        };
        self.0.iter().any(|p| {
            p.len() == path.len() && p.iter().copied().eq(path.iter().copied().map(normalized))
        })
    }
}

unsafe extern "system" fn profile_attributes(name: *const u16) -> u32 {
    let result = unsafe { GetFileAttributesW(name) };
    if result == INVALID_FILE_ATTRIBUTES && !name.is_null() {
        let error = unsafe { GetLastError() };
        if error == ERROR_ACCESS_DENIED
            || error == ERROR_FILE_NOT_FOUND && native::NATIVE.get().is_some()
        {
            // The same Win32 string was just read by GetFileAttributesW.
            let mut n = 0;
            while unsafe { *name.add(n) } != 0 {
                n += 1;
            }
            let path = unsafe { std::slice::from_raw_parts(name, n) };
            if error == ERROR_ACCESS_DENIED
                && PARENTS.get().is_some_and(|parents| parents.contains(path))
            {
                return FILE_ATTRIBUTE_DIRECTORY;
            }
            if error == ERROR_FILE_NOT_FOUND
                && let Some(item) = INDEX.get().and_then(|index| index.archive(path))
                && item.projected
            {
                return unsafe { GetFileAttributesW(item.source.as_ptr()) };
            }
        }
        unsafe { SetLastError(error) };
    }
    result
}

fn read_only(access: u32, disposition: u32, flags: u32) -> bool {
    disposition == OPEN_EXISTING
        && access & !GENERIC_READ == 0
        && flags & (FILE_FLAG_DELETE_ON_CLOSE | FILE_FLAG_OPEN_REPARSE_POINT) == 0
}

unsafe extern "system" fn open_archive(
    name: *const u16,
    access: u32,
    share: u32,
    security: *const SECURITY_ATTRIBUTES,
    disposition: u32,
    flags: u32,
    template: HANDLE,
) -> HANDLE {
    let mut target = name;
    if !name.is_null()
        && read_only(access, disposition, flags)
        && let Some(index) = INDEX.get()
    {
        // The renderer supplies a NUL-terminated Win32 string valid for
        // this call. Mapped names remain immutable for the process lifetime.
        let mut n = 0;
        while unsafe { *name.add(n) } != 0 {
            n += 1;
        }
        if let Some(path) = index.lookup(unsafe { std::slice::from_raw_parts(name, n) }) {
            target = path.as_ptr();
        }
    }
    unsafe {
        CreateFileW(
            target,
            access,
            share,
            security,
            disposition,
            flags,
            template,
        )
    }
}

// BG3 sets an offset into the PAK and passes the UTF-8 archive name to
// BinkOpen. Bink opens that name independently through its narrow import.
// Only exact archive names share the wide route. Loose videos stay private.
unsafe extern "system" fn open_video(
    name: *const u8,
    access: u32,
    share: u32,
    security: *const SECURITY_ATTRIBUTES,
    disposition: u32,
    flags: u32,
    template: HANDLE,
) -> HANDLE {
    if !name.is_null()
        && read_only(access, disposition, flags)
        && let Some(index) = INDEX.get()
        && let Ok(path) = unsafe { std::ffi::CStr::from_ptr(name.cast()) }.to_str()
        && let Some(source) = index.lookup(&path.encode_utf16().collect::<Vec<_>>())
    {
        return unsafe {
            CreateFileW(
                source.as_ptr(),
                access,
                share,
                security,
                disposition,
                flags,
                template,
            )
        };
    }
    unsafe { CreateFileA(name, access, share, security, disposition, flags, template) }
}

/// Install the renderer's read-only PAK resolver before any packages run.
///
/// # Safety
/// Call only inside the supported SDL entry point with the unmodified
/// result of Plan::read for this process. The launcher pins the image.
pub unsafe fn bind_archives(plan: &crate::Plan, media: &Path) -> io::Result<()> {
    let game = plan
        .exe
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| fail("Missing game view"))?;
    let base = Base::read(game)?;
    if !base.shared_media
        || base.build != plan.runtime_build()
        || crate::drive_path(&game.join("Data"))? != media
    {
        return Err(fail("Unexpected Player PAK index"));
    }
    // The launcher holds the original files, but the renderer may have a
    // narrower Windows token. Report a denied archive before loading a world.
    for name in base.archives.keys() {
        std::fs::File::open(base.source.join("Data").join(name))
            .map_err(|e| io::Error::new(e.kind(), format!("Cannot read installed {name}. {e}")))?;
    }
    PARENTS
        .set(Parents::pinned(game)?)
        .map_err(|_| fail("Duplicate BG3 directory view"))?;
    let mut index = Index::new(media, &base);
    let requires_codec = native::Native::prepare(plan, &mut index.0)?;
    index.0.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    INDEX
        .set(index)
        .map_err(|_| fail("Duplicate BG3 archive reader"))?;
    let mut routes = vec![
        (
            "GetFileAttributesW",
            GetFileAttributesW as *const () as usize,
            profile_attributes as *const () as usize,
        ),
        (
            "CreateFileW",
            CreateFileW as *const () as usize,
            open_archive as *const () as usize,
        ),
    ];
    if native::NATIVE.get().is_some() {
        routes.extend(native::routes());
    }
    unsafe {
        bind_reads(&plan.exe, GetModuleHandleW(ptr::null()), &routes)?;
    }
    let stock = &base.bin["bink2w64.dll"];
    for name in ["bink2w64.dll", "bink2w64_original.dll"] {
        let codec = game.join("bin").join(name);
        if !codec.try_exists()? {
            continue;
        }
        let _pin = crate::pin(&codec, false)?;
        if crate::digest(&codec)? != *stock {
            continue;
        }
        let absolute = crate::drive_path(&codec)?;
        let wide: Vec<_> = absolute.as_os_str().encode_wide().chain([0]).collect();
        let module = unsafe { GetModuleHandleW(wide.as_ptr()) };
        if !module.is_null() {
            return unsafe {
                bind_reads(
                    &codec,
                    module,
                    &[(
                        "CreateFileA",
                        CreateFileA as *const () as usize,
                        open_video as *const () as usize,
                    )],
                )
            };
        }
    }
    // A third-party loader may supply its own codec after startup.
    if requires_codec {
        return Err(fail(
            "Projected video requires the verified Bink archive reader",
        ));
    }
    Ok(())
}

unsafe fn bind_reads(
    path: &Path,
    module: *mut std::ffi::c_void,
    routes: &[(&str, usize, usize)],
) -> io::Result<()> {
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut image = gatekit_binary::pe::PeFile::open(path).map_err(io::Error::other)?;
    let imports = image.imports().map_err(io::Error::other)?;
    let slot = |name: &str| -> io::Result<usize> {
        let n = imports
            .iter()
            .find(|i| i.dll.eq_ignore_ascii_case("kernel32.dll") && i.name.as_deref() == Some(name))
            .ok_or_else(|| fail("Missing BG3 file import"))?
            .iat_rva as usize;
        if !n.is_multiple_of(size_of::<usize>())
            || n < image.info.headers_size as usize
            || n + size_of::<usize>() > image.info.image_size as usize
        {
            return Err(fail("Invalid BG3 file import"));
        }
        Ok(n)
    };
    for &(name, original, replacement) in routes {
        let offset = slot(name)?;
        let entry = unsafe { module.cast::<u8>().add(offset).cast::<AtomicUsize>() };
        let mut old = 0;
        let address = entry.cast();
        let size = size_of::<usize>();
        if unsafe { VirtualProtect(address, size, PAGE_READWRITE, &mut old) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Only borrow the aligned import as an atomic while it is writable.
        let result = unsafe { &*entry }.compare_exchange(
            original,
            replacement,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        let mut ignored = 0;
        if unsafe { VirtualProtect(address, size, old, &mut ignored) } == 0 {
            return Err(io::Error::last_os_error());
        }
        result
            .map(|_| ())
            .map_err(|_| fail("Another extension owns a BG3 file import"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::{Foundation::GENERIC_WRITE, Storage::FileSystem::CREATE_ALWAYS};

    #[test]
    fn only_exact_pinned_directories_are_visible() {
        let parents = Parents(vec![
            r"E:\Profiles\Ω".encode_utf16().map(normalized).collect(),
        ]);
        let matches = |path: &str| parents.contains(&path.encode_utf16().collect::<Vec<_>>());
        assert!(matches(r"\\?\E:\Profiles\Ω"));
        assert!(matches("e:/profiles/Ω/"));
        for path in [
            r"E:\Profiles",
            r"E:\Profiles\Ω2",
            r"E:\Profiles\Ω\..",
            r"E:\Profiles\Ω\child",
            r"D:\Profiles\Ω",
        ] {
            assert!(!matches(path));
        }
    }

    #[test]
    fn only_existing_read_requests_can_use_stock_files() {
        assert!(read_only(GENERIC_READ, OPEN_EXISTING, 0));
        assert!(!read_only(GENERIC_READ | GENERIC_WRITE, OPEN_EXISTING, 0));
        assert!(!read_only(GENERIC_READ, CREATE_ALWAYS, 0));
        for access in [0, GENERIC_READ] {
            assert!(!read_only(access, OPEN_EXISTING, FILE_FLAG_DELETE_ON_CLOSE));
            assert!(!read_only(
                access,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT
            ));
        }
    }

    #[test]
    fn only_exact_paths_in_the_selected_index_are_resolved() {
        let base = Base {
            source: r"\\?\C:\Games\BG3".into(),
            archives: ["Game.pak", "Assets.pak", "Localization/English.pak"]
                .into_iter()
                .map(|name| (name.to_owned(), (10, 20)))
                .collect(),
            bin: Default::default(),
            build: Some(crate::BUILD),
            store: "steam".into(),
            shared_media: true,
        };
        let index = Index::new(Path::new(r"D:\Test Ω\Game\Data"), &base);
        let lookup = |path: &str| index.lookup(&path.encode_utf16().collect::<Vec<_>>());
        let original: Vec<_> = r"\\?\C:\Games\BG3\Data\Game.pak"
            .encode_utf16()
            .chain([0])
            .collect();
        assert_eq!(
            lookup("d:/Test Ω/GAME/DATA/game.PAK"),
            Some(original.as_slice())
        );
        assert!(lookup(r"\\?\D:\Test Ω\Game\Data\Localization\English.pak").is_some());
        for other in [
            r"D:\Test Ω\Game\Data\Game.pak:stream",
            r"Game.pak",
            r"D:\Test Ω\Game\Data\Unlisted.pak",
            r"D:\Test Ω\Game\Data\Mods\Game.pak",
            r"D:\Test Ω\Game\Data\..\Data\Game.pak",
            r"D:\Test Ω\Game\Data2\Game.pak",
            r"E:\Test Ω\Game\Data\Game.pak",
            r"D:\Test Ω\Mods\Game.pak",
        ] {
            assert!(lookup(other).is_none(), "{other}");
        }
    }

    #[test]
    fn a_failed_index_never_confirms_even_an_empty_mod_selection() {
        let ready = crate::Ready {
            session: "test".into(),
            pid: 5,
            achievements_status: String::new(),
            loaded: vec![],
            sha256: vec![],
            errors: vec![],
            startup_error: Some("Archive index unavailable".into()),
            sdl_entry_unix_us: 1,
            first_poll_unix_us: 0,
        };
        assert_eq!(
            ready.verify(5, "test", &[]).unwrap_err().to_string(),
            "Archive index unavailable"
        );
    }
}
