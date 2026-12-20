//! Compare two read-only samples without treating a successful read as a
//! successful movement, a dialog request or a change to a story flag.
use super::*;
use crate::{
    actors::{GLOBALS, VOLO},
    volo::{GLOBAL, RESEARCH},
};
mod interaction;
pub(super) use interaction::Interaction;

use crate::scene::{DIALOG_READS, REQUEST};

pub(super) fn dialog_mappings(map: &Value) -> io::Result<()> {
    let rows = map["rows"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing story mapping"))?;
    for (name, ordinal, tags) in DIALOG_READS
        .into_iter()
        .chain([REQUEST])
        .chain(crate::scene::PREPARATION)
    {
        let mut matches = rows.iter().filter(|r| r["name"] == name);
        let kind = if name == REQUEST.0 {
            3
        } else if name == "SetFlag" {
            1
        } else {
            2
        };
        let handle = 0x8000_0000_u32 | (ordinal << 3) | kind;
        require(
            matches.next().is_some_and(|r| {
                r["id"] == format!("{handle:08x}")
                    && r["match"] == true
                    && r["types"] == json!(tags)
            }) && matches.next().is_none(),
            &format!("Unverified dialog mapping: {name}"),
        )?;
    }
    Ok(())
}

fn speakers(row: &Value, hero: &Value) -> io::Result<bool> {
    speaker_state(row, hero, [0, 0])
}

pub(super) fn start(row: &Value, hero: &Value) -> io::Result<()> {
    let (name, id) = crate::conversation::START;
    let v = &row["flags"][name];
    require(
        v["id"] == id && v["name"] == name && v["object"] == *hero && v["value"] == 0,
        "Missing, wrong-scope or active surgery marker",
    )
}

fn speaker_state(row: &Value, hero: &Value, expected: [i32; 2]) -> io::Result<bool> {
    let mut eligible = true;
    for (key, id) in [("hero", hero), ("speaker", &json!(VOLO))] {
        let actor = &row[key];
        require(
            actor["actor"] == *id
                && actor["GetTemplate"].as_str().is_some_and(valid_guid)
                && actor["IsInCombat"] == 0
                && actor["IsOnStage"] == 1,
            "Unconfirmed speaker, stage or template",
        )?;
        for condition in [
            "IsDead",
            "CanMove",
            "IsMovementBlocked",
            "IsDialogueBlocked",
            "IsSpeakerReserved",
            "IsInForceTurnBasedMode",
        ] {
            if key == "speaker" && condition == "IsInForceTurnBasedMode" {
                require(
                    actor[condition].is_null(),
                    "Unexpected player query on Volo",
                )?;
                continue;
            }
            require(
                matches!(actor[condition].as_i64(), Some(0 | 1)),
                "Unconfirmed speaker condition",
            )?;
            eligible &= actor[condition] == i32::from(condition == "CanMove");
        }
    }
    require(
        row["speaker"]["GetTemplate"] == GLOBALS[0].2,
        "Mismatched Volo template",
    )?;
    for ((key, id), v) in RESEARCH.into_iter().zip(expected) {
        let flag = &row["flags"][key];
        require(
            flag["id"] == id
                && flag["name"] == key
                && flag["object"] == GLOBAL
                && matches!(flag["value"].as_i64(), Some(0 | 1)),
            "Missing global research flag",
        )?;
        eligible &= flag["value"] == v;
    }
    Ok(eligible)
}

pub(super) fn inventory(host: &Value) -> io::Result<()> {
    let inv = &host["inventory"];
    let rows = inv["items"]
        .as_array()
        .ok_or_else(|| io::Error::other("Missing camp inventory"))?;
    require(
        inv["completed"] == true
            && inv["experiment"] == "Wilderness"
            && inv["items"] == host["volo"]["items"]
            && rows.len() == ITEMS.len()
            && PLANS.iter().all(|p| host[p.name].is_null()),
        "Unexpected camp inventory or equipment action",
    )?;
    let mut seen = std::collections::BTreeSet::new();
    for (row, role) in rows.iter().zip(ITEMS) {
        let instance = &row["instance"];
        require(
            row["role"] == format!("{role:?}")
                && row["template"] == role.root()
                && match row["count"].as_i64() {
                    Some(0) => {
                        instance.is_null() && row["owner"].is_null() && row["actual"].is_null()
                    }
                    Some(1..=2_147_483_647) => {
                        row["owner"] == crate::camp::HERO
                            && row["actual"] == role.root()
                            && instance.as_str().is_some_and(|id| {
                                valid_guid(id)
                                    && id != role.root()
                                    && id != crate::camp::HERO
                                    && seen.insert(id)
                            })
                    }
                    _ => false,
                },
            "Unverified owner, identity or count in camp inventory",
        )?;
    }
    Ok(())
}

fn check_camp(host: &Value, save: &Value) -> io::Result<()> {
    let observation = &host["volo"];
    let other = &host["dialogue"]["actors"][0];
    require(
        other["GetRegion"] == crate::camp::REGION
            && observation["speaker"]["GetHasOsirisDialog"] == other["GetHasOsirisDialog"]
            && observation["hero"]["position"] == host["GetPosition"]
            && observation["speaker"]["position"] == other["GetPosition"],
        "Mismatched camp actor observations",
    )?;
    for key in ["hero", "speaker"] {
        require(
            observation[key]["actor"] == save[key]["actor"]
                && coordinates(&observation[key]["position"])?
                    == coordinates(&save[key]["position"])?
                && observation[key]["GetHasOsirisDialog"] == save[key]["has_osiris_dialog"],
            &format!("Changed {key} position or Osiris registration since the save"),
        )?;
    }
    for (name, id) in crate::camp::LOCATIONS.into_iter().chain(RESEARCH) {
        let f = &observation["flags"][name];
        require(
            f["id"] == id
                && f["name"] == name
                && f["object"] == GLOBAL
                && matches!(f["value"].as_i64(), Some(0 | 1))
                && f["value"] == save["story"]["flags"][name],
            &format!("Unconfirmed saved flag {name}"),
        )?;
    }
    interaction::dialogs(&observation["dialogs"])
}

pub(super) fn check(
    host: &Value,
    generation: u64,
    image: &str,
    previous: Option<&Value>,
    interactive: bool,
    camp: Option<&Value>,
) -> io::Result<()> {
    let expected: Value = serde_json::from_str(include_str!("../../../fixtures/volo.json"))?;
    let other = &host["dialogue"]["actors"][0];
    let observation = &host["volo"];
    require(
        (1..=2).contains(&generation)
            && observation["generation"] == generation
            && observation["completed"] == true
            && observation["step"] == "GetFlag"
            && observation["error"].is_null()
            && other["global"] == VOLO
            && other["IsInCombat"] == 0
            && other["IsOnStage"] == 1
            && other["IsPlayer"] == 0,
        "Unexpected staging, global Volo position or missing observation",
    )?;
    if let Some(save) = camp {
        check_camp(host, save)?;
    } else {
        require(
            coordinates(&host["GetPosition"])? == coordinates(&expected["host_origin"])?
                && coordinates(&host["staging"]["valid"])? == coordinates(&expected["candidate"])?
                && other["GetRegion"] == expected["region"]
                && coordinates(&other["GetPosition"])? == coordinates(&expected["origin"])?,
            "Unexpected Basic Level staging or Volo origin",
        )?;
    }
    let (vtable, method) = match image {
        "bg3_dx11.exe" => ("5774ce0", "2ab0740"),
        "bg3.exe" => ("5789928", "2ab0650"),
        _ => return Err(io::Error::other("Unexpected Volo image")),
    };
    for (name, ordinal, arity, kind) in [
        ("TeleportTo", 515, 8, 1u32),
        ("SetOnStage", 556, 2, 1),
        ("GetFlag", 483, 3, 2),
        ("GetFlagName", 487, 2, 2),
        ("SetFlag", 482, 4, 1),
        ("DialogRequestStop", 474, 1, 1),
        ("IsSpeakerReserved", 1262, 2, 2),
        ("GetDistanceTo", 545, 3, 2),
    ]
    .into_iter()
    .chain(
        DIALOG_READS
            .into_iter()
            .filter(|_| interactive || camp.is_some())
            .map(|(name, n, tags)| (name, n, tags.len(), 2)),
    ) {
        let row = &observation["rows"][name];
        let handle = 0x8000_0000_u32 | (ordinal << 3) | kind;
        require(
            row["ordinal"] == ordinal
                && row["arity"] == arity
                && row["handle"] == format!("{handle:08x}")
                && row["vtable_rva"] == vtable
                && row["method_rva"] == method,
            &format!("Unconfirmed DIV row: {name}"),
        )?;
    }
    let eligible = speakers(observation, &host["GetHostCharacter"])?;
    require(
        observation["eligible"] == eligible,
        "Inconsistent Volo readiness",
    )?;
    if let Some(initial) = previous {
        require(
            generation == 2
                && [
                    "hero", "speaker", "flags", "rows", "eligible", "dialogs", "items",
                ]
                .iter()
                .all(|&key| initial[key] == observation[key]),
            "Changed actor, condition or flag after reload",
        )?;
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Arrival {
    requested: bool,
    returned: bool,
    signals: Vec<Value>,
    position: Option<Value>,
}

impl Arrival {
    pub(super) fn requested(&self) -> bool {
        self.requested
    }

    pub(super) fn arrived(&self) -> bool {
        self.position.is_some()
    }

    pub(super) fn accept(
        &mut self,
        row: &Value,
        initial: &Value,
        config: &Value,
    ) -> io::Result<()> {
        require(
            initial["eligible"] == true,
            "Ineligible speakers for arrival",
        )?;
        let expected: Value = serde_json::from_str(include_str!("../../../fixtures/volo.json"))?;
        match row["phase"].as_str() {
            Some("Request") => {
                require(
                    !self.requested
                        && row["world"] == 1
                        && row["mapping"] == 1
                        && row["selector"] == 1
                        && row["accepted"] == true,
                    "Missing or repeated Volo request",
                )?;
                self.requested = true;
            }
            Some("Signal") => {
                require(
                    self.requested
                        && self.signals.len() < 8
                        && row["actor"] == VOLO
                        && row["event_result"] == 0
                        && matches!(row["event"].as_str(), Some("Teleported" | "EnteredLevel")),
                    "Unexpected movement signal",
                )?;
                self.signals.push(row["event"].clone());
            }
            Some("Move") => {
                let before = &row["preflight"];
                require(
                    self.requested
                        && !self.returned
                        && row["issued"] == true
                        && row["returned"] == true
                        && row["completed"] == true
                        && row["error"].is_null()
                        && row["hero"] == config["host"]
                        && coordinates(&row["valid"])? == coordinates(&expected["candidate"])?
                        && before["generation"] == 1
                        && before["step"] == "GetFlag"
                        && ["hero", "speaker", "rows", "flags"]
                            .iter()
                            .all(|&k| before[k] == initial[k]),
                    "Unexpected or repeated movement, changed actors or operation",
                )?;
                self.returned = true;
            }
            Some("Position") => {
                require(self.returned, "Position before arrival dispatch")?;
                if row["completed"] == false
                    && row["error"] == "Volo not yet present in the loaded region"
                    && self.position.is_none()
                {
                    return Ok(());
                }
                let actor = &row["speaker"];
                let a = coordinates(&row["position"])?;
                let b = coordinates(&actor["GetPosition"])?;
                let squared = a
                    .into_iter()
                    .zip(b)
                    .map(|(x, y)| (x - y) * (x - y))
                    .sum::<f32>();
                let r = crate::staging::RADIUS;
                require(
                    row["completed"] == true
                        && row["error"].is_null()
                        && row["controlled"] == 1
                        && row["player"] == config["host"]
                        && row["region"] == config["region"]
                        && actor["global"] == VOLO
                        && actor["GetTemplate"] == GLOBALS[0].2
                        && actor["GetRegion"] == config["region"]
                        && actor["IsOnStage"] == 1
                        && actor["IsPlayer"] == 0
                        && actor["error"].is_null()
                        && row["operation"] == initial["rows"]["GetDistanceTo"]
                        && speakers(&row["conditions"], &config["host"])?
                        && ["hero", "speaker", "flags"]
                            .iter()
                            .all(|&k| row["conditions"][k] == initial[k])
                        && row["distance"]
                            .as_f64()
                            .is_some_and(|n| (0.0..=r as f64).contains(&n))
                        && squared <= r * r,
                    "Unverified arrival in the loaded region",
                )?;
                self.position = Some(
                    json!({"speaker":b,"player":a,"distance":row["distance"],"region":row["region"]}),
                );
            }
            _ => return Err(io::Error::other("Unknown arrival phase")),
        }
        Ok(())
    }

    pub(super) fn finish(self, restored: bool) -> io::Result<Value> {
        let position = self
            .position
            .ok_or_else(|| io::Error::other("Missing independent arrival position"))?;
        Ok(json!({"position":position,"signals":self.signals,"restored":restored}))
    }
}

#[cfg(test)]
fn ready_pair() -> (Value, Value) {
    let mut row = json!({});
    let hero = json!("fdc04c0a-d791-49e9-b3de-631eae16a240");
    for (key, id) in [("hero", &hero), ("speaker", &json!(VOLO))] {
        row[key] = json!({"actor":id,"GetTemplate":GLOBALS[0].2,
            "IsDead":0,"CanMove":1,"IsInCombat":0,"IsOnStage":1,
            "IsMovementBlocked":0,"IsDialogueBlocked":0,"IsSpeakerReserved":0});
    }
    row["hero"]["IsInForceTurnBasedMode"] = json!(0);
    for (key, id) in RESEARCH {
        row["flags"][key] = json!({"id":id,"name":key,"object":GLOBAL,"value":0});
    }
    (row, hero)
}

#[cfg(test)]
pub(super) fn inspect_first_group(
    set: &scrolls::Set,
    config: &Value,
    host: &Value,
) -> io::Result<()> {
    let (mut initial, _) = ready_pair();
    initial["hero"]["actor"] = config["host"].clone();
    initial["eligible"] = json!(true);
    let mut status = initial.clone();
    status["hero"]["GetHasOsirisDialog"] = json!(0);
    status["speaker"]["GetHasOsirisDialog"] = json!(0);
    let mut sample = json!({"host":host, "phase":"Add", "signals":0, "completed":true,
        "pair":{"position":[1,2,4],"distance":1.0,"region":config["region"],"conditions":status,
                "controlled":1,"near":true,"ready":true}});
    let mut observation = Interaction::default();
    let req = json!({"phase":"Request","selector":1,"request":2});
    observation.scrolls(&req, &initial, config)?;
    assert!(observation.scrolls(&req, &initial, config).is_err());
    observation.scrolls(&sample, &initial, config)?;
    let read =
        |key| json!({"phase":"Inspect","selector":key,"accepted":true,"world":1,"mapping":1});
    assert!(observation.accept(&read(4), set, &initial, config).is_err());
    observation.accept(&read(3), set, &initial, config)?;
    sample["phase"] = json!("Before");
    sample["dialogs"] = interaction::fixture();
    interaction::manual_control(set, config, &initial, &sample)?;
    let mut incomplete = sample.clone();
    incomplete["host"]["inventory"]["items"] = json!([]);
    assert!(
        observation
            .accept(&incomplete, set, &initial, config)
            .is_err()
    );
    observation.accept(&sample, set, &initial, config)?;
    observation.accept(&read(4), set, &initial, config)?;
    sample["phase"] = json!("After");
    sample["pair"]["conditions"]["speaker"]["IsDialogueBlocked"] = json!(1);
    assert!(observation.accept(&sample, set, &initial, config).is_err());
    sample["pair"]["ready"] = json!(false);
    observation.accept(&sample, set, &initial, config)?;
    assert!(observation.accept(&sample, set, &initial, config).is_err());
    let report = observation.finish(&Arrival::default(), set, 1, &initial)?;
    assert_eq!(report["stage"], "After");
    assert_eq!(report["ordinary_pair_observed"], false);
    Ok(())
}

#[test]
fn eligibility_requires_two_distinct_actors_and_verified_global_scope() {
    let (mut row, hero) = ready_pair();
    assert!(speakers(&row, &hero).unwrap());
    row["speaker"]["IsSpeakerReserved"] = json!(1);
    assert!(!speakers(&row, &hero).unwrap());
    row["speaker"]["IsSpeakerReserved"] = json!(0);
    row["flags"][RESEARCH[0].0]["value"] = json!(1);
    assert!(!speakers(&row, &hero).unwrap());
    row["flags"][RESEARCH[0].0]["object"] = hero.clone();
    assert!(speakers(&row, &hero).is_err());
}

#[test]
fn proximity_needs_one_request_one_move_and_a_separate_confirmation() -> io::Result<()> {
    let (mut first, hero) = ready_pair();
    first["generation"] = json!(1);
    first["step"] = json!("GetFlag");
    first["eligible"] = json!(true);
    first["rows"] = json!({"GetDistanceTo":{"ordinal":545}});
    let config = json!({"host":hero,"region":"Basic_Level_A"});
    let fixture: Value = serde_json::from_str(include_str!("../../../fixtures/volo.json"))?;
    let req = json!({"phase":"Request","world":1,"mapping":1,"selector":1,"accepted":true});
    let movement = json!({"phase":"Move","issued":true,"returned":true,"completed":true,"hero":hero,
        "valid":fixture["candidate"],"preflight":first});
    let mut sampled = json!({"phase":"Position","completed":true,"controlled":1,"player":hero,"region":config["region"],
        "position":fixture["host_origin"],"speaker":{"global":VOLO,"GetTemplate":GLOBALS[0].2,
        "GetRegion":config["region"],"IsOnStage":1,"IsPlayer":0,"GetPosition":fixture["candidate"]},
        "conditions":first,"operation":first["rows"]["GetDistanceTo"],"distance":2.8});
    let mut trial = Arrival::default();
    assert!(trial.accept(&sampled, &first, &config).is_err());
    trial.accept(&req, &first, &config)?;
    assert!(trial.accept(&req, &first, &config).is_err());
    trial.accept(&movement, &first, &config)?;
    assert!(trial.accept(&movement, &first, &config).is_err());
    sampled["distance"] = json!(99.);
    assert!(trial.accept(&sampled, &first, &config).is_err());
    assert!(trial.position.is_none());
    sampled["distance"] = json!(2.8);
    trial.accept(&sampled, &first, &config)?;
    assert_eq!(trial.finish(true)?["restored"], true);
    Ok(())
}
