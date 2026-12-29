//! Health payload validation for the shared developer watch connection.
use super::{Result, Value};

pub(super) fn validate(update: &Value) -> Result<()> {
    let health = update.get("health").ok_or("Missing health payload")?;
    let error = update.get("error").ok_or("Missing health status")?;
    let pair = ["current", "maximum"].into_iter().all(|key| {
        health[key]
            .as_i64()
            .is_some_and(|n| i32::try_from(n).is_ok())
    }) && error.is_null();
    let ended = health.is_null() && error.is_null();
    let unknown = health.is_null() && error.as_str().is_some_and(|e| !e.is_empty());
    let valid = match update["event"].as_str() {
        Some("Snapshot" | "Changed") => pair,
        Some("Ended") => ended,
        Some("Gap") => pair || ended || unknown,
        _ => false,
    };
    if !valid {
        return Err("Invalid health update".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_command, watch::Watches};
    use serde_json::json;

    const START: &str = r#"{"op":"healthWatch","target":{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}}"#;

    #[test]
    fn inapi_health_commands_preserve_instance_and_reject_ambiguous_values() {
        let request = parse_command(START.as_bytes()).unwrap();
        assert_eq!(request["target"]["instance"], "108086395351860760");
        for line in [
            START.replace(r#""world":1"#, r#""world":1,"world":2"#),
            START.replace(r#""108086395351860760""#, "108086395351860760"),
            START.replace("108086395351860760", "01"),
            START.replace("108086395351860760", "18446744073709551616"),
            START.replace(r#""instance""#, r#""instance":"1","inst\u0061nce""#),
            START.replace(r#""target""#, r#""target":{},"target""#),
            r#"{"op":"healthUnwatch","target":{}}"#.into(),
            r#"{"op":"healthWatch","op":"healthUnwatch"}"#.into(),
            r#"{"op":"call","name":"inapi.health.try_next","args":[{"world":1,"id":"1","session":"1","position":"1","position":"2"}]}"#.into(),
            r#"{"op":"call","name":"inapi.health.unsubscribe","args":[{"world":1,"id":1,"session":"1"}]}"#.into(),
        ] {
            assert!(parse_command(line.as_bytes()).is_err(), "{line}");
        }
    }

    fn update(event: &str, position: u64) -> Value {
        let subscription =
            json!({"world":1,"session":"18446744073709551615","id":"9007199254740993"});
        let mut cursor = subscription.clone();
        cursor["position"] = json!(position.to_string());
        json!({"subscription":subscription,"cursor":cursor,"event":event,
            "health":{"current":8,"maximum":15},"error":null})
    }

    fn started() -> Watches {
        let mut watch = Watches::default();
        let request = parse_command(START.as_bytes()).unwrap();
        let ack = json!({"watching":true,"update":update("Snapshot", 2)});
        watch.command(&request, |_| Ok(ack)).unwrap();
        assert!(
            watch
                .command(&request, |_| panic!("duplicate subscription"))
                .is_err()
        );
        watch
    }

    #[test]
    fn inapi_health_delivers_one_update_per_notice_and_detaches_on_end() {
        let mut watch = started();
        assert!(watch.notices(|_| Ok(json!({}))).unwrap().is_empty());
        let mut wrong = update("Changed", 3);
        wrong["subscription"]["id"] = json!("2");
        wrong["cursor"]["id"] = json!("2");
        let mut incomplete = update("Changed", 3);
        incomplete["health"] = Value::Null;
        for row in [
            wrong,
            incomplete,
            update("Changed", 2),
            update("Changed", 4),
            update("Snapshot", 3),
        ] {
            assert!(
                watch
                    .notices(|_| Ok(json!({"health":{"update":row}})))
                    .is_err()
            );
        }
        let mut missing = update("Gap", 4);
        missing["health"] = Value::Null;
        missing["error"] = json!("Unavailable");
        let mut ended = update("Ended", 99);
        ended["health"] = Value::Null;
        for row in [update("Changed", 3), missing, update("Gap", 98), ended] {
            let event = watch
                .notices(|line| {
                    assert_eq!(line, &json!({"op":"watchNotice"}));
                    Ok(json!({"health":{"update":row}}))
                })
                .unwrap();
            assert_eq!(event, [json!({"event":"health","update":row})]);
        }
        assert!(watch.notices(|_| panic!("late wake")).unwrap().is_empty());
    }

    #[test]
    fn inapi_health_discards_late_wakes_after_cancellation_and_world_loss() {
        let mut watch = started();
        let stop = parse_command(br#"{"op":"healthUnwatch"}"#).unwrap();
        for _ in 0..2 {
            watch
                .command(&stop, |_| Ok(json!({"watching":false})))
                .unwrap();
            assert!(
                watch
                    .notices(|_| panic!("after cancellation"))
                    .unwrap()
                    .is_empty()
            );
        }
        let mut watch = started();
        let mut error =
            json!({"subscription":update("Snapshot", 2)["subscription"],"error":"Stale"});
        let event = watch.notices(|_| Ok(json!({"health":error}))).unwrap();
        error["event"] = json!("health");
        assert_eq!(event, [error]);
        assert!(
            watch
                .notices(|_| panic!("stale reader"))
                .unwrap()
                .is_empty()
        );
    }
}
