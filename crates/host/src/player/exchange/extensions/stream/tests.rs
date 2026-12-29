use super::*;
use gatekit_session::inspector::Wake;

impl ExtensionFeed {
    /// A real journal, retained by the producer. No session or game is needed.
    pub(in crate::player) fn fixture(
        ready: Arc<AtomicBool>,
        wake: Wake,
    ) -> (Arc<Self>, impl FnMut(u32) -> bool) {
        let mut journal = Journal::default();
        let feed = journal.connect(0, &[1], ready, wake).unwrap();
        let reader = Arc::downgrade(&feed);
        (feed, move |amount| {
            journal
                .append(Entry {
                    call: journal.tail + 1,
                    key: Box::new([1]),
                    fact: amount.to_le_bytes().to_vec().into(),
                    state: Box::default(),
                })
                .unwrap();
            reader.strong_count() != 0
        })
    }
}

fn entry(call: u64, key: u8, value: u8) -> Entry {
    Entry {
        call,
        key: Box::new([key]),
        fact: Box::new([call as u8]),
        state: Box::new([value]),
    }
}

fn signal(flag: &Arc<AtomicBool>) -> Signal {
    Signal::Inspector(Wake::new().unwrap(), flag.clone())
}

#[test]
fn delayed_reader_sees_both_edges_and_no_edges_for_another_key() {
    let mut journal = Journal::default();
    let flag = Arc::new(AtomicBool::new(false));
    let initial = journal.next(&[1], true, OPEN).unwrap();
    assert!(!journal.arm(initial.cursor, signal(&flag)).unwrap());
    journal.append(entry(1, 1, 12)).unwrap();
    assert!(flag.load(Ordering::Acquire));
    // A write between the read and the first arm cannot be lost.
    assert!(journal.arm(initial.cursor, signal(&flag)).unwrap());
    for (id, key, value) in [(2, 2, 40), (3, 1, 24), (4, 1, 36), (5, 2, 0), (6, 1, 10)] {
        journal.append(entry(id, key, value)).unwrap();
    }
    let mut after = initial.cursor;
    let mut matched = false;
    let mut edges = Vec::new();
    for id in [1, 3, 4, 6] {
        let sample = journal.next(&[1], true, after).unwrap();
        assert_eq!(sample.call_id, id);
        after = sample.cursor;
        let next = sample.state[0] >= 20;
        if matched != next {
            edges.push((id, next))
        }
        matched = next;
    }
    assert_eq!(edges, [(3, true), (6, false)]);
    assert_eq!(journal.next(&[2], false, 0).unwrap().call_id, 2);
    assert_eq!(journal.next(&[2], false, 2).unwrap().call_id, 5);
    assert_eq!(
        journal.next(&[2], false, 5).unwrap(),
        ExtensionSample {
            cursor: 6,
            ..Default::default()
        }
    );
    let late = journal.next(&[1], false, OPEN).unwrap();
    assert_eq!(late.cursor, 6);
    assert!(late.fact.is_empty());
}

#[test]
fn filtered_waits_preserve_a_matching_backlog_and_report_lost_history() {
    let mut log = Journal::default();
    let flag = Arc::new(AtomicBool::new(false));
    let arm = |log: &mut Journal, after| {
        log.arm_filtered(after, signal(&flag), Some(Arc::from([2])))
            .unwrap()
    };
    log.append(entry(1, 1, 12)).unwrap();
    assert!(!arm(&mut log, 0));
    log.append(entry(2, 1, 24)).unwrap();
    assert!(!flag.load(Ordering::Acquire));
    log.append(entry(3, 2, 36)).unwrap();
    assert!(flag.swap(false, Ordering::AcqRel));
    assert!(arm(&mut log, 1));
    assert_eq!(log.next(&[2], true, 1).unwrap().call_id, 3);
    assert!(!arm(&mut log, 3));
    for n in 0..HISTORY {
        log.append(entry(4 + n as u64, 1, 0)).unwrap();
    }
    assert!(!flag.load(Ordering::Acquire));
    log.append(entry(4 + HISTORY as u64, 1, 0)).unwrap();
    assert!(flag.load(Ordering::Acquire));
    assert!(arm(&mut log, 3));
    assert_eq!(log.next(&[2], true, 3), Err(Error::Changed));
}

#[test]
fn slow_reader_loses_facts_without_inventing_a_recovery() {
    let mut journal = Journal::default();
    for i in 1..=HISTORY as u64 + 1 {
        journal.append(entry(i, 1, 12)).unwrap();
    }
    for watch in [true, false] {
        assert_eq!(journal.next(&[1], watch, 0), Err(Error::Changed));
        assert_eq!(journal.next(&[1], watch, 1).unwrap().call_id, 2);
        assert_eq!(
            journal.next(&[1], watch, OPEN).unwrap().cursor,
            HISTORY as u64 + 1
        );
    }
    journal.tail = OPEN - 1;
    assert_eq!(journal.append(entry(10, 1, 0)), Err(Error::Capacity));
    assert_eq!(journal.tail, OPEN - 1);
}

#[test]
fn dropped_readers_do_not_exhaust_or_receive_other_waits() {
    let mut journal = Journal::default();
    let a = Arc::new(AtomicBool::new(false));
    let b = Arc::new(AtomicBool::new(false));
    assert!(!journal.arm(0, signal(&b)).unwrap());
    for _ in 0..1024 {
        assert!(!journal.arm(0, signal(&Arc::default())).unwrap());
    }
    assert_eq!(journal.waits.len(), 2);
    let abandoned = journal
        .connect(0, &[1], a.clone(), Wake::new().unwrap())
        .unwrap();
    drop(abandoned);
    drop(journal);
    assert!(!a.load(Ordering::Acquire));
    assert!(b.load(Ordering::Acquire));
}

#[test]
fn a_slow_inspector_cannot_hold_up_a_writer_or_a_second_reader() {
    let mut journal = Journal::default();
    journal.append(entry(1, 1, 12)).unwrap();
    let mut subscribe = || {
        journal
            .connect(0, &[1], Arc::default(), Wake::new().unwrap())
            .unwrap()
    };
    for _ in 0..32 {
        drop(subscribe());
    }
    let slow = subscribe();
    let fast = subscribe();
    assert_eq!(fast.read(0, true).unwrap().state, [12]);
    for i in 2..=100 {
        journal.append(entry(i, 1, 24)).unwrap();
        assert_eq!(fast.read(i - 1, false).unwrap().call_id, i);
    }
    assert_eq!(slow.read(0, false).unwrap_err(), "gap");
    assert_eq!(journal.feeds.len(), 1);
    drop(journal);
    assert_eq!(fast.read(100, true).unwrap_err(), "stale");
    assert_eq!(slow.read(0, true).unwrap_err(), "gap");
}

#[test]
#[ignore = "manual journal publication and worker delivery latency measurement"]
fn publication_cost() {
    use std::{hint::black_box, time::Instant};
    fn report(count: usize, name: &str, mut samples: Vec<u128>) {
        samples.sort_unstable();
        println!(
            "{name} readers={count} n={} ns p50={} p95={} p99={} max={}",
            samples.len(),
            samples[4999],
            samples[9499],
            samples[9899],
            samples[9999]
        );
    }
    for count in [0, 2] {
        let mut journal = Journal::default();
        let readers: Vec<_> = (0..count)
            .map(|_| {
                journal
                    .connect(0, &[1], Arc::default(), Wake::new().unwrap())
                    .unwrap()
            })
            .collect();
        let mut idle = Vec::with_capacity(10000);
        let mut publish = Vec::with_capacity(10000);
        let mut drain = Vec::with_capacity(10000);
        for i in 0..10500 {
            let start = Instant::now();
            for r in black_box(&readers) {
                assert!(!r.ready.swap(false, Ordering::Acquire));
            }
            let a = start.elapsed().as_nanos();
            let e = entry(i + 1, 1, 12);
            let start = Instant::now();
            journal.append(e).unwrap();
            let b = start.elapsed().as_nanos();
            let start = Instant::now();
            for r in &readers {
                assert!(r.ready.swap(false, Ordering::Acquire));
                assert_eq!(r.read(i, true).unwrap().call_id, i + 1);
                r.rearm();
            }
            let c = start.elapsed().as_nanos();
            if i >= 500 {
                idle.push(a);
                publish.push(b);
                drain.push(c);
            }
        }
        report(count, "idle", idle);
        report(count, "append", publish);
        report(count, "drain", drain);
    }
}
