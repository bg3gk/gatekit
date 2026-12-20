//! Join the command result, two independently delivered events and the
//! post-quickload absence check without assuming synchronous event order.
use super::*;
use crate::{
    spawn::{FINISHED, TEMPLATE},
    staging::RADIUS,
};

#[derive(Default)]
pub(super) struct Temporary {
    point: Option<[f32; 3]>,
    instance: Option<String>,
    entered: bool,
    marked: bool,
    created: bool,
    verified: bool,
    restored: bool,
}
impl Temporary {
    pub(super) fn confirmed(&self) -> io::Result<(&str, [f32; 3])> {
        match (self.instance.as_deref(), self.point) {
            (Some(id), Some(point)) if self.verified => Ok((id, point)),
            _ => Err(io::Error::other("No confirmed temporary character")),
        }
    }
    pub(super) fn sample(&mut self, generation: u64, host: &Value) -> io::Result<()> {
        let action = &host["actor"];
        if generation == 1 {
            require(
                self.point.is_none()
                    && action["completed"] == true
                    && action["step"] == "Ready"
                    && action["template"] == TEMPLATE
                    && action["point"] == host["staging"]["valid"],
                "Missing or repeated actor activation",
            )?;
            self.point = Some(coordinates(&action["point"])?);
        } else if generation == 2 {
            require(
                self.verified
                    && !self.restored
                    && action["completed"] == true
                    && action["step"] == "Restored"
                    && action["IsControlled"] == 1
                    && action["Exists"] == 0
                    && action["instance"].as_str() == self.instance.as_deref(),
                "Unconfirmed actor removal after quickload",
            )?;
            self.restored = true;
        } else {
            require(action.is_null(), "Actor request after restoration")?;
        }
        Ok(())
    }
    pub(super) fn accept(&mut self, row: &Value, config: &Value) -> io::Result<()> {
        let target = self
            .point
            .ok_or_else(|| io::Error::other("Actor experiment not armed"))?;
        let id = row["instance"]
            .as_str()
            .ok_or_else(|| io::Error::other("Missing actor UUID"))?;
        require(
            !self.verified
                && valid_guid(id)
                && id != TEMPLATE
                && config["host"] != id
                && self.instance.as_deref().is_none_or(|other| id == other),
            "Duplicate experiment or changed actor UUID",
        )?;
        if let Some(event) = row["event"].as_str() {
            require(
                row["phase"].is_null() && row["step"].is_null(),
                "Ambiguous actor event",
            )?;
            match event {
                "EnteredLevel" if !self.entered && row["value"] == TEMPLATE => self.entered = true,
                "EntityEvent" if !self.marked && row["value"] == FINISHED => self.marked = true,
                _ => return Err(io::Error::other("Mismatched or repeated actor event")),
            }
        } else {
            actor(&row["host"], config)?;
            require(
                row["host"]["IsControlled"] == 1
                    && row["template"] == TEMPLATE
                    && coordinates(&row["point"])? == target
                    && row["completed"] == true,
                "Unconfirmed actor control or location",
            )?;
            match row["phase"].as_str() {
                Some("Creating") if !self.created && row["step"] == "CreateAt" => {
                    self.created = true
                }
                Some("Verifying") if self.created && self.entered && self.marked => {
                    placement(row, config, target)?;
                    self.verified = true;
                }
                _ => return Err(io::Error::other("Missing, failed or repeated actor step")),
            }
        }
        self.instance = Some(id.into());
        Ok(())
    }
    pub(super) fn finish(&self) -> io::Result<Value> {
        require(
            self.verified && self.restored,
            "Need both actor verification and an independent reload check",
        )?;
        Ok(json!({"instance":self.instance,"template":TEMPLATE,"restored":true}))
    }
}

pub(super) fn placement(row: &Value, config: &Value, target: [f32; 3]) -> io::Result<()> {
    let p = coordinates(&row["GetPosition"])?;
    require(
        row["step"] == "GetPosition"
            && row["Exists"] == 1
            && row["IsCharacter"] == 1
            && row["IsOnStage"] == 1
            && row["GetRegion"] == config["region"]
            && row["GetTemplate"] == TEMPLATE
            && (p[0] - target[0]).hypot(p[2] - target[2]) <= RADIUS
            && (p[1] - target[1]).abs() <= RADIUS,
        "Actor identity, region or placement mismatch",
    )
}

#[test]
fn nested_actor_events_must_match_the_result_and_reload_must_prove_absence() {
    let c: Value = serde_json::from_str(FIXTURE).unwrap();
    let mut t = Temporary::default();
    let id = "aaaabbbb-bbbb-1111-2222-444455556666";
    let point = json!([2, 3, 4]);
    t.sample(1,&json!({"actor":{"completed":true,"step":"Ready","template":TEMPLATE,"point":point},"staging":{"valid":point}})).unwrap();
    let entered = json!({"event":"EnteredLevel","value":TEMPLATE,"instance":id});
    t.accept(&entered, &c).unwrap();
    assert!(t.accept(&entered, &c).is_err());
    let mut action = json!({"host":{"GetHostCharacter":c["host"],"GetUserCount":1,"GetRegion":c["region"],"IsPlayer":1,"GetPosition":[0,3,6],"IsControlled":1},
        "template":TEMPLATE,"point":point,"completed":true,"phase":"Creating","step":"CreateAt","instance":id});
    t.accept(&action, &c).unwrap();
    assert!(t.accept(&action, &c).is_err());
    action["phase"] = json!("Verifying");
    action["step"] = json!("GetPosition");
    action["Exists"] = json!(1);
    action["IsCharacter"] = json!(1);
    action["IsOnStage"] = json!(1);
    action["GetTemplate"] = json!(TEMPLATE);
    action["GetRegion"] = c["region"].clone();
    action["GetPosition"] = point;
    assert!(t.accept(&action, &c).is_err());
    let mut event = json!({"event":"EntityEvent","value":FINISHED,"instance":c["host"]});
    assert!(t.accept(&event, &c).is_err());
    event["instance"] = json!(id);
    t.accept(&event, &c).unwrap();
    t.accept(&action, &c).unwrap();
    assert!(t.finish().is_err());
    let mut next = json!({"actor":{"instance":id,"completed":true,"step":"Restored","IsControlled":1,"Exists":1}});
    assert!(t.sample(2, &next).is_err());
    next["actor"]["Exists"] = json!(0);
    t.sample(2, &next).unwrap();
    assert!(t.finish().is_ok());
}
