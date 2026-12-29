//! Developer projection of a published fixed record. Bind the registration
//! and world at discovery, carry both through the SDL boundary, and decode
//! the reply on the inspector worker using the original contract.
use super::{Value, decimal_id, json};
use crate::player::{Extension, extensions, invoke_extension};
use gatekit_sdk::extensions::{Field, Schema};
use serde::de::{self, MapAccess, Visitor};
use std::{
    fmt, io,
    sync::{Arc, OnceLock},
};

pub(crate) mod stream;

pub(crate) struct Input(Value);

impl<'de> serde::Deserialize<'de> for Input {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Input;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a record with unique fields")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Input, M::Error> {
                let mut fields = serde_json::Map::new();
                while let Some((name, value)) = map.next_entry::<String, Value>()? {
                    if fields.insert(name, value).is_some() {
                        return Err(de::Error::custom("Duplicate extension field"));
                    }
                }
                Ok(Input(Value::Object(fields)))
            }
        }
        d.deserialize_map(Fields)
    }
}

pub(crate) fn extension_example(schema: &Schema) -> Result<Vec<u8>, String> {
    let Input(value) = serde_json::from_str(&schema.example).map_err(|e| e.to_string())?;
    extension_input(schema, &value)
}

fn scalar(bytes: &mut Vec<u8>, ty: &str, value: &Value) -> Option<()> {
    match ty {
        "u8" => bytes.push(value.as_u64()?.try_into().ok()?),
        "u32" => bytes.extend(u32::try_from(value.as_u64()?).ok()?.to_le_bytes()),
        "i32" => bytes.extend(i32::try_from(value.as_i64()?).ok()?.to_le_bytes()),
        "u64" => bytes.extend(decimal_id(value.as_str()?)?.to_le_bytes()),
        "i64" => {
            let text = value.as_str()?;
            let number = text.parse::<i64>().ok()?;
            if number.to_string() != text {
                return None;
            }
            bytes.extend(number.to_le_bytes())
        }
        _ => return None,
    }
    Some(())
}

pub(crate) fn extension_input(schema: &Schema, value: &Value) -> Result<Vec<u8>, String> {
    let fields = value
        .as_object()
        .filter(|v| v.len() == schema.request.len())
        .ok_or("Expected all and only the declared fields")?;
    let mut bytes = Vec::new();
    for field in &schema.request {
        let error = || format!("Invalid or missing field {}", field.name);
        let v = fields.get(&field.name).ok_or_else(error)?;
        let entries = if field.array {
            v.as_array()
                .filter(|a| a.len() == field.count)
                .ok_or_else(error)?
                .as_slice()
        } else {
            std::slice::from_ref(v)
        };
        for entry in entries {
            scalar(&mut bytes, &field.scalar, entry).ok_or_else(error)?;
        }
    }
    Ok(bytes)
}

pub(super) fn decode(fields: &[Field], mut bytes: &[u8]) -> Option<Value> {
    let mut result = json!({});
    for field in fields {
        let mut read = || {
            macro_rules! take {
                ($ty:ty) => {{
                    let (n, rest) = bytes.split_at_checked(size_of::<$ty>())?;
                    bytes = rest;
                    <$ty>::from_le_bytes(n.try_into().ok()?)
                }};
            }
            Some(match field.scalar.as_str() {
                "u8" => json!(take!(u8)),
                "u32" => json!(take!(u32)),
                "i32" => json!(take!(i32)),
                "u64" => json!(take!(u64).to_string()),
                "i64" => json!(take!(i64).to_string()),
                _ => return None,
            })
        };
        result[&field.name] = if field.array {
            Value::Array((0..field.count).map(|_| read()).collect::<Option<_>>()?)
        } else {
            read()?
        };
    }
    bytes.is_empty().then_some(result)
}

pub(super) fn layout(fields: &[Field]) -> Value {
    fields
        .iter()
        .map(|f| json!({"name":f.name,"scalar":f.scalar,"array":f.array,"count":f.count}))
        .collect()
}

// Developer replies must fit the inspector's bounded event record, including
// JSON field names and the longest decimal representation of each integer.
fn fits(schema: &Schema) -> bool {
    schema
        .response
        .iter()
        .map(|f| {
            f.name.len()
                + 6
                + f.count
                    * match f.scalar.as_str() {
                        "u8" => 4,
                        "u32" | "i32" => 12,
                        _ => 23,
                    }
        })
        .sum::<usize>()
        <= super::MAX_BYTES / 2
}

fn describe(e: &Extension, world: u64, detailed: bool) -> Value {
    let s = &e.schema;
    let mut v = json!({"name":s.operation,"kind":s.phase,"generation":s.generation,"summary":s.description,
        "source":if e.script.is_some() {"console"} else {"package"},"world":e.world.to_string(),"token":e.token.to_string(),"side":"client","lifetime":"world",
        "mode":if s.fair{"Fair"}else{"Cheat"},"available":world!=0&&world==e.world,
        "details":format!("inapi.help {}",json!([s.operation,s.generation]))});
    if let Some(key) = e.script {
        v["task"] = json!(key);
    }
    if s.is_summary() {
        let command = gatekit_sdk::inapi::SUMMARY.name;
        v["section"] = json!(command);
        if detailed {
            v["response"] = layout(&s.response);
            v["console_example"] = json!(command);
            v["gatekit_dev"] = json!({"op":"call","name":command,"args":[]});
            v["conditions"] = json!(
                "Read the latest publication for the controlled character in sections. If sections_error is Capacity, pass hero to inapi.inspect and follow next. Check the token, revision, age_micros and any error. Neither read calls the publisher."
            );
            v["json"] = json!("Fields of type i64 and u64 use decimal strings.");
        }
        return v;
    }
    if detailed {
        v["request"] = layout(&s.request);
        v["response"] = layout(&s.response);
        v["cancel"] = json!(s.cancel);
        v["json"] = json!(
            "Use canonical decimal strings for i64 and u64. Keep field names and fixed array lengths."
        );
        v["example"] = serde_json::from_str(&s.example).unwrap_or(Value::Null);
        if s.phase == "transform" {
            v["conditions"] = json!("Only the publisher can resolve this point during its action.");
        } else if s.phase == "event" {
            stream::describe(e, &mut v);
        } else if !fits(s) {
            v["conditions"] =
                json!("Response exceeds developer receipt capacity. Use the typed SDK.");
        } else {
            let args = json!([s.operation, v["token"], v["world"], v["example"]]);
            v["console_example"] = json!(format!("inapi.invoke {args}"));
            v["gatekit_dev"] = json!({"op":"action","name":"inapi.invoke","args":args});
            v["conditions"] = json!(
                "Wait for the matching extension receipt. The provider defines the result of an action."
            );
        }
    }
    v
}

pub(super) fn list(world: u64) -> impl Iterator<Item = Value> {
    extensions()
        .unwrap_or_default()
        .into_iter()
        .map(move |e| describe(&e, world, false))
}

pub(super) fn help(name: &Value, generation: Option<u64>, world: u64) -> Result<Value, String> {
    select(&extensions()?, name, generation, world)
}

fn select(
    rows: &[Extension],
    name: &Value,
    generation: Option<u64>,
    world: u64,
) -> Result<Value, String> {
    let name = name
        .as_str()
        .ok_or("Expected operation name or package ID")?;
    let mut matches = rows.iter().filter(|e| {
        e.schema.operation == name && generation.is_none_or(|n| n == u64::from(e.schema.generation))
    });
    if let Some(entry) = matches.next() {
        if matches.next().is_some() {
            return Err(
                "Multiple contract generations. Choose a details command from inapi.help.".into(),
            );
        }
        return Ok(describe(entry, world, true));
    }
    if generation.is_none() {
        let package = rows
            .iter()
            .filter(|e| {
                e.schema
                    .operation
                    .rsplit_once('/')
                    .is_some_and(|(owner, _)| owner == name)
            })
            .map(|e| describe(e, world, false))
            .collect::<Vec<_>>();
        if !package.is_empty() {
            return Ok(Value::Array(package));
        }
    }
    Err("Unknown InAPI operation. Use inapi.help to list names.".into())
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Invocation {
    owner: String,
    registration: Arc<Extension>,
    input: Arc<[u8]>,
    reply: Arc<OnceLock<Vec<u8>>>,
}

fn registration(
    name: &str,
    token: &str,
    generation: &str,
    world: u64,
) -> Result<Extension, String> {
    if world == 0 || decimal_id(generation) != Some(world) {
        return Err("Stale world".into());
    }
    extensions()?
        .into_iter()
        .find(|e| {
            e.world == world && name == e.schema.operation && decimal_id(token) == Some(e.token)
        })
        .ok_or_else(|| "Missing or stale registration".into())
}

impl Invocation {
    pub(super) fn prepare(args: &[Value], owner: &str, world: u64) -> Result<Self, String> {
        let [
            Value::String(name),
            Value::String(token),
            Value::String(generation),
            request,
        ] = args
        else {
            return Err("Expected name, token, world and request".into());
        };
        let registration = registration(name, token, generation, world)?;
        if !matches!(registration.schema.phase.as_str(), "action" | "query")
            || !fits(&registration.schema)
        {
            return Err("Unavailable for developer invocation".into());
        }
        let input = extension_input(&registration.schema, request)?.into();
        Ok(Self {
            registration: Arc::new(registration),
            input,
            owner: owner.into(),
            reply: Arc::default(),
        })
    }

    pub(super) fn target(&self) -> Value {
        json!({"name":self.registration.schema.operation,"world":self.registration.world.to_string(),"token":self.registration.token.to_string(),"caller":self.owner})
    }

    pub(crate) fn dispatch(self) -> io::Result<u64> {
        let bytes = invoke_extension(&self.owner, &self.registration, &self.input)
            .map_err(io::Error::other)?;
        self.reply
            .set(bytes)
            .map_err(|_| io::Error::other("Duplicate extension reply"))?;
        Ok(self.registration.token)
    }

    pub(super) fn receipt(self, ticket: String, result: Result<u64, String>) -> Value {
        let mut details = json!({"ticket":ticket,"target":self.target()});
        match result {
            Err(error) => details["error"] = json!(error),
            Ok(_) => match self
                .reply
                .get()
                .and_then(|b| decode(&self.registration.schema.response, b))
            {
                Some(v) => details["output"] = v,
                None => {
                    details["error"] =
                        json!("Invalid reply. Effect unknown. Read state before retrying.")
                }
            },
        }
        details
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration() -> Extension {
        let fields = [
            ("id", "u64"),
            ("change", "i64"),
            ("tag", "u8"),
            ("n", "u32"),
            ("value", "i32"),
        ]
        .into_iter()
        .map(|(name, scalar)| Field {
            name: name.into(),
            scalar: scalar.into(),
            count: 1,
            array: name == "tag",
        })
        .collect::<Vec<_>>();
        Extension {
            script:None,
            token:u64::MAX,
            world:7,
            schema:Schema{
                operation:"sample/store/order".into(),
                generation:1,
                phase:"action".into(),
                description:"Set the quantity.".into(),
                fair:false,
                cancel:false,
                example:r#"{"id":"9007199254740993","change":"-9223372036854775808","tag":[255],"n":4294967295,"value":-2147483648}"#.into(),
                request:fields.clone(),response:fields,query:None
            }
        }
    }

    #[test]
    fn inapi_section_help_reads_the_summary_without_a_stream_or_action() {
        gatekit_sdk::summary_section! {
            pub mod sales {
                operation: "sample/store/sales", generation: 1, policy: Fair,
                description: "Units sold by this character.", response Sales { units: u64 },
            }
        }
        let mut e = registration();
        e.schema = sales::SECTION.schema();
        let index = describe(&e, e.world, false);
        assert_eq!(index["kind"], "event");
        assert_eq!(index["section"], "inapi.summary");
        let help = select(&[e], &index["name"], Some(1), 7).unwrap();
        assert_eq!(help["summary"], "Units sold by this character.");
        assert_eq!(help["response"][0]["name"], "units");
        assert_eq!(help["response"][0]["scalar"], "u64");
        assert_eq!(help["token"], u64::MAX.to_string());
        assert_eq!(help["console_example"], "inapi.summary");
        assert_eq!(
            help["gatekit_dev"],
            json!({"op":"call","name":"inapi.summary","args":[]})
        );
    }

    #[test]
    fn developer_example_round_trips_through_both_frontends() {
        let e = registration();
        let help = describe(&e, 7, true);
        let mut console = help["console_example"].as_str().unwrap().splitn(2, ' ');
        assert_eq!(console.next(), Some("inapi.invoke"));
        let args = console.next().unwrap();
        super::super::check_arguments("inapi.invoke", args.as_bytes(), false).unwrap();
        let command =
            super::super::parse_command(help["gatekit_dev"].to_string().as_bytes()).unwrap();
        assert_eq!(
            command["args"],
            serde_json::from_str::<Value>(args).unwrap()
        );
        assert_eq!(command["args"][1], u64::MAX.to_string());
        let bytes = extension_example(&e.schema).unwrap();
        assert_eq!(bytes.len(), 25);
        assert_eq!(
            decode(&e.schema.response, &bytes).unwrap(),
            command["args"][3]
        );
        assert!(decode(&e.schema.response, &bytes[1..]).is_none());
        assert!(decode(&e.schema.response, &[bytes, vec![0]].concat()).is_none());
    }

    #[test]
    fn malformed_inputs_fail_before_admission() {
        let mut e = registration();
        let mut value: Value = serde_json::from_str(&e.schema.example).unwrap();
        for (name, bad) in [
            ("tag", json!(1)),
            ("tag", json!([256])),
            ("tag", json!([])),
            ("change", json!("-0")),
            ("id", json!(9007199254740993u64)),
            ("id", json!("01")),
            ("value", json!(2147483648u32)),
            ("n", json!(-1)),
        ] {
            let mut v = value.clone();
            v[name] = bad;
            assert!(extension_input(&e.schema, &v).is_err());
        }
        value["other"] = json!(1);
        assert!(extension_input(&e.schema, &value).is_err());
        value.as_object_mut().unwrap().remove("id");
        assert!(extension_input(&e.schema, &value).is_err());
        e.schema.example = r#"{"id":"1","\u0069d":"2"}"#.into();
        let args = format!(r#"["sample/store/order","1","7",{}]"#, e.schema.example);
        assert!(super::super::check_arguments("inapi.invoke", args.as_bytes(), false).is_err());
        for op in ["action", "call"] {
            let wire = format!(r#"{{"op":"{op}","name":"inapi.invoke","args":{args}}}"#);
            assert!(super::super::parse_command(wire.as_bytes()).is_err());
        }
    }

    #[test]
    fn console_discovery_distinguishes_task_and_contract_generations() {
        let mut row = registration();
        assert_eq!(describe(&row, 7, false)["source"], "package");
        row.script = Some(gatekit_session::inspector::tasks::Key {
            id: u64::MAX,
            generation: 19,
        });
        for detailed in [false, true] {
            let entry = describe(&row, 7, detailed);
            assert_eq!(entry["source"], "console");
            assert_eq!(entry["task"]["id"], u64::MAX.to_string());
            assert_eq!(entry["task"]["generation"], "19");
            assert_eq!(entry["generation"], 1);
        }
    }

    #[test]
    fn discovery_distinguishes_generations_and_limits() {
        let mut rows = [registration(), registration()];
        rows[1].schema.generation = 2;
        rows[1].schema.response[2].count = 4096;
        let op = json!("sample/store/order");
        assert!(select(&rows, &op, None, 7).is_err());
        assert_eq!(
            select(&rows, &json!("sample/store"), None, 7)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(select(&rows, &op, Some(1), 8).unwrap()["available"], false);
        assert!(
            select(&rows, &op, Some(2), 7)
                .unwrap()
                .get("gatekit_dev")
                .is_none()
        );
        assert!(select(&rows, &op, Some(3), 7).is_err());
        assert!(
            Invocation::prepare(&[op, json!("1"), json!("8"), json!({})], "console", 7).is_err()
        );
    }
}
