//! Server observations of the DefaultCharacter CombatCower behavior.
use super::*;
use crate::{INAPI_COWER_BEGIN, INAPI_COWER_COMMAND, INAPI_COWER_NEXT, INAPI_COWER_UNSUBSCRIBE};

crate::__gatekit_record! {
    /// Server flags and status sampled together. Boolean values are zero or one.
    CowerState {
        /// GLO_State_Cowering, the behavior's decision.
        cowering: u32,
        /// GLO_State_NoCower, the input to the choice.
        no_cower: u32,
        /// Whether ANIM_COWER is active.
        status: u32,
        /// Zero for the baseline or a passive change. Otherwise the request
        /// that obtained this sample, possibly before the behavior reacted.
        request: u64,
    }
}

impl CowerState {
    /// Check that all three flags use zero or one.
    pub fn valid(&self) -> bool {
        self.cowering <= 1 && self.no_cower <= 1 && self.status <= 1
    }
}

impl server_watch::Sample for CowerState {
    fn valid_at(&self, position: u64) -> bool {
        self.valid() && (position != 1 || self.request == 0)
    }
}

/// A server sample at one position in the reader's history.
pub type CowerUpdate = server_watch::Update<CowerState>;

/// Operation 0 samples, 1 suppresses cowering and 2 restores the input.
/// An echo acknowledges admission only.
pub type CowerCommand = server_watch::Command<INAPI_COWER_COMMAND>;

#[doc(hidden)]
pub const COWER_UPDATE_SIZE: usize = CowerUpdate::SIZE;

#[doc(hidden)]
pub fn encode_cower_update(result: Result<Option<CowerUpdate>, Error>) -> Vec<u8> {
    server_watch::encode_update(result)
}

/// A single reader tied to its original server source and NPC.
#[must_use]
pub struct CowerWatch(server_watch::Reader);

impl Game {
    /// Follow one living, on-stage NPC outside the party and combat in an
    /// offline world with one local player. Requires an enabled DefaultCharacter
    /// Anubis configuration. Changes between server observations can merge.
    /// Supply the exact target from [World::nearby]. Wait for position 1
    /// before issuing a command. A gap ends continuity. On [Error::Changed]
    /// close this reader and start a new one. On [Error::Stale] rediscover the NPC.
    ///
    /// ```no_run
    /// use gatekit_sdk::{Client, inapi::{Error, Target}};
    /// async fn observe(client: Client, npc: Target) -> Result<(), Error> {
    ///     let mut watch = client.game().watch_cower(npc)?;
    ///     let baseline = watch.next().await?;
    ///     client.log(&format!("initial {:?}", baseline.state));
    ///     watch.sample(1)?;
    ///     loop {
    ///         let row = watch.next().await?;
    ///         client.log(&format!("{:?}", row.state));
    ///         if row.state.request == 1 { break; }
    ///     }
    ///     watch.unsubscribe()
    /// }
    /// ```
    pub fn watch_cower(&self, target: Target) -> Result<CowerWatch, Error> {
        if target.world == 0 || target.uuid == [0; 16] || target.instance == 0 {
            return Err(Error::Invalid);
        }
        let id: ReactionSubscription = read_target(self.0, INAPI_COWER_BEGIN, target)?;
        let watch = CowerWatch(server_watch::Reader::new(self.0, id));
        if id.world != target.world {
            return Err(Error::Stale);
        }
        Ok(watch)
    }
}

impl CowerWatch {
    /// Position of the last delivered observation, initially zero.
    pub fn cursor(&self) -> ReactionCursor {
        self.0.cursor
    }

    /// Await the baseline, a passive change or a requested read. Poll in a
    /// native callback. Dropping the future cancels only this wait.
    pub async fn next(&mut self) -> Result<CowerUpdate, Error> {
        self.0
            .next(INAPI_COWER_NEXT, &mut [0; COWER_UPDATE_SIZE])
            .await
    }

    /// Consume one buffered sample without triggering an engine read.
    pub fn try_next(&mut self) -> Result<Option<CowerUpdate>, Error> {
        self.0
            .try_next(INAPI_COWER_NEXT, &mut [0; COWER_UPDATE_SIZE])
    }

    /// Request a direct server read. Supply a strictly increasing, nonzero
    /// number across all three commands, even after an error. Await the
    /// matching [CowerState::request] before sending another command. On
    /// [Error::OutcomeUnknown] check the NPC independently. Never replay a write.
    pub fn sample(&mut self, request: u64) -> Result<(), Error> {
        self.command(0, request)
    }

    /// Temporarily set GLO_State_NoCower. Confirm both the decision and
    /// status separately with [Self::next], then use [Self::restore].
    ///
    /// For a cowering NPC, after reading the baseline, submit the change
    /// once. An input change can precede the decision and status changes.
    /// Keep the reader alive through restoration.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{CowerWatch, Error};
    /// async fn release_after_change(watch: &mut CowerWatch) -> Result<(), Error> {
    ///     watch.suppress(1)?;
    ///     let mut sampled = false;
    ///     loop {
    ///         let state = watch.next().await?.state;
    ///         sampled |= state.request == 1;
    ///         if sampled && (state.no_cower, state.cowering, state.status) == (1, 0, 0) {
    ///             break;
    ///         }
    ///     }
    ///     watch.restore(2)?;
    ///     loop {
    ///         let state = watch.next().await?.state;
    ///         if state.request == 2 && state.no_cower == 0 { return Ok(()); }
    ///     }
    /// }
    /// ```
    ///
    /// Keep a separate way to request restoration if the expected choice
    /// never occurs. Releasing the input leaves the next decision to Anubis.
    pub fn suppress(&mut self, request: u64) -> Result<(), Error> {
        self.command(1, request)
    }

    /// Release the change to GLO_State_NoCower. Observe the resulting state
    /// before closing the reader. A command echo cannot confirm execution.
    pub fn restore(&mut self, request: u64) -> Result<(), Error> {
        self.command(2, request)
    }

    fn command(&mut self, operation: u32, number: u64) -> Result<(), Error> {
        self.0.command::<INAPI_COWER_COMMAND>(operation, number)
    }

    /// Close this reader and cancel pending work. Never use cancellation
    /// as evidence that an already dispatched change was reversed.
    pub fn unsubscribe(&mut self) -> Result<(), Error> {
        self.0.unsubscribe(INAPI_COWER_UNSUBSCRIBE)
    }
}

impl Drop for CowerWatch {
    fn drop(&mut self) {
        let _ = self.unsubscribe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_update(bytes: &[u8], previous: ReactionCursor) -> Result<Option<CowerUpdate>, Error> {
        server_watch::decode_update(bytes, previous)
    }

    const START: ReactionCursor = ReactionCursor {
        world: 1 << 53,
        session: (1 << 53) + 1,
        id: u64::MAX,
        position: 0,
    };
    const BASE: CowerUpdate = CowerUpdate {
        cursor: ReactionCursor {
            position: 1,
            ..START
        },
        state: CowerState {
            cowering: 1,
            no_cower: 0,
            status: 1,
            request: 0,
        },
    };

    #[test]
    fn baseline_passive_change_and_direct_sample_are_distinct() {
        let mut row = BASE;
        let mut previous = START;
        for (position, request, status) in [(1, 0, 1), (2, 0, 0), (3, u64::MAX, 0)] {
            row.cursor.position = position;
            row.state.request = request;
            row.state.status = status;
            let bytes = encode_cower_update(Ok(Some(row)));
            assert_eq!(bytes.len(), 54);
            assert_eq!(decode_update(&bytes, previous), Ok(Some(row)));
            previous = row.cursor;
        }
        assert_eq!(
            decode_update(&encode_cower_update(Ok(None)), previous),
            Ok(None)
        );
        assert_eq!(
            decode_update(&encode_cower_update(Err(Error::Busy)), previous),
            Err(Error::Busy)
        );
    }

    #[test]
    fn stale_reader_gap_and_malformed_boolean_never_produce_samples() {
        let bytes = encode_cower_update(Ok(Some(BASE)));
        for previous in [
            ReactionCursor {
                world: START.world + 1,
                ..START
            },
            ReactionCursor {
                session: START.session + 1,
                ..START
            },
            ReactionCursor {
                id: START.id - 1,
                ..START
            },
        ] {
            assert_eq!(decode_update(&bytes, previous), Err(Error::Stale));
        }
        assert_eq!(decode_update(&bytes, BASE.cursor), Err(Error::Changed));
        let mut gap = BASE;
        gap.cursor.position = 2;
        assert_eq!(
            decode_update(&encode_cower_update(Ok(Some(gap))), START),
            Err(Error::Changed)
        );
        for n in 0..bytes.len() {
            assert_eq!(decode_update(&bytes[..n], START), Err(Error::Unavailable));
        }
        for offset in [34, 38, 42, 46] {
            let mut damaged = bytes.clone();
            damaged[offset] = 2;
            assert_eq!(decode_update(&damaged, START), Err(Error::Unavailable));
        }
    }

    #[test]
    fn command_echo_checks_cursor_operation_and_request_even_above_fifty_three_bits() {
        let cmd = CowerCommand {
            cursor: BASE.cursor,
            operation: 1,
            request: (1 << 53) + 1,
        };
        let bytes = encode(Ok(cmd));
        assert_eq!(bytes.len(), 45);
        assert_eq!(cmd.check_echo(&bytes), Ok(()));
        for offset in [1, 9, 17, 25, 33, 37] {
            let mut other = bytes.clone();
            other[offset] ^= 1;
            assert_eq!(cmd.check_echo(&other), Err(Error::OutcomeUnknown));
        }
        assert_eq!(cmd.check_echo(&bytes[..44]), Err(Error::OutcomeUnknown));
        assert_eq!(
            cmd.check_echo(&encode::<CowerCommand>(Err(Error::Stale))),
            Err(Error::Stale)
        );
        for invalid in [
            CowerCommand {
                cursor: START,
                ..cmd
            },
            CowerCommand {
                operation: 3,
                ..cmd
            },
            CowerCommand { request: 0, ..cmd },
        ] {
            assert!(invalid.encode(&mut [0; CowerCommand::SIZE]).is_none());
        }
    }
}
