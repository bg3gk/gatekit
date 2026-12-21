use super::*;
use gatekit_session::{
    hold_route,
    packages::{pack, source::Source},
};

fn ids(report: &Value) -> BTreeSet<&str> {
    report["modules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v["uuid"].as_str())
        .collect()
}

pub(super) fn check(
    manifest: &gatekit_session::packages::Manifest,
    index: &game::resources::Index,
    optional: &BTreeSet<author::Capability>,
) -> io::Result<BTreeSet<author::Capability>> {
    let omitted = author::capabilities(manifest, index);
    if !omitted.is_subset(optional) {
        return Err(io::Error::other(format!(
            "Standalone PAK would lose required capabilities: {:?}",
            omitted.difference(optional).collect::<Vec<_>>()
        )));
    }
    if !index
        .files
        .iter()
        .any(|f| matches!(f.role.as_str(), "game" | "pak"))
    {
        return Err(io::Error::other("Standalone PAK requires native BG3 data"));
    }
    Ok(omitted)
}

pub(super) fn publish(
    dir: &Path,
    dist: &Path,
    suffix: &str,
    targets: BTreeSet<Target>,
    optional: BTreeSet<author::Capability>,
) -> Result<Value> {
    let _route = hold_route(dist)?;
    let mut source = Source::folder(dir)?;
    let (package, _, index) = source.checked_index()?;
    let stem = format!(
        "{}-{}{suffix}",
        package.recommended_name, package.manifest.version
    );
    game::project::component(&format!("{stem}.gkm"))?;
    let stage = scratch(dist)?;
    let result = (|| -> Result<Value> {
        let mut response = json!({});
        let mut files = vec![];
        if targets.contains(&Target::Pak) {
            let omitted = check(&package.manifest, &index, &optional)?;
            let name = format!("{stem}.pak");
            let temp = stage.join(&name);
            let dest = dist.join(name);
            let mut file = fs::File::create_new(&temp)?;
            author::export(dir, &index, &mut file)?;
            file.sync_all()?;
            drop(file);
            let report = author::inspect_pak(&temp)?;
            if dest.try_exists()? {
                game::validate_writable_file(&dest)?;
                let old = author::inspect_pak(&dest)?;
                if old["sha256"] != report["sha256"]
                    && (ids(&old).is_empty() || ids(&old) != ids(&report))
                {
                    return Err("PAK destination does not identify the same modules".into());
                }
            }
            response = json!({"archive":dest,"sha256":report["sha256"],"pak":dest,"native":report,"omitted":omitted});
            files.push((temp, dest));
        }
        if targets.contains(&Target::Gkm) {
            let name = format!("{stem}.gkm");
            let temp = stage.join(&name);
            let dest = dist.join(name);
            let checked = pack(dir, &temp)?;
            if dest.try_exists()? {
                game::validate_writable_file(&dest)?;
                let old = game::packages::verify(&dest)?;
                if old.manifest.id != checked.manifest.id {
                    return Err("Destination belongs to another mod".into());
                }
            }
            response["archive"] = json!(dest);
            response["sha256"] = json!(game::digest(&temp)?);
            response["gkm"] = json!(dest);
            files.push((temp, dest));
        }
        for (from, to) in files {
            fs::rename(from, to)?;
        }
        Ok(response)
    })();
    game::validate_tree(&stage, false)?;
    fs::remove_dir_all(stage)?;
    result
}
