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
pub use pack::pack;
pub mod source;
pub mod validate;
use source::Source;

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

/// Validate the entire folder or ZIP without loading any package code.
pub fn verify(source: &Path) -> io::Result<Package> {
    Source::open(source)?.verify()
}

/// Keep the validated package tree open while loading its entry and resources.
/// Native code runs with the game's privileges. This is not a sandbox.
pub struct Pinned {
    source: Source,
    assets: Option<String>,
}

impl Pinned {
    /// Verify a complete replacement while keeping all installed resources
    /// pinned. Only entry code, package version and source locations can move.
    pub fn stage_code(&self, active: &Manifest, folder: &Path) -> io::Result<(Package, Self)> {
        let Some(assets) = self.assets.as_ref() else {
            return Err(invalid("Native or data package changes require a restart"));
        };
        let mut source = Source::folder(folder)?;
        let (package, inventory) = source.checked_package()?;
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
        let replacement = Self::new(source, &package.manifest, inventory);
        if replacement.assets.as_ref() != Some(assets) {
            return Err(invalid("Static package content changed. Restart required"));
        }
        Ok((package, replacement))
    }

    fn new(source: Source, manifest: &Manifest, mut inventory: source::Inventory) -> Self {
        let assets = manifest.is_wasm().then(|| {
            let entry = manifest.entry.as_deref().unwrap();
            let resource = |name: &str| {
                manifest.resources.values().any(|path| {
                    name == path
                        || name
                            .strip_prefix(path)
                            .is_some_and(|rest| rest.starts_with('/'))
                }) || manifest.deploy.values().any(|path| name == path)
            };
            inventory
                .files
                .retain(|name, _| resource(name) || (name != "manifest.toml" && name != entry));
            inventory.digest()
        });
        Self { source, assets }
    }

    pub fn wasm(&mut self, manifest: &Manifest) -> io::Result<Vec<u8>> {
        let entry = manifest
            .entry
            .as_deref()
            .filter(|_| manifest.is_wasm())
            .ok_or_else(|| invalid("Expected a Wasm entry"))?;
        self.source.bytes(entry, validate::WASM_LIMIT)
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
        let folder = manifest
            .resources
            .get("locales")
            .ok_or_else(|| invalid("Package has no locales"))?;
        let prefix = format!("{folder}/");
        let catalog = gatekit_i18n::Catalog::new(locale);
        let mut selected = Vec::new();
        for name in self.source.files() {
            if let Some(file) = name.strip_prefix(&prefix)
                && let Some(lang) =
                    gatekit_i18n::Source::language(Path::new(file)).map_err(invalid)?
                && catalog.fallbacks().any(|tag| tag == lang)
            {
                selected.push((name.clone(), lang));
            }
        }
        let mut sources = BTreeMap::new();
        for (file, lang) in selected {
            let bytes = self
                .source
                .bytes(&file, gatekit_i18n::SOURCE_LIMIT as u64)?;
            sources.insert(lang, String::from_utf8(bytes).map_err(io::Error::other)?);
        }
        Ok(sources)
    }
}

/// Repeat verification on the exact handles that remain live until drop.
pub fn pin(package: &Package) -> io::Result<Pinned> {
    let mut source = Source::folder(&package.root)?;
    let (current, inventory) = source.checked_package()?;
    if current.sha256 != package.sha256
        || current.manifest != package.manifest
        || current.root != package.root
    {
        return Err(invalid("Package changed since selection"));
    }
    Ok(Pinned::new(source, &current.manifest, inventory))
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
pub type Selection = BTreeMap<String, String>;

pub fn selected(state: &Path, id: &str) -> io::Result<bool> {
    Ok(selection(state)?.contains_key(id))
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
    build: u32,
    selected: Selection,
    priority: &[String],
) -> io::Result<Catalog> {
    projected(mods, build, selected, priority, None)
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
    build: u32,
    selected: Selection,
    priority: &[String],
    replacement: Option<(Option<&Package>, &Package)>,
) -> io::Result<Catalog> {
    let mut result = Catalog::default();
    let exists = mods.try_exists()?;
    let mods = if exists {
        crate::resolve(mods)?
    } else {
        std::path::absolute(mods)?
    };
    let _mods = exists.then(|| source::directory(&mods)).transpose()?;
    let paths = if exists {
        ready(&mods)?;
        folders(&mods)?
    } else {
        Vec::new()
    };
    let mut groups = BTreeMap::<String, Vec<_>>::new();
    let mut incomplete = BTreeMap::<String, Vec<usize>>::new();
    if let Some((old, next)) = replacement {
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
            let path = mods.join(folder);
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
        if replacement.is_some_and(|(old, _)| old.is_some_and(|old| old.root == path)) {
            continue;
        }
        let inspected = Source::folder(&path).and_then(inspect);
        match inspected {
            Ok(pair) => groups
                .entry(pair.0.manifest.id.clone())
                .or_default()
                .push(pair),
            Err(e) => {
                if let Ok(m) = claim(&path) {
                    incomplete
                        .entry(m.id)
                        .or_default()
                        .push(result.disabled.len());
                }
                result.disabled.push(Disabled {
                    root: path,
                    package: None,
                    selected: false,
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
            let reason = if let Some(reason) = duplicate_reasons.get(&id) {
                reason.clone()
            } else if duplicate {
                format!("Duplicate package ID {id}: {roots}")
            } else if !m.supports_api() {
                format!("Requires GateKit API {}", m.api)
            } else if !m.supports_build(build) {
                format!("Incompatible with game build {build}")
            } else if m.side == "host" {
                "Host-only package. GateKit cannot yet confirm whether this player is the game host.".into()
            } else if !selected.contains_key(&id) {
                "Disabled in this profile".into()
            } else {
                for dll in dlls {
                    libraries.entry(dll).or_default().push(id.clone());
                }
                graph.insert(id.clone(), package);
                continue;
            };
            result.disable(package, reason, selected.contains_key(&id));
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
        approved(
            &plan.mods,
            crate::BUILD,
            plan.selected.iter().cloned().collect(),
            &plan.priority,
        )?
    } else {
        let selected = if plan.state.try_exists()? {
            selection(&crate::resolve(&plan.state)?)?
        } else {
            Selection::new()
        };
        approved(&plan.mods, crate::BUILD, selected, &plan.priority)?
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
