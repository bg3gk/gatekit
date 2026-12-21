//! A provider badge describes a selected component or a loaded module. Files
//! excluded from the original installation never influence profile badges.
use crate::catalog::Profile;
use gatekit_binary::pe::PeFile;
use gatekit_game::{self as game, appcontainer::Container, installation, player};
use serde_json::{Value, json};
use std::io::{Cursor, Read, Seek};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

// Read only the version resource. The same parser handles installed images
// and archived DLLs without loading code or writing files during inspection.
fn version_resource(pe: &mut PeFile<impl Read + Seek>) -> Option<Vec<u8>> {
    const DIRECTORY: u32 = 1 << 31;
    let resource = *pe.info.directories.get(2)?;
    let mut offset = 0u32;
    // RT_VERSION, VS_VERSION_INFO, then the first numeric language.
    for id in [Some(16), Some(1), None] {
        let start = offset.checked_add(16)?;
        if start > resource.size {
            return None;
        }
        let base = u64::from(resource.address);
        let header = pe.read_rva(base + u64::from(offset), 16).ok()?;
        let named = u32::from(word(&header, 12)?);
        let count = u32::from(word(&header, 14)?);
        let first = start.checked_add(named * 8)?;
        if first.checked_add(count * 8)? > resource.size {
            return None;
        }
        let entries = pe
            .read_rva(base + u64::from(first), count as usize * 8)
            .ok()?;
        let entry = entries
            .as_chunks::<8>()
            .0
            .iter()
            .find(|&e| id.is_none_or(|n| dword(e, 0) == Some(n)))?;
        let target = dword(entry, 4)?;
        if (target & DIRECTORY != 0) != id.is_some() {
            return None;
        }
        offset = target & !DIRECTORY;
    }
    if offset.checked_add(16)? > resource.size {
        return None;
    }
    let data = pe
        .read_rva(u64::from(resource.address) + u64::from(offset), 16)
        .ok()?;
    let size = dword(&data, 4)?;
    if size > 1 << 20 {
        return None;
    }
    pe.read_rva(u64::from(dword(&data, 0)?), size as usize).ok()
}

fn word(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn dword(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

struct VersionBlock<'a> {
    key: String,
    value: &'a [u8],
    children: &'a [u8],
}

impl<'a> VersionBlock<'a> {
    // wLength counts bytes, while text wValueLength counts UTF-16 units.
    // Both the value and the child sequence start at DWORD boundaries.
    fn read(bytes: &'a [u8]) -> Option<Self> {
        let block = bytes.get(..usize::from(word(bytes, 0)?))?;
        let units = usize::from(word(block, 2)?);
        let width = match word(block, 4)? {
            0 => 1,
            1 => 2,
            _ => return None,
        };
        let end = block
            .get(6..)?
            .as_chunks::<2>()
            .0
            .iter()
            .position(|v| *v == [0, 0])?;
        let key = wide(&block[6..6 + end * 2])?;
        let start = (8 + end * 2).next_multiple_of(4);
        let stop = start + units * width;
        Some(Self {
            key,
            value: block.get(start..stop)?,
            children: block.get(stop.next_multiple_of(4)..).unwrap_or_default(),
        })
    }
    fn children(&self) -> impl Iterator<Item = Self> {
        let mut bytes = self.children;
        std::iter::from_fn(move || {
            let child = Self::read(bytes)?;
            let size = usize::from(word(bytes, 0)?);
            bytes = bytes.get(size.next_multiple_of(4)..).unwrap_or_default();
            Some(child)
        })
    }
    fn file_version(&self) -> Option<String> {
        if self.value.len() < 52 || dword(self.value, 0)? != 0xfeef04bd {
            return None;
        }
        let (hi, lo) = (dword(self.value, 8)?, dword(self.value, 12)?);
        (hi != 0 || lo != 0)
            .then(|| format!("{}.{}.{}.{}", hi >> 16, hi & 65535, lo >> 16, lo & 65535))
    }
    fn provider(&self) -> Option<&'static str> {
        let strings = self.children().find(|b| b.key == "StringFileInfo")?;
        for table in strings.children().take(16) {
            if table.key.len() != 8 || !table.key.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            for field in table.children() {
                if matches!(field.key.as_str(), "ProductName" | "FileDescription")
                    && field.value.len() <= 512
                    && let Some(value) = wide(field.value)
                    && let Some(name) = provider(value.trim_end_matches('\0'))
                {
                    return Some(name);
                }
            }
        }
        None
    }
}

fn wide(bytes: &[u8]) -> Option<String> {
    let (pairs, tail) = bytes.as_chunks::<2>();
    if !tail.is_empty() {
        return None;
    }
    char::decode_utf16(pairs.iter().copied().map(u16::from_le_bytes))
        .collect::<Result<_, _>>()
        .ok()
}

fn provider(value: &str) -> Option<&'static str> {
    // A compatibility plug-in may mention its loader in arbitrary strings.
    // Only match the complete declared product or description.
    match value.trim().to_ascii_lowercase().as_str() {
        "bg3 script extender"
        | "bg3 script extender dll"
        | "bg3scriptextender"
        | "baldur's gate 3 script extender"
        | "bg3gkse" => Some("SE"),
        "nativemodloader"
        | "native mod loader"
        | "bg3 native mod loader"
        | "baldur's gate 3 native mod loader" => Some("NML"),
        "ch4nkyys mod loader" => Some("Ch4nKyy"),
        _ => None,
    }
}
#[derive(Debug, PartialEq)]
struct Loader {
    provider: &'static str,
    version: Option<String>,
}

// Kassent's DLLPluginLoader exposes the Bink interface and names both the
// original library and its own log. Bink exports by themselves are stock.
fn nml_markers(data: &[u8]) -> bool {
    let mut original = false;
    let mut log = false;
    for value in data.split(|&byte| byte == 0) {
        original |= value == b"bink2w64_original.dll";
        log |= value == b"NativeModLoader.log";
        if original && log {
            return true;
        }
    }
    false
}

fn identify(path: &Path) -> Option<Loader> {
    if !dll(path) || !game::checked(path).ok()?.is_file() {
        return None;
    }
    identify_image(PeFile::open(path).ok()?)
}

fn identify_image(mut pe: PeFile<impl Read + Seek>) -> Option<Loader> {
    let bytes = version_resource(&mut pe);
    let info = bytes
        .as_deref()
        .and_then(VersionBlock::read)
        .filter(|b| b.key == "VS_VERSION_INFO");
    let provider = info.as_ref().and_then(VersionBlock::provider).or_else(|| {
        let exports = pe.exports().ok()?;
        let exports_name = |name: &str| exports.iter().flat_map(|s| &s.names).any(|s| s == name);
        if exports_name("BG3SE_Init") {
            return Some("SE");
        }
        if !exports_name("BinkOpen") || !exports_name("BinkClose") {
            return None;
        }
        let section = pe
            .info
            .sections
            .iter()
            .find(|s| s.name == ".rdata" && s.raw_size <= 4 << 20)?;
        let data = pe
            .read_rva(
                section.rva as u64,
                section.raw_size.min(section.virtual_size) as usize,
            )
            .ok()?;
        nml_markers(&data).then_some("NML")
    })?;
    Some(Loader {
        provider,
        version: info.and_then(|v| v.file_version()),
    })
}
fn dll(path: &Path) -> bool {
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("dll"))
}
fn listing(dir: &Path) -> io::Result<Vec<PathBuf>> {
    if !dir.try_exists()? {
        return Ok(vec![]);
    }
    game::profile::resolve(dir)?;
    let mut items = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()?;
    items.sort();
    Ok(items)
}

#[derive(Default)]
struct Inventory {
    badges: BTreeSet<&'static str>,
    changes: Vec<String>,
    disabled: Vec<String>,
    loaders: Vec<Value>,
    packages: Option<(usize, usize)>,
}
impl Inventory {
    fn package_loaders(&mut self, package: &game::packages::Package, enabled: bool) {
        let state = if enabled { "enabled" } else { "disabled" };
        let mut archive = None;
        for (dest, origin) in &package.manifest.deploy {
            if !dest.starts_with("bin/") || !dll(Path::new(dest)) {
                continue;
            }
            if package.root.is_dir() {
                self.inspect(&package.root.join(origin), state);
                continue;
            }
            let Ok(pin) = archive.get_or_insert_with(|| game::packages::pin(package)) else {
                return;
            };
            if let Ok(bytes) = pin.member(origin, 256 << 20)
                && let Ok(pe) = PeFile::from_reader(Cursor::new(bytes))
                && let Some(loader) = identify_image(pe)
            {
                self.record(loader, &package.root, state, Some(origin));
            }
        }
    }
    fn inspect(&mut self, path: &Path, state: &str) -> bool {
        let Some(loader) = identify(path) else {
            return false;
        };
        self.record(loader, path, state, None);
        true
    }
    fn record(&mut self, loader: Loader, path: &Path, state: &str, member: Option<&str>) {
        if matches!(state, "profile" | "enabled" | "loaded") {
            self.badges.insert(loader.provider);
        }
        let mut entry =
            json!({"provider":loader.provider,"version":loader.version,"path":path,"state":state});
        if let Some(member) = member {
            entry["member"] = json!(member);
        }
        self.loaders.push(entry);
    }
    fn mods(&mut self, data: &Value) {
        for item in data["mods"].as_array().into_iter().flatten() {
            let enabled = item["enabled"] == true;
            let name = item["name"].as_str().unwrap_or("Unknown");
            if !enabled {
                self.disabled.push(format!("BG3: {name}"));
            } else {
                if item["kind"] == "pak" || item["kind"] == "override" {
                    self.badges.insert("BG3 Mods");
                } else {
                    self.badges.insert("Modified");
                }
                self.changes.push(format!("Enabled: {name}"));
            }
            // Resolve from the validated bundle root only. The display path for
            // single PAKs names a file, so only bundles with bin/ need inspection.
            if let Some(base) = item["path"].as_str() {
                for file in item["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if file.starts_with("bin/") && dll(Path::new(file)) {
                        let path = Path::new(base).join(file);
                        if !self.inspect(&path, if enabled { "enabled" } else { "disabled" })
                            && enabled
                        {
                            self.changes.push(format!("Unrecognized loader: {file}"));
                            self.badges.insert("Unknown");
                        }
                    }
                }
            }
        }
        for issue in data["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            self.badges.insert("Unknown");
            self.changes.push(issue.to_owned());
        }
    }
    fn packages(&mut self, root: &Path, vanilla: bool) {
        match game::packages::catalog(
            &root.join("GateKitMods"),
            &root.join("GateKit/Player"),
            player::BUILD,
        ) {
            Ok(cat) => {
                let enabled = cat.packages.len();
                self.packages = Some((
                    enabled + cat.disabled.len(),
                    if vanilla { 0 } else { enabled },
                ));
                for package in cat.packages {
                    let m = &package.manifest;
                    let name = format!("GateKit: {} {}", m.title, m.version);
                    if vanilla {
                        self.disabled.push(format!("{name} (runtime off)"));
                    } else {
                        self.changes.push(name);
                    }
                    self.package_loaders(&package, !vanilla);
                }
                for entry in cat.disabled {
                    let name = entry
                        .package
                        .map_or_else(|| entry.root.display().to_string(), |p| p.manifest.title);
                    self.disabled
                        .push(format!("GateKit: {name} ({})", entry.reason));
                }
            }
            Err(e) => {
                self.badges.insert("Unknown");
                self.changes.push(e.to_string());
            }
        }
    }
}

pub(crate) fn content_loaders(
    root: &Path,
    mods: &Value,
    packages: &game::packages::Catalog,
    vanilla: bool,
) -> io::Result<Vec<Value>> {
    let mut inv = Inventory::default();
    inv.mods(mods);
    for package in &packages.packages {
        inv.package_loaders(package, !vanilla);
    }
    for package in packages
        .disabled
        .iter()
        .filter_map(|item| item.package.as_ref())
    {
        inv.package_loaders(package, false);
    }
    if let Ok(view) = game::profiles::view(root) {
        binary_changes(&view.join("Game/bin"), false, false, &mut inv)?;
    }
    Ok(inv.loaders)
}

fn binary_changes(dir: &Path, source: bool, detail: bool, inv: &mut Inventory) -> io::Result<()> {
    let stock = installation::stock_images();
    for path in listing(dir)? {
        let name = path.file_name().unwrap().to_string_lossy();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".log") || lower.ends_with(".dmp") {
            continue;
        }
        if !source && matches!(lower.as_str(), "gatekit.dll" | "gatekitmedia.dll") {
            let runtime = game::profiles::home()?.join("Runtime").join(name.as_ref());
            if let Ok(expected) =
                game::profile::resolve(&runtime).and_then(|file| game::digest(&file))
                && game::checked(&path).is_ok_and(|m| m.is_file())
                && game::digest(&path).is_ok_and(|actual| actual == expected)
            {
                continue;
            }
        }
        if let Some(expected) = stock.get(name.as_ref()) {
            // The Bink proxy occupies a stock name. Keep catalog scans small and
            // check the rest of the stock DLLs on explicit profile inspection.
            if (lower != "bink2w64.dll" && (!detail || !dll(&path)))
                || (game::checked(&path).is_ok_and(|m| m.is_file() && m.len() <= 256 << 20)
                    && game::digest(&path).is_ok_and(|digest| digest == *expected))
            {
                continue;
            }
        }
        let loader = inv.inspect(&path, if source { "excluded" } else { "profile" });
        if source {
            inv.changes
                .push(format!("Excluded from installation: bin/{name}"));
        } else {
            if !loader {
                inv.badges
                    .insert(if dll(&path) { "Unknown" } else { "Modified" });
            }
            let reason = if loader {
                "loader"
            } else if stock.contains_key(name.as_ref()) {
                "changed binary"
            } else {
                "unrecognized"
            };
            inv.changes.push(format!("Profile bin/{name} ({reason})"));
        }
    }
    Ok(())
}

fn data_changes(dir: &Path, source: bool, inv: &mut Inventory) -> io::Result<()> {
    for path in listing(dir)? {
        let name = path.file_name().unwrap().to_string_lossy();
        if installation::admitted(&name) || matches!(name.as_ref(), "Localization" | "Video") {
            continue;
        }
        if source {
            inv.changes
                .push(format!("Excluded from installation: Data/{name}"));
        } else {
            inv.changes.push(format!("Profile override: Data/{name}"));
            inv.badges.insert("Modified");
        }
    }
    Ok(())
}

pub fn describe(
    root: &Path,
    ac: &Container,
    source: &Path,
    p: &Profile,
    out: &mut Value,
    detail: bool,
) -> io::Result<()> {
    let mut inv = Inventory::default();
    if !p.vanilla {
        inv.badges.insert("GateKit");
    }
    let status = &out["session"];
    let mut mods = None;
    let mut deployed = 0;
    let pid = status["pid"].as_u64();
    let loaded = pid.and_then(|n| game::incidents::loaded_modules(n as u32).ok());
    let mut overlay = "Unavailable";
    let mut media_loaded = false;
    if let Some(modules) = loaded.as_ref().and_then(Value::as_array) {
        overlay = "Not loaded";
        let stock = installation::stock_images();
        for m in modules {
            let name = m["name"].as_str().unwrap_or_default();
            if name.eq_ignore_ascii_case("GameOverlayRenderer64.dll") {
                overlay = "Loaded";
            }
            if name.eq_ignore_ascii_case("GateKitMedia.dll") {
                media_loaded = true;
            }
            if stock.contains_key(name) && !name.eq_ignore_ascii_case("bink2w64.dll") {
                continue;
            }
            // Toolhelp uses ordinary drive paths. Canonicalize only candidate
            // profile modules, without scanning the system or other profiles.
            if let Some(value) = m["path"].as_str() {
                let path = Path::new(value);
                let parent = root.to_string_lossy();
                if dll(path)
                    && path.starts_with(parent.strip_prefix(r"\\?\").unwrap_or(&parent))
                    && let Ok(local) = game::profile::resolve(path)
                    && local.starts_with(root)
                {
                    inv.inspect(&local, "loaded");
                }
            }
        }
    } else if pid.is_some() {
        overlay = "Unknown";
        inv.badges.insert("Unknown");
    }
    let view = ac.base().join("GameView/Workspace/Game");
    if detail {
        binary_changes(&source.join("bin"), true, true, &mut inv)?;
        data_changes(&source.join("Data"), true, &mut inv)?;
    }
    binary_changes(&view.join("bin"), false, detail, &mut inv)?;
    data_changes(&view.join("Data"), false, &mut inv)?;
    if status.is_null() {
        match game::content::list_mods(root) {
            Ok(data) => {
                if let Some(items) = data["mods"].as_array() {
                    mods = Some((
                        items.len(),
                        items.iter().filter(|m| m["enabled"] == true).count(),
                    ));
                }
                inv.mods(&data)
            }
            Err(e) => {
                inv.badges.insert("Unknown");
                inv.changes.push(e.to_string());
            }
        }
        inv.packages(root, p.vanilla);
    } else {
        for package in status["loaded"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            inv.badges.insert("GateKit");
            inv.changes
                .push(format!("Loaded GateKit package: {package}"));
        }
        for path in listing(&ac.player().join("Mods"))? {
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("pak"))
            {
                inv.badges.insert("BG3 Mods");
                deployed += 1;
                inv.changes.push(format!(
                    "Deployed: Mods/{}",
                    path.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    if inv.badges.is_empty() {
        inv.badges.insert("Vanilla");
    }
    // While BG3 owns the files, describe what we can actually observe.
    // A deployed PAK is not evidence the engine accepted every module in it.
    if let Some((total, enabled)) = mods {
        out["mod_count"] = json!(total);
        out["mod_enabled"] = json!(enabled);
    } else if pid.is_some() {
        out["mod_enabled"] = json!(deployed);
    }
    if let Some((total, enabled)) = inv.packages {
        out["package_count"] = json!(total);
        out["package_enabled"] = json!(enabled);
    } else if pid.is_some() {
        out["package_enabled"] = json!(out["session"]["loaded"].as_array().map(Vec::len));
    }
    out["badges"] = json!(inv.badges);
    out["changes"] = json!(inv.changes);
    out["disabled"] = json!(inv.disabled);
    out["loaders"] = json!(inv.loaders);
    out["overlay"] = json!(overlay);
    out["media_adapter"] = json!(if pid.is_some() {
        media_loaded
    } else {
        p.vanilla
    });
    if detail {
        out["modules"] = json!(loaded)
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../game/src/packages/tests/contract_image.rs"]
mod contract_image;

#[cfg(test)]
mod tests {
    use super::{Inventory, identify, provider};
    use serde_json::json;
    use std::path::Path;

    fn version_block(key: &str, value: &[u8], text: bool, children: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 6];
        let len = if text { value.len() / 2 } else { value.len() };
        bytes[2..4].copy_from_slice(&(len as u16).to_le_bytes());
        bytes[4] = u8::from(text);
        bytes.extend(key.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes.extend(value);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes.extend(children);
        let size = bytes.len() as u16;
        bytes[..2].copy_from_slice(&size.to_le_bytes());
        bytes
    }

    fn versioned_loader() -> Vec<u8> {
        let product = "Native Mod Loader\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let name = version_block("ProductName", &product, true, &[]);
        let table = version_block("040904b0", &[], true, &name);
        let strings = version_block("StringFileInfo", &[], true, &table);
        let mut fixed = [0; 52];
        fixed[..4].copy_from_slice(&0xfeef04bdu32.to_le_bytes());
        fixed[8..16].copy_from_slice(&[2, 0, 1, 0, 4, 0, 3, 0]);
        let version = version_block("VS_VERSION_INFO", &fixed, false, &strings);
        let mut resources = vec![0; 88];
        for (offset, id, target) in [
            (0, 16u32, 0x80000018u32),
            (24, 1, 0x80000030),
            (48, 0x409, 72),
        ] {
            resources[offset + 14] = 1;
            resources[offset + 16..offset + 20].copy_from_slice(&id.to_le_bytes());
            resources[offset + 20..offset + 24].copy_from_slice(&target.to_le_bytes());
        }
        resources[72..76].copy_from_slice(&0x2058u32.to_le_bytes());
        resources[76..80].copy_from_slice(&(version.len() as u32).to_le_bytes());
        resources.extend(version);
        let mut image = super::contract_image::dll_with_contracts(&resources);
        image[0x104] = 3;
        image[0x118..0x11c].copy_from_slice(&0x2000u32.to_le_bytes());
        image[0x11c..0x120].copy_from_slice(&(resources.len() as u32).to_le_bytes());
        image
    }

    #[test]
    fn archived_loaders_match_loose_without_extracting_dlls() -> std::io::Result<()> {
        use gatekit_game::{packages, profile};
        use std::fs;
        let root =
            profile::resolve(std::env::current_exe()?.parent().unwrap())?.join(profile::unique()?);
        fs::create_dir(&root)?;
        let loose = root.join("Test_Loader");
        fs::create_dir(&loose)?;
        fs::write(
            loose.join("manifest.toml"),
            r#"
id = "test/loader"
title = "Test Loader"
description = "Loader inventory"
author = "GateKit"
version = "1.0.0"
api = 2
side = "client"
builds = [27290467]
[deploy]
"bin/DWrite.dll" = "DWrite.dll"
"bin/Loader.dll" = "Loader.dll"
"#,
        )?;
        let mut image = super::contract_image::dll();
        image[0x240..0x24b].copy_from_slice(b"BG3SE_Init\0");
        fs::write(loose.join("DWrite.dll"), image)?;
        let loader = versioned_loader();
        fs::write(loose.join("Loader.dll"), &loader)?;
        let packed = gatekit_session::packages::pack(&loose, &root.join("loader.gkm"))?;
        for package in [packages::verify(&loose)?, packed] {
            let mut pin = packages::pin(&package)?;
            let len = loader.len() as u64;
            assert!(pin.member("Loader.dll", len - 1).is_err());
            assert_eq!(pin.member("Loader.dll", len)?, loader);
            for enabled in [false, true] {
                let mut inventory = Inventory::default();
                inventory.package_loaders(&package, enabled);
                assert_eq!(inventory.loaders.len(), 2);
                assert_eq!(inventory.loaders[0]["provider"], "SE");
                assert_eq!(inventory.loaders[1]["provider"], "NML");
                assert_eq!(inventory.loaders[1]["version"], "1.2.3.4");
                for row in inventory.loaders {
                    assert_eq!(row["state"], if enabled { "enabled" } else { "disabled" });
                    assert_eq!(
                        inventory.badges.contains(row["provider"].as_str().unwrap()),
                        enabled
                    );
                    if package.root.is_file() {
                        assert_eq!(row["path"], json!(package.root));
                        assert!(row["member"].is_string());
                    }
                }
            }
        }
        assert_eq!(fs::read_dir(&root)?.count(), 2);
        gatekit_game::validate_tree(&root, true)?;
        fs::remove_dir_all(root)
    }
    #[test]
    fn proxy_or_plugin_name_does_not_identify_a_provider() {
        assert_eq!(identify(Path::new("DWrite.dll")), None);
        assert_eq!(provider("DWrite.dll"), None);
        assert_eq!(provider("BG3ScriptExtender.dll"), None);
        assert_eq!(provider("NativeModLoader compatibility plugin"), None);
        assert_eq!(provider("BG3 Script Extender"), Some("SE"));
        assert_eq!(provider("Native Mod Loader"), Some("NML"));
        assert!(!super::nml_markers(b"NativeModLoader.log\0"));
        assert!(!super::nml_markers(b"bink2w64_original.dll\0"));
        assert!(super::nml_markers(
            b"bink2w64_original.dll\0\0NativeModLoader.log\0"
        ));
    }
    #[test]
    fn disabled_bundles_do_not_activate_a_badge() {
        let mut inv = Inventory::default();
        inv.mods(&json!({"mods":[{"kind":"pak","name":"First","enabled":false}]}));
        assert!(inv.badges.is_empty());
        assert_eq!(inv.disabled, ["BG3: First"]);
        inv.mods(&json!({"mods":[{"kind":"pak","name":"Second","enabled":true}]}));
        assert!(inv.badges.contains("BG3 Mods"));
        assert_eq!(inv.changes, ["Enabled: Second"]);
    }
    #[test]
    #[ignore = "requires an existing PE fixture and its expected file version"]
    fn inspect_local_loader_without_loading_it() {
        let path = std::env::var_os("GATEKIT_TEST_LOADER").unwrap();
        let provider = std::env::var("GATEKIT_TEST_PROVIDER").unwrap();
        let version = std::env::var("GATEKIT_TEST_FILE_VERSION").unwrap();
        let mut inv = Inventory::default();
        assert!(inv.inspect(Path::new(&path), "excluded"));
        assert!(inv.badges.is_empty());
        assert_eq!(inv.loaders[0]["provider"], provider);
        assert_eq!(inv.loaders[0]["version"], version);
        assert!(inv.inspect(Path::new(&path), "loaded"));
        assert!(inv.badges.contains(provider.as_str()));
    }
}
