//! Keyboard menu and editor. Action eligibility belongs to the local UI
//! player and current binding, including when there is no controlled hero.
use super::{
    Error,
    container_ui::Ui,
    creation_ui::{self, Snapshot},
    ui_watch::{Page, Source},
};
use gatekit_sdk::inapi::{Creation, CreationAction, CreationPage, CreationStatus};

type Result<T> = std::result::Result<T, Error>;

#[derive(Default)]
pub(super) struct Policy;

pub(super) static SOURCE: Source<Policy> = Source::new();

impl Page for Policy {
    type Target = ();
    type Snapshot = Snapshot;
    type State = Creation;
    type Action = CreationAction;
    type Status = CreationStatus;

    const NEEDS_WORLD: bool = false;
    const PENDING: Self::Status = CreationStatus::Pending;
    const UNKNOWN: Self::Status = CreationStatus::Unknown;
    const DISPATCHED: Self::Status = CreationStatus::Dispatched;

    fn rejected(error: Error) -> Self::Status {
        CreationStatus::Rejected(error)
    }

    fn revision(row: &Self::State) -> u64 {
        row.revision
    }

    fn requested(action: &Self::Action) -> u64 {
        action.revision
    }

    fn sample(ui: &Ui, (): ()) -> Result<Option<Snapshot>> {
        creation_ui::sample(ui)
    }

    fn state(snapshot: &Snapshot, _: u64, revision: u64) -> Result<Creation> {
        let mut value = snapshot.state.clone();
        value.revision = revision;
        value.validate()?;
        Ok(value)
    }

    fn check(&self, state: &Creation, action: &CreationAction) -> Result<()> {
        if state.player != action.player {
            return Err(Error::Stale);
        }
        if state.page != CreationPage::CharacterCreation
            || state.modal.is_some()
            || !state.available.contains(&action.option)
        {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    fn dispatch(ui: &Ui, snapshot: &Snapshot, action: CreationAction) -> Result<()> {
        creation_ui::execute(ui, snapshot, action)
    }
}

#[cfg(test)]
mod tests;
