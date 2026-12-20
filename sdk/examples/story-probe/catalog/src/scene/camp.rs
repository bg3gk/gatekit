//! Compare an explicitly selected camp save to its stock Wilderness inputs.
//! A matching module list alone is not evidence that the save will load.
use super::*;
use crate::{
    camp::{HERO, LOCATIONS, REGION},
    volo::RESEARCH,
};
use std::collections::BTreeMap;
mod facts;

const GROVE: &str = "942e99d5-07ca-d6ed-3376-a30be6d22b54";
const BASE: &str = "cb555efe-2d9e-131f-8195-a89329d218ea";
const MD5: &str = "ef3fcba3f3684b3088ad1f9874d4957c";
const VERSION: &str = "145241946983300916";

fn stock(data: &Path) -> io::Result<Fields> {
    let mut hashes = Fields::new();
    let mut game = Archive::open(&data.join("Gustav.pak"))?;
    let mut base = Archive::open(&data.join("GustavX.pak"))?;
    let path = "Mods/GustavX/meta.lsx";
    let manifest = base.read_bounded(path, 1 << 20)?;
    let hash = digest(&manifest);
    require(
        hash == "b6658a926eaf3f554057ae547722f3fe8b40d3d668ccdce6a0836d73aeb2ab85",
        "Unexpected base module",
    )?;
    hashes.insert(path.into(), hash);
    let xml = std::str::from_utf8(&manifest).map_err(io::Error::other)?;
    let info = xml
        .split_once("<node id=\"ModuleInfo\">")
        .and_then(|(_, s)| s.split_once("</node>"))
        .ok_or_else(|| io::Error::other("Missing base module metadata"))?
        .0;
    for (key, value) in [("UUID", BASE), ("MD5", MD5), ("Version64", VERSION)] {
        require(
            info.lines().any(|l| {
                l.contains(&format!("id=\"{key}\"")) && l.contains(&format!("value=\"{value}\""))
            }),
            "Base module identity mismatch",
        )?;
    }
    for (name, expected, lines) in [
        (
            "Act1_DEN_VoloTravel",
            crate::scene::GROVE_TRAVEL_SHA256,
            &[(4, LOCATIONS[0].1), (8, GROVE)][..],
        ),
        (
            "Act1_GOB_VoloBallad",
            crate::scene::VOLO_BALLAD_SHA256,
            &[(450, "GOB_VoloBallad_VoloFled"), (455, SURGERY)][..],
        ),
        (
            "_Gustav_CampFollowers",
            "f532aad7a7963867153a077ca1abf3f02cc227cf55f45b304f9bcdf6ed8ba3c1",
            &[
                (69, "PROC_GOB_VoloBallad_MoveVoloToCamp"),
                (71, LOCATIONS[0].1),
                (72, LOCATIONS[1].1),
                (73, LOCATIONS[2].1),
                (77, "PROC_RemoveAllDialogEntriesForSpeaker"),
                (78, "PROC_ORI_SetupCamp"),
                (81, "DB_Dialogs"),
                (87, VOLO),
                (89, SURGERY),
                (98, VOLO),
                (100, RESEARCH[1].1),
                (102, SURGERY),
            ][..],
        ),
        (
            "Act1_CAMP_VoloOperation",
            crate::scene::CAMP_OPERATION_SHA256,
            &[
                (39, RESEARCH[0].1),
                (41, RESEARCH[1].1),
                (43, RESEARCH[1].1),
            ][..],
        ),
    ] {
        let path = format!("Mods/Gustav/Story/RawFiles/Goals/{name}.txt");
        let raw = game.read_bounded(&path, 2 << 20)?;
        let hash = digest(&raw);
        require(hash == expected, "Unexpected Wilderness story goal")?;
        let text = std::str::from_utf8(&raw).map_err(io::Error::other)?;
        for &(line, needle) in lines {
            require(
                text.lines()
                    .nth(line - 1)
                    .is_some_and(|l| l.contains(needle)),
                "Missing stock Volo transition",
            )?;
        }
        hashes.insert(path, hash);
    }
    check_overrides(data, &hashes)?;
    Ok(hashes)
}

fn identity(tree: &[Node]) -> io::Result<Value> {
    let mut modules = tree.iter().filter(|n| {
        n.name == "ModuleShortDesc"
            && n.parent.is_some_and(|p| {
                tree[p].name == "Mods"
                    && tree[p]
                        .parent
                        .is_some_and(|i| tree[i].name == "ModuleSettings")
            })
    });
    let base = modules
        .next()
        .ok_or_else(|| io::Error::other("Missing module order"))?;
    require(
        modules.next().is_none()
            && need(&base.attrs, "UUID")? == BASE
            && need(&base.attrs, "Version64")? == VERSION
            && need(&base.attrs, "Folder")? == "GustavX"
            && need(&base.attrs, "MD5")? == MD5,
        "Expected the single stock GustavX module",
    )?;
    let mut meta = tree.iter().filter(|n| {
        n.name == "MetaData"
            && n.parent
                .is_some_and(|i| tree[i].name == "MetaData" && tree[i].parent.is_none())
    });
    let row = &meta
        .next()
        .ok_or_else(|| io::Error::other("Missing save metadata"))?
        .attrs;
    require(
        meta.next().is_none() && need(row, "Level")? == REGION,
        "Not a unique Wilderness campaign",
    )?;
    Ok(json!({"module":BASE,"version64":VERSION,"md5":MD5,
        "campaign_sha256":digest(need(row,"GameSessionID")?.to_ascii_lowercase().as_bytes()),
        "modded":need(row,"Modded")?,"unofficial_mods":need(row,"HasUnofficialMods")?}))
}

fn character(nodes: &BTreeMap<usize, Node>, actor: &str) -> io::Result<Value> {
    let find = |kind: &str, key: &str| {
        let mut rows = nodes
            .iter()
            .filter(|(_, r)| r.name == kind && r.attrs.get(key).is_some_and(|v| v == actor));
        let (index, row) = rows
            .next()
            .ok_or_else(|| io::Error::other("Missing saved actor"))?;
        require(rows.next().is_none(), "Ambiguous saved actor")?;
        Ok::<_, io::Error>((*index, &row.attrs))
    };
    let (creator, source) = find("Creator", "TemplateID")?;
    let (index, row) = find("Character", "CurrentTemplate")?;
    let position = need(row, "Translate")?
        .split_whitespace()
        .map(str::parse::<f32>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    require(
        need(source, "TemplateType")? == "1"
            && need(row, "CurrentTemplateType")? == "1"
            && need(row, "Global")? == "1"
            && need(row, "Level")? == REGION
            && position.len() == 3
            && position.iter().all(|v| v.is_finite()),
        "Expected global actor in Wilderness",
    )?;
    let has = need(row, "HasOsirisDialog")?;
    require(matches!(has, "0" | "1"), "Invalid dialog marker")?;
    Ok(
        json!({"actor":actor,"creator":creator,"record":index,"position":position,
        "has_osiris_dialog":i32::from(has=="1")}),
    )
}

fn story(raw: &[u8]) -> io::Result<Value> {
    let mut evidence = Vec::new();
    let mut read = |name: &str, tags: &[u8]| {
        let (id, offset, rows) = facts::table(raw, name, tags)?;
        evidence.push(json!({"name":name,"types":tags,"id":id,"offset":offset,"count":rows.len()}));
        Ok::<_, io::Error>(rows)
    };
    let actor = |s: &str, id: &str| s == id || s.rsplit_once('_').is_some_and(|(_, key)| key == id);
    let players = read("DB_Players", &[6])?;
    require(
        players.iter().filter(|r| actor(&r[0], HERO)).count() == 1,
        "Expected Astarion in player facts",
    )?;
    let members = read("DB_InCamp", &[6])?;
    let present = |id: &str| members.iter().any(|r| actor(&r[0], id));
    require(present(HERO), "Astarion is outside camp")?;
    let active = read("DB_GlobalFlag", &[16])?;
    let mut flags = json!({});
    for (name, id) in LOCATIONS.into_iter().chain(RESEARCH) {
        let needle = format!("{name}_{id}");
        flags[name] = json!(i32::from(active.iter().any(|r| r[0] == needle)));
    }
    let debug = active
        .iter()
        .filter(|r| r[0].starts_with("Debug_"))
        .map(|r| &r[0])
        .collect::<Vec<_>>();
    let mut assigned = Vec::new();
    for n in 1..=4 {
        let mut tags = vec![5; n];
        tags.push(11);
        for row in read("DB_Dialogs", &tags)? {
            if actor(&row[0], VOLO) {
                let resource = &row[n];
                assigned.push(
                    json!({"speakers":n,"resource":resource,"operation":actor(resource,SURGERY),
                    "ordinary":actor(resource,ORDINARY),"grove":actor(resource,GROVE)}),
                );
            }
        }
    }
    let operation = present(VOLO)
        && flags[LOCATIONS[2].0] == 1
        && assigned.iter().any(|v| v["operation"] == true);
    Ok(
        json!({"databases":evidence,"members":{"hero":true,"speaker":present(VOLO)},
        "assignments":assigned,"flags":flags,"debug":debug,"operation_in_camp":operation,
        "researched_in_camp":operation && flags[RESEARCH[1].0]==1}),
    )
}

pub(crate) fn audit(data: &Path, path: &Path, expected: &str) -> io::Result<Value> {
    require(
        path.extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("lsv"))
            && expected.len() == 64
            && expected.bytes().all(|b| b.is_ascii_hexdigit())
            && gatekit_game::digest(path)?.eq_ignore_ascii_case(expected),
        "Expected verified .lsv copy",
    )?;
    let images = crate::images(data)?;
    let manifest = stock(data)?;
    let mut archive = Archive::open(path)?;
    let mut hashes = Fields::new();
    let mut read = |key: &str, limit| {
        let raw = archive.read_bounded(key, limit)?;
        hashes.insert(key.to_owned(), digest(&raw));
        Ok::<_, io::Error>(raw)
    };
    let save = identity(&lsf::decode(&read("meta.lsf", 16 << 20)?)?)?;
    let info: Value = serde_json::from_slice(&read("SaveInfo.json", 1 << 20)?)?;
    let party = info["Active Party"]["Characters"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing party"))?;
    require(
        !party.is_empty()
            && party.len() <= 4
            && party[0]["Origin"] == "Astarion"
            && party[0]["Subregion"] == "CAMP_SUB",
        "Expected Astarion as camp leader",
    )?;
    let nodes = lsf::save_references(&read("Globals.lsf", 48 << 20)?, &[HERO, VOLO])?;
    let hero = character(&nodes, HERO)?;
    let speaker = character(&nodes, VOLO)?;
    let first = serde_json::from_value::<[f32; 3]>(party[0]["Position"].clone())?;
    let stored = serde_json::from_value::<[f32; 3]>(hero["position"].clone())?;
    require(first == stored, "Party and global coordinates disagree")?;
    let level = lsf::save_references(&read("LevelCache/WLD_Main_A.lsf", 48 << 20)?, &[HERO, VOLO])?;
    let world = story(&read("StorySave.bin", 64 << 20)?)?;
    require(
        gatekit_game::digest(path)?.eq_ignore_ascii_case(expected),
        "Changed camp save",
    )?;
    Ok(
        json!({"scope":"Offline Wilderness save. Assignment and membership do not prove a playable conversation.",
        "images":images,"stock_sha256":manifest, "sha256":expected.to_ascii_lowercase(),"members_sha256":hashes,
        "game_version":info["Game Version"],"module_check":save,"hero":hero,"speaker":speaker,
        "level_references":level.len(),"story":world}),
    )
}
