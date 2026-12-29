use super::*;

const MAX_ROWS: usize = 512;
pub const TRADE_MAX_BYTES: usize = 2 + Header::SIZE + MAX_ROWS * Row::SIZE;

crate::__gatekit_record! {
    Header {
        revision: u64, world: u64, player: u32, mode: u8,
        character: [u8; 36], trader: [u8; 36],
        party_gold: i32, trader_gold: i32, character_total: i32, trader_total: i32,
        count: u32,
    }
}
crate::__gatekit_record! {
    Row {
        location: u8, owner: [u8; 36], slot: [u8; 2], item: [u8; 36],
        instance: u64, quantity: i32, price: i32, movable: u8,
    }
}
crate::__gatekit_record! {
    Command { revision: u64, player: u32, item: [u8; 36], instance: u64, location: u8 }
}

impl TradeLocation {
    fn decode(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Party,
            2 => Self::Trader,
            3 => Self::CharacterOffer,
            4 => Self::TraderOffer,
            _ => return None,
        })
    }

    fn trader(self) -> bool {
        matches!(self, Self::Trader | Self::TraderOffer)
    }
}

fn uuid(value: &str) -> Result<[u8; 36], Error> {
    let bytes: [u8; 36] = value
        .as_bytes()
        .try_into()
        .map_err(|_| Error::Unavailable)?;
    if bytes == *b"00000000-0000-0000-0000-000000000000"
        || !bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
    {
        return Err(Error::Unavailable);
    }
    Ok(bytes)
}

impl TradeAction {
    pub const SIZE: usize = Command::SIZE;

    fn command(&self) -> Result<Command, Error> {
        if self.revision == 0 || self.player == 0 || self.instance == 0 || !self.location.trader() {
            return Err(Error::Invalid);
        }
        Ok(Command {
            revision: self.revision,
            player: self.player,
            item: uuid(&self.item).map_err(|_| Error::Invalid)?,
            instance: self.instance,
            location: self.location as u8,
        })
    }

    pub(super) fn bytes(&self) -> Result<[u8; Self::SIZE], Error> {
        let mut bytes = [0; Self::SIZE];
        self.command()?.encode(&mut bytes).ok_or(Error::Invalid)?;
        Ok(bytes)
    }

    #[doc(hidden)]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let command = Command::decode(bytes)?;
        let action = Self {
            revision: command.revision,
            player: command.player,
            item: std::str::from_utf8(&command.item).ok()?.to_owned(),
            instance: command.instance,
            location: TradeLocation::decode(command.location)?,
        };
        action.command().ok()?;
        Some(action)
    }
}

impl Trade {
    #[doc(hidden)]
    pub fn validate(&self) -> Result<(), Error> {
        if self.revision == 0
            || self.world == 0
            || self.player == 0
            || self.character == self.trader
        {
            return Err(Error::Unavailable);
        }
        if self.rows.len() > MAX_ROWS {
            return Err(Error::Capacity);
        }
        uuid(&self.character)?;
        uuid(&self.trader)?;
        let mut seen = std::collections::BTreeSet::new();
        for row in &self.rows {
            uuid(&row.owner)?;
            uuid(&row.item)?;
            if row.instance == 0
                || row.quantity <= 0
                || row.location.trader() != (row.owner == self.trader)
                || row.movable
                    && (self.mode != TradeMode::Barter
                        || !row.location.trader()
                        || row.quantity != 1
                        || row.price <= 0)
            {
                return Err(Error::Unavailable);
            }
            // The same item may appear in both models during a move.
            if !seen.insert((row.location as u8, &row.item)) {
                return Err(Error::Ambiguous);
            }
        }
        Ok(())
    }
}

fn encode(state: Trade) -> Result<Vec<u8>, Error> {
    state.validate()?;
    let mut bytes = vec![0; 2 + Header::SIZE + Row::SIZE * state.rows.len()];
    bytes[1] = 1;
    let (header, body) = bytes[2..].split_at_mut(Header::SIZE);
    Header {
        revision: state.revision,
        world: state.world,
        player: state.player,
        mode: state.mode as u8,
        character: uuid(&state.character)?,
        trader: uuid(&state.trader)?,
        party_gold: state.party_gold,
        trader_gold: state.trader_gold,
        character_total: state.character_total,
        trader_total: state.trader_total,
        count: state.rows.len() as u32,
    }
    .encode(header)
    .ok_or(Error::Internal)?;
    for (row, slot) in state
        .rows
        .iter()
        .zip(body.as_chunks_mut::<{ Row::SIZE }>().0)
    {
        Row {
            location: row.location as u8,
            owner: uuid(&row.owner)?,
            slot: row.slot.to_le_bytes(),
            item: uuid(&row.item)?,
            instance: row.instance,
            quantity: row.quantity,
            price: row.price,
            movable: row.movable as u8,
        }
        .encode(slot)
        .ok_or(Error::Internal)?;
    }
    Ok(bytes)
}

#[doc(hidden)]
pub fn encode_trade(result: Result<Option<Trade>, Error>) -> Vec<u8> {
    match result.and_then(|state| state.map(encode).transpose()) {
        Err(error) => vec![error as u8],
        Ok(None) => vec![0, 0],
        Ok(Some(bytes)) => bytes,
    }
}

fn parse(bytes: &[u8]) -> Option<Trade> {
    let (header, body) = bytes.split_at_checked(Header::SIZE)?;
    let header = Header::decode(header)?;
    let (slots, rest) = body.as_chunks::<{ Row::SIZE }>();
    if !rest.is_empty() || slots.len() != header.count as usize {
        return None;
    }
    let mut rows = Vec::with_capacity(slots.len());
    for slot in slots {
        let row = Row::decode(slot)?;
        rows.push(TradeRow {
            location: TradeLocation::decode(row.location)?,
            owner: std::str::from_utf8(&row.owner).ok()?.to_owned(),
            slot: u16::from_le_bytes(row.slot),
            item: std::str::from_utf8(&row.item).ok()?.to_owned(),
            instance: row.instance,
            quantity: row.quantity,
            price: row.price,
            movable: match row.movable {
                0 => false,
                1 => true,
                _ => return None,
            },
        });
    }
    Some(Trade {
        revision: header.revision,
        world: header.world,
        player: header.player,
        mode: match header.mode {
            1 => TradeMode::Barter,
            2 => TradeMode::Trade,
            _ => return None,
        },
        character: std::str::from_utf8(&header.character).ok()?.to_owned(),
        trader: std::str::from_utf8(&header.trader).ok()?.to_owned(),
        party_gold: header.party_gold,
        trader_gold: header.trader_gold,
        character_total: header.character_total,
        trader_total: header.trader_total,
        rows,
    })
}

pub(super) fn decode(bytes: &[u8]) -> Result<Option<Trade>, Error> {
    match payload(bytes)? {
        [0] => Ok(None),
        [1, data @ ..] if bytes.len() <= TRADE_MAX_BYTES => {
            let state = parse(data).ok_or(Error::Unavailable)?;
            state.validate()?;
            Ok(Some(state))
        }
        _ => Err(Error::Unavailable),
    }
}
