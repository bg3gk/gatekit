//! One command per delivered observation, with a separate offer watch.
use super::{
    Error,
    container_ui::Ui,
    trade_ui::{self, Snapshot},
    ui_watch::{Page, Source},
};
use gatekit_sdk::inapi::{Trade, TradeAction, TradeLocation, TradeMode, TradeStatus};

type Result<T> = std::result::Result<T, Error>;
#[derive(Default)]
pub(super) struct Policy;
pub(super) static SOURCE: Source<Policy> = Source::new();

#[cfg(test)]
mod tests;

pub(super) fn target(state: &Trade, action: &TradeAction) -> Result<usize> {
    if state.player != action.player {
        return Err(Error::Stale);
    }
    let mut matching = state
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.item == action.item || row.instance == action.instance);
    let (i, row) = matching.next().ok_or(Error::Stale)?;
    if matching.next().is_some() {
        return Err(Error::Ambiguous);
    }
    if row.item != action.item || row.instance != action.instance || row.location != action.location
    {
        return Err(Error::Stale);
    }
    if state.mode != TradeMode::Barter
        || !matches!(
            row.location,
            TradeLocation::Trader | TradeLocation::TraderOffer
        )
        || row.owner != state.trader
        || !row.movable
        || row.quantity != 1
        || row.price <= 0
    {
        return Err(Error::Unavailable);
    }
    Ok(i)
}

impl Page for Policy {
    type Target = ();
    type Snapshot = Snapshot;
    type State = Trade;
    type Action = TradeAction;
    type Status = TradeStatus;
    const NEEDS_WORLD: bool = true;
    const PENDING: Self::Status = TradeStatus::Pending;
    const UNKNOWN: Self::Status = TradeStatus::Unknown;
    const DISPATCHED: Self::Status = TradeStatus::Dispatched;
    fn rejected(error: Error) -> Self::Status {
        TradeStatus::Rejected(error)
    }
    fn revision(row: &Trade) -> u64 {
        row.revision
    }
    fn requested(action: &TradeAction) -> u64 {
        action.revision
    }
    fn sample(ui: &Ui, (): ()) -> Result<Option<Snapshot>> {
        trade_ui::sample(ui)
    }
    fn state(snapshot: &Snapshot, world: u64, revision: u64) -> Result<Trade> {
        let mut value = snapshot.state.clone();
        value.world = world;
        value.revision = revision;
        value.validate()?;
        Ok(value)
    }
    fn check(&self, state: &Trade, action: &TradeAction) -> Result<()> {
        target(state, action).map(|_| ())
    }
    fn dispatch(ui: &Ui, snapshot: &Snapshot, action: TradeAction) -> Result<()> {
        trade_ui::execute(ui, snapshot, action)
    }
}
