//! The local party roster and a character's membership in a level trigger.
use super::*;
use crate::{
    INAPI_PARTY_BEGIN, INAPI_PARTY_COMMAND, INAPI_PARTY_NEXT, INAPI_PARTY_UNSUBSCRIBE,
    INAPI_ZONE_BEGIN, INAPI_ZONE_COMMAND, INAPI_ZONE_NEXT, INAPI_ZONE_UNSUBSCRIBE,
};

// The service ABI uses packed scalar arrays. Expose typed identities in Rust.
mod wire {
    use super::{Controlled, Target};
    crate::__gatekit_record! {
        PartyState {
            player: u32, controlled: [u8; Target::SIZE],
            members: [u8; Target::SIZE * 4], count: u32, request: u64,
        }
    }
    crate::__gatekit_record! {
        ZoneKey { actor: [u8; Controlled::SIZE], trigger: [u8;16], x:f32, y:f32, z:f32 }
    }
    crate::__gatekit_record! {
        ZoneState {
            actor: [u8; Target::SIZE], trigger: [u8;16], x:f32, y:f32, z:f32,
            inside:u32, request:u64,
        }
    }
}

/// The current local selection at the start of the watch.
pub type PartyKey = Controlled;

/// One local player's party. A roster entry alone does not establish control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PartyState {
    pub player: u32,
    pub controlled: Target,
    /// Use [Self::roster] to skip unused entries.
    pub members: [Target; 4],
    pub count: u32,
    /// Zero on the baseline and passive updates. Otherwise the command number.
    pub request: u64,
}

fn identified(actor: Target) -> bool {
    actor.world != 0 && actor.instance != 0 && actor.uuid != [0; 16]
}

impl PartyState {
    pub const SIZE: usize = wire::PartyState::SIZE;
    /// Padding for unused slots.
    pub const EMPTY: Target = Target {
        world: 0,
        instance: 0,
        uuid: [0; 16],
    };

    /// Compare full identities across observations. Order can change with selection.
    pub fn roster(&self) -> &[Target] {
        self.members.get(..self.count as usize).unwrap_or_default()
    }

    /// Check roster uniqueness, membership of the controlled character and padding.
    pub fn valid(&self) -> bool {
        let entries = self.roster();
        self.player != 0
            && entries.contains(&self.controlled)
            && entries.iter().enumerate().all(|(index, &member)| {
                identified(member)
                    && member.world == self.controlled.world
                    && entries[..index]
                        .iter()
                        .all(|prior| prior.instance != member.instance && prior.uuid != member.uuid)
            })
            && self.members[entries.len()..]
                .iter()
                .all(|&m| m == Self::EMPTY)
    }

    fn operation(&self, target: Target) -> Result<u32, Error> {
        if target == self.controlled {
            return Err(Error::Invalid);
        }
        self.roster()
            .iter()
            .position(|&member| member == target)
            .map(|index| index as u32 + 1)
            .ok_or(Error::Stale)
    }
}

impl Record for PartyState {
    const LAYOUT: crate::services::Layout = wire::PartyState::LAYOUT;
    fn decode(bytes: &[u8]) -> Option<Self> {
        let row = wire::PartyState::decode(bytes)?;
        let mut members = [Self::EMPTY; 4];
        for (member, chunk) in members
            .iter_mut()
            .zip(row.members.as_chunks::<{ Target::SIZE }>().0)
        {
            *member = Target::decode(chunk)?;
        }
        Some(Self {
            player: row.player,
            controlled: Target::decode(&row.controlled)?,
            members,
            count: row.count,
            request: row.request,
        })
    }
    fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        let mut controlled = [0; Target::SIZE];
        self.controlled.encode(&mut controlled)?;
        let mut members = [0; Target::SIZE * 4];
        for (member, chunk) in self
            .members
            .iter()
            .zip(members.as_chunks_mut::<{ Target::SIZE }>().0)
        {
            member.encode(chunk)?;
        }
        wire::PartyState {
            player: self.player,
            controlled,
            members,
            count: self.count,
            request: self.request,
        }
        .encode(bytes)
    }
}

/// One controlled character, a trigger placement UUID and a destination in world metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneKey {
    pub actor: Controlled,
    pub trigger: [u8; 16],
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl ZoneKey {
    pub const SIZE: usize = wire::ZoneKey::SIZE;

    /// Check actor identity, trigger UUID and finite destination coordinates.
    pub fn valid(&self) -> bool {
        self.actor.valid()
            && self.trigger != [0; 16]
            && [self.x, self.y, self.z].into_iter().all(f32::is_finite)
    }

    /// Decode one trigger and destination with the original actor selection.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let row = wire::ZoneKey::decode(bytes)?;
        let key = Self {
            actor: Controlled::decode(&row.actor)?,
            trigger: row.trigger,
            x: row.x,
            y: row.y,
            z: row.z,
        };
        key.valid().then_some(key)
    }

    /// Encode a valid observation key into exactly [Self::SIZE] bytes.
    pub fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        self.valid().then_some(())?;
        let mut actor = [0; Controlled::SIZE];
        self.actor.encode(&mut actor)?;
        wire::ZoneKey {
            actor,
            trigger: self.trigger,
            x: self.x,
            y: self.y,
            z: self.z,
        }
        .encode(bytes)
    }
}

/// Server position in world metres and current membership in this trigger placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneState {
    pub actor: Target,
    pub trigger: [u8; 16],
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// Zero outside, one inside. An unavailable read is an error.
    pub inside: u32,
    /// Zero on the baseline and passive updates. Otherwise the command number.
    pub request: u64,
}

impl ZoneState {
    pub const SIZE: usize = wire::ZoneState::SIZE;

    /// Check identities, position and the encoded membership flag.
    pub fn valid(&self) -> bool {
        identified(self.actor)
            && self.trigger != [0; 16]
            && self.inside <= 1
            && [self.x, self.y, self.z].into_iter().all(f32::is_finite)
    }
}

impl Record for ZoneState {
    const LAYOUT: crate::services::Layout = wire::ZoneState::LAYOUT;
    fn decode(bytes: &[u8]) -> Option<Self> {
        let row = wire::ZoneState::decode(bytes)?;
        Some(Self {
            actor: Target::decode(&row.actor)?,
            trigger: row.trigger,
            x: row.x,
            y: row.y,
            z: row.z,
            inside: row.inside,
            request: row.request,
        })
    }
    fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        let mut actor = [0; Target::SIZE];
        self.actor.encode(&mut actor)?;
        wire::ZoneState {
            actor,
            trigger: self.trigger,
            x: self.x,
            y: self.y,
            z: self.z,
            inside: self.inside,
            request: self.request,
        }
        .encode(bytes)
    }
}

macro_rules! watch {
    ($key:ident,$state:ident,$watch:ident,$update:ident,$command:ident,
     $begin:ident,$next:ident,$send:ident,$stop:ident,$size:ident,$encode:ident) => {
        impl server_watch::Sample for $state {
            fn valid_at(&self, position: u64) -> bool {
                self.valid() && (position != 1 || self.request == 0)
            }
        }
        pub type $update = server_watch::Update<$state>;
        pub type $command = server_watch::Command<$send>;
        #[doc(hidden)]
        pub const $size: usize = $update::SIZE;
        #[doc(hidden)]
        pub fn $encode(result: Result<Option<$update>, Error>) -> Vec<u8> {
            server_watch::encode_update(result)
        }

        /// A native reader scoped to one world, local player and calling package.
        /// Obtain a new baseline after a gap or identity error.
        #[must_use]
        pub struct $watch {
            key: $key,
            reader: server_watch::Reader,
            last: Option<$state>,
        }

        impl $watch {
            fn begin(client: Client, key: $key, world: u64) -> Result<Self, Error> {
                let mut input = [0; $key::SIZE];
                key.encode(&mut input).ok_or(Error::Invalid)?;
                let id: ReactionSubscription = read(client, $begin, &input)?;
                let watch = Self {
                    reader: server_watch::Reader::new(client, id),
                    key,
                    last: None,
                };
                if id.world != world {
                    return Err(Error::Stale);
                }
                Ok(watch)
            }

            /// Position of the last delivered observation, initially zero.
            pub fn cursor(&self) -> ReactionCursor {
                self.reader.cursor
            }

            fn accept(&mut self, row: $update) -> Result<$update, Error> {
                if !self.matches(&row) {
                    self.last = None;
                    let _ = self.unsubscribe();
                    return Err(Error::Stale);
                }
                self.last = Some(row.state);
                Ok(row)
            }

            /// Await a buffered record or the next wake. Dropping the future cancels this wait.
            pub async fn next(&mut self) -> Result<$update, Error> {
                let row = self.reader.next($next, &mut [0; $size]).await?;
                self.accept(row)
            }

            /// Consume a buffered record without sampling the game.
            pub fn try_next(&mut self) -> Result<Option<$update>, Error> {
                let row = self.reader.try_next($next, &mut [0; $size])?;
                row.map(|update| self.accept(update)).transpose()
            }

            /// Request a fresh observation. Use increasing nonzero numbers across
            /// all commands. Await the matching numbered record before proceeding.
            pub fn sample(&mut self, request: u64) -> Result<(), Error> {
                self.reader.command::<$send>(0, request)
            }

            /// Release this reader. Cancellation cannot undo dispatched actions.
            pub fn unsubscribe(&mut self) -> Result<(), Error> {
                self.reader.unsubscribe($stop)
            }
        }

        impl Drop for $watch {
            fn drop(&mut self) {
                let _ = self.unsubscribe();
            }
        }
    };
}

watch!(
    PartyKey,
    PartyState,
    PartyWatch,
    PartyUpdate,
    PartyCommand,
    INAPI_PARTY_BEGIN,
    INAPI_PARTY_NEXT,
    INAPI_PARTY_COMMAND,
    INAPI_PARTY_UNSUBSCRIBE,
    PARTY_UPDATE_SIZE,
    encode_party_update
);
watch!(
    ZoneKey,
    ZoneState,
    ZoneWatch,
    ZoneUpdate,
    ZoneCommand,
    INAPI_ZONE_BEGIN,
    INAPI_ZONE_NEXT,
    INAPI_ZONE_COMMAND,
    INAPI_ZONE_UNSUBSCRIBE,
    ZONE_UPDATE_SIZE,
    encode_zone_update
);

impl Game {
    /// Watch the local party from a current selection. Await the baseline first.
    pub fn watch_party(&self, actor: Controlled) -> Result<PartyWatch, Error> {
        if !actor.valid() {
            return Err(Error::Invalid);
        }
        PartyWatch::begin(self.0, actor, actor.world)
    }

    /// Watch one trigger for the original character. Await the baseline first.
    pub fn watch_zone(&self, key: ZoneKey) -> Result<ZoneWatch, Error> {
        ZoneWatch::begin(self.0, key, key.actor.world)
    }
}

impl PartyWatch {
    fn matches(&self, row: &PartyUpdate) -> bool {
        row.state.player == self.key.player
            && row.state.controlled.world == self.key.world
            && (row.cursor.position != 1 || row.state.controlled == self.key.target())
    }

    /// Request focus for a different member of the most recent roster.
    /// Check a passive selection change and read the client selection independently.
    pub fn select(&mut self, request: u64, target: Target) -> Result<(), Error> {
        let operation = self.last.ok_or(Error::Stale)?.operation(target)?;
        self.reader
            .command::<INAPI_PARTY_COMMAND>(operation, request)
    }
}

impl ZoneWatch {
    fn matches(&self, row: &ZoneUpdate) -> bool {
        row.state.actor == self.key.actor.target() && row.state.trigger == self.key.trigger
    }

    /// Request movement to the original destination. Acknowledgement alone cannot
    /// confirm a crossing. Check membership and position separately. Never retry
    /// an uncertain action.
    pub fn walk(&mut self, request: u64) -> Result<(), Error> {
        self.reader.command::<INAPI_ZONE_COMMAND>(1, request)
    }
}

#[cfg(test)]
mod tests;
