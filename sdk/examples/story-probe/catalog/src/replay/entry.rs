//! Independently join a guide request to the selected story generation.
//! Server events may arrive inside the command before the return value.
use super::*;

#[derive(Default)]
pub(super) struct Entry {
    before: Option<Value>,
    requested: bool,
    returned: bool,
    entered: bool,
    dialog: Option<i64>,
    started: bool,
    ended: bool,
    actors: std::collections::BTreeSet<String>,
    positions: Vec<Value>,
    restored: bool,
}

fn fixture() -> io::Result<Value> {
    Ok(serde_json::from_str(include_str!(
        "../../../fixtures/nautiloid.json"
    ))?)
}

impl Entry {
    pub(super) fn sample(&mut self, row: &Value, image: &str) -> io::Result<()> {
        let config = fixture()?;
        let (vtable, method) = match image {
            "bg3_dx11.exe" => ("5774ce0", "2ab0740"),
            "bg3.exe" => ("5789928", "2ab0650"),
            _ => return Err(io::Error::other("Unexpected renderer image")),
        };
        require(
            row["eligible"] == true
                && row["IsSpeakerReserved"] == 0
                && row["row"]["vtable_rva"] == vtable
                && row["row"]["method_rva"] == method
                && coordinates(&row["host"]["GetPosition"])? == coordinates(&config["origin"])?,
            "Wrong guide entry method, actor position or speaker status",
        )?;
        if let Some(before) = &self.before {
            require(
                !self.restored
                    && self.returned
                    && row["ready"] == false
                    && row["restored"] == true
                    && row["world"] == 2
                    && before["mapping"]
                        .as_u64()
                        .zip(row["mapping"].as_u64())
                        .is_some_and(|(first, after)| first < after),
                "Missing or repeated quickload restoration",
            )?;
            self.restored = true;
        } else {
            require(
                row["ready"] == true && row["world"] == 1 && row["restored"].is_null(),
                "Guide experiment is not ready in the first host world",
            )?;
            let mut baseline = row.clone();
            baseline.as_object_mut().unwrap().remove("ready");
            self.before = Some(baseline);
        }
        Ok(())
    }

    pub(super) fn accept(&mut self, row: &Value) -> io::Result<()> {
        let config = fixture()?;
        let before = self
            .before
            .as_ref()
            .ok_or_else(|| io::Error::other("Missing guide preflight"))?;
        require(
            !self.restored
                && row["mapping"] == before["mapping"]
                && row["world"] == before["world"]
                && row["error"].is_null(),
            "Expired or failed guide experiment",
        )?;
        let phase = row["phase"].as_str();
        if phase == Some("Request") {
            require(
                !self.requested && row["accepted"] == true && row["selector"] == 1,
                "Entry must be explicitly accepted once",
            )?;
            self.requested = true;
            return Ok(());
        }
        require(self.requested, "Entry without explicit request")?;
        match phase {
            Some("Entry") => {
                require(
                    !self.returned
                        && row["step"] == "TeleportToPosition"
                        && row["completed"] == true
                        && row["returned"] == true
                        && &row["before"] == before,
                    "Unexpected guide entry or changed baseline",
                )?;
                self.returned = true;
            }
            Some("Signal") => {
                let e = &row["signal"];
                require(
                    row["event_result"] == 0 && e["error"].is_null(),
                    "Declined or invalid guide event",
                )?;
                if e["event"] == "EnteredTrigger" {
                    require(
                        !self.entered
                            && e["actor"] == config["host"]
                            && e["trigger"] == crate::staging::GUIDE_ENTRY,
                        "Wrong or repeated trigger event",
                    )?;
                    self.entered = true;
                    return Ok(());
                }
                let instance = e["instance"]
                    .as_i64()
                    .filter(|n| i32::try_from(*n).is_ok())
                    .ok_or_else(|| io::Error::other("No dialog instance"))?;
                require(
                    e["dialog"] == config["meeting"]
                        && !self.ended
                        && self.dialog.is_none_or(|old| instance == old),
                    "Unexpected guide dialog or instance",
                )?;
                self.dialog = Some(instance);
                match e["event"].as_str() {
                    Some("DialogStarted") if !self.started => self.started = true,
                    Some("DialogEnded") if self.started => self.ended = true,
                    Some("DialogActorJoined") => {
                        let actor = e["actor"]
                            .as_str()
                            .filter(|v| valid_guid(v))
                            .ok_or_else(|| io::Error::other("Invalid dialog actor"))?;
                        require(
                            e["speaker"].as_i64().is_some() && self.actors.insert(actor.into()),
                            "Repeated guide dialog actor",
                        )?;
                    }
                    _ => return Err(io::Error::other("Unexpected dialog event order")),
                }
            }
            Some("Position") => {
                actor(&row["host"], &config)?;
                require(
                    self.returned
                        && row["completed"] == true
                        && matches!(row["IsInTrigger"].as_u64(), Some(0 | 1))
                        && matches!(row["IsSpeakerReserved"].as_u64(), Some(0 | 1))
                        && self.positions.len() < 16,
                    "Invalid post-entry observation",
                )?;
                self.positions.push(row.clone());
            }
            _ => return Err(io::Error::other("Unexpected guide experiment step")),
        }
        Ok(())
    }

    pub(super) fn finish(&self, ready: bool) -> io::Result<Value> {
        if ready {
            require(
                self.before.is_some() && !self.requested && !self.restored,
                "Expected a preflight before any request",
            )?;
            return Ok(json!({"ready":true}));
        }
        let config = fixture()?;
        let origin = coordinates(&config["origin"])?;
        let moved = self.positions.iter().any(|p| {
            p["IsInTrigger"] == 1
                && coordinates(&p["host"]["GetPosition"]).is_ok_and(|v| v != origin)
        });
        require(
            self.entered && self.returned && self.started && self.restored && moved,
            "Need trigger, confirmed entry, position, dialog start and quickload verification",
        )?;
        Ok(
            json!({"entered":self.entered,"started":self.started,"ended":self.ended,"instance":self.dialog,
        "actors":self.actors,"host_joined":config["host"].as_str().is_some_and(|host|self.actors.contains(host)),
        "positions":self.positions,"restored":self.restored}),
        )
    }
}

#[test]
fn nested_dialog_events_cannot_replace_the_entry_or_restoration_check() {
    let c = fixture().unwrap();
    let mut e = Entry::default();
    let mut pre = json!({"ready":true,"eligible":true,"world":1,"mapping":2,
    "IsSpeakerReserved":0,"row":{"vtable_rva":"5774ce0","method_rva":"2ab0740"},
    "host":{"GetPosition":c["origin"]}});
    assert!(e.sample(&pre, "bg3.exe").is_err());
    e.sample(&pre, "bg3_dx11.exe").unwrap();
    e.finish(true).unwrap();
    let request = json!({"phase":"Request","world":1,"mapping":2,"selector":1,"accepted":true});
    let trigger = json!({"phase":"Signal","world":1,"mapping":2,"event_result":0,"signal":{
        "event":"EnteredTrigger","actor":c["host"],"trigger":crate::staging::GUIDE_ENTRY}});
    assert!(e.accept(&trigger).is_err());
    e.accept(&request).unwrap();
    assert!(e.accept(&request).is_err());
    e.accept(&trigger).unwrap();
    let entry = json!({"phase":"Entry","world":1,"mapping":2,"step":"TeleportToPosition",
    "completed":true,"returned":true,"before":e.before});
    e.accept(&entry).unwrap();
    assert!(e.accept(&entry).is_err());
    e.accept(
        &json!({"phase":"Signal","world":1,"mapping":2,"event_result":0,"signal":{
        "event":"DialogStarted","dialog":c["meeting"],"instance":5}}),
    )
    .unwrap();
    assert!(
        e.accept(
            &json!({"phase":"Signal","world":1,"mapping":2,"event_result":0,"signal":{
        "event":"DialogEnded","dialog":c["meeting"],"instance":7}})
        )
        .is_err()
    );
    e.accept(
        &json!({"phase":"Position","world":1,"mapping":2,"completed":true,
        "IsSpeakerReserved":1,"IsInTrigger":1,"host":{
        "GetHostCharacter":c["host"], "GetPosition":c["anchor"], "GetRegion":c["region"],
        "GetUserCount":1, "IsPlayer":1}}),
    )
    .unwrap();
    assert!(e.finish(false).is_err());
    pre["world"] = json!(2);
    pre["ready"] = json!(false);
    pre["restored"] = json!(true);
    assert!(e.sample(&pre, "bg3_dx11.exe").is_err());
    pre["mapping"] = json!(4);
    e.sample(&pre, "bg3_dx11.exe").unwrap();
    assert!(e.accept(&request).is_err());
    let result = e.finish(false).unwrap();
    assert_eq!(result["restored"], true);
    assert_eq!(result["host_joined"], false);
    assert_eq!(result["ended"], false);
}
