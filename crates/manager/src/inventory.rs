//! A provider badge describes a selected component or a loaded module. Files
//! excluded from the original installation never influence profile badges.
use crate::catalog::Profile;
use gatekit_game::{self as game, appcontainer::Container, installation, player};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_VER_GET_NEUTRAL, GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VS_FFI_SIGNATURE,
    VS_FIXEDFILEINFO, VerQueryValueW,
};

struct VersionInfo(Vec<u8>);
impl VersionInfo {
    // Ask for neutral data in the PE itself. This does not execute its entry point.
    fn read(path: &Path) -> Option<Self> {
        let file = path
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        let mut unused = 0;
        let bytes =
            unsafe { GetFileVersionInfoSizeExW(FILE_VER_GET_NEUTRAL, file.as_ptr(), &mut unused) };
        if bytes == 0 || bytes > 1 << 20 {
            return None;
        }
        let mut buffer = vec![0u8; bytes as usize];
        let ok = unsafe {
            GetFileVersionInfoExW(
                FILE_VER_GET_NEUTRAL,
                file.as_ptr(),
                0,
                bytes,
                buffer.as_mut_ptr().cast(),
            )
        };
        (ok != 0).then_some(Self(buffer))
    }
    // The API returns a pointer into the input. Lengths refer to UTF-16 code
    // units for strings and bytes for VarFileInfo and VS_FIXEDFILEINFO.
    fn query(&self, key: &str, unit: usize) -> Option<&[u8]> {
        let key = key.encode_utf16().chain([0]).collect::<Vec<_>>();
        let mut ptr = std::ptr::null_mut();
        let mut len = 0;
        if unsafe { VerQueryValueW(self.0.as_ptr().cast(), key.as_ptr(), &mut ptr, &mut len) } == 0
        {
            return None;
        }
        let start = (ptr as usize).checked_sub(self.0.as_ptr() as usize)?;
        self.0.get(start..)?.get(..len as usize * unit)
    }
    fn file_version(&self) -> Option<String> {
        let fixed = self.query(r"\", 1)?.get(..size_of::<VS_FIXEDFILEINFO>())?;
        let fixed = unsafe { fixed.as_ptr().cast::<VS_FIXEDFILEINFO>().read_unaligned() };
        let (hi, lo) = (fixed.dwFileVersionMS, fixed.dwFileVersionLS);
        if fixed.dwSignature != VS_FFI_SIGNATURE as u32 || (hi == 0 && lo == 0) {
            return None;
        }
        Some(format!(
            "{}.{}.{}.{}",
            hi >> 16,
            hi & 65535,
            lo >> 16,
            lo & 65535
        ))
    }
    fn provider(&self) -> Option<&'static str> {
        let translations = self
            .query(r"\VarFileInfo\Translation", 1)
            .unwrap_or_default();
        // Some images omit the translation table but provide US English UTF-16.
        for (loc, cp) in translations
            .as_chunks::<4>()
            .0
            .iter()
            .take(16)
            .map(|&[a, b, c, d]| (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d])))
            .chain([(0x0409, 1200)])
        {
            for field in ["ProductName", "FileDescription"] {
                let key = format!(r"\StringFileInfo\{loc:04x}{cp:04x}\{field}");
                let Some(bytes) = self.query(&key, 2) else {
                    continue;
                };
                if bytes.len() > 512 {
                    continue;
                }
                let wide = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect::<Vec<_>>();
                if let Ok(value) = String::from_utf16(&wide)
                    && let Some(provider) = provider(value.trim_end_matches('\0'))
                {
                    return Some(provider);
                }
            }
        }
        None
    }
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
    let mut pe = gatekit_binary::pe::PeFile::open(path).ok()?;
    let info = VersionInfo::read(path);
    let provider = info.as_ref().and_then(VersionInfo::provider).or_else(|| {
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
        for (dest, origin) in &package.manifest.deploy {
            if dest.starts_with("bin/") && dll(Path::new(dest)) {
                self.inspect(
                    &package.root.join(origin),
                    if enabled { "enabled" } else { "disabled" },
                );
            }
        }
    }
    fn inspect(&mut self, path: &Path, state: &str) -> bool {
        let Some(loader) = identify(path) else {
            return false;
        };
        if matches!(state, "profile" | "enabled" | "loaded") {
            self.badges.insert(loader.provider);
        }
        self.loaders.push(
            json!({"provider":loader.provider,"version":loader.version,"path":path,"state":state}),
        );
        true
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
mod tests {
    use super::{Inventory, identify, provider};
    use serde_json::json;
    use std::path::Path;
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
