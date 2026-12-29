use super::*;
use crate::research::inspector::extension_stream::{console, tests::source};

impl Delivery {
    /// Simulate a game-thread snapshot which already admitted the reader
    /// but has not yet returned to the publication boundary.
    pub(in crate::player::developer) fn hold(&mut self) -> impl FnOnce() + use<> {
        let task = &mut self.event.as_mut().unwrap().task;
        let result = Arc::get_mut(task).unwrap().result.take().unwrap();
        let retained = task.clone();
        move || retained.result.set(result).unwrap()
    }

    pub(in crate::player::developer) fn fixture(
        wake: &Wake,
        baseline: Result<(), String>,
    ) -> (Self, impl FnMut(u32) -> bool + use<>) {
        let reader = Reader::new("console", source(false), wake);
        let (feed, send) = ExtensionFeed::fixture(reader.task.ready.clone(), wake.clone());
        assert!(reader.task.feed.set(feed).is_ok());
        reader
            .task
            .result
            .set(baseline.map(|()| sample(0, 0)))
            .unwrap();
        (
            Self {
                event: Some(reader),
                watch: None,
            },
            send,
        )
    }
}

fn sample(position: u64, items: i32) -> ExtensionSample {
    ExtensionSample {
        cursor: position,
        call_id: if position == 0 {
            0
        } else {
            position + (1 << 53)
        },
        fact: 12u32.to_le_bytes().to_vec(),
        state: items.to_le_bytes().to_vec(),
    }
}

#[test]
fn delayed_snapshot_preserves_both_edges_and_never_queries_while_idle() {
    let wake = Wake::new().unwrap();
    let mut reader = Reader::new("console", source(true), &wake);
    let idle = |_: &Reader| panic!("read without a signal");
    let unexpected = |_: &Reader, _: &Wake| panic!("rearmed an inactive reader");
    assert!(!reader.collect(&wake, idle, unexpected));
    reader.task.result.set(Ok(sample(0, 0))).unwrap();
    for (p, items, event) in [
        (0, 0, "Snapshot"),
        (1, 12, ""),
        (2, 24, "Entered"),
        (3, 36, ""),
        (4, 19, "Left"),
    ] {
        let ready = reader.collect(
            &wake,
            |r| {
                assert_eq!(r.position.unwrap() + 1, p);
                Ok(sample(p, items))
            },
            |r, _| {
                assert_eq!(r.position, Some(p));
                if p < 4 {
                    r.task.ready.store(true, Ordering::Release);
                }
                Ok(())
            },
        );
        assert_eq!(ready, !event.is_empty());
        if ready {
            // A slow connection leaves the next entry in history.
            assert!(!reader.collect(&wake, idle, unexpected));
            let row = reader.pending.take().unwrap();
            assert_eq!(row["event"], event);
            assert_eq!(row["state"]["items"], items);
            assert_eq!(row["subscription"]["owner"], "example/shop");
            if p > 0 {
                assert_eq!(row["call_id"], sample(p, items).call_id.to_string());
            }
        }
    }
    assert!(!reader.collect(&wake, idle, unexpected));
    assert!(reader.advance(&sample(4, 24)).is_err());
    assert_eq!(reader.matched, Some(false));
    reader
        .advance(&ExtensionSample {
            cursor: 9,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(reader.position, Some(9));
    assert!(reader.pending.is_none());
}

#[test]
fn failed_initial_query_has_no_cursor_or_recoverable_history() {
    let wake = Wake::new().unwrap();
    let mut reader = Reader::new("developer", source(true), &wake);
    reader.task.result.set(Err("gap".into())).unwrap();
    assert!(reader.collect(&wake, |_| panic!(), |_, _| panic!()));
    let end = reader.pending.take().unwrap();
    assert_eq!(end["event"], "Ended");
    assert_eq!(end["reason"], "Initial query changed");
    assert!(end["position"].is_null());
    assert!(end.get("state").is_none());
}

#[test]
fn late_truth_then_gap_requires_a_new_baseline() {
    let wake = Wake::new().unwrap();
    let mut reader = Reader::new("developer", source(true), &wake);
    reader.task.result.set(Ok(sample(0, 20))).unwrap();
    assert!(reader.collect(&wake, |_| panic!(), |_, _| Ok(())));
    let baseline = reader.pending.take().unwrap();
    assert_eq!(baseline["event"], "Snapshot");
    assert_eq!(baseline["matched"], true);
    reader.task.ready.store(true, Ordering::Release);
    assert!(reader.collect(&wake, |_| Err("gap".into()), |_, _| panic!()));
    let mut delivery = Delivery {
        watch: Some(reader),
        ..Default::default()
    };
    delivery.take(|name, row| {
        assert_eq!(name, "extensionWatch");
        assert_eq!(row["event"], "Gap");
        assert!(row.get("state").is_none());
    });
    assert!(delivery.watch.is_none());
    assert!(!delivery.pump(&wake));
}

#[test]
fn cancelled_snapshot_and_late_signal_cannot_target_replacement() {
    let wake = Wake::new().unwrap();
    let mut delivery = Delivery {
        event: Some(Reader::new("developer", source(false), &wake)),
        watch: Some(Reader::new("developer", source(true), &wake)),
    };
    let cancelled = delivery.snapshot().unwrap();
    let flags = delivery.watch.as_ref().unwrap().task.ready.clone();
    let cancel = console("inapi.unwatch").unwrap().unwrap();
    assert_eq!(
        delivery.command("developer", cancel, 7, &wake).unwrap()["watching"],
        false
    );
    assert!(cancelled.upgrade().is_none());
    delivery.watch = Some(Reader::new("developer", source(true), &wake));
    flags.store(true, Ordering::Release);
    Snapshot::dispatch(cancelled).unwrap();
    assert!(!delivery.pump(&wake));
    assert!(delivery.event.is_some());
    let inflight = delivery.snapshot().unwrap().upgrade().unwrap();
    drop(delivery);
    inflight.result.set(Ok(sample(0, 24))).unwrap();
    assert_eq!(Arc::strong_count(&inflight), 1);
}

#[test]
fn removal_after_read_preserves_the_fact_and_ends_exactly_once() {
    let wake = Wake::new().unwrap();
    let mut event = Reader::new("developer", source(false), &wake);
    event.advance(&ExtensionSample::default()).unwrap();
    assert_eq!(event.pending.take().unwrap()["event"], "Ready");
    event.task.ready.store(true, Ordering::Release);
    assert!(event.collect(&wake, |_| Ok(sample(1, 0)), |_, _| Err("stale".into())));
    let mut delivery = Delivery {
        event: Some(event),
        ..Default::default()
    };
    assert!(!delivery.pump(&wake));
    delivery.take(|name, row| {
        assert_eq!(name, "extensionEvent");
        assert_eq!(row["event"], "Fact");
        assert_eq!(row["fact"]["amount"], 12);
    });
    assert!(delivery.pump(&wake));
    delivery.take(|_, row| {
        assert_eq!(row["event"], "Ended");
        assert_eq!(row["reason"], "stale");
        assert_eq!(row["position"], "1");
    });
    assert!(delivery.event.is_none());
    assert!(!delivery.pump(&wake));
    delivery.take(|_, _| panic!("duplicate"));
}
