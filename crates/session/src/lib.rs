//! Shared session identity, renderer admission and private filesystem access.
//! Start with [`client`] for connections, [`inspector`] for the developer
//! protocol or [`capture`] for frame transport. Keep requests bound to one session.
pub mod capture;
pub mod client;
pub mod conflicts;
pub mod fault;
pub mod inspector;
pub mod overlay;
pub mod publication;
pub mod window;
pub use window::conceal;
#[cfg(feature = "packages")]
pub mod localization;
#[cfg(feature = "media")]
pub mod media;
#[cfg(feature = "packages")]
pub mod packages;
mod paths;
#[cfg(feature = "packages")]
pub mod saves;
pub use paths::*;
mod identity;
pub use identity::*;

use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
fn fail(message: &str) -> io::Error {
    io::Error::other(message)
}
include!("../../../sdk/rust/reference.rs");

/// Reference identity only. Never infer an installation's build from its path.
pub const BUILD: u32 = reference_build!();
pub const BUILD_TEXT: &str = concat!(reference_build!());
pub const STOCK_BIN: &str = include_str!(concat!(
    "../fixtures/stock-bin-",
    reference_build!(),
    ".sha256"
));
pub const STOCK_DATA: &str = include_str!(concat!(
    "../../game/fixtures/stock-data-",
    reference_build!(),
    ".sha256"
));

/// Identify the profile selected in Manager independently of the projected
/// workspace in which the renderer runs.
pub fn inspector_profile_id(root: &Path) -> io::Result<String> {
    let path = root.join("workspace.id");
    let file = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    validate_private_handle(&file, &path)?;
    let mut text = String::new();
    file.take(97).read_to_string(&mut text)?;
    let id = text.trim();
    if text.len() > 96
        || !id.split_once('-').is_some_and(|(a, b)| {
            [a, b]
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
        })
    {
        return Err(fail("Invalid inspector profile identity"));
    }
    Ok(id.to_owned())
}
pub const SDL_HASH: &str = "a93b1657a5c8f8d7bc7f7a9146c98a00678321eec3fddfd28be1e279b69c34f0";
/// The debug SDL harness uses a normal session plan without a BG3 image.
pub fn is_sdl_fixture(path: &Path) -> bool {
    cfg!(debug_assertions)
        && path
            .file_name()
            .is_some_and(|name| name == "gatekit-sdl-lab.exe")
}

#[test]
fn reference_sdl_matches_the_binary_catalog() {
    assert!(
        STOCK_BIN
            .lines()
            .any(|row| row.split_once(' ') == Some((SDL_HASH, "SDL2.dll")))
    );
}

#[test]
fn sdl_fixture_is_debug_only_and_never_a_stock_renderer() {
    let lab = Path::new("gatekit-sdl-lab.exe");
    assert_eq!(is_sdl_fixture(lab), cfg!(debug_assertions));
    assert!(renderer_digest(lab).is_err());
    assert!(verify_renderer(lab).is_err());
    assert!(!is_sdl_fixture(Path::new("other.exe")));
    for stock in ["bg3.exe", "bg3_dx11.exe"] {
        assert!(!is_sdl_fixture(Path::new(stock)));
        assert!(renderer_digest(Path::new(stock)).is_ok());
    }
}

pub fn renderer_digest(path: &Path) -> io::Result<&'static str> {
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if !matches!(file, "bg3.exe" | "bg3_dx11.exe") {
        return Err(fail("Unknown renderer"));
    }
    STOCK_BIN
        .lines()
        .filter_map(|l| l.split_once(' '))
        .find_map(|(hash, n)| (n == file).then_some(hash))
        .ok_or_else(|| fail("Unknown renderer image"))
}
pub fn verify_renderer(path: &Path) -> io::Result<u32> {
    if renderer_digest(path)? != digest(path)?
        || digest(&path.with_file_name("SDL2.dll"))? != SDL_HASH
    {
        return Err(fail(
            "Unsupported BG3 or SDL build. GateKit was not started.",
        ));
    }
    Ok(BUILD)
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Startup {
    #[cfg(feature = "media")]
    #[serde(default)]
    pub resources: Prepared,
    pub hidden: bool,
    #[serde(default)]
    pub inactive: bool,
    #[serde(default)]
    pub developer: bool,
    #[serde(default)]
    pub frame_timing: bool,
    #[serde(default)]
    pub profile_id: String,
    pub skip_intro: bool,
    pub save: Option<String>,
}

#[cfg(feature = "media")]
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepared {
    pub modules: Vec<gatekit_packages::storage::Module>,
    pub physical: Option<Vec<gatekit_packages::storage::Physical>>,
    pub catalog_digest: Option<String>,
    #[serde(skip)]
    pub catalog: Vec<gatekit_packages::resources::Index>,
    pub archives: std::collections::BTreeMap<String, PathBuf>,
    pub native: Option<media::NativeView>,
    pub choices: Vec<gatekit_packages::resources::Decision>,
    pub outputs: std::collections::BTreeMap<String, Vec<gatekit_packages::resources::Operation>>,
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub startup: Startup,
    pub session: String,
    pub exe: PathBuf,
    pub state: PathBuf,
    pub mods: PathBuf,
    pub selected: Vec<(String, String)>,
    pub locale: String,
    pub priority: Vec<String>,
    pub container_sid: Option<String>,
    /// Derived locally after checking the image. A launch file cannot assert compatibility.
    #[serde(skip)]
    runtime_build: Option<u32>,
    #[serde(skip)]
    _routes: Vec<fs::File>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Ready {
    pub session: String,
    pub pid: u32,
    pub achievements_status: String,
    pub loaded: Vec<String>,
    pub sha256: Vec<String>,
    pub errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_error: Option<String>,
    #[serde(default)]
    pub sdl_entry_unix_us: u64,
    #[serde(default)]
    pub first_poll_unix_us: u64,
}

impl Ready {
    pub fn verify(&self, pid: u32, session: &str, selected: &[(String, String)]) -> io::Result<()> {
        if self.session != session || self.pid != pid {
            return Err(fail(
                "GateKit reported a different process. No other process was selected.",
            ));
        }
        if let Some(message) = &self.startup_error {
            return Err(fail(message));
        }
        if self.loaded.len() != self.sha256.len()
            || !self
                .loaded
                .iter()
                .zip(&self.sha256)
                .eq(selected.iter().map(|(id, sum)| (id, sum)))
        {
            return Err(fail(&format!(
                "GateKit loaded packages or digests differ from the approved launch plan. Loaded {:?}. {}",
                self.loaded,
                self.errors.join(". ")
            )));
        }
        Ok(())
    }
}
impl Plan {
    /// Build the controller's plan while pinning both private directory routes.
    pub fn new(
        exe: PathBuf,
        state: PathBuf,
        mods: PathBuf,
        startup: Startup,
        selected: Vec<(String, String)>,
        priority: Vec<String>,
        container_sid: Option<String>,
    ) -> io::Result<Self> {
        use std::hash::{BuildHasher, RandomState};
        let mut routes = hold_route(&state)?;
        routes.extend(hold_route(&mods)?);
        let session = format!(
            "{:016x}{:016x}",
            RandomState::new().hash_one(0u64),
            RandomState::new().hash_one(1u64)
        );
        Ok(Self {
            startup,
            selected,
            priority,
            container_sid,
            session,
            exe,
            state,
            mods,
            locale: "en".into(),
            runtime_build: None,
            _routes: routes,
        })
    }
    pub fn runtime_build(&self) -> Option<u32> {
        self.runtime_build
    }

    pub fn verify_image(&mut self) -> io::Result<()> {
        self.runtime_build = None;
        self.runtime_build = Some(verify_renderer(&self.exe)?);
        Ok(())
    }

    pub fn file(&self) -> PathBuf {
        self.state.join(format!("{}.plan", self.session))
    }
    pub fn report(&self) -> PathBuf {
        self.file().with_extension("ready")
    }
    pub fn catalog_file(&self) -> PathBuf {
        self.file().with_extension("resources")
    }
    pub fn read() -> io::Result<Self> {
        Self::read_with(Self::verify_image)
    }

    /// The media DLL can bind checked imports without knowing engine offsets.
    /// Host always uses read() and requires an exact adapter match.
    #[cfg(feature = "media")]
    pub fn read_media() -> io::Result<Self> {
        Self::read_with(|plan| {
            if plan.container_sid.is_none() || !plan.selected.is_empty() {
                return Err(fail("Expected a private media-only plan"));
            }
            let game = plan
                .exe
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| fail("Missing private media directory"))?;
            let base = media::Base::read(game)?;
            base.check_renderer(&plan.exe)?;
            plan.runtime_build = base.build;
            Ok(())
        })
    }

    fn read_with(check_image: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<Self> {
        let file =
            PathBuf::from(env::var_os("GATEKIT_PLAN").ok_or_else(|| fail("Missing Player plan"))?);
        let mut routes = hold_route(
            file.parent()
                .ok_or_else(|| fail("Missing plan directory"))?,
        )?;
        let mut input = fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&file)?;
        validate_private_handle(&input, &file)?;
        if input.metadata()?.len() > 4 << 20 {
            return Err(fail("Oversized launch plan"));
        }
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes)?;
        let mut plan: Self = serde_json::from_slice(&bytes)?;
        let current = env::current_exe()?;
        let bin = plan
            .exe
            .parent()
            .ok_or_else(|| fail("Missing Player binary path"))?;
        routes.extend(hold_route(bin)?);
        // Two private installations can hard-link the same executable. Match
        // the route used to start this process as well as the file identity.
        if plan.session.len() != 32
            || plan.container_sid != current_sid()?
            || !plan.session.bytes().all(|c| c.is_ascii_hexdigit())
            || env::var("GATEKIT_SESSION").ok().as_ref() != Some(&plan.session)
            || !plan.state.is_absolute()
            || !plan.mods.is_absolute()
            || plan.file() != file
            || !same_file::is_same_file(&plan.exe, &current)?
            || resolve(&plan.exe)? != resolve(&current)?
        {
            return Err(fail("Player identity mismatch"));
        }
        routes.extend(hold_route(&plan.mods)?);
        plan._routes = routes;
        if let Some(root) = env::var_os("GATEKIT_PROFILE") {
            let root = resolve(Path::new(&root))?;
            if plan.container_sid.is_some() {
                let base = root
                    .parent()
                    .and_then(Path::parent)
                    .ok_or_else(|| fail("Missing private installation directory"))?;
                if root != base.join("GameView/Workspace")
                    || resolve(&plan.mods)? != base.join("Code/GateKitMods")
                {
                    return Err(fail("Unexpected container paths"));
                }
            }
            if resolve(&plan.state)? != root.join("GateKit/Player")
                || resolve(bin)? != root.join("Game/bin")
            {
                return Err(fail("Player profile mismatch"));
            }
        } else if plan.container_sid.is_some() || plan.state.ends_with("GateKit/Player") {
            return Err(fail("Missing private Player profile"));
        }
        if is_sdl_fixture(&plan.exe) {
            // The debug SDL harness explicitly simulates the reference package graph.
            plan.runtime_build = Some(BUILD);
        } else {
            check_image(&mut plan)?;
        }
        #[cfg(feature = "packages")]
        if let Some(expected) = &plan.startup.resources.catalog_digest {
            use sha2::{Digest, Sha256};
            let mut input = packages::source::regular(&plan.catalog_file())?;
            if input.metadata()?.len() > 128 << 20 {
                return Err(fail("Oversized native resource index"));
            }
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes)?;
            if format!("{:x}", Sha256::digest(&bytes)) != *expected {
                return Err(fail("Native resource index changed after preparation"));
            }
            plan.startup.resources.catalog = gatekit_packages::cbor::decode(&bytes)?;
        }
        Ok(plan)
    }
    pub fn confirmed(&self, pid: u32) -> io::Result<Ready> {
        let ready: Ready = serde_json::from_slice(&fs::read(self.report())?)?;
        ready.verify(pid, &self.session, &self.selected)?;
        Ok(ready)
    }
}
