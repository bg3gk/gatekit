//! Read-only inputs and a fresh sibling directory prevent partial or
//! overlapping imports. A successful rename publishes the complete project.
use super::*;
use game::project::Content;
use gatekit_session::{
    hold_route,
    packages::{
        source::{Source, regular},
        validate,
    },
};
use std::io::Seek;

fn create(
    destination: &Path,
    write: impl FnOnce(&Path) -> io::Result<(Project, Value)>,
) -> io::Result<Value> {
    let absolute = std::path::absolute(destination)?;
    let parent = game::profile::resolve(
        absolute
            .parent()
            .ok_or_else(|| io::Error::other("Missing destination parent"))?,
    )?;
    let _hold = hold_route(&parent)?;
    let name = absolute
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::other("Missing project name"))?;
    game::project::component(name)?;
    let destination = parent.join(name);
    if destination.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Choose a new project directory",
        ));
    }
    let stage = scratch(&parent)?;
    let result = (|| {
        let (project, mut response) = write(&stage)?;
        let text = toml::to_string_pretty(&project).map_err(io::Error::other)?;
        let file = stage.join("gatekit.toml");
        fs::File::create_new(&file)?.write_all(text.as_bytes())?;
        super::inspect(&file)?;
        game::validate_tree(&stage, false)?;
        gatekit_session::publication::move_new(&stage, &destination)?;
        response["project"] = json!(destination.join("gatekit.toml"));
        Ok(response)
    })();
    if result.is_err() {
        game::validate_tree(&stage, false)?;
        fs::remove_dir_all(stage)?;
    }
    result
}

pub(crate) fn import_pak(source: &Path, destination: &Path, id: &str) -> io::Result<Value> {
    validate::id(id)?;
    let path = game::profile::resolve(source)?;
    let mut file = regular(&path)?;
    let report = author::inspect_pak(&path)?;
    let manifest = author::imported_manifest(id, &report)?;
    create(destination, |stage| {
        let package = stage.join("package");
        fs::create_dir(&package)?;
        let target = package.join("content.pak");
        file.rewind()?;
        io::copy(&mut file, &mut fs::File::create_new(&target)?)?;
        if game::digest(&target)? != report["sha256"] {
            return Err(io::Error::other("PAK changed during import"));
        }
        let project = Project {
            package: Some(manifest),
            content: Content {
                targets: BTreeSet::from([Target::Pak, Target::Gkm]),
                ..Default::default()
            },
            ..Default::default()
        };
        Ok((project, report))
    })
}

pub(crate) fn unpack_project(source: &Path, destination: &Path) -> io::Result<Value> {
    let mut source = Source::open(source)?;
    if !source.is_archive() {
        return Err(io::Error::other("Expected a GKM archive"));
    }
    let (pkg, _, index) = source.checked_index()?;
    // Preserve the declared contracts. Static inspection also discovers
    // generated DLL imports, which need not be repeated by the author.
    let manifest = validate::manifest(&source.bytes("manifest.toml", 64 << 10)?)?;
    create(destination, |stage| {
        for file in &index.files {
            let rel = if let Some(path) = &file.path {
                format!("Data/BG3/{path}")
            } else {
                format!("package/{}", file.member)
            };
            gatekit_session::packages::source::relative(&rel)?;
            let mut route = stage.to_path_buf();
            let mut pinned = vec![];
            for (i, _) in rel.match_indices('/') {
                route = stage.join(&rel[..i]);
                if !route.try_exists()? {
                    fs::create_dir(&route)?;
                }
                pinned.push(gatekit_session::packages::source::directory(&route)?);
            }
            let target = route.join(rel.rsplit('/').next().unwrap());
            source.copy(&file.member, &mut fs::File::create_new(&target)?)?;
            if game::digest(&target)? != file.digest {
                return Err(io::Error::other(
                    "Extracted package member differs from index",
                ));
            }
        }
        let content = Content {
            directories: [("BG3".to_owned(), "BG3".to_owned())].into(),
            variant: index.variant,
            schemas: index.schemas,
            requires: index.requires,
            operations: index.operations,
            ..Default::default()
        };
        Ok((
            Project {
                package: Some(manifest),
                content,
                ..Default::default()
            },
            json!({"package":pkg.manifest.id,"build":index.build,"files":index.files.len()}),
        ))
    })
}
