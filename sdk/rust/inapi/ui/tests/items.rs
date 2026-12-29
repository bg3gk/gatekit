use super::*;

pub(super) const PAGE: UiQuery = UiQuery::Items {
    owner: ROOT,
    generation: 0,
    offset: 0,
};
const KEY: UiItemKey = UiItemKey {
    owner: ROOT,
    generation: ROOT.id + 1,
    index: 0,
    uuid: [1; 16],
};
pub(super) const READ: UiQuery = UiQuery::Item { key: KEY };

pub(super) fn observation(count: usize) -> UiBatch {
    UiBatch {
        items: Some(UiItems {
            owner: ROOT,
            generation: KEY.generation,
            source: UiItemSource::Inventory,
            scope: UiItemScope::Source,
            total: Some(count as u32),
            rows: (0..count)
                .map(|i| UiItem {
                    key: UiItemKey {
                        index: i as u32,
                        uuid: [i as u8 + 1; 16],
                        ..KEY
                    },
                    count: u32::MAX,
                    slot: Some(u32::MAX - i as u32),
                    visual: UiItemVisual::Present(Some(ROOT.id + i as u64)),
                    viewport: UiViewport::Unknown,
                })
                .collect(),
        }),
        ..batch(vec![])
    }
}

#[test]
fn item_frames_preserve_exact_ids_and_reject_truncation_and_mismatched_echo() {
    for query in [PAGE, READ] {
        let mut request = query.encode().unwrap();
        assert!(UiQuery::accepts_len(request.len()));
        assert_eq!(UiQuery::decode(&request).as_ref(), Some(&query));
        for n in 0..request.len() {
            assert_eq!(UiQuery::decode(&request[..n]), None);
        }
        request.push(0);
        assert_eq!(UiQuery::decode(&request), None);
        let page = observation(1);
        let mut bytes = encode_ui(&query, Ok(page.clone()));
        assert_eq!(decode_ui(&query, &bytes), Ok(page));
        for n in 0..bytes.len() {
            assert_eq!(decode_ui(&query, &bytes[..n]), Err(Error::Internal));
        }
        for other in [
            UiQuery::Item {
                key: UiItemKey {
                    owner: UiKey { player: 1, ..ROOT },
                    ..KEY
                },
            },
            UiQuery::Item {
                key: UiItemKey {
                    owner: UiKey {
                        id: ROOT.id + 1,
                        ..ROOT
                    },
                    ..KEY
                },
            },
            UiQuery::Item {
                key: UiItemKey {
                    generation: ROOT.id,
                    ..KEY
                },
            },
            UiQuery::Item {
                key: UiItemKey { index: 1, ..KEY },
            },
            UiQuery::Item {
                key: UiItemKey {
                    uuid: [2; 16],
                    ..KEY
                },
            },
            UiQuery::Items {
                owner: ROOT,
                generation: KEY.generation,
                offset: 0,
            },
            UiQuery::Items {
                owner: ROOT,
                generation: 0,
                offset: 1,
            },
        ] {
            assert_eq!(decode_ui(&other, &bytes), Err(Error::Internal));
        }
        bytes.push(0);
        assert_eq!(decode_ui(&query, &bytes), Err(Error::Internal));
    }
    for key in [
        UiItemKey {
            uuid: [0; 16],
            ..KEY
        },
        UiItemKey {
            generation: 0,
            ..KEY
        },
        UiItemKey {
            owner: UiKey { id: 0, ..ROOT },
            ..KEY
        },
    ] {
        assert_eq!(UiQuery::Item { key }.encode(), Err(Error::Invalid));
    }
}

#[test]
fn item_page_is_bounded_and_requires_contiguous_unique_bindings() {
    let page = observation(UI_MAX_ITEMS);
    let bytes = encode_ui(&PAGE, Ok(page.clone()));
    assert!(bytes.len() <= UI_MAX_BYTES);
    assert_eq!(decode_ui(&PAGE, &bytes), Ok(page.clone()));
    assert!(!observation(UI_MAX_ITEMS + 1).valid(&PAGE));
    assert!(!page.valid(&READ));
    assert!(!page.valid(&CHILDREN));
    assert!(!batch(vec![]).valid(&PAGE));
    assert_eq!(page.unique(), Err(Error::Invalid));
    assert_eq!(page.named("item"), Err(Error::Invalid));
    let mut mixed = page.clone();
    mixed.nodes.push(node(1));
    assert!(!mixed.valid(&PAGE));
    let first = page.items.as_ref().unwrap().rows[0];
    let second = page.items.as_ref().unwrap().rows[1];
    for row in [
        UiItem {
            key: UiItemKey {
                uuid: first.key.uuid,
                ..second.key
            },
            ..second
        },
        UiItem {
            key: UiItemKey {
                generation: 1,
                ..second.key
            },
            ..second
        },
        UiItem {
            key: UiItemKey {
                index: 2,
                ..second.key
            },
            ..second
        },
        UiItem {
            key: UiItemKey {
                owner: UiKey {
                    generation: 1,
                    ..ROOT
                },
                ..second.key
            },
            ..second
        },
        UiItem {
            visual: first.visual,
            ..second
        },
        UiItem {
            visual: UiItemVisual::Present(Some(0)),
            ..second
        },
    ] {
        let mut invalid = page.clone();
        invalid.items.as_mut().unwrap().rows[1] = row;
        assert_eq!(encode_ui(&PAGE, Ok(invalid)), [Error::Internal as u8]);
    }
}

#[test]
fn absence_and_unknown_coverage_are_distinct_and_bound_to_the_collection() {
    let mut empty = observation(0);
    assert_eq!(
        decode_ui(&PAGE, &encode_ui(&PAGE, Ok(empty.clone()))),
        Ok(empty.clone())
    );
    assert!(!empty.valid(&READ));
    empty.items.as_mut().unwrap().source = UiItemSource::Unknown;
    empty.items.as_mut().unwrap().scope = UiItemScope::Unknown;
    empty.items.as_mut().unwrap().total = None;
    assert!(!empty.valid(&PAGE));
    empty.complete = false;
    assert_eq!(
        decode_ui(&PAGE, &encode_ui(&PAGE, Ok(empty.clone()))),
        Ok(empty)
    );
    let mut partial = observation(1);
    partial.items.as_mut().unwrap().total = Some(2);
    assert!(!partial.valid(&PAGE));
    assert!(partial.valid(&READ));
    partial.complete = false;
    assert!(!partial.valid(&READ));
    assert!(partial.valid(&PAGE));
    partial.next = Some(2);
    assert!(!partial.valid(&PAGE));
    partial.next = Some(1);
    assert!(partial.valid(&PAGE));
    let mut last = observation(1);
    let page = last.items.as_mut().unwrap();
    page.total = Some(2);
    page.rows[0].key.index = 1;
    page.scope = UiItemScope::View;
    for generation in [0, KEY.generation, KEY.generation + 1] {
        let query = UiQuery::Items {
            owner: ROOT,
            generation,
            offset: 1,
        };
        assert_eq!(last.valid(&query), generation != KEY.generation + 1);
    }
    assert!(!last.valid(&UiQuery::Items {
        owner: ROOT,
        generation: 0,
        offset: u32::MAX
    }));
}

#[test]
fn viewport_requires_a_bound_container_and_does_not_infer_full_visibility() {
    for query in [PAGE, READ] {
        for viewport in [
            UiViewport::Unknown,
            UiViewport::Outside,
            UiViewport::Partial,
            UiViewport::Inside,
            UiViewport::Hidden,
        ] {
            for visual in [
                UiItemVisual::Unknown,
                UiItemVisual::Unrealized,
                UiItemVisual::Present(None),
                UiItemVisual::Present(Some(u64::MAX)),
            ] {
                let mut batch = observation(1);
                let row = &mut batch.items.as_mut().unwrap().rows[0];
                row.visual = visual;
                row.viewport = viewport;
                let bytes = encode_ui(&query, Ok(batch.clone()));
                if viewport != UiViewport::Unknown && !matches!(visual, UiItemVisual::Present(_)) {
                    assert_eq!(bytes, [Error::Internal as u8]);
                    continue;
                }
                assert_eq!(decode_ui(&query, &bytes), Ok(batch));
                let mut invalid = bytes;
                let tag = invalid.len() - 10;
                invalid[tag] = 5;
                assert_eq!(decode_ui(&query, &invalid), Err(Error::Internal));
                if !matches!(visual, UiItemVisual::Present(_)) {
                    invalid[tag] = 3;
                    assert_eq!(decode_ui(&query, &invalid), Err(Error::Internal));
                }
            }
        }
    }
}

#[test]
fn container_rebinding_never_supplies_the_identity_of_a_model_row() {
    let mut page = observation(2);
    let rows = &mut page.items.as_mut().unwrap().rows;
    rows[1].visual = rows[0].visual;
    rows[0].visual = UiItemVisual::Unrealized;
    rows[0].slot = None;
    assert_eq!(
        decode_ui(&PAGE, &encode_ui(&PAGE, Ok(page.clone()))),
        Ok(page.clone())
    );
    let mut wrong = page.clone();
    wrong.items.as_mut().unwrap().rows.remove(0);
    assert!(!wrong.valid(&READ));
    wrong.items.as_mut().unwrap().rows[0].key.index = 0;
    assert!(!wrong.valid(&READ));
    page.items.as_mut().unwrap().rows.truncate(1);
    for visual in [
        UiItemVisual::Unrealized,
        UiItemVisual::Present(None),
        UiItemVisual::Unknown,
    ] {
        page.items.as_mut().unwrap().rows[0].visual = visual;
        let bytes = encode_ui(&READ, Ok(page.clone()));
        assert_eq!(decode_ui(&READ, &bytes), Ok(page.clone()));
        let mut invalid = bytes;
        let tag = invalid.len() - 9;
        invalid[tag] = 3;
        assert_eq!(decode_ui(&READ, &invalid), Err(Error::Internal));
    }
}
