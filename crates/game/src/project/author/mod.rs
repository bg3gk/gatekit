//! Build author inputs into the same package tree used by loose projects.
use super::*;
use crate::content::modules;
use gatekit_packages::{
    Manifest,
    projection::{Data, Member, standalone},
    resources::{Action, Index, Key, Operation},
};
use gatekit_session::packages::source::Source;
mod assembly;
mod metadata;
pub use metadata::Module;

/// A self-contained starting point that needs neither Cargo nor a downloaded SDK.
pub fn data_template(id: &str) -> io::Result<String> {
    gatekit_packages::id(id)?;
    let (publisher, title) = id.split_once('/').unwrap();
    Ok(format!(
        r#"[package]
id = "{id}"
title = "{title}"
author = "{publisher}"
version = "1.0.0"
description = "Example data for {title}."
api = {}
side = "client"

[[content.schemas]]
id = "{id}/rule"
directory = "Rules"
fields = [{{ path = ["enabled"], kind = "boolean", reset = false }}]

[[content.operations]]
record = {{ schema = "{id}/rule", id = "sample" }}
ordinal = 0
action = {{ action = "create", value = {{ enabled = true }} }}
"#,
        gatekit_sdk::ABI
    ))
}

pub fn manifest_bytes(project: &Path) -> io::Result<Vec<u8>> {
    let package = Project::read(project)?
        .package
        .ok_or_else(|| fail("Missing [package]"))?;
    Ok(toml::to_string(&package)
        .map_err(io::Error::other)?
        .into_bytes())
}

/// Assemble a fresh loose package from an author project and an optional
/// externally compiled entry. Check the same files as the CLI packer.
pub fn stage(root: &Path, destination: &Path, entry: Option<&Path>) -> io::Result<Index> {
    let root = crate::profile::resolve(root)?;
    let project = Project::read(&root.join("gatekit.toml"))?;
    let mut manifest = project.package.ok_or_else(|| fail("Missing [package]"))?;
    let bytes = entry.map(fs::read).transpose()?;
    fs::create_dir(destination)?;
    project.content.assemble(
        &root,
        Some(destination),
        &mut manifest,
        project.build.as_ref(),
        bytes.as_deref(),
    )
}

#[cfg(test)]
pub(crate) mod samples {
    use crate as gatekit_game;
    include!("../../../../../sdk/tests/samples.rs");
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Gkm,
    Pak,
}

/// Only the author can identify features that may be absent in vanilla BG3.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Runtime,
    Resources,
    Prepare,
    Dependencies,
    Deployment,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    records: Vec<Record>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    #[serde(default)]
    path: Vec<String>,
    original: Option<Value>,
    action: Action,
}

fn create(root: &Path, name: &str) -> io::Result<File> {
    gatekit_packages::path::relative(name)?;
    let path = root.join(name);
    let mut guards = vec![];
    let mut current = root.to_owned();
    for part in name.split('/').take(name.split('/').count() - 1) {
        current.push(part);
        if !current.try_exists()? {
            fs::create_dir(&current)?;
        }
        guards.push(gatekit_session::packages::source::directory(&current)?);
    }
    File::create_new(path)
}

impl Content {
    fn mapping(&self, dir: &str) -> io::Result<&str> {
        if let Some((_, id)) = self
            .directories
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(dir))
        {
            if id == "BG3"
                || self.requires.contains_key(id)
                || self.schemas.iter().any(|s| s.id == *id)
            {
                return Ok(id);
            }
            return Err(fail(&format!(
                "Unknown resource mapping Data/{dir} to {id}"
            )));
        }
        let ids = self
            .schemas
            .iter()
            .filter(|s| s.directory.eq_ignore_ascii_case(dir))
            .map(|s| s.id.as_str())
            .chain(dir.eq_ignore_ascii_case("BG3").then_some("BG3"))
            .collect::<Vec<_>>();
        match ids.as_slice() {
            [id] => Ok(id),
            [] => Err(fail(&format!("No resource type for Data/{dir}"))),
            _ => Err(fail(&format!(
                "Ambiguous Data/{dir}: {}. Set content.directories",
                ids.join(", ")
            ))),
        }
    }

    fn collect(
        &mut self,
        root: &Path,
        manifest: &Manifest,
        stage: &mut assembly::Assembly<'_>,
    ) -> io::Result<()> {
        let mut names = BTreeSet::new();
        for dir in self.directories.keys() {
            if !names.insert(dir.to_ascii_lowercase()) {
                return Err(fail("Ambiguous content.directories mapping"));
            }
            gatekit_packages::path::component(dir)?;
            self.mapping(dir)?;
        }
        let mut ids = BTreeSet::new();
        for module in &self.modules {
            module.validate()?;
            if !ids.insert(module.uuid.to_ascii_lowercase()) {
                return Err(fail("Duplicate module UUID"));
            }
            let xml = module.render(root, manifest)?;
            stage.bytes(
                &format!("Data/Mods/{}/meta.lsx", module.folder),
                xml.as_bytes(),
            )?;
        }
        let data = root.join("Data");
        if !data.try_exists()? {
            return Ok(());
        }
        let mut source = Source::folder(&data)?;
        for file in source.files().cloned().collect::<Vec<_>>() {
            let (dir, name) = file
                .split_once('/')
                .ok_or_else(|| fail("Expected Data/<type>/<file>"))?;
            let kind = self.mapping(dir)?.to_owned();
            if kind == "BG3" {
                stage.copy(&format!("Data/{name}"), &mut source, &file)?;
            } else {
                if !file.ends_with(".toml") {
                    return Err(fail("Expected a TOML resource document"));
                }
                let bytes = source.bytes(&file, 16 << 20)?;
                let input: Document =
                    toml::from_str(std::str::from_utf8(&bytes).map_err(io::Error::other)?)
                        .map_err(|e| fail(&format!("Data/{file}: {e}")))?;
                for record in input.records {
                    self.operations.push(Operation {
                        record: Key {
                            schema: kind.clone(),
                            id: record.id,
                        },
                        path: record.path,
                        native: None,
                        action: record.action,
                        original: record.original,
                        ordinal: 0,
                    });
                }
            }
        }
        Ok(())
    }
}

pub fn capabilities(manifest: &Manifest, index: &Index) -> BTreeSet<Capability> {
    use Capability::*;
    let mut result = BTreeSet::new();
    if manifest.entry.is_some() || !manifest.contracts.is_empty() {
        result.insert(Runtime);
    }
    if !manifest.generators.is_empty() {
        result.insert(Prepare);
    }
    if !manifest.dependencies.is_empty()
        || !manifest.conflicts.is_empty()
        || !manifest.load_before.is_empty()
        || !manifest.load_after.is_empty()
    {
        result.insert(Dependencies);
    }
    if !manifest.deploy.is_empty() {
        result.insert(Deployment);
    }
    if !manifest.resources.is_empty()
        || !index.requires.is_empty()
        || !index.schemas.is_empty()
        || !index.operations.is_empty()
    {
        result.insert(Resources);
    }
    result
}

pub fn export(root: &Path, index: &Index, output: &mut File) -> io::Result<()> {
    let files = index
        .files
        .iter()
        .filter(|file| matches!(file.role.as_str(), "game" | "pak"))
        .map(|file| (file, root.join(&file.member)))
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Err(fail("Standalone PAK requires native BG3 data"));
    }
    let members = files
        .iter()
        .map(|(file, path)| Member {
            name: &file.member,
            data: Data::File(path),
            game_path: file.path.as_deref(),
        })
        .collect::<Vec<_>>();
    standalone::write(output, &members)
}

pub fn inspect_pak(path: &Path) -> io::Result<Value> {
    standalone::validate(path)?;
    let mut issues = vec![];
    let modules = modules::inspect(path, &mut issues)?;
    let mut ids = BTreeSet::new();
    for module in &modules {
        if !ids.insert(&module.uuid) {
            return Err(fail("Duplicate UUID in native package"));
        }
    }
    Ok(json!({"modules":modules,"issues":issues,"sha256":digest(path)?}))
}

pub fn imported_manifest(id: &str, report: &Value) -> io::Result<Manifest> {
    let first = &report["modules"][0];
    let title = first["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let description = first["description"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 16 << 10)
        .unwrap_or(title);
    let author = first["author"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| id.split('/').next().unwrap_or(id));
    let version = first["version"]
        .as_str()
        .and_then(|v| v.rsplit_once('.'))
        .map(|(version, rev)| format!("{version}+{rev}"))
        .unwrap_or_else(|| "1.0.0".into());
    let manifest: Manifest = serde_json::from_value(
        json!({"id":id,"title":title,"description":description,"author":author,"version":version,"api":gatekit_sdk::ABI,"side":"client"}),
    )?;
    gatekit_session::packages::validate::manifest(
        toml::to_string(&manifest)
            .map_err(io::Error::other)?
            .as_bytes(),
    )
}
