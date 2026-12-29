//! Passive Story notifications for one live character.
use super::*;
use crate::{INAPI_STATUS_CHANGE_BEGIN, INAPI_STATUS_CHANGE_NEXT, INAPI_STATUS_CHANGE_UNSUBSCRIBE};

crate::__gatekit_record! {
    /// A copy of one StatusApplied or StatusRemoved notification.
    /// The subscription identifies the character. Neither the action number
    /// nor the cause identifies a unique status instance.
    StatusChange {
        /// One for application, zero for removal.
        applied: u8,
        /// StatusData identifier, zero padded and terminated.
        definition: [u8; 128],
        /// Cause reported for this event. All zeros means no specific cause.
        cause: [u8; 16],
        /// The original application action. Scripted effects can report -1.
        action_id: i32,
    }
}

impl StatusChange {
    /// The exact Stats name, up to 127 visible ASCII bytes.
    pub fn name(&self) -> Option<&str> {
        reaction::identifier(&self.definition).filter(|name| !name.is_empty())
    }
}

impl server_watch::Sample for StatusChange {
    fn valid_at(&self, _: u64) -> bool {
        self.applied <= 1 && self.name().is_some()
    }
}

/// One notification and the new position in the subscription.
pub type StatusChangeUpdate = server_watch::Update<StatusChange>;

#[doc(hidden)]
pub const STATUS_CHANGE_UPDATE_SIZE: usize = StatusChangeUpdate::SIZE;

#[doc(hidden)]
pub fn encode_status_change_update(result: Result<Option<StatusChangeUpdate>, Error>) -> Vec<u8> {
    server_watch::encode_update(result)
}

/// A passive reader bound to one character, world and package generation.
#[must_use]
pub struct StatusChangeWatch(server_watch::Reader);

impl Game {
    /// Subscribe from a native key or research callback on the reference Steam build.
    /// One reader can listen at a time. There is no initial snapshot.
    /// Register before applying an effect to capture synchronous notifications.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, Game};
    /// async fn next_change(game: Game) -> Result<(), Error> {
    ///     let target = game.party().controlled()?.target();
    ///     let mut watch = game.watch_status_change(target)?;
    ///     let change = watch.next().await?.state;
    ///     let _observed = (change.name(), change.applied, change.cause, change.action_id);
    ///     watch.unsubscribe()
    /// }
    /// ```
    pub fn watch_status_change(&self, target: Target) -> Result<StatusChangeWatch, Error> {
        if target.world == 0 || target.instance == 0 || target.uuid == [0; 16] {
            return Err(Error::Invalid);
        }
        let id: ReactionSubscription = read_target(self.0, INAPI_STATUS_CHANGE_BEGIN, target)?;
        let watch = StatusChangeWatch(server_watch::Reader::new(self.0, id));
        if id.world != target.world {
            return Err(Error::Stale);
        }
        Ok(watch)
    }
}

impl StatusChangeWatch {
    /// Last delivered event position, initially zero.
    pub fn cursor(&self) -> ReactionCursor {
        self.0.cursor
    }

    /// Wait for the next event. Dropping the future cancels only the wait.
    pub async fn next(&mut self) -> Result<StatusChangeUpdate, Error> {
        self.0
            .next(
                INAPI_STATUS_CHANGE_NEXT,
                &mut [0; STATUS_CHANGE_UPDATE_SIZE],
            )
            .await
    }

    /// Consume one buffered event without sampling the character.
    pub fn try_next(&mut self) -> Result<Option<StatusChangeUpdate>, Error> {
        self.0.try_next(
            INAPI_STATUS_CHANGE_NEXT,
            &mut [0; STATUS_CHANGE_UPDATE_SIZE],
        )
    }

    /// Release the subscription. Dropping the reader also attempts release.
    pub fn unsubscribe(&mut self) -> Result<(), Error> {
        self.0.unsubscribe(INAPI_STATUS_CHANGE_UNSUBSCRIBE)
    }
}

impl Drop for StatusChangeWatch {
    fn drop(&mut self) {
        let _ = self.unsubscribe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: ReactionCursor = ReactionCursor {
        world: u64::MAX,
        session: (1 << 53) + 1,
        id: (1 << 53) + 2,
        position: 0,
    };

    fn decode(bytes: &[u8], cursor: ReactionCursor) -> Result<Option<StatusChangeUpdate>, Error> {
        server_watch::decode_update(bytes, cursor)
    }

    fn change(applied: u8) -> StatusChange {
        let mut definition = [0; 128];
        definition[..9].copy_from_slice(b"EXAMPLE_1");
        StatusChange {
            applied,
            definition,
            cause: [applied; 16],
            action_id: -1,
        }
    }

    #[test]
    fn repeated_events_keep_their_own_positions_and_signed_ids() {
        let mut previous = START;
        assert_eq!(
            decode(&encode_status_change_update(Ok(None)), previous),
            Ok(None)
        );
        for (position, applied) in [(1, 1), (2, 1), (3, 0)] {
            let row = StatusChangeUpdate {
                cursor: ReactionCursor { position, ..START },
                state: change(applied),
            };
            let bytes = encode_status_change_update(Ok(Some(row)));
            assert_eq!(bytes.len(), 183);
            assert_eq!(decode(&bytes, previous), Ok(Some(row)));
            assert_eq!(row.state.name(), Some("EXAMPLE_1"));
            assert_eq!(decode(&bytes, row.cursor), Err(Error::Changed));
            assert_eq!(
                decode(
                    &bytes,
                    ReactionCursor {
                        session: 2,
                        ..previous
                    }
                ),
                Err(Error::Stale)
            );
            previous = row.cursor;
        }
    }

    #[test]
    fn malformed_or_partial_status_is_never_an_event() {
        let row = StatusChangeUpdate {
            cursor: ReactionCursor {
                position: 1,
                ..START
            },
            state: change(1),
        };
        let bytes = encode_status_change_update(Ok(Some(row)));
        for n in 0..bytes.len() {
            assert_eq!(decode(&bytes[..n], START), Err(Error::Unavailable));
        }
        for offset in [34, 35, 45] {
            let mut corrupt = bytes.clone();
            corrupt[offset] = 2;
            assert_eq!(decode(&corrupt, START), Err(Error::Unavailable));
        }
        for definition in [[0; 128], [b'X'; 128]] {
            let mut invalid = row;
            invalid.state.definition = definition;
            assert_eq!(
                encode_status_change_update(Ok(Some(invalid))),
                [Error::Unavailable as u8]
            );
        }
    }
}
