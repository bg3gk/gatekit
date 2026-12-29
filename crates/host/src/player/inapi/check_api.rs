//! The last delivered observation is also the expected state for a toggle.
use super::{
    Error,
    container_ui::Ui,
    ui::check::{self, Snapshot},
    ui_watch::{Page, Source},
};
use gatekit_sdk::inapi::{FOLLOW_FLYING_CREATURES, UiCheck, UiDispatch};

type Result<T> = std::result::Result<T, Error>;
#[derive(Default)]
pub(super) struct Policy;
pub(super) static SOURCE: Source<Policy> = Source::new();

impl Page for Policy {
    type Target = ();
    type Snapshot = Snapshot;
    type State = UiCheck;
    type Action = UiCheck;
    type Status = UiDispatch;
    const NEEDS_WORLD: bool = true;
    const PENDING: Self::Status = UiDispatch::Pending;
    const UNKNOWN: Self::Status = UiDispatch::Unknown;
    const DISPATCHED: Self::Status = UiDispatch::Dispatched;
    fn rejected(error: Error) -> Self::Status {
        UiDispatch::Rejected(error)
    }
    fn revision(row: &UiCheck) -> u64 {
        row.revision
    }
    fn requested(row: &UiCheck) -> u64 {
        row.revision
    }
    fn sample(ui: &Ui, (): ()) -> Result<Option<Snapshot>> {
        check::sample(ui)
    }
    fn state(snapshot: &Snapshot, world: u64, revision: u64) -> Result<UiCheck> {
        Ok(UiCheck {
            world,
            revision,
            ..snapshot.state
        })
    }
    fn check(&self, state: &UiCheck, expected: &UiCheck) -> Result<()> {
        if state != expected {
            return Err(Error::Stale);
        }
        if !state.available
            || state.checked != state.value
            || state.option != FOLLOW_FLYING_CREATURES
        {
            return Err(Error::Unavailable);
        }
        Ok(())
    }
    fn dispatch(ui: &Ui, snapshot: &Snapshot, _: UiCheck) -> Result<()> {
        check::execute(ui, snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::inapi::ui_watch::Book;

    const OWNER: &str = "native:example/controls:1";
    fn sample(checked: bool, page: u64) -> Snapshot {
        check::fixture(
            UiCheck {
                world: 0,
                revision: 0,
                option: FOLLOW_FLYING_CREATURES,
                checked,
                value: checked,
                available: true,
            },
            page,
        )
    }

    #[test]
    fn independent_edges_survive_until_drained_and_old_values_cannot_toggle() {
        let mut b = Book::<Policy>::default();
        b.clear(3);
        let watch = b.watch(OWNER).unwrap();
        for checked in [true, true, false, true] {
            b.publish(&Ok(Some(sample(checked, 1))));
        }
        let [a, before, last] = std::array::from_fn(|_| *b.next(OWNER, watch).unwrap().unwrap());
        assert!(a.checked && !before.checked && last.checked);
        assert_ne!(a.revision, last.revision);
        assert_eq!(b.next(OWNER, watch), Err(Error::Busy));
        assert_eq!(b.submit(OWNER, a), Err(Error::Stale));
        let ticket = b.submit(OWNER, last).unwrap();
        b.publish(&Ok(Some(sample(true, 2))));
        assert!(b.commit(|_, _| panic!()).is_none());
        assert_eq!(
            b.status(OWNER, ticket),
            Ok(UiDispatch::Rejected(Error::Stale))
        );
        b.stop(OWNER, watch).unwrap();
        assert_eq!(b.next(OWNER, watch), Err(Error::Stale));
    }

    #[test]
    fn pending_binding_and_unavailable_action_are_read_only() {
        let row = sample(true, 1).state;
        for invalid in [
            UiCheck {
                available: false,
                ..row
            },
            UiCheck {
                value: false,
                ..row
            },
            UiCheck { option: 1, ..row },
        ] {
            assert_eq!(Policy.check(&invalid, &invalid), Err(Error::Unavailable));
            assert_eq!(Policy.check(&row, &invalid), Err(Error::Stale));
        }
    }
}
