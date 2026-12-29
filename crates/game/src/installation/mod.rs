//! Installation identity and the verified images required for private media.
mod assets;
mod discovery;
pub(crate) mod integrity;
#[cfg(feature = "portraits")]
pub(crate) use integrity::Cache as RetailCache;
pub(crate) use integrity::read_resource;
mod refresh;
pub(crate) mod relink;
#[cfg(test)]
mod tests;

#[cfg(test)]
use assets::data_usage;
pub use assets::{data, protect, remove_data};
pub(crate) use assets::{data_sizes, prepare_index, retire_splash};
pub use discovery::discover;
pub(crate) use refresh::create_with_media;
pub use refresh::{create, refresh};

use crate::{checked, digest, fail, profile, validate_writable_file};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) use gatekit_session::media::{Base, Images, RECORD};
pub use gatekit_session::media::{admitted, stock_images};

/// Search only direct children of the installation bin and an explicitly
/// selected backup directory. A name never authorizes a different digest.
pub(crate) fn original(bin: &Path, name: &str, expected: &str) -> io::Result<PathBuf> {
    let primary = bin.join(name);
    if primary.try_exists()? && checked(&primary)?.is_file() && digest(&primary)? == expected {
        return Ok(primary);
    }
    if name.ends_with(".dll") {
        if let Some(found) = backup(bin, expected)? {
            return Ok(found);
        }
        if let Some(folder) = std::env::var_os("GATEKIT_ORIGINAL_BIN") {
            let folder = PathBuf::from(folder);
            if !folder.is_absolute() {
                return Err(fail("GATEKIT_ORIGINAL_BIN must be an absolute path"));
            }
            if let Some(found) = backup(&profile::resolve(&folder)?, expected)? {
                return Ok(found);
            }
        }
    }
    Err(fail(&format!(
        "Missing verified stock original {name} (SHA-256 {expected}). Check the installation or supply the original DLLs in GATEKIT_ORIGINAL_BIN."
    )))
}

fn backup(folder: &Path, expected: &str) -> io::Result<Option<PathBuf>> {
    checked(folder)?;
    for item in fs::read_dir(folder)? {
        let entry = item?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = checked(&path) else { continue };
        if meta.len() == 0 || meta.len() > 128 * 1024 * 1024 {
            continue;
        }
        let Ok(_pin) = crate::profile_shot::pin(&path, false) else {
            continue;
        };
        if crate::validate_private_handle(&_pin, &path).is_ok()
            && digest(&path).is_ok_and(|hash| hash == expected)
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn scan(source: &Path, local_view: bool) -> io::Result<Base> {
    let source = profile::resolve(source)?;
    let bin = source.join("bin");
    checked(&bin).map_err(|e| fail(&format!("Invalid BG3 bin directory: {e}")))?;
    let marker =
        |path: PathBuf| -> io::Result<bool> { Ok(path.try_exists()? && checked(&path)?.is_file()) };
    let gog = marker(source.join("goggame-1456460669.info"))? || marker(bin.join("Galaxy64.dll"))?;
    let mut bin_hashes = Images::new();
    let stock = stock_images();
    for (name, expected) in &stock {
        if !local_view {
            original(&bin, name, expected)?;
            bin_hashes.insert(name.clone(), expected.clone());
            continue;
        }
        let path = bin.join(name);
        if !path.try_exists()? && !matches!(name.as_str(), "bg3.exe" | "bg3_dx11.exe") {
            continue;
        }
        checked(&path).map_err(|e| fail(&format!("Invalid BG3 bin/{name}: {e}")))?;
        bin_hashes.insert(name.clone(), digest(&path)?);
    }
    let build = (bin_hashes == stock).then_some(crate::player::BUILD);
    if gog && build.is_none() && bin.join("Galaxy64.dll").try_exists()? {
        let path = bin.join("Galaxy64.dll");
        checked(&path)?;
        bin_hashes.insert("Galaxy64.dll".into(), digest(&path)?);
    }
    let archives = assets::scan(&source, build)?;
    let store = if gog {
        "gog"
    } else if marker(bin.join("steam_api64.dll"))? {
        "steam"
    } else {
        "local"
    };
    Ok(Base {
        source,
        store: store.to_owned(),
        build,
        bin: bin_hashes,
        archives,
        shared_media: false,
    })
}

// Accept a stock language choice only when the selected locale is installed.
// Never bring unrelated loose settings or path references into a profile.
fn language_name(data: &Path) -> io::Result<Option<&'static str>> {
    use std::io::Read;
    let source = data.join("Localization/language.lsx");
    if !source.try_exists()? {
        return Ok(None);
    }
    profile::resolve(&source)?;
    let file = crate::profile_shot::pin(&source, false)?;
    let invalid = || fail("Unexpected stock language selection");
    let mut xml = String::new();
    file.take(65537).read_to_string(&mut xml)?;
    if xml.len() > 65536 {
        return Err(invalid());
    }
    let doc = roxmltree::Document::parse(&xml).map_err(|_| invalid())?;
    let mut entries = doc.descendants().filter(|entry| {
        entry.attribute("id") == Some("ConfigEntry")
            && entry.children().any(|n| {
                n.attribute("id") == Some("MapKey") && n.attribute("value") == Some("Language")
            })
    });
    let name = entries
        .next()
        .and_then(|entry| {
            entry
                .children()
                .find(|n| n.attribute("id") == Some("Value"))?
                .attribute("value")
        })
        .ok_or_else(invalid)?;
    if entries.next().is_some() {
        return Err(invalid());
    }
    let locale = gatekit_i18n::locale_for_game(name).ok_or_else(invalid)?;
    Ok(gatekit_i18n::bg3_language(locale))
}

pub(crate) fn active_locale(data: &Path) -> io::Result<&'static str> {
    Ok(language_name(data)?
        .and_then(gatekit_i18n::locale_for_game)
        .unwrap_or("en"))
}

/// A private language survives store updates. Before the first launch the
/// profile inherits its installation's language.
pub(crate) fn profile_locale(root: &Path, stock: &Path) -> io::Result<&'static str> {
    if let Some(view) = crate::profiles::existing_view(root)? {
        let data = view.join("Game/Data");
        if data.join("Localization/language.lsx").try_exists()? {
            return active_locale(&data);
        }
    }
    active_locale(stock)
}

pub fn game_language(root: &Path, tag: Option<&str>) -> io::Result<Value> {
    let stock = profile::verify(root)?.join("Data");
    if let Some(tag) = tag {
        let name =
            gatekit_i18n::bg3_language(tag).ok_or_else(|| fail("Unsupported game language"))?;
        let access = crate::profiles::Access::lock(root)?;
        let view = access
            .view
            .as_deref()
            .ok_or_else(|| fail("Launch this profile once before setting its game language"))?;
        let base = Base::read(&view.join("Game"))?;
        let data = view.join("Game/Data");
        let file = data.join("Localization/language.lsx");
        let xml = language_xml(name, &base.archives)?;
        profile::resolve(file.parent().unwrap())?;
        if file.try_exists()? {
            validate_writable_file(&file)?;
            if language(&data, &base.archives)?.as_deref() != Some(fs::read(&file)?.as_slice()) {
                return Err(fail("Unrecognized private language settings"));
            }
        }
        // Keep interrupted writes outside BG3's enumerated Data tree.
        let stage = view
            .join("GateKit")
            .join(format!("language-{}.tmp", profile::unique()?));
        profile::resolve(stage.parent().unwrap())?;
        crate::packages::write_new(&stage, |file| std::io::Write::write_all(file, &xml))?;
        if let Err(e) = fs::rename(&stage, &file) {
            let _ = fs::remove_file(stage);
            return Err(e);
        }
        return Ok(json!({"locale":active_locale(&data)?}));
    }
    Ok(json!({"locale":profile_locale(root,&stock)?}))
}

fn language(data: &Path, archives: &BTreeMap<String, (u64, u64)>) -> io::Result<Option<Vec<u8>>> {
    let Some(name) = language_name(data)? else {
        return Ok(None);
    };
    language_xml(name, archives).map(Some)
}

fn language_xml(name: &str, archives: &BTreeMap<String, (u64, u64)>) -> io::Result<Vec<u8>> {
    if name != "English" && !archives.contains_key(&format!("Localization/{name}/{name}.pak")) {
        return Err(fail("Selected language archive is missing"));
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<save><header version="2" time="1534250670"/><version major="3" minor="6" revision="0" build="3"/>
<region id="Config"><node id="root"><children><node id="ConfigEntry">
<attribute id="MapKey" value="Language" type="22"/>
<attribute id="Type" value="1" type="5"/>
<attribute id="Value" value="{name}" type="20"/>
</node></children></node></region></save>
"#
    )
    .into_bytes())
}

/// Updating a profile must not silently switch it to another installation.
pub fn source(root: &Path) -> io::Result<PathBuf> {
    Ok(Base::read(&root.join("Game"))?.source)
}

/// A workspace pin describes the two renderers together. Never infer a
/// Steam build from a file version, a store marker or just one renderer.
pub fn profile_build(root: &Path) -> io::Result<Option<u32>> {
    let record = root.join("shared-install.txt");
    if !record.try_exists()? {
        return Ok(None);
    }
    let _pin = crate::profile_shot::pin(&record, false)?;
    crate::validate_private_handle(&_pin, &record)?;
    let stock = stock_images();
    let receipt = fs::read_to_string(record)?;
    if !receipt
        .lines()
        .skip(2)
        .eq(["bg3_dx11.exe", "bg3.exe"].map(|n| stock[n].as_str()))
    {
        return Ok(None);
    }
    profile::verify(root)?;
    Ok(Some(crate::player::BUILD))
}

pub fn profile_info(root: &Path) -> io::Result<Value> {
    inspect(&profile::verify(root)?)
}

/// Check structure independently of the exact hashes needed by Player.
fn validate_game(base: &Base) -> io::Result<()> {
    use std::io::Read;
    let bin = base.source.join("bin");
    for name in ["bg3.exe", "bg3_dx11.exe", "SDL2.dll"] {
        let file = crate::profile_shot::pin(&bin.join(name), false)
            .map_err(|e| fail(&format!("Missing or inaccessible {name}: {e}")))?;
        gatekit_binary::pe::PeFile::from_reader(file)
            .map_err(|e| fail(&format!("Invalid BG3 image {name}: {e}")))?;
    }
    let mut file = crate::profile_shot::pin(&base.source.join("Data/Game.pak"), false)?;
    let mut header = [0; 40];
    file.read_exact(&mut header)
        .map_err(|_| fail("Truncated Data/Game.pak"))?;
    if &header[..4] != b"LSPK" {
        return Err(fail("Invalid Data/Game.pak"));
    }
    if header[4..8] == 18u32.to_le_bytes() {
        let offset = u64::from_le_bytes(header[8..16].try_into().unwrap());
        let size = u32::from_le_bytes(header[16..20].try_into().unwrap());
        if offset < 40 || size < 8 || offset.saturating_add(size.into()) > file.metadata()?.len() {
            return Err(fail("Invalid Data/Game.pak index extent"));
        }
    }
    Ok(())
}

/// Selection reports actual files even when an original DLL is available
/// for staging. Only the private copy may use the verified replacement.
fn assess(source: &Path) -> io::Result<(Base, Vec<String>)> {
    let base = scan(source, true)?;
    validate_game(&base)?;
    let stock = stock_images();
    let bin = base.source.join("bin");
    // A backup DLL cannot fix a renderer mismatch. Avoid searching the
    // entire directory for each missing library in a different edition.
    let renderers = ["bg3.exe", "bg3_dx11.exe"]
        .iter()
        .all(|&name| base.bin.get(name) == stock.get(name));
    let missing: Vec<_> = stock
        .iter()
        .filter_map(|(name, expected)| {
            if base.bin.get(name) == Some(expected)
                || renderers && name.ends_with(".dll") && original(&bin, name, expected).is_ok()
            {
                return None;
            }
            Some(name.clone())
        })
        .collect();
    if missing.is_empty() && base.build.is_none() {
        assets::scan(&base.source, Some(crate::player::BUILD))?;
    }
    Ok((base, missing))
}

pub(crate) fn media_base(source: &Path) -> io::Result<Base> {
    let (base, missing) = assess(source)?;
    prepare_media(base, &missing)
}

fn prepare_media(mut base: Base, missing: &[String]) -> io::Result<Base> {
    if missing.is_empty() && base.build.is_none() {
        // Reconstruct a verified private bin from the located original DLLs.
        base = scan(&base.source, false)?;
    } else if !base.supports_media() {
        return Err(fail(&format!(
            "Private media requires the original supporting libraries: {}",
            missing.join(", ")
        )));
    }
    base.shared_media = true;
    Ok(base)
}

pub fn inspect(source: &Path) -> io::Result<Value> {
    let (base, missing) = assess(source)?;
    Ok(status(&base, &missing))
}

fn status(base: &Base, missing: &[String]) -> Value {
    let stock = stock_images();
    let matches = |name: &str| base.bin.get(name) == stock.get(name);
    let mismatched: Vec<_> = stock.keys().filter(|name| !matches(name)).collect();
    let vulkan = matches("bg3.exe");
    let dx11 = matches("bg3_dx11.exe");
    let build = (vulkan && dx11).then_some(crate::player::BUILD);
    json!({
        "source": base.source, "store": base.store, "build": build,
        "reference_build": crate::player::BUILD,
        "verification": if base.build.is_some() {"stock-bin"} else {"unknown"},
        "mismatched_images": mismatched, "unavailable_images": missing,
        "capabilities": {
            "private_profiles": true, "window_capture": true,
            "isolated_launch": missing.is_empty() || base.supports_media(),
            "host": missing.is_empty(), "deployment": missing.is_empty(),
            "vulkan_verified": vulkan, "dx11_verified": dx11,
            "sdl_verified": matches("SDL2.dll"),
            "stock_bin_verified": base.build.is_some(),
            "research": "check the executable SHA-256 against the selected research target"
        },
        "bin": base.bin, "archives": base.archives.len(),
        "shared_bytes": base.archives.values().map(|(size,_)| size).sum::<u64>(),
    })
}
