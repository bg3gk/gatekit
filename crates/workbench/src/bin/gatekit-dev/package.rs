//! Validate a stream before advancing it. Positions can skip unrelated keys
//! or states on the same side of a predicate, but cannot repeat.
use super::{Result, Value, decimal, io, json};

pub(super) struct Reader {
    subscription: Value,
    position: Option<u64>,
    matched: Option<bool>,
}

fn present(id: &Value) -> bool {
    decimal(id).is_some_and(|value| value != 0)
}

fn number(value: &Value) -> Result<i128> {
    if let Some(n) = value.as_i64() {
        return Ok(n.into());
    }
    if let Some(text) = value.as_str()
        && let Ok(n) = text.parse::<i128>()
        && n.to_string() == text
        && (i128::from(i64::MIN)..=i128::from(u64::MAX)).contains(&n)
    {
        return Ok(n);
    }
    Err("Invalid package scalar".into())
}

pub(super) fn command(
    slot: &mut Option<Reader>,
    request: &Value,
    send: impl FnOnce(&Value) -> io::Result<Value>,
) -> Result<Value> {
    let watch = request["op"] == "extensionWatch";
    let start = watch || request["op"] == "extensionEvent";
    if start && slot.is_some() {
        return Err("Stop the current package stream first".into());
    }
    let ack = send(request)?;
    if ack["watching"] != start {
        return Err("Unexpected package subscription acknowledgement".into());
    }
    if !start {
        *slot = None;
        return Ok(ack);
    }
    let args = &request["args"];
    let subscription = &ack["subscription"];
    let owner = args[0]
        .as_str()
        .and_then(|name| name.rsplit_once('/'))
        .ok_or("Missing package owner")?
        .0;
    if subscription["name"] != args[0]
        || subscription["owner"] != owner
        || subscription["generation"]
            .as_u64()
            .is_none_or(|n| n == 0 || n > u64::from(u32::MAX))
        || subscription["token"] != args[1]
        || !present(&args[1])
        || subscription["world"] != args[2]
        || !present(&args[2])
        || subscription["target"] != args[3]
        || ack["queued"] != true
        || watch && (subscription["field"] != args[4] || subscription["minimum"] != args[5])
    {
        return Err("Mismatched package subscription".into());
    }
    *slot = Some(Reader {
        subscription: subscription.clone(),
        position: None,
        matched: None,
    });
    Ok(ack)
}

pub(super) fn notice(slot: &mut Option<Reader>, name: &str, mut result: Value) -> Result<Value> {
    let reader = slot.as_mut().ok_or("Unexpected package notification")?;
    let row = &result["update"];
    if row["subscription"] != reader.subscription {
        return Err("Mismatched package notification".into());
    }
    let event = row["event"].as_str().ok_or("Missing package event")?;
    let position = decimal(&row["position"]);
    if matches!(event, "Gap" | "Ended") {
        if row["reason"].as_str().is_none_or(str::is_empty)
            || position < reader.position
            || (event == "Gap" && (position.is_none() || row["reason"] != "gap"))
        {
            return Err("Invalid package termination".into());
        }
        *slot = None;
    } else {
        let position = position.ok_or("Invalid package position")?;
        if reader.position.is_some_and(|last| position <= last)
            || (!matches!(event, "Snapshot" | "Ready") && !present(&row["call_id"]))
        {
            return Err("Unexpected package position or call".into());
        }
        if name == "extensionEvent" {
            match event {
                "Ready"
                    if reader.position.is_none()
                        && row["call_id"].is_null()
                        && row["fact"].is_null() => {}
                "Fact" if reader.position.is_some() && row["fact"].is_object() => {}
                _ => return Err("Expected a package cursor or fact".into()),
            }
        } else {
            let field = reader.subscription["field"]
                .as_str()
                .ok_or("Missing package field")?;
            let matched = number(&row["state"][field])? >= number(&reader.subscription["minimum"])?;
            let valid = match event {
                "Snapshot" => reader.position.is_none() && row["call_id"].is_null(),
                "Entered" => matched && reader.matched == Some(false),
                "Left" => !matched && reader.matched == Some(true),
                _ => false,
            };
            if !valid || row["matched"] != matched {
                return Err("Unexpected package transition".into());
            }
            reader.matched = Some(matched);
        }
        reader.position = Some(position);
    }
    result["event"] = json!(name);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::super::Watches;
    use super::*;
    use crate::parse_command;

    fn begin(readers: &mut Watches, watch: bool) -> Value {
        let op = if watch {
            "extensionWatch"
        } else {
            "extensionEvent"
        };
        let mut args =
            json!(["sample/store/sale","18446744073709551615","9",{"bin":"9007199254740993"}]);
        let mut subscription = json!({
            "owner":"sample/store","name":args[0],"generation":3,
            "token":args[1],"world":args[2],"target":args[3]
        });
        if watch {
            args.as_array_mut()
                .unwrap()
                .extend([json!("items"), json!(20)]);
            subscription["field"] = json!("items");
            subscription["minimum"] = json!(20);
        }
        let ack = json!({"watching":true,"queued":true,"subscription":subscription});
        let request = parse_command(json!({"op":op,"args":args}).to_string().as_bytes()).unwrap();
        assert_eq!(readers.command(&request, |_| Ok(ack.clone())).unwrap(), ack);
        assert!(
            readers
                .command(&request, |_| panic!("duplicate start"))
                .is_err()
        );
        subscription
    }

    #[test]
    fn coalesced_notice_preserves_the_fact_and_predicate_and_stop_is_local() {
        let mut readers = Watches::default();
        let event = begin(&mut readers, false);
        let watch = begin(&mut readers, true);
        let ready = json!({"event":"Ready","position":"4","subscription":event});
        let notice = readers
            .notices(|_| Ok(json!({"extensionEvent":{"update":ready}})))
            .unwrap();
        assert_eq!(notice[0]["update"], ready);
        let baseline = json!({"event":"Snapshot","position":"4","state":{"items":0},"matched":false,"subscription":watch});
        let notice = readers
            .notices(|_| Ok(json!({"extensionWatch":{"update":baseline}})))
            .unwrap();
        assert_eq!(
            notice,
            [json!({"event":"extensionWatch","update":baseline})]
        );
        let fact = json!({"event":"Fact","position":"6","call_id":"9007199254740995","fact":{"amount":12},"subscription":event});
        let enter = json!({"event":"Entered","position":"6","call_id":"9007199254740995","state":{"items":24},"matched":true,"subscription":watch});
        let batch = json!({"extensionEvent":{"update":fact},"extensionWatch":{"update":enter}});
        let notice = readers
            .notices(|req| {
                assert_eq!(req, &json!({"op":"watchNotice"}));
                Ok(batch.clone())
            })
            .unwrap();
        assert_eq!(
            notice,
            [
                json!({"event":"extensionEvent","update":fact}),
                json!({"event":"extensionWatch","update":enter})
            ]
        );
        assert!(readers.notices(|_| Ok(batch)).is_err());
        readers
            .command(&json!({"op":"extensionUnevent"}), |_| {
                Ok(json!({"watching":false}))
            })
            .unwrap();
        assert!(readers.event.is_none());
        let left = json!({"event":"Left","position":"8","call_id":"9007199254740997","state":{"items":19},"matched":false,"subscription":watch});
        let notice = readers
            .notices(|_| Ok(json!({"extensionWatch":{"update":left}})))
            .unwrap();
        assert_eq!(notice[0]["update"], left);
        readers
            .stop(|req| {
                assert_eq!(req["op"], "extensionUnwatch");
                Ok(json!({"watching":false}))
            })
            .unwrap();
        assert!(readers.notices(|_| panic!("late wake")).unwrap().is_empty());
    }

    #[test]
    fn package_termination_requires_new_snapshot_and_old_token_cannot_deliver() {
        let mut readers = Watches::default();
        let watch = begin(&mut readers, true);
        let active = json!({"event":"Snapshot","matched":true,"position":"5","state":{"items":20},"subscription":watch});
        let mut wrong = active.clone();
        wrong["subscription"]["token"] = json!("1");
        assert!(
            readers
                .notices(|_| Ok(json!({"extensionWatch":{"update":wrong}})))
                .is_err()
        );
        readers
            .notices(|_| Ok(json!({"extensionWatch":{"update":active}})))
            .unwrap();
        let false_entry = json!({"event":"Entered","matched":true,"position":"6","state":{"items":24},"call_id":"6","subscription":watch});
        assert!(
            readers
                .notices(|_| Ok(json!({"extensionWatch":{"update":false_entry}})))
                .is_err()
        );
        let gap = json!({"event":"Gap","position":"5","reason":"gap","subscription":watch});
        let notice = readers
            .notices(|_| Ok(json!({"extensionWatch":{"update":gap}})))
            .unwrap();
        assert_eq!(notice[0]["update"], gap);
        assert!(readers.watch.is_none());
        begin(&mut readers, true);
        let ended = json!({"event":"Ended","position":null,"reason":"stale","subscription":watch});
        readers
            .notices(|_| Ok(json!({"extensionWatch":{"update":ended}})))
            .unwrap();
        assert!(readers.watch.is_none());
    }
}
