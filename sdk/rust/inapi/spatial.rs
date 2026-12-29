//! Changes in client character membership at publication boundaries.
use super::*;
use crate::{INAPI_SPATIAL_NEXT, INAPI_SPATIAL_SUBSCRIBE, INAPI_SPATIAL_UNSUBSCRIBE};

/// Maximum members in one observed set. A full replacement can deliver
/// this many exits and as many entries together in one tool message.
pub const MAX_SPATIAL_ROWS: usize = 128;

/// A position in one spatial subscription, including its session and world.
pub type SpatialCursor = ReactionCursor;
/// Identifies one spatial reader.
pub type SpatialSubscription = ReactionSubscription;

/// One publication. Compare full instances in the cursor's session and world.
/// UUID can be absent. Reordering and motion within the set produce no event.
#[derive(Debug, Clone, PartialEq)]
pub enum SpatialEvent {
    /// The complete initial membership, including an eligible centre.
    Snapshot(Vec<Found>),
    /// Apply all exits and entries as one change. Exit rows carry prior positions.
    Changed {
        /// Now included. The character may just have appeared.
        entered: Vec<Found>,
        /// No longer included. No specific cause was established.
        left: Vec<Found>,
        /// Exits with confirmed destruction of the original instance.
        removed: Vec<Found>,
    },
    /// The original centre is no longer available. This reader has ended.
    CenterLost,
    /// The original world ended. Discard its instances.
    WorldEnded,
    /// Discard prior membership. An error means unknown until a new baseline.
    Gap(Result<Vec<Found>, Error>),
}

impl SpatialEvent {
    /// Variant name for reporting this membership event.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Snapshot(_) => "Snapshot",
            Self::Changed { .. } => "Changed",
            Self::CenterLost => "CenterLost",
            Self::WorldEnded => "WorldEnded",
            Self::Gap(_) => "Gap",
        }
    }

    /// Whether the reader has stopped observing this selection.
    pub fn ended(&self) -> bool {
        matches!(self, Self::CenterLost | Self::WorldEnded)
    }
}

/// A complete publication and the position immediately after it.
#[derive(Debug, Clone, PartialEq)]
pub struct SpatialUpdate {
    pub cursor: SpatialCursor,
    pub event: SpatialEvent,
}

impl SpatialUpdate {
    #[doc(hidden)]
    pub fn follows(&self, previous: Option<SpatialCursor>) -> bool {
        self.cursor.valid()
            && match (previous, &self.event) {
                (None, SpatialEvent::Snapshot(_)) => true,
                (None, _) | (Some(_), SpatialEvent::Snapshot(_)) => false,
                (Some(c), event) => {
                    c.subscription() == self.cursor.subscription()
                        && self.cursor.position > c.position
                        && (!matches!(event, SpatialEvent::Changed { .. })
                            || c.position.checked_add(1) == Some(self.cursor.position))
                }
            }
            && wire::valid(&self.event)
    }
}

mod wire;
#[doc(hidden)]
pub use wire::{SPATIAL_UPDATE_SIZE, encode_spatial_update};

/// A moving sphere. The saved centre stays the same when control changes.
pub struct Around {
    client: Client,
    hero: Character,
    radius: f32,
}

impl World {
    /// Choose an inclusive sphere in metres on the active client level.
    /// Registration validates the radius and the original selection.
    ///
    /// ~~~no_run
    /// # async fn follow(client: gatekit_sdk::Client) -> Result<(), gatekit_sdk::inapi::Error> {
    /// let game = client.game();
    /// let hero = game.party().controlled()?;
    /// let mut watch = game.world().around(&hero, 15.0).characters().watch()?;
    /// client.log(&format!("{:?}", watch.initial().event));
    /// let update = watch.next().await?;
    /// client.log(update.event.name());
    /// watch.unsubscribe()?;
    /// # Ok(())
    /// # }
    /// ~~~
    pub fn around(&self, hero: &Character, radius: f32) -> Around {
        Around {
            client: self.0,
            hero: *hero,
            radius,
        }
    }
}

/// A selection of characters around a saved centre.
pub struct AroundCharacters(Around);

impl Around {
    /// Follow the character subset of [World::nearby].
    pub fn characters(self) -> AroundCharacters {
        AroundCharacters(self)
    }
}

/// An independent reader. Release on world leave or shutdown.
#[must_use]
pub struct SpatialWatch {
    client: Client,
    initial: SpatialUpdate,
    cursor: SpatialCursor,
    ended: bool,
    closed: bool,
}

impl SpatialWatch {
    /// The complete snapshot captured together with the starting position.
    pub fn initial(&self) -> &SpatialUpdate {
        &self.initial
    }

    /// The last position delivered to this reader.
    pub fn cursor(&self) -> SpatialCursor {
        self.cursor
    }

    fn check(&self) -> Result<(), Error> {
        if self.closed || self.ended {
            Err(Error::Stale)
        } else {
            Ok(())
        }
    }

    /// Wait for a publication. First poll in a native callback. Never block the
    /// game thread. Dropping the future cancels only this wait.
    pub async fn next(&mut self) -> Result<SpatialUpdate, Error> {
        self.check()?;
        wait::next(self.client, INAPI_SPATIAL_NEXT, self.cursor, || {
            self.try_next()
        })
        .await
    }
}

impl Drop for SpatialWatch {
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
macro_rules! errors {
    () => {
        "Invalid means invalid input. Unavailable means unverified data or source. Stale means an expired identity, world or reader. Busy means contention. Capacity means the reader or membership limit was reached."
    };
}

query! {
    @emit SPATIAL_SUBSCRIBE, AroundCharacters::watch(&self) -> SpatialWatch {
        let Around { client, hero, radius } = self.0;
        if !radius.is_finite() || radius < 0.0 || !std::ptr::eq(client.0, hero.client.0) {
            return Err(Error::Invalid);
        }
        let mut input = [0; Target::SIZE + 4];
        hero.target().encode(&mut input[..Target::SIZE]).ok_or(Error::Invalid)?;
        input[Target::SIZE..].copy_from_slice(&radius.to_le_bytes());
        let mut buffer = vec![0; SPATIAL_UPDATE_SIZE];
        let reply = request(client, INAPI_SPATIAL_SUBSCRIBE, &input, &mut buffer)?;
        let initial = wire::decode_update(reply, None)?.ok_or(Error::Unavailable)?;
        let cursor = initial.cursor;
        let watch = SpatialWatch { client, initial, cursor, ended: false, closed: false };
        if cursor.world != hero.world { return Err(Error::Stale); }
        Ok(watch)
    }
    "inapi.world.watch_characters", "subscribe", &["target", "radius"], SpatialCursor as "SpatialUpdate",
    "Watch characters in an inclusive sphere around a saved character.",
    "let hero = game.party().controlled()?;\nlet mut watch = game.world().around(&hero, 15.0).characters().watch()?;\nclient.log(&format!(\"{:?}\", watch.initial()));\nwatch.unsubscribe()?;",
    platform!(),
    "After WORLD_ENTER use a character from party.controlled and a finite nonnegative radius in metres. The centre follows that instance through changes of control.",
    "Snapshot supplies members and a cursor together. The same character filter as world.nearby applies in three dimensions, including the centre when eligible. Up to 128 characters. Distance implies no visibility, path or party membership. Keep the cursor for spatial.try_next and the subscription for spatial.unsubscribe.",
    errors!(),
    r#"inapi.world.watch_characters [{"world":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},15]"#
}

query! {
    @emit SPATIAL_NEXT, SpatialWatch::try_next(&mut self) -> Option<SpatialUpdate> {
        self.check()?;
        let mut input = [0; SpatialCursor::SIZE];
        self.cursor.encode(&mut input).ok_or(Error::Invalid)?;
        let mut buffer = vec![0; SPATIAL_UPDATE_SIZE];
        let reply = request(self.client, INAPI_SPATIAL_NEXT, &input, &mut buffer)?;
        let update = wire::decode_update(reply, Some(self.cursor))?;
        if let Some(value) = &update {
            self.cursor = value.cursor;
            self.ended = value.event.ended();
        }
        Ok(update)
    }
    "inapi.spatial.try_next", "event", &["cursor"], SpatialCursor as "SpatialUpdate",
    "Read one pending membership change without sampling the world.",
    "let hero = game.party().controlled()?;\nlet mut watch = game.world().around(&hero, 15.0).characters().watch()?;\nif let Some(update) = watch.try_next()? { client.log(update.event.name()); }",
    platform!(),
    "Pass the latest cursor. In Rust use watch.next().await to wait for a publication.",
    "Null means idle. Apply left, removed and entered together. Only removed confirms destruction. Movement inside the sphere produces no change. A crossing and return between publications can merge. Gap replaces membership or reports an unknown set until recovery. CenterLost and WorldEnded end the reader.",
    errors!(),
    r#"inapi.spatial.try_next [{"world":1,"session":"9007199254740993","id":"1","position":"0"}]"#
}

query! {
    @emit SPATIAL_UNSUBSCRIBE, SpatialWatch::unsubscribe(&mut self) -> SpatialSubscription {
        let subscription = self.cursor.subscription();
        if !self.closed {
            let mut input = [0; SpatialSubscription::SIZE];
            subscription.encode(&mut input).ok_or(Error::Invalid)?;
            let reply: SpatialSubscription = read(self.client, INAPI_SPATIAL_UNSUBSCRIBE, &input)?;
            if reply != subscription { return Err(Error::Unavailable); }
            self.closed = true;
        }
        Ok(subscription)
    }
    "inapi.spatial.unsubscribe", "cancel", &["subscription"], SpatialSubscription,
    "Release one spatial reader and its pending wait.",
    "let hero = game.party().controlled()?;\nlet mut watch = game.world().around(&hero, 15.0).characters().watch()?;\nwatch.unsubscribe()?;",
    platform!(),
    "Use the same owner. Dropping the Rust watch requests cancellation.",
    "Other readers continue. A delivery already in flight may finish.",
    errors!(),
    r#"inapi.spatial.unsubscribe [{"world":1,"session":"9007199254740993","id":"1"}]"#
}
