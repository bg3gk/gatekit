use super::*;

#[test]
fn exact_field_reads_keep_empty_unknown_and_entered_text_distinct() {
    for class in ["TextBox", "ls.LSTextBox"] {
        let mut row = UiNode {
            type_name: Some(class.into()),
            role: Some("textbox".into()),
            ..node(2)
        };
        let query = UiQuery::Read { key: row.key };
        for value in [
            None,
            Some(""),
            Some("  鍵  "),
            Some(&"x".repeat(UI_MAX_TEXT)),
        ] {
            row.field = value.map(str::to_owned);
            let page = batch(vec![row.clone()]);
            let bytes = encode_ui(&query, Ok(page.clone()));
            assert_eq!(decode_ui(&query, &bytes), Ok(page));
            assert_eq!(
                decode_ui(&query, &bytes[..bytes.len() - 1]),
                Err(Error::Internal)
            );
        }
        assert!(!batch(vec![row.clone()]).valid(&CHILDREN));
        for bad in ["a\0b", &"é".repeat(UI_MAX_TEXT / 2 + 1)] {
            row.field = Some(bad.into());
            assert!(!batch(vec![row.clone()]).valid(&query));
        }
    }
}

#[test]
fn a_textbox_role_cannot_authorize_other_controls_or_surface_roots() {
    let mut row = UiNode {
        type_name: Some("ls.LSPasswordBox".into()),
        role: Some("textbox".into()),
        field: Some("sample".into()),
        ..node(2)
    };
    let query = UiQuery::Read { key: row.key };
    assert!(!batch(vec![row.clone()]).valid(&query));
    row.type_name = Some("TextBox".into());
    row.parent = None;
    assert!(!batch(vec![row]).valid(&query));
}

const SLOT: UiQuery = UiQuery::Slot {
    owner: ROOT,
    bar: 1,
    index: 3,
};

fn assignment() -> UiBatch {
    UiBatch {
        slot: Some(UiSlot {
            actor: [9; 16],
            bar: 1,
            index: 3,
            action: 7,
            prototype: "Target_Test".into(),
            tooltip: None,
        }),
        ..batch(Vec::new())
    }
}

#[test]
fn slot_reads_bind_the_owner_bar_and_position_with_or_without_a_tooltip() {
    let mut request = SLOT.encode().unwrap();
    assert!(UiQuery::accepts_len(request.len()));
    assert_eq!(UiQuery::decode(&request), Some(SLOT));
    for len in 0..request.len() {
        assert_eq!(UiQuery::decode(&request[..len]), None);
    }
    request.push(0);
    assert_eq!(UiQuery::decode(&request), None);
    let mut page = assignment();
    assert_eq!(page.named("Target_Test"), Err(Error::Invalid));
    assert_eq!(page.unique(), Err(Error::Invalid));
    for tooltip in [
        None,
        Some("Test\nRange 9 m".into()),
        Some("é".repeat(UI_TOOLTIP_BYTES / 2)),
    ] {
        page.slot.as_mut().unwrap().tooltip = tooltip;
        let bytes = encode_ui(&SLOT, Ok(page.clone()));
        assert!(bytes.len() <= UI_MAX_BYTES);
        assert_eq!(decode_ui(&SLOT, &bytes), Ok(page.clone()));
        for (owner, bar, index) in [
            (
                UiKey {
                    generation: 1,
                    ..ROOT
                },
                1,
                3,
            ),
            (ROOT, 2, 3),
            (ROOT, 1, 4),
        ] {
            let other = UiQuery::Slot { owner, bar, index };
            assert_eq!(decode_ui(&other, &bytes), Err(Error::Internal));
        }
    }
}

#[test]
fn incomplete_or_mixed_slot_replies_never_become_assignments() {
    let mut page = assignment();
    page.complete = false;
    assert!(!page.valid(&SLOT));
    page.complete = true;
    page.nodes.push(node(2));
    assert!(!page.valid(&SLOT));
    page.nodes.clear();
    for bad in ["", " \n", "a\0b", &"x".repeat(UI_TOOLTIP_BYTES + 1)] {
        page.slot.as_mut().unwrap().tooltip = Some(bad.into());
        assert!(!page.valid(&SLOT));
    }
    let mut bytes = encode_ui(&SLOT, Ok(assignment()));
    for len in 0..bytes.len() {
        assert_eq!(decode_ui(&SLOT, &bytes[..len]), Err(Error::Internal));
    }
    bytes.push(0);
    assert_eq!(decode_ui(&SLOT, &bytes), Err(Error::Internal));
}
