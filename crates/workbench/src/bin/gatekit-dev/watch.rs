//! The developer connection fetches all signalled journals in one request.
use super::{Result, Value, health, io, json};
use gatekit_host::research::inspector::validate_spatial_payload;
#[path = "package.rs"]
mod package;

#[derive(Default)]
pub(super) struct Watches {
    health: Option<Cursor>,
    spatial: Option<Cursor>,
    event: Option<package::Reader>,
    watch: Option<package::Reader>,
}

struct Cursor {
    subscription: Value,
    position: u64,
}

fn decimal(value: &Value) -> Option<u64> {
    let text = value.as_str()?;
    text.parse::<u64>().ok().filter(|v| v.to_string() == text)
}

#[derive(Clone, Copy)]
enum Service {
    Health,
    Spatial,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::Health => "health",
            Self::Spatial => "spatial",
        }
    }

    fn parse(self, update: &Value) -> Result<Cursor> {
        let cursor = &update["cursor"];
        let subscription = &update["subscription"];
        if subscription["world"].as_u64().is_none_or(|id| id == 0)
            || !["session", "id"]
                .into_iter()
                .all(|key| decimal(&subscription[key]).is_some_and(|v| v != 0))
            || !["world", "session", "id"]
                .into_iter()
                .all(|key| cursor[key] == subscription[key])
        {
            return Err("Invalid watch subscription".into());
        }
        match self {
            Self::Health => health::validate(update)?,
            Self::Spatial => validate_spatial_payload(update)?,
        }
        Ok(Cursor {
            subscription: subscription.clone(),
            position: decimal(&cursor["position"]).ok_or("Invalid watch position")?,
        })
    }

    fn notice(self, current: &mut Option<Cursor>, mut result: Value) -> Result<Value> {
        let last = current.as_ref().ok_or("Unexpected watch notice")?;
        let failed = result.get("error").is_some();
        if failed && (!result["error"].is_string() || result["subscription"] != last.subscription) {
            return Err("Mismatched watch failure".into());
        }
        *current = if let Some(update) = result.get("update") {
            let next = self.parse(update)?;
            let event = &update["event"];
            let terminal = match self {
                Self::Health => update["health"].is_null() && update["error"].is_null(),
                Self::Spatial => event == "CenterLost" || event == "WorldEnded",
            };
            let jump = event == "Gap" || (matches!(self, Self::Spatial) && terminal);
            if next.subscription != last.subscription
                || next.position <= last.position
                || (!jump && next.position != last.position + 1)
                || event == "Snapshot"
            {
                return Err("Unexpected watch update".into());
            }
            (!failed && !terminal).then_some(next)
        } else if failed {
            None
        } else {
            return Err("Missing watch update".into());
        };
        result["event"] = json!(self.name());
        Ok(result)
    }
}

impl Watches {
    pub(super) fn command(
        &mut self,
        request: &Value,
        send: impl FnOnce(&Value) -> io::Result<Value>,
    ) -> Result<Value> {
        let (service, slot, start) = match request["op"].as_str() {
            Some("healthWatch") => (Service::Health, &mut self.health, true),
            Some("healthUnwatch") => (Service::Health, &mut self.health, false),
            Some("spatialWatch") => (Service::Spatial, &mut self.spatial, true),
            Some("spatialUnwatch") => (Service::Spatial, &mut self.spatial, false),
            Some("extensionEvent" | "extensionUnevent") => {
                return package::command(&mut self.event, request, send);
            }
            Some("extensionWatch" | "extensionUnwatch") => {
                return package::command(&mut self.watch, request, send);
            }
            _ => return Err("Invalid watch request".into()),
        };
        if start && slot.is_some() {
            return Err(format!("A {} watch is already active", service.name()).into());
        }
        let ack = send(request)?;
        if ack["watching"] != start {
            return Err("Unexpected watch acknowledgement".into());
        }
        *slot = if start {
            let update = &ack["update"];
            let cursor = service.parse(update)?;
            let world = &request["target"]["world"];
            if update["event"] != "Snapshot"
                || cursor.subscription["world"].as_u64()
                    != world.as_u64().or_else(|| decimal(world))
            {
                return Err("Unexpected watch snapshot".into());
            }
            Some(cursor)
        } else {
            None
        };
        Ok(ack)
    }

    pub(super) fn notices(
        &mut self,
        send: impl FnOnce(&Value) -> io::Result<Value>,
    ) -> Result<Vec<Value>> {
        if self.health.is_none()
            && self.spatial.is_none()
            && self.event.is_none()
            && self.watch.is_none()
        {
            return Ok(Vec::new());
        }
        let mut reply = send(&json!({"op":"watchNotice"}))?;
        let rows = reply.as_object_mut().ok_or("Invalid watch notice")?;
        let mut events = Vec::new();
        for (service, slot) in [
            (Service::Health, &mut self.health),
            (Service::Spatial, &mut self.spatial),
        ] {
            if let Some(result) = rows.remove(service.name()) {
                events.push(service.notice(slot, result)?);
            }
        }
        for (name, slot) in [
            ("extensionEvent", &mut self.event),
            ("extensionWatch", &mut self.watch),
        ] {
            if let Some(result) = rows.remove(name) {
                events.push(package::notice(slot, name, result)?);
            }
        }
        Ok(events)
    }

    pub(super) fn stop(&mut self, mut send: impl FnMut(&Value) -> io::Result<Value>) -> Result<()> {
        if self.event.is_some() {
            self.command(&json!({"op":"extensionUnevent"}), &mut send)?;
        }
        if self.watch.is_some() {
            self.command(&json!({"op":"extensionUnwatch"}), &mut send)?;
        }
        if self.health.is_some() {
            self.command(&json!({"op":"healthUnwatch"}), &mut send)?;
        }
        if self.spatial.is_some() {
            self.command(&json!({"op":"spatialUnwatch"}), send)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_command;

    const START: &str = r#"{"op":"spatialWatch","target":{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},"radius":15}"#;

    fn update(event: &str, position: u64) -> Value {
        let subscription =
            json!({"world":1,"session":"18446744073709551615","id":"9007199254740993"});
        let mut cursor = subscription.clone();
        cursor["position"] = json!(position.to_string());
        json!({"subscription":subscription,"cursor":cursor,"event":event,"members":null,
            "entered":null,"left":null,"removed":null,"error":null})
    }

    fn spatial() -> Watches {
        let mut watches = Watches::default();
        let mut initial = update("Snapshot", 5);
        initial["members"] = json!([]);
        let request = parse_command(START.as_bytes()).unwrap();
        watches
            .command(&request, |_| Ok(json!({"watching":true,"update":initial})))
            .unwrap();
        assert!(watches.command(&request, |_| panic!("duplicate")).is_err());
        watches
    }

    #[test]
    fn spatial_commands_reject_ambiguous_targets_and_bad_radii() {
        let request = parse_command(START.as_bytes()).unwrap();
        assert_eq!(request["target"]["instance"], "108086395351860760");
        assert_eq!(request["radius"], 15);
        for line in [
            START.replace(r#""radius":15"#, r#""radius":12,"r\u0061dius":15"#),
            START.replace(":15", ":-0.1"),
            START.replace(":15", ":1e99"),
            START.replace(":15", ":null"),
            START.replace("108086395351860760", "01"),
            START.replace(r#""target""#, r#""target":{},"target""#),
            START.replace(r#""instance""#, r#""instance":"1","inst\u0061nce""#),
            r#"{"op":"spatialWatch","op":"spatialUnwatch"}"#.into(),
            r#"{"op":"spatialUnwatch","radius":5}"#.into(),
            r#"{"op":"call","name":"inapi.spatial.try_next","args":[{"world":1,"id":"1","session":"1","position":"1","position":"2"}]}"#.into(),
            r#"{"op":"call","name":"inapi.spatial.unsubscribe","args":[{"world":1,"id":1,"session":"1"}]}"#.into(),
        ] {
            assert!(parse_command(line.as_bytes()).is_err(), "{line}");
        }
    }

    #[test]
    fn watch_accepts_an_inspected_hero_without_rounding_its_world() {
        let target = START.replace(r#""world":1"#, r#""world":"9007199254740993""#);
        let request = parse_command(target.as_bytes()).unwrap();
        let mut watches = Watches::default();
        let mut initial = update("Snapshot", 5);
        initial["members"] = json!([]);
        for world in [9007199254740992_u64, 9007199254740993] {
            initial["subscription"]["world"] = json!(world);
            initial["cursor"]["world"] = json!(world);
            let result =
                watches.command(&request, |_| Ok(json!({"watching":true,"update":initial})));
            assert_eq!(result.is_ok(), world == 9007199254740993);
        }
    }

    #[test]
    fn spatial_and_hp_share_one_fetch_and_end_independently() {
        let mut watches = spatial();
        let mut hp = update("Snapshot", 5);
        hp["health"] = json!({"current":9,"maximum":12});
        let request = json!({"op":"healthWatch","target":{"world":1}});
        watches
            .command(&request, |_| Ok(json!({"watching":true,"update":hp})))
            .unwrap();
        hp["event"] = json!("Changed");
        hp["health"]["maximum"] = json!(14);
        hp["cursor"]["position"] = json!("6");
        let mut membership = update("Changed", 6);
        membership["entered"] = json!([{"world":1,"uuid":"00000000-0000-0000-0000-000000000000",
            "instance":"18446744073709551615","x":-1,"y":0,"z":10}]);
        membership["removed"] = json!([]);
        membership["left"] = json!([]);
        let events = watches
            .notices(|request| {
                assert_eq!(request, &json!({"op":"watchNotice"}));
                Ok(json!({"health":{"update":hp},"spatial":{"update":membership}}))
            })
            .unwrap();
        assert_eq!(
            events,
            [
                json!({"event":"health","update":hp}),
                json!({"event":"spatial","update":membership}),
            ]
        );
        let done = update("WorldEnded", 8);
        let events = watches
            .notices(|_| Ok(json!({"spatial":{"update":done}})))
            .unwrap();
        assert_eq!(events, [json!({"event":"spatial","update":done})]);
        assert!(watches.spatial.is_none() && watches.health.is_some());
        watches
            .stop(|request| {
                assert_eq!(request["op"], "healthUnwatch");
                Ok(json!({"watching":false}))
            })
            .unwrap();
        assert!(
            watches
                .notices(|_| panic!("late notification"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn spatial_rejects_unowned_or_malformed_updates_and_resumes_after_gaps() {
        let mut watches = spatial();
        let mut wrong = update("CenterLost", 6);
        wrong["cursor"]["id"] = json!("9007199254740992");
        let mut empty = update("Changed", 6);
        for field in ["entered", "left", "removed"] {
            empty[field] = json!([]);
        }
        let mut rows = empty.clone();
        rows["entered"] = json!([{"world":1,"uuid":"00000000-0000-0000-0000-000000000000",
            "instance":18446744073709551615u64,"x":-1,"y":0,"z":10}]);
        for invalid in [
            wrong,
            empty,
            rows,
            update("Gap", 6),
            update("CenterLost", 5),
        ] {
            assert!(
                watches
                    .notices(|_| Ok(json!({"spatial":{"update":invalid}})))
                    .is_err()
            );
        }
        let mut unknown = update("Gap", 12);
        unknown["error"] = json!("Unavailable");
        let mut recovery = update("Gap", 13);
        recovery["members"] = json!([]);
        for row in [unknown, recovery, update("CenterLost", 14)] {
            let events = watches
                .notices(|_| Ok(json!({"spatial":{"update":row}})))
                .unwrap();
            assert_eq!(events, [json!({"event":"spatial","update":row})]);
        }
        assert!(
            watches
                .notices(|_| panic!("late notification"))
                .unwrap()
                .is_empty()
        );
    }
}
