use super::{
    super::{INDEX, Index, open_archive, open_video, profile_attributes},
    *,
};
use crate::media::NativeArchive;
use gatekit_packages::projection::{self, Data, Member};
use std::{
    ffi::CString,
    fs,
    io::{Read, Seek, SeekFrom},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::Command,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE},
    Storage::FileSystem::{FILE_SHARE_READ, GetFileAttributesW, OPEN_EXISTING},
    System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
    },
};

const MEMBER: &str = "payload/video";
const VIDEO: &str = "Video/Fixture.bk2";
const BODY: &[u8] = b"direct-range-payload";

fn package(path: &Path) -> io::Result<()> {
    projection::write(
        File::create_new(path)?,
        &[Member {
            name: MEMBER,
            game_path: Some(VIDEO),
            data: Data::Bytes(BODY),
        }],
        0,
        0,
    )
}

fn ordinary(path: &Path) -> io::Result<()> {
    projection::standalone::write(
        &mut File::create_new(path)?,
        &[Member {
            name: MEMBER,
            game_path: Some(VIDEO),
            data: Data::Bytes(BODY),
        }],
    )?;
    projection::standalone::validate(path)
}

fn view(root: &Path) -> io::Result<NativeView> {
    Ok(NativeView {
        mods: root.into(),
        archives: vec![
            NativeArchive::new("test/a", &root.join("фильм.gkm"), "A.pak", true)?,
            NativeArchive::new("test/b", &root.join("two.gkm"), "B.pak", true)?,
        ],
    })
}

fn selected() -> [(String, String); 2] {
    ["test/a", "test/b"].map(|id| (id.into(), String::new()))
}

#[test]
fn isolated_archive_views() -> io::Result<()> {
    if let Some(directory) = std::env::var_os("GATEKIT_FIXTURE_MODS") {
        return bound_reader(Path::new(&directory));
    }
    let root = std::env::current_exe()?
        .with_file_name(format!("GateKit-Ω-{}", crate::publication::unique()?));
    fs::create_dir(&root)?;
    let movie = root.join("фильм.gkm");
    let other = root.join("two.gkm");
    package(&movie)?;
    package(&other)?;
    // The writer sets the video flag automatically. Simulate a malformed header.
    let mut damaged = fs::read(&other)?;
    assert_eq!(damaged[20] & 2, 2);
    damaged[20] &= !2;
    fs::write(&other, damaged)?;
    assert!(view(&root).is_err());
    fs::rename(&other, root.join("disabled.gkm"))?;
    let inner = root.join("content.pak");
    ordinary(&inner)?;
    projection::write(
        File::create_new(&other)?,
        &[Member {
            name: "content.pak",
            game_path: None,
            data: Data::File(&inner),
        }],
        0,
        0,
    )?;
    fs::remove_file(&inner)?;
    let prepared = view(&root)?;
    assert!(Native::from_view(&prepared, &selected()[..1], &mut vec![]).is_err());
    let rejected =
        |v: &NativeView| assert!(Native::from_view(v, &selected(), &mut vec![]).is_err());
    let mut duplicate = prepared.clone();
    duplicate.archives[1].alias = "a.PAK".into();
    rejected(&duplicate);
    duplicate.archives[1].alias = r"..\external.pak".into();
    rejected(&duplicate);
    let link = root.join("linked.gkm");
    fs::hard_link(&movie, &link)?;
    rejected(&prepared);
    fs::remove_file(link)?;
    fs::rename(&movie, root.join("prior.gkm"))?;
    package(&movie)?;
    rejected(&prepared);
    let collision = root.join("A.pak");
    fs::write(&collision, b"PAK")?;
    rejected(&view(&root)?);
    fs::remove_file(collision)?;
    // The bindings deliberately keep sources pinned for process lifetime.
    // Give each scenario its own process and release pins before cleanup.
    for mixed in [false, true] {
        if mixed {
            ordinary(&root.join("stock.pak"))?;
            ordinary(&root.join("second.pak"))?;
        }
        let result = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "media::reader::native::tests::isolated_archive_views",
                "--nocapture",
            ])
            .env("GATEKIT_FIXTURE_MODS", &root)
            .output()?;
        assert!(
            result.status.success()
                && String::from_utf8_lossy(&result.stdout).contains("reader verified"),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    for name in [
        "фильм.gkm",
        "two.gkm",
        "prior.gkm",
        "disabled.gkm",
        "stock.pak",
        "second.pak",
    ] {
        fs::remove_file(root.join(name))?;
    }
    fs::remove_dir(root)
}

fn enumerate(root: &Path, extended: bool) -> Vec<String> {
    let pattern = wide(&root.join("*.PAK"));
    let mut row = WIN32_FIND_DATAW::default();
    let mut names = vec![];
    // All calls own their search handle, terminated pattern and live output buffer.
    unsafe {
        let h = if extended {
            first_ex(
                pattern.as_ptr(),
                FindExInfoBasic,
                (&raw mut row).cast(),
                FindExSearchNameMatch,
                ptr::null(),
                0,
            )
        } else {
            first(pattern.as_ptr(), &mut row)
        };
        assert_ne!(h, INVALID_HANDLE_VALUE);
        loop {
            let n = row.cFileName.iter().position(|&c| c == 0).unwrap();
            let name = String::from_utf16(&row.cFileName[..n]).unwrap();
            if matches!(name.as_str(), "A.pak" | "B.pak") {
                assert_eq!(row.cAlternateFileName[0], 0);
                let source = if name == "A.pak" {
                    "фильм.gkm"
                } else {
                    "two.gkm"
                };
                assert_eq!(
                    row.nFileSizeLow as u64,
                    fs::metadata(root.join(source)).unwrap().len()
                );
            }
            names.push(name);
            if next(h, &mut row) == 0 {
                assert_eq!(GetLastError(), ERROR_NO_MORE_FILES);
                break;
            }
        }
        assert_ne!(done(h), 0);
    }
    names
}

fn bound_reader(root: &Path) -> io::Result<()> {
    let mut paths = vec![];
    let native = Native::from_view(&view(root)?, &selected(), &mut paths)?;
    assert!(NATIVE.set(native).is_ok());
    assert!(INDEX.set(Index(paths)).is_ok());
    let mixed = root.join("stock.pak").try_exists()?;
    let pattern = wide(&root.join("*.pak"));
    let mut row = WIN32_FIND_DATAW::default();
    let mut searches = vec![];
    // An abandoned search must not contaminate a reused Win32 handle.
    unsafe {
        for _ in &NATIVE.get().unwrap().cursors {
            let h = first(pattern.as_ptr(), &mut row);
            assert_ne!(h, INVALID_HANDLE_VALUE);
            searches.push(h);
        }
        assert_eq!(first(pattern.as_ptr(), &mut row), INVALID_HANDLE_VALUE);
        assert_eq!(GetLastError(), ERROR_TOO_MANY_OPEN_FILES);
        for h in searches {
            assert_ne!(done(h), 0);
        }
    }
    std::thread::scope(|scope| {
        for extended in [true, false] {
            scope.spawn(move || {
                for _ in 0..4 {
                    let mut names = enumerate(root, extended);
                    if mixed {
                        names[..2].sort();
                        assert_eq!(
                            names.drain(..2).collect::<Vec<_>>(),
                            ["second.pak", "stock.pak"]
                        );
                    }
                    assert_eq!(names, ["A.pak", "B.pak"]);
                }
            });
        }
    });
    let movie = root.join("фильм.gkm");
    let package = projection::Archive::open(&movie, 1 << 20)?;
    package.verify_projection(&[(MEMBER.into(), VIDEO.into())].into())?;
    let range = package.range(MEMBER, 0, BODY.len() as u64)?;
    let alias = root.join("a.PAK");
    let name = wide(&alias);
    let narrow = CString::new(alias.to_str().unwrap()).unwrap();
    let open = |name: *const u16, access| unsafe {
        open_archive(
            name,
            access,
            FILE_SHARE_READ,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    assert_eq!(open(name.as_ptr(), GENERIC_WRITE), INVALID_HANDLE_VALUE);
    assert_eq!(
        open(wide(&root.join("missing/A.pak")).as_ptr(), GENERIC_READ),
        INVALID_HANDLE_VALUE
    );
    assert!(!alias.try_exists()?);
    unsafe {
        assert_eq!(
            profile_attributes(name.as_ptr()),
            GetFileAttributesW(wide(&movie).as_ptr())
        );
    }
    let video = unsafe {
        open_video(
            narrow.as_ptr().cast(),
            GENERIC_READ,
            FILE_SHARE_READ,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    for h in [open(name.as_ptr(), GENERIC_READ), video] {
        assert_ne!(h, INVALID_HANDLE_VALUE);
        let mut file = unsafe { File::from_raw_handle(h) };
        file.seek(SeekFrom::Start(range.start))?;
        let mut actual = [0; BODY.len()];
        file.read_exact(&mut actual)?;
        assert_eq!(actual, BODY);
    }
    drop(package);
    let nested = root.join("two.gkm");
    let nested_archive = projection::Archive::open(&nested, 1 << 20)?;
    nested_archive.verify_projection(&Default::default())?;
    // The standalone writer places the first member after the v18 header.
    let start = nested_archive
        .range("content.pak", 40, BODY.len() as u64)?
        .start;
    drop(nested_archive);
    let h = open(wide(&root.join("B.pak")).as_ptr(), GENERIC_READ);
    assert_ne!(h, INVALID_HANDLE_VALUE);
    mapped_read(unsafe { File::from_raw_handle(h) }, start)?;
    // Neither closing the last consumer handle nor unmapping its view retires
    // BG3's immutable index. The parent checks release after the child exits.
    for path in [&movie, &nested] {
        assert!(fs::OpenOptions::new().write(true).open(path).is_err());
    }
    if mixed {
        let h = open(wide(&root.join("stock.pak")).as_ptr(), GENERIC_READ);
        assert_ne!(h, INVALID_HANDLE_VALUE);
        let mut body = vec![];
        unsafe { File::from_raw_handle(h) }.read_to_end(&mut body)?;
        assert_eq!(body, fs::read(root.join("stock.pak"))?);
    }
    println!("reader verified");
    Ok(())
}

fn mapped_read(file: File, start: u64) -> io::Result<()> {
    let size = usize::try_from(file.metadata()?.len()).unwrap();
    let offset = usize::try_from(start).unwrap();
    assert!(offset <= size && BODY.len() <= size - offset);
    // Map the complete small fixture, then close both original handles. Only
    // the view owns the interval until the explicit successful unmap.
    unsafe {
        let raw = CreateFileMappingW(
            file.as_raw_handle(),
            ptr::null(),
            PAGE_READONLY,
            0,
            0,
            ptr::null(),
        );
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mapping = OwnedHandle::from_raw_handle(raw);
        let view = MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, size);
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        drop(mapping);
        drop(file);
        let bytes = std::slice::from_raw_parts(view.Value.cast::<u8>().add(offset), BODY.len());
        assert_eq!(bytes, BODY);
        assert_ne!(UnmapViewOfFile(view), 0);
    }
    Ok(())
}
