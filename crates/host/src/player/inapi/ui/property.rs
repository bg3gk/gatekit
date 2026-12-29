//! One keyed Visibility source shared by readers of the same live visual.
use super::{
    super::ui_watch::{Book, Page, Source},
    Error, Result, TREE, Ui, action, identity, scope, visibility,
};
use gatekit_sdk::inapi::{UiDispatch, UiKey, UiProperty, UiVisibility};

#[cfg(test)]
mod scale;

#[derive(Default)]
pub(in crate::player::inapi) struct Policy;
pub(in crate::player::inapi) static SOURCE: Source<Policy> = Source::new();

#[derive(Clone, PartialEq)]
pub(in crate::player::inapi) struct Snapshot {
    key: UiKey,
    state: visibility::State,
}

fn select(book: &mut Book<Policy>, key: UiKey) -> Result<()> {
    if !key.valid() || key.player != 0 {
        return Err(Error::Invalid);
    }
    book.bind(Some(key))
}

pub(in crate::player::inapi) fn read(owner: &str, key: UiKey) -> Result<UiProperty> {
    SOURCE.access(owner, |book| {
        select(book, key)?;
        book.read(owner)?.as_deref().copied().ok_or(Error::Stale)
    })
}

pub(in crate::player::inapi) fn watch(owner: &str, key: UiKey) -> Result<u64> {
    SOURCE.access(owner, |book| {
        select(book, key)?;
        book.watch(owner)
    })
}

fn path(ui: &Ui, key: UiKey) -> Result<Vec<usize>> {
    if !identity::ready() {
        return Err(Error::Unavailable);
    }
    action::gameplay_phase(ui)?;
    TREE.try_lock()
        .map_err(|_| Error::Busy)?
        .action_path(ui, scope()?, key)
}

impl Page for Policy {
    type Target = Option<UiKey>;
    type Snapshot = Snapshot;
    type State = UiProperty;
    type Action = (UiProperty, Option<UiVisibility>);
    type Status = UiDispatch;
    const NEEDS_WORLD: bool = true;
    const PENDING: UiDispatch = UiDispatch::Pending;
    const UNKNOWN: UiDispatch = UiDispatch::Unknown;
    const DISPATCHED: UiDispatch = UiDispatch::Dispatched;

    fn rejected(error: Error) -> UiDispatch {
        UiDispatch::Rejected(error)
    }
    fn sample(ui: &Ui, target: Self::Target) -> Result<Option<Snapshot>> {
        let key = target.ok_or(Error::Stale)?;
        let state = visibility::sample(ui, &path(ui, key)?)?;
        Ok(Some(Snapshot { key, state }))
    }
    fn state(snapshot: &Snapshot, _: u64, revision: u64) -> Result<UiProperty> {
        Ok(UiProperty {
            key: snapshot.key,
            revision,
            effective: snapshot.state.effective,
            local: snapshot.state.local,
            available: snapshot.state.available,
        })
    }
    fn revision(row: &UiProperty) -> u64 {
        row.revision
    }
    fn requested(action: &Self::Action) -> u64 {
        action.0.revision
    }
    fn check(&self, row: &UiProperty, (expected, value): &Self::Action) -> Result<()> {
        if row != expected {
            return Err(Error::Stale);
        }
        if !row.available {
            return Err(Error::Unavailable);
        }
        if row.local == *value {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn dispatch(ui: &Ui, snapshot: &Snapshot, (_, value): Self::Action) -> Result<()> {
        let route = path(ui, snapshot.key)?;
        visibility::apply(ui, &route, snapshot.state, value)?;
        // The setter can trigger synchronous layout or removal.
        if path(ui, snapshot.key).as_ref() != Ok(&route) {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use UiVisibility::{Hidden, Visible};

    const KEY: UiKey = UiKey {
        generation: 42,
        id: 7,
        player: 0,
    };
    const A: &str = "native:example/a:1";
    const B: &str = "native:example/b:1";
    fn sample(local: Option<UiVisibility>) -> Result<Option<Snapshot>> {
        Ok(Some(Snapshot {
            key: KEY,
            state: visibility::fixture(local),
        }))
    }

    #[test]
    fn distinct_keys_have_independent_reads_watches_and_actions_in_either_order() {
        let other = UiKey { id: 8, ..KEY };
        for (x, y) in [(KEY, other), (other, KEY)] {
            let mut b = Book::<Policy>::default();
            select(&mut b, x).unwrap();
            let ax = b.watch(A).unwrap();
            assert_eq!(b.read(A), Err(Error::Busy));
            select(&mut b, y).unwrap();
            assert_eq!(b.read(B), Err(Error::Busy));
            let by = b.watch(B).unwrap();
            let ay = b.watch(A).unwrap();
            let publish = |book: &mut Book<Policy>, key, local| {
                select(book, key).unwrap();
                book.publish(&Ok(Some(Snapshot {
                    key,
                    state: visibility::fixture(local),
                })));
            };
            publish(&mut b, x, None);
            publish(&mut b, y, Some(Visible));
            let first = *b.next(A, ax).unwrap().unwrap();
            assert_eq!(first.key, x);
            let ticket = b.submit(A, (first, Some(Hidden))).unwrap();
            let second = *b.read(B).unwrap().unwrap();
            assert_eq!(second.key, y);
            assert_eq!(b.next(B, ay), Err(Error::Stale));
            assert_eq!(b.next(B, by).unwrap().as_deref(), Some(&second));
            assert_eq!(b.next(A, ay).unwrap().as_deref(), Some(&second));
            select(&mut b, x).unwrap();
            assert_eq!(b.read(A).unwrap().as_deref(), Some(&first));
            publish(&mut b, x, None);
            let work = b
                .commit(|owner, _| {
                    assert_eq!(owner, A);
                    Ok(())
                })
                .unwrap();
            assert_eq!(work.action.0.key, x);
            let other_ticket = b.submit(B, (second, Some(Hidden))).unwrap();
            publish(&mut b, y, Some(Visible));
            let other_work = b
                .commit(|owner, _| {
                    assert_eq!(owner, B);
                    Ok(())
                })
                .unwrap();
            assert_eq!(other_work.action.0.key, y);
            other_work.receipt.set(UiDispatch::Dispatched).unwrap();
            b.stop(A, ay).unwrap();
            publish(&mut b, y, Some(Hidden));
            assert_eq!(b.next(B, by).unwrap().unwrap().local, Some(Hidden));
            assert_eq!(b.next(A, ax), Err(Error::Busy));
            assert_eq!(b.status(B, ticket), Err(Error::Stale));
            assert_eq!(b.status(B, other_ticket), Ok(UiDispatch::Dispatched));
            assert_eq!(b.status(A, ticket), Ok(UiDispatch::Pending));
            work.receipt.set(UiDispatch::Unknown).unwrap();
            assert_eq!(b.status(A, ticket), Ok(UiDispatch::Unknown));
            assert_eq!(b.submit(A, (first, Some(Hidden))), Err(Error::Stale));
            publish(&mut b, x, Some(Hidden));
            assert_eq!(b.next(A, ax).unwrap().unwrap().key, x);
            b.retire(A);
            assert_eq!(b.status("native:example/a:2", ticket), Err(Error::Stale));
            assert_eq!(b.status(A, ticket), Err(Error::Stale));
            assert_eq!(b.status(B, other_ticket), Ok(UiDispatch::Dispatched));
            b.clear(2);
            assert_eq!(b.status(B, other_ticket), Err(Error::Stale));
            assert_eq!(b.next(B, by), Err(Error::Stale));
        }
    }

    #[test]
    fn one_sample_fans_out_to_a_hundred_and_only_the_lagging_reader_loses_history() {
        let mut b = Book::<Policy>::default();
        select(&mut b, KEY).unwrap();
        let readers: Vec<_> = (0..100)
            .map(|i| {
                let name = format!("native:observer/{i}:1");
                (b.watch(&name).unwrap(), name)
            })
            .collect();
        let mut samples = 0;
        for epoch in 0..=18 {
            let local = (epoch % 2 != 0).then_some(Hidden);
            for key in b.targets() {
                assert_eq!(key, Some(KEY));
                samples += 1;
                b.publish(&sample(local));
            }
            let mut first = None;
            for (reader, name) in readers.iter().skip(usize::from(epoch != 0)) {
                let row = b.next(name, *reader).unwrap().unwrap();
                assert_eq!(row.local, local);
                assert!(std::sync::Arc::ptr_eq(
                    first.get_or_insert_with(|| row.clone()),
                    &row
                ));
            }
        }
        assert_eq!(samples, 19);
        let (slow, name) = &readers[0];
        assert_eq!(b.next(name, *slow), Err(Error::Changed));
        b.stop(name, *slow).unwrap();
        let replacement = b.watch(name).unwrap();
        b.publish(&sample(None));
        assert_eq!(b.next(name, replacement).unwrap().unwrap().local, None);
        assert_eq!(b.next(&readers[1].1, readers[1].0), Err(Error::Busy));
    }

    #[test]
    fn collected_reads_release_capacity_without_erasing_pending_tickets_or_replies() {
        let mut b = Book::<Policy>::default();
        select(&mut b, KEY).unwrap();
        assert_eq!(b.read(B), Err(Error::Busy));
        assert_eq!(b.read(A), Err(Error::Busy));
        b.publish(&sample(None));
        let first = *b.read(A).unwrap().unwrap();
        let ticket = b.submit(A, (first, Some(Hidden))).unwrap();
        let work = b.commit(|_, _| Ok(())).unwrap();
        for id in 10..310 {
            let key = UiKey { id, ..KEY };
            let owner = format!("native:reader/{id}:1");
            select(&mut b, key).unwrap();
            assert_eq!(b.read(&owner), Err(Error::Busy));
            b.publish(&Ok(Some(Snapshot {
                key,
                state: visibility::fixture(None),
            })));
            assert_eq!(b.read(&owner).unwrap().unwrap().key, key);
            assert!(!b.active());
        }
        select(&mut b, KEY).unwrap();
        assert_eq!(b.read(B).unwrap().as_deref(), Some(&first));
        assert_eq!(b.status(A, ticket), Ok(UiDispatch::Pending));
        work.receipt.set(UiDispatch::Dispatched).unwrap();
        assert_eq!(b.status(A, ticket), Ok(UiDispatch::Dispatched));
    }

    #[test]
    fn ticket_window_spans_targets_and_never_drops_an_unresolved_dispatch() {
        let mut b = Book::<Policy>::default();
        let mut tickets = Vec::new();
        let mut first = None;
        for id in 1..=17 {
            let key = UiKey { id, ..KEY };
            select(&mut b, key).unwrap();
            assert_eq!(b.read(A), Err(Error::Busy));
            b.publish(&Ok(Some(Snapshot {
                key,
                state: visibility::fixture(None),
            })));
            let row = *b.read(A).unwrap().unwrap();
            if id == 17 {
                assert_eq!(b.submit(A, (row, Some(Hidden))), Err(Error::Capacity));
                assert_eq!(b.status(A, tickets[0]), Ok(UiDispatch::Pending));
                let work: crate::player::inapi::ui_watch::Work<Policy> = first.take().unwrap();
                work.receipt.set(UiDispatch::Unknown).unwrap();
                assert_eq!(b.status(A, tickets[0]), Ok(UiDispatch::Unknown));
            }
            let ticket = b.submit(A, (row, Some(Hidden))).unwrap();
            tickets.push(ticket);
            let work = b.commit(|_, _| Ok(())).unwrap();
            if id == 1 {
                first = Some(work);
            } else {
                work.receipt.set(UiDispatch::Dispatched).unwrap();
            }
        }
        assert_eq!(b.status(A, tickets[0]), Err(Error::Stale));
        for &ticket in &tickets[1..] {
            assert_eq!(b.status(A, ticket), Ok(UiDispatch::Dispatched));
        }
    }

    #[test]
    fn independent_edits_and_return_to_baseline_invalidate_old_rows() {
        let mut b = Book::<Policy>::default();
        select(&mut b, KEY).unwrap();
        let w = b.watch(A).unwrap();
        assert_eq!(b.read(B), Err(Error::Busy));
        b.publish(&sample(None));
        let a = *b.next(A, w).unwrap().unwrap();
        let other = *b.read(B).unwrap().unwrap();
        assert_eq!(a, other);
        assert_eq!(b.submit(A, (a, None)), Err(Error::Invalid));
        let ticket = b.submit(B, (other, Some(Hidden))).unwrap();
        assert_eq!(b.status(A, ticket), Err(Error::Stale));
        assert_eq!(b.submit(A, (a, Some(Hidden))), Err(Error::Busy));
        let work = b.commit(|_, _| Ok(())).unwrap();
        assert_eq!(work.action.1, Some(Hidden));
        assert_eq!(b.next(A, w), Err(Error::Busy));
        b.publish(&sample(Some(Hidden)));
        b.publish(&sample(None));
        assert_eq!(b.next(A, w).unwrap().unwrap().local, Some(Hidden));
        let now = *b.next(A, w).unwrap().unwrap();
        assert_eq!(now.local, None);
        assert_ne!(a.revision, now.revision);
        assert_eq!(b.submit(A, (a, Some(Hidden))), Err(Error::Stale));
        let t = b.submit(A, (now, Some(Hidden))).unwrap();
        b.publish(&sample(Some(Visible)));
        assert!(b.commit(|_, _| panic!()).is_none());
        assert_eq!(b.status(A, t), Ok(UiDispatch::Rejected(Error::Stale)));
    }

    #[test]
    fn changing_visual_keeps_in_flight_receipts_but_revokes_old_edits() {
        let mut b = Book::<Policy>::default();
        select(&mut b, KEY).unwrap();
        assert_eq!(b.read(A), Err(Error::Busy));
        b.publish(&sample(None));
        let row = *b.read(A).unwrap().unwrap();
        let ticket = b.submit(A, (row, Some(Hidden))).unwrap();
        let work = b.commit(|_, _| Ok(())).unwrap();
        select(&mut b, UiKey { id: 8, ..KEY }).unwrap();
        assert_eq!(b.status(A, ticket), Ok(UiDispatch::Pending));
        work.receipt.set(UiDispatch::Dispatched).unwrap();
        assert_eq!(b.status(A, ticket), Ok(UiDispatch::Dispatched));
        assert_eq!(b.submit(A, (row, Some(Hidden))), Err(Error::Stale));
    }

    #[test]
    fn stale_target_cannot_follow_a_replacement() {
        let mut b = Book::<Policy>::default();
        let new = UiKey { id: 8, ..KEY };
        select(&mut b, KEY).unwrap();
        let w = b.watch(A).unwrap();
        select(&mut b, new).unwrap();
        select(&mut b, KEY).unwrap();
        b.publish(&sample(None));
        let row = *b.next(A, w).unwrap().unwrap();
        let ticket = b.submit(A, (row, Some(Hidden))).unwrap();
        b.publish(&Err(Error::Stale));
        assert!(b.commit(|_, _| panic!()).is_none());
        assert_eq!(b.status(A, ticket), Ok(UiDispatch::Rejected(Error::Stale)));
        assert_eq!(b.next(A, w), Err(Error::Stale));
        b.stop(A, w).unwrap();
        select(&mut b, new).unwrap();
        assert_eq!(b.submit(A, (row, Some(Hidden))), Err(Error::Stale));
        assert_eq!(b.next(A, w), Err(Error::Stale));
    }
}
