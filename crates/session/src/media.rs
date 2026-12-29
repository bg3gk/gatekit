//! Immutable installation metadata consumed by a private renderer.
use crate::{checked, digest, fail, resolve, validate_writable_file};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

mod reader;
mod startup;
pub use reader::bind_archives;
pub use startup::configure_startup;

/// The launch worker keeps the validated sources pinned until the reader
/// has acquired the same files. The order is the native enumeration order.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeView {
    pub mods: PathBuf,
    pub archives: Vec<NativeArchive>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeArchive {
    owner: String,
    source: PathBuf,
    alias: String,
    bink: bool,
    volume: u64,
    file: [u8; 16],
    length: u64,
}

impl NativeArchive {
    /// Call while holding the GKM validated against its resolved index.
    pub fn new(owner: &str, source: &Path, alias: &str, bink: bool) -> io::Result<Self> {
        let pinned = crate::pin(source, false)?;
        let (volume, file, length) = identity(&pinned, source, bink)?;
        let archive = Self {
            owner: owner.into(),
            source: source.into(),
            alias: alias.into(),
            bink,
            volume,
            file,
            length,
        };
        archive.validate_names()?;
        Ok(archive)
    }

    fn validate_names(&self) -> io::Result<()> {
        gatekit_packages::id(&self.owner)?;
        gatekit_packages::path::component(&self.alias)?;
        gatekit_packages::path::component(
            self.source
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| fail("Invalid GKM filename"))?,
        )?;
        if !self.alias.is_ascii()
            || !Path::new(&self.alias)
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("pak"))
            || !self.source.is_absolute()
            || !self
                .source
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("gkm"))
        {
            return Err(fail("Invalid GKM source or virtual PAK filename"));
        }
        Ok(())
    }
}

fn identity(mut input: &fs::File, path: &Path, bink: bool) -> io::Result<(u64, [u8; 16], u64)> {
    use std::{io::Read, os::windows::io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    crate::validate_private_handle(input, path)?;
    let mut info = FILE_ID_INFO::default();
    // The pinned handle and ID buffer are live throughout this synchronous query.
    if unsafe {
        GetFileInformationByHandleEx(
            input.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut h = [0; 40];
    input.read_exact(&mut h)?;
    if h[..8] != *b"LSPK\x12\0\0\0" || h[20] & 4 != 0 || h[38..] != [1, 0] || bink && h[20] & 2 == 0
    {
        return Err(fail(
            "Native projection requires a single non-solid LSPK v18 and flag 2 for direct video",
        ));
    }
    Ok((
        info.VolumeSerialNumber,
        info.FileId.Identifier,
        input.metadata()?.len(),
    ))
}

pub const RECORD: &str = ".gatekit-base.json";

pub type Images = BTreeMap<String, String>;
pub fn stock_images() -> Images {
    crate::STOCK_BIN
        .lines()
        .map(|line| {
            let (sha, name) = line.split_once(' ').expect("stock-bin manifest entry");
            (name.to_owned(), sha.to_owned())
        })
        .collect()
}

// Steam 1086941 depots 8253106406752983615 and 9107361107911897782.
// The Toolkit depot and unlisted files in Data are deliberately not part of the game.
pub const ARCHIVES: &str = include_str!("../fixtures/stock-data.txt");
pub fn patch(name: &str) -> bool {
    let Some((major, minor)) = name
        .strip_prefix("Patch")
        .and_then(|s| s.strip_suffix(".pak"))
        .and_then(|s| s.split_once("_HotFix"))
    else {
        return false;
    };
    [major, minor]
        .iter()
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

pub fn locales() -> impl Iterator<Item = String> {
    gatekit_i18n::BG3_LANGUAGES
        .into_iter()
        .filter(|(name, _)| *name != "English")
        .flat_map(|(name, _)| {
            let data = matches!(
                name,
                "Chinese" | "ChineseTraditional" | "Japanese" | "Korean"
            )
            .then(|| format!("Localization/{name}/{name}Data.pak"));
            std::iter::once(format!("Localization/{name}/{name}.pak")).chain(data)
        })
}

pub fn admitted(name: &str) -> bool {
    ARCHIVES.lines().any(|n| n == name) || patch(name) || locales().any(|n| n == name)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Base {
    pub source: PathBuf,
    pub store: String,
    pub build: Option<u32>,
    pub bin: Images,
    pub archives: BTreeMap<String, (u64, u64)>,
    pub shared_media: bool,
}

impl Base {
    /// Only the two game images and SDL may vary for the media-only adapter.
    /// Keep the private bin allowlist and verified codec even on another build.
    pub fn supports_media(&self) -> bool {
        let stock = stock_images();
        self.bin.len() == stock.len()
            && stock.iter().all(|(name, expected)| {
                self.bin.get(name).is_some_and(|hash| {
                    hash == expected
                        || matches!(name.as_str(), "bg3.exe" | "bg3_dx11.exe" | "SDL2.dll")
                            && hash.len() == 64
                            && hash.bytes().all(|b| b.is_ascii_hexdigit())
                })
            })
    }

    /// Validate this particular pinned renderer and its SDL, independently of
    /// whether Host has an adapter for their build.
    pub fn check_renderer(&self, path: &Path) -> io::Result<()> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if !self.shared_media
            || !matches!(name, "bg3.exe" | "bg3_dx11.exe")
            || self.bin.get(name) != Some(&digest(path)?)
            || self.bin.get("SDL2.dll") != Some(&digest(&path.with_file_name("SDL2.dll"))?)
        {
            return Err(fail(
                "Private renderer or SDL differs from the selected installation",
            ));
        }
        Ok(())
    }

    pub fn read(game: &Path) -> io::Result<Self> {
        let game = resolve(game)?;
        let data = game.join("Data");
        if !checked(&data)?.is_dir() {
            return Err(fail("Expected a private Game/Data directory"));
        }
        let path = game.join(RECORD);
        if !path.try_exists()? {
            return Err(fail(
                "Missing private game base. Create a GateKit profile and import the desired saves.",
            ));
        }
        validate_writable_file(&path)?;
        let base: Self = serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)?;
        let allowed = stock_images();
        if !base.source.is_absolute()
            || base.shared_media && !base.supports_media()
            || !base.bin.contains_key("bg3.exe")
            || !base.bin.contains_key("bg3_dx11.exe")
            || base
                .bin
                .keys()
                .any(|n| !allowed.contains_key(n) && n != "Galaxy64.dll")
            || !base.archives.contains_key("Game.pak")
            || base.archives.keys().any(|name| !admitted(name))
            || base
                .build
                .is_some_and(|n| n != crate::BUILD || base.bin != allowed)
        {
            return Err(fail("Invalid private game base"));
        }
        Ok(base)
    }

    pub fn check_source(&self, install: &Path) -> io::Result<()> {
        if self.source != install {
            return Err(fail(
                "Profile installation path changed. Refresh the profile.",
            ));
        }
        if self.build.is_none() {
            for (name, sha) in &self.bin {
                let file = install.join("bin").join(name);
                checked(&file)?;
                if digest(&file)? != *sha {
                    return Err(fail(&format!(
                        "Trusted local image changed: {name}. Verify and refresh the profile."
                    )));
                }
            }
        }
        Ok(())
    }
}
