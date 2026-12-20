//! Read only the metadata of an explicitly selected save and stock assets.
use super::{Archive, Path, digest, io, json, lsf, require};
pub(super) mod answers;
pub(crate) mod camp;
#[cfg(test)]
mod controls;
mod entry;
pub(super) mod route;

// Gustav.pak story inputs shared by the campaign, camp and scene audits.
pub(crate) const CAMP_OPERATION_SHA256: &str =
    "22f90d30e31685ca0cf650269a3e622a718e377a5dbae38988a805890b386b21";
pub(crate) const GROVE_TRAVEL_SHA256: &str =
    "17e87233715dae226ec3abc4af197862ab44682335efdd477610bf9b1353a9fd";
pub(crate) const VOLO_BALLAD_SHA256: &str =
    "18038d2c9907d3bfae2574d5c12c92582e846f06519eb882ec173e0c26f4ed37";

pub fn save(path: &Path) -> io::Result<()> {
    require(
        path.extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("lsv")),
        "Expected one .lsv file",
    )?;
    let mut archive = Archive::open(path)?;
    let meta = archive.read("meta.lsf")?;
    let tree = lsf::decode(&meta)?;
    let mut entries = tree.iter().filter(|n| {
        n.name == "MetaData"
            && n.parent
                .is_some_and(|i| tree[i].name == "MetaData" && tree[i].parent.is_none())
    });
    let attrs = &entries
        .next()
        .ok_or_else(|| io::Error::other("No save metadata"))?
        .attrs;
    require(entries.next().is_none(), "Ambiguous metadata")?;
    let mut party = vec![];
    let mut info_hash = None;
    if archive
        .names()
        .any(|name| name.eq_ignore_ascii_case("SaveInfo.json"))
    {
        let raw = archive.read("SaveInfo.json")?;
        let info: Value = serde_json::from_slice(&raw)?;
        info_hash = Some(digest(&raw));
        if let Some(members) = info["Active Party"]["Characters"].as_array() {
            require(members.len() <= 64, "Unexpected party size")?;
            for actor in members {
                party.push(json!({"origin":actor["Origin"], "class":actor["Classes"][0]["Main"],
                    "level":actor["Level"], "xp":actor["Experience Points (Total)"], "region":actor["Subregion"]}));
            }
        }
    }
    println!(
        "{}",
        json!({"meta_sha256":digest(&meta),"leader":attrs.get("LeaderName"),
        "info_sha256": info_hash, "party": party, "journal_clock":attrs.get("TimeStamp"),
        "level":attrs.get("Level"),"subregion":attrs.get("CurrentSubRegion"),
        "game_id":attrs.get("GameID"),"session_id":attrs.get("GameSessionID")})
    );
    Ok(())
}

use crate::actors::{GLOBALS, VOLO};
const PARTNER: &str = "e0d1ff71-04a8-4340-ae64-9684d846eb83";
pub(crate) use crate::dialogs::{ORDINARY, SURGERY};
pub(crate) const DIALOG_READS: [(&str, u32, &[u8]); 5] = [
    ("SpeakerGetDialog", 1263, &[5, 1, 11, 1]),
    ("DialogIsAutomated", 1264, &[11, 1]),
    ("DialogSpeakerHasLines", 1265, &[11, 1, 1]),
    ("GetHasDefaultDialog", 1286, &[6, 1]),
    ("GetDefaultDialog", 1287, &[6, 11]),
];
pub(crate) const REQUEST: (&str, u32, &[u8]) = ("DialogStartRequested", 501, &[5, 5]);
pub(crate) const PREPARATION: [(&str, u32, &[u8]); 3] = [
    ("SetFlag", 482, &[16, 5, 1, 1]),
    ("GetFlag", 483, &[16, 5, 1]),
    ("GetFlagName", 487, &[16, 4]),
];
const FLAGS: [(&str, &str); 5] = [
    crate::volo::RESEARCH[0],
    crate::volo::RESEARCH[1],
    crate::conversation::START,
    ("GLO_Volo_Examined", "b75ccee1-a32b-b7f3-de20-9678fad6c46d"),
    (
        "GLO_Volo_Event_BackedOut",
        "a9ca2057-4ea8-82d1-985c-e4ecf0ad2a7e",
    ),
];

use super::{Fields, Value, need};
use lsf::Node;

const TEMPLATES: [(&str, &str, &str); 3] = [
    (
        "Shared",
        crate::spawn::TEMPLATE,
        "Halflings_Male_Lightfoot_Player",
    ),
    (
        "Shared",
        "7abd78c4-41cc-4910-aaf2-4e06fd314303",
        "Tieflings_Female_Asmodeus_Player_Strong",
    ),
    (
        "SharedDev",
        "167ee470-5f36-4618-a423-b04f6d8dbbb2",
        "Necromancer_A",
    ),
];

const GLOBAL_BANK: &str = "Mods/Gustav/Globals/WLD_Main_A/Characters/_merged.lsf";

pub fn actors(data: &Path) -> io::Result<()> {
    let images = super::images(data)?;
    super::patches(data)?;
    let mut hashes = Fields::new();
    let mut roots = vec![];
    let mut globals = vec![];
    for &entry in super::BANKS {
        let nodes = super::bank(data, entry)?;
        hashes.insert(
            format!("Public/{}/RootTemplates/_merged.lsf", entry.1),
            entry.2.to_owned(),
        );
        for n in nodes.iter().filter(|n| n.name == "GameObjects") {
            let Some(id) = n.attrs.get("MapKey") else {
                continue;
            };
            let Some(&(module, _, name)) = TEMPLATES.iter().find(|(_, uuid, _)| *uuid == id) else {
                continue;
            };
            let fields = &n.attrs;
            require(
                module == entry.1
                    && need(fields, "Name")? == name
                    && need(fields, "Type")? == "character"
                    && fields.get("LevelName").is_none_or(String::is_empty)
                    && roots.iter().all(|r: &Value| r["id"] != *id),
                "Wrong or duplicate character root",
            )?;
            roots.push(json!({"source":entry.1,"name":name,"id":id,"parent":need(fields,"ParentTemplateId")?,
                "explicit_stats":fields.get("Stats"),"explicit_equipment":fields.get("Equipment")}));
        }
    }
    require(roots.len() == TEMPLATES.len(), "Missing actor template")?;
    let raw = Archive::open(&data.join("Gustav.pak"))?.read(GLOBAL_BANK)?;
    let hash = digest(&raw);
    require(
        hash == "5d865a3ee51f2e2ce8a4b3c4e0ceef57d82dba2fb7156b22e956bb7b7a48d5bc",
        "Wrong global character bank",
    )?;
    hashes.insert(GLOBAL_BANK.into(), hash);
    let bank = lsf::decode(&raw)?;
    let experiment: Value =
        serde_json::from_slice(include_bytes!("../../fixtures/basic-level.json"))?;
    let host = experiment["host"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing experiment host"))?;
    for (name, id, template) in GLOBALS.into_iter().chain([(
        "S_Player_Astarion",
        host,
        "5614c25e-0213-479f-864c-e95895adb30f",
    )]) {
        let fields = one(&bank, "GameObjects", "MapKey", id)?;
        require(
            need(fields, "Name")? == name
                && need(fields, "TemplateName")? == template
                && need(fields, "Type")? == "character"
                && need(fields, "IsGlobal")? == "1"
                && need(fields, "LevelName")? == "WLD_Main_A",
            "Unexpected global character",
        )?;
        globals.push(json!({"name":name,"id":id,"template":template}));
    }
    check_overrides(data, &hashes)?;
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"images":images,"sha256":hashes,"templates":roots,"global_actors":globals,
        "scope":"Base declarations only. Explicit fields exclude inherited values. Actors may be absent or off stage."})
        )?
    );
    Ok(())
}

struct Evidence {
    archive: Archive,
    hashes: Fields,
}

impl Evidence {
    fn read(&mut self, path: &str) -> io::Result<Vec<u8>> {
        let bytes = self.archive.read(path)?;
        self.hashes.insert(path.into(), digest(&bytes));
        Ok(bytes)
    }

    fn nodes(&mut self, path: &str) -> io::Result<Vec<Node>> {
        lsf::decode(&self.read(path)?)
    }

    fn dialog(
        &mut self,
        module: &str,
        key: &str,
        resource: &str,
        bank_hash: &str,
    ) -> io::Result<Value> {
        let bank = self.nodes(&format!(
            "Public/{module}/Content/Assets/Dialogs/[PAK]_Camp/_merged.lsf"
        ))?;
        let reg = one(&bank, "Resource", "ID", resource)?;
        let source = format!("Mods/{module}/Story/Dialogs/Camp/{key}.lsj");
        require(
            need(reg, "Name")? == key
                && need(reg, "SourceFile")? == source
                && need(reg, "EnableTimeline")? == "1"
                && need(reg, "automated")? == "0",
            "Unexpected camp dialog registration",
        )?;
        let source: Value = serde_json::from_slice(&self.read(&source)?)?;
        let dialog = &source["save"]["regions"]["dialog"];
        let tree = self.nodes(&format!("Mods/{module}/Story/DialogsBinary/Camp/{key}.lsf"))?;
        let graph = &tree
            .first()
            .filter(|n| n.name == "dialog")
            .ok_or_else(|| io::Error::other("Missing dialog graph"))?
            .attrs;
        let uuid = need(graph, "UUID")?;
        let timeline = need(graph, "TimelineId")?;
        require(
            dialog["UUID"]["value"] == uuid
                && dialog["TimelineId"]["value"] == timeline
                && uuid != resource,
            "Dialog source, graph or resource mismatch",
        )?;
        for (slot, actor) in [("0", VOLO), ("1", PARTNER)] {
            require(
                need(one(&tree, "speaker", "index", slot)?, "list")? == actor,
                "Wrong dialog speaker",
            )?;
        }
        let index = self.read(&format!(
            "Public/{module}/Content/Generated/[PAK]_GeneratedDialogTimelines/_merged.lsf"
        ))?;
        require(
            digest(&index) == bank_hash,
            "Unexpected generated timeline bank",
        )?;
        let timelines = lsf::decode_stock_bank(&index)?;
        let selected = one(&timelines, "Resource", "ID", timeline)?;
        let path = format!("Public/{module}/Timeline/Generated/{key}.lsf");
        require(
            need(selected, "DialogResourceId")? == resource
                && need(selected, "SourceFile")? == path,
            "Timeline points to another dialog",
        )?;
        let content = self.nodes(&path)?;
        require(
            content.first().is_some_and(|n| n.name == "TimelineContent"),
            "Missing timeline content",
        )?;
        let scene = self.nodes(&format!(
            "Public/{module}/Timeline/Generated/{key}_Scene.lsf"
        ))?;
        require(
            scene.iter().any(|n| {
                n.name == "TLActor" && n.attrs.get("TemplateId").is_some_and(|v| v == VOLO)
            }),
            "Missing scene actor",
        )?;
        let flags = uses(&tree)?;
        let choices = if key == "CAMP_VoloOperation" {
            for (name, _) in &FLAGS[..2] {
                require(
                    flags.iter().any(|v| {
                        v["name"] == *name
                            && v["scope"] == "Global"
                            && v["action"] == "checkflags"
                            && v["value"] == "1"
                    }),
                    "Missing global research check",
                )?;
            }
            Some(route::surgery(dialog, &tree)?)
        } else {
            None
        };
        Ok(
            json!({"name":key,"dialog_resource":resource,"graph":uuid,"timeline":timeline,
            "speaker_0":VOLO,"speaker_1":PARTNER,"flag_uses":flags,"choices":choices}),
        )
    }
}

fn one<'a>(nodes: &'a [Node], kind: &str, key: &str, value: &str) -> io::Result<&'a Fields> {
    let mut rows = nodes
        .iter()
        .filter(|n| n.name == kind && n.attrs.get(key).is_some_and(|v| v == value));
    let row = rows
        .next()
        .ok_or_else(|| io::Error::other(format!("Missing {kind} {key}={value}")))?;
    require(rows.next().is_none(), "Ambiguous scene reference")?;
    Ok(&row.attrs)
}

fn uses(nodes: &[Node]) -> io::Result<Vec<Value>> {
    let parent = |n: &Node| {
        n.parent
            .and_then(|i| nodes.get(i))
            .ok_or_else(|| io::Error::other("Missing dialog flag parent"))
    };
    let mut flags = vec![];
    for n in nodes.iter().filter(|n| n.name == "flag") {
        let Some(&(name, id)) = FLAGS
            .iter()
            .find(|(_, id)| n.attrs.get("UUID").is_some_and(|s| s == id))
        else {
            continue;
        };
        let group = parent(n)?;
        let op = parent(group)?;
        let node = parent(op)?;
        require(
            group.name == "flaggroup"
                && matches!(op.name.as_str(), "checkflags" | "setflags")
                && node.name == "node",
            "Malformed dialog flag group",
        )?;
        flags.push(json!({"name":name,"id":id,"node":need(&node.attrs,"UUID")?,
            "action":op.name,"scope":need(&group.attrs,"type")?,"value":need(&n.attrs,"value")?,
            "speaker":n.attrs.get("paramval")}));
    }
    Ok(flags)
}

fn story(data: &Path, e: &mut Evidence) -> io::Result<()> {
    let goal = e.read("Mods/Gustav/Story/RawFiles/Goals/Act1_CAMP_VoloOperation.txt")?;
    let text = std::str::from_utf8(&goal).map_err(io::Error::other)?;
    let mut lines = text.lines();
    for (expected, flag) in [
        ("PROC_LongRest(", ""),
        ("DB_GlobalFlag(", FLAGS[0].1),
        ("NOT DB_GlobalFlag(", FLAGS[1].1),
        ("SetFlag(", FLAGS[1].1),
    ] {
        require(
            lines.any(|l| l.starts_with(expected) && l.contains(flag)),
            "Unexpected long-rest rule",
        )?;
    }
    let path = "Mods/Shared/Story/RawFiles/Goals/__GLOBAL_Dialogs.txt";
    let shared = Archive::open(&data.join("Shared.pak"))?.read(path)?;
    let text = std::str::from_utf8(&shared).map_err(io::Error::other)?;
    for (line, name) in [
        (157, "QRY_StartDialog("),
        (159, "QRY_StartDialogCustom_Upgrade("),
        (517, "DialogIsAutomated("),
        (
            523,
            "QRY_SpeakerIsAvailableForDialogSlot(_Speaker1,_Dialog,1,",
        ),
        (
            525,
            "QRY_SpeakerIsAvailableForDialogSlot(_Speaker2,_Dialog,2,",
        ),
        (535, "QRY_PrepForInteractiveDialog("),
        (826, "DialogSpeakerHasLines(_Dialog, 1, 1)"),
        (841, "DialogSpeakerHasLines(_Dialog, 2, 1)"),
        (1111, "QRY_StartDialog_SaveControlledPlayer("),
        (1113, "StartDialog_Internal("),
        (1115, "PROC_StartDialog_PreDialogStarted("),
        (1118, "DB_StartedDialog("),
        (2167, "DialogStartRequested(_Npc, _Player)"),
        (2169, "QRY_SelectAndStartDialog(_Npc,_Player)"),
        (2605, "SpeakerGetDialog(_Entity, 0, _Dialog, _)"),
    ] {
        require(
            text.lines()
                .nth(line - 1)
                .is_some_and(|l| l.trim_start().starts_with(name)),
            "Global dialog rule mismatch",
        )?;
    }
    e.hashes.insert(path.into(), digest(&shared));
    Ok(())
}

pub(super) fn check_overrides(data: &Path, hashes: &Fields) -> io::Result<()> {
    for file in std::fs::read_dir(data)? {
        let file = file?;
        let name = file.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("patch") && name.ends_with(".pak") {
            let patch = Archive::open(&file.path())?;
            require(
                !patch
                    .names()
                    .any(|n| hashes.keys().any(|k| n.eq_ignore_ascii_case(k))),
                "Check scene patch overrides",
            )?;
        }
    }
    Ok(())
}

fn volo_evidence(data: &Path) -> io::Result<Value> {
    let images = super::images(data)?;
    let mut e = Evidence {
        archive: Archive::open(&data.join("Gustav.pak"))?,
        hashes: Fields::new(),
    };
    let bank = e.nodes(GLOBAL_BANK)?;
    let actor = one(&bank, "GameObjects", "MapKey", VOLO)?;
    require(
        need(actor, "Name")? == "S_GLO_Volo"
            && need(actor, "IsGlobal")? == "1"
            && need(actor, "Type")? == "character"
            && need(actor, "LevelName")? == "WLD_Main_A",
        "Unexpected global Volo definition",
    )?;
    for (name, id) in FLAGS {
        let flags = e.nodes(&format!("Public/Gustav/Flags/{id}.lsf"))?;
        require(
            need(one(&flags, "Flags", "UUID", id)?, "Name")? == name,
            "Wrong story flag",
        )?;
    }
    let ordinary = e.dialog(
        "GustavDev",
        "CAMP_Volo",
        ORDINARY,
        "f71e568ff4f4b69004f595dd1850d2de218a28c5daaabe2d010fead32111d145",
    )?;
    let operation = e.dialog(
        "Gustav",
        "CAMP_VoloOperation",
        SURGERY,
        "3cad5976c5b83d8e4ead64f04548ab5f7940f24ef20ed6050a7ad6d19818231d",
    )?;
    story(data, &mut e)?;
    let fingerprint = digest(&serde_json::to_vec(&e.hashes)?);
    require(
        fingerprint == "6225af37b407d16f4f087748692f4777511d7e5f8dcaaa338f24d339c76472d0",
        "Unexpected Volo resources",
    )?;
    check_overrides(data, &e.hashes)?;
    let flag_rules = global_flags(data)?;
    let routes = entry::audit(data, actor, &mut e.archive)?;
    Ok(json!({
        "scope":"Stock declarations and resource references only. No live actor or dialog state.",
        "images":images,"actor":VOLO,"declared_level":need(actor,"LevelName")?,
        "ordinary":ordinary,"operation":operation,"sha256":e.hashes,"set_sha256":fingerprint,
        "global_flags":flag_rules, "interaction":routes
    }))
}

pub fn volo(data: &Path) -> io::Result<()> {
    println!("{}", serde_json::to_string_pretty(&volo_evidence(data)?)?);
    Ok(())
}

fn global_flags(data: &Path) -> io::Result<Value> {
    let goal = "Mods/Shared/Story/RawFiles/Goals/_Greevers_Little_Helpers.txt";
    let bytes = Archive::open(&data.join("Shared.pak"))?.read_bounded(goal, 2 << 20)?;
    let hash = digest(&bytes);
    require(
        hash == "c692f708bd7454890ad4b590d9b79fc36678f6eb83e5e7a0c8e4cdd91bc7a8e0",
        "Unexpected global flag rules",
    )?;
    let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    for (line, command) in [(3278, "SetFlag("), (3294, "GetFlag(")] {
        require(
            text.lines().nth(line - 1).is_some_and(|l| {
                l.starts_with(command)
                    && l.contains(crate::volo::GLOBAL)
                    && l.contains("flagType: Global")
            }),
            "Global flag owner changed",
        )?;
    }
    check_overrides(data, &Fields::from([(goal.into(), hash.clone())]))?;
    Ok(
        json!({"path":goal,"sha256":hash,"object":crate::volo::GLOBAL,"set_line":3278,"get_line":3294}),
    )
}

#[test]
fn flag_writes_are_not_mistaken_for_checks() {
    let node = |name: &str, parent: Option<usize>, attrs: &[(&str, &str)]| Node {
        name: name.into(),
        parent,
        attrs: attrs.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
    };
    let mut nodes = vec![
        node("node", None, &[("UUID", "one")]),
        node("setflags", Some(0), &[]),
        node("flaggroup", Some(1), &[("type", "Global")]),
        node("flag", Some(2), &[("UUID", FLAGS[0].1), ("value", "1")]),
    ];
    assert_eq!(uses(&nodes).unwrap()[0]["action"], "setflags");
    nodes[1].name = "checkflags".into();
    assert_eq!(uses(&nodes).unwrap()[0]["action"], "checkflags");
    nodes[3].parent = Some(0);
    assert!(uses(&nodes).is_err());
}
