//! Dialogue eligibility and one-shot actions for a controlled actor.
use super::{
    Error,
    container_ui::Ui,
    dialogue_ui::{self, Snapshot},
    ui_watch::{Page, Source},
};
use gatekit_sdk::inapi::{
    Dialogue, DialogueAction, DialogueCommand, DialogueStatus, RollAction, Target,
};
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, Error>;

const MAX_CHECKS: usize = 4096;

// One entry per acted-on check in this world. A page can be rebound, the
// modal can disappear and the same node can have a new UI revision.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CheckKey {
    actor: [u8; 16],
    entity: u64,
    instance: i32,
    node: [u8; 16],
}

impl From<&Dialogue> for CheckKey {
    fn from(value: &Dialogue) -> Self {
        Self {
            actor: value.actor.uuid,
            entity: value.actor.instance,
            instance: value.instance,
            node: value.node,
        }
    }
}

fn step(action: RollAction) -> u8 {
    match action {
        RollAction::Tutorial => 1,
        RollAction::Start => 2,
        RollAction::Accelerate => 3,
        RollAction::Continue => 4,
    }
}

#[derive(Default)]
pub(super) struct Policy {
    skipped: Option<(Target, i32, [u8; 16])>,
    rolls: BTreeMap<CheckKey, u8>,
}

pub(super) static SOURCE: Source<Policy> = Source::new();

impl Page for Policy {
    type Target = ();
    type Snapshot = Snapshot;
    type State = Dialogue;
    type Action = DialogueAction;
    type Status = DialogueStatus;

    const NEEDS_WORLD: bool = true;
    const PENDING: Self::Status = DialogueStatus::Pending;
    const UNKNOWN: Self::Status = DialogueStatus::Unknown;
    const DISPATCHED: Self::Status = DialogueStatus::Dispatched;

    fn rejected(error: Error) -> Self::Status {
        DialogueStatus::Rejected(error)
    }

    fn revision(row: &Self::State) -> u64 {
        row.revision
    }

    fn requested(action: &Self::Action) -> u64 {
        action.revision
    }

    fn sample(ui: &Ui, (): ()) -> Result<Option<Snapshot>> {
        dialogue_ui::sample(ui)
    }

    fn state(snapshot: &Snapshot, world: u64, revision: u64) -> Result<Dialogue> {
        let mut value = snapshot.value.clone();
        if value.actor.world != world {
            return Err(Error::Stale);
        }
        value.revision = revision;
        value.validate()?;
        Ok(value)
    }

    fn check(&self, state: &Dialogue, action: &DialogueAction) -> Result<()> {
        match action.command {
            DialogueCommand::Roll(request) => {
                let check = state.check.as_ref().ok_or(Error::Unavailable)?;
                if !state.roll
                    || state.node == [0; 16]
                    || state.modal != (request == RollAction::Tutorial)
                    || check.action != Some(request)
                    || check.result.is_some() != (request == RollAction::Continue)
                {
                    return Err(Error::Unavailable);
                }
                match self.rolls.get(&CheckKey::from(state)) {
                    Some(last) if *last >= step(request) => Err(Error::Stale),
                    None if self.rolls.len() >= MAX_CHECKS => Err(Error::Capacity),
                    _ => Ok(()),
                }
            }
            _ if state.modal || state.roll => Err(Error::Unavailable),
            DialogueCommand::Skip if state.can_skip && !state.show_answers => {
                if self.skipped == Some((state.actor, state.instance, state.node)) {
                    return Err(Error::Stale);
                }
                Ok(())
            }
            DialogueCommand::Answer(node) if state.show_answers && node != [0; 16] => {
                let mut matches = state.answers.iter().filter(|r| r.node == node);
                let row = matches.next().ok_or(Error::Stale)?;
                if matches.next().is_some() {
                    return Err(Error::Ambiguous);
                }
                row.enabled.then_some(()).ok_or(Error::Unavailable)
            }
            _ => Err(Error::Unavailable),
        }
    }

    fn consume(&mut self, state: &Dialogue, action: &DialogueAction, _: &str, _: u64) {
        match action.command {
            DialogueCommand::Skip => {
                self.skipped = Some((state.actor, state.instance, state.node));
            }
            DialogueCommand::Roll(request) => {
                self.rolls.insert(CheckKey::from(state), step(request));
            }
            DialogueCommand::Answer(_) => {}
        }
    }

    fn reset(&mut self, same_world: bool) {
        // Rebinding the UI cannot make a dispatched roll safe to repeat.
        self.skipped = None;
        if !same_world {
            self.rolls.clear();
        }
    }

    fn dispatch(ui: &Ui, snapshot: &Snapshot, action: DialogueAction) -> Result<()> {
        dialogue_ui::dispatch(ui, snapshot, action.command)
    }
}

#[cfg(test)]
use super::ui_watch::HISTORY;
#[cfg(test)]
use gatekit_sdk::inapi::{DialogueTicket, DialogueWatch};
#[cfg(test)]
type Book = super::ui_watch::Book<Policy>;
#[cfg(test)]
mod tests;
