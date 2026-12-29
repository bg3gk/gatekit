//! Observe a keyboard trade and change one unconfirmed barter offer.
use super::*;
use crate::{
    INAPI_TRADE_NEXT, INAPI_TRADE_READ, INAPI_TRADE_STATUS, INAPI_TRADE_STOP, INAPI_TRADE_SUBMIT,
    INAPI_TRADE_WATCH,
};

#[cfg(test)]
mod tests;
mod wire;
pub use wire::{TRADE_MAX_BYTES, encode_trade};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TradeMode {
    Barter = 1,
    /// Direct trade is observation only.
    Trade = 2,
}

/// The model containing an item at the time of observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TradeLocation {
    Party = 1,
    Trader = 2,
    CharacterOffer = 3,
    TraderOffer = 4,
}

/// One occupied slot. Use the location, item and instance together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeRow {
    pub location: TradeLocation,
    /// UUID of the inventory owner or offer side. Party members can own separate inventories.
    pub owner: String,
    /// Model slot index, independent of sorting and visual recycling.
    pub slot: u16,
    /// Item UUID in canonical order.
    pub item: String,
    /// Opaque item handle scoped to this world.
    pub instance: u64,
    pub quantity: i32,
    /// Row quote in gold. Read the offer totals separately.
    pub price: i32,
    /// Candidate for a single trader-side move. Host checks uniqueness and
    /// command availability again before dispatch.
    pub movable: bool,
}

/// Both sides of a single trade page observed by the UI owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trade {
    /// Opaque identity for this observation, including the page and row bindings.
    pub revision: u64,
    pub world: u64,
    /// Local UI player.
    pub player: u32,
    pub mode: TradeMode,
    /// Bargaining character UUID.
    pub character: String,
    /// Merchant UUID.
    pub trader: String,
    /// Party funds across characters.
    pub party_gold: i32,
    /// Merchant inventory funds.
    pub trader_gold: i32,
    /// Gold value of the party's offer.
    pub character_total: i32,
    /// Gold value of the merchant's offer.
    pub trader_total: i32,
    /// Inventory and offer models, including items outside the viewport.
    /// A page exceeding 512 rows fails with [Error::Capacity].
    pub rows: Vec<TradeRow>,
}

/// Copy these fields from a movable row and the observation that supplied it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeAction {
    pub revision: u64,
    pub player: u32,
    pub item: String,
    pub instance: u64,
    /// Source location. Trader adds the item and TraderOffer removes it.
    pub location: TradeLocation,
}

crate::__gatekit_record! {
    /// A reader owned by one package generation. Release with [TradeClient::stop].
    #[must_use]
    TradeWatch { id: u64 }
}
crate::__gatekit_record! {
    /// Admission receipt. Use [TradeClient::status] to check dispatch.
    #[must_use]
    TradeTicket { id: u64 }
}

impl Reply for TradeWatch {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

impl Reply for TradeTicket {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

pub use super::UiDispatch as TradeStatus;

#[doc(hidden)]
pub fn encode_trade_status(result: Result<TradeStatus, Error>) -> Vec<u8> {
    match result {
        Err(error) => vec![error as u8],
        Ok(TradeStatus::Pending) => vec![0, 0, 0],
        Ok(TradeStatus::Dispatched) => vec![0, 1, 0],
        Ok(TradeStatus::Rejected(error)) => vec![0, 2, error as u8],
        Ok(TradeStatus::Unknown) => vec![0, 3, 0],
    }
}

pub(super) fn decode_status(bytes: &[u8]) -> Result<TradeStatus, Error> {
    UiDispatch::decode(bytes)
}

/// Native access to the single local player's keyboard trade page.
#[derive(Clone, Copy)]
pub struct TradeClient(Client);

impl Game {
    /// Inspect a trade after world entry with one offline player.
    pub fn trade(&self) -> TradeClient {
        TradeClient(self.0)
    }
}

impl TradeClient {
    fn sample(&self, key: u32, input: &[u8]) -> Result<Option<Trade>, Error> {
        let mut bytes = vec![0; TRADE_MAX_BYTES];
        wire::decode(request(self.0, key, input, &mut bytes)?)
    }

    /// Request a separate observation. Collect after Busy on a later callback.
    /// None means no trade page was observed. An error leaves the state unknown.
    pub fn read(&self) -> Result<Option<Trade>, Error> {
        self.sample(INAPI_TRADE_READ, &[])
    }

    /// Subscribe before making changes. Host delivers the initial observation
    /// and subsequent differences sampled at the UI source. Changes can merge.
    pub fn watch(&self) -> Result<TradeWatch, Error> {
        read(self.0, INAPI_TRADE_WATCH, &[])
    }

    /// Consume a queued observation. Busy means contention or no delivery yet.
    /// On Changed, stop this reader and subscribe again after the gap.
    pub fn next(&self, watch: TradeWatch) -> Result<Option<Trade>, Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        self.sample(INAPI_TRADE_NEXT, &watch.id.to_le_bytes())
    }

    /// Release this reader and discard queued observations.
    pub fn stop(&self, watch: TradeWatch) -> Result<(), Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        let echo: TradeWatch = read(self.0, INAPI_TRADE_STOP, &watch.id.to_le_bytes())?;
        (echo == watch).then_some(()).ok_or(Error::Stale)
    }

    /// Request a single move between the trader's inventory and offer in Barter.
    /// Use the last observation delivered to your package. This never accepts
    /// a deal. Never repeat a request after an uncertain reply.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, Game, Trade, TradeAction, TradeLocation, TradeTicket};
    ///
    /// fn add(game: Game, page: &Trade, item: &str) -> Result<TradeTicket, Error> {
    ///     let row = page.rows.iter().find(|row| row.movable && row.item == item
    ///         && row.location == TradeLocation::Trader).ok_or(Error::Unavailable)?;
    ///     game.trade().submit(TradeAction {
    ///         revision: page.revision, player: page.player, item: row.item.clone(),
    ///         instance: row.instance, location: row.location,
    ///     })
    /// }
    /// ```
    pub fn submit(&self, action: TradeAction) -> Result<TradeTicket, Error> {
        let input = action.bytes()?;
        let mut bytes = [0; 1 + TradeTicket::SIZE];
        let reply = request(self.0, INAPI_TRADE_SUBMIT, &input, &mut bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
        decode_fixed(reply).ok_or(Error::OutcomeUnknown)?
    }

    /// Inspect dispatch. Compare [Self::next] with [Self::read] to verify the
    /// item in both locations, its quantity, both totals and remaining funds.
    pub fn status(&self, ticket: TradeTicket) -> Result<TradeStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; 3];
        decode_status(request(
            self.0,
            INAPI_TRADE_STATUS,
            &ticket.id.to_le_bytes(),
            &mut bytes,
        )?)
    }
}
