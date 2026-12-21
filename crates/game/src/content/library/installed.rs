//! Installed game dependencies are distinct from selectable modules and from
//! protected UUIDs. A physical DLC manifest establishes presence only. The
//! engine decides entitlement and session activation.
use super::*;

pub(super) fn dependencies<'a>(
    home: &Path,
    modules: impl Iterator<Item = &'a Module>,
) -> io::Result<BTreeMap<String, String>> {
    let requested = modules
        .flat_map(|m| &m.dependencies)
        .filter(|id| !builtin(id))
        .collect::<BTreeSet<_>>();
    if requested.is_empty() {
        return Ok(BTreeMap::new());
    }
    let root = home
        .ancestors()
        .nth(2)
        .ok_or_else(|| fail("Missing workspace root"))?;
    let data = crate::appcontainer::shared_source(root)?.join("Data");
    scan(&data, &requested)
}

fn scan(data: &Path, required: &BTreeSet<&String>) -> io::Result<BTreeMap<String, String>> {
    let mut result = BTreeMap::new();
    if !data.try_exists()? {
        return Ok(result);
    }
    let _route = gatekit_session::hold_route(data)?;
    // Module-bearing banks on the supported game build. A third-party PAK
    // placed beside them cannot supply a dependency to every profile.
    for name in [
        "Engine.pak",
        "Game.pak",
        "Shared.pak",
        "Gustav.pak",
        "GustavX.pak",
        "DiceSet01.pak",
        "DiceSet02.pak",
        "DiceSet03.pak",
        "DiceSet06.pak",
    ] {
        let path = data.join(name);
        if !path.try_exists()? {
            continue;
        }
        for module in modules::inspect(&path, &mut Vec::new())? {
            if required.contains(&module.uuid) {
                result.insert(
                    module.uuid,
                    format!("{name}/Mods/{}/meta.lsx", module.folder),
                );
            }
        }
        if result.len() == required.len() {
            break;
        }
    }
    Ok(result)
}

#[test]
fn only_present_game_manifests_can_supply_dependencies() -> io::Result<()> {
    let dir = std::env::temp_dir().join(profile::unique()?);
    fs::create_dir(&dir)?;
    let meta = include_bytes!("../../../fixtures/ModDev/Mods/GateKitModDev/meta.lsx");
    let id = modules::parse(std::str::from_utf8(meta).unwrap())?.uuid;
    let wanted = BTreeSet::from([&id]);
    let bytes = crate::content::tests::pack(&[("Mods/GateKitModDev/meta.lsx", meta)]);
    fs::write(dir.join("Custom.pak"), &bytes)?;
    assert!(scan(&dir, &wanted)?.is_empty());
    fs::write(dir.join("DiceSet01.pak"), &bytes)?;
    assert!(scan(&dir, &wanted)?.contains_key(&id));
    assert!(!builtin(&id));
    crate::validate_tree(&dir, true)?;
    fs::remove_dir_all(dir)
}
