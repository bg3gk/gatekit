//! Native keyboard UI before and during character creation.
use super::*;
use crate::{
    INAPI_CREATION_NEXT, INAPI_CREATION_READ, INAPI_CREATION_STATUS, INAPI_CREATION_STOP,
    INAPI_CREATION_SUBMIT, INAPI_CREATION_WATCH,
};

mod wire;
pub use wire::{CREATION_MAX_BYTES, encode_creation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CreationPage {
    MainMenu = 1,
    CharacterCreation = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CreationGroup {
    Menu = 1,
    Gameplay = 2,
    Appearance = 3,
    Other = 4,
}

/// One observation of the menu or editor, independent of any party member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Creation {
    /// Opaque revision for the current page, player and state.
    pub revision: u64,
    /// Local UI player. A shared main menu can report zero.
    pub player: u32,
    pub page: CreationPage,
    pub group: CreationGroup,
    /// Separate blocking page, even if the underlying tree is unchanged.
    pub modal: Option<String>,
    /// Current model value, independent of the localized label.
    pub selected: Option<String>,
    /// Label observed in the presentation, when available.
    pub displayed: Option<String>,
    /// Commands available at this observation. Empty while blocked.
    pub available: Vec<String>,
}

/// Send one of the commands advertised by [Creation::available].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreationAction {
    pub revision: u64,
    pub player: u32,
    pub option: String,
}

crate::__gatekit_record! {
    /// One reader owned by this package generation. Release with [CreationClient::stop].
    #[must_use]
    CreationWatch { id: u64 }
}
crate::__gatekit_record! {
    /// Admission receipt. Query [CreationClient::status] for dispatch evidence.
    #[must_use]
    CreationTicket { id: u64 }
}

impl Reply for CreationWatch {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

impl Reply for CreationTicket {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

/// Observe the model and label after dispatch to establish the effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreationStatus {
    Pending,
    Dispatched,
    Rejected(Error),
    /// Delivery may have occurred. Do not resubmit.
    Unknown,
}

#[doc(hidden)]
pub fn encode_creation_status(result: Result<CreationStatus, Error>) -> Vec<u8> {
    match result {
        Err(error) => vec![error as u8],
        Ok(CreationStatus::Pending) => vec![0, 0, 0],
        Ok(CreationStatus::Dispatched) => vec![0, 1, 0],
        Ok(CreationStatus::Rejected(error)) => vec![0, 2, error as u8],
        Ok(CreationStatus::Unknown) => vec![0, 3, 0],
    }
}

pub(super) fn decode_status(bytes: &[u8]) -> Result<CreationStatus, Error> {
    Ok(match payload(bytes)? {
        [0, 0] => CreationStatus::Pending,
        [1, 0] => CreationStatus::Dispatched,
        [2, code] => CreationStatus::Rejected(Error::from_status(*code).ok_or(Error::Unavailable)?),
        [3, 0] => CreationStatus::Unknown,
        _ => return Err(Error::Unavailable),
    })
}

/// Follow the single local player's keyboard UI from native callbacks.
#[derive(Clone, Copy)]
pub struct CreationClient(Client);

impl Game {
    /// Access the main menu and character editor without a controlled character.
    pub fn creation(&self) -> CreationClient {
        CreationClient(self.0)
    }
}

impl CreationClient {
    fn sample(&self, key: u32, input: &[u8]) -> Result<Option<Creation>, Error> {
        let mut bytes = vec![0; CREATION_MAX_BYTES];
        wire::decode(request(self.0, key, input, &mut bytes)?)
    }

    /// Request a separate observation. Collect after Busy on a later callback.
    /// None means neither supported page was observed.
    pub fn read(&self) -> Result<Option<Creation>, Error> {
        self.sample(INAPI_CREATION_READ, &[])
    }

    /// Subscribe to the initial observation and subsequent changes at the UI source.
    pub fn watch(&self) -> Result<CreationWatch, Error> {
        read(self.0, INAPI_CREATION_WATCH, &[])
    }

    /// Consume an update. Busy means no delivery yet or contention.
    /// After a gap (Changed), start over with a fresh reader.
    pub fn next(&self, watch: CreationWatch) -> Result<Option<Creation>, Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        self.sample(INAPI_CREATION_NEXT, &watch.id.to_le_bytes())
    }

    /// Release this reader and discard queued updates.
    pub fn stop(&self, watch: CreationWatch) -> Result<(), Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        let echo: CreationWatch = read(self.0, INAPI_CREATION_STOP, &watch.id.to_le_bytes())?;
        if echo != watch {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Request one editor action. Never resubmit after an uncertain reply.
    ///
    /// Use the last delivered observation for this package and wait for a
    /// new one before selecting again.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Creation, CreationAction, CreationTicket, Error, Game};
    ///
    /// fn step(game: Game, state: &Creation, option: &str) -> Result<CreationTicket, Error> {
    ///     if state.modal.is_some() || !state.available.iter().any(|name| name == option) {
    ///         return Err(Error::Unavailable);
    ///     }
    ///     game.creation().select(CreationAction {
    ///         revision: state.revision,
    ///         player: state.player,
    ///         option: option.to_owned(),
    ///     })
    /// }
    /// ```
    pub fn select(&self, action: CreationAction) -> Result<CreationTicket, Error> {
        let input = action.bytes()?;
        let mut bytes = [0; 1 + CreationTicket::SIZE];
        let reply = request(self.0, INAPI_CREATION_SUBMIT, &input, &mut bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
        decode_fixed(reply).ok_or(Error::OutcomeUnknown)?
    }

    /// Check dispatch separately from any change to the model or label.
    pub fn status(&self, ticket: CreationTicket) -> Result<CreationStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; 3];
        decode_status(request(
            self.0,
            INAPI_CREATION_STATUS,
            &ticket.id.to_le_bytes(),
            &mut bytes,
        )?)
    }
}

#[cfg(test)]
mod tests;
