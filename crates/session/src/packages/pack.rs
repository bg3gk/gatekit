//! Derive the same content index for loose and distributed packages.
use super::{
    Package, Source, invalid,
    source::{self, Inventory},
    verify,
};
use crate::{resolve, write_new};
use gatekit_packages::{
    Manifest, cbor,
    projection::{self, Data, Member},
    resources::{File, Index},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::Path};

pub(super) fn paths(index: &Index) -> BTreeMap<String, String> {
    index
        .files
        .iter()
        .filter_map(|file| Some((file.member.clone(), file.path.clone()?)))
        .collect()
}

fn role<'a>(manifest: &Manifest, name: &'a str) -> (&'static str, Option<&'a str>) {
    if manifest.generators.values().any(|g| g.wasm == name) {
        return ("generator", None);
    }
    if manifest.entry.as_deref() == Some(name) {
        return ("entry", None);
    }
    if manifest.deploy.values().any(|src| src == name) {
        return ("deploy", None);
    }
    if name == "content.pak" {
        return ("pak", None);
    }
    if let Some(path) = name.strip_prefix("Data/") {
        return ("game", Some(path));
    }
    ("asset", None)
}

impl Source {
    pub fn resource_index(
        &mut self,
        manifest: &Manifest,
        inventory: &Inventory,
    ) -> io::Result<Index> {
        let supplied = if inventory.files.contains_key("index.cbor") {
            Some(Index::decode(&self.bytes("index.cbor", 64 << 20)?)?)
        } else {
            None
        };
        let index = build_index(
            manifest,
            &inventory.files,
            supplied.clone().unwrap_or_default(),
            |name| self.size(name),
        )?;
        if supplied.is_some_and(|original| original != index) {
            return Err(invalid(
                "Resource index differs from package identity, mappings or contents",
            ));
        }
        Ok(index)
    }
}

/// Author validation uses the same mappings and build identity without
/// writing another copy of the source assets.
pub fn build_index(
    manifest: &Manifest,
    files: &BTreeMap<String, String>,
    mut index: Index,
    size: impl Fn(&str) -> io::Result<u64>,
) -> io::Result<Index> {
    for name in manifest
        .entry
        .iter()
        .chain(manifest.deploy.values())
        .chain(manifest.resources.values())
    {
        if matches!(
            name.as_str(),
            "manifest.toml" | "index.cbor" | "index.lspk" | "content.pak"
        ) {
            return Err(invalid(
                "Package service members cannot be used as private assets",
            ));
        }
    }
    index.package = manifest.id.clone();
    index.build.clear();
    index.files.clear();
    for (member, digest) in files {
        if matches!(member.as_str(), "manifest.toml" | "index.cbor") {
            continue;
        }
        let (role, path) = role(manifest, member);
        index.files.push(File {
            member: member.clone(),
            role: role.into(),
            path: path.map(str::to_owned),
            length: size(member)?,
            digest: digest.clone(),
        });
    }
    let mut hash = Sha256::new();
    hash.update(
        files
            .get("manifest.toml")
            .ok_or_else(|| invalid("Missing package manifest"))?
            .as_bytes(),
    );
    hash.update(cbor::encode(&index)?);
    index.build = format!("{:x}", hash.finalize());
    index.validate()?;
    if manifest.entry.is_none()
        && manifest.resources.is_empty()
        && manifest.deploy.is_empty()
        && manifest.generators.is_empty()
        && index.operations.is_empty()
        && index.schemas.is_empty()
        && !index
            .files
            .iter()
            .any(|file| matches!(file.role.as_str(), "game" | "pak"))
    {
        return Err(invalid("A data package needs at least one resource"));
    }
    Ok(index)
}

/// Write a deterministic GKM while the original validated handles remain pinned.
pub fn pack(directory: &Path, destination: &Path) -> io::Result<Package> {
    let mut input = Source::folder(directory)?;
    let (package, inventory) = input.checked_package()?;
    let absolute = std::path::absolute(destination)?;
    let filename = absolute
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| invalid("Expected GKM filename"))?;
    source::component(filename)?;
    if !absolute
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gkm"))
    {
        return Err(invalid("Expected a new .gkm archive"));
    }
    let parent = resolve(absolute.parent().unwrap())?;
    if parent.starts_with(&input.root) {
        return Err(invalid("Write the archive outside its source package"));
    }
    let _parent = source::directory(&parent)?;
    let output = parent.join(filename);
    let index = input.resource_index(&package.manifest, &inventory)?;
    let encoded = index.encode()?;
    let paths = paths(&index);
    let files: Vec<_> = inventory
        .files
        .keys()
        .filter(|name| *name != "index.cbor")
        .map(|name| (name, input.root.join(name)))
        .collect();
    let mut members: Vec<_> = files
        .iter()
        .map(|(name, path)| Member {
            name,
            data: Data::File(path),
            game_path: paths.get(*name).map(String::as_str),
        })
        .collect();
    members.push(Member {
        name: "index.cbor",
        data: Data::Bytes(&encoded),
        game_path: None,
    });
    let flags = if paths
        .values()
        .any(|path| path.to_ascii_lowercase().ends_with(".bk2"))
    {
        2
    } else {
        0
    };
    write_new(&output, |file| projection::write(file, &members, flags, 0))?;
    let packed = verify(&output)?;
    if packed.sha256 != package.sha256 || packed.manifest != package.manifest {
        return Err(invalid("Archive contents differ from the source package"));
    }
    Ok(packed)
}
