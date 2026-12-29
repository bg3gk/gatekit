//! One object flag on the controlled character in the active Story.
use super::*;
use crate::{
    INAPI_STORY_FLAG_BEGIN, INAPI_STORY_FLAG_COMMAND, INAPI_STORY_FLAG_NEXT,
    INAPI_STORY_FLAG_UNSUBSCRIBE,
};

/// An object flag in the default Story instance. Both UUIDs use canonical order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StoryFlag {
    /// Original controlled character, including world and instance.
    pub target: Target,
    /// Supported flag definition, independent of the actor UUID.
    pub uuid: [u8; 16],
}

impl StoryFlag {
    /// Whether this character has investigated the brine pool in the Nursery.
    pub const INVESTIGATED_POOL: [u8; 16] =
        0x62211be4_0313_4bce_b14a_3e4bfd409235_u128.to_be_bytes();

    pub const SIZE: usize = Target::SIZE + 16;

    /// Check the supported definition and identifier shape. Host checks control and lifetime.
    pub fn valid(&self) -> bool {
        self.uuid == Self::INVESTIGATED_POOL
            && self.target.world != 0
            && self.target.uuid != [0; 16]
            && self.target.instance != 0
    }

    /// Encode the checked target and flag UUID into exactly [Self::SIZE] bytes.
    pub fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        if !self.valid() || bytes.len() != Self::SIZE {
            return None;
        }
        let (target, uuid) = bytes.split_at_mut(Target::SIZE);
        self.target.encode(target)?;
        uuid.copy_from_slice(&self.uuid);
        Some(())
    }

    /// Decode the target and check the supported flag definition.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (target, uuid) = bytes.split_at_checked(Target::SIZE)?;
        let flag = Self {
            target: Target::decode(target)?,
            uuid: uuid.try_into().ok()?,
        };
        flag.valid().then_some(flag)
    }
}

crate::__gatekit_record! {
    /// One server observation of the selected object flag.
    StoryFlagState {
        /// Zero means clear, one means set. An unavailable read produces an error.
        set: u32,
        /// Zero for the baseline and passive changes. Otherwise the command number.
        request: u64,
    }
}

impl StoryFlagState {
    /// Check that the observation represents a clear or set flag.
    pub fn valid(&self) -> bool {
        self.set <= 1
    }
}

impl server_watch::Sample for StoryFlagState {
    fn valid_at(&self, position: u64) -> bool {
        self.valid() && (position != 1 || self.request == 0)
    }
}

/// One flag observation and its reader position.
pub type StoryFlagUpdate = server_watch::Update<StoryFlagState>;

/// Operation 0 reads the flag, 1 sets it and 2 clears it. Both writes are Cheats.
/// An echo acknowledges admission only.
pub type StoryFlagCommand = server_watch::Command<INAPI_STORY_FLAG_COMMAND>;

#[doc(hidden)]
pub const STORY_FLAG_UPDATE_SIZE: usize = StoryFlagUpdate::SIZE;

#[doc(hidden)]
pub fn encode_story_flag_update(result: Result<Option<StoryFlagUpdate>, Error>) -> Vec<u8> {
    server_watch::encode_update(result)
}

/// A reader tied to the original flag, character, package generation and world.
#[must_use]
pub struct StoryFlagWatch(server_watch::Reader);

impl Game {
    /// Observe [StoryFlag::INVESTIGATED_POOL] for one controlled character in
    /// an offline world on the reference Steam build. Start from a native key or
    /// research callback. Await the baseline before issuing any command.
    ///
    /// A stale actor or a gap ends continuity. Close the reader, check the
    /// current character and obtain a fresh baseline before proceeding.
    ///
    /// ```no_run
    /// use gatekit_sdk::{Client, inapi::{Error, StoryFlag}};
    /// async fn observe(client: Client) -> Result<(), Error> {
    ///     let game = client.game();
    ///     let mut watch = game.watch_story_flag(StoryFlag {
    ///         target: game.party().controlled()?.target(),
    ///         uuid: StoryFlag::INVESTIGATED_POOL,
    ///     })?;
    ///     let initial = watch.next().await?;
    ///     client.log(&format!("initial {:?}", initial.state));
    ///     watch.sample(1)?;
    ///     loop {
    ///         let row = watch.next().await?;
    ///         if row.state.request == 1 {
    ///             client.log(&format!("direct read {:?}", row.state));
    ///             break;
    ///         }
    ///     }
    ///     watch.unsubscribe()
    /// }
    /// ```
    pub fn watch_story_flag(&self, flag: StoryFlag) -> Result<StoryFlagWatch, Error> {
        let mut input = [0; StoryFlag::SIZE];
        flag.encode(&mut input).ok_or(Error::Invalid)?;
        let id: ReactionSubscription = read(self.0, INAPI_STORY_FLAG_BEGIN, &input)?;
        let watch = StoryFlagWatch(server_watch::Reader::new(self.0, id));
        if id.world != flag.target.world {
            return Err(Error::Stale);
        }
        Ok(watch)
    }
}

impl StoryFlagWatch {
    /// Position of the last delivered observation, initially zero.
    pub fn cursor(&self) -> ReactionCursor {
        self.0.cursor
    }

    /// Await a server observation. Dropping this future cancels only the wait.
    pub async fn next(&mut self) -> Result<StoryFlagUpdate, Error> {
        self.0
            .next(INAPI_STORY_FLAG_NEXT, &mut [0; STORY_FLAG_UPDATE_SIZE])
            .await
    }

    /// Consume one buffered observation without requesting an engine read.
    pub fn try_next(&mut self) -> Result<Option<StoryFlagUpdate>, Error> {
        self.0
            .try_next(INAPI_STORY_FLAG_NEXT, &mut [0; STORY_FLAG_UPDATE_SIZE])
    }

    /// Request a fresh read. Use strictly increasing nonzero request numbers
    /// across all three commands. Await the matching [StoryFlagState::request]
    /// before submitting another command. Never replay an uncertain write.
    pub fn sample(&mut self, request: u64) -> Result<(), Error> {
        self.0.command::<INAPI_STORY_FLAG_COMMAND>(0, request)
    }

    /// Cheat. Request a change from clear to set at this cursor. Follow the
    /// request rules for [Self::sample]. Verify the effect separately.
    pub fn set(&mut self, request: u64) -> Result<(), Error> {
        self.0.command::<INAPI_STORY_FLAG_COMMAND>(1, request)
    }

    /// Cheat. Request a change from set to clear at this cursor. Follow the
    /// request rules for [Self::sample]. This cannot undo other Story effects.
    pub fn clear(&mut self, request: u64) -> Result<(), Error> {
        self.0.command::<INAPI_STORY_FLAG_COMMAND>(2, request)
    }

    /// Release the reader. Closing or dropping it leaves dispatched changes in place.
    pub fn unsubscribe(&mut self) -> Result<(), Error> {
        self.0.unsubscribe(INAPI_STORY_FLAG_UNSUBSCRIBE)
    }
}

impl Drop for StoryFlagWatch {
    fn drop(&mut self) {
        let _ = self.unsubscribe();
    }
}

#[cfg(test)]
mod tests;
