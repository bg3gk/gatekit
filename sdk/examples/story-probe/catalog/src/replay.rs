//! Audit a single exported session using independently recorded launch keys.
mod entry;
pub(crate) mod export;
mod pair;
pub(crate) mod query;
mod scrolls;
mod temporary;
mod volo;
#[cfg(test)]
use super::Item;
use super::{
    ITEMS, Value, io, json,
    loadouts::{COMBINED, CROSSBOWS, Plan, SHIELD},
    require,
};
const PLANS: [Plan; 3] = [SHIELD, CROSSBOWS, COMBINED];
use std::{fs::File, io::Read};

const FIXTURE: &str = include_str!("../../fixtures/basic-level.json");

fn stock(name: &str) -> io::Result<&'static str> {
    include_str!("../../../../../crates/session/fixtures/stock-bin-27290467.sha256")
        .lines()
        .filter_map(|l| l.split_once(' '))
        .find_map(|(h, n)| (n == name).then_some(h))
        .ok_or_else(|| io::Error::other("Missing stock identity"))
}

fn actor(host: &Value, expected: &Value) -> io::Result<()> {
    require(
        host["GetHostCharacter"] == expected["host"]
            && host["GetRegion"] == expected["region"]
            && host["IsPlayer"] == 1
            && host["GetUserCount"] == 1
            && host["GetPosition"]
                .as_array()
                .is_some_and(|v| v.len() == 3 && v.iter().all(Value::is_number)),
        "Unexpected player, user count, position or region",
    )
}

fn valid_guid(id: &str) -> bool {
    id.len() == 36
        && id != "00000000-0000-0000-0000-000000000000"
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn check_scene(scene: &Value) -> io::Result<()> {
    let query = &scene["story"]["query"];
    let definition = &scene["story"]["definition"];
    let adapter = &scene["story"]["adapter"];
    let valid_node = |n: &Value| {
        n["kind"] == 8
            && n["arity"] == 3
            && n["shape_match"] == true
            && n["backlink"] == true
            && n["outputs"] == 0
            && n["tags"] == json!([11, 5, 5])
            && n["node_id"]
                .as_u64()
                .is_some_and(|v| v > 0 && v <= n["nodes"].as_u64().unwrap_or_default())
    };
    require(
        scene["completed"] == true
            && query["name"] == "QRY_StartDialog"
            && valid_node(query)
            && query["bucket"] == 358
            && query["vtable_rva"] == "78470"
            && query["slot_20_rva"] == "54820"
            && query["slot_b8_rva"] == "543b0"
            && definition["name"] == "QRY_StartDialog__DEF__"
            && definition["bucket"] == 436
            && definition["vtable_rva"] == "789b8"
            && definition["slot_20_rva"] == "bd80"
            && definition["slot_50_rva"] == "58140"
            && valid_node(definition)
            && definition["node_id"] != query["node_id"]
            && definition["nodes"] == query["nodes"],
        "Unconfirmed user query or definition",
    )?;
    require(
        adapter["shape_match"] == true
            && adapter["columns"] == json!([0, 1, 2])
            && adapter["reverse_identity"] == true
            && adapter["vector_length"]
                .as_u64()
                .is_some_and(|n| (3..=255).contains(&n))
            && adapter["id"].as_u64().is_some_and(|n| {
                n > 0
                    && n <= adapter["limit"].as_u64().unwrap_or_default()
                    && n <= adapter["count"].as_u64().unwrap_or_default()
            })
            && adapter["constants"] == 0,
        "Unconfirmed identity adapter",
    )?;
    let actors = scene["actors"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing actor rows"))?;
    require(
        actors.len() == crate::actors::GLOBALS.len(),
        "Missing actor observations",
    )?;
    for (actor, (name, id, template)) in actors.iter().zip(crate::actors::GLOBALS) {
        require(
            actor["error"].is_null()
                && actor["name"] == name
                && actor["global"] == id
                && actor["expected_template"] == template,
            "Wrong actor or incomplete query",
        )?;
        if actor["Exists"] == 0 {
            require(actor["step"] == "Exists", "Queries after absent actor")?;
            continue;
        }
        require(
            actor["Exists"] == 1 && actor["IsCharacter"] == 1 && actor["GetTemplate"] == template,
            "Changed actor",
        )?;
        if actor["IsOnStage"] == 0 {
            require(actor["step"] == "IsOnStage", "Queries after offstage actor")?;
            continue;
        }
        require(
            actor["IsOnStage"] == 1
                && actor["step"] == "GetPosition"
                && actor["GetPosition"]
                    .as_array()
                    .is_some_and(|p| p.len() == 3 && p.iter().all(Value::is_number))
                && actor["GetRegion"].as_str().is_some_and(|s| !s.is_empty())
                && ["IsPlayer", "IsInCombat", "GetHasOsirisDialog"]
                    .iter()
                    .all(|&key| matches!(actor[key].as_i64(), Some(0 | 1))),
            "Incomplete onstage observation",
        )?;
    }
    Ok(())
}

fn baseline(host: &Value, config: &Value, plan: Option<Plan>) -> io::Result<()> {
    let inv = &host["inventory"];
    let rows = inv["items"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing inventory"))?;
    require(
        inv["completed"] == true
            && inv["experiment"] == config["name"]
            && rows.len() == ITEMS.len(),
        "Incomplete inventory",
    )?;
    for (row, role) in rows.iter().zip(ITEMS) {
        let name = format!("{role:?}");
        let id = &config["initial_inventory"][&name];
        require(
            row["role"] == name
                && row["template"] == role.root()
                && if id.is_string() {
                    row["count"] == 1
                        && row["actual"] == role.root()
                        && row["owner"] == config["host"]
                        && row["instance"] == *id
                } else {
                    row["count"] == 0 && row["instance"].is_null()
                },
            &format!("Unexpected initial {name}"),
        )?;
    }
    for exp in PLANS {
        let arm = &host[exp.name];
        require(
            if plan.is_some_and(|p| p.name == exp.name) {
                arm["armed"] == true && arm["template"] == exp.steps[0].item().root()
            } else {
                arm.is_null()
            },
            "Unexpected equipment activation",
        )?;
    }
    Ok(())
}

#[derive(Default)]
struct Sequence {
    position: usize,
    instances: Vec<String>,
}

impl Sequence {
    fn accept(&mut self, s: &Value, config: &Value, plan: Plan) -> io::Result<()> {
        let index = self.position / 5;
        let step = self.position % 5;
        let slot = plan
            .steps
            .get(index)
            .ok_or_else(|| io::Error::other("Repeated experiment"))?;
        let root = slot.item().root();
        if matches!(step, 1 | 3) {
            let added = step == 1;
            let instance = s["instance"]
                .as_str()
                .ok_or_else(|| io::Error::other("Missing item ID"))?;
            require(
                s["actor"] == config["host"]
                    && if added {
                        s["event"] == "8000255b"
                            && s["template"] == root
                            && valid_guid(instance)
                            && ITEMS.iter().all(|r| r.root() != instance)
                            && self.instances.iter().all(|i| i != instance)
                            && s["actor"] != instance
                    } else {
                        s["event"] == "80000e03"
                            && Some(instance) == self.instances.get(index).map(String::as_str)
                    },
                "Wrong event, instance or owner",
            )?;
            if added {
                self.instances.push(instance.into());
            }
        } else {
            let (phase, next, command) = match step {
                0 => ("Add", "AddedEvent", "TemplateAddTo"),
                2 => ("Equip", "EquippedEvent", "Equip"),
                4 => (
                    "Verify",
                    if index + 1 == plan.steps.len() {
                        "Done"
                    } else {
                        "Add"
                    },
                    "GetEquippedItem",
                ),
                _ => return Err(io::Error::other("Repeated experiment")),
            };
            require(
                s["phase"] == phase
                    && s["completed"] == true
                    && s["next"] == next
                    && s["step"] == command
                    && s["template"] == root,
                "Missing, rejected or duplicate equipment step",
            )?;
            actor(&s["host"], config)?;
            for (k, prior) in plan.steps[..index].iter().enumerate() {
                require(
                    s[prior.key()].as_str() == self.instances.get(k).map(String::as_str),
                    "Previous equipment slot displaced",
                )?;
            }
            require(
                if step == 0 {
                    s["count"] == 0
                } else {
                    s["count"] == 1
                        && s["owner"] == config["host"]
                        && s["actual"] == root
                        && s["instance"].as_str() == self.instances.get(index).map(String::as_str)
                        && (step != 4 || s["instance"] == s[slot.key()])
                },
                "Unconfirmed item count, identity or equipped slot",
            )?;
        }
        self.position += 1;
        Ok(())
    }
}

fn coordinates(row: &Value) -> io::Result<[f32; 3]> {
    let values: [f32; 3] = std::array::from_fn(|i| row[i].as_f64().unwrap_or(f64::NAN) as f32);
    require(
        row.as_array().is_some_and(|a| a.len() == 3) && values.iter().all(|v| v.is_finite()),
        "Missing or invalid coordinates",
    )?;
    Ok(values)
}

fn check_staging(host: &Value, tutorial: bool) -> io::Result<()> {
    use crate::staging::{GUIDE_ENTRY, OFFSET, RADIUS};
    let target = &host["staging"];
    let point = coordinates(&target["position"])?;
    let source = coordinates(&target["source"])?;
    let valid = coordinates(&target["valid"])?;
    let d = (valid[0] - source[0]).hypot(valid[2] - source[2]);
    let peers = &host["dialogue"]["actors"];
    let peer = peers.as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            row["global"] == crate::actors::LAEZEL
                && row["IsOnStage"] == 1
                && row["GetRegion"] == host["GetRegion"]
        })
    });
    require(
        target["completed"] == true
            && target["step"] == "FindValidPosition"
            && target["IsControlled"] == 1
            && target["radius"] == json!(RADIUS)
            && target["avoid_danger"] == 1
            && target["horizontal_distance"]
                .as_f64()
                .is_some_and(|x| (x as f32 - d).abs() <= f32::EPSILON * d.max(1.0))
            && d <= RADIUS,
        "Unconfirmed local control or candidate position",
    )?;
    require(
        if tutorial {
            target["anchor"] == GUIDE_ENTRY && source == point
        } else {
            target["anchor"] == host["GetHostCharacter"]
                && point == coordinates(&host["GetPosition"])?
                && source == std::array::from_fn(|i| point[i] + OFFSET[i])
        },
        "Unexpected search origin",
    )?;
    require(
        if peer {
            target["peer"] == crate::actors::LAEZEL
                && matches!(target["IsInPartyWith"].as_i64(), Some(0 | 1))
        } else {
            target["peer"].is_null() && target["IsInPartyWith"].is_null()
        },
        "Unexpected party observation",
    )
}

fn check_guide(row: &Value, generation: u64, placement: &Value) -> io::Result<()> {
    let fixture: Value = serde_json::from_str(include_str!("../../fixtures/nautiloid.json"))?;
    actor(&row["host"], &fixture)?;
    require(
        row["completed"] == true
            && row["mapping"] == generation
            && row["world"].as_u64().is_some_and(|n| n > 0)
            && row["campaign"] == fixture["campaign"]
            && row["GetTemplate"] == fixture["template"]
            && row["candidate"] == placement["valid"]
            && coordinates(&row["candidate"])? == coordinates(&fixture["anchor"])?
            && row["row"]["ordinal"] == 514
            && row["row"]["arity"] == 10
            && row["row"]["handle"] == "80001011"
            && ["method_rva", "vtable_rva"].iter().all(|k| {
                row["row"][k]
                    .as_str()
                    .is_some_and(|s| u32::from_str_radix(s, 16).is_ok_and(|v| v > 0))
            }),
        "Wrong guide trial, candidate or table",
    )?;
    let mut eligible = true;
    for (key, expected) in [
        ("IsControlled", 1),
        ("IsInCombat", 0),
        ("IsOnStage", 1),
        ("IsDead", 0),
        ("CanMove", 1),
        ("IsMovementBlocked", 0),
        ("IsDialogueBlocked", 0),
        ("IsInForceTurnBasedMode", 0),
        ("IsInTrigger", 0),
        ("PositionIsInTrigger", 1),
    ] {
        require(
            matches!(row[key].as_i64(), Some(0 | 1)),
            "Missing guide condition",
        )?;
        eligible &= row[key] == expected
    }
    require(row["eligible"] == eligible, "Invalid guide eligibility")
}

// A load can publish the same table twice before the first gameplay
// event. The first publication still expires the previous table. It does
// not enter a new Host world or require a gameplay sample of its own.
fn loading_pair(before: &Value, after: &Value) -> bool {
    let server = &before["server"];
    let successive = |key: &str| {
        before[key]
            .as_u64()
            .and_then(|v| v.checked_add(1))
            .is_some_and(|next| after[key] == next)
    };
    successive("seq")
        && successive("generation")
        && before["thread"] == after["thread"]
        && before["session"] == after["session"]
        && server["stable"] == true
        && server["status"] == 7
        && server["matches_loaded_sample"] == false
        && before["server"] == after["server"]
        && before["observation"]["mappings"].is_object()
        && before["observation"]
            .as_object()
            .is_some_and(|o| o.len() == 1)
        && before["observation"] == after["observation"]
}

pub fn run(mode: &str, file: &str, keys: &[String]) -> io::Result<Value> {
    verify(mode, keys, |keys| {
        let source = std::path::Path::new(file);
        if source.is_dir() {
            return export::read(source, keys);
        }
        let mut content = String::new();
        File::open(file)?
            .take((1 << 20) + 1)
            .read_to_string(&mut content)?;
        Ok(content)
    })
}

// Recover only the journal prefix observed on both sides of a client read.
// A later quickload can share the process and package without sharing that
// conversation. Never infer the boundary from a selector number alone.
pub(crate) fn confirm(source: &str, log: &std::path::Path, digest: &str) -> io::Result<Value> {
    use sha2::{Digest, Sha256};
    let report: Value = serde_json::from_str(source)?;
    let stamp = &report["armed"];
    let mode = report["verified"]
        .as_str()
        .ok_or_else(|| io::Error::other("Missing replay mode"))?;
    require(
        matches!(mode, "volo-dialog" | "volo-rehearsal")
            && report["generations"] == 1
            && report["gameplay_samples"] == 1
            && report["loading_mappings"] == json!([])
            && report["observed_shutdown"] == false
            && report["reload_observed"] == false,
        "Expected the first verified dialogue generation",
    )?;
    let keys =
        ["image", "session", "profile", "package", "pid", "born"].map(|key| match &stamp[key] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
    let checked = verify(mode, &keys, |_| {
        let mut content = String::new();
        File::open(log)?
            .take((1 << 20) + 1)
            .read_to_string(&mut content)?;
        require(content.len() <= 1 << 20, "Oversized launch export")?;
        let mut prefix = String::new();
        let mut hash = Sha256::new();
        for line in content.trim_start_matches('\u{feff}').lines() {
            prefix.push_str(line);
            prefix.push('\n');
            hash.update(line);
            hash.update(b"\n");
            if format!("{:x}", hash.clone().finalize()) == digest {
                return Ok(prefix);
            }
        }
        Err(io::Error::other(
            "Client observation refers to a different journal",
        ))
    })?;
    verify_export(source, &checked)?;
    Ok(checked)
}

// Compare the canonical export with its original text. Re-parsing world
// coordinates through a second JSON decoder can round a final bit.
fn verify_export(source: &str, checked: &Value) -> io::Result<()> {
    let normalized = source.replace("\r\n", "\n");
    require(
        normalized.strip_suffix('\n').unwrap_or(&normalized)
            == serde_json::to_string_pretty(checked)?,
        "Report does not reproduce at the observed journal boundary",
    )
}

#[test]
fn a_roundtrip_sensitive_coordinate_still_needs_exact_export_bytes() -> io::Result<()> {
    let record = json!({"position":-3.5762786865234375e-7_f64});
    let export = serde_json::to_string_pretty(&record)?;
    verify_export(&format!("{}\r\n", export.replace('\n', "\r\n")), &record)?;
    assert!(verify_export(&export.replace("4375e", "438e"), &record).is_err());
    Ok(())
}

fn verify(
    mode: &str,
    keys: &[String],
    load: impl FnOnce(&[String]) -> io::Result<String>,
) -> io::Result<Value> {
    let mut config: Value = serde_json::from_str(FIXTURE)?;
    let (keys, camp) = if mode == "camp-check" {
        let [keys @ .., data, save, hash] = keys else {
            return Err(io::Error::other(
                "Expected launch keys, Data, .lsv copy and SHA-256",
            ));
        };
        require(
            keys.len() == 6,
            "Expected six launch keys before the camp inputs",
        )?;
        let audit = crate::scene::camp::audit(data.as_ref(), save.as_ref(), hash)?;
        config["host"] = json!(crate::camp::HERO);
        config["region"] = json!(crate::camp::REGION);
        config["name"] = json!("Wilderness");
        (keys, Some(audit))
    } else {
        (keys, None)
    };
    let rehearsal = mode == "volo-rehearsal";
    let interactive = matches!(mode, "volo-interaction" | "volo-dialog") || rehearsal;
    let mut interaction = volo::Interaction::new(mode == "volo-dialog" || rehearsal, rehearsal);
    let scrolling = interactive || matches!(mode, "scrolls" | "scrolls-ready" | "scrolls-added");
    let mut set = scrolls::Set::default();
    let paired = matches!(mode, "daggers" | "daggers-ready" | "daggers-equipped");
    let mut pair = pair::Comparison::default();
    let creating = mode == "actor" || paired;
    let mut spawn = temporary::Temporary::default();
    let entering = matches!(mode, "entry-ready" | "entry");
    let mut entry = entry::Entry::default();
    let guide = mode == "guide" || entering;
    let mut inspections = Vec::new();
    let moving = interactive || mode == "volo-arrival";
    let observing = mode == "volo-check" || moving || camp.is_some();
    let mut arrival = volo::Arrival::default();
    let mut observations = Vec::new();
    let mut worlds = 0u64;
    let staging = mode == "staging" || creating || guide || observing;
    let tutorial = mode == "tutorial" || guide || (mode == "staging" && keys.len() == 7);
    let keys = if tutorial {
        let (host, keys) = keys
            .split_last()
            .ok_or_else(|| io::Error::other("Missing tutorial host"))?;
        require(
            valid_guid(host),
            "Expected an independently verified tutorial host UUID",
        )?;
        config["region"] = json!("TUT_Avernus_C");
        config["host"] = json!(host);
        keys
    } else {
        keys
    };
    let [image, session, profile, pin, pid, born] = keys else {
        return Err(io::Error::other(
            "Expected image, Player token, profile ID, pin, PID and creation FILETIME",
        ));
    };
    require(
        matches!(image.as_str(), "bg3.exe" | "bg3_dx11.exe")
            && session.len() == 32
            && pin.len() == 64
            && session
                .bytes()
                .chain(pin.bytes())
                .all(|b| b.is_ascii_hexdigit())
            && !profile.is_empty(),
        "Invalid launch keys",
    )?;
    let pid = pid.parse::<u32>().map_err(io::Error::other)?;
    let born = born.parse::<u64>().map_err(io::Error::other)?;
    let content = load(keys)?;
    require(content.len() <= 1 << 20, "Oversized story log")?;
    let mut lines = content.trim_start_matches('\u{feff}').lines();
    let armed: Value = serde_json::from_str(lines.next().unwrap_or_default())?;
    let stamp = &armed["armed"];
    require(
        pid != 0
            && born != 0
            && stamp["pid"] == pid
            && stamp["born"] == born
            && stamp["profile"] == profile.as_str()
            && stamp["session"] == session.as_str()
            && stamp["package"] == pin.as_str()
            && stamp["image"] == image.as_str()
            && stamp["build"] == config["build"]
            && stamp["sha256"] == stock(image)?
            && stamp["osiris"] == stock("Osiris.dll")?,
        "Launch identity mismatch",
    )?;
    let plan = PLANS.into_iter().find(|p| p.name == mode);
    let dialogue = mode == "dialogue" || tutorial || staging;
    let n = if interactive || camp.is_some() {
        72 + crate::scene::DIALOG_READS.len() + 1
    } else if observing {
        72
    } else if scrolling {
        43
    } else if entering {
        69
    } else if guide {
        68
    } else if staging {
        58
    } else if dialogue {
        55
    } else {
        42
    };
    let mut placement = Value::Null;
    let mut scene = Value::Null;
    let mut generation = 0u64;
    let mut samples = 0u64;
    let mut loading = Vec::new();
    let mut last_mapping = Value::Null;
    let mut tid = 0u64;
    let mut start = false;
    let mut sequence = Sequence::default();
    let mut stopped = false;
    for (index, line) in lines.enumerate() {
        require(!stopped, "Trailing records after shutdown")?;
        let row: Value = serde_json::from_str(line)?;
        if !row["stopped"].is_null() {
            if mode == "volo-dialog" || rehearsal {
                require(
                    ["busy", "stale", "closed", "queue_full"]
                        .iter()
                        .all(|&k| row["counters"][k] == 0),
                    "Incomplete conversation coverage at shutdown",
                )?;
            }
            require(
                row["stopped"] == stamp["session"] && row["mappings"] == generation,
                "Wrong shutdown identity",
            )?;
            stopped = true;
            continue;
        }
        require(
            row["session"] == stamp["session"] && row["seq"] == index + 1,
            "Mixed sessions or record gap",
        )?;
        let obs = &row["observation"];
        let map = &obs["mappings"];
        if !map.is_null() {
            if generation != samples + loading.len() as u64 {
                require(
                    tutorial && !start && loading_pair(&last_mapping, &row),
                    "Missing gameplay sample before another mapping",
                )?;
                loading.push(generation);
                last_mapping = Value::Null;
            } else if tutorial {
                last_mapping = row.clone();
            }
            require(
                generation == samples + loading.len() as u64
                    && map["count"] == 1303
                    && map["missing"] == json!([])
                    && map["rows"].as_array().is_some_and(|r| {
                        r.len() == n && r.iter().all(|entry| entry["match"] == true)
                    }),
                "Missing sample or mapping mismatch",
            )?;
            if interactive || camp.is_some() {
                volo::dialog_mappings(map)?;
            }
            generation += 1;
            tid = row["thread"].as_u64().unwrap_or_default();
            start = false;
        }
        require(
            tid != 0 && row["generation"] == generation,
            "Unexpected mapping generation",
        )?;
        if obs["event"]["name"] == "LevelGameplayStarted" {
            require(
                !start
                    && row["thread"] == tid
                    && obs["event"]["match"] == true
                    && obs["mapping_thread"] == true,
                "Unexpected gameplay event",
            )?;
            start = true;
        }
        let host = &obs["host"];
        if !obs["arrival"].is_null() {
            let command = &obs["arrival"];
            require(
                moving
                    && generation == 1
                    && samples == 1
                    && worlds == 1
                    && host.is_null()
                    && row["server"]["matches_loaded_sample"] == true
                    && row["thread"].as_u64().is_some_and(|n| {
                        n > 0
                            && (n == tid
                                || command["phase"] == "Request"
                                || interactive && command["phase"] == "Inspect")
                    }),
                "Unexpected arrival owner or inactive world",
            )?;
            let first = observations
                .first()
                .ok_or_else(|| io::Error::other("Missing initial speaker sample"))?;
            if interactive && arrival.arrived() {
                interaction.accept(command, &set, first, &config)?;
            } else {
                arrival.accept(command, first, &config)?;
            }
        }
        if !obs["volo_world"].is_null() {
            let world = &obs["volo_world"];
            require(
                observing
                    && row["thread"].as_u64().is_some_and(|n| n != 0)
                    && worlds + 1 == generation
                    && camp.as_ref().map_or_else(
                        || world["campaign_matched"] == true,
                        |save| {
                            world["local"] == true
                                && world["campaign_sha256"]
                                    == save["module_check"]["campaign_sha256"]
                        },
                    )
                    && world["world"] == generation,
                "Unexpected Volo experiment world or campaign",
            )?;
            worlds = generation;
        }
        require(
            observing || host["volo"].is_null(),
            "Unexpected Volo experiment",
        )?;
        if !obs["scroll_world"].is_null() {
            require(
                scrolling && row["thread"].as_u64().is_some_and(|v| v > 0),
                "Unexpected scroll world",
            )?;
            set.enter(generation, &obs["scroll_world"])?;
        }
        require(
            scrolling || obs["scrolls"].is_null() && host["scrolls"].is_null(),
            "Unexpected scroll experiment",
        )?;
        require(guide || obs["guide"].is_null(), "Unexpected guide request")?;
        if !obs["entry"].is_null() {
            let cmd = &obs["entry"];
            require(
                entering
                    && start
                    && cmd["mapping"] == generation
                    && row["server"]["matches_loaded_sample"] == true
                    && row["thread"]
                        .as_u64()
                        .is_some_and(|n| n > 0 && (n == tid || cmd["phase"] == "Request")),
                "Unexpected or expired guide action",
            )?;
            entry.accept(cmd)?;
        }
        require(
            creating || host["actor"].is_null() && obs["actor"].is_null(),
            "Unexpected actor request",
        )?;
        for p in PLANS {
            require(
                mode == p.name || obs[p.name].is_null(),
                "Unexpected equipment action",
            )?;
        }
        let action = &obs[if guide {
            "guide"
        } else if paired {
            "actor"
        } else if scrolling {
            "scrolls"
        } else {
            mode
        }];
        if paired && action["phase"] == "World" {
            require(
                generation == 1 && host.is_null() && row["thread"].as_u64().is_some_and(|n| n > 0),
                "Unexpected comparison world",
            )?;
            pair.enter(action)?;
            continue;
        }
        if !host.is_null() || !action.is_null() {
            require(
                start
                    && row["thread"].as_u64().is_some_and(|n| {
                        n > 0
                            && (n == tid
                                || (scrolling || paired)
                                    && host.is_null()
                                    && action["phase"] == "Request")
                    })
                    && row["server"]["matches_loaded_sample"] == true,
                "Unverified server context",
            )?;
        }
        if !host.is_null() {
            require(
                samples + loading.len() as u64 + 1 == generation
                    && host["completed"] == true
                    && host["event_result"] == 0,
                "Missing or repeated host sample",
            )?;
            actor(host, &config)?;
            if scrolling {
                set.sample(generation, host)?;
            }
            if creating {
                spawn.sample(generation, host)?;
                if paired {
                    pair.sample(generation, host, &config)?;
                } else {
                    require(
                        host["actor"]["manual"].is_null() && host["actor"]["control"].is_null(),
                        "Unexpected paired experiment",
                    )?;
                }
            }
            if staging && (generation == 1 || tutorial || observing) {
                require(
                    host["staging"]["generation"] == generation,
                    "Stale placement observation",
                )?;
                check_staging(host, tutorial)?;
                placement = host["staging"].clone();
            } else {
                require(host["staging"].is_null(), "Unexpected staging query")?;
            }
            if generation == 1 || tutorial || scrolling || observing {
                if tutorial {
                    require(
                        host["inventory"]["error"]
                            == if generation == 1 {
                                "outside inventory experiment"
                            } else {
                                "first mapping only"
                            }
                            && host["inventory"]["items"] == json!([])
                            && PLANS.iter().all(|p| host[p.name].is_null()),
                        "Unexpected tutorial equipment access",
                    )?;
                } else if camp.is_some() {
                    volo::inventory(host)?;
                } else {
                    baseline(host, &config, plan)?;
                }
                if dialogue {
                    scene = host["dialogue"].clone();
                    require(
                        scene["generation"] == generation,
                        "Stale dialogue observation",
                    )?;
                    check_scene(&scene)?;
                    if observing {
                        volo::check(
                            host,
                            generation,
                            image,
                            observations.first(),
                            interactive,
                            camp.as_ref(),
                        )?;
                        if rehearsal {
                            volo::start(&host["volo"], &config["host"])?;
                        }
                        observations.push(host["volo"].clone());
                    }
                } else {
                    require(host["dialogue"].is_null(), "Unexpected dialogue scan")?;
                }
            } else if paired {
                baseline(host, &config, None)?;
                require(
                    host["dialogue"].is_null(),
                    "Unexpected dialogue scan after restoration",
                )?;
            } else {
                require(
                    host["inventory"]["error"] == "first mapping only"
                        && host["inventory"]["items"] == json!([])
                        && host["dialogue"].is_null()
                        && PLANS.iter().all(|p| host[p.name].is_null()),
                    "Repeated inventory scan or activation",
                )?;
            }
            samples += 1;
        }
        if !action.is_null() {
            if scrolling {
                require(
                    generation == 1 && samples == 1 && host.is_null(),
                    "Unexpected scroll action",
                )?;
                if interactive {
                    require(arrival.arrived(), "Scrolls before Volo arrived")?;
                    interaction.scrolls(action, &observations[0], &config)?;
                }
                set.accept(action, &config)?;
                continue;
            }
            if guide {
                require(
                    samples as usize == inspections.len() + 1
                        && placement["generation"] == generation,
                    "Stale or repeated guide result",
                )?;
                check_guide(action, generation, &placement)?;
                if entering {
                    entry.sample(action, image)?;
                }
                let mut inspection = action.clone();
                inspection["mapping_thread"] = json!(tid);
                inspections.push(inspection);
                continue;
            }
            require(
                (plan.is_some() || creating) && generation == 1 && samples == 1,
                "Unexpected experiment action",
            )?;
            if creating {
                require(
                    host.is_null(),
                    "Unexpected simultaneous sample and actor command",
                )?;
                if paired {
                    pair.accept(&mut spawn, action, &config)?;
                } else {
                    spawn.accept(action, &config)?;
                }
                continue;
            }
            sequence.accept(
                action,
                &config,
                plan.ok_or_else(|| io::Error::other("Unexpected action"))?,
            )?;
        }
    }
    require(
        samples > 0
            && (!guide || inspections.len() == samples as usize)
            && (!observing || observations.len() == samples as usize && worlds == samples)
            && generation == samples + loading.len() as u64
            && sequence.position == plan.map_or(0, |p| p.steps.len() * 5),
        "Incomplete final sample or missing equipment evidence",
    )?;
    let temporary = if paired {
        pair.finish(&spawn, mode, &config)?
    } else if creating {
        spawn.finish()?
    } else {
        Value::Null
    };
    let guide_entry = if entering {
        entry.finish(mode == "entry-ready")?
    } else {
        Value::Null
    };
    let report = if interactive {
        interaction.finish(&arrival, &set, samples, &observations[0])?
    } else {
        Value::Null
    };
    let scrolls = if interactive {
        set.interaction()?
    } else if mode == "scrolls-added" {
        set.added()?
    } else if scrolling {
        set.finish(mode == "scrolls-ready")?
    } else {
        Value::Null
    };
    let arrival = if moving && (!interactive || arrival.requested()) {
        arrival.finish(samples == 2)?
    } else {
        Value::Null
    };
    Ok(
        json!({"verified":mode,"armed":stamp,"camp":camp,"generations":generation,"loading_mappings":loading,"gameplay_samples":samples,"reload_observed":samples>1,
        "observed_shutdown":stopped,"initial_items":if tutorial{0}else{ITEMS.len()},"instances":sequence.instances,"dialogue":scene,"staging":placement,"temporary_actor":temporary,"guide":inspections, "entry":guide_entry, "scrolls":scrolls, "volo":observations,"arrival":arrival,"interaction":report}),
    )
}

#[test]
fn a_paired_publication_on_reload_must_be_adjacent_identical_and_outside_gameplay() {
    let mut first = json!({"seq":56,"generation":3,"session":"launch","thread":13560,
        "server":{"status":7,"stable":true,"matches_loaded_sample":false},
        "observation":{"mappings":{"count":1303,"rows":[{"match":true}],"missing":[]}}});
    let mut second = first.clone();
    second["seq"] = json!(57);
    second["generation"] = json!(4);
    assert!(loading_pair(&first, &second));
    for key in [
        "seq",
        "generation",
        "session",
        "thread",
        "server",
        "observation",
    ] {
        let mut changed = second.clone();
        changed[key] = Value::Null;
        assert!(!loading_pair(&first, &changed));
    }
    first["server"]["matches_loaded_sample"] = json!(true);
    second["server"] = first["server"].clone();
    assert!(!loading_pair(&first, &second));
}

#[test]
fn guide_replay_checks_the_loaded_mapping_and_keeps_ineligibility_observable() {
    let c: Value = serde_json::from_str(include_str!("../../fixtures/nautiloid.json")).unwrap();
    let placement = json!({"valid":c["anchor"]});
    // A menu can publish the first mapping without entering a Host world.
    let mut row = json!({
        "mapping":2, "world":1, "completed":true, "candidate":c["anchor"],
        "campaign":c["campaign"], "GetTemplate":c["template"],
        "host":{"GetHostCharacter":c["host"], "GetRegion":c["region"],
            "GetUserCount":1, "IsPlayer":1, "GetPosition":[10,20,30]},
        "row":{"ordinal":514, "arity":10, "handle":"80001011",
            "method_rva":"1234", "vtable_rva":"4321"},
        "IsControlled":1, "IsInCombat":0, "IsOnStage":1, "IsDead":0,
        "CanMove":1, "IsMovementBlocked":0, "IsDialogueBlocked":0,
        "IsInForceTurnBasedMode":0, "IsInTrigger":0, "PositionIsInTrigger":1,
        "eligible":true
    });
    check_guide(&row, 2, &placement).unwrap();
    assert!(check_guide(&row, 1, &placement).is_err());
    for key in [
        "world",
        "campaign",
        "GetTemplate",
        "row",
        "candidate",
        "IsControlled",
        "IsInTrigger",
        "PositionIsInTrigger",
        "CanMove",
        "IsDialogueBlocked",
    ] {
        let mut changed = row.clone();
        changed[key] = Value::Null;
        assert!(check_guide(&changed, 2, &placement).is_err());
    }
    row["CanMove"] = json!(0);
    assert!(check_guide(&row, 2, &placement).is_err());
    row["eligible"] = json!(false);
    check_guide(&row, 2, &placement).unwrap();
}

#[test]
fn staging_replay_distinguishes_trigger_from_host_and_requires_a_valid_position() {
    let mut row = json!({"GetHostCharacter":"hero","GetPosition":[1,2,3],"staging":{
        "anchor":"hero","position":[1,2,3],"source":[3,2,1],"valid":[4,2,1],
        "completed":true,"step":"FindValidPosition","IsControlled":1,"avoid_danger":1,
        "horizontal_distance":1,"radius":crate::staging::RADIUS}});
    check_staging(&row, false).unwrap();
    assert!(check_staging(&row, true).is_err());
    row["staging"]["valid"] = json!([3, 2, 8]);
    row["staging"]["horizontal_distance"] = json!(7);
    assert!(check_staging(&row, false).is_err());
    row["staging"]["anchor"] = json!(crate::staging::GUIDE_ENTRY);
    row["staging"]["source"] = json!([1, 2, 3]);
    row["staging"]["valid"] = json!([1, 2, 3]);
    row["staging"]["horizontal_distance"] = json!(0);
    check_staging(&row, true).unwrap();
    assert!(check_staging(&row, false).is_err());
}

#[test]
fn successful_callback_alone_is_insufficient_and_duplicate_commands_are_rejected() {
    let config: Value = serde_json::from_str(FIXTURE).unwrap();
    let event = json!({"phase":"Add","completed":true,"step":"TemplateAddTo","count":0,"next":"AddedEvent",
        "template":Item::Shield.root(),"host":{"GetHostCharacter":config["host"],"GetRegion":config["region"],
        "IsPlayer":1,"GetUserCount":1,"GetPosition":[1,2,3]}});
    let mut seq = Sequence::default();
    seq.accept(&event, &config, SHIELD).unwrap();
    assert!(seq.accept(&event, &config, SHIELD).is_err());
    assert_eq!(seq.position, 1);
}
