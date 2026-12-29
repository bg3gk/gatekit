//! Observe the control and the option it is bound to on the UI thread.
use super::*;
use crate::{
    INAPI_CHECK_NEXT, INAPI_CHECK_READ, INAPI_CHECK_STATUS, INAPI_CHECK_STOP, INAPI_CHECK_TOGGLE,
    INAPI_CHECK_WATCH,
};

/// The currently supported Gameplay option, Follow Flying Creatures.
pub const FOLLOW_FLYING_CREATURES: u16 = 55;

/// Simultaneous observations of the toggle and the backing model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiCheck {
    pub revision: u64,
    pub world: u64,
    pub option: u16,
    /// IsChecked on the realized control.
    pub checked: bool,
    /// Value on the bound setting, read independently.
    pub value: bool,
    /// Host rechecks availability and the binding at dispatch.
    pub available: bool,
}

crate::__gatekit_record! {
    #[doc(hidden)]
    CheckRow { revision:u64, world:u64, option:u32, flags:u8 }
}
impl From<UiCheck> for CheckRow {
    fn from(row: UiCheck) -> Self {
        Self {
            revision: row.revision,
            world: row.world,
            option: row.option.into(),
            flags: u8::from(row.checked) | u8::from(row.value) << 1 | u8::from(row.available) << 2,
        }
    }
}
impl CheckRow {
    #[doc(hidden)]
    pub fn control(self) -> Option<UiCheck> {
        (self.revision != 0
            && self.world != 0
            && self.option == u32::from(FOLLOW_FLYING_CREATURES)
            && self.flags <= 7)
            .then_some(UiCheck {
                revision: self.revision,
                world: self.world,
                option: self.option as u16,
                checked: self.flags & 1 != 0,
                value: self.flags & 2 != 0,
                available: self.flags & 4 != 0,
            })
    }
}

#[doc(hidden)]
pub fn encode_check(result: Result<Option<UiCheck>, Error>) -> Vec<u8> {
    match result {
        Ok(None) => vec![0],
        Ok(Some(row)) => encode(Ok(CheckRow::from(row))),
        Err(error) => vec![error as u8],
    }
}

crate::__gatekit_record! {
    /// A bounded subscription belonging to one native package generation.
    #[must_use]
    UiCheckWatch { id:u64 }
}
crate::__gatekit_record! {
    /// Receipt for a single activation. It does not confirm a value change.
    #[must_use]
    UiCheckTicket { id:u64 }
}
impl Reply for UiCheckTicket {
    fn valid(&self) -> bool {
        self.id != 0
    }
}
impl Reply for UiCheckWatch {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

impl Ui {
    fn sample_check(&self, key: u32, input: &[u8]) -> Result<Option<UiCheck>, Error> {
        let mut bytes = [0; 1 + CheckRow::SIZE];
        let row = payload(request(self.0, key, input, &mut bytes)?)?;
        if row.is_empty() {
            return Ok(None);
        }
        CheckRow::decode(row)
            .and_then(CheckRow::control)
            .map(Some)
            .ok_or(Error::Unavailable)
    }

    /// Request a fresh observation of Follow Flying Creatures on Gameplay.
    /// Requires a loaded world and one offline keyboard player. None means
    /// the page is absent. Collect after Busy on a later callback.
    pub fn check(&self) -> Result<Option<UiCheck>, Error> {
        self.sample_check(INAPI_CHECK_READ, &[])
    }
    /// Queue the initial observation and changes at the UI source. Several
    /// changes between UI samples may merge. Stop with [Self::stop_check].
    pub fn watch_check(&self) -> Result<UiCheckWatch, Error> {
        read(self.0, INAPI_CHECK_WATCH, &[])
    }
    /// Drain one notification. Busy means no delivery or contention.
    /// After Changed, release the reader and subscribe again.
    pub fn next_check(&self, watch: UiCheckWatch) -> Result<Option<UiCheck>, Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        self.sample_check(INAPI_CHECK_NEXT, &watch.id.to_le_bytes())
    }
    /// Release this subscription and its unread changes.
    pub fn stop_check(&self, watch: UiCheckWatch) -> Result<(), Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        let echo: UiCheckWatch = read(self.0, INAPI_CHECK_STOP, &watch.id.to_le_bytes())?;
        (echo == watch).then_some(()).ok_or(Error::Stale)
    }
    /// Activate the bound control once using the last delivered observation.
    /// Verify the new control and model values before requesting a return.
    /// Never repeat an action after an uncertain reply.
    pub fn toggle(&self, row: UiCheck) -> Result<UiCheckTicket, Error> {
        let mut input = [0; CheckRow::SIZE];
        let raw = CheckRow::from(row);
        raw.control().ok_or(Error::Invalid)?;
        raw.encode(&mut input).ok_or(Error::Invalid)?;
        let mut bytes = [0; 1 + UiCheckTicket::SIZE];
        let reply = request(self.0, INAPI_CHECK_TOGGLE, &input, &mut bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
        decode_fixed(reply).ok_or(Error::OutcomeUnknown)?
    }
    /// Dispatch only. Use [Self::next_check] and [Self::check] for the effect.
    pub fn toggle_status(&self, ticket: UiCheckTicket) -> Result<UiDispatch, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; 3];
        trade::decode_status(request(
            self.0,
            INAPI_CHECK_STATUS,
            &ticket.id.to_le_bytes(),
            &mut bytes,
        )?)
    }
}
