//! Both owners participate in the revision. A change on either side revokes it.
use super::{
    Error,
    container_ui::Ui,
    split_ui::{self, Snapshot},
    ui_watch::{Page, Source},
};
use gatekit_sdk::inapi::{SplitAction, SplitScreen, SplitStatus};

#[derive(Default)]
pub(super) struct Policy;
pub(super) static SOURCE: Source<Policy> = Source::new();
impl Page for Policy {
    type Target = ();
    type Snapshot = Snapshot;
    type State = SplitScreen;
    type Action = SplitAction;
    type Status = SplitStatus;
    const NEEDS_WORLD: bool = true;
    const PENDING: SplitStatus = SplitStatus::Pending;
    const UNKNOWN: SplitStatus = SplitStatus::Unknown;
    const DISPATCHED: SplitStatus = SplitStatus::Dispatched;
    fn rejected(error: Error) -> SplitStatus {
        SplitStatus::Rejected(error)
    }
    fn revision(row: &SplitScreen) -> u64 {
        row.revision
    }
    fn requested(action: &SplitAction) -> u64 {
        action.revision
    }
    fn sample(ui: &Ui, (): ()) -> Result<Option<Snapshot>, Error> {
        split_ui::sample(ui).map(Some)
    }
    fn state(snapshot: &Snapshot, world: u64, revision: u64) -> Result<SplitScreen, Error> {
        let row = SplitScreen {
            revision,
            ..snapshot.state
        };
        if !row.valid() || row.players[0].actor.world != world {
            return Err(Error::Unavailable);
        }
        Ok(row)
    }
    fn check(&self, row: &SplitScreen, action: &SplitAction) -> Result<(), Error> {
        if action.player == 0 || !row.valid() {
            return Err(Error::Ambiguous);
        }
        let owner = row
            .players
            .iter()
            .find(|p| p.player == action.player)
            .ok_or(Error::NotControlled)?;
        if owner.tab == action.tab {
            return Err(Error::Invalid);
        }
        Ok(())
    }
    fn dispatch(ui: &Ui, snapshot: &Snapshot, action: SplitAction) -> Result<(), Error> {
        split_ui::dispatch(ui, snapshot, action.player)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ui_watch::Book;
    use super::*;
    use gatekit_sdk::inapi::{JournalTab::*, LocalJournal, Target};

    #[test]
    fn no_ambiguous_dispatch_and_recheck_both_players_before_commit() {
        let mut book = Book::<Policy>::default();
        book.clear(9);
        let owner = "native:example/journal:1";
        let watch = book.watch(owner).unwrap();
        let mut state = SplitScreen {
            revision: 0,
            players: [1u8, 2].map(|id| LocalJournal {
                player: 10 + u32::from(id),
                local: id.into(),
                actor: Target {
                    world: 9,
                    uuid: [id; 16],
                    instance: 100 + u64::from(id),
                },
                tab: Quests,
            }),
        };
        book.publish(&Ok(Some(split_ui::fixture(state))));
        let initial = book.next(owner, watch).unwrap().unwrap();
        let mut action = SplitAction {
            revision: initial.revision,
            player: 0,
            tab: Inspiration,
        };
        assert_eq!(book.submit(owner, action), Err(Error::Ambiguous));
        assert!(book.commit(|_, _| panic!("unexpected dispatch")).is_none());
        action.player = 2; // Local ID, not the user.
        assert_eq!(book.submit(owner, action), Err(Error::NotControlled));
        action.player = 12;
        let ticket = book.submit(owner, action).unwrap();
        state.players[0].tab = Inspiration;
        book.publish(&Ok(Some(split_ui::fixture(state))));
        assert!(book.commit(|_, _| panic!("stale pair")).is_none());
        assert_eq!(
            book.status(owner, ticket),
            Ok(SplitStatus::Rejected(Error::Stale))
        );
        let next = book.next(owner, watch).unwrap().unwrap();
        assert_eq!(next.players[1], initial.players[1]);
        action.revision = next.revision;
        book.submit(owner, action).unwrap();
        book.publish(&Err(Error::Unavailable));
        assert!(book.commit(|_, _| panic!("detached player")).is_none());
        assert_eq!(book.submit(owner, action), Err(Error::Stale));
    }
}
