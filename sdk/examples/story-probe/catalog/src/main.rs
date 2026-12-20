//! Read-only stock resource audit for the isolated Story Probe.
use gatekit_game::content::{Archive, lsf};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{env, io, path::Path};
mod stats;

fn digest(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

const BANKS: &[(&str, &str, &str)] = &[
    (
        "Shared",
        "Shared",
        "61972c027c88a4637afba367b49066652ede04ded2132f221c0e79474eebaabd",
    ),
    (
        "Shared",
        "SharedDev",
        "5977de7927cb370a74a6f01947bb28f52d00eb1eef2bcfd0e2acd98f6d2eab40",
    ),
    (
        "Gustav",
        "Gustav",
        "e7cd8be054cf0573512385ca80261360a57b86b826965d8609b71760483bac90",
    ),
    (
        "Gustav",
        "GustavDev",
        "3cc5066f70d4d647754cfa131f22f06fbcc9646950b3535315e61f9c8f0e3ac8",
    ),
    (
        "GustavX",
        "GustavX",
        "a21ea9c8c9fcf9f7b73e419ecf1979fa382720abfe5566b2c356ad9d0bad9a43",
    ),
];

fn bank(root: &Path, (pak, source, hash): (&str, &str, &str)) -> io::Result<Vec<lsf::Node>> {
    let path = format!("Public/{source}/RootTemplates/_merged.lsf");
    let bytes = Archive::open(&root.join(format!("{pak}.pak")))?.read(&path)?;
    if digest(&bytes) != hash {
        return Err(io::Error::other(format!("Unexpected digest for {path}")));
    }
    lsf::decode_stock_bank(&bytes).map_err(|e| io::Error::other(format!("{path}: {e}")))
}

#[path = "../../src/actors.rs"]
mod actors;
mod assets;
#[path = "../../src/camp.rs"]
mod camp;
mod campaign;
#[path = "../../src/conversation.rs"]
mod conversation;
#[path = "../../src/dialogs.rs"]
mod dialogs;
#[path = "../../src/kit.rs"]
mod kit;
#[path = "../../src/loadouts.rs"]
mod loadouts;
mod replay;
mod roots;
mod scenario;
mod scene;
#[path = "../../src/spawn.rs"]
mod spawn;
#[path = "../../src/scene.rs"]
mod staging;
#[path = "../../src/volo.rs"]
mod volo;
use kit::{ITEMS, Item};
use serde_json::Value;
use stats::{Fields, Stats};

fn need<'a>(fields: &'a Fields, key: &str) -> io::Result<&'a str> {
    fields
        .get(key)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("Missing {key}")))
}
fn require(check: bool, error: &str) -> io::Result<()> {
    if check {
        Ok(())
    } else {
        Err(io::Error::other(error.to_owned()))
    }
}

impl Item {
    fn school(self) -> Option<(&'static str, &'static str, u8)> {
        use Item::*;
        Some(match self {
            MageArmor => ("Target_MageArmor", "Abjuration", 1),
            Grease => ("Target_Grease", "Conjuration", 1),
            DetectThoughts => ("Shout_DetectThoughts", "Divination", 2),
            CharmPerson => ("Target_CharmPerson", "Enchantment", 1),
            Fireball => ("Projectile_Fireball_FromScroll", "Evocation", 3),
            Invisibility => ("Target_Invisibility", "Illusion", 2),
            RayOfSickness => ("Projectile_RayOfSickness", "Necromancy", 1),
            FeatherFall => ("Shout_FeatherFall", "Transmutation", 1),
            Revivify => ("Teleportation_Revivify_Scroll", "Necromancy", 3),
            _ => return None,
        })
    }

    fn stats(self) -> String {
        match self {
            Self::Backpack => "OBJ_Backpack".into(),
            Self::Shield => "ARM_Shield".into(),
            Self::HandCrossbowPlusOne => "WPN_HandCrossbow_1".into(),
            _ if self.school().is_some() => format!("OBJ_Scroll_{self:?}"),
            _ => format!("WPN_{self:?}"),
        }
    }

    fn verify(
        self,
        root: &roots::Root,
        stats: &Stats,
        assets: &mut assets::Assets,
    ) -> io::Result<Value> {
        let t = &root.fields;
        let key = need(t, "Stats")?;
        require(key == self.stats(), "Unexpected stats binding")?;
        let (row, chain) = stats.resolve(key)?;
        let ty = need(&row, "type")?;
        if self != Self::Backpack {
            require(
                need(&row, "RootTemplate")? == self.root(),
                "Wrong canonical stats RootTemplate",
            )?;
        }
        let name = need(t, "Name")?;
        let mut visual = name;
        let spell = if let Some((skill, school, level)) = self.school() {
            let weight = need(&row, "Weight")?
                .parse::<f32>()
                .map_err(io::Error::other)?;
            require(
                ty == "Object"
                    && need(&row, "ItemUseType")? == "Scroll"
                    && (0.0..=2.0).contains(&weight)
                    && chain.iter().any(|s| s == "_MagicScroll")
                    && root.spell.as_deref() == Some(skill),
                "Wrong scroll type, weight or skill",
            )?;
            let (spell, parents) = stats.resolve(skill)?;
            require(
                need(&spell, "type")? == "SpellData"
                    && need(&spell, "SpellSchool")? == school
                    && need(&spell, "Level")? == level.to_string(),
                "Unexpected spell school or level",
            )?;
            visual = "BOOK_GEN_Scroll_Parchment_A_Close";
            Some(json!({"action":12,"skill":skill,"parents":parents,"school":school,"level":level}))
        } else {
            match self {
                Self::Backpack => require(
                    ty == "Object"
                        && chain.iter().any(|s| s == "_Container")
                        && need(t, "InventoryType")? == "11",
                    "Expected a backpack",
                )?,
                Self::Shield => require(
                    ty == "Armor"
                        && need(&row, "Proficiency Group")? == "Shields"
                        && need(&row, "Slot")? == "Melee Offhand Weapon",
                    "Expected an offhand shield",
                )?,
                _ => {
                    let ranged = matches!(
                        self,
                        Self::Longbow | Self::HandCrossbow | Self::HandCrossbowPlusOne
                    );
                    let both = matches!(self, Self::Longbow | Self::Greatsword);
                    let properties = need(&row, "Weapon Properties")?;
                    let has = |name: &str| properties.split(';').any(|s| s == name);
                    require(
                        ty == "Weapon"
                            && need(&row, "Slot")?
                                == if ranged {
                                    "Ranged Main Weapon"
                                } else {
                                    "Melee Main Weapon"
                                }
                            && has("Twohanded") == both
                            && has("Light") != both
                            && has("Ammunition") == ranged,
                        "Wrong weapon slot or handedness",
                    )?;
                }
            }
            if self != Self::Backpack {
                need(t, "EquipmentTypeID")?;
            }
            None
        };
        let model = assets.visual(need(t, "VisualTemplate")?, visual)?;
        Ok(json!({
            "role":format!("{self:?}"),"module":root.source,"template":self.root(),
            "name":name,"stats":key,"inherited":chain,"properties":row,
            "equipment_type":t.get("EquipmentTypeID"),"visual_source":root.visual_from,
            "visual":model,"physics":need(t,"PhysicsTemplate")?,"scroll":spell
        }))
    }
}

fn images(data: &Path) -> io::Result<Fields> {
    let bin = data
        .parent()
        .ok_or_else(|| io::Error::other("Expected BG3 Data directory"))?
        .join("bin");
    let mut images = Fields::new();
    for line in
        include_str!("../../../../../crates/session/fixtures/stock-bin-27290467.sha256").lines()
    {
        let Some((hash, name)) = line.split_once(' ') else {
            continue;
        };
        if matches!(name, "bg3.exe" | "bg3_dx11.exe" | "Osiris.dll") {
            let mut file = std::fs::File::open(bin.join(name))?;
            require(file.metadata()?.len() < 512 << 20, "Oversized image")?;
            let mut sha = Sha256::new();
            io::copy(&mut file, &mut sha)?;
            require(
                format!("{:x}", sha.finalize()) == hash,
                &format!("Unexpected {name}"),
            )?;
            images.insert(name.into(), hash.into());
        }
    }
    require(images.len() == 3, "Missing image pins")?;
    Ok(images)
}

fn patches(data: &Path) -> io::Result<()> {
    for file in std::fs::read_dir(data)? {
        let file = file?;
        let name = file.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("patch") && name.ends_with(".pak") {
            let patch = Archive::open(&file.path())?;
            for member in patch.names() {
                let lower = member.to_ascii_lowercase();
                if [
                    "/roottemplates/",
                    "/stats/generated/data/",
                    "/content/assets/weapons/",
                    "/content/assets/books/",
                    "/content/assets/loot/",
                    "/assets/weapons/",
                    "/assets/books/",
                    "/assets/loot/",
                    "/assets/materials/effects/particlesystem/",
                ]
                .iter()
                .any(|p| lower.contains(p))
                {
                    return Err(io::Error::other(format!(
                        "Check patch override {name}/{member}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn audit(data: &Path) -> io::Result<Value> {
    let images = images(data)?;
    patches(data)?;
    let roots = roots::read(data)?;
    let stats = Stats::open(data)?;
    let mut assets = assets::Assets::open(data)?;
    let mut items = vec![];
    for role in ITEMS {
        items.push(
            role.verify(&roots[&role], &stats, &mut assets)
                .map_err(|e| io::Error::other(format!("{role:?}: {e}")))?,
        );
    }
    let loadouts = scenario::LOADOUTS.map(|l| {
        json!({
            "melee":l.main.root(),"melee_off":l.off.map(Item::root),
            "ranged":l.ranged.root(),"ranged_off":l.ranged_off.map(Item::root)
        })
    });
    let sets = scenario::scroll_sets().map(|s| s.into_iter().map(Item::root).collect::<Vec<_>>());
    let mut stock = assets.stock;
    stock.extend(stats.hashes);
    for &(_, name, hash) in BANKS {
        stock.insert(
            format!("Public/{name}/RootTemplates/_merged.lsf"),
            hash.to_owned(),
        );
    }
    let fingerprint = digest(&serde_json::to_vec(&stock)?);
    require(
        fingerprint == "943380dd771f598dad67060e22a8b909b8705b68baacd7857d97b8a3ae979bc9",
        &format!("Unexpected stock resources ({fingerprint})"),
    )?;
    Ok(json!({
        "scope":"Stock resources only. No inventory or gameplay observations.",
        "build":27290467,"images":images,"stock_sha256":stock,"stock_set_sha256":fingerprint,
        "items":items,"loadouts":loadouts,"scroll_sets":sets,
        "volo":sets[0]
    }))
}

#[test]
fn all_templates_are_distinct_and_scroll_sets_cover_all_schools() {
    use std::collections::BTreeSet;
    let ids = ITEMS.map(Item::root).into_iter().collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), ITEMS.len());
    for id in ids {
        assert_eq!(id.len(), 36);
        assert!(
            id.bytes()
                .enumerate()
                .all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                })
        );
    }
    let sets = scenario::scroll_sets();
    assert_eq!(
        sets[0],
        [
            Item::Revivify,
            Item::Fireball,
            Item::RayOfSickness,
            Item::FeatherFall
        ]
    );
    let mut schools = BTreeSet::new();
    for batch in sets {
        assert!(batch.len() <= 4);
        assert_eq!(batch[0], Item::Revivify);
        for item in &batch[1..] {
            assert!(schools.insert(item.school().unwrap().1));
        }
    }
    assert_eq!(schools.len(), 8);
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if let [mode, folder, keys @ ..] = args.as_slice()
        && mode == "export"
    {
        print!("{}", replay::export::read(Path::new(folder), keys)?);
        return Ok(());
    }
    if let [mode, data, save, sha] = args.as_slice()
        && mode == "camp"
    {
        println!(
            "{}",
            serde_json::to_string_pretty(&scene::camp::audit(
                Path::new(data),
                Path::new(save),
                sha
            )?)?
        );
        return Ok(());
    }
    if let [mode, hit, marker, preflight, thread] = args.as_slice()
        && mode == "query"
    {
        let report = replay::query::audit(hit, marker, preflight, thread)?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if let [mode, data, report, sample, log, node] = args.as_slice()
        && mode == "answer"
    {
        return scene::route::observe(
            Path::new(data),
            Path::new(report),
            Path::new(sample),
            Path::new(log),
            node,
        );
    }
    if let [mode, path] = args.as_slice() {
        return match mode.as_str() {
            "audit" => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&audit(Path::new(path))?)?
                );
                Ok(())
            }
            "scene" => scene::save(Path::new(path)),
            "volo" => scene::volo(Path::new(path)),
            "volo-route" => scene::route::localized(Path::new(path)),
            "answers" => scene::answers::read(Path::new(path)),
            "actors" => scene::actors(Path::new(path)),
            "campaign" => campaign::read(Path::new(path)),
            _ => Err(io::Error::other(
                "Expected scene <save.lsv> or audit, actors, campaign, volo, volo-route, answers with <BG3 Data>",
            )),
        };
    }
    if let [mode, file, keys @ ..] = args.as_slice()
        && matches!(
            mode.as_str(),
            "inventory"
                | "dialogue"
                | "tutorial"
                | "staging"
                | "actor"
                | "daggers-ready"
                | "daggers-equipped"
                | "daggers"
                | "guide"
                | "entry-ready"
                | "entry"
                | "scrolls-ready"
                | "scrolls-added"
                | "scrolls"
                | "volo-check"
                | "camp-check"
                | "volo-arrival"
                | "volo-interaction"
                | "volo-dialog"
                | "volo-rehearsal"
                | "shield"
                | "crossbows"
                | "shield-and-crossbows"
        )
    {
        println!(
            "{}",
            serde_json::to_string_pretty(&replay::run(mode, file, keys)?)?
        );
        return Ok(());
    }
    Err(io::Error::other(
        "Expected a story-catalog command and its inputs",
    ))
}
