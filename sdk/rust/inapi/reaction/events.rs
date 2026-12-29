//! Owned cursor-based delivery with optional one-shot wake notifications.
use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::{INAPI_COMBAT_BEGIN, INAPI_COMBAT_INITIAL};
use crate::{INAPI_COMBAT_NEXT, INAPI_COMBAT_SUBSCRIBE, INAPI_COMBAT_UNSUBSCRIBE};

impl Reply for ReactionSubscription {
    fn valid(&self) -> bool {
        ReactionSubscription::valid(self)
    }
}

/// Changes inferred from successive Host observations, independent of answer tickets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ReactionEvent {
    /// First verified state. An offer already present has no new appearance.
    Snapshot(Option<ReactionOffer>),
    Appeared(ReactionOffer),
    /// Replace the previous option for the same question.
    Changed(ReactionOffer),
    /// The last offer for a question that ended. The cause is unknown.
    Ended(ReactionOffer),
    /// Discard preceding state. Use this replacement snapshot or keep state unknown.
    Gap(Result<Option<ReactionOffer>, Error>),
}

impl ReactionEvent {
    /// State after this notification, including a possible loss of source availability.
    pub fn current(self) -> Result<Option<ReactionOffer>, Error> {
        match self {
            Self::Snapshot(value) => Ok(value),
            Self::Appeared(offer) | Self::Changed(offer) => Ok(Some(offer)),
            Self::Ended(_) => Ok(None),
            Self::Gap(result) => result,
        }
    }

    /// Payload including the original offer on Ended.
    pub fn offer(self) -> Result<Option<ReactionOffer>, Error> {
        match self {
            Self::Ended(offer) => Ok(Some(offer)),
            _ => self.current(),
        }
    }

    /// Variant name for reporting this reaction event.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Snapshot(_) => "Snapshot",
            Self::Appeared(_) => "Appeared",
            Self::Changed(_) => "Changed",
            Self::Ended(_) => "Ended",
            Self::Gap(_) => "Gap",
        }
    }
}

/// One immutable publication and its source position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReactionUpdate {
    pub cursor: ReactionCursor,
    pub event: ReactionEvent,
}

impl ReactionUpdate {
    /// Check cursor shape and consistency with any enclosed offer.
    pub fn valid(&self) -> bool {
        self.cursor.valid()
            && (self.cursor.position != 0 || matches!(self.event, ReactionEvent::Snapshot(_)))
            && match self.event.offer() {
                Ok(Some(offer)) => {
                    offer.valid()
                        && offer.world == self.cursor.world
                        && offer.session == self.cursor.session
                }
                _ => true,
            }
    }

    /// Check the reply against the exact request before advancing the reader.
    #[doc(hidden)]
    pub fn follows(&self, previous: Option<ReactionCursor>) -> bool {
        self.valid()
            && match (previous, self.event) {
                (None, ReactionEvent::Snapshot(_)) => true,
                (None, _) | (Some(_), ReactionEvent::Snapshot(_)) => false,
                (Some(cursor), event) => {
                    cursor.subscription() == self.cursor.subscription()
                        && self.cursor.position > cursor.position
                        && (matches!(event, ReactionEvent::Gap(_))
                            || cursor.position.checked_add(1) == Some(self.cursor.position))
                }
            }
    }
}

#[doc(hidden)]
pub const REACTION_UPDATE_SIZE: usize = 3 + ReactionCursor::SIZE + ReactionOffer::SIZE;

#[doc(hidden)]
pub fn encode_reaction_update(result: Result<Option<ReactionUpdate>, Error>) -> Vec<u8> {
    let update = match result {
        Err(error) => return vec![error as u8],
        Ok(None) => return vec![0, 0],
        Ok(Some(update)) if update.valid() => update,
        _ => return vec![Error::Unavailable as u8],
    };
    let tag = match update.event {
        ReactionEvent::Snapshot(_) => 1,
        ReactionEvent::Appeared(_) => 2,
        ReactionEvent::Changed(_) => 3,
        ReactionEvent::Ended(_) => 4,
        ReactionEvent::Gap(_) => 5,
    };
    let mut bytes = Vec::with_capacity(REACTION_UPDATE_SIZE);
    bytes.resize(2 + ReactionCursor::SIZE, 0);
    bytes[1] = tag;
    if update.cursor.encode(&mut bytes[2..]).is_none() {
        return vec![Error::Unavailable as u8];
    }
    match update.event.offer() {
        Ok(Some(offer)) => {
            bytes.push(255);
            let offset = bytes.len();
            bytes.resize(REACTION_UPDATE_SIZE, 0);
            if offer.encode(&mut bytes[offset..]).is_none() {
                return vec![Error::Unavailable as u8];
            }
        }
        Ok(None) => bytes.push(0),
        Err(error) => bytes.push(error as u8),
    }
    bytes
}

fn decode_update(
    bytes: &[u8],
    previous: Option<ReactionCursor>,
) -> Result<Option<ReactionUpdate>, Error> {
    let payload = payload(bytes)?;
    if payload == [0] && previous.is_some() {
        return Ok(None);
    }
    let (&tag, rest) = payload.split_first().ok_or(Error::Unavailable)?;
    let (head, body) = rest
        .split_at_checked(ReactionCursor::SIZE)
        .ok_or(Error::Unavailable)?;
    let cursor = ReactionCursor::decode(head).ok_or(Error::Unavailable)?;
    let state = match body {
        [0] => Ok(None),
        [255, bytes @ ..] => Ok(Some(
            ReactionOffer::decode(bytes).ok_or(Error::Unavailable)?,
        )),
        [code] => Err(Error::from_status(*code).ok_or(Error::Unavailable)?),
        _ => return Err(Error::Unavailable),
    };
    let event = match (tag, state) {
        (1, Ok(value)) => ReactionEvent::Snapshot(value),
        (2, Ok(Some(offer))) => ReactionEvent::Appeared(offer),
        (3, Ok(Some(offer))) => ReactionEvent::Changed(offer),
        (4, Ok(Some(offer))) => ReactionEvent::Ended(offer),
        (5, result) => ReactionEvent::Gap(result),
        _ => return Err(Error::Unavailable),
    };
    let update = ReactionUpdate { cursor, event };
    update
        .follows(previous)
        .then_some(Some(update))
        .ok_or(Error::Unavailable)
}

fn decode_snapshot(
    bytes: &[u8],
    expected: Option<ReactionSubscription>,
) -> Result<ReactionUpdate, Error> {
    let initial = decode_update(bytes, None)?.ok_or(Error::Unavailable)?;
    if expected.is_some_and(|id| id != initial.cursor.subscription()) {
        return Err(Error::Stale);
    }
    Ok(initial)
}

// Own the reader before arming the first wait. A failed or cancelled
// registration must release it even if no snapshot was ever delivered.
#[cfg(not(target_arch = "wasm32"))]
struct Reader {
    client: Client,
    subscription: ReactionSubscription,
    closed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Reader {
    fn input(&self) -> Result<[u8; ReactionSubscription::SIZE], Error> {
        let mut input = [0; ReactionSubscription::SIZE];
        self.subscription.encode(&mut input).ok_or(Error::Invalid)?;
        Ok(input)
    }

    fn close(&mut self) -> Result<ReactionSubscription, Error> {
        if !self.closed {
            let reply: ReactionSubscription =
                read(self.client, INAPI_COMBAT_UNSUBSCRIBE, &self.input()?)?;
            if reply != self.subscription {
                return Err(Error::Unavailable);
            }
            self.closed = true;
        }
        Ok(self.subscription)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Combat {
    /// Start observation and await the first verified snapshot, even on
    /// first use. A question already open can appear in the snapshot.
    /// Use [Self::subscribe] when only an immediate answer is useful.
    ///
    /// Poll this future from a native callback in the running world and
    /// resume it on wake. Drop it to cancel its reader. Source failures
    /// and world changes return an error, never an empty snapshot.
    ///
    /// ```no_run
    /// use gatekit_sdk::{Client, inapi::{Error, ReactionStream}};
    ///
    /// async fn observe(client: Client) -> Result<ReactionStream, Error> {
    ///     let stream = client.game().combat().subscribe_ready().await?;
    ///     client.log(&format!("{:?}", stream.initial()));
    ///     Ok(stream)
    /// }
    /// ```
    pub async fn subscribe_ready(&self) -> Result<ReactionStream, Error> {
        let subscription: ReactionSubscription = read(self.0, INAPI_COMBAT_BEGIN, &[])?;
        let reader = Reader {
            client: self.0,
            subscription,
            closed: false,
        };
        let cursor = ReactionCursor {
            world: subscription.world,
            session: subscription.session,
            id: subscription.id,
            position: 0,
        };
        super::super::wait::ready(self.0, INAPI_COMBAT_INITIAL, cursor).await?;
        let mut buffer = [0; REACTION_UPDATE_SIZE];
        let reply = request(self.0, INAPI_COMBAT_INITIAL, &reader.input()?, &mut buffer)?;
        let initial = decode_snapshot(reply, Some(subscription))?;
        Ok(ReactionStream {
            reader,
            initial,
            latest: initial,
        })
    }
}

/// Keep this reader between callbacks. Drop requests cancellation.
/// Release it on WORLD_LEAVE or SHUTDOWN before the client expires.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub struct ReactionStream {
    reader: Reader,
    initial: ReactionUpdate,
    latest: ReactionUpdate,
}

#[cfg(not(target_arch = "wasm32"))]
impl ReactionStream {
    /// Await one buffered or future change. First poll in a native world
    /// callback. Host schedules the wake on its event thread. Dropping this
    /// future cancels only the wait and leaves the cursor unchanged.
    pub async fn next(&mut self) -> Result<ReactionUpdate, Error> {
        if self.reader.closed {
            return Err(Error::Stale);
        }
        super::super::wait::next(self.reader.client, INAPI_COMBAT_NEXT, self.cursor(), || {
            self.next_event()
        })
        .await
    }

    /// First verified snapshot and its matching position.
    pub fn initial(&self) -> ReactionUpdate {
        self.initial
    }

    /// Position of the last delivered observation in this stream.
    pub fn cursor(&self) -> ReactionCursor {
        self.latest.cursor
    }

    /// Last delivered state, usable for an answer with the original client.
    /// Later updates may already be queued. Host rechecks the option on dispatch.
    pub fn current(&self) -> Result<Option<Reaction>, Error> {
        if self.reader.closed {
            return Err(Error::Stale);
        }
        Ok(self.latest.event.current()?.map(|offer| Reaction {
            client: self.reader.client,
            offer,
        }))
    }
}

query! {
    @emit REACTION_SUBSCRIBE, Combat::subscribe(&self) -> ReactionStream {
        let mut buffer = [0; REACTION_UPDATE_SIZE];
        let reply = request(self.0, INAPI_COMBAT_SUBSCRIBE, &[], &mut buffer)?;
        let initial = decode_snapshot(reply, None)?;
        let reader = Reader { client: self.0, subscription: initial.cursor.subscription(), closed: false };
        Ok(ReactionStream { reader, initial, latest: initial })
    }
    "inapi.combat.subscribe", "subscribe", &[], ReactionCursor as "ReactionUpdate",
    "Start observing Ask Opportunity Attack and receive its initial snapshot.",
    r#"let mut stream = game.combat().subscribe()?;
client.log(&format!("{:?}", stream.initial()));
// Keep stream between callbacks. On a later callback:
if let Some(update) = stream.next_event()? {
    client.log(&format!("{update:?}"));
}
stream.unsubscribe()?;"#,
    platform!(),
    "Enable Ask for Opportunity Attack. Use one armed main-hand option. Keep each subscription on the same client in the same world.",
    concat!(
        "A script waits for the first verified snapshot. In native Rust use combat.subscribe_ready().await? for the same behavior. ",
        "The direct command and native subscribe() require an immediate snapshot and can return Unavailable during setup. ",
        "Snapshot contains a cursor and the current offer or null at one position. Save cursor for inapi.combat.next and subscription for inapi.combat.unsubscribe. Host retains up to 128 readers."
    ),
    concat!(errors!(), " Ambiguous means no unique option. Changed means observations disagree."),
    "inapi.combat.subscribe []",
    guest: guest::ReactionStream<T> {
        let reply = self.0.request(INAPI_COMBAT_SUBSCRIBE, &[]).await?;
        let initial = decode_snapshot(&reply, None)?;
        Ok(guest::ReactionStream { client: self.0, initial, latest: initial, closed: false })
    },
    script: r#"let stream = game.combat().subscribe().await?;
let first = stream.initial();
let choice = stream.current()?.map(|row| (row.question, row.option));
emit(format!("{} {} {choice:?}", first.cursor.position, first.event.name()));"#
}

query! {
    @methods REACTION_NEXT, ReactionStream::next_event as next(&mut self) -> Option<ReactionUpdate> {
        if self.reader.closed {
            return Err(Error::Stale);
        }
        let mut input = [0; ReactionCursor::SIZE];
        self.cursor().encode(&mut input).ok_or(Error::Invalid)?;
        let mut buffer = [0; REACTION_UPDATE_SIZE];
        let reply = request(self.reader.client, INAPI_COMBAT_NEXT, &input, &mut buffer)?;
        let update = decode_update(reply, Some(self.cursor()))?;
        if let Some(value) = update {
            self.latest = value;
        }
        Ok(update)
    }
    "inapi.combat.next", "event", &["cursor"], ReactionCursor as "ReactionUpdate",
    "Read a buffered change. In a script, stream.next().await? waits for the next publication.",
    r#"let mut stream = game.combat().subscribe()?;
if let Some(update) = stream.next_event()? {
    client.log(update.event.name());
    let offer = stream.current()?;
}"#,
    platform!(),
    "Use the cursor returned by subscribe or the last update. Reusing a retained position replays the update. Advance only after receiving an update.",
    "Null means no update. Appeared and Changed supply the current option. Ended includes the last offer without establishing cause or ticket outcome. Gap replaces state after loss or source uncertainty. If error is present, state is unknown until recovery. Keep reading from the returned cursor.",
    errors!(),
    r#"inapi.combat.next [{"world":1,"session":"9007199254740993","id":"1","position":"0"}]"#,
    guest: ReactionUpdate {
        if self.closed {
            return Err(Error::Stale);
        }
        let bytes = guest::request(self.client, INAPI_COMBAT_NEXT, self.cursor()).await?;
        self.latest = decode_update(&bytes, Some(self.cursor()))?.ok_or(Error::Unavailable)?;
        Ok(self.latest)
    },
    script: r#"let mut stream = game.combat().subscribe().await?;
let first = stream.initial();
let choice = stream.current()?.map(|row| (row.question, row.option));
emit(format!("initial={} {} {choice:?}", first.cursor.position, first.event.name()));
let update = stream.next().await?;
let choice = update.event.offer().map(|offer| offer.map(|row| (row.question, row.option)));
emit(format!("{} {} {choice:?}", update.cursor.position, update.event.name()));"#
}

query! {
    @emit REACTION_UNSUBSCRIBE, ReactionStream::unsubscribe(&mut self) -> ReactionSubscription {
        self.reader.close()
    }
    "inapi.combat.unsubscribe", "cancel", &["subscription"], ReactionSubscription,
    "Stop one reader without cancelling an answer or another subscription.",
    "let mut stream = game.combat().subscribe()?;\nstream.unsubscribe()?;",
    platform!(),
    "Use the subscription returned to the same owner. Drop requests cancellation in native Rust. A script releases the reader on explicit unsubscribe, replacement or task exit.",
    "Returns the subscription identity. Repeating cancellation in the same world is harmless. A delivery already copied out can finish. The subscription expires on world leave or owner retirement.",
    errors!(),
    r#"inapi.combat.unsubscribe [{"world":1,"session":"9007199254740993","id":"1"}]"#,
    guest: ReactionSubscription {
        let subscription = self.cursor().subscription();
        if !self.closed {
            let bytes = guest::request(self.client, INAPI_COMBAT_UNSUBSCRIBE, subscription).await?;
            if decode::<ReactionSubscription>(&bytes)? != subscription {
                return Err(Error::Unavailable);
            }
            self.closed = true;
        }
        Ok(subscription)
    },
    script: r#"let mut stream = game.combat().subscribe().await?;
let closed = stream.unsubscribe().await?;
emit(format!("{closed:?}"));"#
}

#[cfg(test)]
mod tests {
    use super::{super::tests::OFFER, *};
    use ReactionEvent::{Appeared, Changed, Ended, Gap, Snapshot};

    const START: ReactionCursor = ReactionCursor {
        world: OFFER.world,
        session: OFFER.session,
        id: u64::MAX,
        position: 0,
    };

    fn update(position: u64, event: ReactionEvent) -> ReactionUpdate {
        ReactionUpdate {
            cursor: ReactionCursor { position, ..START },
            event,
        }
    }

    #[test]
    fn readiness_requires_a_snapshot_for_the_reserved_reader() {
        let expected = START.subscription();
        for state in [None, Some(OFFER)] {
            let snapshot = update(17, Snapshot(state));
            let reply = encode_reaction_update(Ok(Some(snapshot)));
            assert_eq!(decode_snapshot(&reply, Some(expected)), Ok(snapshot));
            for other in [
                ReactionSubscription {
                    world: expected.world - 1,
                    ..expected
                },
                ReactionSubscription {
                    session: expected.session - 1,
                    ..expected
                },
                ReactionSubscription {
                    id: expected.id - 1,
                    ..expected
                },
            ] {
                assert_eq!(decode_snapshot(&reply, Some(other)), Err(Error::Stale));
            }
        }
        for row in [
            None,
            Some(update(3, Appeared(OFFER))),
            Some(update(8, Gap(Ok(None)))),
        ] {
            let reply = encode_reaction_update(Ok(row));
            assert_eq!(
                decode_snapshot(&reply, Some(expected)),
                Err(Error::Unavailable)
            );
        }
        for error in [
            Error::Busy,
            Error::NoWorld,
            Error::Unavailable,
            Error::Changed,
            Error::Ambiguous,
        ] {
            assert_eq!(decode_snapshot(&[error as u8], Some(expected)), Err(error));
        }
    }

    #[test]
    fn reaction_stream_distinguishes_idle_empty_closed_and_unknown() {
        assert_eq!(REACTION_UPDATE_SIZE, 403);
        assert_eq!(decode_update(&[0, 0], Some(START)), Ok(None));
        assert_eq!(decode_update(&[0, 0], None), Err(Error::Unavailable));
        assert_eq!(
            decode_update(&[Error::Stale as u8], Some(START)),
            Err(Error::Stale)
        );
        assert_eq!(
            decode_update(&[Error::Stale as u8, 0], Some(START)),
            Err(Error::Unavailable)
        );
        for event in [
            Snapshot(None),
            Snapshot(Some(OFFER)),
            Appeared(OFFER),
            Changed(OFFER),
            Ended(OFFER),
            Gap(Ok(Some(OFFER))),
            Gap(Ok(None)),
            Gap(Err(Error::Ambiguous)),
        ] {
            let initial = matches!(event, Snapshot(_));
            let row = update(u64::from(!initial), event);
            let encoded = encode_reaction_update(Ok(Some(row)));
            let previous = (!initial).then_some(START);
            assert_eq!(decode_update(&encoded, previous), Ok(Some(row)));
            for end in 0..encoded.len() {
                assert_eq!(
                    decode_update(&encoded[..end], previous),
                    Err(Error::Unavailable)
                );
            }
            let mut extra = encoded;
            extra.push(0);
            assert_eq!(decode_update(&extra, previous), Err(Error::Unavailable));
        }
        assert_eq!(Ended(OFFER).current(), Ok(None));
        assert_eq!(Ended(OFFER).offer(), Ok(Some(OFFER)));
        assert_eq!(Gap(Err(Error::Ambiguous)).current(), Err(Error::Ambiguous));
        let id = START.subscription();
        assert_eq!(decode::<ReactionSubscription>(&encode(Ok(id))), Ok(id));
        assert_eq!(
            decode::<ReactionSubscription>(&[0; 25]),
            Err(Error::Unavailable)
        );
    }

    #[test]
    fn reaction_stream_rejects_crossed_readers_missing_positions_and_foreign_offers() {
        let encoded = encode_reaction_update(Ok(Some(update(1, Appeared(OFFER)))));
        assert_eq!(encoded.len(), 403);
        assert_eq!(encoded[..2], [0, 2]);
        assert_eq!(encoded[2..10], OFFER.world.to_le_bytes());
        assert_eq!(encoded[10..18], OFFER.session.to_le_bytes());
        assert_eq!(encoded[18..26], START.id.to_le_bytes());
        assert_eq!(encoded[26..34], 1_u64.to_le_bytes());
        assert_eq!(encoded[34], 255);
        assert_eq!(&encoded[35..], &encode_reactions(Ok(Some(OFFER)))[5..]);
        assert_eq!(decode_update(&encoded, None), Err(Error::Unavailable));
        for offset in [1, 2, 10, 18, 26, 34, 35, 43] {
            let mut damaged = encoded.clone();
            damaged[offset] ^= 128;
            assert_eq!(
                decode_update(&damaged, Some(START)),
                Err(Error::Unavailable)
            );
        }
        let invalid = ReactionOffer { world: 1, ..OFFER };
        assert_eq!(
            encode_reaction_update(Ok(Some(update(1, Changed(invalid))))),
            [Error::Unavailable as u8]
        );
        assert!(!update(1, Snapshot(None)).follows(Some(START)));
        assert!(!update(2, Appeared(OFFER)).follows(Some(START)));
        let gap = update(u64::MAX, Gap(Ok(Some(OFFER))));
        assert!(gap.follows(Some(START)));
        assert!(!gap.follows(Some(gap.cursor)));
        assert!(!update(1, Changed(OFFER)).follows(Some(gap.cursor)));
    }
}
