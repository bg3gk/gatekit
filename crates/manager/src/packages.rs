use crate::{Job, catalog, updates};
use clap::Subcommand;
use gatekit_game::{
    packages::{self as pkg, Package},
    player::{self, Library},
    profile, profiles,
};
use semver::Version;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};
mod compatibility;
pub use compatibility::package_impact;

#[derive(Subcommand)]
pub enum Packages {
    List,
    /// Locate the selected package's private settings without creating them.
    Settings {
        id: String,
        /// Open the existing folder in Explorer while this profile is stopped.
        #[arg(long)]
        open: bool,
    },
    /// Inspect operation dependencies, optionally by exact operation ID.
    Operations {
        operation: Option<String>,
    },
    /// Show package and operation users and the impact of losing a provider.
    Dependents {
        id: String,
    },
    Install {
        source: String,
        /// Resolve as if enabled without installing or selecting the package.
        #[arg(long)]
        preview: bool,
    },
    Enable {
        /// Resolve these installed packages together without changing the profile.
        #[arg(long)]
        preview: bool,
        #[arg(required = true)]
        ids: Vec<String>,
    },
    Disable {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    Remove {
        id: String,
        #[arg(long)]
        confirm: bool,
    },
    Source {
        id: String,
        url: String,
    },
    Update {
        id: String,
        /// Inspect the full candidate and affected packages without applying it.
        #[arg(long, conflicts_with = "check")]
        preview: bool,
        #[command(flatten)]
        options: updates::Update,
    },
    /// Replace a managed package with a local build of the exact same version.
    Redeploy {
        id: String,
        /// Local GKM or package folder.
        #[arg(long)]
        from: PathBuf,
        /// Check the build and dependencies without replacing the installed files.
        #[arg(long)]
        preview: bool,
    },
}
fn sources(root: &Path) -> io::Result<BTreeMap<String, String>> {
    let file = root.join("GateKit/sources.json");
    if !file.try_exists()? {
        return Ok(BTreeMap::new());
    }
    gatekit_game::validate_writable_file(&file)?;
    Ok(serde_json::from_reader(fs::File::open(file)?)?)
}
fn repository(p: &Package, map: &BTreeMap<String, String>) -> Option<String> {
    map.get(&p.manifest.id)
        .or(p.manifest.repository.as_ref())
        .cloned()
}
fn row(
    mods: &Path,
    p: &Package,
    enabled: bool,
    position: Option<usize>,
    reason: Option<&str>,
    map: &BTreeMap<String, String>,
) -> io::Result<Value> {
    let mut v = serde_json::to_value(&p.manifest)?;
    v["path"] = json!(p.root);
    v["sha256"] = json!(p.sha256);
    v["enabled"] = json!(enabled);
    v["active"] = json!(position.is_some());
    v["position"] = json!(position);
    v["reason"] = json!(reason);
    v["managed"] = json!(pkg::managed(mods, p)?);
    v["repository"] = json!(repository(p, map));
    v["warnings"] = json!(p.warnings);
    for key in ["icon", "banner"] {
        if let Some(path) = v[key].as_str() {
            let path = if p.root.is_file() {
                v[format!("{key}_member")] = json!(path);
                p.root.clone()
            } else {
                p.root.join(path)
            };
            v[format!("{key}_version")] = json!(gatekit_game::content::artwork_version(&path));
            v[key] = json!(path);
        }
    }
    Ok(v)
}
#[derive(Subcommand)]
pub enum Content {
    List {
        #[arg(long, default_value = "en")]
        locale: String,
    },
    /// Reorder the entire queue, including disabled mods.
    Order {
        #[arg(required = true)]
        ids: Vec<String>,
        /// Previously displayed identities as a JSON array or comma-separated list.
        #[arg(long)]
        expected: String,
    },
}
impl Content {
    pub fn execute(self, root: &Path, job: &Job) -> io::Result<Value> {
        use gatekit_game::content;
        match self {
            Self::Order { ids, expected } => {
                let expected: Vec<String> = if expected.trim_start().starts_with('[') {
                    serde_json::from_str(&expected)?
                } else {
                    expected.split(',').map(str::to_owned).collect()
                };
                job.step("Saving content order")?;
                content::content_order(root, &ids, &expected)
            }
            Self::List { locale } => {
                profile::verify(root)?;
                let mods = root.join("GateKitMods");
                let state = root.join("GateKit/Player");
                let cat = pkg::catalog(&mods, &state, player::BUILD)?;
                let vanilla = catalog::read(root)?.vanilla;
                let mut result =
                    content::content_list(root, &cat, &locale, !vanilla, &|s| job.step(s))?;
                result["loaders"] = json!(crate::inventory::content_loaders(
                    root, &result, &cat, vanilla
                )?);
                let mut packages = list(root, &mods, cat, &sources(root)?)?;
                for row in packages["packages"].as_array_mut().unwrap() {
                    let card = &result["cards"][row["id"].as_str().unwrap()];
                    for field in ["title", "description"] {
                        if let Some(value) = card[format!("mod.{field}")].as_str() {
                            row[field] = json!(value);
                        }
                    }
                }
                result.as_object_mut().unwrap().remove("cards");
                result["issues"]
                    .as_array_mut()
                    .unwrap()
                    .append(packages["issues"].as_array_mut().unwrap());
                result["rules"] = packages["rules"].take();
                result["contracts"] = packages["contracts"].take();
                result["last_activation"] = packages["last_activation"].take();
                result["packages"] = packages["packages"].take();
                Ok(result)
            }
        }
    }
}
fn list(
    root: &Path,
    mods: &Path,
    cat: pkg::Catalog,
    map: &BTreeMap<String, String>,
) -> io::Result<Value> {
    let profile = catalog::read(root)?;
    let vanilla = profile.vanilla;
    let last_activation = compatibility::activation(root, &cat, &profile);
    let index = compatibility::Index::new(&cat);
    let mut rows = vec![];
    let mut issues = vec![];
    for (i, p) in cat.packages.iter().enumerate() {
        rows.push(row(
            mods,
            p,
            true,
            (!vanilla).then_some(i + 1),
            vanilla.then_some("GateKit runtime is off"),
            map,
        )?);
    }
    for d in cat.disabled {
        if let Some(p) = d.package {
            rows.push(row(mods, &p, d.selected, None, Some(&d.reason), map)?);
        } else {
            issues.push(format!("{}: {}", d.root.display(), d.reason));
        }
    }
    for row in &mut rows {
        index.attach(row);
    }
    Ok(
        json!({"packages":rows,"issues":issues,"rules":cat.rules,"contracts":cat.contracts,
               "build":player::BUILD,"last_activation":last_activation}),
    )
}
/// Install a first build or redeploy the same managed version under one library lease.
pub(super) fn deploy_build(root: &Path, path: &Path, job: &Job) -> io::Result<()> {
    let game = profile::verify(root)?;
    let _lease = Library::open(&root.to_string_lossy(), &game)?;
    let mods = root.join("GateKitMods");
    let state = root.join("GateKit/Player");
    let cat = pkg::catalog(&mods, &state, player::BUILD)?;
    let next = pkg::verify(path)?;
    let id = &next.manifest.id;
    let mut found = cat
        .packages
        .iter()
        .chain(cat.disabled.iter().filter_map(|d| d.package.as_ref()))
        .filter(|p| p.manifest.id == *id);
    if let Some(old) = found.next() {
        if found.next().is_some() {
            return Err(io::Error::other("Ambiguous installed package"));
        }
        if old.sha256 != next.sha256 {
            replace(root, &cat, old, Replacement::Redeploy(path), false, job)?;
        }
    } else {
        job.step("Installing project package")?;
        pkg::install_reviewed(&mods, path, false, Some(&next.sha256), None)?;
    }
    pkg::select(&mods, &state, [id.as_str()], true)?;
    Ok(())
}
fn candidate(path: &Path, tag: Option<&str>) -> io::Result<Package> {
    if !path.is_dir()
        && !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gkm"))
    {
        return Err(io::Error::other("Choose a local GKM or package folder"));
    }
    let package = pkg::verify(path)?;
    if let Some(version) = tag
        && version != package.manifest.version
    {
        return Err(io::Error::other(format!(
            "Release {version} does not match the candidate manifest"
        )));
    }
    Ok(package)
}

fn package_preview(
    root: &Path,
    current: &pkg::Catalog,
    proposed: &pkg::Catalog,
    targets: &[&Package],
) -> io::Result<Value> {
    let mut result = compatibility::preview(current, proposed, targets, &catalog::read(root)?);
    gatekit_game::content::native_preview(root, proposed, targets, &mut result)?;
    Ok(result)
}

pub fn execute(root: &Path, action: Packages, job: &Job) -> io::Result<Value> {
    let read_only = matches!(
        action,
        Packages::List
            | Packages::Settings { .. }
            | Packages::Operations { .. }
            | Packages::Dependents { .. }
            | Packages::Install { preview: true, .. }
            | Packages::Enable { preview: true, .. }
            | Packages::Update { preview: true, .. }
            | Packages::Redeploy { preview: true, .. }
    ) || matches!(&action,Packages::Update{options,..} if options.check);
    let game = profile::verify(root)?;
    let _workspace = matches!(action, Packages::Settings { open: true, .. })
        .then(|| profile::lock(root))
        .transpose()?;
    let _lease = (!read_only)
        .then(|| Library::open(&root.to_string_lossy(), &game))
        .transpose()?;
    let mut map = sources(root)?;
    let state = &root.join("GateKit/Player");
    let mods = &root.join("GateKitMods");
    let cat = pkg::catalog(mods, state, player::BUILD)?;
    let find = |id: &str| -> io::Result<&Package> {
        let mut matches = cat
            .packages
            .iter()
            .chain(cat.disabled.iter().filter_map(|d| d.package.as_ref()))
            .filter(|p| p.manifest.id == id);
        let package = matches
            .next()
            .ok_or_else(|| io::Error::other(format!("Package not installed: {id}")))?;
        if matches.next().is_some() {
            return Err(io::Error::other(format!("Duplicate package ID: {id}")));
        }
        Ok(package)
    };
    match action {
        Packages::List => return list(root, mods, cat, &map),
        Packages::Settings { id, open } => {
            let package = find(&id)?;
            let path = profiles::package_settings(root, &package.manifest.id)?;
            if open {
                let folder = path.as_deref().ok_or_else(|| {
                    io::Error::other("This package has no settings folder in the selected profile")
                })?;
                let _view = profile::lock(&profiles::view(root)?)?;
                catalog::open_folder(folder)?;
            }
            return Ok(json!({"id":id, "available":path.is_some(), "path":path}));
        }
        Packages::Operations { operation } => {
            let report = cat.contracts;
            return Ok(match operation {
                Some(id) => json!({"operation":id,"links":report.reverse(&id).collect::<Vec<_>>()}),
                None => json!(report),
            });
        }
        Packages::Dependents { id } => return Ok(compatibility::Index::new(&cat).reverse(&id)),
        Packages::Install { source, preview } => {
            let download = if source.starts_with("https://") {
                Some(updates::download_package(&source, job)?)
            } else {
                None
            };
            let path = download
                .as_ref()
                .map(|(d, _)| d.path.as_path())
                .unwrap_or(Path::new(&source));
            let p = candidate(path, download.as_ref().map(|(_, version)| version.as_str()))?;
            let proposed = pkg::preview(mods, state, player::BUILD, None, &p)?;
            if preview {
                return package_preview(root, &cat, &proposed, &[&p]);
            }
            job.step("Installing package")?;
            let installed = pkg::install_reviewed(mods, path, false, Some(&p.sha256), None)?;
            if download.is_some() {
                map.insert(p.manifest.id.clone(), source);
                catalog::atomic(
                    &root.join("GateKit/sources.json"),
                    &serde_json::to_vec_pretty(&map)?,
                )?;
            }
            let mut result = json!(installed);
            result["contracts"] = json!(proposed.contracts);
            return Ok(result);
        }
        Packages::Enable { ids, preview } => {
            let mut seen = std::collections::BTreeSet::new();
            let targets = ids
                .iter()
                .filter(|id| seen.insert(*id))
                .map(|id| find(id))
                .collect::<io::Result<Vec<_>>>()?;
            if preview {
                let proposed = pkg::preview_enable(mods, state, player::BUILD, &targets)?;
                return package_preview(root, &cat, &proposed, &targets);
            }
            pkg::select(mods, state, ids.iter().map(String::as_str), true)?;
        }
        Packages::Disable { ids } => {
            let impact = compatibility::Index::new(&cat);
            pkg::select(mods, state, ids.iter().map(String::as_str), false)?;
            return Ok(json!({"changed":true,"impact":impact.impact(&ids)}));
        }
        Packages::Remove { id, confirm } => {
            if !confirm {
                return Err(io::Error::other("Use --confirm to remove the package"));
            }
            let p = find(&id)?;
            let impact = compatibility::Index::new(&cat).impact(std::slice::from_ref(&id));
            pkg::uninstall_profile(root, &id, &p.sha256)?;
            return Ok(json!({"changed":true,"impact":impact}));
        }
        Packages::Source { id, url } => {
            find(&id)?;
            if url.is_empty() {
                map.remove(&id);
            } else {
                updates::repo(&url)?;
                map.insert(id, url);
            }
            catalog::atomic(
                &root.join("GateKit/sources.json"),
                &serde_json::to_vec_pretty(&map)?,
            )?;
        }
        Packages::Update {
            id,
            options,
            preview,
        } => {
            let old = find(&id)?;
            let source = repository(old, &map);
            let artifact = options.artifact(
                source.as_deref(),
                &old.manifest.version,
                Some(&old.recommended_name),
                job,
            )?;
            let Some(file) = artifact.file else {
                return Ok(artifact.status);
            };
            return replace(
                root,
                &cat,
                old,
                Replacement::Update(&file.path, artifact.status["version"].as_str()),
                preview,
                job,
            );
        }
        Packages::Redeploy { id, from, preview } => {
            use std::path::{Component, Prefix};
            let local = std::path::absolute(from)?;
            if !matches!(local.components().next(),Some(Component::Prefix(p))
                if matches!(p.kind(),Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            {
                return Err(io::Error::other("Choose a local GKM or package folder"));
            }
            return replace(
                root,
                &cat,
                find(&id)?,
                Replacement::Redeploy(&local),
                preview,
                job,
            );
        }
    }
    Ok(json!({"changed":true}))
}

enum Replacement<'a> {
    Update(&'a Path, Option<&'a str>),
    Redeploy(&'a Path),
}

fn replace(
    root: &Path,
    cat: &pkg::Catalog,
    old: &Package,
    action: Replacement<'_>,
    preview: bool,
    job: &Job,
) -> io::Result<Value> {
    let mods = &root.join("GateKitMods");
    let state = &root.join("GateKit/Player");
    let id = &old.manifest.id;
    let version = &old.manifest.version;
    let path = match action {
        Replacement::Update(path, _) | Replacement::Redeploy(path) => path,
    };
    let next = candidate(
        path,
        match action {
            Replacement::Update(_, tag) => tag,
            _ => None,
        },
    )?;
    let m = &next.manifest;
    let reject = |reason: &str| {
        io::Error::other(format!(
            "{reason}. Installed {id} {version}. Candidate {} {}.",
            m.id, m.version
        ))
    };
    if m.id != *id {
        return Err(reject("Package ID mismatch"));
    }
    match action {
        Replacement::Update(_, _) => {
            if Version::parse(&m.version).map_err(io::Error::other)?
                <= Version::parse(version).map_err(io::Error::other)?
            {
                return Err(reject("An update requires a newer version"));
            }
        }
        Replacement::Redeploy(_) if m.version != *version => {
            return Err(reject("Redeployment requires the same version"));
        }
        Replacement::Redeploy(_) => {}
    }
    if !pkg::managed(mods, old)? {
        return Err(reject(
            "Manager can only replace an unmodified package that it installed",
        ));
    }
    if preview {
        let proposed = pkg::preview(mods, state, player::BUILD, Some(old), &next)?;
        return package_preview(root, cat, &proposed, &[&next]);
    }
    if !m.supports_build(player::BUILD) || !m.supports_api() {
        return Err(reject(&format!(
            "Requires GateKit API {} and game builds {:?}. Selected build {}",
            m.api,
            m.builds,
            player::BUILD
        )));
    }
    pkg::check_update(cat, state, player::BUILD, old, &next)?;
    job.step("Applying package update")?;
    Ok(json!(pkg::install_reviewed(
        mods,
        path,
        true,
        Some(&next.sha256),
        Some(&old.sha256)
    )?))
}
