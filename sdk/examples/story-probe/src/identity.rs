use gatekit_sdk::{self as sdk, Client};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::File,
    io::{self, Read},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HMODULE},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    System::{
        LibraryLoader::{GetModuleFileNameW, GetModuleHandleW},
        Threading::{GetCurrentProcess, GetCurrentProcessId, GetProcessTimes},
    },
};

pub const BUILD: u32 = sdk::REFERENCE_BUILD;
const ID: &str = "example/story-probe";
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
    #[cfg(any(
        feature = "guide-entry",
        feature = "volo-arrival",
        all(feature = "actor-experiment", not(feature = "equipment"))
    ))]
    pub div_method: (usize, usize),
    #[cfg(any(
        feature = "equipment",
        feature = "guide-entry",
        feature = "volo-arrival",
        feature = "paired-daggers"
    ))]
    pub call: usize,
    #[cfg(any(
        feature = "equipment",
        feature = "guide-check",
        feature = "volo-arrival",
        feature = "actor-experiment"
    ))]
    pub reset: (u32, u32, u32),
}

// Pairs are the import slot and a verified call site in the main image.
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
        #[cfg(any(
            feature = "guide-entry",
            feature = "volo-arrival",
            all(feature = "actor-experiment", not(feature = "equipment"))
        ))]
        div_method: (0x5774ce0, 0x2ab0740),
        #[cfg(any(
            feature = "equipment",
            feature = "guide-entry",
            feature = "volo-arrival",
            feature = "paired-daggers"
        ))]
        call: 0x3824850,
        #[cfg(any(
            feature = "equipment",
            feature = "guide-check",
            feature = "volo-arrival",
            feature = "actor-experiment"
        ))]
        reset: (0x524b9d0, 0x2aaad1e, 0x2aa99ec),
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
        #[cfg(any(
            feature = "guide-entry",
            feature = "volo-arrival",
            all(feature = "actor-experiment", not(feature = "equipment"))
        ))]
        div_method: (0x5789928, 0x2ab0650),
        #[cfg(any(
            feature = "equipment",
            feature = "guide-entry",
            feature = "volo-arrival",
            feature = "paired-daggers"
        ))]
        call: 0x3824780,
        #[cfg(any(
            feature = "equipment",
            feature = "guide-check",
            feature = "volo-arrival",
            feature = "actor-experiment"
        ))]
        reset: (0x52629c8, 0x2aaac2e, 0x2aa98fc),
    },
];

pub struct Session {
    pub image: Image,
    pub digest: [u8; 32],
    pub base: usize,
    pub osiris: usize,
    pub stamp: Value,
    _files: [File; 2],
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

fn hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// GateKit has pinned the projection, plan and package and verified the
// AppContainer SID before initialization. Tie our narrower opt-in to that
// exact projection. A regular developer console alone is insufficient.
fn admit<'a>(
    plan: &'a Value,
    token: &str,
    view: &Path,
    package: &Path,
) -> Option<(Image, &'a str, &'a str)> {
    let startup = &plan["startup"];
    let profile = startup["profile_id"].as_str()?;
    let base = view.parent()?.parent()?;
    let mods = base.join("Code/GateKitMods");
    let exe = Path::new(plan["exe"].as_str()?);
    let image = IMAGES
        .into_iter()
        .find(|i| exe == view.join("Game/bin").join(i.name))?;
    let mut selected = plan["selected"].as_array()?.iter().filter(|p| p[0] == ID);
    let pin = selected.next()?[1].as_str()?;
    (startup["developer"] == true
        && (startup["inactive"] == true || startup["hidden"] == true)
        && plan["container_sid"].as_str()?.starts_with("S-1-15-2-")
        && token.len() == 32
        && hex(token)
        && plan["session"] == token
        && profile.len() <= 96
        && profile
            .split_once('-')
            .is_some_and(|(a, b)| hex(a) && hex(b))
        && view.is_absolute()
        && view == base.join("GameView/Workspace")
        && Path::new(plan["state"].as_str()?) == view.join("GateKit/Player")
        && Path::new(plan["mods"].as_str()?) == mods
        && package.parent()? == mods
        && selected.next().is_none()
        && pin.len() == 64
        && hex(pin))
    .then_some((image, profile, pin))
}

pub fn identify(client: Client) -> Option<Session> {
    if client.build() != BUILD {
        return None;
    }
    let token = env::var("GATEKIT_SESSION").ok()?;
    let plan_path = PathBuf::from(env::var_os("GATEKIT_PLAN")?);
    let view = PathBuf::from(env::var_os("GATEKIT_PROFILE")?);
    let state = view.join("GateKit/Player");
    if !view.is_absolute()
        || token.len() != 32
        || !hex(&token)
        || client.path(sdk::PROFILE_ROOT)? != state.join("Mods").join(ID)
        || plan_path != state.join(format!("{token}.plan"))
    {
        return None;
    }
    let mut file = open(&plan_path)?;
    let size = file.metadata().ok()?.len();
    if size > 4 << 20 {
        return None;
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.read_to_end(&mut bytes).ok()?;
    let plan = serde_json::from_slice(&bytes).ok()?;
    let (image, profile, pin) = admit(&plan, &token, &view, &client.path(sdk::PACKAGE_ROOT)?)?;
    let exe = view.join("Game/bin").join(image.name);
    let base = unsafe { GetModuleHandleW(ptr::null()) };
    let osiris = unsafe { GetModuleHandleW(windows_sys::w!("Osiris.dll")) };
    let (game, digest) = module(base, &exe, image.digest)?;
    let (story, _) = module(osiris, &exe.with_file_name("Osiris.dll"), OSIRIS)?;
    let [mut created, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return None;
    }
    let born = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let stamp = json!({
        "profile":profile, "session":token, "package":pin, "pid":unsafe{GetCurrentProcessId()},
        "born":born, "image":image.name, "build":BUILD, "sha256":image.digest, "osiris":OSIRIS,
    });
    Some(Session {
        image,
        digest,
        base: base as usize,
        osiris: osiris as usize,
        stamp,
        _files: [game, story],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_isolated_opted_in_plan_with_one_pin() {
        let view = Path::new("X:/Fixture/GameView/Workspace");
        let package = Path::new("X:/Fixture/Code/GateKitMods/Story");
        let token = "a".repeat(32);
        let valid = json!({
            "startup":{"developer":true,"inactive":true,"profile_id":"0a-9f"},
            "selected":[[ID,"1".repeat(64)]], "container_sid":"S-1-15-2-1-2",
            "session":token, "state":view.join("GateKit/Player"),
            "mods":package.parent(), "exe":view.join("Game/bin/bg3.exe")
        });
        assert_eq!(
            admit(&valid, &token, view, package).unwrap().0.server,
            0x627ad40
        );
        assert!(admit(&valid, &"b".repeat(32), view, package).is_none());
        assert!(admit(&valid, &token, view, Path::new("X:/Other/Story")).is_none());
        for path in [
            "/startup/developer",
            "/startup/inactive",
            "/startup/profile_id",
            "/state",
            "/container_sid",
            "/mods",
            "/exe",
            "/selected/0/1",
            "/selected/0/0",
        ] {
            let mut bad = valid.clone();
            *bad.pointer_mut(path).unwrap() = Value::Null;
            assert!(admit(&bad, &token, view, package).is_none(), "{path}");
        }
        let mut bad = valid.clone();
        bad["selected"]
            .as_array_mut()
            .unwrap()
            .push(valid["selected"][0].clone());
        assert!(admit(&bad, &token, view, package).is_none());
        let mut dx = valid;
        dx["exe"] = json!(view.join("Game/bin/bg3_dx11.exe"));
        dx["startup"]["inactive"] = json!(false);
        dx["startup"]["hidden"] = json!(true);
        assert_eq!(
            admit(&dx, &token, view, package).unwrap().0.server,
            0x5ff13f0
        );
    }
}
