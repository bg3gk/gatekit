//! Project package streams through the publisher's exact record layouts.
//! The observer owns its predicate and compares every delivered state.
pub(crate) use super::Input;
use super::{Extension, Value, decode, extension_input, fits, json, layout, registration, scalar};
use crate::player::ExtensionSample;
use serde::Deserialize;

pub(crate) const COMMANDS: [&str; 4] = [
    "inapi.event",
    "inapi.watch",
    "inapi.unevent",
    "inapi.unwatch",
];

type EventArgs = (String, String, String, Input);
type WatchArgs = (String, String, String, Input, String, Value);

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
pub(crate) enum Request {
    #[serde(rename = "extensionEvent")]
    Event { args: EventArgs },
    #[serde(rename = "extensionWatch")]
    Watch { args: WatchArgs },
    #[serde(rename = "extensionUnevent")]
    Unevent {},
    #[serde(rename = "extensionUnwatch")]
    Unwatch {},
}

pub(crate) fn handles(command: &Value) -> bool {
    matches!(
        command["op"].as_str(),
        Some("extensionEvent" | "extensionWatch" | "extensionUnevent" | "extensionUnwatch")
    )
}

pub(crate) fn console(source: &str) -> Option<Result<Request, String>> {
    let (name, args) = source
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((source.trim(), "[]"));
    if !COMMANDS.contains(&name) {
        return None;
    }
    Some(
        match name {
            "inapi.event" => serde_json::from_str(args).map(|args| Request::Event { args }),
            "inapi.watch" => serde_json::from_str(args).map(|args| Request::Watch { args }),
            _ => serde_json::from_str::<[Value; 0]>(args).map(|_| {
                if name == "inapi.unwatch" {
                    Request::Unwatch {}
                } else {
                    Request::Unevent {}
                }
            }),
        }
        .map_err(|e| e.to_string()),
    )
}

impl Request {
    pub(crate) fn watch(&self) -> bool {
        matches!(self, Self::Watch { .. } | Self::Unwatch {})
    }

    pub(crate) fn prepare(self, world: u64) -> Result<Option<Source>, String> {
        let ((name, token, generation, Input(target)), predicate) = match self {
            Self::Event { args } => (args, None),
            Self::Watch {
                args: (name, token, world, key, field, minimum),
            } => ((name, token, world, key), Some((field, minimum))),
            Self::Unevent {} | Self::Unwatch {} => return Ok(None),
        };
        let registration = registration(&name, &token, &generation, world)?;
        Source::new(registration, target, predicate).map(Some)
    }
}

pub(super) fn describe(e: &Extension, v: &mut Value) {
    let schema = &e.schema;
    let mut args = json!([schema.operation, v["token"], v["world"], v["example"]]);
    v["conditions"] = json!(
        "Match the exact key. Keep stdin open. Wait for Ready. Gap loses facts. Start again for a new baseline. Stop with inapi.unevent or extensionUnevent."
    );
    if Source::new(e.clone(), v["example"].clone(), None).is_ok() {
        v["console_example"] = json!(format!("inapi.event {args}"));
        v["gatekit_dev"] = json!({"op":"extensionEvent","args":args});
    } else {
        v["conditions"] =
            json!("Example key or fact exceeds developer capacity. Use the typed SDK.");
    }
    if let Some(query) = &schema.query {
        v["query"] = json!({"name":query.operation,"generation":query.generation,"response":layout(&query.response)});
        if let Some(field) = query.response.iter().find(|field| !field.array) {
            let minimum = if field.scalar.ends_with("64") {
                json!("20")
            } else {
                json!(20)
            };
            if Source::new(
                e.clone(),
                v["example"].clone(),
                Some((field.name.clone(), minimum.clone())),
            )
            .is_err()
            {
                return;
            }
            args.as_array_mut()
                .unwrap()
                .extend([json!(field.name), minimum]);
            v["watch"] = json!({
                "console_example": format!("inapi.watch {args}"),
                "gatekit_dev": {"op":"extensionWatch","args":args},
                "conditions":"Choose a scalar and minimum. Wait for Snapshot, then receive Entered and Left for >= minimum. Stop with inapi.unwatch or extensionUnwatch."
            });
        }
    }
}

fn integer(v: &Value) -> Option<i128> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        _ => None,
    }
}

pub(crate) struct Source {
    pub registration: Extension,
    pub input: Vec<u8>,
    pub subscription: Value,
    predicate: Option<(String, i128)>,
}

impl Source {
    fn new(
        registration: Extension,
        target: Value,
        predicate: Option<(String, Value)>,
    ) -> Result<Self, String> {
        let schema = &registration.schema;
        if schema.phase != "event" {
            return Err("Expected an event registration".into());
        }
        let input = extension_input(schema, &target)?;
        let owner = schema.operation.rsplit_once('/').ok_or("Missing owner")?.0;
        let mut subscription = json!({"name":schema.operation, "owner":owner, "generation":schema.generation,
            "world":registration.world.to_string(), "token":registration.token.to_string(), "target":target});
        let predicate = if let Some((field, minimum)) = predicate {
            let query = schema
                .query
                .as_ref()
                .ok_or("No query linked to this event")?;
            let declared = query
                .response
                .iter()
                .find(|f| !f.array && f.name == field)
                .ok_or("Expected a query scalar field")?;
            scalar(&mut Vec::new(), &declared.scalar, &minimum)
                .ok_or("Invalid minimum for this field")?;
            subscription["field"] = json!(field);
            subscription["minimum"] = minimum.clone();
            Some((field, integer(&minimum).ok_or("Invalid minimum")?))
        } else {
            None
        };
        // Leave room for both channels alongside a full spatial update.
        let output = if predicate.is_some() {
            schema.query.as_deref().unwrap()
        } else {
            schema
        };
        if subscription.to_string().len() > 1536 || !fits(output) {
            return Err("Stream exceeds developer capacity. Use the typed SDK.".into());
        }
        Ok(Self {
            registration,
            input,
            subscription,
            predicate,
        })
    }

    pub(crate) fn watch(&self) -> bool {
        self.predicate.is_some()
    }

    pub(crate) fn update(
        &self,
        sample: &ExtensionSample,
        matched: &mut Option<bool>,
    ) -> Result<Option<Value>, String> {
        let schema = &self.registration.schema;
        let mut row =
            json!({"subscription":self.subscription,"position":sample.cursor.to_string()});
        if sample.call_id != 0 {
            row["call_id"] = json!(sample.call_id.to_string());
        }
        row["event"] = if let Some((field, minimum)) = &self.predicate {
            let query = schema.query.as_ref().ok_or("Missing query")?;
            let state = decode(&query.response, &sample.state).ok_or("Invalid query state")?;
            let current = integer(&state[field]).ok_or("Invalid query scalar")? >= *minimum;
            row["matched"] = json!(current);
            row["state"] = state;
            let event = match (*matched, sample.call_id) {
                (None, 0) => "Snapshot",
                (None, _) | (Some(_), 0) => return Err("Unexpected baseline".into()),
                (Some(previous), _) if current == previous => return Ok(None),
                (Some(_), _) if current => "Entered",
                (Some(_), _) => "Left",
            };
            *matched = Some(current);
            json!(event)
        } else if sample.call_id == 0 {
            json!("Ready")
        } else {
            row["fact"] = decode(&schema.response, &sample.fact).ok_or("Invalid event record")?;
            json!("Fact")
        };
        Ok(Some(row))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::research::inspector::{commands, parse_command};
    use gatekit_sdk::{extension, service};

    service! {
        pub mod inspector_stock {
            operation: "example/shop/stock", generation: 2, side: "client", phase: "query",
            description: "Read the stock of one bin.",
            request Key { bin: u64 }, response Stock { items: i32 },
        }
    }
    service! {
        pub mod inspector_sale {
            operation: "example/shop/sale", generation: 3, side: "client", phase: "event",
            description: "One completed sale.",
            request Key { bin: u64 }, response Sale { amount: u32 },
        }
    }

    pub(crate) fn source(watch: bool) -> Source {
        let event = extension!(inspector_sale, Fair, r#"{"bin":"9007199254740993"}"#).with_query(
            extension!(inspector_stock, Fair, r#"{"bin":"9007199254740993"}"#),
        );
        let e = Extension {
            script: None,
            schema: event.schema(),
            token: u64::MAX,
            world: 7,
        };
        Source::new(
            e,
            json!({"bin":"9007199254740993"}),
            watch.then(|| ("items".into(), json!(20))),
        )
        .unwrap()
    }

    #[test]
    fn linked_catalog_generates_both_frontends_and_never_invokes_the_event() {
        let mut e = source(true).registration;
        let help = super::super::describe(&e, 7, true);
        assert_eq!(help["query"]["name"], "example/shop/stock");
        assert_eq!(help["query"]["generation"], 2);
        for (watch, row) in [(false, &help), (true, &help["watch"])] {
            let line = row["console_example"].as_str().unwrap();
            let request = console(line).unwrap().unwrap();
            assert_eq!(request.watch(), watch);
            let command = parse_command(row["gatekit_dev"].to_string().as_bytes()).unwrap();
            assert_eq!(command["args"][1], u64::MAX.to_string());
            assert_eq!(command["args"][3]["bin"], "9007199254740993");
            assert_eq!(
                serde_json::from_value::<Request>(command).unwrap().watch(),
                watch
            );
        }
        assert_eq!(help["watch"]["gatekit_dev"]["args"][4], "items");
        assert_eq!(help["watch"]["gatekit_dev"]["args"][5], 20);
        assert!(!help.to_string().contains("inapi.invoke"));
        for name in COMMANDS {
            assert!(commands(true).any(|n| n == name));
            assert!(!commands(false).any(|n| n == name));
        }
        e.schema.query.as_mut().unwrap().response[0].scalar = "i64".into();
        assert_eq!(
            super::super::describe(&e, 7, true)["watch"]["gatekit_dev"]["args"][5],
            "20"
        );
        e.schema.query = None;
        let unlinked = super::super::describe(&e, 7, true);
        assert!(unlinked.get("watch").is_none());
        assert_eq!(unlinked["gatekit_dev"]["op"], "extensionEvent");
        assert!(
            Source::new(
                e,
                help["example"].clone(),
                Some(("items".into(), json!(20)))
            )
            .is_err()
        );
    }

    #[test]
    fn stream_stop_commands_keep_their_wire_names() {
        for (op, watch) in [("extensionUnevent", false), ("extensionUnwatch", true)] {
            let command = json!({"op": op});
            assert!(handles(&command));
            let request: Request = serde_json::from_value(command).unwrap();
            assert_eq!(request.watch(), watch);
            assert!(request.prepare(7).unwrap().is_none());
        }
    }

    #[test]
    fn duplicate_keys_and_invalid_predicates_are_rejected() {
        let bad = r#"["example/shop/sale","1","7",{"bin":"1","b\u0069n":"2"}]"#;
        assert!(console(&format!("inapi.event {bad}")).unwrap().is_err());
        for line in [
            format!(r#"{{"op":"extensionEvent","args":{bad}}}"#),
            r#"{"op":"extensionUnevent","args":[]}"#.into(),
            r#"{"op":"extensionWatch","op":"extensionUnwatch"}"#.into(),
            r#"{"op":"extensionWatch","args":["a/b/c","1","7",{}]}"#.into(),
        ] {
            assert!(parse_command(line.as_bytes()).is_err(), "{line}");
        }
        assert!(console("inapi.unwatch [1]").unwrap().is_err());
        assert!(
            console("inapi.unevent")
                .unwrap()
                .unwrap()
                .prepare(7)
                .unwrap()
                .is_none()
        );
        let e = source(true).registration;
        for (field, value) in [
            ("amount", json!(1)),
            ("items", json!("2")),
            ("items", json!(2147483648u64)),
            ("items", json!(1.25)),
        ] {
            assert!(
                Source::new(e.clone(), json!({"bin":"1"}), Some((field.into(), value))).is_err()
            );
        }
        let mut e = e;
        e.schema.query.as_mut().unwrap().response[0].scalar = "u64".into();
        let s = Source::new(
            e,
            json!({"bin":"1"}),
            Some(("items".into(), json!(u64::MAX.to_string()))),
        )
        .unwrap();
        let mut matched = None;
        for (id, n, event) in [
            (0, u64::MAX - 1, "Snapshot"),
            (1, u64::MAX, "Entered"),
            (2, 0, "Left"),
        ] {
            let sample = ExtensionSample {
                cursor: id,
                call_id: id,
                state: n.to_le_bytes().to_vec(),
                ..Default::default()
            };
            let row = s.update(&sample, &mut matched).unwrap().unwrap();
            assert_eq!(row["event"], event);
            assert_eq!(row["state"]["items"], n.to_string());
        }
    }
}
