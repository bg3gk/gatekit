use super::*;
mod controls;
mod items;

const ROOT: UiKey = UiKey {
    generation: u64::MAX,
    id: 1 << 53,
    player: 0,
};
const CHILDREN: UiQuery = UiQuery::Children {
    key: ROOT,
    offset: 0,
};

fn node(id: u64) -> UiNode {
    UiNode {
        key: UiKey { id, ..ROOT },
        parent: (id != ROOT.id).then_some(ROOT.id),
        name: Some("同名".into()),
        type_name: Some(String::new()),
        role: None,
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
        revision: ROOT.id + 1,
        queue_micros: ROOT.id + 3,
        ui_micros: u64::MAX,
        next: None,
        complete: true,
        nodes,
        items: None,
        slot: None,
    }
}

#[test]
fn exact_request_layout_and_address_shape() {
    for len in 0..=770 {
        assert_eq!(UiQuery::accepts_len(len), matches!(len, 1 | 5..=769));
    }
    assert!(!UiQuery::accepts_len(usize::MAX));
    let mut expected = vec![1];
    expected.extend(ROOT.generation.to_le_bytes());
    expected.extend(ROOT.id.to_le_bytes());
    expected.extend(ROOT.player.to_le_bytes());
    expected.extend(17u32.to_le_bytes());
    let page = UiQuery::Children {
        key: ROOT,
        offset: 17,
    };
    assert_eq!(page.encode().unwrap(), expected);
    expected.truncate(21);
    expected[0] = 2;
    let read = UiQuery::Read { key: ROOT };
    assert_eq!(read.encode().unwrap(), expected);
    expected[0] = 4;
    let tabs = UiQuery::Tabs { panel: ROOT };
    assert_eq!(tabs.encode().unwrap(), expected);
    assert_eq!(UiQuery::Surfaces.encode().unwrap(), [0]);
    for query in [UiQuery::Surfaces, read, page, tabs] {
        let mut bytes = query.encode().unwrap();
        assert!(UiQuery::accepts_len(bytes.len()));
        assert_eq!(UiQuery::decode(&bytes), Some(query));
        for n in 0..bytes.len() {
            assert_eq!(UiQuery::decode(&bytes[..n]), None);
        }
        bytes.push(0);
        assert_eq!(UiQuery::decode(&bytes), None);
    }
    for key in [
        UiKey { id: 0, ..ROOT },
        UiKey {
            generation: 0,
            ..ROOT
        },
    ] {
        assert_eq!(UiQuery::Read { key }.encode(), Err(Error::Invalid));
        assert_eq!(UiQuery::Tabs { panel: key }.encode(), Err(Error::Invalid));
        let mut bytes = [2; 21];
        key.encode(&mut bytes[1..]).unwrap();
        assert_eq!(UiQuery::decode(&bytes), None);
    }
}

fn tab(id: u64, command: &str, selected: bool, content_visible: bool) -> UiNode {
    UiNode {
        tab: Some(UiTab {
            actor: [42; 16],
            command: command.into(),
            selected,
            content_visible,
            available: !selected && command != "ToggleIllithid",
        }),
        visible: Some(command != "ToggleIllithid"),
        enabled: Some(true),
        ..node(id)
    }
}

#[test]
fn four_tabs_keep_hidden_options_and_check_every_pair() {
    let query = UiQuery::Tabs { panel: ROOT };
    let mut rows = batch(vec![
        tab(1, "ToggleInventory", false, false),
        tab(2, "ToggleSpells", false, false),
        tab(3, "ToggleAlchemy", true, true),
        tab(4, "ToggleIllithid", false, false),
    ]);
    let bytes = encode_ui(&query, Ok(rows.clone()));
    assert_eq!(decode_ui(&query, &bytes), Ok(rows.clone()));
    assert_eq!(rows.nodes[3].visible, Some(false));
    assert!(!rows.nodes[3].tab.as_ref().unwrap().available);
    for i in 0..rows.nodes.len() {
        for j in i + 1..rows.nodes.len() {
            let mut duplicate = rows.clone();
            let command = rows.nodes[i].tab.as_ref().unwrap().command.clone();
            duplicate.nodes[j].tab.as_mut().unwrap().command = command;
            assert!(!duplicate.valid(&query));

            let mut selected = rows.clone();
            for (index, node) in selected.nodes.iter_mut().enumerate() {
                node.tab.as_mut().unwrap().selected = index == i || index == j;
            }
            assert!(!selected.valid(&query));
        }
        let mut mixed = rows.clone();
        mixed.nodes[i].tab.as_mut().unwrap().actor = [43; 16];
        assert!(!mixed.valid(&query));
    }
    rows.nodes.push(tab(5, "Extra", false, false));
    assert!(!rows.valid(&query));
    assert_eq!(
        decode_ui(&query, &encode_ui(&query, Err(Error::Unavailable))),
        Err(Error::Unavailable)
    );
}

#[test]
fn tabs_bind_the_panel_character_and_unique_options_without_inferring_content() {
    let query = UiQuery::Tabs { panel: ROOT };
    let inventory = tab(1, "ToggleInventory", false, true);
    let spells = tab(2, "ToggleSpells", true, false);
    let rows = batch(vec![inventory.clone(), spells.clone()]);
    let bytes = encode_ui(&query, Ok(rows.clone()));
    assert_eq!(decode_ui(&query, &bytes), Ok(rows.clone()));
    for other in [
        UiQuery::Read { key: ROOT },
        UiQuery::Tabs {
            panel: UiKey {
                id: ROOT.id + 1,
                ..ROOT
            },
        },
        UiQuery::Tabs {
            panel: UiKey {
                generation: 1,
                ..ROOT
            },
        },
    ] {
        assert_eq!(decode_ui(&other, &bytes), Err(Error::Internal));
    }
    for n in 0..bytes.len() {
        assert_eq!(decode_ui(&query, &bytes[..n]), Err(Error::Internal));
    }
    let mut bad = bytes;
    *bad.last_mut().unwrap() |= 8;
    assert_eq!(decode_ui(&query, &bad), Err(Error::Internal));
    assert!(!rows.valid(&CHILDREN));
    assert!(!batch(vec![node(1)]).valid(&query));
    assert!(
        !batch(vec![
            inventory.clone(),
            tab(2, "ToggleInventory", true, true)
        ])
        .valid(&query)
    );
    assert!(!batch(vec![tab(1, "ToggleInventory", true, true), spells.clone()]).valid(&query));
    let mut other = spells;
    other.tab.as_mut().unwrap().actor = [43; 16];
    assert!(!batch(vec![inventory.clone(), other]).valid(&query));
    let transitioning = batch(vec![inventory, tab(2, "ToggleSpells", false, false)]);
    assert!(transitioning.valid(&query));
}

#[test]
fn find_filters_are_exact_bounded_utf8_and_checked_before_dispatch() {
    let query = UiQuery::Find(UiFind::new("A", "é", "").unwrap());
    let mut encoded = query.encode().unwrap();
    assert_eq!(encoded, [3, 1, b'A', 2, 0xc3, 0xa9, 0]);
    assert_eq!(UiQuery::decode(&encoded), Some(query));
    for n in 0..encoded.len() {
        assert_eq!(UiQuery::decode(&encoded[..n]), None);
    }
    encoded[4] = 0xff;
    assert_eq!(UiQuery::decode(&encoded), None);
    encoded[4] = 0xc3;
    encoded.push(0);
    assert_eq!(UiQuery::decode(&encoded), None);
    assert_eq!(UiQuery::decode(&[3, 0, 1, 0, 0]), None);
    assert_eq!(UiQuery::decode(&[3, 1, b'A', 0, 0]), None);
    assert_eq!(UiFind::new("", "", ""), Err(Error::Invalid));
    for bad in ["a\0b", &"é".repeat(128)] {
        assert_eq!(UiFind::new(bad, "name", ""), Err(Error::Invalid));
        assert_eq!(UiFind::new("", bad, ""), Err(Error::Invalid));
        assert_eq!(UiFind::new("", "", bad), Err(Error::Invalid));
    }
}

#[test]
fn search_requires_coverage_for_absence_or_uniqueness_and_keeps_hidden_matches() {
    let query = UiQuery::Find(UiFind::new("Page", "同名", "").unwrap());
    let mut found = batch(vec![]);
    assert_eq!(found.unique(), Ok(None));
    for count in 0..=2 {
        found.complete = false;
        let bytes = encode_ui(&query, Ok(found.clone()));
        assert_eq!(decode_ui(&query, &bytes), Ok(found.clone()));
        for (page, name, role) in [
            ("page", "同名", ""),
            ("Page", "Other", ""),
            ("Page", "同名", "text"),
        ] {
            let other = UiQuery::Find(UiFind::new(page, name, role).unwrap());
            assert_eq!(decode_ui(&other, &bytes), Err(Error::Internal));
        }
        if count == 2 {
            assert_eq!(found.unique(), Err(Error::Ambiguous));
            found.complete = true;
            assert_eq!(found.unique(), Err(Error::Ambiguous));
            break;
        }
        assert_eq!(found.unique(), Err(Error::Capacity));
        found.complete = true;
        assert_eq!(found.unique(), Ok(found.nodes.first()));
        found.nodes.push(UiNode {
            visible: Some(count == 1),
            ..node(count + 1)
        });
    }
    found.nodes[1].key.generation -= 1;
    assert!(!found.valid(&query));
    found.nodes.pop();
    found.nodes[0].name = None;
    assert!(!found.valid(&query));
    let by_role = UiQuery::Find(UiFind::new("", "", "text").unwrap());
    assert!(!found.valid(&by_role));
    found.nodes[0].role = Some("text".into());
    assert!(found.valid(&by_role));
    found.next = Some(1);
    found.complete = false;
    assert!(!found.valid(&by_role));
}

#[test]
fn max_search_reply_fits_even_with_the_complete_filter_echo() {
    let field = "x".repeat(UI_MAX_TEXT);
    let query = UiQuery::Find(UiFind::new(&field, &field, &field).unwrap());
    let input = query.encode().unwrap();
    assert_eq!(input.len(), 769);
    assert_eq!(UiQuery::decode(&input).as_ref(), Some(&query));
    let mut page = batch(
        (1..=UI_FIND_MAX_MATCHES as u64)
            .map(|id| UiNode {
                role: Some(field.clone()),
                type_name: Some(field.clone()),
                name: Some(field.clone()),
                ..node(id)
            })
            .collect(),
    );
    let bytes = encode_ui(&query, Ok(page.clone()));
    assert!(bytes.len() <= UI_MAX_BYTES);
    assert_eq!(decode_ui(&query, &bytes), Ok(page.clone()));
    for row in &mut page.nodes {
        row.type_name = None;
    }
    page.nodes.push(UiNode {
        key: UiKey { id: 100, ..ROOT },
        ..page.nodes[0].clone()
    });
    assert!(!page.valid(&query));
}

#[test]
fn named_requires_coverage_but_two_matches_always_prove_ambiguity() {
    let mut page = batch(vec![]);
    assert_eq!(page.named(""), Err(Error::Invalid));
    assert_eq!(page.named("Other"), Ok(None));
    page.nodes.push(node(1));
    page.nodes.push(UiNode {
        name: Some(String::new()),
        ..node(2)
    });
    assert_eq!(page.named("同名"), Ok(Some(&page.nodes[0])));
    assert_eq!(page.named("Other"), Ok(None));
    page.nodes.push(UiNode {
        name: Some("Other".into()),
        ..node(3)
    });
    assert_eq!(page.named("other"), Ok(None));
    page.complete = false;
    assert_eq!(page.named("同名"), Err(Error::Capacity));
    assert_eq!(page.named("Missing"), Err(Error::Capacity));
    page.complete = true;
    page.nodes[1].name = None;
    assert_eq!(page.named("同名"), Err(Error::Unavailable));
    assert_eq!(page.named("Missing"), Err(Error::Unavailable));
    page.nodes.push(node(4));
    assert_eq!(page.named("同名"), Err(Error::Ambiguous));
    page.complete = false;
    page.next = Some(4);
    assert_eq!(page.named("同名"), Err(Error::Ambiguous));
}

#[test]
fn same_name_hidden_by_ancestor_and_distinct_missing_properties() {
    let first = node(ROOT.id + 1);
    let second = UiNode {
        visibility: Some(UiVisibility::Collapsed),
        enabled: Some(false),
        children: None,
        ..node(ROOT.id + 2)
    };
    let page = batch(vec![first.clone(), second.clone()]);
    let bytes = encode_ui(&CHILDREN, Ok(page.clone()));
    assert_eq!(decode_ui(&CHILDREN, &bytes), Ok(page));
    let read = UiQuery::Read { key: first.key };
    let mut reply = batch(vec![first.clone()]);
    let bytes = encode_ui(&read, Ok(reply.clone()));
    assert_eq!(decode_ui(&read, &bytes), Ok(reply.clone()));
    assert_eq!(
        decode_ui(&UiQuery::Read { key: second.key }, &bytes),
        Err(Error::Internal)
    );
    reply.nodes[0].visibility = Some(UiVisibility::Hidden);
    reply.nodes[0].visible = Some(true);
    assert!(!reply.valid(&read));
    assert!(!batch(vec![first.clone(), first]).valid(&CHILDREN));
}

#[test]
fn even_empty_pages_are_bound_to_the_entire_query() {
    for complete in [true, false] {
        let page = UiBatch {
            complete,
            ..batch(vec![])
        };
        let bytes = encode_ui(&CHILDREN, Ok(page.clone()));
        assert_eq!(decode_ui(&CHILDREN, &bytes), Ok(page));
        for query in [
            UiQuery::Surfaces,
            UiQuery::Read { key: ROOT },
            UiQuery::Children {
                key: ROOT,
                offset: 1,
            },
            UiQuery::Children {
                key: UiKey {
                    generation: ROOT.generation - 1,
                    ..ROOT
                },
                offset: 0,
            },
            UiQuery::Children {
                key: UiKey {
                    id: ROOT.id + 1,
                    ..ROOT
                },
                offset: 0,
            },
            UiQuery::Children {
                key: UiKey { player: 1, ..ROOT },
                offset: 0,
            },
        ] {
            assert_eq!(decode_ui(&query, &bytes), Err(Error::Internal));
        }
    }
    let mut page = batch(vec![node(1)]);
    for key in [
        UiKey {
            generation: 1,
            ..ROOT
        },
        UiKey {
            id: ROOT.id + 1,
            ..ROOT
        },
        UiKey { player: 1, ..ROOT },
    ] {
        assert!(!page.valid(&UiQuery::Children { key, offset: 0 }));
    }
    page.next = Some(1);
    assert!(!page.valid(&CHILDREN));
    page.complete = false;
    assert!(page.valid(&CHILDREN));
    assert!(!page.valid(&UiQuery::Children {
        key: ROOT,
        offset: 1
    }));
    page.nodes[0].key.player = 2;
    assert!(!page.valid(&CHILDREN));
}

#[test]
fn reject_incomplete_frames_invalid_flags_bad_utf8_and_extra_rows() {
    let query = UiQuery::Surfaces;
    let mut bytes = encode_ui(&query, Ok(batch(vec![node(ROOT.id)])));
    for len in 0..bytes.len() {
        assert_eq!(decode_ui(&query, &bytes[..len]), Err(Error::Internal));
    }
    let row = 2 + Header::SIZE;
    let state = row + UiKey::SIZE;
    for (index, value) in [
        (row - 2, 2),
        (row - 1, 65),
        (state + 12, 4),
        (state + 13, 3),
        (state + 14, 3),
        (state + 17, 255),
    ] {
        let mut invalid = bytes.clone();
        invalid[index] = value;
        assert_eq!(decode_ui(&query, &invalid), Err(Error::Internal));
    }
    bytes.push(0);
    assert_eq!(decode_ui(&query, &bytes), Err(Error::Internal));
}

#[test]
fn maximum_page_fits_the_transport_and_limits_are_enforced_before_encoding() {
    let mut page = batch(
        (1..=UI_MAX_NODES as u64)
            .map(|id| UiNode {
                name: Some("a".repeat(UI_TEXT_BUDGET / UI_MAX_NODES)),
                ..node(id)
            })
            .collect(),
    );
    let bytes = encode_ui(&CHILDREN, Ok(page.clone()));
    assert_eq!(bytes.len(), UI_MAX_BYTES);
    assert_eq!(decode_ui(&CHILDREN, &bytes), Ok(page.clone()));
    page.nodes[0].role = Some("x".into());
    assert_eq!(
        encode_ui(&CHILDREN, Ok(page.clone())),
        [Error::Internal as u8]
    );
    page.nodes[0].name = None;
    page.nodes.push(node(200));
    assert!(!page.valid(&CHILDREN));
    page.nodes.truncate(1);
    page.nodes[0].name = Some("a".repeat(UI_MAX_TEXT));
    assert!(page.valid(&CHILDREN));
    page.nodes[0].name.as_mut().unwrap().push('x');
    assert!(!page.valid(&CHILDREN));
}

#[cfg(feature = "guest")]
#[test]
fn guest_uses_one_request_per_call_and_propagates_pending_or_stale() {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };
    #[derive(Clone, Copy)]
    struct Wire<'a>(&'a std::cell::Cell<usize>);
    impl guest::Transport for Wire<'_> {
        async fn request(self, opcode: u32, input: &[u8]) -> Result<Vec<u8>, Error> {
            assert_eq!(opcode, INAPI_UI);
            let i = self.0.replace(self.0.get() + 1);
            let (expected, result) = match i {
                0 => (UiQuery::Surfaces, Err(Error::Busy)),
                1 => (UiQuery::Surfaces, Ok(batch(vec![node(ROOT.id)]))),
                2 => (CHILDREN, Ok(batch(vec![node(1)]))),
                3 => (UiQuery::Read { key: node(1).key }, Err(Error::Stale)),
                4 => (
                    UiQuery::Find(UiFind::new("", "同名", "").unwrap()),
                    Ok(batch(vec![node(2)])),
                ),
                5 => (
                    UiQuery::Tabs { panel: ROOT },
                    Ok(batch(vec![tab(2, "ToggleSpells", false, false)])),
                ),
                6 => (items::PAGE, Ok(items::observation(1))),
                7 => (items::READ, Err(Error::Stale)),
                _ => panic!("unsolicited request"),
            };
            assert_eq!(UiQuery::decode(input).as_ref(), Some(&expected));
            Ok(encode_ui(&expected, result))
        }
    }
    let calls = std::cell::Cell::new(0);
    let ui = guest::Game(Wire(&calls)).ui();
    let task = async {
        assert_eq!(ui.surfaces().await, Err(Error::Busy));
        let root = ui.surfaces().await.unwrap().nodes[0].key;
        let child = ui.children(root, 0).await.unwrap().nodes[0].key;
        assert_eq!(ui.read(child).await, Err(Error::Stale));
        assert_eq!(ui.find("Page", "", "").await, Err(Error::Invalid));
        let matches = ui.find("", "同名", "").await.unwrap();
        assert_eq!(matches.unique().unwrap().unwrap().key, node(2).key);
        let tabs = ui.tabs(root).await.unwrap();
        assert_eq!(tabs.nodes, [tab(2, "ToggleSpells", false, false)]);
        let page = ui.items(root, 0, 0).await.unwrap().items.unwrap();
        assert_eq!(ui.item(page.rows[0].key).await, Err(Error::Stale));
        assert_eq!(
            ui.read(UiKey {
                generation: 0,
                ..child
            })
            .await,
            Err(Error::Invalid)
        );
    };
    assert!(matches!(
        pin!(task).poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(())
    ));
    assert_eq!(calls.get(), 8);
}
