//! Ordinary client HP at publication boundaries.
use super::*;
use crate::INAPI_HEALTH_SUBSCRIBE;
#[cfg(not(target_arch = "wasm32"))]
use crate::{INAPI_HEALTH_NEXT, INAPI_HEALTH_UNSUBSCRIBE};

/// A position in one health subscription. Keep the session and world intact.
pub type HealthCursor = ReactionCursor;
/// Identifies one reader within the health service.
pub type HealthSubscription = ReactionSubscription;

crate::__gatekit_record! {
    /// Ordinary hit points. Neither temporary HP nor sampling metadata affect equality.
    HitPoints { current: i32, maximum: i32 }
}

impl From<Health> for HitPoints {
    fn from(value: Health) -> Self {
        Self {
            current: value.current,
            maximum: value.maximum,
        }
    }
}

/// Multiple engine writes can merge before one observation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HealthEvent {
    Snapshot(HitPoints),
    Changed(HitPoints),
    /// The original identity was lost. No further observations follow.
    Ended,
    /// Discard prior state. An error means unknown until a new baseline arrives.
    Gap(Result<Option<HitPoints>, Error>),
}

impl HealthEvent {
    /// Current HP, permanent loss of this target, or an unknown state.
    pub fn current(self) -> Result<Option<HitPoints>, Error> {
        match self {
            Self::Snapshot(h) | Self::Changed(h) => Ok(Some(h)),
            Self::Ended => Ok(None),
            Self::Gap(state) => state,
        }
    }

    /// Variant name for reporting this health event.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Snapshot(_) => "Snapshot",
            Self::Changed(_) => "Changed",
            Self::Ended => "Ended",
            Self::Gap(_) => "Gap",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HealthUpdate {
    pub cursor: HealthCursor,
    pub event: HealthEvent,
}

impl HealthUpdate {
    #[doc(hidden)]
    pub fn follows(&self, previous: Option<HealthCursor>) -> bool {
        self.cursor.valid()
            && match (previous, self.event) {
                (None, HealthEvent::Snapshot(_)) => true,
                (None, _) | (Some(_), HealthEvent::Snapshot(_)) => false,
                (Some(c), event) => {
                    c.subscription() == self.cursor.subscription()
                        && self.cursor.position > c.position
                        && (matches!(event, HealthEvent::Gap(_))
                            || c.position.checked_add(1) == Some(self.cursor.position))
                }
            }
    }
}

#[doc(hidden)]
pub const HEALTH_UPDATE_SIZE: usize = 3 + HealthCursor::SIZE + HitPoints::SIZE;

#[doc(hidden)]
pub fn encode_health_update(result: Result<Option<HealthUpdate>, Error>) -> Vec<u8> {
    let update = match result {
        Err(error) => return vec![error as u8],
        Ok(None) => return vec![0, 0],
        Ok(Some(update)) => update,
    };
    let mut bytes = vec![0; 2 + HealthCursor::SIZE];
    bytes[1] = match update.event {
        HealthEvent::Snapshot(_) => 1,
        HealthEvent::Changed(_) => 2,
        HealthEvent::Ended => 3,
        HealthEvent::Gap(_) => 4,
    };
    if update.cursor.encode(&mut bytes[2..]).is_none() {
        return vec![Error::Unavailable as u8];
    }
    match update.event.current() {
        Ok(Some(value)) => {
            bytes.push(255);
            let offset = bytes.len();
            bytes.resize(HEALTH_UPDATE_SIZE, 0);
            if value.encode(&mut bytes[offset..]).is_none() {
                return vec![Error::Unavailable as u8];
            }
        }
        Ok(None) => bytes.push(0),
        Err(error) => bytes.push(error as u8),
    }
    bytes
}

pub(super) fn decode_update(
    bytes: &[u8],
    previous: Option<HealthCursor>,
) -> Result<Option<HealthUpdate>, Error> {
    let payload = payload(bytes)?;
    if payload == [0] && previous.is_some() {
        return Ok(None);
    }
    let (&tag, rest) = payload.split_first().ok_or(Error::Unavailable)?;
    let (head, body) = rest
        .split_at_checked(HealthCursor::SIZE)
        .ok_or(Error::Unavailable)?;
    let cursor = HealthCursor::decode(head).ok_or(Error::Unavailable)?;
    let state = match body {
        [0] => Ok(None),
        [255, bytes @ ..] => Ok(Some(HitPoints::decode(bytes).ok_or(Error::Unavailable)?)),
        [code] => Err(Error::from_status(*code).ok_or(Error::Unavailable)?),
        _ => return Err(Error::Unavailable),
    };
    let event = match (tag, state) {
        (1, Ok(Some(h))) => HealthEvent::Snapshot(h),
        (2, Ok(Some(h))) => HealthEvent::Changed(h),
        (3, Ok(None)) => HealthEvent::Ended,
        (4, state) => HealthEvent::Gap(state),
        _ => return Err(Error::Unavailable),
    };
    let update = HealthUpdate { cursor, event };
    update
        .follows(previous)
        .then_some(Some(update))
        .ok_or(Error::Unavailable)
}

/// An independent reader pinned to the original character. Release on world leave or shutdown.
#[cfg(not(target_arch = "wasm32"))]
#[must_use]
pub struct HealthWatch {
    client: Client,
    initial: HealthUpdate,
    latest: HealthUpdate,
    closed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl HealthWatch {
    /// Snapshot and position captured together during registration.
    pub fn initial(&self) -> HealthUpdate {
        self.initial
    }
    /// Position of the last delivered health observation.
    pub fn cursor(&self) -> HealthCursor {
        self.latest.cursor
    }

    /// Wait for one publication. Dropping the future cancels only this wait.
    /// Poll first in a native callback. Never block the game thread.
    pub async fn next(&mut self) -> Result<HealthUpdate, Error> {
        self.check()?;
        wait::next(self.client, INAPI_HEALTH_NEXT, self.cursor(), || {
            self.try_next()
        })
        .await
    }

    fn check(&self) -> Result<(), Error> {
        if self.closed || self.latest.event.current() == Ok(None) {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for HealthWatch {
    fn drop(&mut self) {
        let _ = self.unsubscribe();
    }
}

macro_rules! platform {
    () => {
        concat!(
            "Native Windows x64, Steam ",
            reference_build!(),
            ", Vulkan or DX11. One local player offline."
        )
    };
}
macro_rules! errors { () => { "Unavailable means unverified data or source. Stale means the target, world or reader expired. Busy means contention. Capacity means the reader limit was reached." }; }

query! {
    @emit HEALTH_SUBSCRIBE, Character::watch_health(&self) -> HealthWatch {
        let mut input = [0; Target::SIZE];
        self.target().encode(&mut input).ok_or(Error::Invalid)?;
        let mut buffer = [0; HEALTH_UPDATE_SIZE];
        let reply=request(self.client, INAPI_HEALTH_SUBSCRIBE, &input,&mut buffer)?;
        let initial=decode_update(reply,None)?.ok_or(Error::Unavailable)?;
        if initial.cursor.world != self.world { return Err(Error::Stale); }
        Ok(HealthWatch{client:self.client,initial,latest:initial,closed:false})
    }
    "inapi.character.watch_health", "subscribe", &["target"], HealthCursor as "HealthUpdate",
    "Observe ordinary hit points for the saved character, even after switching control.",
    "let hero = game.party().controlled()?;\nlet mut watch = hero.watch_health()?;\nclient.log(&format!(\"{:?}\", watch.initial()));\nwatch.unsubscribe()?;",
    platform!(),
    "After WORLD_ENTER use the world, UUID and instance from party.controlled. Keep the reader on its original client.",
    "Snapshot supplies current and maximum HP with a cursor. Keep cursor for health.try_next and subscription for health.unsubscribe. Temporary HP do not affect equality.",
    errors!(),
    r#"inapi.character.watch_health [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"}]"#,
    guest: guest::HealthWatch<T> {
        let bytes = guest::request(self.client, INAPI_HEALTH_SUBSCRIBE, self.target()).await?;
        let initial = decode_update(&bytes, None)?.ok_or(Error::Unavailable)?;
        if initial.cursor.world != self.world { return Err(Error::Stale); }
        Ok(guest::HealthWatch { client: self.client, initial, latest: initial, closed: false })
    }, script: concat!(selected!(), "let mut watch = hero.watch_health().await?;\nemit(format!(\"{:?}\", watch.initial().event));\nemit(format!(\"{:?}\", watch.next().await?.event));")
}

query! {
    @emit HEALTH_NEXT, HealthWatch::try_next(&mut self) -> Option<HealthUpdate> {
        self.check()?;
        let mut input=[0;HealthCursor::SIZE];
        self.cursor().encode(&mut input).ok_or(Error::Invalid)?;
        let mut buffer=[0;HEALTH_UPDATE_SIZE];
        let reply=request(self.client,INAPI_HEALTH_NEXT,&input,&mut buffer)?;
        let update=decode_update(reply,Some(self.cursor()))?;
        if let Some(value)=update { self.latest=value; }
        Ok(update)
    }
    "inapi.health.try_next","event",&["cursor"],HealthCursor as "HealthUpdate",
    "Read one queued HP observation without sampling the character.",
    "let mut watch = game.party().controlled()?.watch_health()?;\nif let Some(update) = watch.try_next()? { client.log(update.event.name()); }",
    platform!(),
    "Pass the latest cursor. In Rust use watch.next().await to sleep until a change.",
    "Null means idle. Changed replaces HP. Several writes can coalesce. A delta alone gives no cause. Gap replaces prior state after overrun or uncertainty. An error inside Gap means unknown until recovery. Ended or a gap with absent HP and no error means permanent loss.",
    errors!(),
    r#"inapi.health.try_next [{"world":1,"session":"9007199254740993","id":"1","position":"0"}]"#
}

query! {
    @emit HEALTH_UNSUBSCRIBE, HealthWatch::unsubscribe(&mut self) -> HealthSubscription {
        let subscription=self.cursor().subscription();
        if !self.closed {
            let mut input=[0;HealthSubscription::SIZE];
            subscription.encode(&mut input).ok_or(Error::Invalid)?;
            let reply:HealthSubscription=read(self.client,INAPI_HEALTH_UNSUBSCRIBE,&input)?;
            if reply!=subscription {return Err(Error::Unavailable);}
            self.closed=true;
        }
        Ok(subscription)
    }
    "inapi.health.unsubscribe","cancel",&["subscription"],HealthSubscription,
    "Stop one health reader and release its pending wait.",
    "let mut watch = game.party().controlled()?.watch_health()?;\nwatch.unsubscribe()?;",
    platform!(),
    "Use the same owner. Dropping the Rust watch requests cancellation.",
    "Repeating cancellation is harmless in the same world. A copied delivery may finish.",
    errors!(),
    r#"inapi.health.unsubscribe [{"world":1,"session":"9007199254740993","id":"1"}]"#
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_envelopes_and_positions() {
        let cursor = HealthCursor {
            world: 1,
            session: u64::MAX,
            id: 3,
            position: 6,
        };
        let hp = HitPoints {
            current: 3,
            maximum: 9,
        };
        for event in [
            HealthEvent::Snapshot(hp),
            HealthEvent::Changed(hp),
            HealthEvent::Ended,
            HealthEvent::Gap(Ok(Some(hp))),
            HealthEvent::Gap(Ok(None)),
            HealthEvent::Gap(Err(Error::Unavailable)),
        ] {
            let update = HealthUpdate { cursor, event };
            let prior = (!matches!(event, HealthEvent::Snapshot(_))).then_some(HealthCursor {
                position: 5,
                ..cursor
            });
            let mut bytes = encode_health_update(Ok(Some(update)));
            assert_eq!(decode_update(&bytes, prior), Ok(Some(update)));
            assert!(decode_update(&bytes, Some(cursor)).is_err());
            for i in 0..bytes.len() {
                assert!(decode_update(&bytes[..i], prior).is_err());
            }
            bytes.push(0);
            assert!(decode_update(&bytes, prior).is_err());
        }
        assert_eq!(decode_update(&[0, 0], Some(cursor)), Ok(None));
        assert_eq!(decode_update(&[0, 0], None), Err(Error::Unavailable));
    }
}
