//! All destinations are relative to the selected private profile. Project files
//! are data, never shell commands. Deployment runs under the same lock as BG3.
use crate::{appcontainer::Container, checked, digest, fail, installation, validate_writable_file};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
pub mod author;
#[cfg(test)]
mod tests;
mod transaction;
pub const PLAYER: &str = "Home/AppData/Local/Larian Studios/Baldur's Gate 3";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub sdk: String,
    pub package: String,
    #[serde(default)]
    pub features: BTreeSet<String>,
    #[serde(default)]
    pub files: BTreeSet<String>,
}
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Project {
    pub package: Option<gatekit_packages::Manifest>,
    pub content: Content,
    pub build: Option<Build>,
    pub profile: Option<String>,
    pub renderer: Option<String>,
    pub hidden: bool,
    pub sound: bool,
    pub intro: bool,
    pub save: Option<String>,
    pub level: Option<String>,
    pub files: Vec<Mapping>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Content {
    pub targets: BTreeSet<author::Target>,
    pub pak_optional: BTreeSet<author::Capability>,
    pub directories: BTreeMap<String, String>,
    pub modules: Vec<author::Module>,
    pub variant: String,
    pub schemas: Vec<gatekit_packages::resources::Schema>,
    pub operations: Vec<gatekit_packages::resources::Operation>,
    pub requires: BTreeMap<String, String>,
    pub sources: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contributions {
    operations: Vec<gatekit_packages::resources::Operation>,
}

impl Content {
    fn index(self, root: &Path) -> io::Result<gatekit_packages::resources::Index> {
        use gatekit_packages::resources::Index;
        let mut operations = self.operations;
        for source in self.sources {
            gatekit_packages::path::relative(&source)?;
            let file = root.join(source);
            if crate::profile::resolve(&file)? != file || checked(&file)?.len() > 16 << 20 {
                return Err(fail("Invalid contribution source"));
            }
            let data: Contributions =
                toml::from_str(&fs::read_to_string(file)?).map_err(io::Error::other)?;
            operations.extend(data.operations);
        }
        for (i, op) in operations.iter_mut().enumerate() {
            op.ordinal = i as u64;
        }
        Ok(Index {
            variant: self.variant,
            schemas: self.schemas,
            requires: self.requires,
            operations,
            ..Index::default()
        })
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub source: PathBuf,
    pub target: Option<String>,
}
impl Project {
    /// Resolve the author shorthand before assembling a package or shipping
    /// an SDK example. Installed manifests only accept numeric lists.
    pub fn pin_reference_build(document: &mut toml::Table) -> bool {
        if let Some(builds) = document
            .get_mut("package")
            .and_then(|p| p.get_mut("builds"))
            && builds.as_str() == Some("reference")
        {
            *builds = toml::Value::Array(vec![i64::from(gatekit_session::BUILD).into()]);
            return true;
        }
        false
    }

    pub fn read(file: &Path) -> io::Result<Self> {
        if !checked(file)?.is_file() {
            return Err(fail("Expected a gatekit.toml file"));
        }
        let mut document: toml::Table =
            toml::from_str(&fs::read_to_string(file)?).map_err(io::Error::other)?;
        Self::pin_reference_build(&mut document);
        let config: Self = document.try_into().map_err(io::Error::other)?;
        if config.level.is_some() && config.save.is_some() {
            return Err(fail("Choose a save or a level"));
        }
        Ok(config)
    }
    pub fn init(file: &Path, profile: &str) -> io::Result<()> {
        let template = format!(
            "profile = {}\n# renderer = \"dx11\"\n# hidden = true\n\n# [[files]]\n# source = \"dist/MyMod.zip\"\n\n# [[files]]\n# source = \"target/release/my_mod.dll\"\n# target = \"bin/version.dll\"\n",
            toml::Value::String(profile.into())
        );
        File::create_new(file)?.write_all(template.as_bytes())
    }
}

pub use gatekit_packages::path::windows_component as component;

pub(crate) use gatekit_packages::path::{LOADER, ORIGINAL_DLL, key};

pub(crate) fn package_target(name: &str) -> io::Result<()> {
    gatekit_packages::path::package_target(name, |leaf| {
        installation::stock_images()
            .keys()
            .any(|stock| stock.eq_ignore_ascii_case(leaf))
    })
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Item {
    pub hash: String,
    owner: PathBuf,
    /// Local selections may change before the next launch retires a deployed copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    /// Digest of the source PAK and the exact replacement members.
    #[serde(skip_serializing_if = "Option::is_none")]
    projection: Option<String>,
}
type Receipt = BTreeMap<String, Item>;
const RECEIPT: &str = "GateKit/deployment.json";
fn validate_settings(path: &Path) -> io::Result<()> {
    if checked(path)?.len() > 16 * 1024 * 1024 {
        return Err(fail("Module settings file exceeds 16 MiB"));
    }
    crate::mods::selected(&fs::read_to_string(path)?)?;
    Ok(())
}
pub(crate) fn receipt(root: &Path) -> io::Result<Receipt> {
    let f = root.join(RECEIPT);
    checked(f.parent().unwrap())?;
    if !f.try_exists()? {
        return Ok(Receipt::new());
    }
    validate_writable_file(&f)?;
    let items: Receipt = serde_json::from_reader(File::open(f)?).map_err(io::Error::other)?;
    let mut seen = BTreeSet::new();
    for (name, item) in &items {
        if key(name)? != *name
            || !seen.insert(name.to_lowercase())
            || item.projection.as_ref().is_some_and(|digest| {
                !item.local
                    || !name.starts_with("Mods/")
                    || digest.len() != 64
                    || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            })
            || (item.original.is_some() && name != "modsettings.lsx" && name != LOADER)
            || (name == LOADER
                && item.original.as_ref()
                    != crate::installation::stock_images().get("bink2w64.dll"))
        {
            return Err(fail("Invalid deployment receipt"));
        }
    }
    Ok(items)
}

struct Destination {
    data: PathBuf,
    root: PathBuf,
    // Present only for the verified Windows AppContainer view. Ordinary
    // destinations retain the existing profile-relative Home layout.
    player: Option<PathBuf>,
}
impl Destination {
    fn ordinary(root: &Path) -> io::Result<Self> {
        // A caller with a direct path to a private view must not retire its
        // receipt against the unused workspace Home, leaving real mods live.
        if Container::from_view(&crate::profile::resolve(root)?)?.is_some() {
            return Err(fail("Use Player to deploy to an AppContainer view"));
        }
        Ok(Self {
            root: root.to_owned(),
            data: installation::data(root)?,
            player: None,
        })
    }

    fn container(root: &Path, ac: &Container) -> io::Result<Self> {
        let player = ac.player();
        if root != ac.base().join("GameView/Workspace")
            || crate::profile::resolve(root)? != root
            || crate::profile::resolve(&player)? != player
            || !player.starts_with(ac.home())
        {
            return Err(fail("Unexpected AppContainer deployment route"));
        }
        let data = installation::data(root)?;
        if data != root.join("Game/Data") || crate::profile::resolve(&data)? != data {
            return Err(fail("Unexpected AppContainer data view"));
        }
        Ok(Self {
            data,
            root: root.to_owned(),
            player: Some(player),
        })
    }

    fn path(&self, name: &str) -> io::Result<PathBuf> {
        let name = key(name)?;
        if self.player.is_some()
            && let Some(file) = name.strip_prefix("bin/")
        {
            // Applies during rollback as well as normal publication.
            if name != LOADER
                && (file.eq_ignore_ascii_case("Galaxy64.dll")
                    || gatekit_session::STOCK_BIN
                        .lines()
                        .filter_map(|line| line.split_once(' '))
                        .any(|(_, stock)| stock.eq_ignore_ascii_case(file)))
            {
                return Err(fail("A Player project cannot replace a stock game binary"));
            }
        }
        let (base, tail) = match (name.split_once('/'), &self.player) {
            (Some(("Data", tail)), _) => (&self.data, tail.to_owned()),
            (Some(("bin", _)), _) => (&self.root, format!("Game/{name}")),
            (Some(("Mods", _)), Some(player)) => (player, name),
            (None, Some(player)) => (player, "PlayerProfiles/Public/modsettings.lsx".to_owned()),
            (Some(("Mods", _)), None) => (&self.root, format!("{PLAYER}/{name}")),
            _ => (
                &self.root,
                format!("{PLAYER}/PlayerProfiles/Public/modsettings.lsx"),
            ),
        };
        let mut path = base.clone();
        checked(&path)?;
        for c in Path::new(&tail).parent().unwrap().components() {
            path.push(c);
            if !path.try_exists()? {
                fs::create_dir(&path)?;
            }
            if !checked(&path)?.is_dir() {
                return Err(fail("Non-private deployment path"));
            }
        }
        let file = base.join(tail);
        if fs::symlink_metadata(&file).is_ok() {
            validate_writable_file(&file)?;
            if self.player.is_some() && crate::profile::resolve(&file)? != file {
                return Err(fail("Unexpected AppContainer destination alias"));
            }
        }
        Ok(file)
    }
}

pub(crate) struct Collect<'a> {
    step: crate::content::Step<'a>,
    previous: Option<(&'a Destination, &'a Receipt)>,
    projections: BTreeMap<String, String>,
    scratch: PathBuf,
    held: Vec<File>,
    pub(crate) items: BTreeMap<String, (PathBuf, String)>,
    seen: BTreeSet<String>,
    limit: u64,
}
impl<'a> Collect<'a> {
    pub(crate) fn local_bundle(
        root: &Path,
        path: &Path,
        step: crate::content::Step<'a>,
    ) -> io::Result<Self> {
        let mut files = Self::new(root);
        files.step = step;
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or_else(|| fail("Invalid bundle path"))?;
        let target = if path.is_dir()
            && ["data", "bin", "mods"].contains(&name.to_ascii_lowercase().as_str())
        {
            Some(name.into())
        } else if path.is_file() && name.to_ascii_lowercase().ends_with(".dll") {
            Some(format!("bin/{name}"))
        } else {
            None
        };
        files.add(
            root,
            &Mapping {
                source: path.to_owned(),
                target,
            },
        )?;
        if files.items.is_empty() {
            return Err(fail("Empty BG3 mod bundle"));
        }
        for name in files.items.keys() {
            package_target(name)?;
            if name == "modsettings.lsx" {
                return Err(fail("Use the BG3 Mods order to change module settings"));
            }
        }
        Ok(files)
    }

    fn new(root: &Path) -> Self {
        Self {
            step: &|_| Ok(()),
            previous: None,
            projections: BTreeMap::new(),
            scratch: root.join("GateKit"),
            held: Vec::new(),
            items: BTreeMap::new(),
            seen: BTreeSet::new(),
            limit: 16 << 30,
        }
    }

    pub(crate) fn generated(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        // BG3 may reset modsettings.lsx to the original contents. The journal
        // needs an independent copy of the intended settings to repair it.
        if name.starts_with("Data/")
            && self.reuse(name, |item| {
                item.hash == format!("{:x}", Sha256::digest(bytes))
            })?
        {
            return Ok(());
        }
        self.stage(name, |temp| temp.write_all(bytes))
    }

    // The journal still hashes the destination under the view lease and
    // rejects external changes. A missing file must be regenerated normally.
    fn reuse(&mut self, name: &str, matches: impl FnOnce(&Item) -> bool) -> io::Result<bool> {
        let Some((dest, old)) = self.previous else {
            return Ok(false);
        };
        let Some(item) = old.get(name).filter(|item| matches(item)) else {
            return Ok(false);
        };
        let path = dest.path(name)?;
        if !path.try_exists()? {
            return Ok(false);
        }
        if !self.seen.insert(name.to_lowercase()) {
            return Err(fail(&format!("Duplicate project target {name}")));
        }
        self.items
            .insert(name.to_owned(), (path, item.hash.clone()));
        Ok(true)
    }
    /// Apply a field edit at the winning virtual path. A separate loose
    /// provider may already own that path in this deployment.
    fn publish_stats(
        &mut self,
        outputs: gatekit_packages::stats::Outputs,
        imported: &mut BTreeSet<String>,
    ) -> io::Result<()> {
        for (path, (source_digest, bytes)) in outputs {
            let target = format!("Data/{path}");
            package_target(&target)?;
            if let Some((source, hash)) = self.items.get(&target) {
                if *hash != source_digest {
                    return Err(fail(&format!(
                        "Native Stats source changed or conflicts with another provider: {target}"
                    )));
                }
                self.derived_loose(&target, &source.clone(), &bytes)?;
            } else {
                self.generated(&target, &bytes)?;
            }
            imported.insert(target);
        }
        Ok(())
    }
    /// A generated loose resource may supersede only the exact imported
    /// source already claimed by this transaction.
    pub(crate) fn derived_loose(
        &mut self,
        name: &str,
        source: &Path,
        bytes: &[u8],
    ) -> io::Result<()> {
        if self.items.get(name).is_none_or(|(path, _)| path != source) {
            return Err(fail("Cannot project another provider's loose resource"));
        }
        self.items.remove(name);
        self.seen.remove(&name.to_lowercase());
        self.generated(name, bytes)
    }

    pub(crate) fn derived(
        &mut self,
        name: &str,
        source: &Path,
        replacements: &BTreeMap<String, Vec<u8>>,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        if self
            .items
            .get(name)
            .is_none_or(|(input, _)| input != source)
        {
            return Err(fail("Cannot replace a target owned outside this import"));
        }
        let mut hash = Sha256::new();
        hash.update(b"GateKit LSPK 18 projection 1");
        hash.update(&self.items[name].1);
        for (member, bytes) in replacements {
            hash.update((member.len() as u64).to_le_bytes());
            hash.update(member.as_bytes());
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        let key = format!("{:x}", hash.finalize());
        self.items.remove(name);
        self.seen.remove(&name.to_lowercase());
        if !self.reuse(name, |item| item.projection.as_ref() == Some(&key))? {
            self.stage(name, write)?;
        }
        self.projections.insert(name.to_owned(), key);
        Ok(())
    }
    fn stage(
        &mut self,
        name: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
        let path = self
            .scratch
            .join(format!(".generated-{}", crate::profile::unique()?));
        let mut temp = File::options()
            .create_new(true)
            .write(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&path)?;
        write(&mut temp)?;
        temp.sync_all()?;
        self.held.push(temp);
        self.file(name, path)
    }
    pub(crate) fn file(&mut self, name: &str, src: PathBuf) -> io::Result<()> {
        let name = key(name)?;
        if !self.seen.insert(name.to_lowercase()) {
            return Err(fail(&format!("Duplicate project target {name}")));
        }
        if name == "modsettings.lsx" {
            validate_settings(&src)?;
        }
        let sha = crate::content::hash(&src, self.step, &name)?;
        self.items.insert(name, (src, sha));
        Ok(())
    }
    fn walk(&mut self, src: &Path, mount: &str) -> io::Result<()> {
        if checked(src)?.is_dir() {
            for entry in fs::read_dir(src)? {
                let e = entry?;
                let name = e
                    .file_name()
                    .into_string()
                    .map_err(|_| fail("Invalid file name"))?;
                self.walk(&e.path(), &join(mount, &name))?;
            }
            Ok(())
        } else {
            self.file(mount, src.to_owned())
        }
    }
    fn archive(&mut self, src: &Path, mount: &str) -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
        let mut zip = zip::ZipArchive::new(File::open(src)?)?;
        if zip.len() > 65536 {
            return Err(fail("Too many files in mod ZIP"));
        }
        for i in 0..zip.len() {
            let entry = zip.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            if !entry.is_file() || entry.enclosed_name().is_none() {
                return Err(fail("Invalid ZIP member"));
            }
            let name = if mount.is_empty()
                && !entry.name().contains(['/', '\\'])
                && entry.name().to_lowercase().ends_with(".pak")
            {
                key(&format!("Mods/{}", entry.name()))?
            } else {
                key(&join(mount, entry.name()))?
            };
            let out = self
                .scratch
                .join(format!(".unpack-{}", crate::profile::unique()?));
            let size = entry.size();
            if name == "modsettings.lsx" && size > 16 * 1024 * 1024 {
                return Err(fail("Module settings file exceeds 16 MiB"));
            }
            self.limit = self
                .limit
                .checked_sub(size)
                .ok_or_else(|| fail("Mod archive exceeds 16 GiB"))?;
            // Windows removes exactly this new object even after an interrupted
            // deployment. Never claim or recursively purge a staging directory.
            let mut temp = File::options()
                .write(true)
                .create_new(true)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(&out)?;
            if crate::content::transfer(entry.take(size + 1), &mut temp, self.step, &name)? != size
            {
                return Err(fail("Incomplete ZIP member"));
            }
            self.held.push(temp);
            self.file(&name, out)?;
        }
        Ok(())
    }
    fn add(&mut self, base: &Path, m: &Mapping) -> io::Result<()> {
        let src = base.join(&m.source);
        let meta = checked(&src).map_err(|e| fail(&format!("{}: {e}", src.display())))?;
        let target = m
            .target
            .as_deref()
            .unwrap_or("")
            .trim_end_matches(['\\', '/']);
        let filename = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| fail("Expected mod source path"))?;
        if meta.is_dir() {
            self.walk(&src, target)
        } else if filename.to_lowercase().ends_with(".zip") {
            self.archive(&src, target)
        } else if !target.is_empty() {
            self.file(target, src)
        } else if filename.to_lowercase().ends_with(".pak") {
            self.file(&format!("Mods/{filename}"), src)
        } else if filename.eq_ignore_ascii_case("modsettings.lsx") {
            self.file("modsettings.lsx", src)
        } else {
            Err(fail(
                "Specify target for individual files, e.g. bin/version.dll",
            ))
        }
    }

    fn project(&mut self, path: &Path) -> io::Result<()> {
        let spec = Project::read(path)?;
        let base = path
            .parent()
            .ok_or_else(|| fail("Missing project directory"))?;
        for m in &spec.files {
            self.add(base, m)?;
        }
        Ok(())
    }
}
fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

pub(crate) fn recover(root: &Path) -> io::Result<()> {
    let container = Container::from_view(root)?;
    let dest = match &container {
        Some(ac) => Destination::container(root, ac)?,
        None => Destination::ordinary(root)?,
    };
    transaction::recover(&dest)
}

/// Caller holds the exclusive profile lock. A single project may replace only
/// its own unchanged files. Other projects can coexist in the same profile.
pub fn sync(root: &Path, project: &Path) -> io::Result<Value> {
    let path = fs::canonicalize(project)?;
    let dest = Destination::ordinary(root)?;
    transaction::recover(&dest)?;
    let old = receipt(root)?;
    let mut inputs = Collect::new(root);
    inputs.project(&path)?;
    transaction::apply(&dest, &path, &old, &inputs.items)
}

pub fn deploy(root: &Path, project: &Path) -> io::Result<Value> {
    let _lock = crate::profile::lock(root)?;
    let source = crate::profile::verify(root)?;
    let value = sync(root, project)?;
    crate::game_view::prepare(&source, root)?;
    Ok(value)
}

/// Deploy only package-owned loose Public resources and, when needed for
/// Unicode SDL paths, the verified Player runtime. This uses the same journal
/// and ownership checks as developer projects but a separate, stable owner.
/// The caller holds the profile lock. An empty list retires previous assets.
pub(crate) fn sync_resources(
    root: &Path,
    resources: &[PathBuf],
    runtime: Option<&Path>,
) -> io::Result<()> {
    sync_selection(&Destination::ordinary(root)?, resources, runtime, None)
}

/// Publish exactly one selected project with the current package resources
/// under the installation view's lock. The next launch can deselect either
/// without leaving a second receipt or another project's loader active.
pub(crate) fn sync_player(
    root: &Path,
    resources: &[PathBuf],
    runtime: Option<&Path>,
    ac: &Container,
    project: Option<&Path>,
    active: &[crate::packages::Package],
    stats: crate::resources::PreparedFiles,
) -> io::Result<()> {
    let dest = Destination::container(root, ac)?;
    if let Some(runtime) = runtime {
        let hash = digest(&crate::profile::resolve(runtime)?)?;
        let expected = ac
            .base()
            .join("Code")
            .join(format!("runtime-{hash}"))
            .join(runtime_filename(runtime)?);
        if runtime != expected {
            return Err(fail("Expected the verified GateKit runtime projection"));
        }
        validate_writable_file(runtime)?;
    }
    let workspace = ac
        .base()
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| fail("Missing profile owner"))?;
    sync_packages(
        &dest,
        resources,
        runtime,
        project,
        active,
        Some(workspace),
        stats,
    )
}

fn runtime_filename(dll: &Path) -> io::Result<&str> {
    match dll.file_name().and_then(|s| s.to_str()) {
        Some(name @ ("GateKit.dll" | "GateKitMedia.dll")) => Ok(name),
        _ => Err(fail("Unexpected runtime filename")),
    }
}

fn sync_selection(
    dest: &Destination,
    resources: &[PathBuf],
    runtime: Option<&Path>,
    project: Option<&Path>,
) -> io::Result<()> {
    sync_packages(
        dest,
        resources,
        runtime,
        project,
        &[],
        None,
        Default::default(),
    )
}

// Review the actual collected outputs, including nested archive members.
fn validate_project(files: &Collect) -> io::Result<()> {
    for name in files.items.keys() {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("bin/") {
            if !lower.ends_with(".exe") {
                package_target(name)?;
            } else if matches!(
                lower.rsplit('/').next(),
                Some("bg3.exe" | "bg3_dx11.exe" | "gatekit_dx11.exe" | "gatekit_vulkan.exe")
            ) {
                return Err(fail("Reserved executable target"));
            }
        } else if lower.ends_with(".dll") || lower.ends_with(".exe") {
            return Err(fail("Native files must target the private bin"));
        }
    }
    Ok(())
}

fn sync_packages(
    dest: &Destination,
    resources: &[PathBuf],
    runtime: Option<&Path>,
    project: Option<&Path>,
    active: &[crate::packages::Package],
    workspace: Option<&Path>,
    stats: crate::resources::PreparedFiles,
) -> io::Result<()> {
    let root = &dest.root;
    transaction::recover(dest)?;
    let old = receipt(root)?;
    let owner = root.join("GateKit/package-resources");
    if dest.player.is_some() && old.values().any(|item| item.owner != owner) {
        return Err(fail("Another project owns files in this AppContainer view"));
    }
    let mut files = Collect::new(root);
    files.previous = Some((dest, &old));
    if let Some(path) = project {
        files.project(&crate::profile::resolve(path)?)?;
        if files.seen.contains(LOADER) || files.seen.contains(ORIGINAL_DLL) {
            return Err(fail("Stock DLL replacement requires a loader bundle"));
        }
        if files.seen.contains("bin/gatekit.dll") || files.seen.contains("bin/gatekitmedia.dll") {
            return Err(fail("The Player runtime belongs to GateKit"));
        }
    }
    validate_project(&files)?;
    for package in active {
        for (target, source) in &package.manifest.deploy {
            if dest.player.is_none() {
                return Err(fail("Package deployment requires a private profile"));
            }
            package_target(target)?;
            if workspace.is_some() && crate::content::changes::is_asset(target) {
                continue;
            }
            let path = crate::profile::resolve(&package.root.join(source))?;
            if !path.starts_with(&package.root) {
                return Err(fail("Deployment source escaped package"));
            }
            validate_writable_file(&path)?;
            files.file(target, path)?;
        }
    }
    let mut imported = BTreeSet::new();
    if let Some(workspace) = workspace {
        let settings = match files.items.get("modsettings.lsx") {
            Some((path, _)) => path.clone(),
            None if old.contains_key("modsettings.lsx") => {
                root.join("GateKit/modsettings.original.lsx")
            }
            None => dest.path("modsettings.lsx")?,
        };
        // Also allow enabling a module in an existing, unmanaged PAK or a
        // project archive. Ignore previous outputs due to be retired.
        let mut other = files
            .items
            .iter()
            .filter(|(name, _)| name.starts_with("Mods/"))
            .map(|(_, v)| v.0.clone())
            .collect::<Vec<_>>();
        if let Some(dir) = dest.player.as_ref().map(|p| p.join("Mods"))
            && dir.try_exists()?
        {
            for entry in fs::read_dir(crate::profile::resolve(&dir)?)? {
                let path = entry?.path();
                if path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("pak"))
                    && !old.contains_key(&format!(
                        "Mods/{}",
                        path.file_name().unwrap().to_string_lossy()
                    ))
                {
                    validate_writable_file(&path)?;
                    files.held.push(crate::profile_shot::pin(&path, false)?);
                    other.push(path);
                }
            }
        }
        let local = crate::content::deployment(workspace, &settings, &other, active)?;
        files.held.extend(local.pins);
        for (name, path) in local.files {
            files.file(&name, path)?;
            imported.insert(name);
        }
        crate::content::compile_content(
            workspace,
            active,
            local.assets,
            &mut files,
            &mut imported,
        )?;
        if let Some(xml) = local.settings {
            if files.items.remove("modsettings.lsx").is_none() {
                imported.insert("modsettings.lsx".into());
            }
            files.seen.remove("modsettings.lsx");
            files.generated("modsettings.lsx", xml.as_bytes())?;
        }
    }
    if files.items.contains_key(LOADER) {
        let game = installation::Base::read(&root.join("Game"))?;
        if !game.shared_media || game.build != Some(crate::player::BUILD) {
            return Err(fail("A loader needs a verified private installation"));
        }
        let hash = &game.bin["bink2w64.dll"];
        let original = if old.contains_key(LOADER) {
            dest.path(ORIGINAL_DLL)?
        } else {
            installation::original(&game.source.join("bin"), "bink2w64.dll", hash)?
        };
        files.file(ORIGINAL_DLL, original)?;
        if &files.items[ORIGINAL_DLL].1 != hash {
            return Err(fail("Loader backup is not the verified original DLL"));
        }
    }
    let mut inventory = crate::packages::ResourceLayout::default();
    for source in resources {
        if !source.is_absolute() {
            return Err(fail("Package resources require an absolute path"));
        }
        let public = crate::profile::resolve(&source.join("Public"))?;
        if !checked(&public)?.is_dir() {
            return Err(fail("Expected a Public directory in package resources"));
        }
        crate::validate_tree(&public, true)?;
        let before = files.items.len();
        files.walk(&public, "Data/Public")?;
        if files.items.len() == before {
            return Err(fail("Empty package Public directory"));
        }
    }
    files.publish_stats(stats.stats, &mut imported)?;
    {
        use crate::resources::direct::TARGET;
        let mut direct = stats.direct;
        for conflict in &direct.conflicts {
            if files
                .seen
                .contains(&format!("Data/{}", conflict.path).to_lowercase())
            {
                return Err(fail(&format!(
                    "Loose deployment also targets {}",
                    conflict.path
                )));
            }
        }
        if let Some(key) = direct.key()? {
            if !files.reuse(TARGET, |item| item.projection.as_ref() == Some(&key))? {
                files.stage(TARGET, |out| direct.write(out))?;
            }
            imported.insert(TARGET.into());
            files.projections.insert(TARGET.into(), key);
        }
    }
    for (index, (name, (file, _))) in files.items.iter().enumerate() {
        if let Some(relative) = name.strip_prefix("Data/Public/") {
            inventory.add(relative, Some((index, checked(file)?.len())))?;
        }
    }
    if let Some(dll) = runtime {
        files.file(&format!("bin/{}", runtime_filename(dll)?), dll.to_owned())?;
    }
    transaction::apply_local(
        dest,
        &owner,
        &old,
        &files.items,
        &imported,
        &files.projections,
    )?;
    Ok(())
}
