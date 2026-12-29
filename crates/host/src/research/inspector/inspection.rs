//! Project one exact hero and a bounded page of publications. No extension
//! callbacks or action dispatch are needed to follow the links.
use super::{
    JsonTarget, controlled_json, decimal_id, details_command, fields_json, health_json,
    position_json, section_json, stream::check_world,
};
use gatekit_sdk::inapi::{Error, InspectRequest, Inspection, SectionCursor, Target};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cursor {
    selection: String,
    offset: u32,
}

// A final null cursor is not a request to restart discovery.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Args {
    First([JsonTarget; 1]),
    Next(JsonTarget, Cursor),
}

pub(super) fn query(
    world: u64,
    args: &[Value],
    read: impl FnOnce(Target, Option<SectionCursor>) -> Result<Inspection, Error>,
) -> Result<Value, String> {
    if !args.iter().all(Value::is_object) {
        return Err(Error::Invalid.to_string());
    }
    let input = serde::de::value::SeqDeserializer::<_, serde_json::Error>::new(args.iter());
    let (hero, after) = match Args::deserialize(input).map_err(|e| e.to_string())? {
        Args::First([hero]) => (hero, None),
        Args::Next(hero, cursor) => {
            let cursor = SectionCursor {
                selection: decimal_id(&cursor.selection)
                    .ok_or_else(|| Error::Invalid.to_string())?,
                offset: cursor.offset,
            };
            (hero, Some(cursor))
        }
    };
    let target = hero.target()?;
    let request = InspectRequest::new(target, after);
    if !request.valid() || request.after() != after {
        return Err(Error::Invalid.to_string());
    }
    check_world(world, target.world)?;
    let result = read(target, after).map_err(|e| e.to_string())?;
    if result.hero.target() != target {
        return Err(Error::Stale.to_string());
    }
    if result.after != after {
        return Err(Error::Internal.to_string());
    }
    let error = |e: Error| json!({"error":e.as_str()});
    let components: Value = result
        .components()
        .iter()
        .map(|part| {
            json!({"name":part.name, "source":part.source, "fields":fields_json(part.fields),
            "description":part.description, "error":part.error.map(Error::as_str)})
        })
        .collect();
    let operations: Value = result
        .operations()
        .map(|op| json!({"name":op.name, "kind":op.kind, "details":details_command(op)}))
        .collect();
    let sections: Value = result.page.sections.iter().map(section_json).collect();
    let mut text = result.to_string();
    for row in &result.page.sections {
        text.push_str(&format!(
            "\n{} — {}",
            row.schema.operation, row.schema.description
        ));
    }
    let next = result
        .page
        .next
        .map(|cursor| json!({"selection":cursor.selection.to_string(), "offset":cursor.offset}));
    let mut hero = sample(controlled_json(result.hero));
    hero["world"] = json!(world.to_string());
    Ok(json!({
        "hero":hero, "text":text,
        "health":result.health.map_or_else(error, |h| sample(health_json(h))),
        "position":result.position.map_or_else(error, |p| sample(position_json(p))),
        "components":components, "operations":operations, "sections":sections, "next":next
    }))
}

fn sample(mut row: Value) -> Value {
    for key in ["revision", "age_micros"] {
        row[key] = json!(row[key].to_string());
    }
    row
}

pub(super) fn describe(item: &mut Value) {
    item["target"] = json!(
        "Copy hero from inapi.summary as the only argument to start. This starts at the first section, even after Capacity. Pass the same hero and next for each subsequent page. Stop at null."
    );
    item["json"]["world"] = json!(
        "canonical decimal u64 string on output. Also accepts an exact JSON integer on input."
    );
    item["json"]["next"] = json!(
        "An object with selection (canonical decimal u64 string) and offset (u32), or null at the end. In the panel use Next or Ctrl+J."
    );
    item["json"]["components"] = json!(
        "Each name points to a result field. See source, description, fields and any error. For operations, details opens help. A listed action may still be unavailable."
    );
    item["json"]["sections"] = json!(
        "Read the publisher's description and fields alongside value or error. Compare revision only within one world and token. All i64 and u64 fields use decimal strings."
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::inspector::{character, inapi_help};
    use gatekit_sdk::inapi::{
        Controlled, Health, INSPECT_SECTIONS, OPEN, SectionPage, SummarySection,
    };

    const HERO: Controlled = Controlled {
        world: (1 << 53) + 1,
        player: 7,
        uuid: [1; 16],
        instance: u64::MAX,
        revision: u64::MAX - 1,
        age_micros: 9,
    };

    fn view(after: Option<SectionCursor>) -> Inspection {
        Inspection {
            hero: HERO,
            health: Ok(Health {
                current: 12,
                maximum: 15,
                revision: HERO.revision,
                age_micros: HERO.age_micros,
            }),
            position: Err(Error::Unavailable),
            after,
            page: SectionPage {
                sections: vec![],
                next: None,
            },
        }
    }

    #[test]
    fn inapi_inspection_keeps_the_schema_and_exact_ids_across_pages() {
        gatekit_sdk::summary_section! {
            mod marks {
                operation: "sample/market/marks", generation: 3, policy: Fair,
                description: "Stamps earned at this market.", response Count { stamps: u64 },
            }
        }
        let cursor = SectionCursor {
            selection: HERO.world + 2,
            offset: INSPECT_SECTIONS as u32,
        };
        let saved = controlled_json(HERO);
        let mut start = view(None);
        assert_eq!(marks::KEY, "sample/market/marks\t3");
        let mut value = vec![0; marks::Count::SIZE];
        marks::Count { stamps: u64::MAX }
            .encode(&mut value)
            .unwrap();
        assert_eq!(marks::Count::decode(&value).unwrap().stamps, u64::MAX);
        let section = |token, value| SummarySection {
            schema: marks::SECTION.schema(),
            token,
            revision: HERO.revision,
            age_micros: HERO.age_micros,
            value,
        };
        start.page.sections.push(section(u64::MAX, Ok(value)));
        let mut second = section(u64::MAX - 1, Err(Error::Unavailable));
        second.schema.generation += 1;
        start.page.sections.push(second);
        start.page.next = Some(cursor);
        let first = query(HERO.world, &[saved], |target, after| {
            assert_eq!((target, after), (HERO.target(), None));
            Ok(start)
        })
        .unwrap();
        let page: Value = serde_json::from_str(&first.to_string()).unwrap();
        assert_eq!(page["hero"]["world"], HERO.world.to_string());
        assert_eq!(page["hero"]["instance"], HERO.instance.to_string());
        assert_eq!(page["health"]["revision"], HERO.revision.to_string());
        assert_eq!(page["position"]["error"], "Unavailable");
        assert_eq!(page["next"]["selection"], cursor.selection.to_string());
        let row = &page["sections"][0];
        assert_eq!(row["token"], u64::MAX.to_string());
        assert_eq!(row["value"]["stamps"], u64::MAX.to_string());
        assert_eq!(row["fields"][0]["name"], "stamps");
        assert_eq!(row["fields"][0]["scalar"], "u64");
        assert!(
            page["text"]
                .as_str()
                .unwrap()
                .contains(row["description"].as_str().unwrap())
        );
        assert_eq!(page["sections"][1]["error"], "Unavailable");
        assert_eq!(page["sections"][1]["generation"], 4);
        for part in page["components"].as_array().unwrap() {
            let name = part["name"].as_str().unwrap();
            assert_eq!(part["error"], page[name]["error"]);
            assert!(part["source"].is_string() && part["fields"].is_array());
        }
        let ops = page["operations"].as_array().unwrap();
        assert!(ops.iter().any(|op| op["name"] == OPEN.name));
        for op in ops {
            let args = op["details"]
                .as_str()
                .unwrap()
                .strip_prefix("inapi.help ")
                .unwrap();
            let args = serde_json::from_str::<Vec<Value>>(args).unwrap();
            let details = inapi_help(&args, HERO.world).unwrap();
            assert_eq!(details["name"], op["name"]);
            assert!(details["available"].is_null());
        }
        character(HERO.world, &page["hero"], |target| {
            assert_eq!(target, HERO.target());
            Ok(Value::Null)
        })
        .unwrap();
        let args = [page["hero"].clone(), page["next"].clone()];
        let end = query(HERO.world, &args, |target, after| {
            assert_eq!((target, after), (HERO.target(), Some(cursor)));
            let mut end = view(after);
            end.page.sections.push(section(1, Ok(vec![0; 7])));
            Ok(end)
        })
        .unwrap();
        assert_eq!(end["sections"][0]["error"], "Internal");
        assert_eq!(end.get("next"), Some(&Value::Null));
    }

    #[test]
    fn inapi_inspection_rejects_invalid_or_stale_pages_without_restarting() {
        let input = [controlled_json(HERO)];
        for invalid in [
            Value::Null,
            json!({"selection": 1, "offset":2}),
            json!({"selection":"01","offset":2}),
            json!({"selection":"0","offset":0}),
            json!({"selection":"1","offset":1}),
            json!({"selection":"1","offset":u64::MAX}),
        ] {
            let args = [input[0].clone(), invalid];
            assert!(query(HERO.world, &args, |_, _| panic!()).is_err());
        }
        assert_eq!(
            query(HERO.world + 1, &input, |_, _| panic!()).unwrap_err(),
            "Stale"
        );
        for error in [Error::Busy, Error::Changed, Error::Capacity] {
            assert_eq!(
                query(HERO.world, &input, |_, _| Err(error)).unwrap_err(),
                error.as_str()
            );
        }
        let mut wrong = view(None);
        wrong.hero.instance -= 1;
        assert_eq!(
            query(HERO.world, &input, |_, _| Ok(wrong)).unwrap_err(),
            "Stale"
        );
        let old = view(Some(SectionCursor {
            selection: 1,
            offset: 2,
        }));
        assert_eq!(
            query(HERO.world, &input, |_, _| Ok(old)).unwrap_err(),
            "Internal"
        );
    }
}
