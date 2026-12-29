//! Query the same visual and model identities from the panel and the developer session.
use super::{
    UI_CHILDREN, UI_FIND, UI_ITEM, UI_ITEMS, UI_READ, UI_SURFACES, UI_TABS, canonical_uuid,
    decimal_id,
};
use gatekit_sdk::inapi::{
    Error, UI_MAX_ITEMS, UI_MAX_TEXT, UI_TEXT_BUDGET, UiBatch, UiFind, UiItemKey, UiItemScope,
    UiItemSource, UiItemVisual, UiItems, UiKey, UiQuery, UiViewport, UiVisibility, format_uuid,
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn available_without_world(name: &str) -> bool {
    name == UI_SURFACES.name
        || name == UI_CHILDREN.name
        || name == UI_READ.name
        || name == UI_FIND.name
}

pub(super) fn handles(name: &str) -> bool {
    available_without_world(name)
        || name == UI_TABS.name
        || name == UI_ITEMS.name
        || name == UI_ITEM.name
}

pub(super) fn description(name: &str) -> Value {
    let decimal = "canonical decimal u64 string";
    if name == UI_ITEMS.name || name == UI_ITEM.name {
        return json!({
            "generation":decimal, "id":decimal, "revision":decimal, "ui_micros":decimal, "queue_micros":decimal,
            "owner":"Copy the exact visual key of the list owner. Keep player as a number.",
            "items":format!("Source, scope, total (null if unknown) and up to {UI_MAX_ITEMS} model rows. The list generation is independent of owner.generation."),
            "key":"Copy items.rows[i].key intact for inapi.ui.item, inapi.ui.reveal or inapi.ui.move_item. It includes owner, list generation, numeric index and canonical UUID.",
            "slot":"Inventory position or null if unknown. Use this position as from for a move. The list index may differ.",
            "next":"Start with generation \"0\" and a numeric offset. Continue with items.owner, items.generation and numeric next. If next is null check complete before inferring absence.",
            "visual":"Unknown, Unrealized or an object with Present set to a decimal string container ID or null. A container can change rows.",
            "viewport":"Inside, Partial, Outside, Hidden or Unknown. A bound container may be outside the scroll area. Inside describes layout, without a pixel guarantee."
        });
    }
    let mut description = json!({
        "generation":decimal, "id":decimal, "revision":decimal, "ui_micros":decimal, "queue_micros":decimal,
        "key":"Copy the entire key from a node in nodes. Keep player as a number. Zero means shared.",
        "parent":"Parent id as a decimal string in the same generation or null for a surface.",
        "next":"For children start at zero. Use this number with the same key for another page. If null, check complete before concluding a node is absent.",
        "visibility":"Visible, Hidden, Collapsed or null. Check visible for the effect of ancestors.",
        "role":"A surface or a recognized type such as button. Only assigned roles match a role filter. Use an empty role string in inapi.ui.find to include unclassified visuals.",
        "nodes":format!("The array length gives the row count. Optional properties use null for unknown values. Text is limited to {UI_MAX_TEXT} UTF-8 bytes per field and {UI_TEXT_BUDGET} per batch.")
    });
    if name == UI_TABS.name {
        description["tab"] = json!(
            "Match actor (canonical UUID) to inapi.party.controlled. Check selected, content_visible and available separately. Keep the exact row key for inapi.ui.activate. The command describes the option. ToggleIllithid is observation-only."
        );
    }
    description
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Key {
    generation: String,
    id: String,
    player: u32,
}

pub(super) fn key(value: &Value) -> Option<UiKey> {
    value.as_object()?;
    Key::deserialize(value).ok()?.parse()
}

impl Key {
    pub(super) fn parse(self) -> Option<UiKey> {
        Some(UiKey {
            generation: decimal_id(&self.generation)?,
            id: decimal_id(&self.id)?,
            player: self.player,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ItemKey {
    owner: Key,
    generation: String,
    index: u32,
    uuid: String,
}

pub(super) fn item_key(value: &Value) -> Option<UiItemKey> {
    value.get("owner")?.as_object()?;
    let fields = ItemKey::deserialize(value).ok()?;
    Some(UiItemKey {
        owner: fields.owner.parse()?,
        generation: decimal_id(&fields.generation)?,
        index: fields.index,
        uuid: canonical_uuid(&fields.uuid)?,
    })
}

pub(super) fn visual_key(key: UiKey) -> Value {
    json!({"generation":key.generation.to_string(), "id":key.id.to_string(), "player":key.player})
}

fn items_json(items: &UiItems) -> Value {
    let owner = visual_key(items.owner);
    let source = match items.source {
        UiItemSource::Inventory => "Inventory",
        UiItemSource::Unknown => "Unknown",
    };
    let scope = match items.scope {
        UiItemScope::Source => "Source",
        UiItemScope::View => "View",
        UiItemScope::Unknown => "Unknown",
    };
    let rows: Value = items
        .rows
        .iter()
        .map(|row| {
            let visual = match row.visual {
                UiItemVisual::Unknown => json!("Unknown"),
                UiItemVisual::Unrealized => json!("Unrealized"),
                UiItemVisual::Present(id) => json!({"Present":id.map(|id| id.to_string())}),
            };
            let viewport = match row.viewport {
                UiViewport::Unknown => "Unknown",
                UiViewport::Outside => "Outside",
                UiViewport::Partial => "Partial",
                UiViewport::Inside => "Inside",
                UiViewport::Hidden => "Hidden",
            };
            json!({
                "key":{"owner":owner, "generation":row.key.generation.to_string(),
                       "index":row.key.index, "uuid":format_uuid(row.key.uuid)},
                "count":row.count, "slot":row.slot, "visual":visual, "viewport":viewport
            })
        })
        .collect();
    json!({
        "owner":owner, "generation":items.generation.to_string(),
        "source":source, "scope":scope,
        "total":items.total, "rows":rows
    })
}

fn request(name: &str, args: &[Value]) -> Option<UiQuery> {
    match args {
        [] if name == UI_SURFACES.name => Some(UiQuery::Surfaces),
        [page, target, role] if name == UI_FIND.name => Some(UiQuery::Find(
            UiFind::new(page.as_str()?, target.as_str()?, role.as_str()?).ok()?,
        )),
        [target, offset] if name == UI_CHILDREN.name => Some(UiQuery::Children {
            key: key(target)?,
            offset: u32::deserialize(offset).ok()?,
        }),
        [target] if name == UI_READ.name => Some(UiQuery::Read { key: key(target)? }),
        [panel] if name == UI_TABS.name => Some(UiQuery::Tabs { panel: key(panel)? }),
        [owner, generation, offset] if name == UI_ITEMS.name => Some(UiQuery::Items {
            owner: key(owner)?,
            generation: decimal_id(generation.as_str()?)?,
            offset: u32::deserialize(offset).ok()?,
        }),
        [row] if name == UI_ITEM.name => Some(UiQuery::Item {
            key: item_key(row)?,
        }),
        _ => None,
    }
}

pub(super) fn query(
    name: &str,
    args: &[Value],
    read: impl FnOnce(UiQuery) -> Result<UiBatch, Error>,
) -> Result<Value, String> {
    let request = request(name, args)
        .filter(|request| request.valid())
        .ok_or_else(|| Error::Invalid.to_string())?;
    let batch = read(request.clone()).map_err(|e| e.to_string())?;
    if !batch.valid(&request) {
        return Err(Error::Internal.to_string());
    }
    let nodes: Value = batch
        .nodes
        .iter()
        .map(|node| {
            let visibility = node.visibility.map(|value| match value {
                UiVisibility::Visible => "Visible",
                UiVisibility::Hidden => "Hidden",
                UiVisibility::Collapsed => "Collapsed",
            });
            json!({
                "key":visual_key(node.key),
                "parent":node.parent.map(|id| id.to_string()),
                "name":node.name, "role":node.role, "type_name":node.type_name,
                "visibility":visibility, "visible":node.visible, "enabled":node.enabled,
                "children":node.children, "field":node.field,
                "tab":node.tab.as_ref().map(|tab| json!({
                    "command":tab.command,
                    "selected":tab.selected,
                    "content_visible":tab.content_visible,
                    "actor":format_uuid(tab.actor),
                    "available":tab.available
                }))
            })
        })
        .collect();
    Ok(json!({
        "revision":batch.revision.to_string(), "ui_micros":batch.ui_micros.to_string(),
        "queue_micros":batch.queue_micros.to_string(),
        "complete":batch.complete, "next":batch.next, "nodes":nodes,
        "items":batch.items.as_ref().map(items_json)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::{UI_MAX_NODES, UiItem, UiNode};

    const ROOT: UiKey = UiKey {
        generation: u64::MAX,
        id: 9_007_199_254_740_993,
        player: 0,
    };

    fn node(id: u64, parent: Option<u64>) -> UiNode {
        UiNode {
            key: UiKey { id, ..ROOT },
            parent,
            name: Some("same".into()),
            role: Some("button".into()),
            type_name: None,
            visibility: Some(UiVisibility::Visible),
            visible: Some(false),
            enabled: None,
            children: Some(0),
            tab: None,
            field: None,
        }
    }

    fn batch(nodes: Vec<UiNode>) -> UiBatch {
        UiBatch {
            revision: u64::MAX,
            ui_micros: 0,
            queue_micros: u64::MAX,
            next: None,
            complete: true,
            nodes,
            items: None,
            slot: None,
        }
    }

    #[test]
    fn keys_round_trip_through_discovery_children_and_read() {
        let pages = query(UI_SURFACES.name, &[], |request| {
            assert_eq!(request, UiQuery::Surfaces);
            Ok(batch(vec![node(ROOT.id, None)]))
        })
        .unwrap();
        let root = &pages["nodes"][0]["key"];
        assert_eq!(
            root,
            &json!({"generation":"18446744073709551615","id":"9007199254740993","player":0})
        );
        let selected = node(ROOT.id + 2, Some(ROOT.id));
        let rows = query(UI_CHILDREN.name, &[root.clone(), json!(0)], |request| {
            assert_eq!(
                request,
                UiQuery::Children {
                    key: ROOT,
                    offset: 0
                }
            );
            Ok(UiBatch {
                next: Some(2),
                complete: false,
                ..batch(vec![node(ROOT.id + 1, Some(ROOT.id)), selected.clone()])
            })
        })
        .unwrap();
        assert_eq!(rows["revision"], "18446744073709551615");
        assert_eq!(rows["ui_micros"], "0");
        assert_eq!(rows["queue_micros"], "18446744073709551615");
        assert_eq!(rows["complete"], false);
        let next = query(
            UI_CHILDREN.name,
            &[root.clone(), rows["next"].clone()],
            |request| {
                assert_eq!(
                    request,
                    UiQuery::Children {
                        key: ROOT,
                        offset: 2
                    }
                );
                Ok(batch(vec![]))
            },
        )
        .unwrap();
        assert_eq!(next["nodes"], json!([]));
        assert_eq!(next["complete"], true);
        let target = std::slice::from_ref(&rows["nodes"][1]["key"]);
        let read = query(UI_READ.name, target, |request| {
            assert_eq!(request, UiQuery::Read { key: selected.key });
            Ok(batch(vec![selected]))
        })
        .unwrap();
        let item = &read["nodes"][0];
        assert_eq!(item, &rows["nodes"][1]);
        assert_eq!(item["parent"], root["id"]);
        assert_eq!(item["visibility"], "Visible");
        assert_eq!(item["visible"], false);
        assert_eq!(item.get("enabled"), Some(&Value::Null));
        assert_eq!(item["children"], 0);
        for error in [
            Error::Busy,
            Error::Stale,
            Error::Ambiguous,
            Error::Unavailable,
            Error::Capacity,
        ] {
            assert_eq!(
                query(UI_READ.name, target, |_| Err(error)).unwrap_err(),
                error.as_str()
            );
        }
        let other = node(ROOT.id + 1, Some(ROOT.id));
        assert_eq!(
            query(UI_READ.name, target, |_| Ok(batch(vec![other]))).unwrap_err(),
            "Internal"
        );
    }

    #[test]
    fn exact_field_values_preserve_empty_and_unknown_in_json() {
        for field in [None, Some(""), Some("éclair")] {
            let row = UiNode {
                role: Some("textbox".into()),
                type_name: Some("ls.LSTextBox".into()),
                field: field.map(str::to_owned),
                ..node(2, Some(ROOT.id))
            };
            let reply = query(UI_READ.name, &[visual_key(row.key)], |_| {
                Ok(batch(vec![row]))
            })
            .unwrap();
            assert_eq!(reply["nodes"][0].get("field"), Some(&json!(field)));
        }
    }

    #[test]
    fn find_preserves_partial_matches_and_their_exact_keys() {
        let args = [json!("Page"), json!("same"), json!("button")];
        let selected = node(ROOT.id + 1, Some(ROOT.id));
        let rows = query(UI_FIND.name, &args, |request| {
            assert_eq!(
                request,
                UiQuery::Find(UiFind::new("Page", "same", "button").unwrap())
            );
            Ok(UiBatch {
                complete: false,
                ..batch(vec![selected.clone(), node(ROOT.id + 2, Some(ROOT.id))])
            })
        })
        .unwrap();
        assert_eq!(rows["complete"], false);
        assert_eq!(rows["next"], Value::Null);
        assert_eq!(rows["nodes"].as_array().unwrap().len(), 2);
        let target = std::slice::from_ref(&rows["nodes"][0]["key"]);
        let read = query(UI_READ.name, target, |request| {
            assert_eq!(request, UiQuery::Read { key: selected.key });
            Ok(batch(vec![selected]))
        })
        .unwrap();
        assert_eq!(read["nodes"][0], rows["nodes"][0]);
        assert_eq!(read["nodes"][0]["visible"], false);
    }

    #[test]
    fn tabs_preserve_panel_identity_and_separate_selection_from_content() {
        let key =
            json!({"generation":ROOT.generation.to_string(),"id":ROOT.id.to_string(),"player":0});
        let reply = query(UI_TABS.name, &[key], |request| {
            assert_eq!(request, UiQuery::Tabs { panel: ROOT });
            Ok(batch(vec![UiNode {
                tab: Some(gatekit_sdk::inapi::UiTab {
                    command: "ToggleSpells".into(),
                    actor: 1u128.to_be_bytes(),
                    selected: true,
                    content_visible: false,
                    available: false,
                }),
                ..node(ROOT.id + 1, Some(ROOT.id))
            }]))
        })
        .unwrap();
        assert_eq!(reply["nodes"][0]["key"]["id"], (ROOT.id + 1).to_string());
        assert_eq!(
            reply["nodes"][0]["tab"],
            json!({
                "actor":"00000000-0000-0000-0000-000000000001",
                "command":"ToggleSpells", "selected":true, "content_visible":false, "available":false
            })
        );
    }

    #[test]
    fn model_pages_preserve_exact_addresses_across_changes_in_realization() {
        let generation = ROOT.id + 1;
        let rows = (0..UI_MAX_ITEMS as u32)
            .map(|index| UiItem {
                key: UiItemKey {
                    owner: ROOT,
                    generation,
                    index,
                    uuid: (u128::MAX - index as u128).to_be_bytes(),
                },
                count: 9,
                slot: Some(index + 2),
                visual: UiItemVisual::Unrealized,
                viewport: UiViewport::Unknown,
            })
            .collect::<Vec<_>>();
        let first = rows[0];
        let total = UI_MAX_ITEMS as u32 + 1;
        let page = UiItems {
            owner: ROOT,
            generation,
            source: UiItemSource::Inventory,
            scope: UiItemScope::View,
            total: Some(total),
            rows,
        };
        let owner = visual_key(ROOT);
        let args = [owner.clone(), json!("0"), json!(0)];
        let reply = query(UI_ITEMS.name, &args, |request| {
            assert_eq!(
                request,
                UiQuery::Items {
                    owner: ROOT,
                    generation: 0,
                    offset: 0
                }
            );
            Ok(UiBatch {
                items: Some(page.clone()),
                next: Some(total - 1),
                complete: false,
                ..batch(vec![])
            })
        })
        .unwrap();
        assert!(
            serde_json::to_vec(&json!({"result":reply})).unwrap().len()
                <= gatekit_session::inspector::LIMIT
        );
        let items = &reply["items"];
        assert_eq!(items["owner"], owner);
        assert_eq!(items["generation"], generation.to_string());
        assert_eq!(items["source"], "Inventory");
        assert_eq!(items["scope"], "View");
        assert_eq!(items["total"], total);
        assert_eq!(items["rows"][0]["visual"], "Unrealized");
        assert_eq!(items["rows"][0]["viewport"], "Unknown");
        let continuation = [owner, items["generation"].clone(), reply["next"].clone()];
        let stale = query(UI_ITEMS.name, &continuation, |request| {
            assert_eq!(
                request,
                UiQuery::Items {
                    owner: ROOT,
                    generation,
                    offset: total - 1
                }
            );
            Err(Error::Stale)
        });
        assert_eq!(stale.unwrap_err(), "Stale");
        let key = &items["rows"][0]["key"];
        assert_eq!(key["uuid"], "ffffffff-ffff-ffff-ffff-ffffffffffff");
        let present = UiItemVisual::Present(Some(u64::MAX));
        let id = json!({"Present":u64::MAX.to_string()});
        for (visual, expected, viewport, position) in [
            (
                UiItemVisual::Present(None),
                json!({"Present":null}),
                UiViewport::Unknown,
                "Unknown",
            ),
            (
                UiItemVisual::Unknown,
                json!("Unknown"),
                UiViewport::Unknown,
                "Unknown",
            ),
            (present, id.clone(), UiViewport::Outside, "Outside"),
            (present, id.clone(), UiViewport::Partial, "Partial"),
            (present, id.clone(), UiViewport::Hidden, "Hidden"),
            (present, id, UiViewport::Inside, "Inside"),
        ] {
            let current = query(UI_ITEM.name, std::slice::from_ref(key), |request| {
                assert_eq!(request, UiQuery::Item { key: first.key });
                Ok(UiBatch {
                    items: Some(UiItems {
                        rows: vec![UiItem {
                            visual,
                            viewport,
                            ..first
                        }],
                        ..page.clone()
                    }),
                    ..batch(vec![])
                })
            })
            .unwrap();
            let row = &current["items"]["rows"][0];
            assert_eq!(row["key"], *key);
            assert_eq!(row["count"], 9);
            assert_eq!(row["slot"], 2);
            assert_eq!(row["visual"], expected);
            assert_eq!(row["viewport"], position);
        }
    }

    #[test]
    fn an_unknown_model_is_distinct_from_an_empty_inventory() {
        for (source, scope, total, complete) in [
            (UiItemSource::Unknown, UiItemScope::Unknown, None, false),
            (UiItemSource::Inventory, UiItemScope::Source, Some(0), true),
        ] {
            let args = [visual_key(ROOT), json!("0"), json!(0)];
            let result = query(UI_ITEMS.name, &args, |_| {
                Ok(UiBatch {
                    complete,
                    items: Some(UiItems {
                        owner: ROOT,
                        generation: 1,
                        source,
                        scope,
                        total,
                        rows: vec![],
                    }),
                    ..batch(vec![])
                })
            })
            .unwrap();
            assert_eq!(result["items"]["rows"], json!([]));
            assert_eq!(result["items"]["total"], json!(total));
            assert_eq!(
                result["items"]["source"],
                if complete { "Inventory" } else { "Unknown" }
            );
            assert_eq!(result["complete"], complete);
            assert_eq!(result["next"], Value::Null);
        }
    }

    #[test]
    fn malformed_model_keys_never_reach_the_reader() {
        let valid = json!({
            "owner":visual_key(ROOT), "generation":"2","index":0,
            "uuid":"12345678-1234-1234-1234-123456789abc"
        });
        for (field, value) in [
            ("generation", json!("0")),
            ("generation", json!("02")),
            ("generation", json!(2)),
            ("index", json!(-1)),
            ("uuid", json!("12345678-1234-1234-1234-123456789ABC")),
            ("uuid", json!("12345678123412341234123456789abc")),
            ("uuid", json!("00000000-0000-0000-0000-000000000000")),
            ("owner", json!(["1", "2", 0])),
            ("visual", json!("Unrealized")),
        ] {
            let mut key = valid.clone();
            key[field] = value;
            assert_eq!(
                query(UI_ITEM.name, &[key], |_| unreachable!()).unwrap_err(),
                "Invalid"
            );
        }
    }

    #[test]
    fn invalid_find_never_reaches_the_reader() {
        for args in [
            [json!("Page"), json!(""), json!("")],
            [json!(""), json!("x\0y"), json!("button")],
            [json!(""), json!(""), json!("x".repeat(UI_MAX_TEXT + 1))],
            [json!(""), json!("name"), json!(1)],
        ] {
            assert_eq!(
                query(UI_FIND.name, &args, |_| unreachable!()).unwrap_err(),
                "Invalid"
            );
        }
    }

    #[test]
    fn invalid_keys_and_offsets_never_reach_the_reader() {
        for value in ["", "0", "+1", "01", "18446744073709551616"] {
            let key = json!({"generation":"1","id":value,"player":0});
            assert_eq!(
                query(UI_READ.name, &[key], |_| unreachable!()).unwrap_err(),
                "Invalid"
            );
        }
        for offset in [
            json!(-1),
            json!(1.5),
            json!(4294967296u64),
            json!("0"),
            Value::Null,
        ] {
            let key = json!({"generation":"1","id":"2","player":0});
            assert_eq!(
                query(UI_CHILDREN.name, &[key, offset], |_| unreachable!()).unwrap_err(),
                "Invalid"
            );
        }
    }

    #[test]
    fn full_batch_with_escaped_text_fits_the_inspector_envelope() {
        let args = [
            json!({"generation":u64::MAX.to_string(),"id":u64::MAX.to_string(),"player":0}),
            json!(0),
        ];
        let reply = query(UI_CHILDREN.name, &args, |_| {
            let nodes = (0..UI_MAX_NODES)
                .map(|i| UiNode {
                    name: Some("\u{1}".repeat(UI_TEXT_BUDGET / UI_MAX_NODES)),
                    role: None,
                    visibility: Some(UiVisibility::Collapsed),
                    enabled: Some(false),
                    children: Some(u32::MAX - 1),
                    ..node(u64::MAX - i as u64 - 1, Some(u64::MAX))
                })
                .collect();
            Ok(UiBatch {
                ui_micros: u64::MAX,
                next: Some(u32::MAX),
                complete: false,
                ..batch(nodes)
            })
        })
        .unwrap();
        let bytes = serde_json::to_vec(&json!({"result":reply})).unwrap();
        assert!(
            bytes.len() <= gatekit_session::inspector::LIMIT,
            "{} bytes",
            bytes.len()
        );
    }
}
