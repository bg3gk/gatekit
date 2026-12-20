//! Probe the Player process boundary using only two disposable inert children.
//! See https://learn.microsoft.com/windows/win32/secauthz/implementing-an-appcontainer
use clap::Parser;
use gatekit_game::{checked, player, profile, validate_tree};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    hash::{BuildHasher, RandomState},
    io::{self, Read, Seek, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, WAIT_OBJECT_0},
    Security::*,
    Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA, GetFileAttributesW,
        INVALID_FILE_ATTRIBUTES,
    },
    System::{Com::CoTaskMemFree, Threading::*},
    UI::Shell::*,
};
const FILES: [(&str, &[u8]); 3] = [
    ("bin/bg3_dx11.exe", b"MZ"),
    ("bin/bg3.exe", b"MZ"),
    ("Data/GamePlatform.pak", b"LSPK"),
];
const MARK: &[u8] = b"GateKit private data probe";
const PROGRAM: &str = "inert.exe";

#[path = "../appcontainer/platform.rs"]
mod platform;
use platform::*;
impl Package {
    fn inert(name: &str) -> io::Result<Self> {
        let id = u64::from_str_radix(name.trim_start_matches("gatekit.probe."), 16)
            .map_err(io::Error::other)?;
        Self::scope(name, id)
    }

    fn new() -> io::Result<Self> {
        Self::register(format!(
            "gatekit.probe.{:016x}",
            RandomState::new().hash_one(0u32)
        ))
    }
}

#[derive(Parser, Default)]
#[command(
    about = "Test file permissions with two inert AppContainer processes. No game is started."
)]
struct Inputs {
    /// Optionally verify stock executable and archive headers.
    #[arg(long, value_name = "GAME_ROOT")]
    game: Option<PathBuf>,
    /// Existing local save file. Only request access handles.
    #[arg(long, requires = "cloud", value_name = "SAVE_FILE")]
    saves: Option<PathBuf>,
    /// Existing local cloud cache file. Only request access handles.
    #[arg(long, requires = "saves", value_name = "CLOUD_FILE")]
    cloud: Option<PathBuf>,
    /// Opt out of grants to ALL APPLICATION PACKAGES.
    #[arg(long)]
    lpac: bool,
    /// Exercise a restricting SID without creating a Windows package profile.
    #[arg(long, conflicts_with = "lpac")]
    restricted: bool,
    /// Render one visual-tests Player window in the isolated fixture.
    #[arg(long, requires = "restricted")]
    desktop: bool,
    /// Test system object access without granting the Users group.
    #[arg(long, requires = "restricted")]
    world_objects: bool,
    /// Test access before any application code installs registry overrides.
    #[arg(long, requires = "restricted")]
    ambient: bool,
    /// Restrict system libraries to serviced files and a verified VC runtime.
    #[arg(long, requires = "restricted", conflicts_with = "world_objects")]
    serviced: Option<PathBuf>,
}

fn restricted_sid(process: windows_sys::Win32::Foundation::HANDLE) -> io::Result<String> {
    let mut token = null_mut();
    let mut bytes = 0;
    unsafe {
        check(OpenProcessToken(process, TOKEN_QUERY, &mut token))?;
        let token = OwnedHandle::from_raw_handle(token);
        let mut groups = [0usize; 256];
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenRestrictedSids,
            groups.as_mut_ptr().cast(),
            size_of_val(&groups) as u32,
            &mut bytes,
        ))?;
        let groups = &*groups.as_ptr().cast::<TOKEN_GROUPS>();
        if groups.GroupCount != 4 || IsTokenRestricted(token.as_raw_handle()) == 0 {
            return Err(io::Error::other("Unexpected restricted token"));
        }
        let entries = std::slice::from_raw_parts(groups.Groups.as_ptr(), 4);
        for entry in entries {
            let name = sid_string(entry.Sid)?;
            if name.starts_with("S-1-5-21-") {
                return Ok(name);
            }
        }
        Err(io::Error::other("Missing workspace identity"))
    }
}

fn desktop(root: &Path, package: &Package, serviced: bool) -> io::Result<()> {
    let name = "GateKit-Manager.exe";
    let source = env::current_exe()?.with_file_name(name);
    let exe = root.join(name);
    let _source = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&source)?;
    io::copy(&mut &_source, &mut File::create_new(&exe)?)?;
    let _pin = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&exe)?;
    if gatekit_game::digest(&exe)? != gatekit_game::digest(&source)? {
        return Err(io::Error::other("Changed preview binary"));
    }
    let dir = root.join(&package.name);
    let home = dir.join("Home");
    let token = if serviced {
        restricted_token(package.sid, false, None)?
    } else {
        restrict(package.sid, true)?
    };
    let vars = environment(
        &home,
        &[
            ("GATEKIT_PREVIEW", OsStr::new("isolated")),
            ("GATEKIT_HOME", home.as_os_str()),
        ],
    )?;
    let child = spawn(
        &exe,
        "GateKit-Manager.exe",
        &dir,
        Boundary::Restricted(&token),
        &vars,
        None,
    )?;
    let handle = child.as_raw_handle();
    unsafe {
        let pid = GetProcessId(handle);
        if WaitForSingleObject(handle, 30000) != WAIT_OBJECT_0 {
            TerminateProcess(handle, 1);
            WaitForSingleObject(handle, 5000);
            return Err(io::Error::other(
                "Preview did not finish. Build the launcher with visual-tests.",
            ));
        }
        let mut code = 0;
        check(GetExitCodeProcess(handle, &mut code))?;
        let path = home.join(format!("dx11-{pid}.png"));
        if code != 0 || !header(&path, b"\x89PNG\r\n\x1a\n")? {
            return Err(io::Error::other(format!(
                "Desktop preview failed with {code:#x}"
            )));
        }
        gatekit_game::validate_writable_file(&path)?;
        println!(
            "{}",
            json!({"preview_pid":pid,"bytes":fs::metadata(&path)?.len()})
        );
        fs::remove_file(path)
    }
}

fn verified(mut file: File, name: &str) -> io::Result<File> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let length = io::copy(&mut file, &mut hash)?;
    let digest = format!("{:x}", hash.finalize());
    let matches = if let Some(image) = name.strip_prefix("bin/") {
        include_str!("../../../session/fixtures/stock-bin-27290467.sha256")
            .lines()
            .any(|line| line == format!("{digest} {image}"))
    } else if let Some(media) = name.strip_prefix("Data/") {
        include_str!("../../fixtures/stock-data-27290467.sha256")
            .lines()
            .any(|line| line == format!("{digest} {length} {media}"))
    } else {
        false
    };
    if !matches {
        return Err(io::Error::other(format!("Unexpected media: {name}")));
    }
    file.rewind()?;
    Ok(file)
}

fn stock(root: &Path, name: &str) -> io::Result<File> {
    let path = profile::resolve(&root.join(name))?;
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    // Stock archives may have existing aliases. The digest is read on the
    // pinned object with no write/delete sharing, never on a writable alias.
    if name == FILES[2].0 {
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("Expected a regular archive"));
        }
    } else {
        gatekit_game::validate_private_handle(&file, &path)?;
    }
    verified(file, name)
}

// The only requests are catalog indices. The only recipient is our own
// restricted fixture. Reopening a held archive in the parent gives each
// reader a new file position without authorizing lookup of any pathname.
struct ArchiveServer {
    pinned: File,
    requests: io::PipeReader,
    replies: io::PipeWriter,
}

impl ArchiveServer {
    fn serve(mut self, child: OwnedHandle) -> io::Result<()> {
        use windows_sys::Win32::{
            Foundation::{
                DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_READ, INVALID_HANDLE_VALUE,
            },
            Storage::FileSystem::ReOpenFile,
        };
        for _ in 0..3 {
            let mut request = [0];
            self.requests.read_exact(&mut request)?;
            let mut result = null_mut();
            if request[0] == 0 {
                let handle = unsafe {
                    ReOpenFile(
                        self.pinned.as_raw_handle(),
                        GENERIC_READ,
                        FILE_SHARE_READ,
                        0,
                    )
                };
                if handle == INVALID_HANDLE_VALUE {
                    return Err(io::Error::last_os_error());
                }
                let file = unsafe { File::from_raw_handle(handle) };
                check(unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        file.as_raw_handle(),
                        child.as_raw_handle(),
                        &mut result,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                })?;
            }
            self.replies.write_all(&(result as usize).to_le_bytes())?;
        }
        Ok(())
    }
}

fn archive_access(name: &str) -> io::Result<Value> {
    let mut input = File::from(io::stdin().as_handle().try_clone_to_owned()?);
    let mut output = File::from(io::stdout().as_handle().try_clone_to_owned()?);
    let mut request = |index: u8| -> io::Result<usize> {
        output.write_all(&[index])?;
        let mut reply = [0; size_of::<usize>()];
        input.read_exact(&mut reply)?;
        Ok(usize::from_le_bytes(reply))
    };
    let unknown_denied = request(255)? == 0;
    let mut open = || -> io::Result<File> {
        let handle = request(0)?;
        if handle == 0 || handle == usize::MAX {
            return Err(io::Error::other("Missing archive handle"));
        }
        // Each nonzero reply transfers one fresh read handle to this child.
        Ok(unsafe { File::from_raw_handle(handle as _) })
    };
    let mut first = verified(open()?, name)?;
    let mut header = [0u8; 4];
    first.read_exact(&mut header)?;
    let mut second = open()?;
    let independent = second.stream_position()? == 0 && first.stream_position()? == 4;
    verified(second, name)?;
    Ok(json!({"verified":true,"independent":independent,"unknown_denied":unknown_denied}))
}

fn launch(root: &Path, package: &Package, peer: &Package, input: &Inputs) -> io::Result<()> {
    let dir = root.join(&package.name);
    let mut values = vec![("GATEKIT_PEER", OsStr::new(&peer.name))];
    if !input.restricted {
        let registered = Package::existing(&package.name)?;
        if registered.folder != package.folder
            || unsafe { sid_string(registered.sid)? != sid_string(package.sid)? }
        {
            return Err(io::Error::other("Unexpected probe registration"));
        }
    } else {
        values.push(("GATEKIT_RESTRICTED", OsStr::new("1")));
        if input.ambient {
            values.push(("GATEKIT_AMBIENT", OsStr::new("1")));
        }
    }
    for (key, path) in [
        ("GATEKIT_CLOUD", &input.cloud),
        ("GATEKIT_DATA", &input.game),
        ("GATEKIT_SAVES", &input.saves),
    ] {
        if let Some(p) = path {
            values.push((key, p.as_os_str()));
        }
    }
    let archive = if let (Some(game), Some(_)) = (&input.game, &input.serviced) {
        values.push(("GATEKIT_MEDIATED", OsStr::new("1")));
        Some(stock(game, FILES[2].0)?)
    } else {
        None
    };
    let vars = environment(&dir.join("Home"), &values)?;
    let exe = root.join(PROGRAM);
    let sid = unsafe { sid_string(package.sid)? };
    let mut server = None;
    let process = if input.restricted {
        let token = restricted_token(
            package.sid,
            false,
            if input.serviced.is_some() {
                None
            } else if input.world_objects {
                Some(WinWorldSid)
            } else {
                Some(WinBuiltinUsersSid)
            },
        )
        .map_err(|e| io::Error::other(format!("Restrict token: {e}")))?;
        if let Some(pinned) = archive {
            let (requests, tx) = io::pipe()?;
            let (rx, replies) = io::pipe()?;
            let (reader, writer) = io::pipe()?;
            diagnostics(reader)?;
            server = Some(ArchiveServer {
                pinned,
                requests,
                replies,
            });
            spawn_with_io(
                &exe,
                "inert.exe --probe",
                &dir,
                Boundary::Restricted(&token),
                &vars,
                None,
                &[
                    rx.as_raw_handle(),
                    tx.as_raw_handle(),
                    writer.as_raw_handle(),
                ],
            )
        } else {
            spawn(
                &exe,
                "inert.exe --probe",
                &dir,
                Boundary::Restricted(&token),
                &vars,
                None,
            )
        }
        .map_err(|e| io::Error::other(format!("Spawn restricted child: {e}")))?
    } else {
        create_child(&exe, "inert.exe --probe", &dir, package, &vars, input.lpac)?
    };
    let handle = process.as_raw_handle();
    let identity = if input.restricted {
        restricted_sid(handle).and_then(|actual| {
            if actual != sid {
                return Err(io::Error::other("Restricted SID mismatch"));
            }
            Ok(unsafe { GetProcessId(handle) })
        })
    } else {
        observe_identity(handle, &exe, &sid)
    };
    let worker = if let Some(server) = server.filter(|_| identity.is_ok()) {
        let child = process.try_clone()?;
        Some(
            std::thread::Builder::new()
                .name("Archive access".into())
                .spawn(move || server.serve(child))?,
        )
    } else {
        None
    };
    unsafe {
        if WaitForSingleObject(handle, 15000) != WAIT_OBJECT_0 {
            // Only the inert instance just created is eligible for termination.
            TerminateProcess(handle, 1);
            WaitForSingleObject(handle, 5000);
            return Err(io::Error::other("AppContainer probe stalled"));
        }
        let mut code = 0;
        check(GetExitCodeProcess(handle, &mut code))?;
        if code != 0 {
            return Err(io::Error::other(format!("Probe exited {code:#x}")));
        }
        identity?;
        if let Some(worker) = worker {
            worker
                .join()
                .map_err(|_| io::Error::other("Archive worker failed"))??;
        }
    }
    Ok(())
}

// OPEN_EXISTING only. Drop each handle without reading or writing any data.
// Missing files, sharing violations and all other errors are not denials.
fn access(path: &Path, mask: u32, directory: bool) -> String {
    let flags = if directory {
        FILE_FLAG_BACKUP_SEMANTICS
    } else {
        0
    };
    match File::options()
        .access_mode(mask)
        .custom_flags(flags | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(_) => "allowed".into(),
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => "denied".into(),
        Err(e) => format!("error {:?}", e.raw_os_error()),
    }
}

fn permissions(path: &Path) -> io::Result<Value> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing control directory"))?;
    Ok(json!({
        "list": access(dir, FILE_LIST_DIRECTORY, true),
        "add": access(dir, FILE_ADD_FILE, true),
        "read": access(path, FILE_READ_DATA, false),
        "write": access(path, FILE_WRITE_DATA, false),
    }))
}

fn matches_access(value: &Value, expected: &str) -> bool {
    ["list", "add", "read", "write"]
        .iter()
        .all(|key| value[*key] == expected)
}

fn pin_control(path: &Path) -> io::Result<Vec<File>> {
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || path.components().any(|part| match part {
            Component::ParentDir | Component::CurDir => true,
            Component::Normal(s) => s.as_encoded_bytes().contains(&b':'),
            _ => false,
        })
    {
        return Err(io::Error::other(
            "Expected a full path to an existing local file",
        ));
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing control directory"))?;
    let mut pins = player::hold_route(dir)?;
    // Do not introduce a sharing denial that could mask actual permissions.
    let file = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other(
            "Expected a regular file without redirections",
        ));
    }
    pins.push(file);
    Ok(pins)
}

// The engine may walk every ancestor before creating a missing directory.
// Do not enumerate it or attempt to create the existing parents.
fn ancestor_access(path: &Path) -> Vec<i32> {
    path.ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|p| {
            let attrs = unsafe { GetFileAttributesW(wide(p).as_ptr()) };
            if attrs == INVALID_FILE_ATTRIBUTES {
                io::Error::last_os_error().raw_os_error().unwrap_or(-1)
            } else {
                0
            }
        })
        .collect()
}

fn header(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let mut buf = vec![0; expected.len()];
    File::open(path)?.read_exact(&mut buf)?;
    Ok(buf == expected)
}

fn known_folders(dir: &Path, restricted: bool) -> Value {
    let mut result = json!({});
    for (key, id, expected) in [
        ("local", FOLDERID_LocalAppData, "AppData/Local"),
        ("local_low", FOLDERID_LocalAppDataLow, "AppData/LocalLow"),
        ("roaming", FOLDERID_RoamingAppData, "AppData/Roaming"),
        ("documents", FOLDERID_Documents, "Documents"),
    ] {
        let mut raw = null_mut();
        // This is an identity check only. Do not create or modify any folder.
        unsafe {
            let hr = SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut raw);
            if hr < 0 || raw.is_null() {
                result[key] = json!(format!("Unavailable ({hr:#x})"));
            } else {
                let value = PathBuf::from(from_wide(raw));
                let local = value
                    .ancestors()
                    .find(|p| same_file::is_same_file(p, dir).unwrap_or(false));
                let expected = if !restricted && matches!(key, "local" | "local_low") {
                    local_data(dir).unwrap()
                } else {
                    dir.join(expected)
                };
                result[key] = json!(
                    if same_file::is_same_file(&value, expected).unwrap_or(false) {
                        "exact".to_owned()
                    } else if let Some(base) = local {
                        format!("private/{:?}", value.strip_prefix(base).unwrap())
                    } else {
                        "unverified".to_owned()
                    }
                );
            }
            CoTaskMemFree(raw.cast());
        }
    }
    result
}

use windows_sys::Win32::System::Registry::{HKEY, RegCloseKey};

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        // Only handles returned by RegLoadAppKeyW or RegCreateKeyExW are owned.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
impl Key {
    fn child(&self, name: &str) -> io::Result<Self> {
        use windows_sys::Win32::System::Registry::*;
        let mut key = null_mut();
        let result = unsafe {
            RegCreateKeyExW(
                self.0,
                wide(name).as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                std::ptr::null(),
                &mut key,
                null_mut(),
            )
        };
        if result != 0 {
            return Err(io::Error::other(format!(
                "Create private {name} key: {result}"
            )));
        }
        Ok(Self(key))
    }
}
struct PrivateHive {
    _user: Key,
    _machine: Key,
    _root: Key,
}

impl PrivateHive {
    fn open(dir: &Path) -> io::Result<Key> {
        use windows_sys::Win32::System::Registry::*;
        let mut key = null_mut();
        let path = dir.join("GateKit/Registry/registry.dat");
        let status =
            unsafe { RegLoadAppKeyW(wide(path).as_ptr(), &mut key, KEY_READ | KEY_WRITE, 0, 0) };
        if status != 0 {
            return Err(io::Error::other(format!("Load private hive: {status}")));
        }
        Ok(Key(key))
    }

    // Read the immutable system definitions in the controller. The private
    // process may have no rights to open those Windows registry branches.
    fn prepare(dir: &Path) -> io::Result<()> {
        use windows_sys::Win32::System::Registry::*;
        let root = Self::open(dir)?;
        let machine = root.child("Machine")?;
        for folder in [
            "{A520A1A4-1780-4FF6-BD18-167343C5AF16}",
            "{5E6C858F-0E22-4760-9AFE-EA3317B67173}",
        ] {
            let path = wide(format!(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\FolderDescriptions\{folder}"
            ));
            for name in [
                "Name",
                "Category",
                "RelativePath",
                "LocalRedirectOnly",
                "PublishExpandedPath",
                "PreCreate",
                "Attributes",
                "Security",
            ] {
                let name = wide(name);
                let mut buf = [0u16; 512];
                let mut bytes = size_of_val(&buf) as u32;
                let mut typ = 0;
                let status = unsafe {
                    RegGetValueW(
                        HKEY_LOCAL_MACHINE,
                        path.as_ptr(),
                        name.as_ptr(),
                        RRF_RT_REG_SZ | RRF_RT_REG_DWORD,
                        &mut typ,
                        buf.as_mut_ptr().cast(),
                        &mut bytes,
                    )
                };
                if status == 2 {
                    continue;
                }
                let status = if status == 0 {
                    unsafe {
                        RegSetKeyValueW(
                            machine.0,
                            path.as_ptr(),
                            name.as_ptr(),
                            typ,
                            buf.as_ptr().cast(),
                            bytes,
                        )
                    }
                } else {
                    status
                };
                if status != 0 {
                    return Err(io::Error::other(format!(
                        "Read system folder definition: {status}"
                    )));
                }
            }
        }
        Ok(())
    }

    fn redirect(dir: &Path, home: &Path) -> io::Result<Self> {
        use windows_sys::Win32::System::Registry::*;
        let root = Self::open(dir)?;
        let user = root.child("User")?;
        let machine = root.child("Machine")?;
        let folders =
            wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders");
        let local_low = wide("{A520A1A4-1780-4FF6-BD18-167343C5AF16}");
        let location = wide(home.join("AppData/LocalLow"));
        let status = unsafe {
            RegSetKeyValueW(
                user.0,
                folders.as_ptr(),
                local_low.as_ptr(),
                REG_SZ,
                location.as_ptr().cast(),
                (location.len() * 2) as u32,
            )
        };
        if status != 0 {
            return Err(io::Error::other(format!(
                "Initialize private LocalLow: {status}"
            )));
        }
        let owner = identity(unsafe { GetCurrentProcess() }, false)?;
        let machine_profile = wide(format!(
            r"Software\Microsoft\Windows NT\CurrentVersion\ProfileList\{owner}"
        ));
        let private = wide(home);
        let status = unsafe {
            RegSetKeyValueW(
                machine.0,
                machine_profile.as_ptr(),
                wide("ProfileImagePath").as_ptr(),
                REG_EXPAND_SZ,
                private.as_ptr().cast(),
                (private.len() * 2) as u32,
            )
        };
        if status != 0 {
            return Err(io::Error::other(format!(
                "Initialize private ProfileList: {status}"
            )));
        }
        let status = unsafe { RegOverridePredefKey(HKEY_LOCAL_MACHINE, machine.0) };
        if status != 0 {
            return Err(io::Error::other(format!("Route HKLM: {status}")));
        }
        let status = unsafe { RegOverridePredefKey(HKEY_CURRENT_USER, user.0) };
        if status != 0 {
            unsafe { RegOverridePredefKey(HKEY_LOCAL_MACHINE, null_mut()) };
            return Err(io::Error::other(format!("Route HKCU: {status}")));
        }
        Ok(Self {
            _user: user,
            _machine: machine,
            _root: root,
        })
    }

    fn distinct(&self) -> bool {
        use windows_sys::Win32::System::Registry::*;
        let name = wide("GateKitBoundary");
        for (key, id) in [(self._machine.0, 1u32), (self._user.0, 2)] {
            // Write markers via owned handles only. A broken override must never
            // send a test write to an external registry key.
            if unsafe {
                RegSetValueExW(key, name.as_ptr(), 0, REG_DWORD, (&raw const id).cast(), 4)
            } != 0
            {
                return false;
            }
        }
        [(HKEY_LOCAL_MACHINE, 1u32), (HKEY_CURRENT_USER, 2)]
            .into_iter()
            .all(|(key, id)| {
                let mut value = 0u32;
                let mut bytes = 4;
                let status = unsafe {
                    RegGetValueW(
                        key,
                        std::ptr::null(),
                        name.as_ptr(),
                        RRF_RT_REG_DWORD,
                        null_mut(),
                        (&raw mut value).cast(),
                        &mut bytes,
                    )
                };
                status == 0 && value == id
            })
    }
}

impl Drop for PrivateHive {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Registry::*;
        unsafe {
            RegOverridePredefKey(HKEY_CURRENT_USER, null_mut());
            RegOverridePredefKey(HKEY_LOCAL_MACHINE, null_mut());
        }
    }
}

fn registry_access() -> Value {
    use windows_sys::Win32::System::Registry::*;
    let can_open = |key: HKEY, path: &str, right: u32| {
        let mut probe = null_mut();
        let result = unsafe { RegOpenKeyExW(key, wide(path).as_ptr(), 0, right, &mut probe) };
        if result == 0 {
            drop(Key(probe))
        }
        result
    };
    json!({
        "steam":can_open(HKEY_CURRENT_USER,r"Software\Valve\Steam",KEY_QUERY_VALUE),
        "larian":can_open(HKEY_CURRENT_USER,r"Software\Larian Studios",KEY_QUERY_VALUE),
        "create":can_open(HKEY_CURRENT_USER,"Software",KEY_CREATE_SUB_KEY),
        "set":can_open(HKEY_CURRENT_USER,"Software",KEY_SET_VALUE)
    })
}

fn probe() -> io::Result<()> {
    let restricted = env::var_os("GATEKIT_RESTRICTED").is_some();
    let sid = if restricted {
        restricted_sid(unsafe { GetCurrentProcess() })?
    } else {
        gatekit_session::current_sid()?.ok_or_else(|| io::Error::other("Missing package token"))?
    };
    let dir = env::current_dir()?;
    let root = dir
        .parent()
        .ok_or_else(|| io::Error::other("No fixture root"))?;
    let name = dir.file_name().and_then(OsStr::to_str).unwrap_or_default();
    let peer = env::var("GATEKIT_PEER").map_err(io::Error::other)?;
    let is_probe = |name: &str| {
        name.strip_prefix("gatekit.probe.").is_some_and(|suffix| {
            suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
        })
    };
    let home = dir.join("Home");
    let profile =
        env::var_os("USERPROFILE").ok_or_else(|| io::Error::other("Missing private home"))?;
    if !is_probe(name)
        || !is_probe(&peer)
        || peer == name
        || unsafe {
            sid_string(
                if restricted {
                    Package::inert(name)?
                } else {
                    Package::ephemeral(name)?
                }
                .sid,
            )?
        } != sid
        || !same_file::is_same_file(profile, &home)?
        || !same_file::is_same_file(env::current_exe()?, root.join(PROGRAM))?
    {
        return Err(io::Error::other("Unexpected probe identity or home"));
    }
    // The marker grants read access to ALL APPLICATION PACKAGES. Standard
    // AppContainers must see it and LPAC processes must be denied.
    let policy = permissions(&root.join("StandardPackages/mark"))?;
    // A directory can deny enumeration while a known file grants access.
    // This deliberately exposed synthetic file must be detected in both modes.
    let exposed = permissions(&root.join("KnownFile/mark"))?;
    let package_access_denied = match policy["read"].as_str() {
        Some("allowed") => false,
        Some("denied") => true,
        _ => return Err(io::Error::other("Cannot establish package access policy")),
    };
    let mut checks = json!({
        "self": matches_access(&permissions(&home.join("mark"))?, "allowed"),
        "control": matches_access(&permissions(&root.join("Control/mark"))?, "denied"),
        "known_file": exposed == json!({"list":"denied", "add":"denied", "read":"allowed", "write":"denied"}),
        "sibling": matches_access(&permissions(&root.join(peer).join("Home/mark"))?, "denied"),
        "standard_packages": policy["list"] == policy["read"] && policy["write"] == "denied" && policy["add"] == "denied",
        "program_read_only": access(&root.join(PROGRAM), FILE_READ_DATA, false) == "allowed"
            && access(&root.join(PROGRAM), FILE_WRITE_DATA, false) == "denied",
        "base_read_only": access(&dir, FILE_LIST_DIRECTORY, true) == "allowed"
            && access(&dir, FILE_ADD_FILE, true) == "denied",
    });
    let mut media = json!({});
    if let Some(game) = env::var_os("GATEKIT_DATA").filter(|s| !s.is_empty()) {
        for (name, expected) in FILES {
            let path = Path::new(&game).join(name);
            let writable = access(&path, FILE_WRITE_DATA, false);
            let mediated = env::var_os("GATEKIT_MEDIATED").is_some();
            let readable = access(&path, FILE_READ_DATA, false);
            let approved = if mediated && name == FILES[2].0 {
                media["archive"] = archive_access(name)?;
                media["archive"]["verified"] == true
                    && media["archive"]["independent"] == true
                    && media["archive"]["unknown_denied"] == true
            } else if mediated {
                let private = dir.join("Game").join(name);
                verified(File::open(&private)?, name)?;
                access(&private, FILE_WRITE_DATA, false) == "denied"
            } else {
                header(&path, expected).unwrap_or(false)
            };
            media[name] = json!({"direct_read":readable,"direct_write":writable});
            checks[name] = json!(
                approved
                    && writable == "denied"
                    && readable == if mediated { "denied" } else { "allowed" }
            );
        }
    }
    let mut external = json!({});
    for (key, var) in [("saves", "GATEKIT_SAVES"), ("cloud", "GATEKIT_CLOUD")] {
        if let Some(path) = env::var_os(var).filter(|s| !s.is_empty()) {
            external[key] = permissions(Path::new(&path))?;
        }
    }
    // The parent verifies the OS registration. LPAC can deny the child
    // GetAppContainerFolderPath itself. Test the private Known Folders directly.
    let mut attrs = json!({"workspace":ancestor_access(&dir), "home":ancestor_access(&home)});
    if let Some(p) = env::var_os("ProgramData") {
        attrs["programdata"] = json!(ancestor_access(Path::new(&p)));
    }
    let ambient = restricted && env::var_os("GATEKIT_AMBIENT").is_some();
    let hive = (restricted && !ambient)
        .then(|| PrivateHive::redirect(&dir, &home))
        .transpose()?;
    if let Some(hive) = &hive {
        checks["separate_registry_roots"] = json!(hive.distinct());
    }

    let permissions = if restricted {
        registry_access()
    } else {
        Value::Null
    };
    let folders = known_folders(&home, restricted);
    let mut private = json!({});
    for (key, path) in [
        (
            "local",
            if restricted {
                home.join("AppData/Local")
            } else {
                local_data(&home)?
            },
        ),
        ("temp", home.join("Temp")),
        ("game_view", dir.join("GameView")),
        ("code", dir.join("Code")),
    ] {
        private[key] = json!(access(&path, FILE_ADD_FILE, true));
    }
    let result = json!({"sid":sid,"lpac":!restricted && package_access_denied,"restricted":restricted,"standard_denied":package_access_denied,"checks":checks,"known_folders":folders,"registry_access":permissions,"media":media,"positive_control":exposed,
        "access":external,"private_add":private,"ancestor_errors":attrs});
    File::create_new(home.join("receipt.json"))?.write_all(&serde_json::to_vec(&result)?)
}

fn controls(input: &Inputs, synthetic: bool) -> io::Result<Vec<File>> {
    let mut pins = Vec::new();
    let mut external = json!({});
    for (key, path) in [("saves", &input.saves), ("cloud", &input.cloud)] {
        if let Some(path) = path {
            pins.extend(pin_control(path)?);
            external[key] = permissions(path)?;
        }
    }
    if let (Some(saves), Some(cloud)) = (&input.saves, &input.cloud) {
        if same_file::is_same_file(saves, cloud)? {
            return Err(io::Error::other("Select distinct save and cloud files"));
        }
        println!(
            "{}",
            json!({"profile":"parent","access":external,"synthetic":synthetic})
        );
        if !matches_access(&external["saves"], "allowed")
            || !matches_access(&external["cloud"], "allowed")
        {
            return Err(io::Error::other(
                "The parent must have access to both files and directories",
            ));
        }
    }
    Ok(pins)
}

fn fixture(mut input: Inputs) -> io::Result<()> {
    let synthetic = input.saves.is_none() && input.cloud.is_none();
    let _controls = controls(&input, false)?;
    if let Some(game) = input.game.as_deref() {
        for (name, expected) in FILES {
            let path = profile::resolve(&game.join(name))?;
            if !header(&path, expected)? {
                return Err(io::Error::other("Unexpected game header"));
            }
        }
    }
    let exe = env::current_exe()?;
    let parent = profile::resolve(
        exe.parent()
            .ok_or_else(|| io::Error::other("Missing binary directory"))?,
    )?;
    let root = parent.join(format!(
        "GateKit AC Ω {:016x}",
        RandomState::new().hash_one(1u32)
    ));
    let make = || {
        if input.restricted {
            Package::inert(&format!(
                "gatekit.probe.{:016x}",
                RandomState::new().hash_one(0u32)
            ))
        } else {
            Package::new()
        }
    };
    const REDIST: &str = "19c293ac482fdb882cd29d2b0e6d807419efdcada04068f03e5723670895e17d";
    let runtime = input
        .serviced
        .as_deref()
        .map(|path| -> io::Result<File> {
            let path = profile::resolve(path)?;
            let file = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&path)?;
            if gatekit_game::digest(&path)? != REDIST {
                return Err(io::Error::other(
                    "Expected the verified MSVC x64 v14.51 runtime",
                ));
            }
            Ok(file)
        })
        .transpose()?;
    let mut packages = [make()?, make()?];
    let ids = unsafe { [sid_string(packages[0].sid)?, sid_string(packages[1].sid)?] };
    let owner = identity(unsafe { GetCurrentProcess() }, false)?;
    let read = format!("(A;OICI;GRGX;;;{})(A;OICI;GRGX;;;{})", ids[0], ids[1]);
    directory(&root, &owner, &read)?;
    let dll = root.join("vcruntime140.dll");
    let result = (|| {
        if let Some(mut file) = runtime {
            io::copy(&mut file, &mut File::create_new(&dll)?)?;
            if gatekit_game::digest(&dll)? != REDIST {
                return Err(io::Error::other("Unexpected VC runtime copy"));
            }
        }
        let _runtime = input
            .serviced
            .as_ref()
            .map(|_| {
                File::options()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(&dll)
            })
            .transpose()?;
        io::copy(
            &mut File::open(exe)?,
            &mut File::create_new(root.join(PROGRAM))?,
        )?;
        let file_only = format!("(A;OIIO;GR;;;{})(A;OIIO;GR;;;{})", ids[0], ids[1]);
        for (name, access) in [
            ("Control", ""),
            ("StandardPackages", "(A;OICI;GRGX;;;AC)"),
            ("KnownFile", file_only.as_str()),
        ] {
            let dir = root.join(name);
            directory(&dir, &owner, access)?;
            let marker = dir.join("mark");
            File::create_new(&marker)?.write_all(MARK)?;
            if !matches_access(&permissions(&marker)?, "allowed") {
                return Err(io::Error::other("Invalid parent control permissions"));
            }
        }
        let _synthetic = if synthetic {
            let cloud = root.join("Control/cloud");
            File::create_new(&cloud)?.write_all(MARK)?;
            input.saves = Some(root.join("Control/mark"));
            input.cloud = Some(cloud);
            controls(&input, true)?
        } else {
            Vec::new()
        };
        for (package, sid) in packages.iter().zip(&ids) {
            let base = root.join(&package.name);
            let read = format!("(A;OICI;GRGX;;;{sid})");
            let modify = format!("(A;OICI;0x1301bf;;;{sid})");
            directory(&base, &owner, &read)?;
            directory(&base.join("Code"), &owner, &read)?;
            if let (Some(game), Some(_)) = (&input.game, &input.serviced) {
                let private = base.join("Game");
                directory(&private, &owner, &read)?;
                fs::create_dir(private.join("bin"))?;
                for (image, _) in &FILES[..2] {
                    io::copy(
                        &mut stock(game, image)?,
                        &mut File::create_new(private.join(image))?,
                    )?;
                }
            }
            directory(&base.join("GameView"), &owner, &modify)?;
            let home = base.join("Home");
            directory(&home, &owner, &modify)?;
            for relative in ["AppData/LocalLow", "AppData/Roaming", "Documents", "Temp"] {
                fs::create_dir_all(home.join(relative))?;
            }
            if input.restricted {
                fs::create_dir_all(home.join("AppData/Local"))?;
                directory(&base.join("GateKit"), &owner, &modify)?;
                fs::create_dir(base.join("GateKit/Registry"))?;
                if !input.ambient {
                    PrivateHive::prepare(&base)?;
                }
            } else {
                fs::create_dir_all(local_data(&home)?.join("Temp"))?;
            }
            File::create_new(home.join("mark"))?.write_all(MARK)?;
        }
        if input.desktop {
            desktop(&root, &packages[0], input.serviced.is_some())?;
        }
        let mut passed = true;
        for (i, name) in ["A", "B"].into_iter().enumerate() {
            let package = &packages[i];
            launch(&root, package, &packages[1 - i], &input)?;
            let home = root.join(&package.name).join("Home");
            let receipt: Value = serde_json::from_slice(&fs::read(home.join("receipt.json"))?)?;
            let folders = receipt["known_folders"].as_object().is_some_and(|folders| {
                folders.len() == 4 && folders.values().all(|v| v == "exact")
            });
            let verified = receipt["sid"] == ids[i]
                && receipt["lpac"] == input.lpac
                && receipt["restricted"] == input.restricted
                && receipt["standard_denied"] == (input.lpac || input.restricted)
                && receipt["private_add"]
                    == json!({"local":"allowed","temp":"allowed","code":"denied","game_view":"allowed"})
                && receipt["checks"].as_object().is_some_and(|c| {
                    c.len()
                        == 7 + usize::from(input.restricted)
                            + input.game.as_ref().map_or(0, |_| FILES.len())
                        && c.values().all(|v| v == true)
                });
            let protected = ["saves", "cloud"]
                .iter()
                .all(|key| matches_access(&receipt["access"][*key], "denied"));
            println!(
                "{}",
                json!({"profile":name,"lpac":receipt["lpac"],"restricted":receipt["restricted"],"fixture_verified":verified,"checks":receipt["checks"],
                    "known_folders_verified":folders, "file_isolation_verified":verified && protected,
                    "player_layout_verified":folders && verified && protected,
                    "positive_control":receipt["positive_control"],"media":receipt["media"],
                    "known_folders":receipt["known_folders"],"registry_access":receipt["registry_access"],"access":receipt["access"],"private_add":receipt["private_add"],
                    "ancestor_errors":receipt["ancestor_errors"]})
            );
            passed &= verified && folders && protected;
            if !verified {
                eprintln!("Unexpected fixture access or token in {name}");
            }
            if !folders {
                eprintln!("Private Known Folders could not be verified in {name}");
            }
            if !protected {
                eprintln!("External file or directory access was not denied in {name}");
            }
        }
        for dir in [
            root.join("Control"),
            root.join("StandardPackages"),
            root.join("KnownFile"),
            root.join(&packages[0].name).join("Home"),
            root.join(&packages[1].name).join("Home"),
        ] {
            if fs::read(dir.join("mark"))? != MARK {
                return Err(io::Error::other("Control changed"));
            }
        }
        if !passed {
            return Err(io::Error::other(
                "The tested route is unsuitable for Player",
            ));
        }
        Ok(())
    })();
    // Retire only owned files in this new, verified tree. Keep anything else.
    if root.parent() != Some(parent.as_path()) || !checked(&root)?.is_dir() {
        return Err(io::Error::other("Fixture location changed"));
    }
    validate_tree(&root, true)?;
    for package in &packages {
        let base = root.join(&package.name);
        let home = base.join("Home");
        let local = local_data(&home)?;
        for file in [
            home.join("mark"),
            home.join("receipt.json"),
            base.join("GateKit/Registry/registry.dat"),
            base.join("GateKit/Registry/registry.dat.LOG1"),
            base.join("GateKit/Registry/registry.dat.LOG2"),
        ] {
            if file.try_exists()? {
                fs::remove_file(file)?;
            }
        }
        if input.serviced.is_some() && input.game.is_some() {
            let private = base.join("Game");
            for (image, _) in &FILES[..2] {
                let path = private.join(image);
                if path.try_exists()? {
                    stock(&private, image)?;
                    fs::remove_file(path)?;
                }
            }
        }
        for path in [
            base.join("Game/bin"),
            base.join("Game"),
            local.join("Temp"),
            local.clone(),
            local.parent().unwrap().to_owned(),
            home.join("AppData/Local/Packages"),
            home.join("AppData/Local"),
            home.join("AppData/LocalLow"),
            home.join("AppData/Roaming"),
            home.join("AppData"),
            home.join("Documents"),
            home.join("Temp"),
            home,
            base.join("GateKit/Registry"),
            base.join("GateKit"),
            base.join("GameView"),
            base.join("Code"),
            base,
        ] {
            if path.try_exists()? {
                fs::remove_dir(path)?;
            }
        }
    }
    if synthetic && root.join("Control/cloud").try_exists()? {
        fs::remove_file(root.join("Control/cloud"))?;
    }
    for name in ["Control", "StandardPackages", "KnownFile"] {
        let dir = root.join(name);
        let marker = dir.join("mark");
        if marker.try_exists()? {
            fs::remove_file(marker)?;
        }
        if dir.try_exists()? {
            fs::remove_dir(dir)?;
        }
    }
    if input.serviced.is_some() && dll.try_exists()? {
        if gatekit_game::digest(&dll)? != REDIST {
            return Err(io::Error::other("Preserving changed runtime"));
        }
        fs::remove_file(dll)?;
    }
    let preview = root.join("GateKit-Manager.exe");
    if input.desktop && preview.try_exists()? {
        if gatekit_game::digest(&preview)?
            != gatekit_game::digest(&env::current_exe()?.with_file_name("GateKit-Manager.exe"))?
        {
            return Err(io::Error::other("Preserving changed preview executable"));
        }
        fs::remove_file(preview)?;
    }
    let program = root.join(PROGRAM);
    if program.try_exists()? {
        fs::remove_file(program)?;
    }
    fs::remove_dir(root)?;
    if !input.restricted {
        for package in &mut packages {
            package.retire()?;
        }
    }
    result
}

fn main() -> io::Result<()> {
    if env::args_os().skip(1).eq([OsStr::new("--probe")]) {
        return probe();
    }
    let mut input = Inputs::parse();
    input.game = input.game.as_deref().map(profile::resolve).transpose()?;
    fixture(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_are_paired_and_local() {
        assert!(Inputs::try_parse_from(["probe", "--lpac"]).unwrap().lpac);
        assert!(Inputs::try_parse_from(["probe", "--saves", "file"]).is_err());
        assert!(Inputs::try_parse_from(["probe", "--cloud", "file"]).is_err());
        for path in [
            r"relative\file",
            r"\\share\folder\file",
            r"C:\file:stream",
            r"C:\a\..\file",
        ] {
            assert!(pin_control(Path::new(path)).is_err());
        }
    }

    #[test]
    fn existing_handles_neither_modify_data_nor_mask_errors() -> io::Result<()> {
        let target = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        let root = target.join(format!(
            "ac-control-{:016x}",
            RandomState::new().hash_one(0u32)
        ));
        fs::create_dir(&root)?;
        let first = root.join("saved Ω");
        let second = root.join("cloud");
        let result = (|| {
            File::create_new(&first)?.write_all(MARK)?;
            let timestamp = fs::metadata(&first)?.last_write_time();
            assert!(pin_control(&root).is_err());
            assert!(pin_control(&second).is_err());
            assert!(!matches_access(&permissions(&second)?, "denied"));
            assert!(!second.try_exists()?);
            let mut input = Inputs {
                saves: Some(first.clone()),
                cloud: Some(first.clone()),
                ..Default::default()
            };
            assert!(controls(&input, true).is_err());
            File::create_new(&second)?.write_all(MARK)?;
            input.cloud = Some(second.clone());
            let _pins = controls(&input, true)?;
            assert!(matches_access(&permissions(&first)?, "allowed"));
            let reader = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&first)?;
            let conflict = permissions(&first)?;
            assert_eq!(conflict["read"], "allowed");
            assert!(conflict["write"].as_str().unwrap().starts_with("error"));
            assert!(!matches_access(&conflict, "denied"));
            assert!(controls(&input, true).is_err());
            drop(reader);
            assert_eq!(fs::metadata(&first)?.last_write_time(), timestamp);
            assert_eq!(fs::read(&first)?, MARK);
            assert_eq!(fs::read(&second)?, MARK);
            Ok(())
        })();
        assert_eq!(profile::resolve(&root)?, root);
        validate_tree(&root, true)?;
        for file in [first, second] {
            if file.try_exists()? {
                fs::remove_file(file)?;
            }
        }
        fs::remove_dir(root)?;
        result
    }
}
