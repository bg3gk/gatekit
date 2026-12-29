use super::*;

const HERO: Controlled = Controlled {
    world: (1 << 53) + 1,
    player: 7,
    uuid: [1; 16],
    instance: u64::MAX,
    revision: 33,
    age_micros: 500,
};

fn sample(total: u32) -> Summary {
    let rows = (0..total.min(SUMMARY_LIMIT as u32))
        .map(|n| Found {
            kind: CONTAINER,
            instance: HERO.instance - 1 - u64::from(n),
            uuid: [2 + n as u8; 16],
            x: n as f32,
            y: 0.0,
            z: 0.0,
        })
        .collect();
    Summary {
        sections: vec![],
        sections_error: None,
        world: HERO.world,
        hero: Ok(HERO),
        health: Ok(Health {
            current: 0,
            maximum: 12,
            revision: HERO.revision,
            age_micros: HERO.age_micros,
        }),
        position: Ok(Position {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            revision: HERO.revision,
            age_micros: HERO.age_micros,
        }),
        nearby: Ok(SummaryNearby {
            revision: 32,
            age_micros: 250,
            total,
            rows,
        }),
    }
}

#[test]
fn exact_targets_survive_truncation_and_empty_is_successful() {
    assert_eq!(BASE_SIZE, 433);
    for total in [0, 1, 8, 9, MAX_ROWS as u32] {
        let bytes = encode_summary(Ok(sample(total)));
        let expected = SUMMARY_LIMIT.min(total as usize);
        assert_eq!(bytes.len(), 137 + expected * Found::SIZE);
        let summary = decode_summary(&bytes).unwrap();
        assert_eq!(summary, sample(total));
        assert_eq!(summary.hero.unwrap().target(), HERO.target());
        assert_eq!(summary.nearby.as_ref().unwrap().truncated(), total > 8);
        assert!(
            summary
                .to_string()
                .contains(&format!("{expected} of {total}"))
        );
        assert!(summary.to_string().contains("HP 0/12"));
        let targets = summary.containers().unwrap();
        assert_eq!(targets.len(), expected);
        for (n, target) in targets.iter().enumerate() {
            assert_eq!(target.world, HERO.world);
            assert_eq!(target.instance, HERO.instance - 1 - n as u64);
        }
    }
    let mut mixed = sample(3);
    let rows = &mut mixed.nearby.as_mut().unwrap().rows;
    rows[0].kind = CHARACTER;
    rows[1].uuid = [0; 16];
    let only = rows[2].target(HERO.world);
    let summary = decode_summary(&encode_summary(Ok(mixed))).unwrap();
    assert_eq!(summary.containers().unwrap(), [only]);
}

#[test]
fn errors_preserve_scope() {
    for error in [
        Error::NoWorld,
        Error::Stale,
        Error::Unavailable,
        Error::Internal,
    ] {
        let bytes = encode_summary(Err(error));
        assert_eq!(bytes, [error as u8]);
        assert_eq!(decode_summary(&bytes), Err(error));
    }
    let mut partial = sample(1);
    partial.health = Err(Error::Changed);
    let recovered = decode_summary(&encode_summary(Ok(partial))).unwrap();
    assert_eq!(recovered.health, Err(Error::Changed));
    assert!(recovered.to_string().contains("HP Changed"));
    assert_eq!(recovered.containers().unwrap().len(), 1);
    let mut partial = sample(0);
    partial.nearby = Err(Error::Capacity);
    let bytes = encode_summary(Ok(partial));
    assert_eq!(bytes.len(), 117);
    assert_eq!(
        decode_summary(&bytes).unwrap().containers(),
        Err(Error::Capacity)
    );
    let missing = Summary {
        sections: vec![],
        sections_error: None,
        world: HERO.world,
        hero: Err(Error::Ambiguous),
        health: Err(Error::Ambiguous),
        position: Err(Error::Ambiguous),
        nearby: Err(Error::Ambiguous),
    };
    let reply = decode_summary(&encode_summary(Ok(missing))).unwrap();
    assert!(reply.to_string().contains("Controlled character Ambiguous"));
    assert_eq!(reply.containers(), Err(Error::Ambiguous));
}

#[test]
fn malformed_envelopes_and_mixed_observations_are_internal_errors() {
    let mut bytes = encode_summary(Ok(sample(2)));
    for n in 0..bytes.len() {
        assert_eq!(decode_summary(&bytes[..n]), Err(Error::Internal));
    }
    bytes.push(0);
    assert_eq!(decode_summary(&bytes), Err(Error::Internal));
    for change in [
        (|s: &mut Summary| s.world += 1) as fn(&mut Summary),
        |s| s.health.as_mut().unwrap().revision += 1,
        |s| s.nearby.as_mut().unwrap().total = 1,
        |s| s.health = Err(Error::Locked),
        |s| s.hero = Err(Error::Ambiguous),
        |s| s.position = Err(Error::Changed),
        |s| s.nearby.as_mut().unwrap().rows[0].x = SUMMARY_RADIUS + 1.0,
        |s| s.nearby.as_mut().unwrap().rows[0].instance = HERO.instance,
        |s| s.nearby.as_mut().unwrap().rows[1].instance = HERO.instance - 1,
    ] {
        let mut reply = sample(2);
        change(&mut reply);
        assert_eq!(
            decode_summary(&encode_summary(Ok(reply))),
            Err(Error::Internal)
        );
    }
}

crate::summary_section! {
    mod badges {
        operation: "sample/guild/badges", generation: 1, policy: Fair,
        description: "Badge identifiers and debt.", response Count { ids: [u64; 2], debt: i64 },
    }
}

fn publication(generation: u32) -> SummarySection {
    let mut schema = badges::SECTION.schema();
    schema.generation = generation;
    let count = badges::Count {
        ids: [1 << 53, (1 << 53) + 1],
        debt: i64::MIN,
    };
    let mut bytes = vec![0; badges::Count::SIZE];
    count.encode(&mut bytes).unwrap();
    assert_eq!(badges::Count::decode(&bytes), Some(count));
    assert_eq!(badges::KEY, "sample/guild/badges\t1");
    SummarySection {
        schema,
        token: u64::MAX,
        revision: u64::MAX - 1,
        age_micros: 5,
        value: Ok(bytes),
    }
}

#[test]
fn addressed_elements_keep_precision_and_check_the_complete_record() {
    let mut row = publication(1);
    assert_eq!(row.element(0, 1), Ok("9007199254740993".into()));
    assert_eq!(row.element(1, 0), Ok(i64::MIN.to_string()));
    assert_eq!(row.element(0, 2), Err(Error::Invalid));
    assert_eq!(row.element(1, 1), Err(Error::Invalid));
    assert_eq!(row.element(2, 0), Err(Error::Invalid));
    row.value.as_mut().unwrap().pop();
    assert_eq!(row.element(0, 0), Err(Error::Internal));
    row.value = Err(Error::Busy);
    assert_eq!(row.element(0, 0), Err(Error::Busy));
}

#[test]
fn typed_and_unknown_sections_keep_precision_and_fail_locally() {
    let mut summary = sample(2);
    assert_eq!(
        badges::SECTION.read_summary(&summary),
        Err(Error::Unavailable)
    );
    summary.sections.push(publication(2));
    assert_eq!(badges::SECTION.read_summary(&summary), Err(Error::Conflict));
    summary.sections.push(publication(1));
    let original = encode_summary(Ok(summary));
    let mut decoded = decode_summary(&original).unwrap();
    let count = badges::SECTION.read_summary(&decoded).unwrap();
    assert_eq!(count.ids, [1 << 53, (1 << 53) + 1]);
    assert_eq!(count.debt, i64::MIN);
    assert_eq!(
        decoded.sections[0].fields().unwrap()[0].1,
        ["9007199254740992", "9007199254740993"]
    );
    assert!(decoded.to_string().contains(&i64::MIN.to_string()));
    assert!(
        badges::SECTION
            .stage_summary(HERO.target(), Ok(count))
            .is_ok()
    );
    assert!(
        badges::SECTION
            .stage_summary(HERO.target(), Err(Error::Unavailable))
            .is_ok()
    );
    assert!(matches!(
        badges::SECTION.stage_summary(HERO.target(), Err(Error::Busy)),
        Err(Error::Invalid)
    ));
    decoded.sections[1].schema.response[1].scalar = "u64".into();
    assert_eq!(badges::SECTION.read_summary(&decoded), Err(Error::Conflict));
    let mut damaged = original.clone();
    let start = encode_summary(Ok(sample(2))).len() + 2;
    damaged[start + 2..start + 4].fill(0);
    let partial = decode_summary(&damaged).unwrap();
    assert_eq!(partial.sections_error, Some(Error::Internal));
    assert_eq!(badges::SECTION.read_summary(&partial), Ok(count));
    assert_eq!(partial.hero, Ok(HERO));
    let mut bad_value = original;
    let status = bad_value.len() - badges::Count::SIZE - 1;
    bad_value[status] = 255;
    let partial = decode_summary(&bad_value).unwrap();
    assert_eq!(badges::SECTION.read_summary(&partial), Err(Error::Internal));
    assert_eq!(partial.sections[0], publication(2));
    assert_eq!(partial.nearby, sample(2).nearby);
}

fn maximum_row(generation: u32) -> SummarySection {
    let mut row = publication(generation);
    row.token -= u64::from(generation);
    row.schema.operation = format!("sample/guild/{}", "界".repeat(40));
    row.schema.response.truncate(1);
    row.schema.response[0].count = SUMMARY_VALUE / 8;
    row.value = Ok(vec![0; SUMMARY_VALUE]);
    let padding = SUMMARY_SCHEMA - row.schema.encode().unwrap().len();
    row.schema.description.push_str(&"x".repeat(padding));
    row
}

#[test]
fn maximum_summary_fits_the_native_contract_and_reports_overflow() {
    let mut full = sample(8);
    full.sections = (1..=SUMMARY_SECTIONS as u32 + 1).map(maximum_row).collect();
    let bytes = encode_summary(Ok(full));
    assert_eq!(bytes.len(), SUMMARY_SIZE);
    assert_eq!(SUMMARY_SIZE, 3103);
    let partial = decode_summary(&bytes).unwrap();
    assert_eq!(partial.sections_error, Some(Error::Capacity));
    assert_eq!(partial.sections.len(), SUMMARY_SECTIONS);
    assert!(partial.to_string().len() < 2048);
    assert_eq!(partial.sections[0].fields().unwrap()[0].1, ["0"; 16]);
}

#[test]
fn inspection_page_requires_exact_progress_and_intact_rows() {
    let after = SectionCursor {
        selection: (1 << 53) + 1,
        offset: 2,
    };
    let next = SectionCursor { offset: 4, ..after };
    let page = || SectionPage {
        sections: vec![maximum_row(3), maximum_row(4)],
        next: Some(next),
    };
    let mut bytes = Vec::new();
    page().append(&mut bytes).unwrap();
    assert_eq!(bytes.len(), SectionPage::MAX_BYTES);
    assert_eq!(SectionPage::parse(&bytes, Some(after)), Some(page()));
    for invalid in [
        None,
        Some(next),
        Some(SectionCursor {
            selection: after.selection + 1,
            ..after
        }),
        Some(SectionCursor { offset: 1, ..after }),
        Some(SectionCursor {
            offset: u32::MAX - 1,
            ..after
        }),
    ] {
        assert!(SectionPage::parse(&bytes, invalid).is_none());
    }
    for n in 0..bytes.len() {
        assert!(SectionPage::parse(&bytes[..n], Some(after)).is_none());
    }
    for index in [
        SectionCursor::SIZE,
        SectionCursor::SIZE + 1,
        SectionCursor::SIZE + 2,
        bytes.len() - SUMMARY_VALUE - 1,
    ] {
        let mut broken = bytes.clone();
        broken[index] = 255;
        assert!(SectionPage::parse(&broken, Some(after)).is_none());
    }
    for edit in [
        |p: &mut SectionPage| p.sections[1].token = p.sections[0].token,
        |p: &mut SectionPage| p.sections[1].schema.generation = p.sections[0].schema.generation,
        |p: &mut SectionPage| p.sections[1].value = Err(Error::Locked),
    ] {
        let mut duplicate = page();
        edit(&mut duplicate);
        let mut bytes = Vec::new();
        duplicate.append(&mut bytes).unwrap();
        assert!(SectionPage::parse(&bytes, Some(after)).is_none());
    }
    let mut empty = Vec::new();
    SectionPage {
        sections: vec![],
        next: None,
    }
    .append(&mut empty)
    .unwrap();
    assert!(
        SectionPage::parse(&empty, None)
            .unwrap()
            .sections
            .is_empty()
    );
    assert!(SectionPage::parse(&empty, Some(after)).is_none());
}

#[test]
#[cfg(feature = "guest")]
fn guest_reads_once_then_reuses_the_exact_target() {
    use std::{
        cell::Cell,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    #[derive(Clone, Copy)]
    struct Wire<'a>(&'a Cell<u8>);
    impl guest::Transport for Wire<'_> {
        async fn request(self, key: u32, input: &[u8]) -> Result<Vec<u8>, Error> {
            let index = self.0.get();
            self.0.set(index + 1);
            match index {
                0 => {
                    assert_eq!(key, INAPI_SUMMARY);
                    assert!(input.is_empty());
                    Ok(encode_summary(Ok(sample(1))))
                }
                1 => {
                    assert_eq!(key, INAPI_CHARACTER_SNAPSHOT);
                    assert_eq!(Target::decode(input), Some(HERO.target()));
                    Ok(encode::<Snapshot>(Err(Error::Stale)))
                }
                _ => panic!("unexpected request"),
            }
        }
    }
    let count = Cell::new(0);
    let game = guest::Game(Wire(&count));
    let mut task = pin!(async {
        let summary = game.summary().await.unwrap();
        assert_eq!(count.get(), 1);
        game.snapshot(summary.hero.unwrap().target()).await
    });
    assert_eq!(
        task.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(Err(Error::Stale))
    );
    assert_eq!(count.get(), 2);
}
