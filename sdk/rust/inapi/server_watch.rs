//! Transport for server observations with cursor-checked commands.
use super::*;

pub(super) trait Sample: Record {
    fn valid_at(&self, position: u64) -> bool;
}

/// One server observation in a reader's history.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Update<S> {
    pub cursor: ReactionCursor,
    pub state: S,
}

impl<S: Record> Update<S> {
    pub const SIZE: usize = 2 + ReactionCursor::SIZE + S::LAYOUT.size;
}

pub(super) fn encode_update<S: Sample>(result: Result<Option<Update<S>>, Error>) -> Vec<u8> {
    let row = match result {
        Err(error) => return vec![error as u8],
        Ok(None) => return vec![0, 0],
        Ok(Some(row)) => row,
    };
    let mut bytes = vec![0; Update::<S>::SIZE];
    bytes[1] = 1;
    let (cursor, state) = bytes[2..].split_at_mut(ReactionCursor::SIZE);
    if !row.cursor.valid()
        || row.cursor.position == 0
        || !row.state.valid_at(row.cursor.position)
        || row.cursor.encode(cursor).is_none()
        || row.state.encode(state).is_none()
    {
        return vec![Error::Unavailable as u8];
    }
    bytes
}

pub(super) fn decode_update<S: Sample>(
    bytes: &[u8],
    previous: ReactionCursor,
) -> Result<Option<Update<S>>, Error> {
    let data = match payload(bytes)? {
        [0] => return Ok(None),
        [1, data @ ..] => data,
        _ => return Err(Error::Unavailable),
    };
    let (head, tail) = data
        .split_at_checked(ReactionCursor::SIZE)
        .ok_or(Error::Unavailable)?;
    let cursor = ReactionCursor::decode(head).ok_or(Error::Unavailable)?;
    if cursor.subscription() != previous.subscription() {
        return Err(Error::Stale);
    }
    if previous.position.checked_add(1) != Some(cursor.position) {
        return Err(Error::Changed);
    }
    let state = S::decode(tail)
        .filter(|s| s.valid_at(cursor.position))
        .ok_or(Error::Unavailable)?;
    Ok(Some(Update { cursor, state }))
}

mod wire {
    crate::__gatekit_record! {
        Command { world: u64, session: u64, id: u64, position: u64, operation: u32, request: u64 }
    }
}

/// Admission request bound to a server source by its ABI key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Command<const KEY: u32> {
    pub cursor: ReactionCursor,
    pub operation: u32,
    pub request: u64,
}

impl<const KEY: u32> Command<KEY> {
    pub const SIZE: usize = wire::Command::SIZE;

    pub fn valid(&self) -> bool {
        self.cursor.valid()
            && self.cursor.position != 0
            && self.request != 0
            && self.operation
                <= match KEY {
                    crate::INAPI_ATTACK_COMMAND => 21,
                    crate::INAPI_PARTY_COMMAND => 4,
                    crate::INAPI_ZONE_COMMAND => 1,
                    _ => 2,
                }
    }

    pub(super) fn check_echo(&self, bytes: &[u8]) -> Result<(), Error> {
        match decode_fixed::<Self>(bytes) {
            Some(Ok(echo)) if echo == *self => Ok(()),
            Some(Err(error)) => Err(error),
            _ => Err(Error::OutcomeUnknown),
        }
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let row = wire::Command::decode(bytes)?;
        let command = Self {
            cursor: ReactionCursor {
                world: row.world,
                session: row.session,
                id: row.id,
                position: row.position,
            },
            operation: row.operation,
            request: row.request,
        };
        command.valid().then_some(command)
    }

    pub fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        if !self.valid() {
            return None;
        }
        wire::Command {
            world: self.cursor.world,
            session: self.cursor.session,
            id: self.cursor.id,
            position: self.cursor.position,
            operation: self.operation,
            request: self.request,
        }
        .encode(bytes)
    }
}

impl<const KEY: u32> Record for Command<KEY> {
    const LAYOUT: crate::services::Layout = crate::services::Layout {
        name: match KEY {
            crate::INAPI_COWER_COMMAND => "CowerCommand",
            crate::INAPI_STORY_FLAG_COMMAND => "StoryFlagCommand",
            crate::INAPI_ATTACK_COMMAND => "AttackCommand",
            crate::INAPI_PARTY_COMMAND => "PartyCommand",
            crate::INAPI_ZONE_COMMAND => "ZoneCommand",
            _ => "Command",
        },
        ..wire::Command::LAYOUT
    };
    fn decode(bytes: &[u8]) -> Option<Self> {
        Self::decode(bytes)
    }
    fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        self.encode(bytes)
    }
}

impl<const KEY: u32> Reply for Command<KEY> {
    fn valid(&self) -> bool {
        self.valid()
    }
}

pub(super) struct Reader {
    client: Client,
    pub cursor: ReactionCursor,
    last_request: u64,
    closed: bool,
}

impl Reader {
    pub fn new(client: Client, id: ReactionSubscription) -> Self {
        Self {
            client,
            cursor: ReactionCursor {
                world: id.world,
                session: id.session,
                id: id.id,
                position: 0,
            },
            last_request: 0,
            closed: false,
        }
    }

    pub async fn next<S: Sample>(
        &mut self,
        key: u32,
        buffer: &mut [u8],
    ) -> Result<Update<S>, Error> {
        if self.closed {
            return Err(Error::Stale);
        }
        wait::next(self.client, key, self.cursor, || self.try_next(key, buffer)).await
    }

    pub fn try_next<S: Sample>(
        &mut self,
        key: u32,
        buffer: &mut [u8],
    ) -> Result<Option<Update<S>>, Error> {
        if self.closed {
            return Err(Error::Stale);
        }
        let mut input = [0; ReactionCursor::SIZE];
        self.cursor.encode(&mut input).ok_or(Error::Invalid)?;
        let reply = request(self.client, key, &input, buffer)?;
        let row = decode_update(reply, self.cursor)?;
        if let Some(row) = &row {
            self.cursor = row.cursor;
        }
        Ok(row)
    }

    pub fn command<const KEY: u32>(&mut self, operation: u32, number: u64) -> Result<(), Error> {
        if self.closed {
            return Err(Error::Stale);
        }
        if number <= self.last_request {
            return Err(Error::Invalid);
        }
        let command = Command::<KEY> {
            cursor: self.cursor,
            operation,
            request: number,
        };
        let mut input = [0; wire::Command::SIZE];
        command.encode(&mut input).ok_or(Error::Invalid)?;
        self.last_request = number;
        let mut buffer = [0; 1 + wire::Command::SIZE];
        let reply =
            request(self.client, KEY, &input, &mut buffer).map_err(|_| Error::OutcomeUnknown)?;
        command.check_echo(reply)
    }

    pub fn unsubscribe(&mut self, key: u32) -> Result<(), Error> {
        if self.closed {
            return Ok(());
        }
        let id = self.cursor.subscription();
        let mut input = [0; ReactionSubscription::SIZE];
        id.encode(&mut input).ok_or(Error::Invalid)?;
        let reply: ReactionSubscription = read(self.client, key, &input)?;
        if reply != id {
            return Err(Error::Unavailable);
        }
        self.closed = true;
        Ok(())
    }
}
