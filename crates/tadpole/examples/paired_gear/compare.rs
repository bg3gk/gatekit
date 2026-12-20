//! Compare occupied rows within one verified client lifetime. A gap in the
//! equipment table ends a publication, not necessarily an allocation.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn hex<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    let value = text(row, key)?;
    check(
        value.len() <= 16 && value.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid address or handle",
    )?;
    Ok(value)
}

fn handle(row: &Value) -> Result<&str> {
    let h = hex(row, "handle")?;
    check(
        h.len() == 16 && row["salt"] == (u64::from_str_radix(h, 16)? >> 32) & 0x3fffff,
        "Inconsistent entity salt",
    )?;
    Ok(h)
}

fn array<'a>(row: &'a Value, key: &str, count: usize) -> Result<&'a [Value]> {
    row[key]
        .as_array()
        .filter(|a| a.len() == count)
        .map(Vec::as_slice)
        .ok_or_else(|| error(format!("Unexpected {key} count")))
}

fn endpoint(link: &Value, model: &Value, key: &str) -> Result<Value> {
    let rig = &model["skeleton"];
    let side = &link[key];
    let count = rig["count"].as_u64().ok_or("Missing bone count")?;
    check(
        hex(side, "rig")? == hex(rig, "object")?
            && matches!(side["kind"].as_u64(), Some(1 | 2))
            && side["bone"].as_u64().is_some_and(|i| i < count)
            && side["bone_id"].is_u64()
            && side["name_id"].is_u64(),
        "Attachment outside owning rig",
    )?;
    Ok(
        json!({"kind":side["kind"],"bone":side["bone"],"id":side["bone_id"],
        "name":side["bone_name"],"socket":side["socket"]["index"],"endpoint_id":side["name_id"]}),
    )
}

/// Index both independently. The same part can gain a different visual,
/// and a different part can reappear at the original visual address.
#[derive(Default)]
struct History {
    handles: BTreeMap<String, Value>,
    visuals: BTreeMap<String, Value>,
    reassignments: usize,
}

impl History {
    fn part(&mut self, mut record: Value, number: usize) -> Result<Value> {
        let id = text(&record, "part")?.to_owned();
        let visual = text(&record, "visual")?.to_owned();
        record["step"] = json!(number);
        let part = self.handles.insert(id, record.clone());
        let address = self.visuals.insert(visual, record.clone());
        let mut links = Vec::new();
        for old in [part.as_ref(), address.as_ref()].into_iter().flatten() {
            check(
                old["step"] != number,
                "Duplicate part or visual in one observation",
            )?;
            let same_part = record["part"] == old["part"];
            let same_visual = record["visual"] == old["visual"];
            let changed: Vec<_> = record
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, value)| key.as_str() != "step" && old[*key] != **value)
                .map(|(k, _)| k)
                .collect();
            let reassigned = same_visual && !same_part;
            self.reassignments += usize::from(reassigned);
            links.push(
                json!({"step":old["step"],"same_part":same_part,"same_visual":same_visual,
                "visual_reassigned":reassigned,"changed":changed}),
            );
            if part == address {
                break;
            }
        }
        record["previous"] = json!(links);
        Ok(record)
    }

    fn actor(&mut self, row: &Value, number: usize) -> Result<Value> {
        let actor = handle(&row["actor"])?;
        let item = handle(&row["dagger"])?;
        let view = &row["view"];
        let parent = &view["model"];
        let mut out = json!({"actor":actor,"item":item,"actor_visual":hex(parent,"visual")?,
            "actor_rig":parent["skeleton"]["object"],"actor_slot":parent["skeleton"]["slot"],
            "weapon_set":view["weapon_set"],"unsheath":view["unsheath"]});
        let mut states = vec![];
        for (i, s) in array(view, "slots", 4)?.iter().enumerate() {
            let key = i + 3;
            check(s["key"] == key, "Missing or reordered equipment slot")?;
            let eq = &s["equipment"];
            let visibility = &s["visibility"];
            for table in [eq, visibility] {
                if !table.is_null() {
                    check(
                        table["matches_dagger"] == (hex(table, "item")? == item),
                        "Wrong slot owner",
                    )?;
                }
            }
            let state = text(s, "dagger")?;
            let matches = eq["matches_dagger"] == true;
            let count = if matches {
                eq["count"].as_u64().ok_or("Missing part count")?
            } else {
                0
            };
            check(
                count <= 64 && state == ecs::slot_state(eq, visibility),
                "Inconsistent slot publication",
            )?;
            let mut parts = Vec::new();
            if !eq.is_null() {
                for part in array(eq, "parts", count as usize)? {
                    let model = &part["model"];
                    let rig = &model["skeleton"];
                    let link = &part["attachment"];
                    let data = json!({"actor":actor,"item":item,"slot":key,
                        "part":handle(&part["entity"])?,"visual":hex(model,"visual")?,
                        "scene":hex(model,"scene")?,"resource":hex(model,"resource")?,
                        "rig":hex(rig,"object")?,"rig_slot":hex(rig,"slot")?,
                        "bones":hex(rig,"bones")?,"bone_count":rig["count"],"rig_id":rig["id"],
                        "parent":out["actor_visual"],"parent_rig":out["actor_rig"],"parent_slot":out["actor_slot"],
                        "source":endpoint(link,model,"source")?,"target":endpoint(link,parent,"target")?,
                        "flags":link["flags"],"offset":link["offset"]});
                    parts.push(self.part(data, number)?);
                }
            }
            if state != "not_observed" {
                states.push(json!({"slot":key,"state":state,"loaded":eq["loaded"],
                    "drawn":visibility["drawn"],"request":eq["request"],"parts":parts}));
            }
        }
        out["slots"] = json!(states);
        Ok(out)
    }
}

type Document = (Value, String);

pub(super) fn summarize(
    equipped: &Document,
    restored: Option<&Document>,
    observations: impl ExactSizeIterator<Item = Result<Document>>,
) -> Result<Value> {
    let count = observations.len();
    check((2..=64).contains(&count), "Expected 2 to 64 observations")?;
    let (report, digest) = equipped;
    let pair = Pair::from(report)?;
    let armed = &report["armed"];
    check(
        !pair.restored
            && armed["pid"].as_u64().is_some_and(|p| p > 0)
            && armed["born"].as_u64().is_some_and(|t| t > 0)
            && !text(armed, "profile")?.is_empty(),
        "Expected the original armed pair",
    )?;
    for (key, len) in [("session", 32), ("package", 64), ("osiris", 64)] {
        let field = text(armed, key)?;
        check(
            field.len() == len && field.bytes().all(|c| c.is_ascii_hexdigit()),
            "Missing launch or package identity",
        )?;
    }
    verify_image(armed)?;
    let roots = Roots::image(text(armed, "image")?)?;
    if let Some((other, _)) = restored {
        let after = Pair::from(other)?;
        check(
            after.restored
                && pair.ids == after.ids
                && other["armed"] == *armed
                && other["temporary_actor"]["daggers"] == report["temporary_actor"]["daggers"]
                && other["temporary_actor"]["template"] == report["temporary_actor"]["template"],
            "Restoration belongs to another pair or process",
        )?;
    }
    let mut history = History::default();
    let mut hashes = BTreeSet::new();
    let mut previous_anchor = Value::Null;
    let mut registration = Value::Null;
    let mut steps = Vec::new();
    for (i, input) in observations.enumerate() {
        let number = i + 1;
        let (obs, sha) = input?;
        check(hashes.insert(sha.clone()), "Repeated observation file")?;
        let end = restored.filter(|_| number == count);
        let mapping = if end.is_some() { 2 } else { 1 };
        let expected = end.map_or(digest, |(_, hash)| hash);
        check(
            obs["replay_sha256"] == *expected
                && obs["armed"] == *armed
                && obs["mapping"] == mapping
                && obs["samples"] == 2
                && obs["atomic"] == false,
            "Observation outside the supplied replay",
        )?;
        let client = &obs["client"];
        let anchor = array(client, "anchor", 6)?;
        check(
            anchor.iter().all(|a| {
                a.as_str()
                    .is_some_and(|s| u64::from_str_radix(s, 16).is_ok_and(|p| p >= 0x10000))
            }),
            "Incomplete world anchor",
        )?;
        if i == 0 {
            previous_anchor = client["anchor"].clone();
            for (index, ty) in array(client, "types", 6)?.iter().enumerate() {
                check(
                    ty["name"] == ecs::NAMES[index]
                        && ty["rva"] == roots.components[index]
                        && ty["id"].is_u64()
                        && ty["size"].is_u64()
                        && ty["stride"].is_u64(),
                    "Unrecognized component registration",
                )?;
            }
            registration = client["types"].clone();
        }
        check(registration == client["types"], "Registration changed")?;
        if end.is_some() {
            history.handles.clear();
            history.visuals.clear();
        } else {
            check(
                client["anchor"] == previous_anchor,
                "Changed world during equipment comparison",
            )?;
        }
        let mut subjects = Vec::new();
        let mut handles = BTreeSet::new();
        for (role, row) in array(client, "subjects", 2)?.iter().enumerate() {
            check(
                row["actor_uuid"] == pair.labels[role * 2]
                    && row["dagger_uuid"] == pair.labels[role * 2 + 1],
                "Observation UUIDs differ from the pair",
            )?;
            if end.is_some() && role == 1 {
                check(
                    row["absent"] == true
                        && row["actor"].is_null()
                        && row["dagger"].is_null()
                        && row["view"].is_null(),
                    "Temporary UUIDs still present after reload",
                )?;
                subjects.push(json!({"absent":true}));
            } else {
                check(
                    row["absent"].is_null()
                        && handles.insert(handle(&row["actor"])?)
                        && handles.insert(handle(&row["dagger"])?),
                    "Missing or aliased actor or item",
                )?;
                subjects.push(history.actor(row, number)?);
            }
        }
        steps.push(json!({"step":number,"mapping":mapping,"sha256":sha,"subjects":subjects}));
    }
    Ok(
        json!({"armed":armed,"equipped_sha256":digest,"restored_sha256":restored.map(|v|&v.1),
        "actors":[pair.labels[0],pair.labels[2]],"daggers":[pair.labels[1],pair.labels[3]],
        "visual_reassignments":history.reassignments,"steps":steps}),
    )
}

pub(super) fn run(files: &[PathBuf], restored: Option<&Path>) -> Result<Value> {
    let (report, inputs) = files.split_first().ok_or("Missing equipped report")?;
    summarize(
        &document(report)?,
        restored.map(document).transpose()?.as_ref(),
        inputs.iter().map(|p| document(p)),
    )
}
