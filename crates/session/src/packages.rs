//! Inspect and archive Windows packages using the same verified handles.
use crate::{checked, fail, hold_route};
pub use gatekit_packages::{Catalog, Disabled, Manifest, Package, contracts, operations};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};
mod pack;
pub use pack::{build_index, pack};
pub mod source;
pub mod validate;
use gatekit_packages::resources::Index;
use source::Source;

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

/// Validate the entire folder or GKM without loading any package code.
pub fn verify(source: &Path) -> io::Result<Package> {
    Source::open(source)?.verify()
}

pub fn index(package: &Package) -> io::Result<gatekit_packages::resources::Index> {
    let mut source = Source::open(package.source())?;
    let inventory = source.inventory()?;
    let index = source.resource_index(&package.manifest, &inventory)?;
    if index.build != package.sha256 {
        return Err(invalid("Resource generation changed since selection"));
    }
    Ok(index)
}

/// Only Win32 loader inputs and resources exposed through a physical path
/// need a copy. Native Data, generators and indexed records stay in the GKM.
pub fn physical(manifest: &Manifest, mut inventory: source::Inventory) -> source::Inventory {
    let declared = |name: &str| {
        manifest
            .resources
            .values()
            .any(|p| name == p || name.strip_prefix(p).is_some_and(|s| s.starts_with('/')))
    };
    inventory.files.retain(|name, _| {
        name == "manifest.toml"
            || declared(name)
            || manifest.deploy.values().any(|p| p == name)
            || (manifest.is_native()
                && !name.starts_with("Data/")
                && name.to_ascii_lowercase().ends_with(".dll"))
    });
    inventory.directories.clear();
    for name in inventory.files.keys().chain(manifest.resources.values()) {
        let mut path = name.as_str();
        while let Some((parent, _)) = path.rsplit_once('/') {
            inventory.directories.insert(parent.to_owned());
            path = parent;
        }
    }
    inventory
}

/// Keep the validated package tree open while loading its entry and resources.
/// Native code runs with the game's privileges. This is not a sandbox.
pub struct Pinned {
    source: Source,
    view: Option<Source>,
    assets: Option<[u8; 32]>,
}

impl Source {
    /// The staging directory contains either one complete GKM or a loose
    /// package. Open the archive while its parent and file are still pinned.
    pub fn staged(folder: &Path) -> io::Result<Self> {
        let source = Self::folder(folder)?;
        {
            let mut files = source.files();
            if let (Some(name), None) = (files.next(), files.next())
                && !name.contains('/')
                && name.to_ascii_lowercase().ends_with(".gkm")
            {
                return Self::open(&source.root.join(name));
            }
        }
        Ok(source)
    }
}

/// Rebuilding a guest also changes the package build and its entry row in
/// index.cbor. Retain every semantic resource and every shared physical asset.
fn static_digest(manifest: &Manifest, mut index: Index) -> io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    index.build.clear();
    if let Some(entry) = manifest.entry.as_deref() {
        let shared = manifest.resources.values().any(|path| {
            entry == path || entry.strip_prefix(path).is_some_and(|s| s.starts_with('/'))
        }) || manifest.deploy.values().any(|path| path == entry)
            || manifest.generators.values().any(|g| g.wasm == entry);
        if !shared {
            index.files.retain(|file| file.member != entry);
        }
    }
    Ok(Sha256::digest(gatekit_packages::cbor::encode(&index)?).into())
}

impl Pinned {
    /// Verify a complete replacement while keeping all installed resources
    /// pinned. Only entry code, package version and source locations can move.
    pub fn stage_code(&self, active: &Manifest, folder: &Path) -> io::Result<(Package, Self)> {
        let Some(assets) = self.assets.as_ref() else {
            return Err(invalid("Native or data package changes require a restart"));
        };
        let mut source = Source::staged(folder)?;
        let (package, _, index) = source.checked_index()?;
        let stable = |manifest: &Manifest| {
            let mut contract = manifest.clone();
            contract.version.clear();
            for import in &mut contract.contracts.imports {
                import.source = None;
            }
            contract
        };
        if stable(active) != stable(&package.manifest) {
            return Err(invalid(
                "Package identity, schema, dependencies or metadata changed. Restart required",
            ));
        }
        let replacement = Self::new(source, &package.manifest, &index)?;
        if replacement.assets.as_ref() != Some(assets) {
            return Err(invalid("Static package content changed. Restart required"));
        }
        Ok((package, replacement))
    }

    fn new(source: Source, manifest: &Manifest, index: &Index) -> io::Result<Self> {
        let assets = if manifest.is_wasm() {
            Some(static_digest(manifest, index.clone())?)
        } else {
            None
        };
        Ok(Self {
            source,
            assets,
            view: None,
        })
    }

    pub fn wasm(&mut self, manifest: &Manifest) -> io::Result<Vec<u8>> {
        let entry = manifest
            .entry
            .as_deref()
            .filter(|_| manifest.is_wasm())
            .ok_or_else(|| invalid("Expected a Wasm entry"))?;
        self.source.bytes(entry, validate::WASM_LIMIT)
    }

    /// Read one indexed member from the verified package without reopening it.
    pub fn member(&mut self, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        self.source.bytes(name, limit)
    }

    /// Read a declared file through the same handles used to verify the package.
    pub fn resource(
        &mut self,
        manifest: &Manifest,
        key: &str,
        limit: u64,
    ) -> io::Result<Option<Vec<u8>>> {
        manifest
            .resources
            .get(key)
            .map(|path| self.source.bytes(path, limit))
            .transpose()
    }

    /// Copy only active translations from the verified inventory. Keeping
    /// the source text allows another package to reload after staging closes.
    pub fn locale_sources(
        &mut self,
        manifest: &Manifest,
        locale: &str,
    ) -> io::Result<BTreeMap<String, String>> {
        let catalog = gatekit_i18n::Catalog::new(locale);
        let mut sources = BTreeMap::new();
        self.visit_locales(
            manifest,
            |lang| catalog.fallbacks().any(|tag| tag == lang),
            |lang, text| {
                sources.insert(lang, text);
                Ok(())
            },
        )?;
        Ok(sources)
    }

    pub fn visit_locales(
        &mut self,
        manifest: &Manifest,
        select: impl Fn(&str) -> bool,
        mut visit: impl FnMut(String, String) -> io::Result<()>,
    ) -> io::Result<()> {
        let folder = manifest
            .resources
            .get("locales")
            .ok_or_else(|| invalid("Package has no locales"))?;
        let prefix = format!("{folder}/");
        let mut selected = Vec::new();
        for name in self.source.files() {
            if let Some(file) = name.strip_prefix(&prefix)
                && let Some(lang) =
                    gatekit_i18n::Source::language(Path::new(file)).map_err(invalid)?
                && select(&lang)
            {
                selected.push((name.clone(), lang));
            }
        }
        selected.sort_by(|a, b| a.1.cmp(&b.1));
        for (file, lang) in selected {
            let bytes = self
                .source
                .bytes(&file, gatekit_i18n::SOURCE_LIMIT as u64)?;
            visit(lang, String::from_utf8(bytes).map_err(io::Error::other)?)?;
        }
        Ok(())
    }
}

/// Repeat verification on the exact handles that remain live until drop.
pub fn pin(package: &Package) -> io::Result<Pinned> {
    Ok(pin_indexed(package)?.0)
}

/// Return the index verified on the handles retained by this pin. Keep
/// the pin alive through publication, including any native projection.
pub fn pin_indexed(package: &Package) -> io::Result<(Pinned, Index)> {
    let mut source = Source::open(package.source())?;
    let (current, inventory, index) = source.checked_index()?;
    if current.sha256 != package.sha256
        || current.manifest != package.manifest
        || current.root != package.source()
    {
        return Err(invalid("Package changed since selection"));
    }
    let view = if package.archive.is_some() {
        let mut view = Source::folder(&package.root)?;
        if view.inventory()? != physical(&current.manifest, inventory) {
            return Err(invalid("Runtime files differ from the pinned archive"));
        }
        Some(view)
    } else {
        None
    };
    let mut pinned = Pinned::new(source, &current.manifest, &index)?;
    pinned.view = view;
    Ok((pinned, index))
}

pub fn ready(mods: &Path) -> io::Result<()> {
    let state = mods.join(".gatekit");
    if state.try_exists()? {
        let _guard = source::directory(&state)?;
        if state.join("transaction.json").try_exists()? {
            return Err(invalid(
                "Package transaction interrupted. Run package recovery.",
            ));
        }
    }
    Ok(())
}

pub const SELECTION: &str = "packages.json";
pub type Selection = BTreeMap<String, bool>;

pub fn selected(state: &Path, id: &str) -> io::Result<bool> {
    Ok(selection(state)?.get(id).copied().unwrap_or(false))
}

pub fn selection(state: &Path) -> io::Result<Selection> {
    let path = state.join(SELECTION);
    if !path.try_exists()? {
        return Ok(Selection::new());
    }
    let file = source::regular(&path)?;
    if file.metadata()?.len() > 4 << 20 {
        return Err(invalid("Package selection is too large"));
    }
    let selected: Selection = serde_json::from_reader(file).map_err(io::Error::other)?;
    for key in selected.keys() {
        validate::id(key)?;
    }
    Ok(selected)
}

pub fn folders(mods: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for child in fs::read_dir(mods)? {
        let child = child?;
        if child.file_name().eq_ignore_ascii_case(".gatekit") {
            continue;
        }
        if !child.file_type()?.is_file() {
            paths.push(child.path());
        }
    }
    paths.sort();
    Ok(paths)
}

// An incomplete payload can still claim a well-formed manifest ID.
pub fn claim(path: &Path) -> io::Result<Manifest> {
    if path.is_file() {
        return validate::manifest(&Source::open(path)?.bytes("manifest.toml", 64 << 10)?);
    }
    let root = crate::resolve(path)?;
    let _guard = source::directory(&root)?;
    let mut file = source::regular(&root.join("manifest.toml"))?;
    if file.metadata()?.len() > 64 << 10 {
        return Err(invalid("Manifest too large"));
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut bytes)?;
    validate::manifest(&bytes)
}

pub fn approved(
    mods: &Path,
    build: Option<u32>,
    selected: Selection,
    priority: &[String],
) -> io::Result<Catalog> {
    projected(mods, build, selected, priority, None, Vec::new())
}

fn inspect(mut source: Source) -> io::Result<(Package, Vec<String>)> {
    let package = source.verify()?;
    let dlls = source
        .files()
        .filter_map(|key| {
            let name = key.rsplit('/').next()?.to_uppercase();
            name.ends_with(".DLL").then_some(name)
        })
        .collect();
    Ok((package, dlls))
}

pub fn projected(
    mods: &Path,
    build: Option<u32>,
    selected: Selection,
    priority: &[String],
    replacement: Option<(Option<&Package>, &Package, Option<&Path>)>,
    discovered: Vec<PathBuf>,
) -> io::Result<Catalog> {
    catalog_with_views(
        mods,
        build,
        selected,
        priority,
        replacement,
        discovered,
        &BTreeMap::new(),
    )
}

fn catalog_with_views(
    mods: &Path,
    build: Option<u32>,
    selected: Selection,
    priority: &[String],
    replacement: Option<(Option<&Package>, &Package, Option<&Path>)>,
    discovered: Vec<PathBuf>,
    views: &BTreeMap<PathBuf, PathBuf>,
) -> io::Result<Catalog> {
    let mut result = Catalog::default();
    let exists = mods.try_exists()?;
    let mods = if exists {
        crate::resolve(mods)?
    } else {
        std::path::absolute(mods)?
    };
    let _mods = exists.then(|| source::directory(&mods)).transpose()?;
    let mut paths = if exists {
        ready(&mods)?;
        folders(&mods)?
    } else {
        Vec::new()
    };
    paths.extend(discovered);
    let mut groups = BTreeMap::<String, Vec<_>>::new();
    let mut incomplete = BTreeMap::<String, Vec<usize>>::new();
    if let Some((old, next, destination)) = replacement {
        let source = Source::open(&next.root)?;
        let folder = source.folder_name.clone();
        let (mut package, dlls) = inspect(source)?;
        if package.sha256 != next.sha256 || package.manifest != next.manifest {
            return Err(invalid("Package changed since review"));
        }
        package.root = if let Some(old) = old {
            if old.manifest.id != package.manifest.id
                || !paths.contains(&old.root)
                || verify(&old.root)?.sha256 != old.sha256
            {
                return Err(invalid("Installed package changed since review"));
            }
            old.root.clone()
        } else {
            let path = destination.map_or_else(|| mods.join(folder), Path::to_owned);
            if path.try_exists()? {
                return Err(invalid("Package destination is occupied"));
            }
            path
        };
        groups
            .entry(package.manifest.id.clone())
            .or_default()
            .push((package, dlls));
    }
    for path in paths {
        if replacement.is_some_and(|(old, _, _)| old.is_some_and(|old| old.root == path)) {
            continue;
        }
        let inspected = if let Some(archive) = views.get(&path) {
            let (mut package, dlls) = inspect(Source::open(archive)?)?;
            if path != mods.join(&package.recommended_name) {
                return Err(invalid("Archive projection has the wrong identity"));
            }
            package.archive = Some(archive.clone());
            package.root = path.clone();
            Ok((package, dlls))
        } else {
            Source::open(&path).and_then(inspect)
        };
        match inspected {
            Ok(pair) => groups
                .entry(pair.0.manifest.id.clone())
                .or_default()
                .push(pair),
            Err(e) => {
                let mut enabled = false;
                if let Ok(m) = claim(&path) {
                    enabled = selected.get(&m.id) == Some(&true);
                    incomplete
                        .entry(m.id)
                        .or_default()
                        .push(result.disabled.len());
                }
                result.disabled.push(Disabled {
                    root: path,
                    package: None,
                    selected: enabled,
                    reason: e.to_string(),
                })
            }
        }
    }

    let mut duplicate_reasons = BTreeMap::new();
    for (id, indices) in &incomplete {
        let mut paths = indices
            .iter()
            .map(|&i| result.disabled[i].root.display().to_string())
            .collect::<Vec<_>>();
        if let Some(group) = groups.get(id) {
            paths.extend(group.iter().map(|(p, _)| p.root.display().to_string()));
        }
        if paths.len() > 1 {
            paths.sort();
            let reason = format!("Duplicate package ID {id}: {}", paths.join(", "));
            for &i in indices {
                result.disabled[i].reason.push_str(&format!(". {reason}"));
            }
            duplicate_reasons.insert(id, reason);
        }
    }
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, packages) in &groups {
        names
            .entry(packages[0].0.recommended_name.to_ascii_lowercase())
            .or_default()
            .push(id.clone());
    }
    let mut graph = BTreeMap::new();
    let mut libraries = BTreeMap::<String, Vec<String>>::new();
    for (id, group) in groups {
        let duplicate = group.len() > 1;
        let roots = group
            .iter()
            .map(|(p, _)| p.root.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        for (mut package, dlls) in group {
            let collisions = &names[&package.recommended_name.to_ascii_lowercase()];
            if collisions.len() > 1 {
                package.warnings.push(format!(
                    "Same suggested directory for {}. Use distinct folder and DLL names.",
                    collisions.join(", ")
                ));
            }
            let m = &package.manifest;
            let enabled = selected
                .get(&id)
                .copied()
                .unwrap_or_else(|| package.root.is_file());
            let reason = if let Some(reason) = duplicate_reasons.get(&id) {
                reason.clone()
            } else if duplicate {
                format!("Duplicate package ID {id}: {roots}")
            } else if let Some(reason) = m.incompatibility(build) {
                reason
            } else if m.side == "host" {
                "Host-only package. GateKit cannot yet confirm whether this player is the game host.".into()
            } else if !enabled {
                "Disabled in this profile".into()
            } else {
                for dll in dlls {
                    libraries.entry(dll).or_default().push(id.clone());
                }
                graph.insert(id.clone(), package);
                continue;
            };
            result.disable(package, reason, enabled);
        }
    }
    result.resolve(graph, libraries, build, priority)
}

pub const PACKAGE_DATA: &str = "Mods";

pub fn directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    gatekit_packages::path::windows_component(name)?;
    let _parents = hold_route(parent)?;
    let out = parent.join(name);
    if let Err(e) = fs::create_dir(&out)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    if !checked(&out)?.is_dir() {
        return Err(fail("Expected a private directory"));
    }
    Ok(out)
}

pub fn resolve(plan: &crate::Plan) -> io::Result<Vec<Package>> {
    if plan.selected.is_empty() {
        return Ok(Vec::new());
    }
    let active = if plan.container_sid.is_some() {
        let mut views = BTreeMap::new();
        if !plan.startup.resources.archives.is_empty() {
            let base = plan
                .mods
                .parent()
                .and_then(Path::parent)
                .filter(|p| {
                    plan.mods == p.join("Code/GateKitMods") && crate::player_name(p).is_some()
                })
                .ok_or_else(|| invalid("Invalid archive view"))?;
            let mods = crate::saves::local_data(&base.join("Home"))?
                .join(crate::saves::PLAYER)
                .join("Mods");
            for (folder, path) in &plan.startup.resources.archives {
                source::component(folder)?;
                if path.parent() != Some(&mods)
                    || path
                        .extension()
                        .is_none_or(|s| !s.eq_ignore_ascii_case("gkm"))
                {
                    return Err(invalid("Invalid profile archive path"));
                }
                views.insert(plan.mods.join(folder), path.clone());
            }
        }
        catalog_with_views(
            &plan.mods,
            plan.runtime_build(),
            plan.selected
                .iter()
                .map(|(id, _)| (id.clone(), true))
                .collect(),
            &plan.priority,
            None,
            Vec::new(),
            &views,
        )?
    } else {
        let selected = if plan.state.try_exists()? {
            selection(&crate::resolve(&plan.state)?)?
        } else {
            Selection::new()
        };
        approved(&plan.mods, plan.runtime_build(), selected, &plan.priority)?
    }
    .packages;
    if !active
        .iter()
        .map(|p| (&p.manifest.id, &p.sha256))
        .eq(plan.selected.iter().map(|(i, h)| (i, h)))
    {
        return Err(fail(
            "Mod selection changed during startup. Review the packages and restart.",
        ));
    }
    Ok(active)
}

pub const CHOICES: &str = "resource-choices.json";

pub fn choices(state: &Path) -> io::Result<Vec<gatekit_packages::resources::Decision>> {
    let path = state.join(CHOICES);
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    let file = source::regular(&path)?;
    if file.metadata()?.len() > 4 << 20 {
        return Err(invalid("Resource choices exceed 4 MiB"));
    }
    Ok(serde_json::from_reader(file)?)
}

#[test]
fn rebuilding_a_guest_can_only_change_private_entry_bytes_and_build_identity() -> io::Result<()> {
    let mut manifest = validate::manifest(
        br#"
        id = "example/guest"
        title = "Guest"
        description = "A guest with a shared asset."
        author = "Example"
        version = "1.0.0"
        api = 2
        side = "client"
        entry = "guest.wasm"
    "#,
    )?;
    let build = |entry: &str, other: &str| {
        build_index(
            &manifest,
            &BTreeMap::from([
                ("manifest.toml".into(), "0".repeat(64)),
                ("guest.wasm".into(), entry.repeat(64)),
                ("colors.bin".into(), other.repeat(64)),
            ]),
            Index::default(),
            |_| Ok(17),
        )
    };
    let old = build("a", "c")?;
    let changed = build("b", "c")?;
    assert_ne!(old.build, changed.build);
    let original = static_digest(&manifest, old.clone())?;
    assert_eq!(original, static_digest(&manifest, changed.clone())?);
    assert_ne!(original, static_digest(&manifest, build("b", "d")?)?);
    let mut contract = changed.clone();
    contract
        .requires
        .insert("example/items/rule".into(), "1".repeat(64));
    assert_ne!(original, static_digest(&manifest, contract)?);
    manifest
        .resources
        .insert("shared".into(), "guest.wasm".into());
    assert_ne!(
        static_digest(&manifest, old)?,
        static_digest(&manifest, changed)?
    );
    Ok(())
}
